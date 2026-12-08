//! 在线站点导入、封面后台抓取、详情补齐与离线下载队列。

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
use crate::commands::playback::*;
use crate::commands::privacy_cmd::*;
use crate::commands::scrape::*;
use crate::commands::storage::*;

// ---------------------------------------------------------------------------
// 联网导入（M7）：粘贴列表页 URL → 登记为一个在线站点源并立即扫描一次
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OnlineImportView {
    pub(crate) source_id: String,
    /// 由 URL 主机名派生的源显示名（如 `hanime1.me`）。
    pub(crate) source_name: String,
    pub(crate) discovered: u64,
    pub(crate) stored: u64,
    pub(crate) probed: u64,
    /// 本次实际处理的页数（未指定页码范围时为 1）。
    pub(crate) pages: u32,
    /// 导入失败的页码（仅页码范围导入时可能非空；未指定范围时为空）。
    pub(crate) failed_pages: Vec<u32>,
}

/// 添加或刷新在线源：粘贴网站地址后自动找目录、翻页，同步标题、封面与详情。
///
/// 不下载完整视频。同一个网站再次添加或刷新会命中同一源，观看进度、标签和已经
/// 「下载保存」的文件都保留。封面按文件是否存在决定是否重抓。
///
/// yt-dlp 缺失时**在开子进程之前**就返回可读提示。解析网站可能较久，
/// 放到后台线程，避免窗口无响应。
#[tauri::command]
pub(crate) async fn online_import(app: AppHandle, url: String) -> std::result::Result<OnlineImportView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        online_import_inner(&state, url)
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(crate) fn online_import_inner(state: &AppState, url: String) -> std::result::Result<OnlineImportView, String> {
    let raw = url.trim().to_string();
    let origin = site_origin(&raw)?;

    let ytdlp = ytdlp_path()?;
    let covers = poster_dir()?;
    let provider = OnlineSiteProvider::new(ytdlp, covers, streams_dir()?, Arc::clone(&state.downloads));
    // 从用户粘贴的那一页出发：首页则自己找目录，站内页则直接解析并翻页。
    let pages = provider.listing_pages(&raw).map_err(|e| e.reason().to_string())?;

    let existing = existing_online_source(state, &origin)?;
    let src = MediaSource {
        id: existing
            .as_ref()
            .map(|src| src.id.clone())
            .unwrap_or_else(|| source_id_for(&origin)),
        kind: SourceKind::OnlineSite,
        name: existing
            .as_ref()
            .map(|src| src.name.clone())
            .unwrap_or_else(|| site_label(&origin)),
        location: origin,
        exclude_rules: None,
        state: SourceState::Idle,
        last_scan_at: None,
    };
    {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        MediaSourceRepo::upsert(db.conn(), &src).map_err(|e| e.to_string())?;
    }

    let mut discovered = 0u64;
    let mut stored = 0u64;
    let mut probed = 0u64;
    let mut succeeded = 0u64;
    let failed_pages: Vec<u32> = Vec::new();
    let mut first_error: Option<String> = None;

    for target in &pages {
        // 每页都换成一个同 id、只在 location 上不同的临时源：条目 id 由详情页地址
        // 派生，所以跨页重复的条目会幂等合并，不会因为翻页产生第二份
        let page_src = MediaSource {
            location: target.clone(),
            ..src.clone()
        };
        match ImportService::import(state.store.as_ref(), &provider, &page_src) {
            Ok(report) => {
                discovered += report.stat.discovered;
                stored += report.stored;
                probed += report.probed;
                succeeded += 1;
            }
            Err(err) => {
                if first_error.is_none() {
                    first_error = Some(err.reason().to_string());
                }
            }
        }
    }

    // 单页导入沿用原行为；多页时最后一页的结局会覆盖源记录，这里统一还原：
    // 地址回到不带分页参数的列表页，状态回到 idle（部分页失败但整体有成功时，
    // 不在源清单上显示「扫描失败」），并清掉失败原因
    let existing = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        MediaSourceRepo::get(db.conn(), &src.id).map_err(|e| e.to_string())?
    };
    let restore = MediaSource {
        state: if succeeded > 0 {
            SourceState::Idle
        } else {
            existing.as_ref().map_or(SourceState::Idle, |s| s.state)
        },
        last_scan_at: existing.and_then(|s| s.last_scan_at),
        ..src.clone()
    };
    {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        MediaSourceRepo::upsert(db.conn(), &restore).map_err(|e| e.to_string())?;
    }
    if succeeded == 0 {
        return Err(first_error.unwrap_or_else(|| "未能解析该网站".to_string()));
    }
    state
        .store
        .set_source_error(&src.id, None)
        .map_err(|e| e.to_string())?;

    // 导入成功就顺手在后台把每一页的封面各抓一遍：封面来自列表页卡片，
    // 与条目枚举共用同一页抓取，因此此刻抓最省事；用户若只是「导入完就退出」，
    // 封面也不会等到下次浏览才补
    let page_count = pages.len() as u32;
    spawn_cover_fetch_pages(&state, &src, pages);

    // 列表页只给标题与详情页地址：字段、评论与截图在后台逐条补齐，不阻塞本次导入
    spawn_online_scrape(&state, &src.id);

    Ok(OnlineImportView {
        source_id: src.id.as_str().to_string(),
        source_name: src.name,
        discovered,
        stored,
        probed,
        pages: page_count,
        failed_pages,
    })
}

