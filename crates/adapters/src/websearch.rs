//! 代理感知多引擎联网检索（Step 3）：
//! 取代旧版裸爬 `cn.bing.com` 的脆弱实现，统一读取系统代理并支持多引擎切换：
//! - `auto`（默认）：DuckDuckGo HTML → Bing 自动回退；
//! - `tavily`：Tavily Search JSON API（高稳定、无反爬）；
//! - `searxng`：自托管 SearXNG JSON 接口；
//! - `duckduckgo` / `bing`：指定网页摘要源。

use std::io::Read;
use std::sync::{OnceLock, RwLock};
use std::time::Duration;

use scraper::{Html, Selector};
use serde_json::{json, Value};

use cinema_domain::error::{PortError, Result};

const USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) \
     Chrome/128.0.0.0 Safari/537.36";
const MAX_HTML: u64 = 1024 * 1024;
const MAX_SNIPPETS: usize = 6;
const MAX_SNIPPET_CHARS: usize = 220;

/// 联网检索配置（可由桌面端设置页热更新）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WebSearchConfig {
    /// `auto` | `duckduckgo` | `bing` | `tavily` | `searxng`
    pub engine: String,
    /// 可选自定义端点（SearXNG 基址，例如 `http://127.0.0.1:8080`）。
    pub endpoint: String,
    /// 可选 API Key（Tavily 使用）。
    pub api_key: String,
}

impl Default for WebSearchConfig {
    fn default() -> Self {
        Self {
            engine: "auto".into(),
            endpoint: String::new(),
            api_key: String::new(),
        }
    }
}

fn config_cell() -> &'static RwLock<WebSearchConfig> {
    static CELL: OnceLock<RwLock<WebSearchConfig>> = OnceLock::new();
    CELL.get_or_init(|| RwLock::new(WebSearchConfig::default()))
}

pub fn websearch_config() -> WebSearchConfig {
    config_cell()
        .read()
        .map(|g| g.clone())
        .unwrap_or_default()
}

pub fn set_websearch_config(mut cfg: WebSearchConfig) -> WebSearchConfig {
    cfg.engine = match cfg.engine.trim().to_ascii_lowercase().as_str() {
        "duckduckgo" | "ddg" => "duckduckgo".into(),
        "bing" => "bing".into(),
        "tavily" => "tavily".into(),
        "searxng" => "searxng".into(),
        _ => "auto".into(),
    };
    cfg.endpoint = cfg.endpoint.trim().trim_end_matches('/').to_owned();
    cfg.api_key = cfg.api_key.trim().to_owned();
    if let Ok(mut guard) = config_cell().write() {
        *guard = cfg.clone();
    }
    cfg
}

/// 按全局配置执行联网检索，返回「标题：摘要」资料片段；支持系统代理与多引擎自动回退。
pub fn search_snippets(query: &str, require_code: Option<&str>) -> Result<Vec<String>> {
    let cfg = websearch_config();
    search_snippets_with(&cfg, query, require_code)
}

pub fn search_snippets_with(
    cfg: &WebSearchConfig,
    query: &str,
    require_code: Option<&str>,
) -> Result<Vec<String>> {
    let query = query.trim();
    if query.is_empty() {
        return Ok(Vec::new());
    }

    let raw = match cfg.engine.as_str() {
        "tavily" if !cfg.api_key.is_empty() => search_tavily(&cfg.api_key, query)
            .or_else(|_| search_ddg(query))
            .or_else(|_| search_bing(query))?,
        "searxng" if !cfg.endpoint.is_empty() => search_searxng(&cfg.endpoint, query)
            .or_else(|_| search_ddg(query))
            .or_else(|_| search_bing(query))?,
        "duckduckgo" => search_ddg(query).or_else(|_| search_bing(query))?,
        "bing" => search_bing(query)?,
        _ => match search_ddg(query) {
            Ok(list) if !list.is_empty() => list,
            _ => search_bing(query).unwrap_or_default(),
        },
    };

    let mut snippets = raw;
    if let Some(code) = require_code
        .map(normalize_code)
        .filter(|code| !code.is_empty())
    {
        snippets.retain(|snippet| normalize_code(snippet).contains(&code));
    }
    snippets.truncate(MAX_SNIPPETS);
    Ok(snippets)
}

fn build_agent() -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(15))
        .user_agent(USER_AGENT);
    if let Some(proxy_url) = detect_system_proxy() {
        if let Ok(proxy) = ureq::Proxy::new(&proxy_url) {
            builder = builder.proxy(proxy);
        }
    }
    builder.build()
}

