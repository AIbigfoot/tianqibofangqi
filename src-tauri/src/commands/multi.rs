//! 多屏同步播放与音轨/音频焦点控制。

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
use crate::commands::online::*;
use crate::commands::playback::*;
use crate::commands::privacy_cmd::*;
use crate::commands::scrape::*;
use crate::commands::storage::*;

// ---------------------------------------------------------------------------
// 多屏（FR-06）：布局、上限、每格操作与退出
// ---------------------------------------------------------------------------

/// 界面可选的布局（PRD FR-06「布局」表）。
#[tauri::command]
pub(crate) fn multi_layouts() -> Vec<MultiLayoutView> {
    Layout::ALL
        .iter()
        .map(|layout| MultiLayoutView {
            tag: layout.tag().to_string(),
            label: layout.label().to_string(),
            slots: layout.slots(),
        })
        .collect()
}

/// 多屏整体状态（前端按固定节奏轮询；放阻塞线程池避免网络流卡住主线程）。
#[tauri::command]
pub(crate) async fn multi_status(app: AppHandle) -> std::result::Result<MultiScreenView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        poll_screens(&state);
        Ok(multi_view(&state))
    })
    .await
    .map_err(|e| e.to_string())?
}

/// 切换布局。格位数不足以容纳已开启窗口时拒绝，由用户先移除窗口。
#[tauri::command]
pub(crate) fn multi_set_layout(
    state: State<'_, AppState>,
    layout: String,
) -> std::result::Result<MultiScreenView, String> {
    let layout = Layout::from_tag(&layout);
    state
        .playback
        .lock()
        .map_err(|_| "播放服务锁不可用".to_string())?
        .set_layout(layout)
        .map_err(|e| e.reason().to_string())?;
    Ok(multi_view(&state))
}

/// 调整同时播放上限（默认 4，可调）。上限降低不影响已开启的窗口。
#[tauri::command]
pub(crate) fn multi_set_limit(
    state: State<'_, AppState>,
    limit: u32,
) -> std::result::Result<MultiScreenView, String> {
    let limit = limit.max(1) as usize;
    if let Ok(mut svc) = state.playback.lock() {
        svc.set_limit(limit);
    }
    // 持久化到设置，下次启动沿用（架构 §9「每个新功能在 setting 中有开关」）
    {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        SettingRepo::set(db.conn(), KEY_MAX_SCREENS, &limit.to_string())
            .map_err(|e| e.to_string())?;
    }
    Ok(multi_view(&state))
}

/// 开关并发发声（默认关闭，硬约束 C6）：开启后多路同时出声，关闭即回落单路发声。
///
/// 即时生效：开启时全部已开窗口立刻出声；关闭时只保留当前发声窗口。
/// 字幕会话随模式切换收尾：单路模式只有主上下文，并发模式才按格各持一份，
/// 因此切换时把旧模式的会话全部收掉（避免识别子进程成为孤儿）。
#[tauri::command]
pub(crate) fn multi_set_concurrent_audio(
    state: State<'_, AppState>,
    enabled: bool,
) -> std::result::Result<MultiScreenView, String> {
    if let Ok(mut svc) = state.playback.lock() {
        svc.set_concurrent_audio(enabled);
    }
    if let Ok(mut runtime) = state.subtitles.lock() {
        if enabled {
            // 切到并发发声：原主上下文（未并发时的唯一会话）随模式切换收尾
            let _ = runtime.main().service.close(state.store.as_ref());
            runtime.main().target_lang = None;
        } else {
            // 切回单路发声：各格并发上下文收尾，会话回到主上下文
            for slot in runtime.slot_keys() {
                runtime.close_slot(state.store.as_ref(), slot);
            }
        }
    }
    // 持久化到设置，下次启动沿用（架构 §9「每个新功能在 setting 中有开关」）
    {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        SettingRepo::set(
            db.conn(),
            KEY_CONCURRENT_AUDIO,
            if enabled { "true" } else { "false" },
        )
        .map_err(|e| e.to_string())?;
    }
    Ok(multi_view(&state))
}

