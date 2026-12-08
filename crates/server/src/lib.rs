//! AI Cinema 一核多端无头服务端（Step 6 · v1.0.0）。
//!
//! 复用 `cinema-domain` 与 `cinema-infra` 核心逻辑，提供：
//! - 响应式手机/平板 PWA（`/` + `/manifest.webmanifest`）
//! - 媒体库 REST/JSON API（`/api/health`、`/api/items`、`/api/items/:id`）
//! - 缩略图/海报静态分发（`/api/thumb/:id`）
//! - 零拷贝 HTTP Range (`206 Partial Content`) 原画串流（`/api/stream/:id`）
//! - 客厅无线遥控器指令网关（`POST /api/remote`），支持 PIN 配对鉴权，直接桥接桌面端播放/F10 影院模式。

pub mod pwa;

use std::collections::HashMap;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::net::{TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use cinema_domain::model::SourceKind;
use cinema_infra::db::Database;
use cinema_infra::repo::{EnergyCurveRepo, MediaItemRepo, MediaSourceRepo, PlaybackRepo};
use cinema_infra::tag_repo::ItemTagRepo;
use serde::{Deserialize, Serialize};

/// 手机端遥控指令。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteCommand {
    pub action: String,
    pub value: Option<String>,
}

/// 服务端启动配置。
#[derive(Debug, Clone)]
pub struct LanServerConfig {
    pub bind_addr: String,
    pub port: u16,
    pub pin: Option<String>,
    pub data_dir: PathBuf,
    pub allow_remote: bool,
}

impl LanServerConfig {
    pub fn db_path(&self) -> PathBuf {
        self.data_dir.join("cinema.db")
    }
}

pub type RemoteHandler = Arc<dyn Fn(RemoteCommand) + Send + Sync>;

/// 运行中的局域网服务句柄（Drop 时自动优雅停机）。
pub struct LanServerHandle {
    pub port: u16,
    pub bind_addr: String,
    pub lan_ip: String,
    pub pin: Option<String>,
    running: Arc<AtomicBool>,
}

impl LanServerHandle {
    pub fn lan_url(&self) -> String {
        format!("http://{}:{}", self.lan_ip, self.port)
    }

    pub fn stop(&self) {
        if self.running.swap(false, Ordering::SeqCst) {
            // 触发 accept 唤醒退出循环
            let _ = TcpStream::connect_timeout(
                &format!("127.0.0.1:{}", self.port)
                    .parse()
                    .unwrap_or_else(|_| ([127, 0, 0, 1], self.port).into()),
                Duration::from_millis(200),
            );
        }
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::SeqCst)
    }
}

impl Drop for LanServerHandle {
    fn drop(&mut self) {
        self.stop();
    }
}

/// 探测本机首选局域网 IPv4（不发出任何真实外网流量）。
pub fn detect_lan_ipv4() -> String {
    if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
        if sock.connect("8.8.8.8:80").is_ok() {
            if let Ok(addr) = sock.local_addr() {
                let ip = addr.ip().to_string();
                if !ip.starts_with("127.") && ip != "0.0.0.0" {
                    return ip;
                }
            }
        }
    }
    "127.0.0.1".to_string()
}

struct SharedCtx {
    cfg: LanServerConfig,
    lan_ip: String,
    port: u16,
    remote_handler: Option<RemoteHandler>,
}

