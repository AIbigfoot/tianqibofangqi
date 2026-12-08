//! WebDAV 虚拟文件系统适配器（Step 5）：
//! 原生支持 NAS（群晖 / 飞牛 / 威联通）、AList、OpenList、CloudDrive2、115/夸克挂载盘，
//! 通过标准 `PROPFIND` 发现远程视频文件，并下发携带 Basic Auth 头的直链给 `libmpv` 秒播。

use std::io::Read;
use std::time::Duration;

use cinema_domain::error::{PortError, Result};
use cinema_domain::model::{DiscoveredItem, MediaSource, PlayableRef};

/// 支持的视频文件扩展名（与本地目录源一致）。
const VIDEO_EXTS: &[&str] = &[
    "mp4", "mkv", "avi", "mov", "wmv", "flv", "webm", "m4v", "ts", "m2ts", "rmvb", "mpg", "mpeg",
    "iso",
];

#[derive(Debug, Clone)]
pub struct WebDavConfig {
    pub url: String,
    pub username: String,
    pub password: String,
}

impl WebDavConfig {
    pub fn auth_header(&self) -> Option<String> {
        if self.username.trim().is_empty() && self.password.is_empty() {
            return None;
        }
        let raw = format!("{}:{}", self.username.trim(), self.password);
        Some(format!("Basic {}", base64_std(raw.as_bytes())))
    }
}

/// 递归发现 WebDAV 目录下的视频文件（默认最大深度 4，避免超大网盘目录死循环）。
pub fn discover_webdav_videos(
    cfg: &WebDavConfig,
    max_depth: usize,
) -> Result<Vec<DiscoveredItem>> {
    let base = cfg.url.trim().trim_end_matches('/').to_owned();
    if !base.starts_with("http://") && !base.starts_with("https://") {
        return Err(PortError::Backend("WebDAV 地址需以 http:// 或 https:// 开头".into()));
    }
    let origin = extract_origin(&base)
        .ok_or_else(|| PortError::Backend("无法解析 WebDAV 站点域名".into()))?;
    let auth = cfg.auth_header();
    let agent = build_agent();

    let mut visited = std::collections::HashSet::new();
    let mut out = Vec::new();
    let mut queue = std::collections::VecDeque::new();
    queue.push_back((format!("{base}/"), 0usize));

    while let Some((dir_url, depth)) = queue.pop_front() {
        if depth > max_depth || !visited.insert(dir_url.clone()) {
            continue;
        }
        let xml = match propfind_depth1(&agent, &dir_url, auth.as_deref()) {
            Ok(x) => x,
            Err(err) if depth == 0 => return Err(err),
            Err(_) => continue,
        };
        for entry in parse_multistatus(&xml) {
            let full_url = resolve_href(&origin, &dir_url, &entry.href);
            if same_url_dir(&full_url, &dir_url) {
                continue;
            }
            if entry.is_collection {
                if depth < max_depth {
                    let next_dir = if full_url.ends_with('/') {
                        full_url
                    } else {
                        format!("{full_url}/")
                    };
                    queue.push_back((next_dir, depth + 1));
                }
            } else if is_video_href(&entry.href) {
                let title = file_stem_from_href(&entry.href);
                out.push(DiscoveredItem {
                    stable_key: format!("webdav:{full_url}"),
                    rel_path: None,
                    url: Some(full_url),
                    title_hint: Some(title),
                    poster_ref: None,
                    note: entry.size_bytes.map(format_size_note),
                });
            }
        }
    }
    Ok(out)
}

/// 构造给 `libmpv` 播放的 WebDAV `PlayableRef`（自动附带认证头）。
pub fn playable_ref_for_webdav(url: &str, cfg: Option<&WebDavConfig>) -> PlayableRef {
    let mut headers = Vec::new();
    if let Some(auth) = cfg.and_then(WebDavConfig::auth_header) {
        headers.push(("Authorization".to_owned(), auth));
    }
    PlayableRef {
        location: url.to_owned(),
        headers,
    }
}