/// 在某格打开影片（已有窗口的屏位视为「重试 / 更换影片」，先关闭再重开）。
#[tauri::command]
pub(crate) fn multi_open(
    state: State<'_, AppState>,
    slot: u32,
    item_id: String,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    start_ms: Option<i64>,
) -> std::result::Result<MultiScreenView, String> {
    if open_slots(&state).contains(&slot) {
        close_slot(&state, slot);
    }

    let (item, src) = load_item(&state, &item_id)?;
    let provider = provider_for(&src, state.prober.as_ref(), &state.downloads)
        .map_err(|e| e.reason().to_string())?;
    // 已下载完成的在线条目直接播本地成品，避免每次点开都重新边下边播
    let ref_ = match downloaded_play_ref(state.store.as_ref(), &item, &src) {
        Some(local) => local,
        None => provider.open(&item).map_err(|e| e.reason().to_string())?,
    };
    let facts = if state.prober.is_some() {
        provider.probe(&ref_).ok()
    } else {
        None
    };
    let stream = online_stream_path(&src, &ref_);
    let start_at = start_ms.map(|ms| Progress {
        position_ms: ms,
        duration_ms: item.duration_ms,
    });

    place_screen_host(&state, slot, false, Some((x, y, width, height)))?;

    let opened = state
        .playback
        .lock()
        .map_err(|_| "播放服务锁不可用".to_string())?
        .open_screen(slot, ref_, start_at);

    if let Err(err) = opened {
        state.factory.set_target(None);
        state.factory.forget_screen(slot);
        if let Ok(hosts) = state.hosts.lock() {
            if let Some(host) = hosts.screens.get(&slot) {
                host.hide();
            }
        }
        return Err(err.reason().to_string());
    }

    if let Ok(mut screens) = state.screens.lock() {
        screens.insert(
            slot,
            ScreenSlot {
                item_id: item.id.clone(),
                title: item.title.clone(),
                facts,
                fault: None,
                buffering: false,
                stream,
                stream_retry_at: None,
                stream_bytes: 0,
                opened_at: std::time::Instant::now(),
            },
        );
    }

    Ok(multi_view(&state))
}

/// 重摆某格画面矩形（布局变化 / 窗口尺寸变化时由前端上报）。
#[tauri::command]
pub(crate) fn multi_place(
    state: State<'_, AppState>,
    slot: u32,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> std::result::Result<(), String> {
    let hosts = state.hosts.lock().map_err(|_| "宿主窗口锁不可用".to_string())?;
    if let Some(host) = hosts.screens.get(&slot) {
        host.place(x, y, width, height);
    }
    Ok(())
}

/// 关闭某格（其余格继续；关闭发声窗口时焦点按屏位顺序移交）。
#[tauri::command]
pub(crate) fn multi_remove(
    state: State<'_, AppState>,
    slot: u32,
) -> std::result::Result<MultiScreenView, String> {
    close_slot(&state, slot);
    Ok(multi_view(&state))
}

/// 切换发声窗口（单声道输出：同一时刻只有一路发声）。切换即时生效。
#[tauri::command]
pub(crate) fn multi_set_speaker(
    state: State<'_, AppState>,
    slot: u32,
) -> std::result::Result<MultiScreenView, String> {
    // 实时字幕的音频抽头绑定在旧发声窗口的主上下文上：切换前先收尾会话
    // （并发发声模式下每格各有独立会话，不受发声窗切换影响）
    let concurrent = state
        .playback
        .lock()
        .map(|svc| svc.concurrent_audio())
        .unwrap_or(false);
    if !concurrent {
        if let Ok(mut runtime) = state.subtitles.lock() {
            let _ = runtime.main().service.close(state.store.as_ref());
            runtime.main().target_lang = None;
        }
    }
    state
        .playback
        .lock()
        .map_err(|_| "播放服务锁不可用".to_string())?
        .set_speaker(slot)
        .map_err(|e| e.reason().to_string())?;
    Ok(multi_view(&state))
}

/// 播放 / 暂停某格（每格独立，不影响其他格）。
#[tauri::command]
pub(crate) fn multi_set_paused(state: State<'_, AppState>, slot: u32, paused: bool) {
    if let Ok(svc) = state.playback.lock() {
        svc.screen_command(
            slot,
            if paused {
                PlayerCmd::Pause
            } else {
                PlayerCmd::Play
            },
        );
    }
    // 实时字幕联动：并发发声模式下每格有自己的会话，操作哪格就联动哪格；
    // 否则会话只在发声窗口的主上下文，仅当操作的是发声窗口时才联动
    let (is_speaker, concurrent) = state
        .playback
        .lock()
        .map(|svc| (svc.speaker() == Some(slot), svc.concurrent_audio()))
        .unwrap_or((false, false));
    if concurrent || is_speaker {
        if let Ok(mut runtime) = state.subtitles.lock() {
            let ctx = if concurrent {
                runtime.slot(slot)
            } else {
                runtime.main()
            };
            let _ = if paused {
                ctx.service.on_pause()
            } else {
                ctx.service.on_resume()
            };
        }
    }
}

/// 跳转某格进度。
#[tauri::command]
pub(crate) fn multi_seek(state: State<'_, AppState>, slot: u32, position_ms: i64) {
    if let Ok(svc) = state.playback.lock() {
        svc.screen_command(slot, PlayerCmd::Seek { position_ms });
    }
    let (is_speaker, concurrent) = state
        .playback
        .lock()
        .map(|svc| (svc.speaker() == Some(slot), svc.concurrent_audio()))
        .unwrap_or((false, false));
    if concurrent || is_speaker {
        if let Ok(mut runtime) = state.subtitles.lock() {
            let ctx = if concurrent {
                runtime.slot(slot)
            } else {
                runtime.main()
            };
            let _ = ctx.service.on_seek(position_ms);
        }
    }
}

/// 设置某格倍速。
#[tauri::command]
pub(crate) fn multi_set_rate(state: State<'_, AppState>, slot: u32, rate: f64) {
    if let Ok(svc) = state.playback.lock() {
        svc.screen_command(slot, PlayerCmd::SetRate(rate));
    }
}

/// 选择某格音轨 / 字幕轨道。
#[tauri::command]
pub(crate) fn multi_select_track(
    state: State<'_, AppState>,
    slot: u32,
    kind: String,
    index: i64,
) -> std::result::Result<(), String> {
    let selection = match kind.as_str() {
        "audio" => TrackSelection::Audio(index),
        "subtitle" => TrackSelection::Subtitle(index),
        "subtitle_off" => TrackSelection::SubtitleOff,
        other => return Err(format!("未知的轨道类型：{other}")),
    };
    if let Ok(svc) = state.playback.lock() {
        svc.screen_command(slot, PlayerCmd::SelectTrack(selection));
    }
    Ok(())
}

/// 隐藏全部画面窗口（多屏期间「浏览库」用：原生画面让位给海报墙，音频继续）。
#[tauri::command]
pub(crate) fn multi_hide_all(state: State<'_, AppState>) {
    if let Ok(hosts) = state.hosts.lock() {
        for host in hosts.screens.values() {
            host.hide();
        }
    }
}

/// 隐藏单格画面窗口：某格故障时让位给错误卡（其余格画面不受影响）。
#[tauri::command]
pub(crate) fn multi_hide_slot(state: State<'_, AppState>, slot: u32) {
    if let Ok(hosts) = state.hosts.lock() {
        if let Some(host) = hosts.screens.get(&slot) {
            host.hide();
        }
    }
}

/// 单条音轨的展示视图（索引与文案均取自打开播放时探测到的流事实）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AudioTrackView {
    /// mpv 轨道索引，前端直接作为 `aid` 回传（与 `multi_select_track` 对齐）。
    pub(crate) index: i64,
    pub(crate) label: String,
}

