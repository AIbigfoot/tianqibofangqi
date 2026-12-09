//! 媒体库管理、扫描、可迁移导出导入与检索分页。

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
use crate::commands::multi::*;
use crate::commands::online::*;
use crate::commands::playback::*;
use crate::commands::privacy_cmd::*;
use crate::commands::scrape::*;
use crate::commands::storage::*;

// ---------------------------------------------------------------------------
// 入库（FR-01）
// ---------------------------------------------------------------------------

/// 主机模式进入前的窗口状态（只保存主窗口一份）：用于退出时精确还原。
pub(crate) struct ConsoleWindowBackup {
    pub(crate) position: (i32, i32),
    pub(crate) size: (u32, u32),
    pub(crate) maximized: bool,
    pub(crate) decorated: bool,
}

pub(crate) static CONSOLE_WINDOW_BACKUP: Mutex<Option<ConsoleWindowBackup>> = Mutex::new(None);

/// 主机模式：整窗切成无边框全屏（不改变分辨率），退出时还原进入前的窗口状态。
/// 备份只写一次：重复进入不会把「全屏后的窗口」当成原始状态。
#[tauri::command]
pub(crate) fn set_console_fullscreen(
    window: tauri::WebviewWindow,
    enabled: bool,
) -> std::result::Result<(), String> {
    if enabled {
        {
            let mut backup = CONSOLE_WINDOW_BACKUP
                .lock()
                .map_err(|_| "窗口状态锁不可用".to_string())?;
            if backup.is_none() {
                let position = window.outer_position().map_err(|e| e.to_string())?;
                // 存客户区尺寸：`set_size` 的语义是内尺寸，还原时再加回边框才不会越还原越大
                let size = window.inner_size().map_err(|e| e.to_string())?;
                *backup = Some(ConsoleWindowBackup {
                    position: (position.x, position.y),
                    size: (size.width, size.height),
                    maximized: window.is_maximized().unwrap_or(false),
                    decorated: window.is_decorated().unwrap_or(true),
                });
            }
        }
        // 先去掉标题栏再全屏：Windows 下即无边框全屏，不切换显示器分辨率
        window.set_decorations(false).map_err(|e| e.to_string())?;
        window.set_fullscreen(true).map_err(|e| e.to_string())?;
    } else {
        window.set_fullscreen(false).map_err(|e| e.to_string())?;
        let backup = CONSOLE_WINDOW_BACKUP
            .lock()
            .map_err(|_| "窗口状态锁不可用".to_string())?
            .take();
        if let Some(backup) = backup {
            window
                .set_decorations(backup.decorated)
                .map_err(|e| e.to_string())?;
            if backup.maximized {
                window.maximize().map_err(|e| e.to_string())?;
            } else {
                window
                    .set_size(tauri::PhysicalSize::new(backup.size.0, backup.size.1))
                    .map_err(|e| e.to_string())?;
                window
                    .set_position(tauri::PhysicalPosition::new(backup.position.0, backup.position.1))
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}

#[tauri::command]
pub(crate) fn add_local_source(state: State<'_, AppState>, path: String) -> std::result::Result<SourceView, String> {
    // 裸盘符（`D:`）是相对路径，存的、扫的都会变成「进程当前目录」而不是盘根：
    // 入库前归一为 `D:\`，让用户看见的、扫描用的、播放拼回的始终是同一个路径
    let path = normalize_local_root(&path);
    if path.is_empty() {
        return Err("请填写本地目录路径".into());
    }
    if !std::path::Path::new(&path).is_dir() {
        return Err(format!("目录不存在：{path}"));
    }

    let src = MediaSource {
        id: source_id_for(&path),
        kind: SourceKind::LocalFolder,
        name: dir_label(&path),
        location: path,
        exclude_rules: None,
        state: SourceState::Idle,
        last_scan_at: None,
    };

    let db = state
        .db
        .lock()
        .map_err(|_| "数据库锁不可用".to_string())?;
    MediaSourceRepo::upsert(db.conn(), &src).map_err(|e| e.to_string())?;
    Ok(SourceView {
        id: src.id.as_str().to_string(),
        name: src.name,
        location: src.location,
        kind: source_kind_label(src.kind).to_owned(),
        state: "idle".into(),
        // 刚登记的源还没扫描，条目数一定是 0（扫描完成后前端会重新拉清单）
        item_count: 0,
        online_count: 0,
        downloaded_count: 0,
        downloading_count: 0,
        last_error: None,
        extra_roots: Vec::new(),
    })
}

/// 下载保存进行中的条目（排队 / 正在写 / 暂停）。完成与失败不算「下载中」。
pub(crate) fn inflight_download_ids(state: &AppState) -> std::collections::BTreeSet<String> {
    let Ok(map) = state.online_downloads.lock() else {
        return std::collections::BTreeSet::new();
    };
    map.iter()
        .filter(|(_, view)| {
            view.state == "running" || view.state == "queued" || view.state == "paused"
        })
        .map(|(id, _)| id.clone())
        .collect()
}

pub(crate) fn download_state_label(inflight: bool, downloaded: bool) -> String {
    if inflight {
        "downloading".to_string()
    } else if downloaded {
        "downloaded".to_string()
    } else {
        "online".to_string()
    }
}

#[tauri::command]
pub(crate) fn list_sources(state: State<'_, AppState>) -> std::result::Result<Vec<SourceView>, String> {
    let inflight = inflight_download_ids(&state);
    let db = state
        .db
        .lock()
        .map_err(|_| "数据库锁不可用".to_string())?;
    let downloaded_ids: std::collections::BTreeSet<String> =
        ItemTagRepo::item_ids_named(db.conn(), DIM_DOWNLOAD, DOWNLOAD_DONE)
            .map_err(|e| e.to_string())?
            .into_iter()
            .collect();
    let downloaded_rows = ItemTagRepo::counts_named_by_source(db.conn(), DIM_DOWNLOAD, DOWNLOAD_DONE)
        .map_err(|e| e.to_string())?;
    let mut downloaded_by_source: std::collections::BTreeMap<String, u64> =
        downloaded_rows.into_iter().collect();
    let mut downloading_by_source: std::collections::BTreeMap<String, u64> =
        std::collections::BTreeMap::new();
    for id in &inflight {
        if let Some(item) = MediaItemRepo::get(db.conn(), &ItemId(id.clone())).map_err(|e| e.to_string())? {
            let source_key = item.source_id.as_str().to_string();
            *downloading_by_source.entry(source_key.clone()).or_insert(0) += 1;
            // 正在保存的条目只计入「下载中」，避免和「已下载」重复计数
            if downloaded_ids.contains(id) {
                if let Some(count) = downloaded_by_source.get_mut(&source_key) {
                    *count = count.saturating_sub(1);
                }
            }
        }
    }
    let sources = MediaSourceRepo::list(db.conn()).map_err(|e| e.to_string())?;
    let mut out = Vec::with_capacity(sources.len());
    for s in sources {
        // 失败原因单独读取（不在 MediaSource 模型里）：只在「扫描失败」时才有意义
        let last_error = MediaSourceRepo::last_error(db.conn(), &s.id).map_err(|e| e.to_string())?;
        let item_count = MediaItemRepo::count_by_source(db.conn(), &s.id).map_err(|e| e.to_string())?;
        let online = s.kind == SourceKind::OnlineSite;
        let downloaded_count = if online {
            downloaded_by_source.get(s.id.as_str()).copied().unwrap_or(0)
        } else {
            0
        };
        let downloading_count = if online {
            downloading_by_source.get(s.id.as_str()).copied().unwrap_or(0)
        } else {
            0
        };
        out.push(SourceView {
            id: s.id.as_str().to_string(),
            name: s.name,
            location: s.location,
            kind: source_kind_label(s.kind).to_owned(),
            state: match s.state {
                SourceState::Idle => "idle",
                SourceState::Scanning => "scanning",
                SourceState::ScanFailed => "scan_failed",
            }
            .into(),
            item_count,
            online_count: if online {
                item_count
                    .saturating_sub(downloaded_count)
                    .saturating_sub(downloading_count)
            } else {
                0
            },
            downloaded_count,
            downloading_count,
            last_error,
            extra_roots: SourceRootRepo::list(db.conn(), &s.id).map_err(|e| e.to_string())?,
        });
    }
    Ok(out)
}

/// 库管理里列出某个源的条目，并标出在线 / 已下载 / 下载中。
///
/// `filter`：`all` | `online` | `downloaded` | `downloading`。一次最多返回最近更新的 300 条。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SourceItemView {
    pub(crate) id: String,
    pub(crate) title: String,
    /// `online` | `downloaded` | `downloading`。
    pub(crate) download_state: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SourceLibraryView {
    pub(crate) total: u64,
    pub(crate) truncated: bool,
    pub(crate) items: Vec<SourceItemView>,
}

pub(crate) const SOURCE_LIBRARY_LIMIT: u32 = 300;

#[tauri::command]
pub(crate) fn list_source_items(
    state: State<'_, AppState>,
    source_id: String,
    filter: Option<String>,
) -> std::result::Result<SourceLibraryView, String> {
    let filter = filter.unwrap_or_else(|| "all".to_string());
    let inflight = inflight_download_ids(&state);
    let scope = SourceId::from(source_id);
    let db = state
        .db
        .lock()
        .map_err(|_| "数据库锁不可用".to_string())?;
    let total = MediaItemRepo::count_by_source(db.conn(), &scope).map_err(|e| e.to_string())?;
    let downloaded: std::collections::BTreeSet<String> =
        ItemTagRepo::item_ids_named(db.conn(), DIM_DOWNLOAD, DOWNLOAD_DONE)
            .map_err(|e| e.to_string())?
            .into_iter()
            .collect();
    let rows = match filter.as_str() {
        "downloaded" => MediaItemRepo::recent_titles_by_tag(
            db.conn(),
            &scope,
            DIM_DOWNLOAD,
            DOWNLOAD_DONE,
            true,
            SOURCE_LIBRARY_LIMIT,
        )
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|(id, _)| !inflight.contains(id))
        .collect(),
        "online" => MediaItemRepo::recent_titles_by_tag(
            db.conn(),
            &scope,
            DIM_DOWNLOAD,
            DOWNLOAD_DONE,
            false,
            SOURCE_LIBRARY_LIMIT,
        )
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter(|(id, _)| !inflight.contains(id))
        .collect(),
        "downloading" => {
            let mut rows = Vec::new();
            for id in &inflight {
                if let Some(item) =
                    MediaItemRepo::get(db.conn(), &ItemId(id.clone())).map_err(|e| e.to_string())?
                {
                    if item.source_id == scope {
                        rows.push((item.id.as_str().to_string(), item.title));
                    }
                }
            }
            rows
        }
        _ => MediaItemRepo::recent_titles(db.conn(), &scope, SOURCE_LIBRARY_LIMIT)
            .map_err(|e| e.to_string())?,
    };
    let truncated = filter != "downloading" && rows.len() as u32 >= SOURCE_LIBRARY_LIMIT;
    let items = rows
        .into_iter()
        .map(|(id, title)| {
            let state_label = download_state_label(inflight.contains(&id), downloaded.contains(&id));
            SourceItemView {
                id,
                title,
                download_state: state_label,
            }
        })
        .collect();
    Ok(SourceLibraryView {
        total,
        truncated,
        items,
    })
}

/// 单个媒体源的元数据覆盖（库管理里「元数据」区展示）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SourceMetaStatsView {
    pub(crate) source_id: String,
    /// 统计条目数（不含标记缺失的条目）。
    pub(crate) total: u64,
    pub(crate) poster: u64,
    pub(crate) external_code: u64,
    pub(crate) release_date: u64,
    pub(crate) actor: u64,
    pub(crate) director: u64,
    pub(crate) maker: u64,
    pub(crate) series: u64,
    pub(crate) category: u64,
    pub(crate) trailer: u64,
    pub(crate) screenshots: u64,
    pub(crate) comments: u64,
    pub(crate) duration: u64,
    /// 抓取状态分布：已完成 / 失败 / 待补 / 无番号。
    pub(crate) done: u64,
    pub(crate) failed: u64,
    pub(crate) pending: u64,
    pub(crate) no_code: u64,
    /// 最近一次抓取完成时间（毫秒）。
    pub(crate) last_scraped_at: Option<i64>,
}

/// 各媒体源的元数据覆盖统计：一次聚合全部源，供库管理展示总数 / 已补 / 缺失。
#[tauri::command]
pub(crate) fn source_metadata_stats(
    state: State<'_, AppState>,
) -> std::result::Result<Vec<SourceMetaStatsView>, String> {
    let db = state
        .db
        .lock()
        .map_err(|_| "数据库锁不可用".to_string())?;
    let rows = MediaItemRepo::source_metadata_stats(db.conn()).map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|(source_id, s)| SourceMetaStatsView {
            source_id,
            total: s.total,
            poster: s.poster,
            external_code: s.external_code,
            release_date: s.release_date,
            actor: s.actor,
            director: s.director,
            maker: s.maker,
            series: s.series,
            category: s.category,
            trailer: s.trailer,
            screenshots: s.screenshots,
            comments: s.comments,
            duration: s.duration,
            done: s.done,
            failed: s.failed,
            pending: s.pending,
            no_code: s.no_code,
            last_scraped_at: s.last_scraped_at,
        })
        .collect())
}

