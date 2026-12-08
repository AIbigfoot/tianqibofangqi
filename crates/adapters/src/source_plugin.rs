//! 声明式在线站点源插件引擎（Step 5）：
//! 允许通过 `<data_dir>/plugins/*.json` 零代码扩展在线聚合站点，支持：
//! - `rankings()`：热门榜单发现；
//! - `search(query)`：跨站点搜索；
//! - `resolve_stream(detail_url)`：解析播放直链（供本地流式代理不落盘秒开）。

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use scraper::{Html, Selector};
use serde_json::Value;

use cinema_domain::error::{PortError, Result};

/// 一个声明式站点插件清单（JSON 格式）。
#[derive(Debug, Clone)]
pub struct SourcePlugin {
    pub id: String,
    pub name: String,
    pub version: String,
    pub base_url: String,
    pub rankings_url: Option<String>,
    pub search_url: Option<String>,
    pub card_selector: String,
    pub title_selector: String,
    pub link_selector: String,
    pub cover_selector: String,
    pub video_selector: Option<String>,
}

/// 插件发现的单条影片卡片。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginFeedItem {
    pub plugin_id: String,
    pub title: String,
    pub detail_url: String,
    pub cover_url: Option<String>,
}

/// 从 `<plugins_dir>/*.json` 加载全部有效站点插件。
pub fn load_plugins(plugins_dir: &Path) -> Vec<SourcePlugin> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(plugins_dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("json") {
            continue;
        }
        if let Ok(raw) = std::fs::read_to_string(&path) {
            if let Ok(plugin) = parse_plugin_json(&raw) {
                out.push(plugin);
            }
        }
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// 解析并校验一份插件 JSON。
pub fn parse_plugin_json(raw: &str) -> Result<SourcePlugin> {
    let val: Value = serde_json::from_str(raw)
        .map_err(|e| PortError::Backend(format!("插件 JSON 语法错误：{e}")))?;
    let req_str = |k: &str| -> Result<String> {
        val.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| PortError::Backend(format!("插件缺少必填字段：{k}")))
    };
    let opt_str = |k: &str| -> Option<String> {
        val.get(k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    Ok(SourcePlugin {
        id: req_str("id")?,
        name: req_str("name")?,
        version: opt_str("version").unwrap_or_else(|| "1.0.0".into()),
        base_url: req_str("baseUrl")?.trim_end_matches('/').to_owned(),
        rankings_url: opt_str("rankingsUrl"),
        search_url: opt_str("searchUrl"),
        card_selector: req_str("cardSelector")?,
        title_selector: opt_str("titleSelector").unwrap_or_else(|| "a".into()),
        link_selector: opt_str("linkSelector").unwrap_or_else(|| "a".into()),
        cover_selector: opt_str("coverSelector").unwrap_or_else(|| "img".into()),
        video_selector: opt_str("videoSelector"),
    })
}

/// 生成一份开箱即用的插件 JSON 模板，帮助用户/社区 30 秒适配新站点。
pub fn sample_plugin_template() -> &'static str {
    r#"{
  "id": "demo-anime-feed",
  "name": "示例站点源插件",
  "version": "1.0.0",
  "baseUrl": "https://example.com",
  "rankingsUrl": "https://example.com/trending",
  "searchUrl": "https://example.com/search?q={query}",
  "cardSelector": ".video-card",
  "titleSelector": ".video-title",
  "linkSelector": "a",
  "coverSelector": "img",
  "videoSelector": "video source, video"
}"#
}

/// 执行插件的「榜单」或「搜索」抓取。
pub fn run_plugin_discover(
    plugin: &SourcePlugin,
    query: Option<&str>,
) -> Result<Vec<PluginFeedItem>> {
    let target_url = match query.map(str::trim).filter(|q| !q.is_empty()) {
        Some(q) => {
            let tpl = plugin
                .search_url
                .as_deref()
                .ok_or_else(|| PortError::Unsupported(format!("插件「{}」未配置 searchUrl", plugin.name)))?;
            tpl.replace("{query}", &percent_encode(q))
        }
        None => plugin
            .rankings_url
            .clone()
            .unwrap_or_else(|| plugin.base_url.clone()),
    };
    let html = fetch_html(&target_url)?;
    Ok(parse_feed_html(plugin, &html))
}

