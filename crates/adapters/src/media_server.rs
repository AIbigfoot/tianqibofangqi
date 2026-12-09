//! Emby / Jellyfin 媒体服务器原生直连适配器（Step 8 · P2-1）：
//! - 原生支持 Jellyfin / Emby 双认证模式：API Key 直连 或 用户名+密码（`/Users/AuthenticateByName`）
//! - 零刮削直接导入服务器元数据（标题、年份、评分、简介、时长、分类、片商、导演、演员、剧集系列与 Primary 海报）
//! - 构造携带 `X-Emby-Token` 的直链流媒体 `PlayableRef`，零落盘直出 `libmpv` 秒播（叠加 Nior GPU 实时字幕与 Anime4K 超分）

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use cinema_domain::error::{PortError, Result};
use cinema_domain::model::PlayableRef;

#[derive(Debug, Clone)]
pub struct MediaServerConfig {
    /// `"jellyfin"` | `"emby"`
    pub kind: String,
    pub endpoint: String,
    pub username: String,
    pub password: String,
    pub api_key: String,
}

#[derive(Debug, Clone)]
pub struct MediaServerAuth {
    pub access_token: String,
    pub user_id: Option<String>,
    pub server_name: String,
}

#[derive(Debug, Clone)]
pub struct MediaServerItem {
    pub remote_id: String,
    pub title: String,
    pub year: Option<i32>,
    pub overview: Option<String>,
    pub rating: Option<f32>,
    pub duration_ms: Option<i64>,
    pub path: Option<String>,
    pub series_name: Option<String>,
    pub genres: Vec<String>,
    pub studios: Vec<String>,
    pub directors: Vec<String>,
    pub actors: Vec<String>,
    pub has_primary_image: bool,
    pub stream_url: String,
    pub poster_url: Option<String>,
}

fn build_agent() -> ureq::Agent {
    let mut builder = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(20))
        .user_agent("Nior/1.0");
    if let Some(proxy_url) = crate::websearch::detect_system_proxy() {
        if let Ok(proxy) = ureq::Proxy::new(&proxy_url) {
            builder = builder.proxy(proxy);
        }
    }
    builder.build()
}