/// 扫描入库一个源。
///
/// **必须 async + `spawn_blocking`**：扫描是纯磁盘 IO（逐目录 `read_dir` + 逐文件
/// 探测时长），耗时随目录树规模线性增长。Tauri 的同步命令跑在主线程上，一条
/// 「整块硬盘」的源会把界面冻死到扫描结束——这与 PRD「扫描期间可见进度」相冲突。
///
/// 进度经 `scan-progress` 事件推给前端；用户可随时用 `cancel_scan` 中止。
#[tauri::command]
pub(crate) async fn scan_source(
    state: State<'_, AppState>,
    id: String,
) -> std::result::Result<ImportReportView, String> {
    let src = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        MediaSourceRepo::get(db.conn(), &SourceId::from(id.clone()))
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("媒体源不存在：{id}"))?
    };

    // 每次扫描从干净的取消位开始：上一次的取消不应影响这一次
    let cancel = Arc::clone(&state.scan_cancel);
    cancel.store(false, Ordering::SeqCst);

    // 合并目录：主根之外登记进来的附加根。只登记不移动文件，条目记绝对路径
    let extra_roots = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        SourceRootRepo::list(db.conn(), &src.id).map_err(|e| e.to_string())?
    };

    let store = Arc::clone(&state.store);
    let prober = state.prober.clone();
    let downloads = Arc::clone(&state.downloads);
    let reporter: Arc<dyn ScanReporter> = Arc::new(EmitScanReporter {
        app: state.app.clone(),
        source_id: src.id.as_str().to_string(),
    });

    // 开跑先报一次「0 进度」：大目录树要几秒才会读到第一个子目录，
    // 界面需要立刻知道「已经开始了」，而不是盯着按钮猜
    reporter.report(&ScanProgress::default());

    let scanned_source = src.id.clone();
    let report = tauri::async_runtime::spawn_blocking(move || {
        let provider = provider_for(&src, prober.as_ref(), &downloads)
            .map_err(|e| e.reason().to_string())?;
        let control = ScanControl {
            reporter: Some(Arc::clone(&reporter)),
            cancel: Some(Arc::clone(&cancel)),
        };
        let report = ImportService::import_with(store.as_ref(), provider.as_ref(), &src, &control)
            .map_err(|e| e.reason().to_string())?;
        let mut discovered = report.stat.discovered;
        let mut stored = report.stored;
        let mut probed = report.probed;
        let mut skipped = report.stat.skipped;
        let mut cancelled = report.cancelled;

        for root in &extra_roots {
            if cancelled {
                break;
            }
            let root_path = PathBuf::from(root);
            let merged: Box<dyn MediaSourceProvider> = match prober.as_ref() {
                Some(p) => Box::new(LocalFolderProvider::with_prober_absolute(
                    &root_path,
                    Arc::clone(p),
                )),
                None => Box::new(LocalFolderProvider::new_absolute(&root_path)),
            };
            // 单个附加目录坏了不扩大为整次扫描失败：跳过它，其余根继续
            if let Ok(part) =
                ImportService::import_with(store.as_ref(), merged.as_ref(), &src, &control)
            {
                discovered += part.stat.discovered;
                stored += part.stored;
                probed += part.probed;
                skipped += part.stat.skipped;
                cancelled = part.cancelled;
            } else {
                skipped += 1;
            }
        }

        Ok::<ImportReportView, String>(ImportReportView {
            discovered,
            stored,
            probed,
            skipped,
            cancelled,
        })
    })
    .await
    .map_err(|e| format!("扫描任务异常中止：{e}"))?;

    // 扫描成功（未被取消）后自动刮削该源的待刮条目：新入库的条目默认 `pending`
    if let Ok(view) = &report {
        if !view.cancelled {
            spawn_auto_scrape(&state, scanned_source);
        }
    }
    report
}

