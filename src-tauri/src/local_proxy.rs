//! 本地回环流式代理与油猴脚本 RPC 服务（Step 5 · 仅监听 `127.0.0.1`）：
//! 1. `GET /stream/<token>`：HTTP Range 透明流式转发（支持自定义请求头与系统代理），
//!    让 `libmpv` 实现在线视频**不落盘秒开与任意拖动**；
//! 2. `POST /rpc/push`（Bearer Token 鉴权）：接收浏览器油猴脚本推送的 URL / 番号，
//!    通过 `cinema://userscript-push` 事件实时推送到桌面端触发导入或播放。

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::Value;
use tauri::{AppHandle, Emitter};

#[derive(Clone)]
struct StreamTarget {
    url: String,
    headers: Vec<(String, String)>,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub struct UserscriptPushEvent {
    pub url: String,
    pub title: String,
    pub action: String,
}

pub struct LocalProxyRuntime {
    pub port: u16,
    pub rpc_token: String,
    streams: Arc<Mutex<HashMap<String, StreamTarget>>>,
}

static RUNTIME: OnceLock<Arc<LocalProxyRuntime>> = OnceLock::new();

/// 启动仅限 `127.0.0.1` 的本地流式代理与油猴 RPC 服务（进程内单例）。
pub fn start_local_proxy(app: AppHandle) -> Option<Arc<LocalProxyRuntime>> {
    if let Some(existing) = RUNTIME.get() {
        return Some(Arc::clone(existing));
    }
    let listener = TcpListener::bind("127.0.0.1:0").ok()?;
    let port = listener.local_addr().ok()?.port();
    let rpc_token = make_token("rpc");
    let streams = Arc::new(Mutex::new(HashMap::new()));
    let rt = Arc::new(LocalProxyRuntime {
        port,
        rpc_token: rpc_token.clone(),
        streams: Arc::clone(&streams),
    });
    let _ = RUNTIME.set(Arc::clone(&rt));

    std::thread::spawn(move || {
        for incoming in listener.incoming() {
            let Ok(stream) = incoming else { continue };
            let app_c = app.clone();
            let streams_c = Arc::clone(&streams);
            let token_c = rpc_token.clone();
            std::thread::spawn(move || {
                handle_conn(stream, &app_c, &streams_c, &token_c);
            });
        }
    });

    println!("[流式代理] 127.0.0.1:{port} 已启动（支持 Range 直播与油猴 RPC）");
    Some(rt)
}

pub fn local_proxy_info() -> Option<(u16, String)> {
    RUNTIME.get().map(|r| (r.port, r.rpc_token.clone()))
}

/// 注册一条远程流地址，返回本机 `http://127.0.0.1:<port>/stream/<token>` 供 `libmpv` 秒开。
pub fn register_stream(url: String, headers: Vec<(String, String)>) -> Option<String> {
    let rt = RUNTIME.get()?;
    let token = make_token("st");
    if let Ok(mut map) = rt.streams.lock() {
        if map.len() > 200 {
            map.clear();
        }
        map.insert(token.clone(), StreamTarget { url, headers });
    }
    Some(format!("http://127.0.0.1:{}/stream/{token}", rt.port))
}

/// 生成预填本机端口与鉴权 Token 的 Tampermonkey / Violentmonkey 油猴脚本。
pub fn generate_userscript(port: u16, token: &str) -> String {
    format!(
        r#"// ==UserScript==
// @name         AI Cinema 一键推送助手
// @namespace    https://github.com/AIbigfoot/tianqibofangqi
// @version      0.8.0
// @description  在任意网页一键将当前视频页 URL 或选中的番号推送到本地 AI 智能家庭影院
// @match        *://*/*
// @grant        GM_xmlhttpRequest
// @connect      127.0.0.1
// ==/UserScript==

(function() {{
  'use strict';
  const ENDPOINT = 'http://127.0.0.1:{port}/rpc/push';
  const TOKEN = '{token}';

  const btn = document.createElement('button');
  btn.textContent = '🎬 发送到 AI 影院';
  Object.assign(btn.style, {{
    position: 'fixed',
    right: '18px',
    bottom: '22px',
    zIndex: 999999,
    padding: '8px 14px',
    borderRadius: '999px',
    border: '1px solid rgba(255,255,255,0.2)',
    background: 'rgba(18, 24, 38, 0.88)',
    color: '#eef2ff',
    fontSize: '12px',
    fontWeight: '600',
    cursor: 'pointer',
    boxShadow: '0 8px 24px rgba(0,0,0,0.45)',
  }});

  btn.addEventListener('click', () => {{
    const selected = (window.getSelection && window.getSelection().toString().trim()) || '';
    const payload = JSON.stringify({{
      url: selected && /^https?:\/\//i.test(selected) ? selected : window.location.href,
      title: selected || document.title || '',
      action: 'import',
    }});
    btn.textContent = '发送中…';
    GM_xmlhttpRequest({{
      method: 'POST',
      url: ENDPOINT,
      headers: {{
        'Content-Type': 'application/json',
        'Authorization': 'Bearer ' + TOKEN,
      }},
      data: payload,
      onload: (res) => {{
        btn.textContent = res.status === 200 ? '✓ 已发送到影院' : '发送失败';
        setTimeout(() => (btn.textContent = '🎬 发送到 AI 影院'), 2000);
      }},
      onerror: () => {{
        btn.textContent = '影院未启动';
        setTimeout(() => (btn.textContent = '🎬 发送到 AI 影院'), 2000);
      }},
    }});
  }});

  document.body.appendChild(btn);
}})();
"#
    )
}

fn handle_conn(
    mut stream: TcpStream,
    app: &AppHandle,
    streams: &Mutex<HashMap<String, StreamTarget>>,
    rpc_token: &str,
) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(10)));
    let Ok(cloned) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(cloned);
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let parts: Vec<&str> = req_line.split_whitespace().collect();
    if parts.len() < 2 {
        return;
    }
    let method = parts[0];
    let path = parts[1];

    let mut headers: HashMap<String, String> = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            break;
        }
        if let Some((k, v)) = trimmed.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    if method == "OPTIONS" {
        let _ = write_simple(&mut stream, "204 No Content", "text/plain", b"");
        return;
    }

    if method == "POST" && path == "/rpc/push" {
        let expected = format!("Bearer {rpc_token}");
        if headers.get("authorization").map(String::as_str) != Some(expected.as_str()) {
            let _ = write_simple(&mut stream, "401 Unauthorized", "application/json", br#"{"ok":false,"error":"unauthorized"}"#);
            return;
        }
        let content_len: usize = headers
            .get("content-length")
            .and_then(|v| v.parse().ok())
            .unwrap_or(0)
            .min(64 * 1024);
        let mut body = vec![0u8; content_len];
        if reader.read_exact(&mut body).is_err() {
            let _ = write_simple(&mut stream, "400 Bad Request", "application/json", br#"{"ok":false}"#);
            return;
        }
        let val: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        let url = val.get("url").and_then(Value::as_str).unwrap_or("").trim().to_owned();
        let title = val.get("title").and_then(Value::as_str).unwrap_or("").trim().to_owned();
        let action = val
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("import")
            .to_owned();
        if url.is_empty() {
            let _ = write_simple(&mut stream, "400 Bad Request", "application/json", br#"{"ok":false,"error":"empty url"}"#);
            return;
        }
        let _ = app.emit(
            "cinema://userscript-push",
            UserscriptPushEvent { url, title, action },
        );
        let _ = write_simple(&mut stream, "200 OK", "application/json", br#"{"ok":true}"#);
        return;
    }

    if (method == "GET" || method == "HEAD") && path.starts_with("/stream/") {
        let token = path.trim_start_matches("/stream/").split('?').next().unwrap_or("");
        let target = streams.lock().ok().and_then(|m| m.get(token).cloned());
        let Some(target) = target else {
            let _ = write_simple(&mut stream, "404 Not Found", "text/plain", b"stream not found");
            return;
        };
        proxy_stream(&mut stream, method, &target, headers.get("range").map(String::as_str));
        return;
    }

    let _ = write_simple(&mut stream, "404 Not Found", "text/plain", b"not found");
}

fn proxy_stream(
    client: &mut TcpStream,
    method: &str,
    target: &StreamTarget,
    range: Option<&str>,
) {
    let mut builder = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(15))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/128.0.0.0 Safari/537.36");
    if let Some(proxy_url) = cinema_adapters::websearch::detect_system_proxy() {
        if let Ok(proxy) = ureq::Proxy::new(&proxy_url) {
            builder = builder.proxy(proxy);
        }
    }
    let agent = builder.build();
    let mut req = if method == "HEAD" {
        agent.head(&target.url)
    } else {
        agent.get(&target.url)
    };
    if let Some(r) = range {
        req = req.set("Range", r);
    }
    for (k, v) in &target.headers {
        req = req.set(k, v);
    }

    let resp = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::Status(_, r)) => r,
        Err(_) => {
            let _ = write_simple(client, "502 Bad Gateway", "text/plain", b"upstream error");
            return;
        }
    };

    let status = resp.status();
    let status_text = resp.status_text();
    let mut head = format!("HTTP/1.1 {status} {status_text}\r\n");
    for name in ["Content-Type", "Content-Length", "Content-Range", "Accept-Ranges"] {
        if let Some(val) = resp.header(name) {
            head.push_str(&format!("{name}: {val}\r\n"));
        }
    }
    if resp.header("Accept-Ranges").is_none() {
        head.push_str("Accept-Ranges: bytes\r\n");
    }
    head.push_str("Connection: close\r\n\r\n");

    if client.write_all(head.as_bytes()).is_err() || method == "HEAD" {
        return;
    }
    let mut upstream = resp.into_reader();
    let mut buf = [0u8; 64 * 1024];
    loop {
        match upstream.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if client.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

fn write_simple(stream: &mut TcpStream, status: &str, mime: &str, body: &[u8]) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 {status}\r\n\
         Content-Type: {mime}\r\n\
         Content-Length: {}\r\n\
         Access-Control-Allow-Origin: *\r\n\
         Access-Control-Allow-Headers: Content-Type, Authorization\r\n\
         Access-Control-Allow-Methods: GET, POST, OPTIONS\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    stream.flush()
}

fn make_token(prefix: &str) -> String {
    use sha2::{Digest, Sha256};
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let mut h = Sha256::new();
    h.update(prefix.as_bytes());
    h.update(nanos.to_le_bytes());
    h.update(std::process::id().to_le_bytes());
    let hex: String = h.finalize().iter().take(12).map(|b| format!("{b:02x}")).collect();
    format!("{prefix}-{hex}")
}