/// 取条目的封面字节，编码为 data URL 交给前端 `<img>`。
///
/// **本命令只读本地文件、绝不联网**：在线源的封面由 [`spawn_cover_fetch`] 在后台
/// 从**列表页卡片**下载（见 L3 `fetch_covers`——详情页的 `--write-thumbnail` 拿到的是
/// 视频帧，不是封面 art）。同步命令跑在主线程上，任何等待都会冻结界面，因此这里
/// 命中就返回字节，没命中就返回空串让前端稍后重试（同时顺手挂起一次后台抓取）。
///
/// 抓取失败（站点不可达、yt-dlp 缺失、封面本就没有）一律返回空串——这不是错误。
#[tauri::command]
pub(crate) fn item_cover(state: State<'_, AppState>, item_id: String) -> std::result::Result<String, String> {
    let (item, src) = load_item(&state, &item_id)?;
    let Some(poster) = item.poster_id.as_deref() else {
        return Ok(String::new());
    };
    // 边界校验：poster_id 只应是海报目录下的文件名，不接受任何路径分隔
    if poster.contains('/') || poster.contains('\\') || poster.contains("..") {
        return Ok(String::new());
    }
    let path = poster_dir()?.join(poster);
    if !path.is_file() {
        // 后台按「源」补抓：本次返回空串，前端稍后重试
        spawn_cover_fetch(&state, &src);
        return Ok(String::new());
    }
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(_) => return Ok(String::new()),
    };
    Ok(format!("data:image/jpeg;base64,{}", base64_encode(&bytes)))
}

/// 在后台为某个在线源抓一遍列表页封面（同一源在途时只抓一次）。任何失败都静默忽略。
///
/// **按源而不是按条目去重**：一次列表页抓取就包含该页**所有**卡片的封面，所以第一张
/// 封面缺失时触发一次就够（其余条目的请求命中在途表直接返回）。保留在途登记而不是
/// 抓完就删，是为了避免「封面本来就没有」的条目被前端反复重试时把列表页反复抓一遍；
/// 超过时限（视为那次抓取没成功）才允许再试。
///
/// 这也是**重启后的自愈路径**：覆盖「封面文件被清掉 / 换机导入」等情况——用户一打开
/// 库、第一张卡片请求封面，就会触发一次补抓。
pub(crate) fn spawn_cover_fetch(state: &AppState, src: &MediaSource) {
    spawn_cover_fetch_pages(state, src, vec![src.location.clone()]);
}

/// 在后台为**一组列表页**各抓一遍封面（同一源在途时只抓一次）。任何失败都静默忽略。
///
/// 多页导入时一页的封面并不全在源地址那一页上，因此这里按页循环；在途去重仍按源，
/// 一次导入的后台任务会覆盖它展开的所有页。
pub(crate) fn spawn_cover_fetch_pages(state: &AppState, src: &MediaSource, pages: Vec<String>) {
    if src.kind != SourceKind::OnlineSite {
        return;
    }
    let pages: Vec<String> = pages
        .into_iter()
        .map(|page| page.trim().to_owned())
        .filter(|page| !page.is_empty())
        .collect();
    if pages.is_empty() {
        return;
    }
    // 条目超过这个时限仍在途，视为那次抓取没成功，允许再试一次
    const INFLIGHT_TTL: std::time::Duration = std::time::Duration::from_secs(300);
    let key = src.id.as_str().to_owned();
    {
        let Ok(mut inflight) = state.covers_inflight.lock() else {
            return;
        };
        let now = std::time::Instant::now();
        inflight.retain(|_, at| now.duration_since(*at) < INFLIGHT_TTL);
        if inflight.contains_key(&key) {
            return;
        }
        inflight.insert(key, now);
    }

    let (Ok(ytdlp), Ok(covers), Ok(streams)) = (ytdlp_path(), poster_dir(), streams_dir()) else {
        eprintln!("[封面] 跳过「{}」：未找到 yt-dlp 或缓存目录不可用", src.name);
        return;
    };
    let downloads = Arc::clone(&state.downloads);
    let app = state.app.clone();
    let source_id = src.id.as_str().to_owned();
    std::thread::spawn(move || {
        // 只抓封面：不会起影片下载（`downloads` 仅为构造提供者所需）
        let provider = OnlineSiteProvider::new(ytdlp, covers, streams, downloads);
        let mut total_fetched = 0usize;
        for page in pages {
            let fetched = provider.fetch_covers(&page);
            total_fetched += fetched;
            eprintln!("[封面] {page} 新下载 {fetched} 张封面");
            if fetched > 0 {
                // 增量事件推送：前端直接刷新缺失海报，彻底消除 60×3s 轮询风暴
                let _ = app.emit("cinema://covers-ready", source_id.clone());
            }
        }
        if total_fetched > 0 {
            let _ = app.emit("cinema://covers-ready", source_id);
        }
    });
}