/// 某格音轨清单：标签取「语言 → 编码 → 音轨 序号」逐级降级，不发明文档未定义的规则。
#[tauri::command]
pub(crate) fn multi_audio_tracks(state: State<'_, AppState>, slot: u32) -> Vec<AudioTrackView> {
    let Some(facts) = slot_facts(&state, slot) else {
        return Vec::new();
    };
    facts
        .audio_tracks
        .iter()
        .map(|track| AudioTrackView {
            index: track.index,
            label: track
                .lang
                .clone()
                .filter(|s| !s.trim().is_empty())
                .or_else(|| track.codec.clone().filter(|s| !s.trim().is_empty()))
                .unwrap_or_else(|| format!("音轨 {}", track.index)),
        })
        .collect()
}

/// 退出多屏（PRD FR-06「退出」）：必须由用户明确二选一，不设默认。
#[tauri::command]
pub(crate) fn multi_exit(
    state: State<'_, AppState>,
    policy: String,
) -> std::result::Result<MultiScreenView, String> {
    let policy = ExitPolicy::from_tag(&policy).ok_or_else(|| "退出方式必须明确选择".to_string())?;
    match policy {
        ExitPolicy::KeepProgressAndReturn => {
            // 保留发声窗口的进度并回到单路，关闭其余窗口
            let keep = current_slot(&state);
            // 回到单路即回到主上下文：保留格的并发字幕会话也必须收尾，
            // 否则识别子进程会随着会话进入无人认领的空转状态。
            if let (Some(keep), Ok(mut runtime)) = (keep, state.subtitles.lock()) {
                runtime.close_slot(state.store.as_ref(), keep);
            }
            for slot in open_slots(&state) {
                if Some(slot) != keep {
                    close_slot(&state, slot);
                }
            }
        }
        ExitPolicy::StopAll => close_all_screens(&state),
    }
    Ok(multi_view(&state))
}

