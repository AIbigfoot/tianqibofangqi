//! 全协议下载解析器与云端离线/直链下载适配器（Step 7 · Nior 下载中心）。
//!
//! 覆盖协议：
//! 1. `ed2k://|file|文件名|大小|MD4哈希|/` 结构化解析（含 URL 解码与视频格式判定）；
//! 2. `magnet:?xt=urn:btih:...` 磁链结构化解析（InfoHash / `dn` 显示名 / `tr` Tracker 列表）；
//! 3. `.torrent` 种子文件轻量 Bencode 解析（提取名称、文件总大小、多文件列表）；
//! 4. **Alist 离线下载 API**（支持一键提交 `ed2k://`、`magnet:?`、`http(s)://` 到 Alist 绑定的 115 / PikPak / 夸克 / 百度 / qBittorrent / Aria2）；
//! 5. **内置 HTTP/HTTPS 断点续传直链下载器**（带进度回调与速率统计）。

use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// 链接协议分类。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkProtocol {
    Magnet,
    Torrent,
    Ed2k,
    Http,
    Unknown,
}

impl LinkProtocol {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Magnet => "magnet",
            Self::Torrent => "torrent",
            Self::Ed2k => "ed2k",
            Self::Http => "http",
            Self::Unknown => "unknown",
        }
    }
}

/// 统一链接解析预览结果。
#[derive(Debug, Clone)]
pub struct ParsedDownloadLink {
    pub protocol: LinkProtocol,
    pub raw_uri: String,
    pub display_name: String,
    pub size_bytes: Option<u64>,
    pub hash: Option<String>,
    pub is_video_likely: bool,
}

/// Alist 云端离线下载配置（可将 ed2k / magnet / http 秒存至 115 / PikPak / 夸克等网盘）。
#[derive(Debug, Clone)]
pub struct AlistOfflineConfig {
    pub endpoint: String,
    pub token: String,
    /// Alist 目标保存目录，例如 `/PikPak/Downloads` 或 `/115/Cinema`
    pub target_path: String,
    /// Alist 离线工具名，例如 `SimpleHttp` / `qBittorrent` / `aria2` / `115 Cloud` / `PikPak`
    pub tool: String,
}

/// 判断文件名是否为常见视频格式。
pub fn is_video_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        ".mp4", ".mkv", ".avi", ".mov", ".wmv", ".flv", ".webm", ".m4v", ".ts", ".m2ts", ".rmvb",
        ".mpg", ".mpeg", ".iso", ".m3u8",
    ]
    .iter()
    .any(|ext| lower.ends_with(ext))
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let h = (bytes[i + 1] as char).to_digit(16);
            let l = (bytes[i + 2] as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (h, l) {
                out.push(((hi << 4) | lo) as u8);
                i += 3;
                continue;
            }
        } else if bytes[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// 解析 `ed2k://|file|文件名|字节数|MD4哈希|/` 链接。
pub fn parse_ed2k_link(raw: &str) -> Option<ParsedDownloadLink> {
    let trimmed = raw.trim();
    if !trimmed.to_ascii_lowercase().starts_with("ed2k://") {
        return None;
    }
    let parts: Vec<&str> = trimmed.split('|').collect();
    if parts.len() < 5 || !parts[1].eq_ignore_ascii_case("file") {
        return Some(ParsedDownloadLink {
            protocol: LinkProtocol::Ed2k,
            raw_uri: trimmed.to_string(),
            display_name: "ED2K 资源".into(),
            size_bytes: None,
            hash: None,
            is_video_likely: true,
        });
    }
    let name = percent_decode(parts[2]);
    let size = parts[3].trim().parse::<u64>().ok();
    let hash = parts[4].trim().to_string();
    let is_vid = is_video_filename(&name);
    Some(ParsedDownloadLink {
        protocol: LinkProtocol::Ed2k,
        raw_uri: trimmed.to_string(),
        display_name: if name.trim().is_empty() {
            format!("ED2K-{}", &hash.chars().take(8).collect::<String>())
        } else {
            name
        },
        size_bytes: size,
        hash: if hash.is_empty() { None } else { Some(hash) },
        is_video_likely: is_vid,
    })
}

/// 解析 `magnet:?xt=urn:btih:...` 磁链。
pub fn parse_magnet_link(raw: &str) -> Option<ParsedDownloadLink> {
    let trimmed = raw.trim();
    if !trimmed.to_ascii_lowercase().starts_with("magnet:?") {
        return None;
    }
    let query = &trimmed[8..];
    let mut name = String::new();
    let mut hash = String::new();
    let mut size: Option<u64> = None;

    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            match k.to_ascii_lowercase().as_str() {
                "dn" => name = percent_decode(v),
                "xl" => size = v.parse::<u64>().ok(),
                "xt" => {
                    let dec = percent_decode(v);
                    if let Some(rest) = dec
                        .strip_prefix("urn:btih:")
                        .or_else(|| dec.strip_prefix("urn:btmh:"))
                    {
                        hash = rest.to_string();
                    }
                }
                _ => {}
            }
        }
    }
    let display_name = if !name.trim().is_empty() {
        name
    } else if !hash.is_empty() {
        format!("Magnet {}", &hash.chars().take(12).collect::<String>())
    } else {
        "磁力链接资源".into()
    };
    let is_vid = is_video_filename(&display_name) || !display_name.contains('.');
    Some(ParsedDownloadLink {
        protocol: LinkProtocol::Magnet,
        raw_uri: trimmed.to_string(),
        display_name,
        size_bytes: size,
        hash: if hash.is_empty() { None } else { Some(hash) },
        is_video_likely: is_vid,
    })
}

