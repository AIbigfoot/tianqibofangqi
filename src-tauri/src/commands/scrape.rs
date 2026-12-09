//! JavDB 元数据刮削、详情补全、剧集目录、截图与预告片。

#![allow(unused_imports)]

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use cinema_adapters::enrichment::{self, Enrichment};
use cinema_adapters::javdb::JavdbProvider;
use cinema_adapters::llm::{local_highlight, summarize_highlights, HighlightInput, LlmConfig};
use cinema_adapters::media_source::{
    normalize_local_root, normalized_lan_root, DirectUrlProvider, FileListProvider, LanPathProvider,
    LocalFolderProvider,
};
use cinema_adapters::mpv::MpvProber;
use cinema_adapters::online_site::{
    DownloadRegistry, DownloadState, OnlineDetail, OnlineSiteProvider, SeriesEpisode,
};
use cinema_adapters::player::MpvPlayerCore;
use cinema_adapters::thumbs;
use cinema_adapters::websearch::search_snippets;
use cinema_app::decode_quota::DecodeQuota;
use cinema_app::import_service::{ImportService, ImportStore, ScanControl, ScanReporter};
use cinema_app::metadata_service::{MetadataService, MetadataStore};
use cinema_app::playback_service::{PlaybackService, PreviewRequest};
use cinema_app::portability_service::PortabilityService;
use cinema_app::progress_service::ProgressService;
use cinema_app::search_service::{SearchQuery, SearchService};
use cinema_domain::error::{PortError, Result as PortResult};
use cinema_domain::model::{
    IdentifyState, ItemId, MediaItem, MediaSource, MetaState, PlayableRef, PlayerCmd, PlayerEvent,
    Progress, ScrapedComment, ScrapedImage, ScrapeState, ScanProgress, ScanStage, SourceId,
    SourceKind, SourceState, StreamFacts, TrackSelection,
};
use cinema_domain::ports::javdb::{JavdbClient, JavdbConfig};
use cinema_domain::ports::media_source::MediaSourceProvider;
use cinema_domain::ports::player::PlayerCore;
use cinema_domain::ports::tag_dimension::TagDimensionDef;
use cinema_domain::rules::{
    preview_allowed, ExitPolicy, ItemTags, Layout, ResumePolicy, SortMode, PREVIEW_SEGMENT_MS,
    PREVIEW_TRIGGER_MS,
};
use cinema_domain::tagging::{
    year_label_from, DIM_ACTOR, DIM_CATEGORY, DIM_DIRECTOR, DIM_DOWNLOAD, DIM_MAKER, DIM_SERIES,
    DIM_YEAR, DOWNLOAD_DONE,
};
use cinema_infra::db::Database;
use cinema_infra::now_ms;
use cinema_infra::repo::{
    CachedHighlight, CommentedItem, MediaItemRepo, MediaSourceRepo, MetadataRepo, PlaybackRepo,
    SourceRootRepo,
};
use cinema_infra::subtitle_repo::SettingRepo;
use cinema_infra::tag_repo::{DimensionRepo, ItemTagRepo, SearchIndexRepo, TagRepo};

use crate::host_window::HostWindow;
use crate::player::{FactoryHandle, MpvPlayerFactory};
use crate::privacy;
use crate::protocol;
use crate::state::*;
use crate::store::{self, DbStore};
use crate::subtitle;

use crate::commands::ai::*;
use crate::commands::library::*;
use crate::commands::multi::*;
use crate::commands::online::*;
use crate::commands::playback::*;
use crate::commands::privacy_cmd::*;
use crate::commands::storage::*;

// ---------------------------------------------------------------------------
// 元数据刮削：配置读取、状态标签与落盘路径
// ---------------------------------------------------------------------------

/// 从设置表读取数据源配置。站点地址为空时回落到内置镜像（`javdb580.com` 已失效）。
pub(crate) fn javdb_config_from(db: &Database) -> JavdbConfig {
    let base_url = SettingRepo::get(db.conn(), KEY_JAVDB_BASE_URL)
        .ok()
        .flatten()
        .map(|raw| normalize_base_url(&raw))
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| DEFAULT_JAVDB_BASE_URL.to_owned());
    let cookie = privacy::read_secret(db, KEY_JAVDB_COOKIE);
    JavdbConfig {
        base_url,
        cookie: cookie.trim().to_owned(),
    }
}

/// 规范化用户填写的站点地址：补 `https://`、去掉尾部斜杠与路径外的空白。
pub(crate) fn normalize_base_url(raw: &str) -> String {
    let mut url = raw.trim().trim_end_matches('/').to_owned();
    if url.is_empty() {
        return String::new();
    }
    if !url.starts_with("http://") && !url.starts_with("https://") {
        url = format!("https://{url}");
    }
    url
}

pub(crate) fn scrape_state_label(state: ScrapeState) -> &'static str {
    match state {
        ScrapeState::Pending => "pending",
        ScrapeState::Running => "running",
        ScrapeState::Done => "done",
        ScrapeState::Failed => "failed",
        ScrapeState::NoCode => "no_code",
    }
}

/// 本地预告片路径：条目登记了文件名且文件确实存在。
pub(crate) fn trailer_path(item: &MediaItem) -> Option<PathBuf> {
    let name = item.trailer_file.as_deref()?;
    if name.contains('/') || name.contains('\\') || name.contains("..") {
        return None;
    }
    let path = data_dir().ok()?.join("trailers").join(name);
    if path.is_file() {
        Some(path)
    } else {
        None
    }
}

/// 把图片字节包成 data URL（截图与封面共用）。
pub(crate) fn image_data_url(bytes: &[u8]) -> String {
    let mime = if bytes.starts_with(&[0xFF, 0xD8]) {
        "image/jpeg"
    } else if bytes.starts_with(b"\x89PNG") {
        "image/png"
    } else if bytes.starts_with(b"RIFF") {
        "image/webp"
    } else {
        "image/jpeg"
    };
    format!("data:{mime};base64,{}", base64_encode(bytes))
}

/// 在途去重：返回 `false` 表示这条正在刮削（自动与手动可能同时到达）。
pub(crate) fn begin_scrape(inflight: &std::sync::Mutex<std::collections::HashSet<String>>, id: &str) -> bool {
    match inflight.lock() {
        Ok(mut set) => set.insert(id.to_owned()),
        Err(_) => false,
    }
}

pub(crate) fn end_scrape(inflight: &std::sync::Mutex<std::collections::HashSet<String>>, id: &str) {
    if let Ok(mut set) = inflight.lock() {
        set.remove(id);
    }
}

