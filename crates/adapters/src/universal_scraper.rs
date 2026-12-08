//! 多源通用元数据刮削器（Step 5）：Bangumi（动漫，零 Key 即用）与 TMDB（通用电影/剧集）。

use std::io::Read;
use std::time::Duration;

use serde_json::Value;

use cinema_domain::error::{PortError, Result};

#[derive(Debug, Clone)]
pub struct UniversalScrapeCandidate {
    pub provider: String,
    pub external_id: String,
    pub title: String,
    pub original_title: Option<String>,
    pub year: Option<i32>,
    pub release_date: Option<String>,
    pub rating: Option<f32>,
    pub overview: String,
    pub poster_url: Option<String>,
    pub tags: Vec<String>,
}

fn build_agent() -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(15))
        .user_agent("AI-Cinema/0.8 (https://github.com/AIbigfoot/tianqibofangqi)");
    if let Some(proxy_url) = crate::websearch::detect_system_proxy() {
        if let Ok(proxy) = ureq::Proxy::new(&proxy_url) {
            builder = builder.proxy(proxy);
        }
    }
    builder.build()
}

/// Bangumi.tv 动漫检索（免 API Key，自动走系统代理）。
pub fn search_bangumi(query: &str) -> Result<Vec<UniversalScrapeCandidate>> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let payload = serde_json::json!({
        "keyword": q,
        "filter": { "type": [2] }
    })
    .to_string();
    let resp = build_agent()
        .post("https://api.bgm.tv/v0/search/subjects?limit=8")
        .set("Content-Type", "application/json")
        .send_string(&payload)
        .map_err(|e| PortError::Backend(format!("Bangumi 搜索失败：{e}")))?;
    let mut raw = String::new();
    resp.into_reader()
        .take(2 * 1024 * 1024)
        .read_to_string(&mut raw)
        .map_err(|e| PortError::Backend(format!("读取 Bangumi 响应失败：{e}")))?;
    let json: Value = serde_json::from_str(&raw)
        .map_err(|e| PortError::Backend(format!("解析 Bangumi JSON 失败：{e}")))?;
    let mut out = Vec::new();
    if let Some(arr) = json.get("data").and_then(Value::as_array) {
        for item in arr {
            let id = item.get("id").and_then(Value::as_i64).unwrap_or(0);
            let name = item.get("name").and_then(Value::as_str).unwrap_or("").trim();
            let name_cn = item
                .get("name_cn")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            let title = if !name_cn.is_empty() { name_cn } else { name };
            if title.is_empty() {
                continue;
            }
            let date = item
                .get("date")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let year = date
                .as_deref()
                .and_then(|d| d.get(0..4))
                .and_then(|y| y.parse::<i32>().ok());
            let rating = item
                .get("score")
                .and_then(Value::as_f64)
                .map(|s| s as f32)
                .filter(|&r| r > 0.0);
            let overview = item
                .get("summary")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            let poster_url = item
                .get("image")
                .and_then(Value::as_str)
                .or_else(|| item.pointer("/images/large").and_then(Value::as_str))
                .map(str::to_owned);
            let tags = item
                .get("tags")
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .take(8)
                        .filter_map(|t| t.get("name").and_then(Value::as_str))
                        .map(str::to_owned)
                        .collect()
                })
                .unwrap_or_default();
            out.push(UniversalScrapeCandidate {
                provider: "bangumi".into(),
                external_id: id.to_string(),
                title: title.to_owned(),
                original_title: (!name.is_empty() && name != title).then_some(name.to_owned()),
                year,
                release_date: date,
                rating,
                overview,
                poster_url,
                tags,
            });
        }
    }
    Ok(out)
}

/// TMDB v3 电影/剧集多合一检索（需配置 TMDB API Key / Read Token）。
pub fn search_tmdb(api_key: &str, query: &str) -> Result<Vec<UniversalScrapeCandidate>> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err(PortError::Unsupported("请先填写 TMDB API Key".into()));
    }
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let encoded: String = q
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                (b as char).to_string()
            }
            b' ' => "+".into(),
            _ => format!("%{b:02X}"),
        })
        .collect();

    let is_bearer = key.len() > 60;
    let url = if is_bearer {
        format!("https://api.themoviedb.org/3/search/multi?query={encoded}&language=zh-CN")
    } else {
        format!(
            "https://api.themoviedb.org/3/search/multi?api_key={key}&query={encoded}&language=zh-CN"
        )
    };
    let mut req = build_agent().get(&url);
    if is_bearer {
        req = req.set("Authorization", &format!("Bearer {key}"));
    }
    let resp = req
        .call()
        .map_err(|e| PortError::Backend(format!("TMDB 搜索失败：{e}")))?;
    let mut raw = String::new();
    resp.into_reader()
        .take(2 * 1024 * 1024)
        .read_to_string(&mut raw)
        .map_err(|e| PortError::Backend(format!("读取 TMDB 响应失败：{e}")))?;
    let json: Value = serde_json::from_str(&raw)
        .map_err(|e| PortError::Backend(format!("解析 TMDB JSON 失败：{e}")))?;
    let mut out = Vec::new();
    if let Some(arr) = json.get("results").and_then(Value::as_array) {
        for item in arr.iter().take(10) {
            let media_type = item.get("media_type").and_then(Value::as_str).unwrap_or("");
            if !matches!(media_type, "movie" | "tv") {
                continue;
            }
            let id = item.get("id").and_then(Value::as_i64).unwrap_or(0);
            let title = item
                .get("title")
                .or_else(|| item.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if title.is_empty() {
                continue;
            }
            let orig = item
                .get("original_title")
                .or_else(|| item.get("original_name"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != title)
                .map(str::to_owned);
            let date = item
                .get("release_date")
                .or_else(|| item.get("first_air_date"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let year = date
                .as_deref()
                .and_then(|d| d.get(0..4))
                .and_then(|y| y.parse::<i32>().ok());
            let rating = item
                .get("vote_average")
                .and_then(Value::as_f64)
                .map(|v| v as f32)
                .filter(|&r| r > 0.0);
            let overview = item
                .get("overview")
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim()
                .to_owned();
            let poster_url = item
                .get("poster_path")
                .and_then(Value::as_str)
                .map(|p| format!("https://image.tmdb.org/t/p/w780{p}"));
            out.push(UniversalScrapeCandidate {
                provider: "tmdb".into(),
                external_id: format!("{media_type}:{id}"),
                title: title.to_owned(),
                original_title: orig,
                year,
                release_date: date,
                rating,
                overview,
                poster_url,
                tags: vec![if media_type == "tv" { "剧集" } else { "电影" }.into()],
            });
        }
    }
    Ok(out)
}

/// 下载远程海报字节（供通用刮削入库使用）。
pub fn fetch_image_bytes(url: &str) -> Result<Vec<u8>> {
    let resp = build_agent()
        .get(url)
        .call()
        .map_err(|e| PortError::Backend(format!("下载海报失败：{e}")))?;
    let mut bytes = Vec::new();
    resp.into_reader()
        .take(15 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|e| PortError::Backend(format!("读取海报字节失败：{e}")))?;
    Ok(bytes)
}