/// 探测 WebDAV 连通性（返回首层条目数）。
pub fn test_webdav_connection(cfg: &WebDavConfig) -> Result<usize> {
    let base = cfg.url.trim().trim_end_matches('/');
    if !base.starts_with("http://") && !base.starts_with("https://") {
        return Err(PortError::Backend("WebDAV 地址需以 http:// 或 https:// 开头".into()));
    }
    let agent = build_agent();
    let xml = propfind_depth1(&agent, &format!("{base}/"), cfg.auth_header().as_deref())?;
    Ok(parse_multistatus(&xml).len().saturating_sub(1))
}

/// 从 `MediaSource.location` 识别是否为 WebDAV 地址。
pub fn is_webdav_source(src: &MediaSource) -> bool {
    src.location.starts_with("webdav://")
        || src.location.starts_with("dav://")
        || src.location.starts_with("davs://")
        || (src.kind == cinema_domain::model::SourceKind::CloudDrive
            && (src.location.starts_with("http://") || src.location.starts_with("https://")))
}

fn build_agent() -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(20))
        .user_agent("AI-Cinema-WebDAV/0.8");
    if let Some(proxy_url) = crate::websearch::detect_system_proxy() {
        if let Ok(proxy) = ureq::Proxy::new(&proxy_url) {
            builder = builder.proxy(proxy);
        }
    }
    builder.build()
}