/// 扫描结束后自动刮削该源里「待刮削 / 上次失败」的条目（后台线程，失败静默）。
pub(crate) fn spawn_auto_scrape(state: &AppState, source_id: SourceId) {
    let config = match state.db.lock() {
        Ok(db) => javdb_config_from(&db),
        Err(_) => return,
    };
    let store = Arc::clone(&state.store);
    let client = Arc::clone(&state.javdb);
    let inflight = Arc::clone(&state.scraping);
    let app = state.app.clone();
    std::thread::spawn(move || {
        let Ok(ids) = store.pending_ids(Some(&source_id)) else {
            return;
        };
        let total = ids.len();
        for (idx, id) in ids.iter().enumerate() {
            if !begin_scrape(&inflight, &id.0) {
                continue;
            }
            let outcome = MetadataService::new(client.as_ref(), store.as_ref())
                .scrape_one(id, &config, false);
            end_scrape(&inflight, &id.0);
            // 单条失败不影响同批其余条目：状态已写入库，界面刷新时可见
            let _ = outcome;
            let _ = app.emit(
                "scrape-progress",
                ScrapeProgressView {
                    item_id: id.0.clone(),
                    done: idx + 1,
                    total,
                },
            );
        }
    });
}

// ---------------------------------------------------------------------------
// 元数据刮削（P-06）：设置 / 单条刮削 / 批量补齐 / 详情 / 截图 / 预告片
// ---------------------------------------------------------------------------

/// 读取数据源设置并探测登录态（Cookie 为空时只回报「未登录」）。
///
/// 探测要访问站点，因此走 `spawn_blocking`：同步命令跑在主线程上会卡住界面。
#[tauri::command]
pub(crate) async fn javdb_settings(
    state: State<'_, AppState>,
) -> std::result::Result<JavdbSettingsView, String> {
    let config = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        javdb_config_from(&db)
    };
    let client = Arc::clone(&state.javdb);
    tauri::async_runtime::spawn_blocking(move || {
        let login = client.login_state(&config);
        let (logged_in, username, message) = match &login {
            Ok(state) => (
                state.logged_in,
                state.username.clone(),
                if state.logged_in {
                    Some("Cookie 有效，评论与预告片可用".to_string())
                } else if config.has_cookie() {
                    Some("Cookie 已失效，请重新复制".to_string())
                } else {
                    Some("未填写 Cookie：可刮削标题/封面/截图/标签，评论与预告片需登录".to_string())
                },
            ),
            Err(err) => (false, None, Some(err.reason().to_owned())),
        };
        let has_cookie = config.has_cookie();
        JavdbSettingsView {
            base_url: config.base_url,
            has_cookie,
            logged_in,
            username,
            message,
        }
    })
    .await
    .map_err(|e| format!("读取数据源设置失败：{e}"))
}

/// 保存数据源设置并立即验证 Cookie。
#[tauri::command]
pub(crate) async fn save_javdb_settings(
    state: State<'_, AppState>,
    base_url: String,
    cookie: String,
) -> std::result::Result<JavdbSettingsView, String> {
    let base = normalize_base_url(&base_url);
    if base.is_empty() {
        return Err("请填写数据源站点地址".into());
    }
    // Cookie 头不能含换行：粘贴时常带折行，这里统一清掉
    let cookie = cookie.replace(['\r', '\n'], "").trim().to_owned();
    // 留空表示「保留已保存的 Cookie」：界面不回显 Cookie，避免误把旧值覆盖掉
    let cookie = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let effective = if cookie.is_empty() {
            privacy::read_secret(&db, KEY_JAVDB_COOKIE)
        } else {
            cookie
        };
        SettingRepo::set(db.conn(), KEY_JAVDB_BASE_URL, &base).map_err(|e| e.to_string())?;
        privacy::write_secret(&db, KEY_JAVDB_COOKIE, &effective)?;
        effective
    };

    let config = JavdbConfig {
        base_url: base.clone(),
        cookie,
    };
    let client = Arc::clone(&state.javdb);
    tauri::async_runtime::spawn_blocking(move || {
        let login = client.login_state(&config);
        let (logged_in, username, message) = match &login {
            Ok(state) => (
                state.logged_in,
                state.username.clone(),
                if state.logged_in {
                    Some("Cookie 有效，评论与预告片可用".to_string())
                } else if config.has_cookie() {
                    Some("Cookie 已保存，但站点未识别到登录态，请检查是否复制完整".to_string())
                } else {
                    Some("已保存（未填写 Cookie）".to_string())
                },
            ),
            Err(err) => (false, None, Some(err.reason().to_owned())),
        };
        let has_cookie = config.has_cookie();
        JavdbSettingsView {
            base_url: config.base_url,
            has_cookie,
            logged_in,
            username,
            message,
        }
    })
    .await
    .map_err(|e| format!("保存数据源设置失败：{e}"))
}