fn search_tavily(api_key: &str, query: &str) -> Result<Vec<String>> {
    let payload = json!({
        "api_key": api_key,
        "query": query,
        "max_results": MAX_SNIPPETS,
        "search_depth": "basic"
    })
    .to_string();
    let resp = build_agent()
        .post("https://api.tavily.com/search")
        .set("Content-Type", "application/json")
        .send_string(&payload)
        .map_err(|e| PortError::Backend(format!("Tavily 检索失败：{e}")))?;
    let mut raw = String::new();
    resp.into_reader()
        .take(MAX_HTML)
        .read_to_string(&mut raw)
        .map_err(|e| PortError::Backend(format!("读取 Tavily 响应失败：{e}")))?;
    let body: Value = serde_json::from_str(&raw)
        .map_err(|e| PortError::Backend(format!("解析 Tavily 响应失败：{e}")))?;
    let mut out = Vec::new();
    if let Some(arr) = body.get("results").and_then(Value::as_array) {
        for item in arr.iter().take(MAX_SNIPPETS) {
            let title = item.get("title").and_then(Value::as_str).unwrap_or("").trim();
            let content = item
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let combined = clean_text(&format!("{title}：{content}"));
            if !combined.is_empty() {
                out.push(truncate_chars(&combined, MAX_SNIPPET_CHARS));
            }
        }
    }
    Ok(out)
}

fn search_searxng(endpoint: &str, query: &str) -> Result<Vec<String>> {
    let url = format!(
        "{}/search?q={}&format=json&language=zh-CN",
        endpoint.trim_end_matches('/'),
        encode_query(query)
    );
    let resp = build_agent()
        .get(&url)
        .call()
        .map_err(|e| PortError::Backend(format!("SearXNG 检索失败：{e}")))?;
    let mut raw = String::new();
    resp.into_reader()
        .take(MAX_HTML)
        .read_to_string(&mut raw)
        .map_err(|e| PortError::Backend(format!("读取 SearXNG 响应失败：{e}")))?;
    let body: Value = serde_json::from_str(&raw)
        .map_err(|e| PortError::Backend(format!("解析 SearXNG 响应失败：{e}")))?;
    let mut out = Vec::new();
    if let Some(arr) = body.get("results").and_then(Value::as_array) {
        for item in arr.iter().take(MAX_SNIPPETS) {
            let title = item.get("title").and_then(Value::as_str).unwrap_or("").trim();
            let content = item
                .get("content")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let combined = clean_text(&format!("{title}：{content}"));
            if !combined.is_empty() {
                out.push(truncate_chars(&combined, MAX_SNIPPET_CHARS));
            }
        }
    }
    Ok(out)
}

fn search_ddg(query: &str) -> Result<Vec<String>> {
    let url = format!("https://html.duckduckgo.com/html/?q={}", encode_query(query));
    let resp = build_agent()
        .get(&url)
        .set("Accept-Language", "zh-CN,zh;q=0.9,en;q=0.8")
        .call()
        .map_err(|e| PortError::Backend(format!("DuckDuckGo 检索失败：{e}")))?;
    let mut html = String::new();
    resp.into_reader()
        .take(MAX_HTML)
        .read_to_string(&mut html)
        .map_err(|e| PortError::Backend(format!("读取 DuckDuckGo 响应失败：{e}")))?;
    Ok(parse_ddg_results(&html))
}

fn search_bing(query: &str) -> Result<Vec<String>> {
    let url = format!(
        "https://cn.bing.com/search?q={}&setlang=zh-CN",
        encode_query(query)
    );
    let resp = build_agent()
        .get(&url)
        .set("Accept-Language", "zh-CN,zh;q=0.9")
        .call()
        .map_err(|e| PortError::Backend(format!("Bing 联网检索失败：{e}")))?;
    let mut html = String::new();
    resp.into_reader()
        .take(MAX_HTML)
        .read_to_string(&mut html)
        .map_err(|e| PortError::Backend(format!("读取 Bing 检索结果失败：{e}")))?;
    Ok(parse_bing_results(&html))
}

/// 读取系统代理（优先环境变量，其次 Windows Internet Settings 注册表）。
pub fn detect_system_proxy() -> Option<String> {
    for key in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy", "ALL_PROXY"] {
        if let Ok(val) = std::env::var(key) {
            if let Some(norm) = normalize_proxy(&val) {
                return Some(norm);
            }
        }
    }
    read_windows_proxy()
}

#[cfg(windows)]
fn read_windows_proxy() -> Option<String> {
    const HKEY_CURRENT_USER: isize = 0x8000_0001u32 as isize;
    const KEY_READ: u32 = 0x2_0019;
    const REG_DWORD: u32 = 4;

    #[link(name = "advapi32")]
    extern "system" {
        fn RegOpenKeyExW(
            hkey: isize,
            subkey: *const u16,
            options: u32,
            sam: u32,
            out: *mut isize,
        ) -> i32;
        fn RegQueryValueExW(
            hkey: isize,
            name: *const u16,
            reserved: *mut u32,
            kind: *mut u32,
            data: *mut u8,
            len: *mut u32,
        ) -> i32;
        fn RegCloseKey(hkey: isize) -> i32;
    }

    let wide = |s: &str| -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() };
    let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Internet Settings");
    let mut hkey: isize = 0;
    if unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey.as_ptr(), 0, KEY_READ, &mut hkey) } != 0 {
        return None;
    }

    let mut kind: u32 = 0;
    let mut val: u32 = 0;
    let mut len: u32 = std::mem::size_of::<u32>() as u32;
    let enabled = unsafe {
        RegQueryValueExW(
            hkey,
            wide("ProxyEnable").as_ptr(),
            std::ptr::null_mut(),
            &mut kind,
            &mut val as *mut u32 as *mut u8,
            &mut len,
        ) == 0
            && kind == REG_DWORD
            && val != 0
    };

    let server = if enabled {
        let mut buf = vec![0u16; 512];
        let mut bytes_len = (buf.len() * 2) as u32;
        let ok = unsafe {
            RegQueryValueExW(
                hkey,
                wide("ProxyServer").as_ptr(),
                std::ptr::null_mut(),
                &mut kind,
                buf.as_mut_ptr() as *mut u8,
                &mut bytes_len,
            ) == 0
        };
        if ok {
            let units = (bytes_len as usize) / 2;
            let end = buf[..units.min(buf.len())]
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(units.min(buf.len()));
            Some(String::from_utf16_lossy(&buf[..end]))
        } else {
            None
        }
    } else {
        None
    };
    unsafe { RegCloseKey(hkey) };
    normalize_proxy(server.as_deref()?)
}