// ---------------------------------------------------------------------------
// 联网条目详情补齐（M7）：列表页只有标题与详情页地址，字段 / 评论 / 截图在后台逐条抓
// ---------------------------------------------------------------------------

/// 联网条目的视频 id（详情页地址里的 `v=NNNNN`），用作截图文件名。
pub(crate) fn online_video_id(url: &str) -> Option<String> {
    let at = url.find("v=")?;
    let digits: String = url[at + 2..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    (!digits.is_empty()).then_some(digits)
}

/// 抓一条联网条目的详情页字段 + 评论 + 一张预览截图并入库。
///
/// 返回 `(评论数, 截图数)`。截图失败只静默跳过（站点不保证帧图可下载），
/// 其余任何错误都会把条目标成 `Failed` 并记录原因，供界面显示与下次重试。
pub(crate) fn scrape_online_item(
    store: &DbStore,
    provider: &OnlineSiteProvider,
    id: &ItemId,
) -> std::result::Result<(usize, usize), String> {
    match scrape_online_item_inner(store, provider, id) {
        Ok(counts) => Ok(counts),
        Err(reason) => {
            let _ = store.set_scrape_state(id, ScrapeState::Failed, Some(&reason));
            Err(reason)
        }
    }
}

pub(crate) fn scrape_online_item_inner(
    store: &DbStore,
    provider: &OnlineSiteProvider,
    id: &ItemId,
) -> std::result::Result<(usize, usize), String> {
    let mut item = store.item(id).map_err(|err| err.reason().to_owned())?;
    let url = item
        .url
        .clone()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| format!("条目 {} 缺少详情页地址", id.0))?;

    let detail = scrape_detail_with_retry(provider, &url, &mut |message| {
        println!("[联网元数据] {url} 抓取失败，准备重试：{message}");
    })
    .map_err(|err| err.reason().to_owned())?;

    if !detail.title.trim().is_empty() {
        item.title = detail.title.trim().to_owned();
    }
    if let Some(overview) = detail.overview.filter(|value| !value.trim().is_empty()) {
        item.overview = Some(overview);
    }
    if let Some(duration_ms) = detail.duration_ms {
        item.duration_ms = Some(duration_ms);
    }
    if let Some(date) = detail.release_date.filter(|value| !value.is_empty()) {
        // 年份从发行日期前 4 位取；解析不出来就保留已有值
        item.year = date
            .get(0..4)
            .and_then(|year| year.parse::<i32>().ok())
            .or(item.year);
        item.release_date = Some(date);
    }
    if let Some(code) = detail.external_code.filter(|value| !value.trim().is_empty()) {
        item.external_code = Some(code);
    }
    item.detail_url = Some(url.clone());
    item.scraped_at = Some(now_ms());
    item.scrape_state = ScrapeState::Done;
    item.scrape_error = None;
    item.identify_state = IdentifyState::Identified;
    item.meta_state = MetaState::Complete;
    store
        .save_scraped(&item)
        .map_err(|err| err.reason().to_owned())?;

    // 类别与标签合并后统一写入「类别」维度（站点把二者混排展示）
    let mut categories: Vec<String> = Vec::new();
    for value in detail.categories.iter().chain(detail.tags.iter()) {
        let text = value.trim();
        if !text.is_empty() && !categories.iter().any(|existing| existing == text) {
            categories.push(text.to_owned());
        }
    }
    if !categories.is_empty() {
        store
            .replace_metadata_tags(id, DIM_CATEGORY, &categories)
            .map_err(|err| err.reason().to_owned())?;
    }
    if let Some(author) = detail
        .author
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        store
            .replace_metadata_tags(id, DIM_MAKER, &[author.to_owned()])
            .map_err(|err| err.reason().to_owned())?;
    }
    // 年份：从发行日期（或已有年份）取 `2015年` 形式的取值
    if let Some(label) = year_label_from(item.release_date.as_deref(), item.year) {
        store
            .replace_metadata_tags(id, DIM_YEAR, &[label])
            .map_err(|err| err.reason().to_owned())?;
    }

    // 系列：详情页「清單」给出所属系列。写当前条目，并给库内同系列的其他条目
    // 也补上同一个取值——这样它们在「系列」维度下会聚到一起，形成关联。
    if let Some(series) = detail
        .series
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        store
            .replace_metadata_tags(id, DIM_SERIES, &[series.to_owned()])
            .map_err(|err| err.reason().to_owned())?;
        let urls: Vec<String> = detail
            .related
            .iter()
            .map(|work| work.url.trim().to_owned())
            .filter(|url| !url.is_empty())
            .collect();
        if let Ok(peers) = store.item_ids_by_urls(&urls) {
            let mut tagged = 0usize;
            for peer in peers {
                if peer == *id {
                    continue;
                }
                // 以现有取值为基础合并，避免覆盖用户或其他来源写过的系列
                let mut values = store
                    .item_tags(&peer)
                    .ok()
                    .and_then(|tags| tags.get(DIM_SERIES).cloned())
                    .unwrap_or_default();
                if values.iter().any(|value| value == series) {
                    continue;
                }
                values.push(series.to_owned());
                if store
                    .replace_metadata_tags(&peer, DIM_SERIES, &values)
                    .is_ok()
                {
                    let _ = store.reindex_item(&peer);
                    tagged += 1;
                }
            }
            println!("[系列] {} → {series}（同系列库内 {tagged} 条）", item.title);
        }
    }

    // 截图：每个条目只有一张 `og:image` 视频帧；失败不算整体失败
    let mut screenshots = 0usize;
    let mut poster_changed = false;
    if let Some(frame_url) = detail
        .frame_url
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        if let Some(video_id) = online_video_id(&url) {
            if let Ok(bytes) = provider.fetch_image_bytes(frame_url) {
                // 在线源的封面是从列表页卡片懒抓的，可能根本没落盘；
                // 此时用详情页视频帧兜底，至少保证详情页不是占位图。
                let needs_poster = item
                    .poster_id
                    .as_deref()
                    .map(|poster| !store.poster_file_exists(poster))
                    .unwrap_or(true);
                if needs_poster {
                    if let Ok(poster_id) = store.write_poster(id, &bytes) {
                        item.poster_id = Some(poster_id);
                        poster_changed = true;
                    }
                }
                let file_name = format!("{video_id}h.jpg");
                let written = store.write_screenshot(id, &file_name, &bytes).is_ok();
                let replaced = store
                    .replace_screenshots(
                        id,
                        &[ScrapedImage {
                            file_name: file_name.clone(),
                            source_url: Some(frame_url.to_owned()),
                        }],
                    )
                    .is_ok();
                if written && replaced {
                    screenshots = 1;
                }
            }
        }
    }
    // 用视频帧补了封面：单独落一次库（前面的 save_scraped 还没有这个 poster_id）
    if poster_changed {
        store
            .save_scraped(&item)
            .map_err(|err| err.reason().to_owned())?;
    }

    let comment_count = detail.comments.len();
    store
        .replace_comments(id, &detail.comments)
        .map_err(|err| err.reason().to_owned())?;
    store
        .reindex_item(id)
        .map_err(|err| err.reason().to_owned())?;
    store
        .set_scrape_state(id, ScrapeState::Done, None)
        .map_err(|err| err.reason().to_owned())?;
    Ok((comment_count, screenshots))
}