/// 刮削单个条目。`force = false` 时已完成的条目直接跳过。
///
/// 网络抓取与图片下载都走 `spawn_blocking`；同一时间只允许一条在途（自动与手动去重）。
#[tauri::command]
pub(crate) async fn scrape_item(
    state: State<'_, AppState>,
    item_id: String,
    force: Option<bool>,
) -> std::result::Result<ScrapeResultView, String> {
    let target_id = ItemId::from(item_id.clone());
    // 在线站点源的详情页字段由站点自己给出，不走 javdb 的番号搜索
    let online = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        match MediaItemRepo::get(db.conn(), &target_id).map_err(|e| e.to_string())? {
            Some(item) if item.url.is_some() => {
                let src = MediaSourceRepo::get(db.conn(), &item.source_id)
                    .map_err(|e| e.to_string())?;
                matches!(src.map(|value| value.kind), Some(SourceKind::OnlineSite))
            }
            _ => false,
        }
    };
    if online {
        let store = Arc::clone(&state.store);
        let downloads = Arc::clone(&state.downloads);
        let inflight = Arc::clone(&state.scraping);
        let id = target_id;
        return tauri::async_runtime::spawn_blocking(move || {
            if !begin_scrape(&inflight, &id.0) {
                return Err("该条目正在刮削中".to_string());
            }
            let built = (ytdlp_path(), poster_dir(), streams_dir());
            let outcome = match built {
                (Ok(ytdlp), Ok(covers), Ok(streams)) => {
                    let provider = OnlineSiteProvider::new(ytdlp, covers, streams, downloads);
                    scrape_online_item(store.as_ref(), &provider, &id)
                }
                _ => Err("未找到 yt-dlp 或缓存目录不可用".to_string()),
            };
            end_scrape(&inflight, &id.0);
            Ok(match outcome {
                Ok((comments, screenshots)) => ScrapeResultView {
                    item_id: id.0.clone(),
                    state: scrape_state_label(ScrapeState::Done).to_owned(),
                    comments,
                    screenshots,
                    trailer_saved: false,
                    message: None,
                },
                Err(reason) => {
                    // 构造提供者之前就失败时也要把状态落到界面上
                    let _ = store.set_scrape_state(&id, ScrapeState::Failed, Some(&reason));
                    ScrapeResultView {
                        item_id: id.0.clone(),
                        state: scrape_state_label(ScrapeState::Failed).to_owned(),
                        comments: 0,
                        screenshots: 0,
                        trailer_saved: false,
                        message: Some(reason),
                    }
                }
            })
        })
        .await
        .map_err(|e| format!("刮削任务异常中止：{e}"))?;
    }

    let config = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        javdb_config_from(&db)
    };
    let store = Arc::clone(&state.store);
    let client = Arc::clone(&state.javdb);
    let inflight = Arc::clone(&state.scraping);
    let force = force.unwrap_or(true);
    tauri::async_runtime::spawn_blocking(move || {
        let id = ItemId::from(item_id);
        if !begin_scrape(&inflight, &id.0) {
            return Err("该条目正在刮削中".to_string());
        }
        let outcome = MetadataService::new(client.as_ref(), store.as_ref())
            .scrape_one(&id, &config, force);
        end_scrape(&inflight, &id.0);
        Ok(match outcome {
            Ok(done) => ScrapeResultView {
                item_id: done.item_id,
                state: scrape_state_label(done.state).to_owned(),
                comments: done.comments,
                screenshots: done.screenshots,
                trailer_saved: done.trailer_saved,
                message: None,
            },
            Err(err) => ScrapeResultView {
                item_id: id.0,
                state: scrape_state_label(ScrapeState::Failed).to_owned(),
                comments: 0,
                screenshots: 0,
                trailer_saved: false,
                message: Some(err.reason().to_owned()),
            },
        })
    })
    .await
    .map_err(|e| format!("刮削任务异常中止：{e}"))?
}

/// 外部元数据补全结果：实际使用的源与本次真正写入的字段。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EnrichResultView {
    /// `javlibrary` | `hanime`；没找到任何数据时为空。
    pub(crate) source: String,
    pub(crate) applied: Vec<String>,
    pub(crate) message: Option<String>,
}

pub(crate) fn union_values(base: &[String], extra: &[String]) -> Vec<String> {
    let mut out: Vec<String> = base.to_vec();
    for value in extra {
        let text = value.trim();
        if !text.is_empty() && !out.iter().any(|existing| existing == text) {
            out.push(text.to_owned());
        }
    }
    out
}

/// 把一个维度的补全值并入已有标签；没有新值时不写库。
pub(crate) fn apply_dimension(
    store: &DbStore,
    item_id: &ItemId,
    dimension: &str,
    label: &str,
    base: &[String],
    extra: &[String],
    applied: &mut Vec<String>,
) -> std::result::Result<(), String> {
    if extra.is_empty() {
        return Ok(());
    }
    let merged = union_values(base, extra);
    if merged.len() == base.len() {
        return Ok(());
    }
    store
        .replace_metadata_tags(item_id, dimension, &merged)
        .map_err(|err| err.reason().to_owned())?;
    applied.push(label.to_owned());
    Ok(())
}

/// 用 JavLibrary / hanime.tv 补全条目资料：只填空字段，已有值一律不覆盖。
///
/// `source`：`auto`（默认，先 JavLibrary 后 hanime.tv）/ `javlibrary` / `hanime`。
/// 两个源都不可用或没匹配到时不改库，把原因放在 `message` 里返回。
#[tauri::command]
pub(crate) async fn enrich_item(
    state: State<'_, AppState>,
    item_id: String,
    source: Option<String>,
) -> std::result::Result<EnrichResultView, String> {
    let mode = match source.as_deref().map(str::trim).unwrap_or("auto") {
        "javlibrary" => "javlibrary",
        "hanime" => "hanime",
        _ => "auto",
    };
    let id = ItemId::from(item_id);
    let (item, existing_shots, tags) = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let item = MediaItemRepo::get(db.conn(), &id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("条目不存在：{}", id.0))?;
        let shots = MetadataRepo::screenshots(db.conn(), &id).map_err(|e| e.to_string())?;
        let tags = ItemTagRepo::of_item(db.conn(), &id).map_err(|e| e.to_string())?;
        (item, shots, tags)
    };
    let store = Arc::clone(&state.store);

    tauri::async_runtime::spawn_blocking(move || {
        enrich_blocking(store.as_ref(), item, existing_shots, tags, mode)
    })
    .await
    .map_err(|e| format!("补全任务异常中止：{e}"))?
}