/// 请求中止当前扫描。已入库的条目保留，源不会被置为「扫描失败」。
#[tauri::command]
pub(crate) fn cancel_scan(state: State<'_, AppState>) {
    state.scan_cancel.store(true, Ordering::SeqCst);
}

/// 批量清除入库记录（海报墙「清除所选」）。
///
/// **只删库内的条目记录，绝不删除磁盘上的视频文件**；进度、标签关联、字幕登记
/// 等随条目级联清除，搜索索引同批清理（见 `MediaItemRepo::remove_many`）。
/// 返回实际清除的条数。
///
/// **必须 async + `spawn_blocking`**：一次「全选清除」可能涉及上万条记录，
/// 同步命令跑在主线程会把界面卡住（与 `scan_source` 同一条理由）。
#[tauri::command]
pub(crate) async fn remove_items(
    state: State<'_, AppState>,
    ids: Vec<String>,
) -> std::result::Result<usize, String> {
    let items: Vec<ItemId> = ids.into_iter().map(ItemId::from).collect();
    if items.is_empty() {
        return Ok(0);
    }
    let db = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        let db = db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        MediaItemRepo::remove_many(db.conn(), &items).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("清除任务异常中止：{e}"))?
}

/// 清除某个媒体源及其全部入库记录（「库管理」的整源清除）。
///
/// 与 [`remove_items`] 同一条边界：**只删库内记录，不动磁盘文件**。
/// 源被一并移除，底部源条不再出现；需要时再点「添加目录」重新入库即可。
#[tauri::command]
pub(crate) async fn clear_source(state: State<'_, AppState>, id: String) -> std::result::Result<usize, String> {
    let db = Arc::clone(&state.db);
    let source_id = SourceId::from(id);
    tauri::async_runtime::spawn_blocking(move || {
        let db = db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        if MediaSourceRepo::get(db.conn(), &source_id)
            .map_err(|e| e.to_string())?
            .is_none()
        {
            return Err(format!("媒体源不存在：{}", source_id.as_str()));
        }
        MediaSourceRepo::remove(db.conn(), &source_id).map_err(|e| e.to_string())
    })
    .await
    .map_err(|e| format!("清除任务异常中止：{e}"))?
}