/// 详情页抓取的重试策略。
///
/// 目标站点的 CDN 在连续请求时会**间歇性掐断 TLS**（`SSL_ERROR_SYSCALL`、
/// `curl: (35)`），这不是代码问题，隔几秒重试通常就能过。只在网络类错误上重试；
/// 解析类（页面 404 / DOM 变了）重试无意义，直接失败。
pub(crate) fn scrape_detail_with_retry(
    provider: &OnlineSiteProvider,
    url: &str,
    log: &mut dyn FnMut(&str),
) -> PortResult<OnlineDetail> {
    const DELAYS_MS: [u64; 3] = [0, 3000, 8000];
    let mut last = None;
    for (attempt, delay) in DELAYS_MS.iter().enumerate() {
        if *delay > 0 {
            std::thread::sleep(std::time::Duration::from_millis(*delay));
        }
        match provider.scrape_detail(url) {
            Ok(detail) => return Ok(detail),
            Err(err) => {
                let message = err.reason().to_owned();
                if !is_transient_network_error(&message) {
                    return Err(err);
                }
                log(&message);
                last = Some(err);
                let _ = attempt;
            }
        }
    }
    Err(last.unwrap_or_else(|| PortError::Backend(format!("未能获取详情页：{url}"))))
}

/// 是否为「重试可能成功」的网络类错误（TLS 掐断 / 连接重置 / 超时 / 403）。
pub(crate) fn is_transient_network_error(message: &str) -> bool {
    [
        "SSL",
        "BoringSSL",
        "Connection closed",
        "Connection reset",
        "Connection aborted",
        "timed out",
        "timeout",
        "curl: (35)",
        "curl: (56)",
        "Unable to download webpage",
        "HTTP Error 403",
        "HTTP Error 429",
        "HTTP Error 5",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

/// 在后台逐条补齐某个在线源的条目（顺序处理，避免把站点反爬触发到极限）。
///
/// 线程内不持有 `State` 引用：先把需要的东西克隆出来，命令才能立刻返回。
pub(crate) fn spawn_online_scrape(state: &AppState, source_id: &SourceId) {
    let (Ok(ytdlp), Ok(covers), Ok(streams)) = (ytdlp_path(), poster_dir(), streams_dir()) else {
        println!("[联网元数据] 缺少 yt-dlp 或缓存目录，已跳过详情补齐");
        return;
    };
    let store = Arc::clone(&state.store);
    let app = state.app.clone();
    let downloads = Arc::clone(&state.downloads);
    let source = source_id.clone();
    std::thread::spawn(move || {
        let provider = OnlineSiteProvider::new(ytdlp, covers, streams, downloads);
        let ids = match store.pending_ids(Some(&source)) {
            Ok(ids) => ids,
            Err(err) => {
                println!("[联网元数据] 读取待抓条目失败：{}", err.reason());
                return;
            }
        };
        let total = ids.len();
        let mut failed = 0usize;
        for (index, id) in ids.iter().enumerate() {
            if scrape_online_item(store.as_ref(), &provider, id).is_err() {
                failed += 1;
            }
            let _ = app.emit(
                "scrape-progress",
                ScrapeProgressView {
                    item_id: id.0.clone(),
                    done: index + 1,
                    total,
                },
            );
            // 条目之间留出间隔：连续请求会被站点的 Cloudflare 判为爬虫（TLS 直接掐断）
            if index + 1 < total {
                std::thread::sleep(std::time::Duration::from_millis(1500));
            }
        }
        let done = total - failed;
        println!("[联网元数据] 完成 {done} 条，失败 {failed} 条");
        let _ = app.emit(
            "online-meta-done",
            serde_json::json!({
                "sourceId": source.as_str(),
                "done": done,
                "failed": failed
            }),
        );
    });
}

// ---------------------------------------------------------------------------
// 联网视频下载（完整落盘 + 进度）
// ---------------------------------------------------------------------------

/// 更新一条下载任务的快照并推给界面。
pub(crate) fn publish_download(
    registry: &Mutex<std::collections::HashMap<String, OnlineDownloadView>>,
    app: &AppHandle,
    view: OnlineDownloadView,
) {
    if let Ok(mut map) = registry.lock() {
        map.insert(view.item_id.clone(), view.clone());
    }
    let _ = app.emit("online-download-progress", view);
}

/// 下载目录里是否已有该视频。
///
/// 文件名里的 id 是 yt-dlp 自己算出来的：generic 提取器把详情页地址的尾段整段当 id，
/// 实际落盘名称形如 `标题 [watch？v=143645-1].mp4`（`--windows-filenames` 还会把
/// `?` 写成全角 `？`）。因此不能只找 `[143645]` —— 那样永远匹配不上，
/// 每次点下载都会重新下一遍。
pub(crate) fn existing_download(dir: &Path, video_id: &str) -> Option<PathBuf> {
    if video_id.is_empty() {
        return None;
    }
    let entries = std::fs::read_dir(dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        // 未完成的 `.part` / `.ytdl` 不算已下载，交给 `--continue` 续传
        if name.ends_with(".part") || name.ends_with(".ytdl") {
            continue;
        }
        if !matches_video_id(&name, video_id) {
            continue;
        }
        // 只有几 KB 的残片不能当「已下载」，否则用户永远补不全
        if entry.metadata().map(|meta| meta.len()).unwrap_or(0) < 1024 * 1024 {
            continue;
        }
        return Some(path);
    }
    None
}

/// 下载目录的一次性快照：`(文件名, 完整路径)`，已过滤未完成文件与几 KB 残片。
///
/// 批量下载时**必须**只列一次目录：下载目录可能位于网络盘（实测列一次约 300ms），
/// 逐条目 `read_dir` 再逐个 `stat` 会把整批判定拖到几十秒以上，
/// 放到主线程上就表现为「点『下载全部视频』后窗口无响应」。
pub(crate) fn download_dir_index(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        // 未完成的 `.part` / `.ytdl` 不算已下载，交给 `--continue` 续传
        if name.ends_with(".part") || name.ends_with(".ytdl") {
            continue;
        }
        if entry.metadata().map(|meta| meta.len()).unwrap_or(0) < 1024 * 1024 {
            continue;
        }
        out.push((name, path));
    }
    out
}

/// 联网下载完成的在线条目：直接返回下载目录里的成品文件。
///
/// 未「下载保存」的在线源走播放缓冲或直出地址，点播放不会变成已下载。
/// 已经下载保存的条目优先播下载目录里的成品，避免再去拉一遍。
///
/// 先用「已下载」标签快速判定，未下载的条目不去扫描下载目录（可能位于网络盘）。
pub(crate) fn downloaded_play_ref(
    store: &DbStore,
    item: &MediaItem,
    src: &MediaSource,
) -> Option<PlayableRef> {
    if src.kind != SourceKind::OnlineSite {
        return None;
    }
    let tagged = store
        .item_tags(&item.id)
        .ok()
        .and_then(|tags| tags.get(DIM_DOWNLOAD).cloned())
        .map(|values| values.iter().any(|value| value == DOWNLOAD_DONE))
        .unwrap_or(false);
    if !tagged {
        return None;
    }
    let video_id = item
        .url
        .as_deref()
        .or(item.detail_url.as_deref())
        .and_then(online_video_id)?;
    let dir = download_dir().ok()?;
    let path = existing_download(&dir, &video_id)?;
    Some(PlayableRef::local(path.to_string_lossy().into_owned()))
}

/// 文件名里是否含该视频 id：兼容 `[143645]`、`v=143645`、`v？143645`（全角问号）
/// 三种写法，并要求 id 后面不是数字，避免 `14365` 误命中 `143650`。
pub(crate) fn matches_video_id(name: &str, video_id: &str) -> bool {
    if name.contains(&format!("[{video_id}]")) {
        return true;
    }
    for sep in ["v=", "v？"] {
        let mut rest = name;
        while let Some(at) = rest.find(sep) {
            let after = &rest[at + sep.len()..];
            if let Some(tail) = after.strip_prefix(video_id) {
                if tail.chars().next().map_or(true, |c| !c.is_ascii_digit()) {
                    return true;
                }
            }
            rest = after;
        }
    }
    false
}

/// 给条目打「已下载」标签（幂等）。
///
/// 只在下载目录里存在**完整文件**（≥1MB，见 [`existing_download`]）后调用，
/// 下载中 / 失败 / 残片都不算。
pub(crate) fn mark_downloaded(store: &DbStore, item_id: &str) {
    if let Err(err) = store.mark_downloaded(&ItemId(item_id.to_owned())) {
        eprintln!("[已下载] 写入标签失败：{}", err.reason());
    }
}

/// 启动回填「已下载」标签：扫描下载目录里已完成的视频文件名，把对应条目打上标签。
///
/// 文件名由 yt-dlp 生成（形如 `标题 [watch？v=407596-1].mp4`），只能按
/// 「文件名里是否含该条目的视频 id」匹配——与 [`existing_download`] 同一套规则。
pub(crate) fn backfill_download_tags(store: &DbStore) {
    let Ok(dir) = download_dir() else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };
    let mut names: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.ends_with(".part") || name.ends_with(".ytdl") {
            continue;
        }
        if entry.metadata().map(|meta| meta.len()).unwrap_or(0) < 1024 * 1024 {
            continue;
        }
        names.push(name);
    }
    if names.is_empty() {
        return;
    }
    let Ok(items) = store.all_items() else {
        return;
    };
    let mut count = 0usize;
    for item in items {
        let Some(video_id) = item
            .url
            .as_deref()
            .and_then(online_video_id)
            .or_else(|| item.detail_url.as_deref().and_then(online_video_id))
        else {
            continue;
        };
        if !names.iter().any(|name| matches_video_id(name, &video_id)) {
            continue;
        }
        // 已有标签就不必每次启动都重写一遍
        let already = store
            .item_tags(&item.id)
            .ok()
            .and_then(|tags| tags.get(DIM_DOWNLOAD).cloned())
            .map(|values| values.iter().any(|value| value == DOWNLOAD_DONE))
            .unwrap_or(false);
        if already {
            continue;
        }
        if store.mark_downloaded(&item.id).is_ok() {
            count += 1;
        }
    }
    if count > 0 {
        eprintln!("[已下载] 启动回填 {count} 条");
    }
}