/// 用 JavLibrary / hanime.tv 补全条目的实际逻辑（阻塞，供单条命令与批量补齐共用）。
///
/// 只填空字段，已有值一律不覆盖；两个源都没匹配到时不改库，把原因放在 `message` 里。
pub(crate) fn enrich_blocking(
    store: &DbStore,
    item: MediaItem,
    existing_shots: Vec<ScrapedImage>,
    tags: ItemTags,
    mode: &str,
) -> std::result::Result<EnrichResultView, String> {
        let title = item.title.clone();
        let code = item.external_code.clone().unwrap_or_default();
        let mut notes: Vec<String> = Vec::new();
        let mut found: Option<(&'static str, Enrichment)> = None;

        if mode != "hanime" {
            if code.trim().is_empty() {
                notes.push("条目没有番号，JavLibrary 无法匹配".to_owned());
            } else {
                match enrichment::from_javlibrary(&code) {
                    Ok(Some(value)) => found = Some(("javlibrary", value)),
                    Ok(None) => notes.push("JavLibrary 未找到该番号".to_owned()),
                    Err(err) => notes.push(format!("JavLibrary 查询失败：{}", err.reason())),
                }
            }
        }
        if found.is_none() && mode != "javlibrary" {
            match enrichment::from_hanime(&title) {
                Ok(Some(value)) => found = Some(("hanime", value)),
                Ok(None) => notes.push("hanime.tv 未匹配到该作品".to_owned()),
                Err(err) => notes.push(format!("hanime.tv 查询失败：{}", err.reason())),
            }
        }
        let Some((source_name, enrichment)) = found else {
            return Ok(EnrichResultView {
                source: String::new(),
                applied: Vec::new(),
                message: Some(notes.join("；")),
            });
        };

        let mut item = item;
        let mut applied: Vec<String> = Vec::new();
        let empty = |value: Option<&str>| value.map(|text| text.trim().is_empty()).unwrap_or(true);

        if empty(item.overview.as_deref()) {
            if let Some(value) = enrichment
                .overview
                .clone()
                .filter(|text| !text.trim().is_empty())
            {
                item.overview = Some(value);
                applied.push("简介".to_owned());
            }
        }
        if empty(item.release_date.as_deref()) {
            if let Some(value) = enrichment.release_date.clone() {
                item.year = value
                    .get(0..4)
                    .and_then(|year| year.parse::<i32>().ok())
                    .or(item.year);
                item.release_date = Some(value);
                applied.push("发行日期".to_owned());
            }
        }
        if item.duration_ms.is_none() {
            if let Some(value) = enrichment.duration_ms {
                item.duration_ms = Some(value);
                applied.push("时长".to_owned());
            }
        }
        if item.rating.is_none() {
            if let Some(value) = enrichment.rating {
                item.rating = Some(value);
                applied.push("评分".to_owned());
            }
        }
        if empty(item.external_code.as_deref()) {
            if let Some(value) = enrichment.external_code.clone() {
                item.external_code = Some(value);
                applied.push("番号".to_owned());
            }
        }
        if empty(item.detail_url.as_deref()) {
            if let Some(value) = enrichment.detail_url.clone() {
                item.detail_url = Some(value);
                applied.push("详情链接".to_owned());
            }
        }
        if empty(Some(item.title.as_str())) || item.title.trim() == "未命名" {
            if let Some(value) = enrichment.title.clone() {
                item.title = value;
                applied.push("标题".to_owned());
            }
        }
        // 封面：外部源给出封面地址且本地没有可用海报文件时，下载后落盘。
        // 注意判定的是**文件**而不是 `poster_id`：库里记了 id 但文件被删 / 没落盘时，
        // 界面仍然是占位图，必须重下。
        if item
            .poster_id
            .as_deref()
            .map(|poster| !store.poster_file_exists(poster))
            .unwrap_or(true)
        {
            if let Some(url) = enrichment.cover_url.as_deref() {
                if let Ok(bytes) = enrichment::fetch_bytes(url) {
                    if !bytes.is_empty() {
                        if let Ok(poster_id) = store.write_poster(&item.id, &bytes) {
                            item.poster_id = Some(poster_id);
                            applied.push("封面".to_owned());
                        }
                    }
                }
            }
        }

        // 剧照：外部源提供样品图时最多取 3 张；已有截图保留，按地址去重
        let mut shots = existing_shots;
        let mut added_shots = 0usize;
        for (index, url) in enrichment
            .screenshots
            .iter()
            .take(enrichment::MAX_SCREENSHOTS)
            .enumerate()
        {
            if shots
                .iter()
                .any(|shot| shot.source_url.as_deref() == Some(url.as_str()))
            {
                continue;
            }
            let Ok(bytes) = enrichment::fetch_bytes(url) else {
                continue;
            };
            let file_name = format!("{}-enrich{}.jpg", item.id.0, index + 1);
            if store.write_screenshot(&item.id, &file_name, &bytes).is_ok() {
                shots.push(ScrapedImage {
                    file_name,
                    source_url: Some(url.clone()),
                });
                added_shots += 1;
            }
        }
        if added_shots > 0 {
            store
                .replace_screenshots(&item.id, &shots)
                .map_err(|err| err.reason().to_owned())?;
            applied.push(format!("截图 {added_shots} 张"));
        }

        let base = |dimension: &str| tags.get(dimension).cloned().unwrap_or_default();
        apply_dimension(
            &store,
            &item.id,
            DIM_CATEGORY,
            "类别",
            &base(DIM_CATEGORY),
            &enrichment.categories,
            &mut applied,
        )?;
        apply_dimension(
            &store,
            &item.id,
            DIM_SERIES,
            "系列",
            &base(DIM_SERIES),
            &enrichment.series,
            &mut applied,
        )?;
        apply_dimension(
            &store,
            &item.id,
            DIM_MAKER,
            "制作商",
            &base(DIM_MAKER),
            &enrichment.maker,
            &mut applied,
        )?;
        apply_dimension(
            &store,
            &item.id,
            DIM_DIRECTOR,
            "导演",
            &base(DIM_DIRECTOR),
            &enrichment.director,
            &mut applied,
        )?;
        apply_dimension(
            &store,
            &item.id,
            DIM_ACTOR,
            "演员",
            &base(DIM_ACTOR),
            &enrichment.actors,
            &mut applied,
        )?;
        let year_values: Vec<String> =
            year_label_from(item.release_date.as_deref(), item.year)
                .into_iter()
                .collect();
        apply_dimension(
            &store,
            &item.id,
            DIM_YEAR,
            "年份",
            &base(DIM_YEAR),
            &year_values,
            &mut applied,
        )?;

        if applied.is_empty() {
            return Ok(EnrichResultView {
                source: source_name.to_owned(),
                applied,
                message: Some(if notes.is_empty() {
                    "没有可补充的新字段".to_owned()
                } else {
                    notes.join("；")
                }),
            });
        }

        item.scraped_at = Some(now_ms());
        item.meta_state = MetaState::Complete;
        store
            .save_scraped(&item)
            .map_err(|err| err.reason().to_owned())?;
        store
            .reindex_item(&item.id)
            .map_err(|err| err.reason().to_owned())?;
        Ok(EnrichResultView {
            source: source_name.to_owned(),
            applied,
            message: None,
        })
}

/// 批量补齐的回执：处理数量 + 仍未补齐的缺口，界面据此如实提示。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScrapeBatchView {
    /// 本轮实际处理（成功或失败都算处理过）的条目数。
    pub(crate) processed: usize,
    /// 本轮计划处理的条目数。
    pub(crate) total: usize,
    /// 本轮从视频抽帧补过截图的影片数。
    pub(crate) shots_filled: usize,
    /// 本轮抓取失败的条目数。
    pub(crate) failed: usize,
    /// 失败原因样本（最多 5 条），供界面如实展示。
    pub(crate) failures: Vec<String>,
    /// 处理完后仍没有封面的条目数。
    pub(crate) covers_missing: usize,
    /// 处理完后仍没有任何元数据标签的条目数。
    pub(crate) tags_missing: usize,
    /// 处理完后仍没有短评的已刮削条目数。
    pub(crate) comments_missing: usize,
    /// 数据源是否已登录：短评只有登录后才能抓。
    pub(crate) logged_in: bool,
}