#[cfg(not(windows))]
fn read_windows_proxy() -> Option<String> {
    None
}

fn normalize_proxy(raw: &str) -> Option<String> {
    let raw = raw.trim();
    if raw.is_empty() {
        return None;
    }
    let host = if raw.contains('=') {
        raw.split(';')
            .filter_map(|part| {
                let (scheme, value) = part.split_once('=')?;
                matches!(scheme.trim(), "http" | "https").then_some(value.trim())
            })
            .next()
            .unwrap_or("")
    } else {
        raw
    };
    if host.is_empty() {
        return None;
    }
    Some(if host.contains("://") {
        host.to_owned()
    } else {
        format!("http://{host}")
    })
}

fn normalize_code(raw: &str) -> String {
    raw.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn parse_ddg_results(html: &str) -> Vec<String> {
    let doc = Html::parse_document(html);
    let Ok(item) = Selector::parse(".result") else {
        return Vec::new();
    };
    let Ok(title) = Selector::parse(".result__a") else {
        return Vec::new();
    };
    let Ok(snippet_sel) = Selector::parse(".result__snippet") else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for block in doc.select(&item) {
        let mut parts = Vec::new();
        if let Some(t) = block.select(&title).next() {
            let s = clean_text(&t.text().collect::<String>());
            if !s.is_empty() {
                parts.push(s);
            }
        }
        if let Some(sn) = block.select(&snippet_sel).next() {
            let s = clean_text(&sn.text().collect::<String>());
            if s.chars().count() >= 10 {
                parts.push(s);
            }
        }
        if parts.is_empty() {
            continue;
        }
        let line = truncate_chars(&parts.join("："), MAX_SNIPPET_CHARS);
        if !out.iter().any(|x| x == &line) {
            out.push(line);
        }
        if out.len() >= MAX_SNIPPETS {
            break;
        }
    }
    out
}

fn parse_bing_results(html: &str) -> Vec<String> {
    let doc = Html::parse_document(html);
    let Ok(item) = Selector::parse("li.b_algo") else {
        return Vec::new();
    };
    let Ok(title) = Selector::parse("h2") else {
        return Vec::new();
    };
    let Ok(paragraph) = Selector::parse("p") else {
        return Vec::new();
    };

    let mut out: Vec<String> = Vec::new();
    for block in doc.select(&item) {
        let mut parts: Vec<String> = Vec::new();
        if let Some(heading) = block.select(&title).next() {
            let text = clean_text(&heading.text().collect::<String>());
            if !text.is_empty() {
                parts.push(text);
            }
        }
        for para in block.select(&paragraph) {
            let text = clean_text(&para.text().collect::<String>());
            if text.chars().count() >= 12 {
                parts.push(text);
            }
        }
        if parts.is_empty() {
            continue;
        }
        let snippet = truncate_chars(&parts.join("："), MAX_SNIPPET_CHARS);
        if !out.iter().any(|existing| existing == &snippet) {
            out.push(snippet);
        }
        if out.len() >= MAX_SNIPPETS {
            break;
        }
    }
    out
}

fn clean_text(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn truncate_chars(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    text.chars().take(max.saturating_sub(1)).collect::<String>() + "…"
}

fn encode_query(raw: &str) -> String {
    let mut out = String::new();
    for byte in raw.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(*byte as char);
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_windows_proxy_formats() {
        assert_eq!(
            normalize_proxy("127.0.0.1:7897").as_deref(),
            Some("http://127.0.0.1:7897")
        );
        assert_eq!(
            normalize_proxy("http=127.0.0.1:7890;https=127.0.0.1:7890").as_deref(),
            Some("http://127.0.0.1:7890")
        );
        assert_eq!(normalize_proxy(""), None);
    }

    #[test]
    fn parses_duckduckgo_html_blocks() {
        let html = r#"<div class="result"><a class="result__a">星际穿越</a><a class="result__snippet">诺兰执导的科幻史诗，配乐与视觉表现顶级。</a></div>"#;
        let out = parse_ddg_results(html);
        assert_eq!(out.len(), 1);
        assert!(out[0].contains("星际穿越"));
    }
}