/// 跑完一条下载（在后台线程里调用），把终态写回任务表。
pub(crate) fn run_download(
    provider: &OnlineSiteProvider,
    registry: &Mutex<std::collections::HashMap<String, OnlineDownloadView>>,
    app: &AppHandle,
    store: &DbStore,
    item_id: &str,
    title: &str,
    url: &str,
    dir: &Path,
) {
    let mut base = OnlineDownloadView {
        item_id: item_id.to_owned(),
        title: title.to_owned(),
        state: "running".into(),
        percent: 0.0,
        dest: None,
        error: None,
    };

    // 已经下过（文件在下载目录里）就不再重复跑一遍
    if let Some(path) = existing_download(dir, &online_video_id(url).unwrap_or_default()) {
        base.state = "done".into();
        base.percent = 100.0;
        base.dest = Some(path.to_string_lossy().into_owned());
        mark_downloaded(store, item_id);
        publish_download(registry, app, base);
        return;
    }

    let mut last_percent = -1.0f64;
    let result = provider.download_to_dir(url, dir, |percent| {
        // 整数百分比变化才发事件：yt-dlp 每秒几十行，全发会把 webview 打满
        if percent.floor() > last_percent {
            last_percent = percent.floor();
            let mut view = base.clone();
            view.percent = percent;
            publish_download(registry, app, view);
        }
    });
    match result {
        Ok(path) => {
            base.state = "done".into();
            base.percent = 100.0;
            base.dest = Some(path.to_string_lossy().into_owned());
            println!("[联网下载] 完成：{}", base.dest.as_deref().unwrap_or(""));
            mark_downloaded(store, item_id);
        }
        Err(err) => {
            base.state = "failed".into();
            base.error = Some(err.reason().to_owned());
            println!("[联网下载] 失败：{}", err.reason());
        }
    }
    publish_download(registry, app, base);
}