/// 批量补齐：刮削缺封面 / 缺标签 / 未完成的条目（可按源限定），逐条上报进度。
///
/// - 已 `done` 但封面或标签缺失的条目也会被重新抓取（数据源偶发失败不等于补全）；
/// - 数据源已登录时，顺手重试「已完成但没有任何短评」的条目；
/// - 每条处理完都会检查截图，不足 10 张就从本地视频抽帧补满；
/// - 结束时汇报剩余的封面 / 标签 / 短评缺口与失败原因，不笼统宣称「全部完成」。
#[tauri::command]
pub(crate) async fn scrape_missing(
    state: State<'_, AppState>,
    source_id: Option<String>,
) -> std::result::Result<ScrapeBatchView, String> {
    let (config, sources, series_cutoff) = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        (
            javdb_config_from(&db),
            MediaSourceRepo::list(db.conn()).map_err(|e| e.to_string())?,
            store::series_cutoff(&db, KEY_SERIES_CUTOFF).unwrap_or(i64::MAX),
        )
    };
    let has_cookie = config.has_cookie();
    let online_provider = match (ytdlp_path(), poster_dir(), streams_dir()) {
        (Ok(ytdlp), Ok(covers), Ok(streams)) => Some(Arc::new(OnlineSiteProvider::new(
            ytdlp,
            covers,
            streams,
            Arc::clone(&state.downloads),
        ))),
        _ => None,
    };
    let store = Arc::clone(&state.store);
    let client = Arc::clone(&state.javdb);
    let inflight = Arc::clone(&state.scraping);
    let app = state.app.clone();
    let scope = source_id.map(SourceId::from);
    tauri::async_runtime::spawn_blocking(move || {
        // 在线站点源的条目没有番号，番号搜索对它们永远走不通；
        // 批量补齐时改走详情页路径（与导入后的自动补齐一致）
        let online_sources: std::collections::HashSet<SourceId> = sources
            .iter()
            .filter(|src| src.kind == SourceKind::OnlineSite)
            .map(|src| src.id.clone())
            .collect();

        let mut ids = store
            .ids_missing_metadata(scope.as_ref())
            .map_err(|e| e.reason().to_owned())?;
        // 已完成的条目只在「缺短评」时才需要重试：
        // 在线源详情页本身带短评（不需要 Cookie）；javdb 源则只有登录后才可能抓到。
        let mut seen: std::collections::HashSet<String> =
            ids.iter().map(|id| id.0.clone()).collect();
        for id in store
            .ids_done_without_comments(scope.as_ref())
            .unwrap_or_default()
        {
            if seen.contains(&id.0) {
                continue;
            }
            let online = store
                .item(&id)
                .map(|item| online_sources.contains(&item.source_id))
                .unwrap_or(false);
            if online || has_cookie {
                seen.insert(id.0.clone());
                ids.push(id);
            }
        }
        // 系列回填：解析「清單」上线前抓过的在线条目没有系列信息，分批重抓一次。
        // 用 cutoff 与批量上限控制规模，重抓成功会刷新 scraped_at，不会重复入队。
        let scope_is_online = scope
            .as_ref()
            .map(|id| online_sources.contains(id))
            .unwrap_or(scope.is_none());
        if scope_is_online {
            for id in store
                .online_items_before_series_cutoff(scope.as_ref(), series_cutoff, SERIES_BATCH_LIMIT)
                .unwrap_or_default()
            {
                if seen.insert(id.0.clone()) {
                    ids.push(id);
                }
            }
        }

        let total = ids.len();
        // 先报一次总数：进度条立刻知道总量，不必等第一条处理完才有数字
        let _ = app.emit(
            "scrape-progress",
            ScrapeProgressView {
                item_id: String::new(),
                done: 0,
                total,
            },
        );
        let mut done = 0usize;
        let mut failed = 0usize;
        let mut failures: Vec<String> = Vec::new();
        let mut shots_filled = 0usize;
        for (idx, id) in ids.iter().enumerate() {
            if begin_scrape(&inflight, &id.0) {
                let item = store.item(id).ok();
                let online = item
                    .as_ref()
                    .map(|value| online_sources.contains(&value.source_id))
                    .unwrap_or(false);
                // 进列表的条目都已经缺东西，必须 force：否则已完成条目会被直接跳过
                let force = true;
                let mut outcome = match (online, online_provider.as_ref()) {
                    (true, Some(provider)) => {
                        scrape_online_item(store.as_ref(), provider.as_ref(), id).map(|_| ())
                    }
                    _ => MetadataService::new(client.as_ref(), store.as_ref())
                        .scrape_one(id, &config, force)
                        .map(|_| ())
                        .map_err(|err| err.reason().to_owned()),
                };
                // 本地源没有番号、或 javdb 没收录时，番号搜索永远失败；
                // 这类条目改走 JavLibrary（有番号）与 hanime.tv（按标题）补一次，
                // 否则它们永远拿不到封面和标签。
                if !online {
                    let no_tags = store
                        .item_tags(id)
                        .map(|tags| tags.is_empty())
                        .unwrap_or(true);
                    // 封面登记了但文件缺失时也要走外部补全：否则 javdb 成功但封面
                    // 没下载下来的条目会永远停在占位图。
                    let cover_missing = item
                        .as_ref()
                        .map(|value| {
                            value
                                .poster_id
                                .as_deref()
                                .map(|poster| !store.poster_file_exists(poster))
                                .unwrap_or(true)
                        })
                        .unwrap_or(false);
                    if outcome.is_err() || no_tags || cover_missing {
                        if let Some(target) = item.clone() {
                            let shots = store.screenshots(id).unwrap_or_default();
                            let tags = store.item_tags(id).unwrap_or_default();
                            if let Ok(view) =
                                enrich_blocking(store.as_ref(), target, shots, tags, "auto")
                            {
                                if !view.applied.is_empty() {
                                    outcome = Ok(());
                                }
                            }
                        }
                    }
                }
                if let Err(reason) = outcome {
                    failed += 1;
                    let title = item
                        .as_ref()
                        .map(|value| value.title.clone())
                        .unwrap_or_else(|| id.0.clone());
                    eprintln!("[补齐元数据] {title} 抓取失败：{reason}");
                    if failures.len() < 5 {
                        failures.push(format!("{title}：{reason}"));
                    }
                }
                // 截图补足：先读库里已有的，不足 10 张就从本地视频抽帧
                if let Some(item) = item.as_ref() {
                    if let Some(source) = sources.iter().find(|src| src.id == item.source_id) {
                        if let Ok(shots) = store.screenshots(&item.id) {
                            let (_, added) =
                                top_up_screenshots(store.as_ref(), item, source, shots);
                            if added > 0 {
                                shots_filled += 1;
                            }
                        }
                    }
                }
                end_scrape(&inflight, &id.0);
                done += 1;
            }
            let _ = app.emit(
                "scrape-progress",
                ScrapeProgressView {
                    item_id: id.0.clone(),
                    done: idx + 1,
                    total,
                },
            );
        }
        let (covers_missing, tags_missing) = store.metadata_gaps(scope.as_ref()).unwrap_or((0, 0));
        let comments_missing = store
            .ids_done_without_comments(scope.as_ref())
            .map(|list| list.len())
            .unwrap_or(0);
        eprintln!(
            "[补齐元数据] 处理 {done}/{total} 条，失败 {failed} 条；仍缺封面 {covers_missing}、缺标签 {tags_missing}、缺短评 {comments_missing}"
        );
        Ok::<ScrapeBatchView, String>(ScrapeBatchView {
            processed: done,
            total,
            shots_filled,
            failed,
            failures,
            covers_missing,
            tags_missing,
            comments_missing,
            logged_in: has_cookie,
        })
    })
    .await
    .map_err(|e| format!("批量刮削异常中止：{e}"))?
}