pub fn emby_auth_header(token: Option<&str>) -> String {
    let base = r#"MediaBrowser Client="Nior", Device="Desktop", DeviceId="nior-desktop-v1", Version="1.0.0""#;
    match token.filter(|t| !t.trim().is_empty()) {
        Some(t) => format!(r#"{base}, Token="{t}""#),
        None => base.to_owned(),
    }
}

/// 构造给 `libmpv` 播放的 Emby / Jellyfin 直链 `PlayableRef`（自动附带 `X-Emby-Token` 请求头）。
pub fn playable_ref_for_media_server(url: &str, token: Option<&str>) -> PlayableRef {
    let mut headers = Vec::new();
    if let Some(t) = token.filter(|v| !v.trim().is_empty()) {
        headers.push(("X-Emby-Token".to_owned(), t.to_owned()));
        headers.push(("X-Emby-Authorization".to_owned(), emby_auth_header(Some(t))));
    }
    PlayableRef {
        location: url.to_owned(),
        headers,
    }
}

/// 鉴权并解析服务器名称与有效 Token。
pub fn authenticate(cfg: &MediaServerConfig) -> Result<MediaServerAuth> {
    let base = cfg.endpoint.trim().trim_end_matches('/');
    if !base.starts_with("http://") && !base.starts_with("https://") {
        return Err(PortError::Backend(
            "媒体服务器地址必须以 http:// 或 https:// 开头".into(),
        ));
    }
    let agent = build_agent();

    // 优先使用 API Key（Jellyfin/Emby 仪表盘生成，免登录最稳定）
    if !cfg.api_key.trim().is_empty() {
        let token = cfg.api_key.trim().to_owned();
        let info_url = format!("{base}/System/Info");
        let resp = agent
            .get(&info_url)
            .set("X-Emby-Token", &token)
            .set("X-Emby-Authorization", &emby_auth_header(Some(&token)))
            .call()
            .map_err(|e| PortError::Backend(format!("连接 Emby/Jellyfin 失败：{e}")))?;
        let text = resp
            .into_string()
            .map_err(|e| PortError::Backend(format!("读取服务器信息失败：{e}")))?;
        let val: serde_json::Value = serde_json::from_str(&text)
            .map_err(|e| PortError::Backend(format!("解析服务器响应失败：{e}")))?;
        let server_name = val
            .get("ServerName")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or("Emby / Jellyfin")
            .to_owned();

        // 尝试读取首个用户 ID（某些 Jellyfin 实例 `/Items` 需要 `userId` 上下文）
        let user_id = agent
            .get(&format!("{base}/Users"))
            .set("X-Emby-Token", &token)
            .call()
            .ok()
            .and_then(|r| r.into_string().ok())
            .and_then(|body| serde_json::from_str::<serde_json::Value>(&body).ok())
            .and_then(|arr| {
                arr.as_array()?
                    .first()?
                    .get("Id")?
                    .as_str()
                    .map(str::to_owned)
            });

        return Ok(MediaServerAuth {
            access_token: token,
            user_id,
            server_name,
        });
    }

    if cfg.username.trim().is_empty() {
        return Err(PortError::Backend(
            "请填写 API Key，或填写用户名与密码".into(),
        ));
    }

    let body = serde_json::json!({
        "Username": cfg.username.trim(),
        "Pw": cfg.password,
    });
    let resp = agent
        .post(&format!("{base}/Users/AuthenticateByName"))
        .set("Content-Type", "application/json")
        .set("X-Emby-Authorization", &emby_auth_header(None))
        .send_string(&body.to_string())
        .map_err(|e| PortError::Backend(format!("账号登录 Emby/Jellyfin 失败：{e}")))?;
    let text = resp
        .into_string()
        .map_err(|e| PortError::Backend(format!("读取登录响应失败：{e}")))?;
    let val: serde_json::Value = serde_json::from_str(&text)
        .map_err(|e| PortError::Backend(format!("解析登录响应失败：{e}")))?;

    let token = val
        .get("AccessToken")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| PortError::Backend("服务器未返回有效 AccessToken".into()))?
        .to_owned();
    let user_id = val
        .get("User")
        .and_then(|u| u.get("Id"))
        .and_then(|v| v.as_str())
        .map(str::to_owned);
    let server_name = val
        .get("ServerId")
        .and_then(|v| v.as_str())
        .map(|_| {
            if cfg.kind.eq_ignore_ascii_case("emby") {
                "Emby 媒体库".to_owned()
            } else {
                "Jellyfin 媒体库".to_owned()
            }
        })
        .unwrap_or_else(|| "Emby / Jellyfin".to_owned());

    Ok(MediaServerAuth {
        access_token: token,
        user_id,
        server_name,
    })
}

/// 从 Emby / Jellyfin 拉取电影与剧集清单（单次最多拉取 `limit` 条）。
pub fn fetch_library_items(
    endpoint: &str,
    auth: &MediaServerAuth,
    limit: usize,
) -> Result<Vec<MediaServerItem>> {
    let base = endpoint.trim().trim_end_matches('/');
    let agent = build_agent();
    let query = format!(
        "IncludeItemTypes=Movie,Episode&Recursive=true&Fields=Overview,Path,Genres,Studios,People,RunTimeTicks,CommunityRating,ProductionYear&Limit={}",
        limit.clamp(1, 5000)
    );
    let url = match auth.user_id.as_deref() {
        Some(uid) => format!("{base}/Users/{uid}/Items?{query}"),
        None => format!("{base}/Items?{query}"),
    };
    let resp = agent
        .get(&url)
        .set("X-Emby-Token", &auth.access_token)
        .set(
            "X-Emby-Authorization",
            &emby_auth_header(Some(&auth.access_token)),
        )
        .call()
        .map_err(|e| PortError::Backend(format!("拉取 Emby/Jellyfin 媒体列表失败：{e}")))?;
    let text = resp
        .into_string()
        .map_err(|e| PortError::Backend(format!("读取媒体列表响应失败：{e}")))?;
    parse_items_json(base, &auth.access_token, &text)
}