/// 启动局域网/NAS HTTP 服务。
pub fn start_server(
    cfg: LanServerConfig,
    remote_handler: Option<RemoteHandler>,
) -> Result<LanServerHandle, String> {
    let bind_target = format!("{}:{}", cfg.bind_addr, cfg.port);
    let listener =
        TcpListener::bind(&bind_target).map_err(|e| format!("无法监听 {bind_target}: {e}"))?;
    let actual_port = listener
        .local_addr()
        .map(|a| a.port())
        .unwrap_or(cfg.port);
    let lan_ip = detect_lan_ipv4();
    let running = Arc::new(AtomicBool::new(true));
    let running_loop = running.clone();

    let ctx = Arc::new(SharedCtx {
        cfg: cfg.clone(),
        lan_ip: lan_ip.clone(),
        port: actual_port,
        remote_handler,
    });

    std::thread::Builder::new()
        .name("cinema-lan-server".into())
        .spawn(move || {
            for incoming in listener.incoming() {
                if !running_loop.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = incoming else { continue };
                let ctx_req = ctx.clone();
                std::thread::spawn(move || {
                    let _ = handle_connection(stream, &ctx_req);
                });
            }
        })
        .map_err(|e| format!("启动局域网服务线程失败：{e}"))?;

    Ok(LanServerHandle {
        port: actual_port,
        bind_addr: cfg.bind_addr,
        lan_ip,
        pin: cfg.pin,
        running,
    })
}