/// 把一个目录合并进已有媒体源：只登记为附加根，**不移动、不复制磁盘文件**。
///
/// 扫描时主根与附加根都会遍历；附加根下的条目记录绝对路径，因此播放不依赖主根。
#[tauri::command]
pub(crate) fn add_source_root(
    state: State<'_, AppState>,
    id: String,
    path: String,
) -> std::result::Result<Vec<String>, String> {
    let path = normalize_local_root(&path);
    if path.is_empty() {
        return Err("请填写要合并的目录".into());
    }
    if !std::path::Path::new(&path).is_dir() {
        return Err(format!("目录不存在：{path}"));
    }
    let source_id = SourceId::from(id);
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let src = MediaSourceRepo::get(db.conn(), &source_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("媒体源不存在：{}", source_id.as_str()))?;

    // 主根与附加根互相包含时，同一批文件会以两种稳定键各入一次库：直接拒绝
    let norm = |s: &str| s.replace('/', "\\").trim_end_matches('\\').to_lowercase();
    let main = norm(&src.location);
    let extra = norm(&path);
    if main == extra || main.starts_with(&format!("{extra}\\")) || extra.starts_with(&format!("{main}\\")) {
        return Err("该目录与主目录相互包含，无需合并".into());
    }

    SourceRootRepo::add(db.conn(), &source_id, &path).map_err(|e| e.to_string())?;
    SourceRootRepo::list(db.conn(), &source_id).map_err(|e| e.to_string())
}

/// 解除一个附加根的登记，并清除该目录下已入库的条目（只删库内记录，不动硬盘文件）。
#[tauri::command]
pub(crate) async fn remove_source_root(
    state: State<'_, AppState>,
    id: String,
    path: String,
) -> std::result::Result<usize, String> {
    let db = Arc::clone(&state.db);
    let source_id = SourceId::from(id);
    tauri::async_runtime::spawn_blocking(move || {
        let db = db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let ids = SourceRootRepo::item_ids_under(db.conn(), &source_id, &path)
            .map_err(|e| e.to_string())?;
        let items: Vec<ItemId> = ids.iter().map(|id| ItemId::from(id.as_str())).collect();
        let removed = MediaItemRepo::remove_many(db.conn(), &items).map_err(|e| e.to_string())?;
        SourceRootRepo::remove(db.conn(), &source_id, &path).map_err(|e| e.to_string())?;
        Ok(removed)
    })
    .await
    .map_err(|e| format!("解除合并异常中止：{e}"))?
}