/// 起一个后台线程顺序下载一批视频（站点反爬，绝不并发）。
pub(crate) fn spawn_online_downloads(
    state: &AppState,
    jobs: Vec<(String, String, String)>,
) -> std::result::Result<usize, String> {
    if jobs.is_empty() {
        return Ok(0);
    }
    let dir = download_dir()?;
    let (Ok(ytdlp), Ok(covers), Ok(streams)) = (ytdlp_path(), poster_dir(), streams_dir()) else {
        return Err("未找到 yt-dlp 或缓存目录不可用".to_string());
    };
    let registry = Arc::clone(&state.online_downloads);
    let paused = Arc::clone(&state.online_downloads_paused);
    let app = state.app.clone();
    let downloads = Arc::clone(&state.downloads);
    let store = Arc::clone(&state.store);

    // 下载目录里已有完整文件的条目直接标完成：绝不重新下一遍。
    // 目录只列一次（见 `download_dir_index`），不逐条目扫描网络盘。
    let index = download_dir_index(&dir);
    let mut jobs = jobs;
    jobs.retain(|(id, title, url)| {
        let video_id = online_video_id(url).unwrap_or_default();
        let Some(path) = index
            .iter()
            .find(|(name, _)| matches_video_id(name, &video_id))
            .map(|(_, path)| path)
            .filter(|_| !video_id.is_empty())
        else {
            return true;
        };
        mark_downloaded(store.as_ref(), id);
        publish_download(
            registry.as_ref(),
            &app,
            OnlineDownloadView {
                item_id: id.clone(),
                title: title.clone(),
                state: "done".into(),
                percent: 100.0,
                dest: Some(path.to_string_lossy().into_owned()),
                error: None,
            },
        );
        false
    });
    if jobs.is_empty() {
        return Ok(0);
    }
    let count = jobs.len();
    // 先登记为「排队中」，界面立刻能看到整批任务；真正开跑时再切成 running
    for (id, title, _) in &jobs {
        publish_download(
            registry.as_ref(),
            &app,
            OnlineDownloadView {
                item_id: id.clone(),
                title: title.clone(),
                state: "queued".into(),
                percent: 0.0,
                dest: None,
                error: None,
            },
        );
    }
    std::thread::spawn(move || {
        let provider = OnlineSiteProvider::new(ytdlp, covers, streams, downloads);
        let mut finished = 0usize;
        for (index, (id, title, url)) in jobs.iter().enumerate() {
            // 温和暂停：当前这部照常下完，暂停后不再出队下一部
            if paused.load(Ordering::SeqCst) {
                break;
            }
            publish_download(
                registry.as_ref(),
                &app,
                OnlineDownloadView {
                    item_id: id.clone(),
                    title: title.clone(),
                    state: "running".into(),
                    percent: 0.0,
                    dest: None,
                    error: None,
                },
            );
            run_download(&provider, registry.as_ref(), &app, store.as_ref(), id, title, url, &dir);
            finished = index + 1;
            if index + 1 < count {
                std::thread::sleep(std::time::Duration::from_millis(1200));
            }
        }
        // 只有整批都跑完才提示完成；中途暂停时不发「完成」事件
        if finished == count {
            let _ = app.emit("online-download-done", serde_json::json!({ "count": count }));
        }
    });
    Ok(count)
}