/// 解析 Emby / Jellyfin `/Items` 返回的 JSON（纯函数，便于单测）。
pub fn parse_items_json(base: &str, token: &str, body: &str) -> Result<Vec<MediaServerItem>> {
    let val: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| PortError::Backend(format!("解析 Emby/Jellyfin JSON 失败：{e}")))?;
    let Some(arr) = val.get("Items").and_then(|v| v.as_array()) else {
        return Ok(Vec::new());
    };
    let clean_base = base.trim_end_matches('/');
    let mut out = Vec::with_capacity(arr.len());

    for it in arr {
        let Some(remote_id) = it.get("Id").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) else {
            continue;
        };
        let raw_name = it
            .get("Name")
            .and_then(|v| v.as_str())
            .unwrap_or("未命名影片")
            .trim();
        let series_name = it
            .get("SeriesName")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let ep_idx = it.get("IndexNumber").and_then(|v| v.as_i64());
        let title = match (&series_name, ep_idx) {
            (Some(s), Some(ep)) => format!("{s} E{ep:02} · {raw_name}"),
            (Some(s), None) if !raw_name.contains(s.as_str()) => format!("{s} · {raw_name}"),
            _ => raw_name.to_owned(),
        };
        let year = it
            .get("ProductionYear")
            .and_then(|v| v.as_i64())
            .map(|n| n as i32);
        let overview = it
            .get("Overview")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let rating = it
            .get("CommunityRating")
            .and_then(|v| v.as_f64())
            .map(|n| n as f32);
        let duration_ms = it
            .get("RunTimeTicks")
            .and_then(|v| v.as_i64())
            .filter(|t| *t > 0)
            .map(|ticks| ticks / 10_000);
        let path = it
            .get("Path")
            .and_then(|v| v.as_str())
            .map(str::to_owned);

        let genres = it
            .get("Genres")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let studios = it
            .get("Studios")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|x| {
                        x.get("Name")
                            .and_then(|n| n.as_str())
                            .or_else(|| x.as_str())
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(str::to_owned)
                    })
                    .collect()
            })
            .unwrap_or_default();

        let mut directors = Vec::new();
        let mut actors = Vec::new();
        if let Some(people) = it.get("People").and_then(|v| v.as_array()) {
            for p in people {
                let Some(name) = p.get("Name").and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) else {
                    continue;
                };
                match p.get("Type").and_then(|v| v.as_str()).unwrap_or("") {
                    "Director" => directors.push(name.to_owned()),
                    "Actor" if actors.len() < 8 => actors.push(name.to_owned()),
                    _ => {}
                }
            }
        }

        let has_primary = it
            .get("ImageTags")
            .and_then(|t| t.get("Primary"))
            .and_then(|v| v.as_str())
            .is_some();
        let poster_url = if has_primary {
            Some(format!(
                "{clean_base}/Items/{remote_id}/Images/Primary?maxWidth=480&quality=88&api_key={token}"
            ))
        } else {
            None
        };
        let stream_url = format!("{clean_base}/Videos/{remote_id}/stream?static=true");

        out.push(MediaServerItem {
            remote_id: remote_id.to_owned(),
            title,
            year,
            overview,
            rating,
            duration_ms,
            path,
            series_name,
            genres,
            studios,
            directors,
            actors,
            has_primary_image: has_primary,
            stream_url,
            poster_url,
        });
    }
    Ok(out)
}

/// 从 Nior `stable_key`（格式 `emby:{endpoint}:{remote_id}`）提取远端 Emby/Jellyfin ItemId。
pub fn extract_remote_id_from_stable_key(stable_key: &str) -> Option<String> {
    let rest = stable_key.strip_prefix("emby:")?;
    let idx = rest.rfind(':')?;
    let id = rest[idx + 1..].trim();
    if id.is_empty() {
        None
    } else {
        Some(id.to_owned())
    }
}