pub(crate) fn episode_note_of(overview: Option<&str>) -> Option<String> {
    let text = overview?.trim();
    if text.chars().count() <= 16 && text.contains('集') {
        Some(text.to_owned())
    } else {
        None
    }
}

pub(crate) fn episode_item_id(stable_key: &str) -> ItemId {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in stable_key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    ItemId(format!("it-{hash:016x}"))
}

/// 一部剧的一集。`item_id` 为空表示页面标明未解锁，不能播放。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EpisodeView {
    pub(crate) item_id: Option<String>,
    pub(crate) season: u32,
    pub(crate) number: u32,
    pub(crate) title: String,
    pub(crate) unavailable: bool,
    pub(crate) position_ms: i64,
    pub(crate) watched: bool,
}

/// 读取一部剧的公开选集，并把可播放的各集登记成隐藏条目，方便按集记进度。
///
/// 联网解析放阻塞线程池，避免断网或慢站点冻结主窗口。
#[tauri::command]
pub(crate) async fn series_outline(
    app: AppHandle,
    item_id: String,
) -> std::result::Result<Vec<EpisodeView>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let (item, src) = load_item(&state, &item_id)?;
        if src.kind != SourceKind::OnlineSite {
            return Ok(Vec::new());
        }
        let page = item.url.clone().or(item.detail_url.clone()).unwrap_or_default();
        if page.is_empty() {
            return Ok(Vec::new());
        }
        let (Ok(ytdlp), Ok(covers), Ok(streams)) = (ytdlp_path(), poster_dir(), streams_dir())
        else {
            return Ok(Vec::new());
        };
        let provider = OnlineSiteProvider::new(ytdlp, covers, streams, Arc::clone(&state.downloads));
        let episodes = provider
            .series_episodes(&page)
            .map_err(|err| err.reason().to_string())?;
        if episodes.is_empty() {
            return Ok(Vec::new());
        }
        let mut out = Vec::with_capacity(episodes.len());
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        for episode in episodes {
            out.push(episode_view(&db, &item, &src, &episode)?);
        }
        Ok(out)
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(crate) fn episode_view(
    db: &cinema_infra::db::Database,
    parent: &MediaItem,
    src: &MediaSource,
    episode: &SeriesEpisode,
) -> std::result::Result<EpisodeView, String> {
    if episode.unavailable {
        return Ok(EpisodeView {
            item_id: None,
            season: episode.season,
            number: episode.number,
            title: episode.title.clone(),
            unavailable: true,
            position_ms: 0,
            watched: false,
        });
    }
    let stable_key = format!("{}|{}", src.id.as_str(), episode.url.trim_end_matches('/'));
    let id = episode_item_id(&stable_key);
    let title = if episode.title.starts_with('第') {
        episode.title.clone()
    } else {
        format!("第{}集 {}", episode.number, episode.title)
    };
    let saved = MediaItemRepo::upsert_episode(
        db.conn(),
        &id,
        &parent.id,
        &src.id,
        &stable_key,
        &episode.url,
        &title,
    )
    .map_err(|err| err.to_string())?;
    let progress = PlaybackRepo::get(db.conn(), &saved).map_err(|err| err.to_string())?;
    let watched = PlaybackRepo::is_watched(db.conn(), &saved).map_err(|err| err.to_string())?;
    Ok(EpisodeView {
        item_id: Some(saved.as_str().to_string()),
        season: episode.season,
        number: episode.number,
        title,
        unavailable: false,
        position_ms: progress.map(|row| row.position_ms).unwrap_or(0),
        watched,
    })
}