/// 把若干视频文件添加到已有媒体源（只登记，不移动文件）。
#[tauri::command]
pub(crate) async fn add_videos_to_source(
    state: State<'_, AppState>,
    id: String,
    paths: Vec<String>,
) -> std::result::Result<ImportReportView, String> {
    let source_id = SourceId::from(id);
    let src = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        MediaSourceRepo::get(db.conn(), &source_id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| format!("媒体源不存在：{}", source_id.as_str()))?
    };
    let files: Vec<std::path::PathBuf> = paths
        .into_iter()
        .map(|p| std::path::PathBuf::from(p))
        .filter(|p| p.is_file())
        .collect();
    if files.is_empty() {
        return Err("没有可添加的视频文件".into());
    }

    let cancel = Arc::clone(&state.scan_cancel);
    cancel.store(false, Ordering::SeqCst);
    let store = Arc::clone(&state.store);
    let prober = state.prober.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let provider: Box<dyn MediaSourceProvider> = match prober.as_ref() {
            Some(p) => Box::new(FileListProvider::with_prober(files, Arc::clone(p))),
            None => Box::new(FileListProvider::new(files)),
        };
        let control = ScanControl {
            reporter: None,
            cancel: Some(cancel),
        };
        let report = ImportService::import_with(store.as_ref(), provider.as_ref(), &src, &control)
            .map_err(|e| e.reason().to_string())?;
        Ok::<ImportReportView, String>(ImportReportView {
            discovered: report.stat.discovered,
            stored: report.stored,
            probed: report.probed,
            skipped: report.stat.skipped,
            cancelled: report.cancelled,
        })
    })
    .await
    .map_err(|e| format!("添加视频异常中止：{e}"))?
}

/// 全库删除一个标签取值：所有影片上的该标签一并移除，搜索索引同步重建。
#[tauri::command]
pub(crate) fn delete_dimension_tag(
    state: State<'_, AppState>,
    tag_id: String,
) -> std::result::Result<usize, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let affected = TagRepo::delete_value(db.conn(), &tag_id).map_err(|e| e.to_string())?;
    for id in &affected {
        SearchIndexRepo::reindex_item(db.conn(), &ItemId::from(id.as_str()))
            .map_err(|e| e.to_string())?;
    }
    Ok(affected.len())
}

// ---------------------------------------------------------------------------
// 数据可迁移（FR-07）：导出库到目录 / 从目录导入库
// ---------------------------------------------------------------------------