fn handle_connection(mut stream: TcpStream, ctx: &SharedCtx) -> std::io::Result<()> {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(60)));

    let mut reader = BufReader::new(stream.try_clone()?);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line)? == 0 {
        return Ok(());
    }
    let parts: Vec<&str> = req_line.trim().split_whitespace().collect();
    if parts.len() < 2 {
        return write_json(&mut stream, 400, r#"{"ok":false,"error":"bad request"}"#);
    }
    let method = parts[0];
    let raw_target = parts[1];

    let mut headers: HashMap<String, String> = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_string());
        }
    }

    let (path, query_str) = match raw_target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (raw_target, ""),
    };
    let query = parse_query(query_str);

    // CORS 预检
    if method == "OPTIONS" {
        return write_raw(
            &mut stream,
            204,
            "No Content",
            "text/plain",
            b"",
            &[],
        );
    }

    // 静态 PWA 无需 PIN 即可打开外壳页面
    if method == "GET" && (path == "/" || path == "/index.html") {
        return write_raw(
            &mut stream,
            200,
            "OK",
            "text/html; charset=utf-8",
            pwa::PWA_HTML.as_bytes(),
            &[],
        );
    }
    if method == "GET" && path == "/manifest.webmanifest" {
        return write_raw(
            &mut stream,
            200,
            "OK",
            "application/manifest+json; charset=utf-8",
            pwa::PWA_MANIFEST.as_bytes(),
            &[],
        );
    }
    if method == "GET" && path == "/api/health" {
        let total = Database::open(&ctx.cfg.db_path())
            .ok()
            .and_then(|db| MediaItemRepo::count(db.conn()).ok())
            .unwrap_or(0);
        let body = serde_json::json!({
            "ok": true,
            "version": "1.0.0",
            "lan_url": format!("http://{}:{}", ctx.lan_ip, ctx.port),
            "total_items": total,
            "pin_required": ctx.cfg.pin.as_deref().map(|p| !p.is_empty()).unwrap_or(false),
            "remote_enabled": ctx.cfg.allow_remote && ctx.remote_handler.is_some(),
        })
        .to_string();
        return write_json(&mut stream, 200, &body);
    }

    // 其余 /api/* 路由检查可选 PIN
    if !check_pin(&ctx.cfg.pin, &headers, &query) {
        return write_json(
            &mut stream,
            401,
            r#"{"ok":false,"error":"unauthorized: invalid PIN"}"#,
        );
    }

    if method == "GET" && path == "/api/items" {
        return handle_list_items(&mut stream, ctx, &query);
    }
    if method == "GET" && path.starts_with("/api/items/") {
        let id = url_decode(path.trim_start_matches("/api/items/"));
        return handle_item_detail(&mut stream, ctx, &id);
    }
    if method == "GET" && path.starts_with("/api/thumb/") {
        let id = url_decode(path.trim_start_matches("/api/thumb/"));
        return handle_thumb(&mut stream, ctx, &id);
    }
    if (method == "GET" || method == "HEAD") && path.starts_with("/api/stream/") {
        let id = url_decode(path.trim_start_matches("/api/stream/"));
        return handle_stream(&mut stream, ctx, &id, &headers, method == "HEAD");
    }
    if method == "POST" && path == "/api/remote" {
        let content_len: usize = headers
            .get("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
            .min(64 * 1024);
        let mut body = vec![0u8; content_len];
        if content_len > 0 {
            reader.read_exact(&mut body)?;
        }
        return handle_remote(&mut stream, ctx, &body);
    }

    write_json(&mut stream, 404, r#"{"ok":false,"error":"not found"}"#)
}

fn check_pin(
    expected: &Option<String>,
    headers: &HashMap<String, String>,
    query: &HashMap<String, String>,
) -> bool {
    let Some(pin) = expected.as_deref().map(str::trim).filter(|s| !s.is_empty()) else {
        return true;
    };
    if let Some(h) = headers.get("x-cinema-pin") {
        if h.trim() == pin {
            return true;
        }
    }
    if let Some(auth) = headers.get("authorization") {
        if let Some(tok) = auth.strip_prefix("Bearer ") {
            if tok.trim() == pin {
                return true;
            }
        }
    }
    if let Some(q) = query.get("pin") {
        if q.trim() == pin {
            return true;
        }
    }
    false
}

fn handle_list_items(
    stream: &mut TcpStream,
    ctx: &SharedCtx,
    query: &HashMap<String, String>,
) -> std::io::Result<()> {
    let q = query.get("q").map(|s| s.trim()).unwrap_or("");
    let limit = query
        .get("limit")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(36)
        .clamp(1, 200);
    let offset = query
        .get("offset")
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(0);

    let db = match Database::open(&ctx.cfg.db_path()) {
        Ok(d) => d,
        Err(e) => {
            return write_json(
                stream,
                500,
                &serde_json::json!({ "ok": false, "error": e.to_string() }).to_string(),
            );
        }
    };

    let all = match MediaItemRepo::list(db.conn(), None) {
        Ok(v) => v,
        Err(e) => {
            return write_json(
                stream,
                500,
                &serde_json::json!({ "ok": false, "error": e.to_string() }).to_string(),
            );
        }
    };
    let q_low = q.to_lowercase();
    let filtered: Vec<_> = all
        .into_iter()
        .filter(|it| {
            if q_low.is_empty() {
                return true;
            }
            it.title.to_lowercase().contains(&q_low)
                || it
                    .title_origin
                    .as_deref()
                    .map(|s| s.to_lowercase().contains(&q_low))
                    .unwrap_or(false)
                || it
                    .external_code
                    .as_deref()
                    .map(|s| s.to_lowercase().contains(&q_low))
                    .unwrap_or(false)
        })
        .collect();
    let total = filtered.len();
    let page: Vec<serde_json::Value> = filtered
        .into_iter()
        .skip(offset)
        .take(limit)
        .map(|it| {
            serde_json::json!({
                "id": it.id.as_str(),
                "title": it.title,
                "external_code": it.external_code,
                "year": it.year,
                "duration_ms": it.duration_ms,
                "poster_id": it.poster_id,
            })
        })
        .collect();

    let body = serde_json::json!({
        "ok": true,
        "total": total,
        "offset": offset,
        "limit": limit,
        "items": page,
    })
    .to_string();
    write_json(stream, 200, &body)
}

fn handle_item_detail(stream: &mut TcpStream, ctx: &SharedCtx, id: &str) -> std::io::Result<()> {
    let db = match Database::open(&ctx.cfg.db_path()) {
        Ok(d) => d,
        Err(e) => {
            return write_json(
                stream,
                500,
                &serde_json::json!({ "ok": false, "error": e.to_string() }).to_string(),
            );
        }
    };
    let item_id = cinema_domain::model::ItemId(id.to_string());
    let Some(item) = MediaItemRepo::get(db.conn(), &item_id).ok().flatten() else {
        return write_json(stream, 404, r#"{"ok":false,"error":"item not found"}"#);
    };
    let progress = PlaybackRepo::get(db.conn(), &item_id).ok().flatten();
    let tags: Vec<String> = ItemTagRepo::of_item(db.conn(), &item_id)
        .unwrap_or_default()
        .into_values()
        .flatten()
        .collect();
    let curve = EnergyCurveRepo::get(db.conn(), id).ok().flatten();

    let body = serde_json::json!({
        "ok": true,
        "id": item.id.as_str(),
        "title": item.title,
        "original_title": item.title_origin,
        "external_code": item.external_code,
        "year": item.year,
        "overview": item.overview,
        "duration_ms": item.duration_ms,
        "position_ms": progress.as_ref().map(|p| p.position_ms),
        "tags": tags,
        "peak_ms": curve.as_ref().map(|c| c.peak_ms),
        "energy_buckets": curve.map(|c| c.buckets),
    })
    .to_string();
    write_json(stream, 200, &body)
}

fn handle_thumb(stream: &mut TcpStream, ctx: &SharedCtx, id: &str) -> std::io::Result<()> {
    let safe_id = sanitize_segment(id);
    // 1. 优先读已生成的 WebP 缩略图
    let thumb_path = ctx.cfg.data_dir.join("thumbs").join(format!("{safe_id}.webp"));
    if let Ok(bytes) = std::fs::read(&thumb_path) {
        return write_raw(
            stream,
            200,
            "OK",
            "image/webp",
            &bytes,
            &[("Cache-Control", "public, max-age=86400")],
        );
    }
    // 2. 回退到 posters 目录
    let poster_stem = Database::open(&ctx.cfg.db_path())
        .ok()
        .and_then(|db| {
            MediaItemRepo::get(db.conn(), &cinema_domain::model::ItemId(id.to_string()))
                .ok()
                .flatten()
        })
        .and_then(|it| it.poster_id)
        .map(|p| sanitize_segment(&p))
        .unwrap_or(safe_id);

    for (ext, mime) in [
        ("webp", "image/webp"),
        ("jpg", "image/jpeg"),
        ("jpeg", "image/jpeg"),
        ("png", "image/png"),
    ] {
        let p = ctx.cfg.data_dir.join("posters").join(format!("{poster_stem}.{ext}"));
        if let Ok(bytes) = std::fs::read(&p) {
            return write_raw(
                stream,
                200,
                "OK",
                mime,
                &bytes,
                &[("Cache-Control", "public, max-age=86400")],
            );
        }
    }
    write_json(stream, 404, r#"{"ok":false,"error":"thumbnail not found"}"#)
}

fn handle_stream(
    stream: &mut TcpStream,
    ctx: &SharedCtx,
    id: &str,
    headers: &HashMap<String, String>,
    head_only: bool,
) -> std::io::Result<()> {
    let db = match Database::open(&ctx.cfg.db_path()) {
        Ok(d) => d,
        Err(e) => {
            return write_json(
                stream,
                500,
                &serde_json::json!({ "ok": false, "error": e.to_string() }).to_string(),
            );
        }
    };
    let item_id = cinema_domain::model::ItemId(id.to_string());
    let Some(item) = MediaItemRepo::get(db.conn(), &item_id).ok().flatten() else {
        return write_json(stream, 404, r#"{"ok":false,"error":"item not found"}"#);
    };
    let Some(src) = MediaSourceRepo::get(db.conn(), &item.source_id)
        .ok()
        .flatten()
    else {
        return write_json(stream, 404, r#"{"ok":false,"error":"source not found"}"#);
    };
    if src.kind != SourceKind::LocalFolder {
        return write_json(
            stream,
            400,
            r#"{"ok":false,"error":"only local folder media can be streamed via LAN server"}"#,
        );
    }
    let Some(rel) = item.rel_path.as_deref() else {
        return write_json(stream, 404, r#"{"ok":false,"error":"missing file path"}"#);
    };
    let file_path = Path::new(&src.location).join(rel);
    let mut file = match File::open(&file_path) {
        Ok(f) => f,
        Err(_) => return write_json(stream, 404, r#"{"ok":false,"error":"media file not found"}"#),
    };
    let total_len = file.metadata()?.len();
    let mime = video_mime_for(&file_path);

    let range = headers
        .get("range")
        .and_then(|r| parse_byte_range(r, total_len));

    let (status, status_text, start, end) = match range {
        Some((s, e)) => (206u16, "Partial Content", s, e),
        None => (200u16, "OK", 0, total_len.saturating_sub(1)),
    };
    let chunk_len = if total_len == 0 { 0 } else { end - start + 1 };

    let mut head = format!(
        "HTTP/1.1 {status} {status_text}\r\n\
         Content-Type: {mime}\r\n\
         Accept-Ranges: bytes\r\n\
         Content-Length: {chunk_len}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Connection: close\r\n"
    );
    if status == 206 {
        head.push_str(&format!(
            "Content-Range: bytes {start}-{end}/{total_len}\r\n"
        ));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if head_only || chunk_len == 0 {
        return stream.flush();
    }

    file.seek(SeekFrom::Start(start))?;
    let mut remaining = chunk_len;
    let mut buf = [0u8; 64 * 1024];
    while remaining > 0 {
        let to_read = (remaining as usize).min(buf.len());
        let n = file.read(&mut buf[..to_read])?;
        if n == 0 {
            break;
        }
        if stream.write_all(&buf[..n]).is_err() {
            break;
        }
        remaining -= n as u64;
    }
    let _ = stream.flush();
    Ok(())
}

fn handle_remote(stream: &mut TcpStream, ctx: &SharedCtx, body: &[u8]) -> std::io::Result<()> {
    if !ctx.cfg.allow_remote {
        return write_json(
            stream,
            403,
            r#"{"ok":false,"error":"remote control disabled"}"#,
        );
    }
    let Some(handler) = &ctx.remote_handler else {
        return write_json(
            stream,
            501,
            r#"{"ok":false,"error":"headless NAS mode has no desktop player attached"}"#,
        );
    };
    let cmd: RemoteCommand = match serde_json::from_slice(body) {
        Ok(c) => c,
        Err(e) => {
            return write_json(
                stream,
                400,
                &serde_json::json!({ "ok": false, "error": format!("invalid json: {e}") })
                    .to_string(),
            );
        }
    };
    handler(cmd);
    write_json(stream, 200, r#"{"ok":true}"#)
}

fn parse_byte_range(header: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = header.trim().strip_prefix("bytes=")?;
    let first = spec.split(',').next()?.trim();
    let (s_str, e_str) = first.split_once('-')?;
    if s_str.is_empty() {
        let suffix: u64 = e_str.parse().ok()?;
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = s_str.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if e_str.is_empty() {
        total - 1
    } else {
        e_str.parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

fn video_mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("mp4" | "m4v") => "video/mp4",
        Some("webm") => "video/webm",
        Some("mkv") => "video/x-matroska",
        Some("mov") => "video/quicktime",
        Some("ts" | "m2ts") => "video/mp2t",
        Some("avi") => "video/x-msvideo",
        _ => "application/octet-stream",
    }
}

fn sanitize_segment(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
        .collect()
}

fn parse_query(qs: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for pair in qs.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        map.insert(url_decode(k), url_decode(v));
    }
    map
}

fn url_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(h), Some(l)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((h << 4) | l);
                    i += 3;
                    continue;
                }
                out.push(b'%');
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn write_json(stream: &mut TcpStream, status: u16, json: &str) -> std::io::Result<()> {
    let text = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        _ => "Error",
    };
    write_raw(
        stream,
        status,
        text,
        "application/json; charset=utf-8",
        json.as_bytes(),
        &[],
    )
}

fn write_raw(
    stream: &mut TcpStream,
    status: u16,
    status_text: &str,
    content_type: &str,
    body: &[u8],
    extra_headers: &[(&str, &str)],
) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {status} {status_text}\r\n\
         Content-Type: {content_type}\r\n\
         Content-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Headers: Content-Type, X-Cinema-Pin, Authorization\r\n\
         Access-Control-Allow-Methods: GET, POST, HEAD, OPTIONS\r\n\
         Connection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes())?;
    if !body.is_empty() {
        stream.write_all(body)?;
    }
    stream.flush()
}

#[cfg(test)]
mod tests {
    use super::*;
    use cinema_domain::model::{ItemId, MediaItem, MediaSource, SourceId, SourceState};
    use std::sync::Mutex;

    fn http_req(port: u16, raw: &str) -> String {
        let mut s = TcpStream::connect(("127.0.0.1", port)).expect("connect");
        s.write_all(raw.as_bytes()).unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        resp
    }

    #[test]
    fn lan_server_serves_health_items_range_stream_and_pin_remote() {
        let tmp = std::env::temp_dir().join(format!(
            "cinema-server-test-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let video_path = tmp.join("sample.mp4");
        std::fs::write(&video_path, b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ").unwrap();

        let db = Database::open(&tmp.join("cinema.db")).unwrap();
        db.migrate().unwrap();
        let sid = SourceId("src-lan".into());
        MediaSourceRepo::upsert(
            db.conn(),
            &MediaSource {
                id: sid.clone(),
                kind: SourceKind::LocalFolder,
                name: "Test".into(),
                location: tmp.to_string_lossy().into_owned(),
                exclude_rules: None,
                state: SourceState::Idle,
                last_scan_at: None,
            },
        )
        .unwrap();
        let mut item = MediaItem::pending_fill(ItemId("it-lan-1".into()), sid, "测试电影");
        item.stable_key = "lan-key-1".into();
        item.rel_path = Some("sample.mp4".into());
        MediaItemRepo::upsert(db.conn(), &item).unwrap();
        drop(db);

        let received = Arc::new(Mutex::new(Vec::<RemoteCommand>::new()));
        let rec_clone = received.clone();
        let handle = start_server(
            LanServerConfig {
                bind_addr: "127.0.0.1".into(),
                port: 0,
                pin: Some("4242".into()),
                data_dir: tmp.clone(),
                allow_remote: true,
            },
            Some(Arc::new(move |cmd| {
                rec_clone.lock().unwrap().push(cmd);
            })),
        )
        .expect("start server");

        let health = http_req(
            handle.port,
            "GET /api/health HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(health.contains("200 OK") && health.contains("\"total_items\":1"));

        // 无 PIN 应返回 401
        let unauth = http_req(
            handle.port,
            "GET /api/items HTTP/1.1\r\nHost: localhost\r\n\r\n",
        );
        assert!(unauth.contains("401 Unauthorized"));

        // 带 PIN Range 请求应返回 206 Partial Content 且精确切片
        let range = http_req(
            handle.port,
            "GET /api/stream/it-lan-1?pin=4242 HTTP/1.1\r\nHost: localhost\r\nRange: bytes=0-9\r\n\r\n",
        );
        assert!(range.contains("206 Partial Content"), "got: {range}");
        assert!(range.ends_with("0123456789"), "got: {range}");

        // 遥控器指令应触发回调
        let payload = r#"{"action":"play_pause","value":null}"#;
        let remote = http_req(
            handle.port,
            &format!(
                "POST /api/remote HTTP/1.1\r\nHost: localhost\r\nX-Cinema-Pin: 4242\r\nContent-Length: {}\r\n\r\n{}",
                payload.len(),
                payload
            ),
        );
        assert!(remote.contains("200 OK"), "got: {remote}");
        assert_eq!(received.lock().unwrap().len(), 1);
        assert_eq!(received.lock().unwrap()[0].action, "play_pause");

        handle.stop();
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