/// 条目详情：元数据 + 截图 + 十条高赞短评 + 五类标签。
#[tauri::command]
pub(crate) fn item_detail(
    state: State<'_, AppState>,
    item_id: String,
) -> std::result::Result<ItemDetailView, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let id = ItemId::from(item_id);
    let item = MediaItemRepo::get(db.conn(), &id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("条目不存在：{}", id.0))?;
    let shots = MetadataRepo::screenshots(db.conn(), &id).map_err(|e| e.to_string())?;
    let comments = MetadataRepo::comments(db.conn(), &id).map_err(|e| e.to_string())?;
    let tags = ItemTagRepo::of_item(db.conn(), &id).map_err(|e| e.to_string())?;
    let group = |dimension: &str| tags.get(dimension).cloned().unwrap_or_default();
    let src_opt = MediaSourceRepo::get(db.conn(), &item.source_id)
        .ok()
        .flatten();
    let online = src_opt
        .as_ref()
        .map(|src| src.kind == SourceKind::OnlineSite)
        .unwrap_or(false);
    let source_name = src_opt.map(|src| src.name);
    // 已有完整视频文件（≥1MB）时不再提供下载入口，避免重复下载。
    // 用持久化的「已下载」标签判定：下载完成时与启动回填时写入，避免每次打开
    // 详情都去扫描（可能位于网络盘的）下载目录而卡顿。
    let downloaded = tags
        .get(DIM_DOWNLOAD)
        .map(|values| values.iter().any(|value| value == DOWNLOAD_DONE))
        .unwrap_or(false);
    let resolution = tags
        .get(cinema_domain::tagging::DIM_QUALITY)
        .and_then(|v| v.first().cloned());
    let subtitle_tags = group(cinema_domain::tagging::DIM_SUBTITLE);
    let progress = cinema_infra::repo::PlaybackRepo::get(db.conn(), &id).ok().flatten();
    let position_ms = progress.map(|p| p.position_ms).unwrap_or(0);
    let watched = tags
        .get(cinema_domain::tagging::DIM_WATCH)
        .map(|v| v.iter().any(|x| x == "已看"))
        .unwrap_or(false);

    Ok(ItemDetailView {
        id: item.id.0.clone(),
        title: item.title.clone(),
        code: item.external_code.clone(),
        release_date: item.release_date.clone(),
        duration_ms: item.duration_ms,
        rating: item.rating,
        detail_url: item.detail_url.clone(),
        has_poster: item.poster_id.is_some(),
        screenshots: shots.into_iter().map(|shot| shot.file_name).collect(),
        comments: comments
            .into_iter()
            .map(|comment| CommentView {
                author: comment.author,
                score: comment.score,
                content: comment.content,
                likes: comment.likes,
                posted_at: comment.posted_at,
            })
            .collect(),
        categories: group(DIM_CATEGORY),
        series: group(DIM_SERIES),
        maker: group(DIM_MAKER),
        director: group(DIM_DIRECTOR),
        actors: group(DIM_ACTOR),
        has_trailer: trailer_path(&item).is_some() || item.trailer_url.is_some(),
        trailer_url: item.trailer_url.clone(),
        online,
        downloaded,
        scrape_state: scrape_state_label(item.scrape_state).to_owned(),
        scrape_error: item.scrape_error.clone(),
        overview: item.overview.clone(),
        size_bytes: item.size_bytes,
        rel_path: item.rel_path.clone(),
        source_name,
        resolution,
        subtitle_tags,
        position_ms,
        watched,
    })
}

/// 同系列条目（详情页「系列」列表用）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SeriesPeerView {
    pub(crate) item_id: String,
    pub(crate) title: String,
    pub(crate) code: Option<String>,
    pub(crate) has_poster: bool,
}

/// 与该条目共享「系列」取值的其他库内条目，按入库时间排序（系列作品通常按序导入）。
///
/// 条目本身没有系列标签时返回空列表，界面据此不渲染系列区块。
#[tauri::command]
pub(crate) fn series_peers(
    state: State<'_, AppState>,
    item_id: String,
) -> std::result::Result<Vec<SeriesPeerView>, String> {
    let id = ItemId::from(item_id);
    let (names, ids) = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let tags = ItemTagRepo::of_item(db.conn(), &id).map_err(|e| e.to_string())?;
        let names = tags.get(DIM_SERIES).cloned().unwrap_or_default();
        let ids = MediaItemRepo::ids_by_tag_names(db.conn(), DIM_SERIES, &names)
            .map_err(|e| e.to_string())?;
        (names, ids)
    };
    if names.is_empty() {
        return Ok(Vec::new());
    }
    let mut peers: Vec<MediaItem> = Vec::new();
    for peer_id in ids {
        if peer_id == id {
            continue;
        }
        if let Ok(item) = state.store.item(&peer_id) {
            peers.push(item);
        }
    }
    peers.sort_by(|a, b| a.created_at.cmp(&b.created_at).then_with(|| a.title.cmp(&b.title)));
    Ok(peers
        .into_iter()
        .map(|item| SeriesPeerView {
            has_poster: item
                .poster_id
                .as_deref()
                .map(|poster| state.store.poster_file_exists(poster))
                .unwrap_or(false),
            item_id: item.id.0,
            title: item.title,
            code: item.external_code,
        })
        .collect())
}

/// 读一张刮削截图（`<数据目录>/shots/<file_name>`），返回 data URL。
#[tauri::command]
pub(crate) fn item_screenshot(
    state: State<'_, AppState>,
    item_id: String,
    file_name: String,
) -> std::result::Result<String, String> {
    let _ = (state, item_id);
    // 边界校验：文件名来自库内登记，不接受任何路径分隔
    if file_name.contains('/') || file_name.contains('\\') || file_name.contains("..") {
        return Ok(String::new());
    }
    let path = data_dir()?.join("shots").join(&file_name);
    if !path.is_file() {
        return Ok(String::new());
    }
    let bytes = std::fs::read(&path).map_err(|e| e.to_string())?;
    Ok(image_data_url(&bytes))
}

/// 详情页截图的目标张数：不足时从视频里按随机时间抽帧补满。
pub(crate) const DETAIL_SHOTS_TARGET: usize = 10;

/// 详情页截图补足：不足 [`DETAIL_SHOTS_TARGET`] 张时，从视频文件按随机时间抽帧，
/// 按时间升序追加。没有可读的视频文件（在线源尚未下载完）时原样返回。
#[tauri::command]
pub(crate) async fn fill_screenshots(
    state: State<'_, AppState>,
    item_id: String,
) -> std::result::Result<Vec<String>, String> {
    let (item, source) = load_item(&state, &item_id)?;
    let store = Arc::clone(&state.store);
    let shots = store
        .screenshots(&item.id)
        .map_err(|err| err.reason().to_owned())?;
    tauri::async_runtime::spawn_blocking(move || {
        let (all, _) = top_up_screenshots(store.as_ref(), &item, &source, shots);
        Ok(all.into_iter().map(|shot| shot.file_name).collect())
    })
    .await
    .map_err(|e| format!("补足截图任务异常中止：{e}"))?
}