#[tauri::command]
pub(crate) async fn export_library(
    app: AppHandle,
    dest: String,
) -> std::result::Result<PortabilityReportView, String> {
    let dest = dest.trim().to_string();
    if dest.is_empty() {
        return Err("请填写导出目录".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let outcome = PortabilityService::export(state.store.as_ref(), &dest)
            .map_err(|e| e.reason().to_string())?;
        Ok(PortabilityReportView {
            sources: outcome.sources,
            items: outcome.items,
            items_missing: 0,
            user_tags: outcome.user_tags,
            collections: outcome.collections,
            settings: outcome.settings,
            subtitle_tracks: outcome.subtitle_tracks,
            restored_progress: 0,
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub(crate) async fn import_library(
    app: AppHandle,
    src: String,
) -> std::result::Result<PortabilityReportView, String> {
    let src = src.trim().to_string();
    if src.is_empty() {
        return Err("请填写导出包目录".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let outcome = PortabilityService::import(state.store.as_ref(), &src)
            .map_err(|e| e.reason().to_string())?;
        Ok(PortabilityReportView {
            sources: outcome.sources,
            items: outcome.items,
            items_missing: outcome.items_missing,
            user_tags: outcome.user_tags,
            collections: outcome.collections,
            settings: outcome.settings,
            subtitle_tracks: outcome.subtitle_tracks,
            restored_progress: outcome.restored_progress.len(),
        })
    })
    .await
    .map_err(|e| e.to_string())?
}

// ---------------------------------------------------------------------------
// 海报墙与检索（FR-02 / FR-03）
// ---------------------------------------------------------------------------

/// 海报墙与检索结果共用同一个查询入口：空查询就是「全部条目」。
///
/// 组合筛选与排序全部由 L1 [`SearchService`] 走 L2 规则完成，
/// 本函数只负责把结果翻译成界面视图。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SearchPageView {
    pub(crate) items: Vec<ItemView>,
    pub(crate) total: usize,
    pub(crate) offset: usize,
    pub(crate) limit: usize,
    pub(crate) has_more: bool,
}

pub(crate) fn build_item_views(
    state: &AppState,
    hits: Vec<cinema_app::search_service::SearchHit>,
) -> std::result::Result<Vec<ItemView>, String> {
    // 分页视图（<= 300 条）按主键点查观看进度，避免每次翻页全表扫描 playback_state
    let inflight = inflight_download_ids(state);
    let (progress_map, missing, downloaded, online_sources): (
        std::collections::HashMap<String, cinema_infra::repo::PlaybackSnapshot>,
        std::collections::BTreeSet<String>,
        std::collections::BTreeSet<String>,
        std::collections::BTreeSet<String>,
    ) = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let progress_map = if hits.len() <= 300 {
            let ids: Vec<&str> = hits.iter().map(|h| h.item.id.as_str()).collect();
            PlaybackRepo::progress_for_ids(db.conn(), &ids).map_err(|e| e.to_string())?
        } else {
            PlaybackRepo::list_all(db.conn()).map_err(|e| e.to_string())?
        };
        let missing = MediaItemRepo::missing_ids(db.conn())
            .map_err(|e| e.to_string())?
            .into_iter()
            .map(|id| id.0)
            .collect();
        let downloaded = ItemTagRepo::item_ids_named(db.conn(), DIM_DOWNLOAD, DOWNLOAD_DONE)
            .map_err(|e| e.to_string())?
            .into_iter()
            .collect();
        let online_sources = MediaSourceRepo::list(db.conn())
            .map_err(|e| e.to_string())?
            .into_iter()
            .filter(|src| src.kind == SourceKind::OnlineSite)
            .map(|src| src.id.as_str().to_string())
            .collect();
        (progress_map, missing, downloaded, online_sources)
    };

    let mut out = Vec::with_capacity(hits.len());
    for hit in hits {
        let item = hit.item;
        let progress = progress_map
            .get(item.id.as_str())
            .copied()
            .unwrap_or_default();
        // 续播文案的百分比同样出自 L2 规则，不在界面层另算一遍
        let offer = ResumePolicy::resume_offer(
            Some(Progress {
                position_ms: progress.position_ms,
                duration_ms: progress.duration_ms,
            }),
            item.duration_ms,
        );
        let has_poster = item.poster_id.is_some();
        let download_state = if online_sources.contains(item.source_id.as_str()) {
            Some(download_state_label(
                inflight.contains(item.id.as_str()),
                downloaded.contains(item.id.as_str()),
            ))
        } else {
            None
        };
        out.push(ItemView {
            id: item.id.as_str().to_string(),
            title: item.title,
            duration_ms: item.duration_ms,
            position_ms: progress.position_ms,
            resume_percent: offer.map(|o| o.percent),
            watched: progress.watched,
            missing: missing.contains(item.id.as_str()),
            has_poster,
            download_state,
            episode_note: episode_note_of(item.overview.as_deref()),
        });
    }
    Ok(out)
}

#[tauri::command]
pub(crate) fn search_items(
    state: State<'_, AppState>,
    query: SearchQueryView,
) -> std::result::Result<Vec<ItemView>, String> {
    let hits = SearchService::search(
        state.store.as_ref(),
        &SearchQuery {
            text: query.text,
            filters: query.filters.into_iter().collect(),
            sort: SortMode::from_tag(&query.sort),
            source_id: query
                .source_id
                .filter(|id| !id.trim().is_empty())
                .map(|id| id.trim().to_string()),
        },
    )
    .map_err(|e| e.reason().to_string())?;
    build_item_views(&state, hits)
}

/// 分页检索：返回当前页条目与命中总数，供海量片库首屏秒开与滚动翻页。
#[tauri::command]
pub(crate) fn search_items_paged(
    state: State<'_, AppState>,
    query: SearchQueryView,
    offset: Option<usize>,
    limit: Option<usize>,
) -> std::result::Result<SearchPageView, String> {
    let page = SearchService::search_paged(
        state.store.as_ref(),
        &SearchQuery {
            text: query.text,
            filters: query.filters.into_iter().collect(),
            sort: SortMode::from_tag(&query.sort),
            source_id: query
                .source_id
                .filter(|id| !id.trim().is_empty())
                .map(|id| id.trim().to_string()),
        },
        offset.unwrap_or(0),
        limit.unwrap_or(120).clamp(1, 500),
    )
    .map_err(|e| e.reason().to_string())?;
    let items = build_item_views(&state, page.hits)?;
    Ok(SearchPageView {
        items,
        total: page.total,
        offset: page.offset,
        limit: page.limit,
        has_more: page.has_more,
    })
}

/// 已登记的标签维度（按配置顺序），供检索区渲染维度面板。
#[tauri::command]
pub(crate) fn list_dimensions(state: State<'_, AppState>) -> std::result::Result<Vec<DimensionView>, String> {
    let dims = SearchService::dimensions(state.store.as_ref())
        .map_err(|e| e.reason().to_string())?;
    Ok(dims
        .into_iter()
        .map(|d| DimensionView {
            id: d.id,
            label: d.label,
            selector: match d.selector {
                cinema_domain::ports::tag_dimension::Selector::Single => "single",
                cinema_domain::ports::tag_dimension::Selector::Multi => "multi",
            }
            .into(),
            source: match d.source {
                cinema_domain::ports::tag_dimension::TagSource::Metadata => "metadata",
                cinema_domain::ports::tag_dimension::TagSource::Derived => "derived",
                cinema_domain::ports::tag_dimension::TagSource::User => "user",
            }
            .into(),
            order: d.order,
            editable: d.editable,
            lockable: d.lockable,
        })
        .collect())
}

/// 某维度下的取值及使用频次（频次降序）。
#[tauri::command]
pub(crate) fn list_dimension_tags(
    state: State<'_, AppState>,
    dimension_id: String,
    source_id: Option<String>,
) -> std::result::Result<Vec<TagUsageView>, String> {
    let scoped = source_id.as_deref().map(str::trim).filter(|id| !id.is_empty());
    let usage = if let Some(source_id) = scoped {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let mut usage = TagRepo::usage_by_dimension_scoped(db.conn(), &dimension_id, Some(source_id))
            .map_err(|e| e.to_string())?;
        if dimension_id == DIM_YEAR {
            usage.sort_by(|a, b| b.name.cmp(&a.name));
        }
        usage
    } else {
        SearchService::dimension_tags(state.store.as_ref(), &dimension_id)
            .map_err(|e| e.reason().to_string())?
    };
    Ok(usage
        .into_iter()
        .map(|u| TagUsageView {
            id: u.tag_id,
            name: u.name,
            count: u.count,
        })
        .collect())
}

#[tauri::command]
pub(crate) fn resume_offer(
    state: State<'_, AppState>,
    item_id: String,
) -> std::result::Result<Option<ResumeOfferView>, String> {
    let (item, _src) = load_item(&state, &item_id)?;
    let offer = ProgressService::resume_point(state.store.as_ref(), &item.id, item.duration_ms)
        .map_err(|e| e.reason().to_string())?;
    Ok(offer.map(|o| ResumeOfferView {
        position_ms: o.position_ms,
        percent: o.percent,
        duration_ms: item.duration_ms,
    }))
}

#[tauri::command]
pub(crate) fn ui_constants() -> UiConstants {
    UiConstants {
        preview_trigger_ms: PREVIEW_TRIGGER_MS,
        preview_segment_ms: PREVIEW_SEGMENT_MS,
        control_bar_px: CONTROL_BAR_PX,
    }
}

#[tauri::command]
pub(crate) fn library_stats(state: State<'_, AppState>) -> std::result::Result<LibraryStats, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    Ok(LibraryStats {
        sources: MediaSourceRepo::list(db.conn())
            .map_err(|e| e.to_string())?
            .len(),
        items: MediaItemRepo::count(db.conn()).map_err(|e| e.to_string())?,
        decoder_ready: state.prober.is_some(),
    })
}

/// 清除单条影片的续播进度（Infuse / Plex 顶部「继续观看」横排一键移出）。
#[tauri::command]
pub(crate) fn clear_item_progress(
    state: State<'_, AppState>,
    item_id: String,
) -> std::result::Result<(), String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let id = ItemId::from(item_id);
    cinema_infra::repo::PlaybackRepo::clear(db.conn(), &id).map_err(|e| e.to_string())
}