/// 下载单条联网视频到「视频下载目录」。
///
/// 判定「是否已下载」需要在下载目录里找文件（可能位于网络盘），同样放到后台线程。
#[tauri::command]
pub(crate) async fn start_online_download(
    app: AppHandle,
    item_id: String,
) -> std::result::Result<OnlineDownloadView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        start_online_download_inner(&state, &item_id)
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(crate) fn start_online_download_inner(
    state: &AppState,
    item_id: &str,
) -> std::result::Result<OnlineDownloadView, String> {
    if let Ok(map) = state.online_downloads.lock() {
        if let Some(view) = map.get(item_id) {
            // 排队中 / 下载中：直接回任务快照
            if view.state == "running" || view.state == "queued" {
                return Ok(view.clone());
            }
            // 已完成：只有文件还在才算数（用户删了文件就该允许重新下）
            if view.state == "done" {
                let alive = view
                    .dest
                    .as_deref()
                    .map(|dest| Path::new(dest).is_file())
                    .unwrap_or(false);
                if alive {
                    return Ok(view.clone());
                }
            }
        }
    }
    let (item, src) = load_item(state, item_id)?;
    if src.kind != SourceKind::OnlineSite {
        return Err("只有在线源的条目可以下载保存".to_string());
    }
    let url = item
        .url
        .clone()
        .ok_or_else(|| "该条目缺少详情页地址".to_string())?;

    // 下载目录里已有完整文件：标完成返回，不再启动 yt-dlp
    let dir = download_dir()?;
    if let Some(path) = existing_download(&dir, &online_video_id(&url).unwrap_or_default()) {
        let view = OnlineDownloadView {
            item_id: item.id.0.clone(),
            title: item.title.clone(),
            state: "done".into(),
            percent: 100.0,
            dest: Some(path.to_string_lossy().into_owned()),
            error: None,
        };
        publish_download(state.online_downloads.as_ref(), &state.app, view.clone());
        return Ok(view);
    }

    // 用户手动点下载视为恢复：清掉全局暂停位，否则新任务排队也不会开跑
    state
        .online_downloads_paused
        .store(false, Ordering::SeqCst);
    spawn_online_downloads(state, vec![(item.id.0.clone(), item.title.clone(), url)])?;
    Ok(OnlineDownloadView {
        item_id: item.id.0.clone(),
        title: item.title,
        state: "queued".into(),
        percent: 0.0,
        dest: None,
        error: None,
    })
}