fn propfind_depth1(agent: &ureq::Agent, url: &str, auth: Option<&str>) -> Result<String> {
    let mut req = agent
        .request("PROPFIND", url)
        .set("Depth", "1")
        .set("Content-Type", "application/xml; charset=utf-8");
    if let Some(h) = auth {
        req = req.set("Authorization", h);
    }
    let body = r#"<?xml version="1.0" encoding="utf-8"?><d:propfind xmlns:d="DAV:"><d:prop><d:resourcetype/><d:getcontentlength/></d:prop></d:propfind>"#;
    let resp = req
        .send_string(body)
        .map_err(|e| PortError::Backend(format!("WebDAV PROPFIND 失败（{url}）：{e}")))?;
    let mut xml = String::new();
    resp.into_reader()
        .take(4 * 1024 * 1024)
        .read_to_string(&mut xml)
        .map_err(|e| PortError::Backend(format!("读取 WebDAV 响应失败：{e}")))?;
    Ok(xml)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DavEntry {
    href: String,
    is_collection: bool,
    size_bytes: Option<u64>,
}

/// 轻量宽容 WebDAV `<multistatus>` 解析器（兼容 `D:` / `d:` / 无前缀等各种 NAS 与 AList 实现）。
fn parse_multistatus(xml: &str) -> Vec<DavEntry> {
    let mut out = Vec::new();
    let lower = xml.to_ascii_lowercase();
    let mut cursor = 0usize;
    while let Some(rel_start) = find_open_tag(&lower[cursor..], "response") {
        let block_start = cursor + rel_start;
        let Some(rel_end) = find_close_tag(&lower[block_start..], "response") else {
            break;
        };
        let block = &xml[block_start..block_start + rel_end];
        let block_lower = &lower[block_start..block_start + rel_end];
        cursor = block_start + rel_end;

        let Some(href) = extract_tag_text(block, block_lower, "href") else {
            continue;
        };
        let is_collection = block_lower.contains("collection/>")
            || block_lower.contains("collection />")
            || block_lower.contains(":collection>")
            || block_lower.contains("<collection>");
        let size_bytes = extract_tag_text(block, block_lower, "getcontentlength")
            .and_then(|s| s.trim().parse::<u64>().ok());
        out.push(DavEntry {
            href: xml_unescape(href.trim()),
            is_collection,
            size_bytes,
        });
    }
    out
}

fn find_open_tag(lower_haystack: &str, local_name: &str) -> Option<usize> {
    let mut pos = 0;
    while let Some(lt) = lower_haystack[pos..].find('<') {
        let abs = pos + lt;
        let rest = &lower_haystack[abs + 1..];
        if let Some(gt) = rest.find('>') {
            let inside = rest[..gt].trim();
            if !inside.starts_with('/') && !inside.starts_with('?') && !inside.starts_with('!') {
                let tag = inside.split_whitespace().next().unwrap_or("");
                let stripped = tag.rsplit(':').next().unwrap_or(tag).trim_end_matches('/');
                if stripped == local_name {
                    return Some(abs);
                }
            }
            pos = abs + 1 + gt;
        } else {
            break;
        }
    }
    None
}

fn find_close_tag(lower_haystack: &str, local_name: &str) -> Option<usize> {
    let mut pos = 0;
    while let Some(lt) = lower_haystack[pos..].find("</") {
        let abs = pos + lt;
        let rest = &lower_haystack[abs + 2..];
        if let Some(gt) = rest.find('>') {
            let tag = rest[..gt].trim();
            let stripped = tag.rsplit(':').next().unwrap_or(tag);
            if stripped == local_name {
                return Some(abs + 2 + gt + 1);
            }
            pos = abs + 2 + gt;
        } else {
            break;
        }
    }
    None
}

fn extract_tag_text(block: &str, block_lower: &str, local_name: &str) -> Option<String> {
    let start = find_open_tag(block_lower, local_name)?;
    let gt = block_lower[start..].find('>')?;
    let content_start = start + gt + 1;
    let close_end = find_close_tag(&block_lower[content_start..], local_name)?;
    let close_lt = block_lower[content_start..content_start + close_end].rfind("</")?;
    Some(block[content_start..content_start + close_lt].to_owned())
}

fn extract_origin(url: &str) -> Option<String> {
    let scheme_end = url.find("://")?;
    let rest = &url[scheme_end + 3..];
    let host_end = rest.find('/').unwrap_or(rest.len());
    Some(url[..scheme_end + 3 + host_end].to_owned())
}

fn resolve_href(origin: &str, dir_url: &str, href: &str) -> String {
    if href.starts_with("http://") || href.starts_with("https://") {
        href.to_owned()
    } else if href.starts_with('/') {
        format!("{origin}{href}")
    } else {
        format!("{}{href}", dir_url.trim_end_matches('/').to_owned() + "/")
    }
}

fn same_url_dir(a: &str, b: &str) -> bool {
    a.trim_end_matches('/') == b.trim_end_matches('/')
}

fn is_video_href(href: &str) -> bool {
    let clean = href.split('?').next().unwrap_or(href);
    let Some(ext) = clean.rsplit('.').next() else {
        return false;
    };
    VIDEO_EXTS.iter().any(|&e| e.eq_ignore_ascii_case(ext))
}

fn file_stem_from_href(href: &str) -> String {
    let clean = href.split('?').next().unwrap_or(href);
    let last = clean.rsplit('/').next().unwrap_or(clean);
    let decoded = percent_decode(last);
    match decoded.rsplit_once('.') {
        Some((stem, _)) if !stem.is_empty() => stem.to_owned(),
        _ => decoded,
    }
}

fn format_size_note(bytes: u64) -> String {
    let gb = bytes as f64 / (1024.0 * 1024.0 * 1024.0);
    if gb >= 1.0 {
        format!("{gb:.2} GB")
    } else {
        format!("{:.0} MB", bytes as f64 / (1024.0 * 1024.0))
    }
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            };
            if let (Some(h), Some(l)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((h << 4) | l);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn xml_unescape(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn base64_std(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = chunk[0] as u32;
        let b1 = chunk.get(1).copied().unwrap_or(0) as u32;
        let b2 = chunk.get(2).copied().unwrap_or(0) as u32;
        let n = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((n >> 18) & 63) as usize] as char);
        out.push(TABLE[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((n >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(n & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_alist_and_synology_multistatus_xml() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
        <D:multistatus xmlns:D="DAV:">
          <D:response>
            <D:href>/dav/movies/</D:href>
            <D:propstat><D:prop><D:resourcetype><D:collection/></D:resourcetype></D:prop></D:propstat>
          </D:response>
          <D:response>
            <D:href>/dav/movies/%E6%98%9F%E9%99%85%E7%A9%BF%E8%B6%8A.mkv</D:href>
            <D:propstat><D:prop><D:resourcetype/><D:getcontentlength>4294967296</D:getcontentlength></D:prop></D:propstat>
          </D:response>
        </D:multistatus>"#;
        let entries = parse_multistatus(xml);
        assert_eq!(entries.len(), 2);
        assert!(entries[0].is_collection);
        assert!(!entries[1].is_collection);
        assert_eq!(entries[1].size_bytes, Some(4294967296));
        assert_eq!(file_stem_from_href(&entries[1].href), "星际穿越");
    }
}