/// 将 Nior 观看进度与已看状态回写给 Emby / Jellyfin 服务器（跨设备无缝接力）。
pub fn report_playback_progress(
    endpoint: &str,
    token: &str,
    user_id: Option<&str>,
    remote_id: &str,
    position_ms: i64,
    watched: bool,
) -> Result<()> {
    let base = endpoint.trim().trim_end_matches('/');
    if base.is_empty() || token.trim().is_empty() || remote_id.trim().is_empty() {
        return Ok(());
    }
    let agent = build_agent();
    let ticks = position_ms.max(0).saturating_mul(10_000);
    let body = serde_json::json!({
        "ItemId": remote_id,
        "PositionTicks": ticks,
    });
    let _ = agent
        .post(&format!("{base}/Sessions/Playing/Stopped"))
        .set("Content-Type", "application/json")
        .set("X-Emby-Token", token)
        .set("X-Emby-Authorization", &emby_auth_header(Some(token)))
        .send_string(&body.to_string());

    if watched {
        if let Some(uid) = user_id.filter(|u| !u.trim().is_empty()) {
            let _ = agent
                .post(&format!("{base}/Users/{uid}/PlayedItems/{remote_id}"))
                .set("X-Emby-Token", token)
                .set("X-Emby-Authorization", &emby_auth_header(Some(token)))
                .call();
        }
    }
    Ok(())
}

/// 下载 Emby / Jellyfin Primary 海报到 Nior 本地海报缓存（失败静默跳过，不阻断入库）。
pub fn download_poster_to(url: &str, token: &str, dest: &Path) -> bool {
    let agent = build_agent();
    let Ok(resp) = agent.get(url).set("X-Emby-Token", token).call() else {
        return false;
    };
    let mut bytes = Vec::new();
    if resp.into_reader().take(4 * 1024 * 1024).read_to_end(&mut bytes).is_err() || bytes.len() < 128 {
        return false;
    }
    if let Some(parent) = dest.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    std::fs::write(dest, &bytes).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_jellyfin_and_emby_items_and_builds_stream_ref() {
        let sample = r#"{
            "Items": [
                {
                    "Id": "abc123",
                    "Name": "Blade Runner 2049",
                    "ProductionYear": 2017,
                    "Overview": "A young blade runner's discovery...",
                    "CommunityRating": 8.1,
                    "RunTimeTicks": 98400000000,
                    "Genres": ["Sci-Fi", "Drama"],
                    "Studios": [{"Name": "Alcon Entertainment"}],
                    "People": [
                        {"Name": "Denis Villeneuve", "Type": "Director"},
                        {"Name": "Ryan Gosling", "Type": "Actor"}
                    ],
                    "ImageTags": {"Primary": "tag1"}
                },
                {
                    "Id": "ep01",
                    "Name": "Pilot",
                    "SeriesName": "Severance",
                    "IndexNumber": 1,
                    "RunTimeTicks": 34200000000
                }
            ]
        }"#;
        let items = parse_items_json("http://192.168.1.20:8096/", "tok999", sample).unwrap();
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].title, "Blade Runner 2049");
        assert_eq!(items[0].year, Some(2017));
        assert_eq!(items[0].duration_ms, Some(9_840_000));
        assert_eq!(items[0].directors, vec!["Denis Villeneuve"]);
        assert_eq!(items[0].actors, vec!["Ryan Gosling"]);
        assert!(items[0].poster_url.as_deref().unwrap().contains("Items/abc123/Images/Primary"));
        assert_eq!(items[1].title, "Severance E01 · Pilot");

        let pref = playable_ref_for_media_server(&items[0].stream_url, Some("tok999"));
        assert_eq!(pref.location, "http://192.168.1.20:8096/Videos/abc123/stream?static=true");
        assert!(pref.headers.iter().any(|(k, v)| k == "X-Emby-Token" && v == "tok999"));
        assert_eq!(
            extract_remote_id_from_stable_key("emby:http://192.168.1.20:8096:abc123").as_deref(),
            Some("abc123")
        );
        assert_eq!(extract_remote_id_from_stable_key("local:abc"), None);
    }
}