/// 下载某个在线源的全部条目（跳过已下载过的），返回入队条数。
///
/// 整源可能有数千条：读条目 + 扫描下载目录（可能是网络盘）都比较慢，
/// Tauri 的同步命令跑在主线程上，会把窗口卡成「无响应」，因此放到后台线程。
#[tauri::command]
pub(crate) async fn download_online_source(
    app: AppHandle,
    source_id: String,
) -> std::result::Result<usize, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        download_online_source_inner(&state, &source_id)
    })
    .await
    .map_err(|e| e.to_string())?
}

pub(crate) fn download_online_source_inner(
    state: &AppState,
    source_id: &str,
) -> std::result::Result<usize, String> {
    let scope = SourceId::from(source_id.to_owned());
    let jobs = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let src = MediaSourceRepo::get(db.conn(), &scope)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("媒体源不存在：{}", scope))?;
        if src.kind != SourceKind::OnlineSite {
            return Err("只有在线源可以下载保存".to_string());
        }
        MediaItemRepo::list(db.conn(), Some(&scope))
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter_map(|item| {
                item.url
                    .clone()
                    .map(|url| (item.id.0.clone(), item.title.clone(), url))
            })
            .collect::<Vec<_>>()
    };
    // 批量下载是用户显式发起的，先清掉暂停位
    state
        .online_downloads_paused
        .store(false, Ordering::SeqCst);
    spawn_online_downloads(state, jobs)
}

/// 当前全部下载任务（界面打开时拉一次，之后靠事件增量更新）。
#[tauri::command]
pub(crate) fn online_download_status(state: State<'_, AppState>) -> Vec<OnlineDownloadView> {
    state
        .online_downloads
        .lock()
        .map(|map| map.values().cloned().collect())
        .unwrap_or_default()
}

/// 暂停全部下载：正在下的那一部会下完，其余排队任务停下等待恢复。
#[tauri::command]
pub(crate) fn pause_online_downloads(state: State<'_, AppState>) -> usize {
    state.online_downloads_paused.store(true, Ordering::SeqCst);
    let mut count = 0;
    if let Ok(mut map) = state.online_downloads.lock() {
        for view in map.values_mut() {
            if view.state == "queued" {
                view.state = "paused".into();
                let _ = state.app.emit("online-download-progress", view.clone());
                count += 1;
            }
        }
    }
    count
}

/// 继续全部被暂停的下载任务（同样按顺序串行下载）。
#[tauri::command]
pub(crate) async fn resume_online_downloads(app: AppHandle) -> std::result::Result<usize, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        state
            .online_downloads_paused
            .store(false, Ordering::SeqCst);
        let ids: Vec<String> = state
            .online_downloads
            .lock()
            .map(|map| {
                map.values()
                    .filter(|view| view.state == "paused")
                    .map(|view| view.item_id.clone())
                    .collect()
            })
            .unwrap_or_default();
        let mut jobs = Vec::new();
        for id in ids {
            if let Ok((item, src)) = load_item(&state, &id) {
                if src.kind == SourceKind::OnlineSite {
                    if let Some(url) = item.url.clone() {
                        jobs.push((item.id.0.clone(), item.title.clone(), url));
                    }
                }
            }
        }
        spawn_online_downloads(&state, jobs)
    })
    .await
    .map_err(|e| e.to_string())?
}