/// 解析详情页 HTML 提取直链（`<video src>` / `<source src>` / `.m3u8` / `.mp4`）。
pub fn resolve_plugin_stream(plugin: &SourcePlugin, detail_url: &str) -> Result<String> {
    let html = fetch_html(detail_url)?;
    if let Some(sel_str) = &plugin.video_selector {
        let doc = Html::parse_document(&html);
        if let Ok(sel) = Selector::parse(sel_str) {
            for el in doc.select(&sel) {
                if let Some(src) = el
                    .value()
                    .attr("src")
                    .or_else(|| el.value().attr("data-src"))
                {
                    let resolved = resolve_url(&plugin.base_url, src);
                    if !resolved.is_empty() {
                        return Ok(resolved);
                    }
                }
            }
        }
    }
    // 兜底：从脚本/页面文本中匹配首个 .m3u8 或 .mp4 直链
    for ext in [".m3u8", ".mp4"] {
        if let Some(idx) = html.find(ext) {
            let prefix = &html[..idx + ext.len()];
            if let Some(start) = prefix.rfind("http") {
                let candidate: String = html[start..]
                    .chars()
                    .take_while(|c| !matches!(c, '"' | '\'' | '<' | '>' | ' ' | '\\' | '\n' | '\r'))
                    .collect();
                if candidate.starts_with("http://") || candidate.starts_with("https://") {
                    return Ok(candidate);
                }
            }
        }
    }
    Err(PortError::Backend("未能从详情页解析出可播放流地址".into()))
}

pub fn parse_feed_html(plugin: &SourcePlugin, html: &str) -> Vec<PluginFeedItem> {
    let doc = Html::parse_document(html);
    let Ok(card_sel) = Selector::parse(&plugin.card_selector) else {
        return Vec::new();
    };
    let title_sel = Selector::parse(&plugin.title_selector).ok();
    let link_sel = Selector::parse(&plugin.link_selector).ok();
    let cover_sel = Selector::parse(&plugin.cover_selector).ok();

    let mut out = Vec::new();
    for card in doc.select(&card_sel).take(60) {
        let link_el = link_sel.as_ref().and_then(|s| card.select(s).next());
        let href = link_el
            .and_then(|e| e.value().attr("href"))
            .or_else(|| card.value().attr("href"));
        let Some(href) = href.map(str::trim).filter(|s| !s.is_empty()) else {
            continue;
        };
        let detail_url = resolve_url(&plugin.base_url, href);

        let title = title_sel
            .as_ref()
            .and_then(|s| card.select(s).next())
            .map(|e| {
                e.value()
                    .attr("title")
                    .map(str::to_owned)
                    .unwrap_or_else(|| e.text().collect::<String>())
            })
            .unwrap_or_default();
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        if title.is_empty() {
            continue;
        }
        let cover_url = cover_sel
            .as_ref()
            .and_then(|s| card.select(s).next())
            .and_then(|e| {
                e.value()
                    .attr("data-src")
                    .or_else(|| e.value().attr("data-original"))
                    .or_else(|| e.value().attr("src"))
            })
            .map(|u| resolve_url(&plugin.base_url, u));

        out.push(PluginFeedItem {
            plugin_id: plugin.id.clone(),
            title,
            detail_url,
            cover_url,
        });
    }
    out
}

fn fetch_html(url: &str) -> Result<String> {
    let mut builder = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(15))
        .user_agent("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 Chrome/128.0.0.0 Safari/537.36");
    if let Some(proxy_url) = crate::websearch::detect_system_proxy() {
        if let Ok(proxy) = ureq::Proxy::new(&proxy_url) {
            builder = builder.proxy(proxy);
        }
    }
    let resp = builder
        .build()
        .get(url)
        .call()
        .map_err(|e| PortError::Backend(format!("请求插件站点失败（{url}）：{e}")))?;
    let mut html = String::new();
    resp.into_reader()
        .take(3 * 1024 * 1024)
        .read_to_string(&mut html)
        .map_err(|e| PortError::Backend(format!("读取插件 HTML 失败：{e}")))?;
    Ok(html)
}

fn resolve_url(base: &str, href: &str) -> String {
    let h = href.trim();
    if h.starts_with("http://") || h.starts_with("https://") {
        h.to_owned()
    } else if h.starts_with("//") {
        format!("https:{h}")
    } else if h.starts_with('/') {
        format!("{}{h}", base.trim_end_matches('/'))
    } else {
        format!("{}/{h}", base.trim_end_matches('/'))
    }
}

fn percent_encode(raw: &str) -> String {
    raw.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_declarative_plugin_and_extracts_cards() {
        let plugin = parse_plugin_json(sample_plugin_template()).unwrap();
        let html = r#"
          <div class="video-card">
            <a href="/watch/42"><img data-src="/img/42.jpg" /><span class="video-title">夜航星</span></a>
          </div>
        "#;
        let items = parse_feed_html(&plugin, html);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].title, "夜航星");
        assert_eq!(items[0].detail_url, "https://example.com/watch/42");
        assert_eq!(items[0].cover_url.as_deref(), Some("https://example.com/img/42.jpg"));
    }
}