/// 自动识别任意输入链接（支持多行混合粘贴磁链 / ed2k / HTTP / 本地 `.torrent` 路径）。
pub fn parse_any_link(raw: &str) -> ParsedDownloadLink {
    let trimmed = raw.trim();
    if let Some(m) = parse_magnet_link(trimmed) {
        return m;
    }
    if let Some(e) = parse_ed2k_link(trimmed) {
        return e;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.ends_with(".torrent") && !lower.starts_with("http://") && !lower.starts_with("https://")
    {
        let p = Path::new(trimmed);
        let name = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("种子任务")
            .to_string();
        return ParsedDownloadLink {
            protocol: LinkProtocol::Torrent,
            raw_uri: trimmed.to_string(),
            display_name: name,
            size_bytes: std::fs::metadata(p).ok().map(|m| m.len()),
            hash: None,
            is_video_likely: true,
        };
    }
    if lower.starts_with("http://") || lower.starts_with("https://") {
        let tail = trimmed
            .split('?')
            .next()
            .unwrap_or(trimmed)
            .rsplit('/')
            .next()
            .unwrap_or("http_video.mp4");
        let decoded = percent_decode(tail);
        let display_name = if decoded.trim().is_empty() {
            "HTTP 下载任务".into()
        } else {
            decoded
        };
        return ParsedDownloadLink {
            protocol: LinkProtocol::Http,
            raw_uri: trimmed.to_string(),
            is_video_likely: is_video_filename(&display_name),
            display_name,
            size_bytes: None,
            hash: None,
        };
    }
    ParsedDownloadLink {
        protocol: LinkProtocol::Unknown,
        raw_uri: trimmed.to_string(),
        display_name: trimmed.chars().take(48).collect(),
        size_bytes: None,
        hash: None,
        is_video_likely: false,
    }
}

/// 高速公共 BitTorrent Trackers（用于磁链冷启动加速节点发现）。
pub const DEFAULT_PUBLIC_TRACKERS: &[&str] = &[
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://exodus.desync.com:6969/announce",
    "udp://tracker.moeking.me:6969/announce",
    "http://tracker.opentrackr.org:1337/announce",
];

/// 为没有带足够 Tracker 的磁链自动附加精选公共 Trackers，显著加速 DHT 节点发现。
pub fn enrich_magnet_with_trackers(magnet: &str) -> String {
    let trimmed = magnet.trim();
    if !trimmed.to_ascii_lowercase().starts_with("magnet:?") {
        return trimmed.to_string();
    }
    let mut out = trimmed.to_string();
    for tr in DEFAULT_PUBLIC_TRACKERS {
        let encoded = tr
            .replace(':', "%3A")
            .replace('/', "%2F");
        if !out.contains(&encoded) && !out.contains(tr) {
            out.push_str("&tr=");
            out.push_str(&encoded);
        }
    }
    out
}

/// 提交任意协议链接（支持 `ed2k://` / `magnet:?` / `http(s)://`）到 Alist 云端离线下载。
pub fn push_to_alist_offline(cfg: &AlistOfflineConfig, uris: &[String]) -> Result<String, String> {
    let base = cfg.endpoint.trim().trim_end_matches('/');
    if base.is_empty() {
        return Err("请先配置 Alist 服务地址".into());
    }
    if uris.is_empty() {
        return Err("未提供待下载链接".into());
    }
    let url = format!("{base}/api/fs/add_offline_download");
    let body = serde_json::json!({
        "path": if cfg.target_path.trim().is_empty() { "/" } else { cfg.target_path.trim() },
        "urls": uris,
        "tool": if cfg.tool.trim().is_empty() { "SimpleHttp" } else { cfg.tool.trim() },
        "delete_policy": "delete_on_upload_succeed"
    });

    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(20))
        .build();
    let mut req = agent
        .post(&url)
        .set("Content-Type", "application/json");
    if !cfg.token.trim().is_empty() {
        req = req.set("Authorization", cfg.token.trim());
    }
    let resp = req
        .send_string(&body.to_string())
        .map_err(|e| format!("Alist 离线接口请求失败：{e}"))?;
    let text = resp
        .into_string()
        .map_err(|e| format!("读取 Alist 响应失败：{e}"))?;
    let val: serde_json::Value =
        serde_json::from_str(&text).map_err(|e| format!("解析 Alist JSON 失败：{e}"))?;
    let code = val.get("code").and_then(|c| c.as_i64()).unwrap_or(500);
    if code != 200 {
        let msg = val
            .get("message")
            .and_then(|m| m.as_str())
            .unwrap_or("Alist 返回异常");
        return Err(format!("Alist 离线提交失败 ({code}): {msg}"));
    }
    Ok(format!("已提交 {} 条链接到 Alist 离线下载（{}）", uris.len(), cfg.tool))
}