/// 在系统资源管理器中定位并高亮该本地视频文件。
#[tauri::command]
pub(crate) fn reveal_item_in_explorer(
    state: State<'_, AppState>,
    item_id: String,
) -> std::result::Result<(), String> {
    let (item, src) = load_item(&state, &item_id)?;
    let full = match (src.kind, item.rel_path.as_deref()) {
        (SourceKind::LocalFolder, Some(rel)) => {
            let p = PathBuf::from(rel);
            if p.is_absolute() {
                p
            } else {
                PathBuf::from(&src.location).join(rel)
            }
        }
        _ => return Err("仅本地磁盘影片支持定位文件所在目录".into()),
    };
    if !full.exists() {
        return Err(format!("文件当前不可访问：{}", full.display()));
    }
    #[cfg(windows)]
    {
        let _ = std::process::Command::new("explorer")
            .arg(format!("/select,{}", full.to_string_lossy()))
            .spawn();
    }
    Ok(())
}

/// 文件夹目录浏览视图节点（SenPlayer 风格「海报墙 / 目录直达」双轨视图）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FolderGroupView {
    pub(crate) folder_path: String,
    pub(crate) display_name: String,
    pub(crate) source_name: String,
    pub(crate) item_count: usize,
    pub(crate) sample_item_id: Option<String>,
    pub(crate) items: Vec<FolderItemEntryView>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct FolderItemEntryView {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) file_name: String,
    pub(crate) duration_ms: Option<i64>,
    pub(crate) size_bytes: Option<u64>,
    pub(crate) has_poster: bool,
    pub(crate) position_ms: i64,
    pub(crate) watched: bool,
}