/// 截图补足（详情页与批量维护共用）：不足 10 张时按随机时间从视频抽帧。
///
/// 返回补完后的截图列表与本轮新增张数；没有视频文件 / 读不到时长时原样返回。
pub(crate) fn top_up_screenshots(
    store: &DbStore,
    item: &MediaItem,
    source: &MediaSource,
    shots: Vec<ScrapedImage>,
) -> (Vec<ScrapedImage>, usize) {
    if shots.len() >= DETAIL_SHOTS_TARGET {
        return (shots, 0);
    }
    let Some(video) = item_video_file(item, source) else {
        return (shots, 0);
    };
    let Some(duration_ms) = item.duration_ms.filter(|ms| *ms > 0).or_else(|| {
        MpvProber::new()
            .ok()
            .and_then(|prober| prober.probe(video.to_string_lossy().as_ref()).ok())
            .and_then(|facts| facts.duration_ms)
    }) else {
        return (shots, 0);
    };
    let need = DETAIL_SHOTS_TARGET - shots.len();
    let times = thumbs::random_times(duration_ms as f64 / 1000.0, need);
    if times.is_empty() {
        return (shots, 0);
    }

    let mut all = shots;
    let mut added = 0usize;
    for (index, secs) in times.iter().enumerate() {
        // 每帧独占一个临时目录：mpv 的 image 输出文件名固定，共用会互相覆盖
        let work = std::env::temp_dir().join(format!(
            "cinema-frame-{}-{}-{}",
            std::process::id(),
            index,
            item.id.0
        ));
        let _ = std::fs::remove_dir_all(&work);
        let bytes = thumbs::extract_frame(&video, *secs, &work)
            .ok()
            .and_then(|path| std::fs::read(path).ok());
        let _ = std::fs::remove_dir_all(&work);
        let Some(bytes) = bytes else {
            continue;
        };
        let file_name = format!("{}-t{:08}.jpg", item.id.0, (*secs * 1000.0).round() as i64);
        if store.write_screenshot(&item.id, &file_name, &bytes).is_ok() {
            all.push(ScrapedImage {
                file_name,
                source_url: None,
            });
            added += 1;
        }
    }
    if added > 0 {
        let _ = store.replace_screenshots(&item.id, &all);
    }
    (all, added)
}

/// 该条目真正可读的视频文件：本地源按相对路径还原，在线源只认已下载完成的文件。
pub(crate) fn item_video_file(item: &MediaItem, source: &MediaSource) -> Option<PathBuf> {
    if source.kind == SourceKind::OnlineSite {
        let url = item
            .detail_url
            .as_deref()
            .or(item.url.as_deref())
            .map(str::trim)
            .filter(|url| !url.is_empty())?;
        let video_id = online_video_id(url)?;
        return download_dir()
            .ok()
            .and_then(|dir| existing_download(&dir, &video_id))
            .filter(|path| path.is_file());
    }

    let rel = item.rel_path.as_deref()?;
    let rel_path = PathBuf::from(rel);
    let path = if rel_path.is_absolute() {
        rel_path
    } else if source.kind == SourceKind::LanPath {
        PathBuf::from(normalized_lan_root(&source.location)).join(rel_path)
    } else {
        PathBuf::from(&source.location).join(rel_path)
    };
    path.is_file().then_some(path)
}

/// 从详情页地址取出 javdb 的 uid（`/v/<uid>`），用于播放前重新解析预告片。
pub(crate) fn javdb_uid(detail_url: &str) -> Option<String> {
    let idx = detail_url.rfind("/v/")?;
    let uid = detail_url[idx + 3..]
        .split(['?', '#', '/'])
        .next()
        .unwrap_or_default();
    if uid.is_empty() {
        None
    } else {
        Some(uid.to_string())
    }
}

/// 播放条目预告片（详情页按钮与悬停预览共用同一路预览宿主）。
///
/// 手动点播**不受**「悬停预览开关」限制：临时打开开关，播完后恢复原值。
/// 站点给的 HLS 地址带签名且约 30 分钟过期，直接复用库里存的地址会「点了没反应」，
/// 因此播放前先按 uid 重新解析一次；解析失败再退回库内地址。
#[tauri::command]
pub(crate) async fn play_trailer(
    state: State<'_, AppState>,
    item_id: String,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> std::result::Result<PreviewResultView, String> {
    let (item, _src) = load_item(&state, &item_id)?;
    let config = {
        let db = state
            .db
            .lock()
            .map_err(|_| "数据库锁不可用".to_string())?;
        javdb_config_from(&db)
    };
    let mut headers = Vec::new();
    if let Some(detail) = item.detail_url.as_ref() {
        headers.push(("Referer".to_string(), detail.clone()));
    }
    if config.has_cookie() {
        headers.push(("Cookie".to_string(), config.cookie.clone()));
    }

    let ref_ = match trailer_path(&item) {
        Some(path) => PlayableRef::local(path.to_string_lossy().to_string()),
        None => {
            let client = state.javdb.clone();
            let cfg = config.clone();
            let uid = item.detail_url.as_deref().and_then(javdb_uid);
            let fresh = match uid {
                Some(uid) => tauri::async_runtime::spawn_blocking(move || {
                    client.detail(&cfg, &uid).ok().and_then(|d| d.trailer)
                })
                .await
                .map_err(|e| e.to_string())?
                .map(|t| t.url),
                None => None,
            };
            match fresh.or_else(|| item.trailer_url.clone()) {
                Some(url) => PlayableRef {
                    location: url,
                    headers,
                },
                None => {
                    return Ok(PreviewResultView {
                        started: false,
                        reason: Some("该条目还没有预告片，请先在详情页点「从数据源更新」".into()),
                    })
                }
            }
        }
    };

    let was_enabled = state
        .playback
        .lock()
        .map(|svc| svc.preview_enabled())
        .unwrap_or(true);
    if !was_enabled {
        if let Ok(mut svc) = state.playback.lock() {
            svc.set_preview_enabled(true);
        }
    }
    let result = run_preview(&state, ref_, true, (x, y, width, height));
    if let Ok(view) = &result {
        if view.started {
            // 手动预告片：画面可点击穿透到 HTML 层（点画面即关闭），并解除静音
            if let Ok(hosts) = state.hosts.lock() {
                if let Some(host) = &hosts.preview {
                    host.set_click_through(true);
                }
            }
            if let Ok(mut svc) = state.playback.lock() {
                svc.unmute_preview();
            }
        }
    }
    if !was_enabled {
        if let Ok(mut svc) = state.playback.lock() {
            svc.set_preview_enabled(false);
        }
    }
    result
}

/// 预告片心跳：读取预览实例的位置与时长（标题栏与进度条据此推进）。
#[tauri::command]
pub(crate) fn trailer_status(state: State<'_, AppState>) -> TrailerStatusView {
    match state.factory.preview() {
        Some(core) => TrailerStatusView {
            active: true,
            position_ms: core.position_ms().unwrap_or(0),
            duration_ms: core.duration_ms(),
        },
        None => TrailerStatusView {
            active: false,
            position_ms: 0,
            duration_ms: None,
        },
    }
}

/// 预告片跳转：预览实例与正式播放是不同实例，需单独下发命令。
#[tauri::command]
pub(crate) fn trailer_seek(state: State<'_, AppState>, position_ms: i64) {
    if let Some(core) = state.factory.preview() {
        core.command(PlayerCmd::Seek { position_ms });
    }
}