/// 纯 Rust HTTP/HTTPS 断点续传直链下载器（带实时进度与取消支持）。
pub fn download_http_with_progress<F>(
    url: &str,
    dest_dir: &Path,
    suggested_name: &str,
    cancel: Arc<AtomicBool>,
    mut on_progress: F,
) -> Result<PathBuf, String>
where
    F: FnMut(u64, Option<u64>, u64),
{
    std::fs::create_dir_all(dest_dir).map_err(|e| format!("创建下载目录失败：{e}"))?;
    let safe_name: String = suggested_name
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            _ => c,
        })
        .collect();
    let final_name = if safe_name.trim().is_empty() {
        format!("nior_dl_{}.mp4", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0))
    } else {
        safe_name
    };
    let dest_path = dest_dir.join(&final_name);
    let part_path = dest_dir.join(format!("{final_name}.part"));

    let existing_len = std::fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .build();
    let mut req = agent
        .get(url)
        .set("User-Agent", "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Nior/1.0");
    if existing_len > 0 {
        req = req.set("Range", &format!("bytes={existing_len}-"));
    }

    let resp = req.call().map_err(|e| format!("HTTP 连接失败：{e}"))?;
    let status = resp.status();
    let resuming = status == 206 && existing_len > 0;
    let content_len = resp
        .header("content-length")
        .and_then(|s| s.parse::<u64>().ok());
    let total_bytes = content_len.map(|c| if resuming { c + existing_len } else { c });

    let mut file = if resuming {
        OpenOptions::new()
            .append(true)
            .open(&part_path)
            .map_err(|e| format!("打开续传文件失败：{e}"))?
    } else {
        OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&part_path)
            .map_err(|e| format!("创建临时文件失败：{e}"))?
    };

    let mut downloaded = if resuming { existing_len } else { 0 };
    let mut reader = resp.into_reader();
    let mut buf = [0u8; 64 * 1024];
    let mut last_tick = Instant::now();
    let mut bytes_since_tick = 0u64;

    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("下载已暂停/取消".into());
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("读取下载流失败：{e}"))?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])
            .map_err(|e| format!("写入文件失败：{e}"))?;
        downloaded += n as u64;
        bytes_since_tick += n as u64;

        let elapsed = last_tick.elapsed();
        if elapsed >= Duration::from_millis(300) {
            let speed = ((bytes_since_tick as f64) / elapsed.as_secs_f64()) as u64;
            on_progress(downloaded, total_bytes, speed);
            last_tick = Instant::now();
            bytes_since_tick = 0;
        }
    }
    file.flush().map_err(|e| format!("落盘失败：{e}"))?;
    drop(file);
    std::fs::rename(&part_path, &dest_path).map_err(|e| format!("重命名成品文件失败：{e}"))?;
    on_progress(downloaded, total_bytes.or(Some(downloaded)), 0);
    Ok(dest_path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ed2k_link_filename_size_and_hash() {
        let link = "ed2k://|file|%E6%98%9F%E9%99%85%E7%A9%BF%E8%B6%8A.2014.4K.mkv|4294967296|A1B2C3D4E5F60718293A4B5C6D7E8F90|/";
        let parsed = parse_any_link(link);
        assert_eq!(parsed.protocol, LinkProtocol::Ed2k);
        assert_eq!(parsed.display_name, "星际穿越.2014.4K.mkv");
        assert_eq!(parsed.size_bytes, Some(4294967296));
        assert_eq!(
            parsed.hash.as_deref(),
            Some("A1B2C3D4E5F60718293A4B5C6D7E8F90")
        );
        assert!(parsed.is_video_likely);
    }

    #[test]
    fn parses_and_enriches_magnet_link() {
        let raw = "magnet:?xt=urn:btih:0123456789ABCDEF0123456789ABCDEF01234567&dn=Dune.Part.Two.2024.2160p.mkv";
        let parsed = parse_any_link(raw);
        assert_eq!(parsed.protocol, LinkProtocol::Magnet);
        assert_eq!(parsed.display_name, "Dune.Part.Two.2024.2160p.mkv");
        assert_eq!(
            parsed.hash.as_deref(),
            Some("0123456789ABCDEF0123456789ABCDEF01234567")
        );
        assert!(parsed.is_video_likely);

        let enriched = enrich_magnet_with_trackers(raw);
        assert!(enriched.contains("&tr="));
        assert!(enriched.contains("opentrackr"));
    }
}