#[tauri::command]
pub(crate) fn list_folder_entries(
    state: State<'_, AppState>,
    source_id: Option<String>,
) -> std::result::Result<Vec<FolderGroupView>, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let sources = MediaSourceRepo::list(db.conn()).map_err(|e| e.to_string())?;
    let src_map: std::collections::HashMap<String, (String, String)> = sources
        .into_iter()
        .map(|s| (s.id.0, (s.name, s.location)))
        .collect();

    let mut groups: std::collections::BTreeMap<String, FolderGroupView> = std::collections::BTreeMap::new();
    let sql = if source_id.as_deref().is_some_and(|s| !s.is_empty()) {
        "SELECT m.id, m.source_id, m.title, m.rel_path, m.duration_ms, m.size_bytes, m.poster_id,
                COALESCE(p.position_ms, 0), COALESCE(p.watched, 0)
         FROM media_item m
         LEFT JOIN playback_state p ON p.item_id = m.id
         WHERE m.source_id = ?1
         ORDER BY m.rel_path ASC, m.title ASC
         LIMIT 4000"
    } else {
        "SELECT m.id, m.source_id, m.title, m.rel_path, m.duration_ms, m.size_bytes, m.poster_id,
                COALESCE(p.position_ms, 0), COALESCE(p.watched, 0)
         FROM media_item m
         LEFT JOIN playback_state p ON p.item_id = m.id
         ORDER BY m.source_id ASC, m.rel_path ASC, m.title ASC
         LIMIT 4000"
    };

    let mut stmt = db.conn().prepare(sql).map_err(|e| e.to_string())?;
    let mut rows = if let Some(sid) = source_id.as_deref().filter(|s| !s.is_empty()) {
        stmt.query([sid]).map_err(|e| e.to_string())?
    } else {
        stmt.query([]).map_err(|e| e.to_string())?
    };

    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let id: String = row.get(0).map_err(|e| e.to_string())?;
        let sid: String = row.get(1).map_err(|e| e.to_string())?;
        let title: String = row.get(2).map_err(|e| e.to_string())?;
        let rel_path: Option<String> = row.get(3).map_err(|e| e.to_string())?;
        let duration_ms: Option<i64> = row.get(4).map_err(|e| e.to_string())?;
        let size_bytes: Option<i64> = row.get(5).map_err(|e| e.to_string())?;
        let poster_id: Option<String> = row.get(6).map_err(|e| e.to_string())?;
        let position_ms: i64 = row.get(7).map_err(|e| e.to_string())?;
        let watched: i64 = row.get(8).map_err(|e| e.to_string())?;

        let (src_name, src_loc) = src_map
            .get(&sid)
            .cloned()
            .unwrap_or_else(|| ("未知来源".into(), String::new()));

        let (folder_key, folder_display, file_name) = match rel_path.as_deref() {
            Some(rp) if !rp.trim().is_empty() => {
                let norm = rp.replace('\\', "/");
                if let Some(pos) = norm.rfind('/') {
                    let dir = &norm[..pos];
                    let fname = &norm[pos + 1..];
                    let key = format!("{src_name}::{dir}");
                    let disp = dir.rsplit('/').next().filter(|s| !s.is_empty()).unwrap_or(dir);
                    (key, format!("{src_name} / {disp}"), fname.to_string())
                } else {
                    (format!("{src_name}::/"), format!("{src_name}（根目录）"), norm)
                }
            }
            _ => (
                format!("{src_name}::online"),
                if src_loc.is_empty() { src_name.clone() } else { format!("{src_name} · 在线源") },
                title.clone(),
            ),
        };

        let entry = groups.entry(folder_key.clone()).or_insert_with(|| FolderGroupView {
            folder_path: folder_key,
            display_name: folder_display,
            source_name: src_name.clone(),
            item_count: 0,
            sample_item_id: None,
            items: Vec::new(),
        });
        entry.item_count += 1;
        if entry.sample_item_id.is_none() && poster_id.is_some() {
            entry.sample_item_id = Some(id.clone());
        }
        entry.items.push(FolderItemEntryView {
            id,
            title,
            file_name,
            duration_ms,
            size_bytes: size_bytes.map(|n| n.max(0) as u64),
            has_poster: poster_id.is_some(),
            position_ms,
            watched: watched != 0,
        });
    }

    let mut out: Vec<FolderGroupView> = groups.into_values().collect();
    out.sort_by(|a, b| b.item_count.cmp(&a.item_count).then_with(|| a.display_name.cmp(&b.display_name)));
    Ok(out)
}

/// 同目录 / 同系列「下一集」视图（支持片尾自动连播提示）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NextEpisodeView {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) has_poster: bool,
}

#[tauri::command]
pub(crate) fn next_episode_for(
    state: State<'_, AppState>,
    item_id: String,
) -> std::result::Result<Option<NextEpisodeView>, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let id = ItemId::from(item_id);
    let Some(cur) = MediaItemRepo::get(db.conn(), &id).map_err(|e| e.to_string())? else {
        return Ok(None);
    };
    let Some(cur_rel) = cur.rel_path.as_deref() else {
        return Ok(None);
    };
    let norm = cur_rel.replace('\\', "/");
    let cur_dir = norm.rfind('/').map(|i| &norm[..i]).unwrap_or("");

    let mut stmt = db
        .conn()
        .prepare(
            "SELECT id, title, rel_path, poster_id
             FROM media_item
             WHERE source_id = ?1 AND rel_path IS NOT NULL
             ORDER BY rel_path ASC, title ASC",
        )
        .map_err(|e| e.to_string())?;
    let mut rows = stmt
        .query([cur.source_id.as_str()])
        .map_err(|e| e.to_string())?;

    let mut siblings: Vec<(String, String, String, bool)> = Vec::new();
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let sid: String = row.get(0).map_err(|e| e.to_string())?;
        let title: String = row.get(1).map_err(|e| e.to_string())?;
        let rp: String = row.get(2).map_err(|e| e.to_string())?;
        let has_poster: bool = row.get::<_, Option<String>>(3).map_err(|e| e.to_string())?.is_some();
        let n = rp.replace('\\', "/");
        let dir = n.rfind('/').map(|i| &n[..i]).unwrap_or("");
        if dir == cur_dir {
            siblings.push((sid, title, n, has_poster));
        }
    }
    if siblings.len() < 2 {
        return Ok(None);
    }
    let pos = siblings.iter().position(|(sid, _, _, _)| sid == cur.id.as_str());
    if let Some(i) = pos {
        if let Some((next_id, next_title, _, has_poster)) = siblings.get(i + 1) {
            return Ok(Some(NextEpisodeView {
                id: next_id.clone(),
                title: next_title.clone(),
                has_poster: *has_poster,
            }));
        }
    }
    Ok(None)
}

