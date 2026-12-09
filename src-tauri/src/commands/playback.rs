//! 单路播放控制、屏位生命周期、悬浮窗管理、悬停预览与硬解/字幕偏移。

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

use crate::host_window::{self, HostWindow};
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
use crate::commands::privacy_cmd::*;
use crate::commands::scrape::*;
use crate::commands::storage::*;

pub(crate) fn stop_preview_inner(state: &AppState) {
    if let Ok(mut svc) = state.playback.lock() {
        svc.stop_preview();
    }
    state.factory.set_target(None);
    state.factory.forget_preview();
    if let Ok(hosts) = state.hosts.lock() {
        if let Some(host) = &hosts.preview {
            host.set_click_through(false);
            host.hide();
        }
    }
}

// ---------------------------------------------------------------------------
// 多屏（FR-06）辅助：屏位状态、进度落库、格位生命周期、轮询
// ---------------------------------------------------------------------------

/// 已开启的屏位（升序）。以 L1 治理点为准（额度 / 焦点 / 窗口集合都在那里）。
pub(crate) fn open_slots(state: &AppState) -> Vec<u32> {
    state
        .playback
        .lock()
        .map(|svc| svc.screens())
        .unwrap_or_default()
}

/// 当前「操作目标」屏位：发声窗口优先，否则最小屏位。无窗口时 `None`。
///
/// 多屏时单条命令（暂停 / 跳转 / 字幕）需要一个作用对象；界面点击某格会显式传屏位。
pub(crate) fn current_slot(state: &AppState) -> Option<u32> {
    let slots = open_slots(state);
    if slots.is_empty() {
        return None;
    }
    if let Ok(svc) = state.playback.lock() {
        if let Some(speaker) = svc.speaker() {
            if slots.contains(&speaker) {
                return Some(speaker);
            }
        }
    }
    slots.first().copied()
}

/// 某屏位正在播放的条目。
pub(crate) fn slot_item(state: &AppState, slot: u32) -> Option<ItemId> {
    state
        .screens
        .lock()
        .ok()
        .and_then(|map| map.get(&slot).map(|entry| entry.item_id.clone()))
}

/// 某屏位的流事实（打开播放时探测得到），供实时字幕入口可见性判定。
pub(crate) fn slot_facts(state: &AppState, slot: u32) -> Option<StreamFacts> {
    state
        .screens
        .lock()
        .ok()
        .and_then(|map| map.get(&slot).and_then(|entry| entry.facts.clone()))
}

/// 某屏位在线源（边下边播）的本地缓存文件；本地源为 `None`。
pub(crate) fn slot_stream(state: &AppState, slot: u32) -> Option<PathBuf> {
    state
        .screens
        .lock()
        .ok()
        .and_then(|map| map.get(&slot).and_then(|entry| entry.stream.clone()))
}

pub(crate) fn set_slot_fault(state: &AppState, slot: u32, fault: Option<String>) {
    let has_fault = fault.is_some();
    if let Ok(mut screens) = state.screens.lock() {
        if let Some(entry) = screens.get_mut(&slot) {
            entry.fault = fault;
        }
    }
    // 故障发生时立刻隐藏原生 Win32 画面子窗口，避免其盖在 HTML 错误页之上吞掉「返回海报墙」点击
    if has_fault && slot == 0 {
        if let Ok(hosts) = state.hosts.lock() {
            if let Some(host) = hosts.screens.get(&0) {
                host.hide();
            }
        }
    }
}

pub(crate) fn set_slot_buffering(state: &AppState, slot: u32, active: bool) {
    if let Ok(mut screens) = state.screens.lock() {
        if let Some(entry) = screens.get_mut(&slot) {
            entry.buffering = active;
        }
    }
}

/// 某格进度落库（按条目维度）。关闭 / 退出前调用；若是 Emby / Jellyfin 条目，同步异步回写服务器进度。
pub(crate) fn finish_slot_progress(state: &AppState, slot: u32) {
    let Some(item_id) = slot_item(state, slot) else {
        return;
    };
    let Some(core) = state.factory.screen(slot) else {
        return;
    };
    let position = core.position_ms().unwrap_or(0);
    let duration = core.duration_ms();
    let _ = ProgressService::finish(state.store.as_ref(), &item_id, position, duration);

    // 异步回写 Emby / Jellyfin 播放进度与已看状态（不阻塞退出返回）
    if position > 5_000 {
        let scrobble = state.db.lock().ok().and_then(|db| {
            let item = MediaItemRepo::get(db.conn(), &item_id).ok().flatten()?;
            let remote_id = cinema_adapters::media_server::extract_remote_id_from_stable_key(
                &item.stable_key,
            )?;
            let src = MediaSourceRepo::get(db.conn(), &item.source_id).ok().flatten()?;
            let token = crate::commands::ecosystem::load_media_server_token(&db, &src)?;
            let user_id = crate::commands::ecosystem::load_media_server_user_id(&db, &src);
            let watched = duration
                .filter(|d| *d > 0)
                .map(|d| (position as f64 / d as f64) >= 0.90)
                .unwrap_or(false);
            Some((src.location, token, user_id, remote_id, position, watched))
        });
        if let Some((endpoint, token, user_id, remote_id, pos, watched)) = scrobble {
            std::thread::spawn(move || {
                let _ = cinema_adapters::media_server::report_playback_progress(
                    &endpoint,
                    &token,
                    user_id.as_deref(),
                    &remote_id,
                    pos,
                    watched,
                );
            });
        }
    }
}

fn folder_pref_key_for_item(item: &MediaItem) -> Option<String> {
    let rel = item.rel_path.as_deref()?.replace('\\', "/");
    let dir = rel.rfind('/').map(|i| &rel[..i]).unwrap_or("");
    Some(format!("folder_track_pref:{}:{}", item.source_id.as_str(), dir))
}

fn save_folder_track_pref(state: &AppState, slot: u32) {
    let Some(item_id) = slot_item(state, slot) else {
        return;
    };
    let Some(core) = state.factory.screen(slot) else {
        return;
    };
    let (alang, slang) = core.active_track_langs();
    if alang.is_none() && slang.is_none() {
        return;
    }
    if let Ok(db) = state.db.lock() {
        if let Ok(Some(item)) = MediaItemRepo::get(db.conn(), &item_id) {
            if let Some(key) = folder_pref_key_for_item(&item) {
                let val = format!(
                    "{}|{}",
                    alang.unwrap_or_default(),
                    slang.unwrap_or_default()
                );
                let _ = SettingRepo::set(db.conn(), &key, &val);
            }
        }
    }
}

/// 关闭某格：发声窗口先行字幕收尾 → 落库进度 → 释放实例与画面窗口 → 同步状态。
pub(crate) fn close_slot(state: &AppState, slot: u32) {
    close_slot_inner(state, slot, true);
}

fn close_slot_inner(state: &AppState, slot: u32, drop_host: bool) {
    save_folder_track_pref(state, slot);
    // 实时字幕的音频抽头绑定在该格实例上：关闭该格即关闭它的字幕会话。
    // 并发发声模式下每格各有一份会话（键为屏位）；否则会话只在「发声窗口」的主上下文。
    let (was_speaker, concurrent) = state
        .playback
        .lock()
        .map(|svc| (svc.speaker() == Some(slot), svc.concurrent_audio()))
        .unwrap_or((false, false));
    if let Ok(mut runtime) = state.subtitles.lock() {
        // 该格的并发上下文（若有）一并收尾
        runtime.close_slot(state.store.as_ref(), slot);
        if !concurrent && was_speaker {
            let _ = runtime.main().service.close(state.store.as_ref());
            runtime.main().target_lang = None;
        }
    }

    finish_slot_progress(state, slot);

    // 在线源：该格关闭即收尾它的下载子进程（硬约束 C5 的「不留孤儿进程」）
    if let Some(stream) = slot_stream(state, slot) {
        state.downloads.stop(&stream);
    }

    if let Ok(mut svc) = state.playback.lock() {
        svc.close_screen(slot);
    }
    state.factory.forget_screen(slot);
    if drop_host {
        if let Ok(mut hosts) = state.hosts.lock() {
            hosts.screens.remove(&slot);
        }
    }
    if let Ok(mut screens) = state.screens.lock() {
        screens.remove(&slot);
    }
}

/// 关闭全部窗口并收尾实时字幕（主线程调用：同步销毁宿主窗口）。
pub(crate) fn close_all_screens(state: &AppState) {
    close_all_screens_inner(state, true);
}

/// 在后台线程关闭全部播放实例与下载，**不销毁** Win32 `HostWindow`（留给主线程安全 `DestroyWindow`）。
fn close_all_screens_inner(state: &AppState, drop_hosts: bool) {
    if let Ok(mut runtime) = state.subtitles.lock() {
        // 主上下文与全部并发格上下文一并收尾
        runtime.close_all(state.store.as_ref());
    }
    for slot in open_slots(state) {
        close_slot_inner(state, slot, drop_hosts);
    }
    // 兜底：任何未登记到屏位的下载（例如中途失败重开）也一并收尾
    state.downloads.stop_all();
}

/// 在线格（边下边播）的心跳收尾：让「播放内核位置」跟上「文件下载前沿」。
///
/// 需要纠正的两种情形：
/// 1. **装载失败**：文件还没长出来时 `loadfile` 会失败，mpv 停在空闲态。此时按
///    节流补发一次装载，让下载一开始就接上（用户点播放时文件通常只有几 KB）。
/// 2. **下载前沿 EOF**：mpv 读到「已经下载到的位置」就报 EOF，语义上不是看完。
///    只有文件确实又长大了（字节数增加）才补一次续看，避免同一段结尾被反复重播。
///
/// 下载失败时：文件已有内容就继续放已下载的部分；文件是空的才报故障卡。
pub(crate) fn nudge_online_slot(state: &AppState, slot: u32, stream: &Path, core: &Arc<MpvPlayerCore>) {
    let size = std::fs::metadata(stream).map(|meta| meta.len()).unwrap_or(0);
    match state.downloads.state(stream) {
        DownloadState::Running => {
            set_slot_fault(state, slot, None);
            // 长时间一个字节都没拿到：网络或代理不可用。画面是原生窗口，
            // 不明确报错的话用户只会看到永久黑屏，以为程序坏了。
            if size == 0 {
                let waited = state
                    .screens
                    .lock()
                    .ok()
                    .and_then(|map| map.get(&slot).map(|entry| entry.opened_at.elapsed()))
                    .unwrap_or_default();
                if waited >= std::time::Duration::from_secs(20) {
                    set_slot_fault(
                        state,
                        slot,
                        Some("无法获取视频流：网络或代理不可用，请开启代理后重试".to_string()),
                    );
                    return;
                }
            }
            if core.at_end() {
                let grew = state
                    .screens
                    .lock()
                    .ok()
                    .and_then(|map| map.get(&slot).map(|entry| size > entry.stream_bytes))
                    .unwrap_or(false);
                if grew {
                    mark_slot_stream_bytes(state, slot, size);
                    let back = core
                        .position_ms()
                        .unwrap_or(0)
                        .saturating_sub(500)
                        .max(0);
                    if let Ok(svc) = state.playback.lock() {
                        svc.screen_command(slot, PlayerCmd::Seek { position_ms: back });
                        svc.screen_command(slot, PlayerCmd::Play);
                    }
                }
                return;
            }
            // 空闲（未装载成功）：节流重发 loadfile
            if core.position_ms().is_none() && core.duration_ms().is_none() {
                let due = state
                    .screens
                    .lock()
                    .ok()
                    .and_then(|map| map.get(&slot).and_then(|entry| entry.stream_retry_at))
                    .map(|at| at.elapsed() >= std::time::Duration::from_millis(1500))
                    .unwrap_or(true);
                if due {
                    mark_slot_stream_retry(state, slot);
                    let ref_ = PlayableRef {
                        location: stream.to_string_lossy().into_owned(),
                        headers: Vec::new(),
                    };
                    let _ = core.load(ref_, None);
                }
            }
        }
        DownloadState::Failed(message) => {
            if size == 0 {
                set_slot_fault(state, slot, Some(message));
            }
        }
        DownloadState::Finished | DownloadState::Unknown => {}
    }
}

/// 记下本次重试装载的时间（心跳节流用）。
pub(crate) fn mark_slot_stream_retry(state: &AppState, slot: u32) {
    if let Ok(mut screens) = state.screens.lock() {
        if let Some(entry) = screens.get_mut(&slot) {
            entry.stream_retry_at = Some(std::time::Instant::now());
        }
    }
}

/// 记下「下载前沿 EOF」时观察到的文件字节数。
pub(crate) fn mark_slot_stream_bytes(state: &AppState, slot: u32, bytes: u64) {
    if let Ok(mut screens) = state.screens.lock() {
        if let Some(entry) = screens.get_mut(&slot) {
            entry.stream_bytes = bytes;
        }
    }
}

/// 该格是否应被视为「已播完」。
///
/// 在线源在下载仍在进行时，mpv 报的 EOF 只是「读到了已下载的位置」，不是看完，
/// 因此不能据此收起播放页。
pub(crate) fn slot_ended(state: &AppState, slot: u32, core: &Arc<MpvPlayerCore>) -> bool {
    if !core.at_end() {
        return false;
    }
    match slot_stream(state, slot) {
        Some(stream) => state.downloads.state(&stream) != DownloadState::Running,
        None => true,
    }
}

/// 本地文件装载超时判定：画面窗口已经亮出，但 mpv 迟迟读不到时长 / 播放位置。
///
/// 常见于「下载中断的不完整文件」与「网络盘路径不可读」：mpv 不会报错，只是永远
/// 没有画面，用户看到的就是一片黑。这里给出可读的故障提示，避免无从判断。
/// 在线流（`stream`）不适用：下载中读不到时长是常态。
pub(crate) fn check_slot_load_timeout(state: &AppState, slot: u32, core: &Arc<MpvPlayerCore>) {
    let Some((elapsed, has_stream, has_fault, is_bt_stream)) = state.screens.lock().ok().and_then(|map| {
        map.get(&slot).map(|entry| {
            (
                entry.opened_at.elapsed(),
                entry.stream.is_some(),
                entry.fault.is_some(),
                entry.item_id.as_str().starts_with("bt-stream-"),
            )
        })
    }) else {
        return;
    };
    let timeout = if is_bt_stream {
        std::time::Duration::from_secs(45)
    } else {
        std::time::Duration::from_secs(12)
    };
    if has_stream || has_fault || elapsed < timeout {
        return;
    }
    if core.duration_ms().is_some() || core.position_ms().is_some() {
        return;
    }
    diag(&format!("[播放] 第 {slot} 格装载超时（读不到时长与播放位置）"));
    let msg = if is_bt_stream {
        "边下边播缓冲超时：当前 BT 节点速度较慢，建议在下载中心稍作缓冲后再试".to_string()
    } else {
        "无法打开该视频：文件可能不完整（下载中断）或所在路径不可访问".to_string()
    };
    set_slot_fault(state, slot, Some(msg));
}

/// 心跳轮询：按格拉取事件（故障 / 缓冲互不影响），并把每格进度按条目维度落库。
pub(crate) fn poll_screens(state: &AppState) {
    for slot in open_slots(state) {
        let Some(core) = state.factory.screen(slot) else {
            continue;
        };
        let events = core.events();
        while let Some(event) = events.try_next() {
            match event {
                PlayerEvent::DecodeError { message } => {
                    // 在线源装载失败是预期中的（文件尚未长出来）：由 nudge 补发装载，
                    // 不要立刻判故障，否则用户刚点播放就看到一惊一乍的错误卡
                    if slot_stream(state, slot).is_none() {
                        diag(&format!("[播放] 第 {slot} 格解码失败：{message}"));
                        set_slot_fault(state, slot, Some(message));
                    }
                }
                PlayerEvent::Buffering { active } => {
                    set_slot_buffering(state, slot, active);
                }
                _ => {}
            }
        }

        // 在线源（边下边播）：让播放位置跟上下载前沿
        if let Some(stream) = slot_stream(state, slot) {
            nudge_online_slot(state, slot, &stream, &core);
        }
        // 本地文件迟迟读不出媒体信息：给出明确原因，而不是一直黑屏
        check_slot_load_timeout(state, slot, &core);

        if let Some(item_id) = slot_item(state, slot) {
            let position = core.position_ms().unwrap_or(0);
            let duration = core.duration_ms();
            let _ = ProgressService::report(state.store.as_ref(), &item_id, position, duration);
        }
    }
}

/// 组装多屏整体状态视图。
pub(crate) fn multi_view(state: &AppState) -> MultiScreenView {
    let (open, speaker, layout, limit, multi, concurrent) = match state.playback.lock() {
        Ok(svc) => (
            svc.screens(),
            svc.speaker(),
            svc.layout(),
            svc.quota().limit(),
            svc.multi_screen_active(),
            svc.concurrent_audio(),
        ),
        Err(_) => (
            Vec::new(),
            None,
            Layout::default(),
            DecodeQuota::DEFAULT_LIMIT,
            false,
            false,
        ),
    };

    let entries: std::collections::BTreeMap<u32, ScreenSlot> = state
        .screens
        .lock()
        .map(|map| map.iter().map(|(k, v)| (*k, v.clone())).collect())
        .unwrap_or_default();

    let mut slots = Vec::with_capacity(open.len());
    for slot in open {
        let Some(entry) = entries.get(&slot) else {
            continue;
        };
        let (playing, position_ms, duration_ms, ended) = match state.factory.screen(slot) {
            Some(core) => (
                true,
                core.position_ms().unwrap_or(0),
                core.duration_ms(),
                slot_ended(state, slot, &core),
            ),
            None => (false, 0, None, false),
        };
        slots.push(MultiSlotView {
            slot,
            item_id: entry.item_id.as_str().to_string(),
            title: entry.title.clone(),
            playing,
            position_ms,
            duration_ms,
            ended,
            speaker: speaker == Some(slot),
            buffering: entry.buffering,
            fault: entry.fault.clone(),
        });
    }

    MultiScreenView {
        slots,
        speaker,
        layout: layout.tag().to_string(),
        layout_label: layout.label().to_string(),
        limit,
        concurrent_audio: concurrent,
        multi_screen: multi,
        preview_available: preview_allowed(multi),
    }
}

// ---------------------------------------------------------------------------
// 播放（FR-04）：单路播放 = 只有 0 号屏位
// ---------------------------------------------------------------------------

/// 在某屏位亮出画面宿主并把它交给工厂作为渲染目标（`wid` 来源）。
///
/// `fill` 为真时画面铺满主窗口、底部留出控制条（单路播放）；否则按给定矩形摆放（多屏每格）。
pub(crate) fn place_screen_host(state: &AppState, slot: u32, fill: bool, rect: Option<(i32, i32, i32, i32)>) -> std::result::Result<(), String> {
    let mut hosts = state.hosts.lock().map_err(|_| "宿主窗口锁不可用".to_string())?;
    if !hosts.screens.contains_key(&slot) {
        let title = if slot == 0 && !fill {
            format!("CinemaMulti{slot}")
        } else if slot == 0 {
            "CinemaPlay".to_string()
        } else {
            format!("CinemaMulti{slot}")
        };
        let host = HostWindow::create(state.parent, &title).map_err(|e| e.reason().to_string())?;
        // 画面盖住页面，点击只能在原生窗口里截获后转发：单路由前端切换暂停，多屏由前端聚焦该格
        let app = state.app.clone();
        if slot == 0 && fill {
            // 方向键在原生画面窗口里截获后转发给页面：画面压住页面时焦点可能在它身上，
            // 不转发的话按键会被原生窗口吞掉（现场表现为上/下键变成快进快退）。
            let app_key = state.app.clone();
            host.set_on_key(move |vk| {
                let _ = app_key.emit("player-key", vk);
            });
            host.set_on_click(move || {
                // 点击画面后把键盘焦点还给页面，后续按键全部走前端那套处理
                if let Some(window) = app.get_webview_window("main") {
                    let _ = window.set_focus();
                }
                let _ = app.emit("player-click", ());
            });
            // 控制条自动隐藏后，指针落在原生画面上也要能唤醒：移动事件在 Rust 侧节流转发。
            // 画面窗口在指针下方被撑开时系统会补发「位置没变」的 WM_MOUSEMOVE，
            // 这类事件必须丢弃，否则控制条刚收起就被自己撑开的画面叫回来（画面会来回闪）。
            let app_move = state.app.clone();
            let last_move = std::sync::Arc::new(std::sync::Mutex::new((
                None::<(i32, i32)>,
                std::time::Instant::now() - std::time::Duration::from_millis(500),
            )));
            host.set_on_move(move |x, y| {
                let now = std::time::Instant::now();
                if let Ok(mut slot) = last_move.lock() {
                    let (last_pos, last_at) = &mut *slot;
                    if *last_pos == Some((x, y)) {
                        return;
                    }
                    *last_pos = Some((x, y));
                    if now.duration_since(*last_at) < std::time::Duration::from_millis(120) {
                        return;
                    }
                    *last_at = now;
                }
                let _ = app_move.emit("player-move", ());
            });
        } else {
            host.set_on_click(move || {
                let _ = app.emit("multi-click", slot);
            });
        }
        hosts.screens.insert(slot, host);
    }
    if let Some(host) = hosts.screens.get(&slot) {
        match rect {
            Some((x, y, w, h)) => host.place(x, y, w, h),
            None => host.fill_parent(state.parent, 0),
        }
        state.factory.set_target(Some(host.wid()));
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn open_player(
    app: AppHandle,
    item_id: String,
    start_ms: Option<i64>,
) -> std::result::Result<PlaybackStatusView, String> {
    println!("[播放] open_player {item_id}");
    // 准备阶段会把在线源的播放地址解析出来（要联网），放到阻塞线程池执行：
    // Tauri 的同步命令跑在主线程上，断网时这一步会把整窗卡到超时。
    let prepared = {
        let app = app.clone();
        tauri::async_runtime::spawn_blocking(move || {
            let state = app.state::<AppState>();
            prepare_open_player(&state, &item_id)
        })
        .await
        .map_err(|e| e.to_string())??
    };

    // 窗口与播放器必须回到主线程操作：mpv 的画面宿主窗口是 Win32 窗口，
    // 跨线程创建后主线程的 SetWindowPos 等同步消息会一直等不到处理而卡死。
    // 使用 tokio::sync::oneshot 避免阻塞异步运行时工作线程。
    let (tx, rx) = tokio::sync::oneshot::channel();
    let main_app = app.clone();
    app.run_on_main_thread(move || {
        let state = main_app.state::<AppState>();
        let _ = tx.send(finish_open_player(&state, prepared, start_ms));
    })
    .map_err(|e| e.to_string())?;
    rx.await.map_err(|_| "主线程不可用".to_string())?
}

/// `open_player` 的联网准备：解析播放引用、探测流事实。
///
/// 可能在离线环境中长时间阻塞（在线源实时解析 / 远程流探测），
/// 因此调用方必须保证它不在主线程上执行。
pub(crate) struct OpenPrepared {
    pub(crate) item: MediaItem,
    pub(crate) ref_: PlayableRef,
    pub(crate) facts: Option<StreamFacts>,
    pub(crate) stream: Option<PathBuf>,
}

pub(crate) fn prepare_open_player(
    state: &AppState,
    item_id: &str,
) -> std::result::Result<OpenPrepared, String> {
    let (item, src) = load_item(state, item_id)?;
    // WebDAV / 云盘 / Emby / Jellyfin 挂载源：自动携带加密凭证流式直出给 libmpv，零落盘秒开
    if src.kind == SourceKind::CloudDrive {
        let url = item
            .url
            .clone()
            .filter(|u| !u.trim().is_empty())
            .ok_or_else(|| "云盘条目缺少远程地址".to_string())?;
        let (emby_token, cfg) = {
            let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
            (
                crate::commands::ecosystem::load_media_server_token(&db, &src),
                crate::commands::ecosystem::load_webdav_config(&db, &src),
            )
        };
        let ref_ = if emby_token.is_some() {
            cinema_adapters::media_server::playable_ref_for_media_server(&url, emby_token.as_deref())
        } else {
            cinema_adapters::webdav::playable_ref_for_webdav(&url, Some(&cfg))
        };
        return Ok(OpenPrepared {
            item,
            ref_,
            facts: None,
            stream: None,
        });
    }
    let provider = provider_for(&src, state.prober.as_ref(), &state.downloads)
        .map_err(|e| e.reason().to_string())?;
    // 已下载完成的在线条目直接播本地成品，避免每次点开都重新边下边播
    let local_ref = downloaded_play_ref(state.store.as_ref(), &item, &src);
    let has_prober = state.prober.is_some();
    diag(&format!(
        "[播放] {item_id} 本地成品={}",
        local_ref
            .as_ref()
            .map(|r| r.location.clone())
            .unwrap_or_else(|| "无（走在线解析）".to_string())
    ));

    // `provider.open` / `probe` 都可能联网，断网时没有超时会一直挂着：
    // 交给独立线程解析并在 25 秒后放弃，让界面拿到明确错误并退回库页。
    let (tx, rx) = std::sync::mpsc::channel();
    let open_item = item.clone();
    let should_probe = has_prober && item.duration_ms.is_none();
    std::thread::spawn(move || {
        let ref_ = match local_ref {
            Some(local) => local,
            None => match provider.open(&open_item) {
                Ok(r) => r,
                Err(e) => {
                    let _ = tx.send(std::result::Result::<_, String>::Err(
                        e.reason().to_string(),
                    ));
                    return;
                }
            },
        };
        // 已有时长的本地/已下载条目跳过全局串行 MpvProber 二次打开，直接秒开主播放器；
        // 探测失败一律当「无内嵌字幕」处理，绝不让打开播放失败。
        let facts = if should_probe {
            provider.probe(&ref_).ok()
        } else {
            None
        };
        let _ = tx.send(Ok((ref_, facts)));
    });
    let (ref_, facts) = match rx.recv_timeout(std::time::Duration::from_secs(25)) {
        Ok(Ok(v)) => v,
        Ok(Err(e)) => return Err(e),
        Err(_) => {
            return Err(
                "解析播放地址超时：网络不可用或代理未开启，请检查网络后重试".to_string(),
            )
        }
    };
    // 在线源（边下边播）的本地缓存文件：心跳要按它查下载状态（放完 / 还在下载）
    let stream = online_stream_path(&src, &ref_);
    Ok(OpenPrepared {
        item,
        ref_,
        facts,
        stream,
    })
}

/// `open_player` 的窗口与播放器部分：必须在主线程上执行。
pub(crate) fn finish_open_player(
    state: &AppState,
    prepared: OpenPrepared,
    start_ms: Option<i64>,
) -> std::result::Result<PlaybackStatusView, String> {
    // 单路播放只允许 0 号屏位：先退出多屏，避免重复占用
    close_all_screens(state);

    // 先亮出画面宿主，再创建实例：mpv 需要拿到 `wid`
    // 新开播放一律回到「仅留控制条」的布局，避免沿用上一场字幕面板让出的空间
    state.player_extra_reserve.store(0, Ordering::Relaxed);
    place_screen_host(state, 0, true, None)?;

    let start_at = start_ms.map(|ms| Progress {
        position_ms: ms,
        duration_ms: prepared.item.duration_ms,
    });

    let opened = {
        let mut svc = state
            .playback
            .lock()
            .map_err(|_| "播放服务锁不可用".to_string())?;
        svc.open_screen(0, prepared.ref_, start_at)
    };

    if let Err(err) = opened {
        diag(&format!("[播放] 打开屏位 0 失败：{}", err.reason()));
        state.factory.set_target(None);
        state.factory.forget_screen(0);
        if let Ok(hosts) = state.hosts.lock() {
            if let Some(host) = hosts.screens.get(&0) {
                host.hide();
            }
        }
        return Err(err.reason().to_string());
    }

    // 打开成功才登记屏位状态（探测失败时 facts 为空，视为无内嵌字幕）
    // 按目录自动应用记忆的首选音轨/字幕语言标签（Frame Player 风格）
    if let Some(pref_key) = folder_pref_key_for_item(&prepared.item) {
        let saved = state
            .db
            .lock()
            .ok()
            .and_then(|db| SettingRepo::get(db.conn(), &pref_key).ok().flatten());
        if let Some(val) = saved {
            let mut parts = val.splitn(2, '|');
            let alang = parts.next().filter(|s| !s.is_empty());
            let slang = parts.next().filter(|s| !s.is_empty());
            if let Some(core) = state.factory.screen(0) {
                core.apply_preferred_langs(alang, slang);
            }
        }
    }

    if let Ok(mut screens) = state.screens.lock() {
        screens.insert(
            0,
            ScreenSlot {
                item_id: prepared.item.id.clone(),
                title: prepared.item.title.clone(),
                facts: prepared.facts,
                fault: None,
                buffering: false,
                stream: prepared.stream,
                stream_retry_at: None,
                stream_bytes: 0,
                opened_at: std::time::Instant::now(),
            },
        );
    }

    Ok(PlaybackStatusView {
        playing: true,
        ended: false,
        position_ms: start_at.map(|p| p.position_ms).unwrap_or(0),
        duration_ms: prepared.item.duration_ms,
        buffering: false,
        fault: None,
    })
}

/// 在线源的本地缓存文件路径（本地源为 `None`）。
///
/// 判定依据是**源类型 + 引用是本地文件**：在线源的 `open` 恒返回本地缓存路径，
/// 本地源的引用也是路径，但源类型不是 `OnlineSite`，不会误判。
pub(crate) fn online_stream_path(src: &MediaSource, ref_: &PlayableRef) -> Option<PathBuf> {
    if src.kind != SourceKind::OnlineSite {
        return None;
    }
    let path = PathBuf::from(&ref_.location);
    // 仅当缓存目录下的文件才登记（例如 stream 尚未落盘时就是「下载中」的状态）
    match streams_dir() {
        Ok(dir) => path.starts_with(&dir).then_some(path),
        Err(_) => None,
    }
}

/// 心跳单飞标记：上一次心跳还在等 mpv（例如在线源卡在网络读取）时直接跳过这一拍，
/// 避免阻塞线程越堆越多。
pub(crate) static TICK_BUSY: AtomicBool = AtomicBool::new(false);

/// 播放页心跳：返回当前屏位进度，并顺带按 L2 门槛落库**所有**屏位的进度。
///
/// 心跳会读 mpv 属性（`time-pos` / `duration`），而 mpv 在网络停滞时这类读取会阻塞。
/// Tauri 的同步命令跑在主线程上，因此这里必须异步 + 阻塞线程池，否则整窗会「假死」。
#[tauri::command]
pub(crate) async fn tick(app: AppHandle) -> std::result::Result<PlaybackStatusView, String> {
    if TICK_BUSY.swap(true, Ordering::AcqRel) {
        return Ok(PlaybackStatusView {
            playing: false,
            ended: false,
            position_ms: 0,
            duration_ms: None,
            buffering: false,
            fault: None,
        });
    }
    let result = tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        tick_inner(&state)
    })
    .await;
    TICK_BUSY.store(false, Ordering::Release);
    result.map_err(|e| e.to_string())?
}

pub(crate) fn tick_inner(state: &AppState) -> std::result::Result<PlaybackStatusView, String> {
    poll_screens(state);

    let mut status = PlaybackStatusView {
        playing: false,
        ended: false,
        position_ms: 0,
        duration_ms: None,
        buffering: false,
        fault: None,
    };

    if let Some(slot) = current_slot(state) {
        if let Some(core) = state.factory.screen(slot) {
            status.playing = true;
            status.ended = slot_ended(state, slot, &core);
            status.position_ms = core.position_ms().unwrap_or(0);
            status.duration_ms = core.duration_ms();
            // 在线源：装载成功前提示「正在准备」；下载失败时把原因交给界面弹一次
            status.buffering = status.duration_ms.is_none()
                && state
                    .screens
                    .lock()
                    .ok()
                    .and_then(|map| map.get(&slot).map(|entry| entry.stream.is_some()))
                    .unwrap_or(false);
            status.fault = state
                .screens
                .lock()
                .ok()
                .and_then(|map| map.get(&slot).and_then(|entry| entry.fault.clone()));
        }
    }

    Ok(status)
}

#[tauri::command]
pub(crate) fn set_paused(state: State<'_, AppState>, paused: bool) {
    if let Some(slot) = current_slot(&state) {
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
        // 与实时字幕会话联动：暂停挂起识别并保留末句，恢复则继续；忽略其错误
        if let Ok(mut runtime) = state.subtitles.lock() {
            let ctx = runtime.main();
            let _ = if paused {
                ctx.service.on_pause()
            } else {
                ctx.service.on_resume()
            };
        }
    }
}

#[tauri::command]
pub(crate) fn seek(state: State<'_, AppState>, position_ms: i64) {
    println!("[播放] seek -> {position_ms} ms");
    if let Some(slot) = current_slot(&state) {
        // 在线源（边下边播）的缓存文件还在增长：mpv 在装载时就把当时的文件大小
        // 记死了，往后 seek 会被判为「超出文件末尾」而静默失败——表现就是快进
        // 没反应。这里改成「按目标位置重新装载文件」，让 demuxer 按**当前**大小
        // 重新解析；下载已完成时普通 seek 即可，不必重载。
        let streaming = slot_stream(&state, slot)
            .filter(|path| state.downloads.state(path) == DownloadState::Running);
        match (streaming, state.factory.screen(slot)) {
            (Some(path), Some(core)) => {
                let ref_ = PlayableRef::local(path.to_string_lossy().into_owned());
                let duration_ms = core.duration_ms();
                let _ = core.load(
                    ref_,
                    Some(Progress {
                        position_ms,
                        duration_ms,
                    }),
                );
            }
            _ => {
                if let Ok(svc) = state.playback.lock() {
                    svc.screen_command(slot, PlayerCmd::Seek { position_ms });
                }
            }
        }
        // 跳转后清空实时字幕缓冲、重置句界、丢弃旧句；忽略其错误
        if let Ok(mut runtime) = state.subtitles.lock() {
            let _ = runtime.main().service.on_seek(position_ms);
        }
    }
}

/// 设置音量（0–100），返回真正生效的音量。
#[tauri::command]
pub(crate) fn set_volume(state: State<'_, AppState>, volume: f64, show_osd: Option<bool>) -> Option<f64> {
    let volume = volume.clamp(0.0, 100.0);
    println!("[播放] set_volume -> {volume}");
    if let Some(slot) = current_slot(&state) {
        if let Ok(svc) = state.playback.lock() {
            svc.screen_command(slot, PlayerCmd::SetVolume(volume));
        }
    }
    // 预览实例也同步：详情页里播预告片时上下键同样要能调音量
    if let Some(core) = state.factory.preview() {
        core.command(PlayerCmd::SetVolume(volume));
    }
    // 拖动音量条时不要每动一下都弹 OSD；键盘调节仍显示。
    if show_osd.unwrap_or(true) {
        let osd = volume_osd_text(volume);
        if let Some(slot) = current_slot(&state) {
            if let Some(core) = state.factory.screen(slot) {
                core.show_osd(&osd, 1200);
            }
        }
        if let Some(core) = state.factory.preview() {
            core.show_osd(&osd, 1200);
        }
    }
    Some(volume)
}

/// 音量提示文案：10 格进度条便于一眼看出大小，纯 ASCII 避免字体缺字形。
pub(crate) fn volume_osd_text(volume: f64) -> String {
    let pct = volume.round().clamp(0.0, 100.0) as usize;
    let filled = pct / 10;
    format!("音量 {pct}%  [{}{}]", "#".repeat(filled), "-".repeat(10 - filled))
}

/// 读取当前音量（0–100）。播放内核读不到时返回 `None`，界面沿用本地记忆值。
#[tauri::command]
pub(crate) fn player_volume(state: State<'_, AppState>) -> Option<f64> {
    if let Some(slot) = current_slot(&state) {
        if let Some(core) = state.factory.screen(slot) {
            if let Some(volume) = core.volume() {
                return Some(volume);
            }
        }
    }
    state.factory.preview().and_then(|core| core.volume())
}

/// 设置播放倍速（0.5–8 倍），返回真正生效的倍率。
///
/// 主画面与倍速悬浮层共用：悬浮层改变倍率后广播 `rate-changed`，主界面据此更新按钮与记忆。
#[tauri::command]
pub(crate) fn set_rate(app: AppHandle, state: State<'_, AppState>, rate: f64) -> Option<f64> {
    let rate = if rate.is_finite() {
        rate.clamp(MIN_RATE, MAX_RATE)
    } else {
        1.0
    };
    println!("[播放] set_rate -> {rate}");
    if let Ok(mut current) = state.playback_rate.lock() {
        *current = rate;
    }
    if let Some(slot) = current_slot(&state) {
        if let Ok(svc) = state.playback.lock() {
            svc.screen_command(slot, PlayerCmd::SetRate(rate));
        }
    }
    let _ = app.emit("rate-changed", rate);
    Some(rate)
}

/// 倍速边界：低于 0.5 倍声音发闷，高于 8 倍解码跟不上，界面同样按这个范围限位。
pub(crate) const MIN_RATE: f64 = 0.5;
pub(crate) const MAX_RATE: f64 = 8.0;

/// 倍速悬浮层的窗口标签与逻辑尺寸（物理像素按主窗口缩放换算）。
pub(crate) const RATE_OVERLAY_LABEL: &str = "rate-overlay";
pub(crate) const RATE_OVERLAY_W: f64 = 344.0;
pub(crate) const RATE_OVERLAY_H: f64 = 236.0;

/// 打开「倍速」悬浮层。
///
/// 画面是主窗口里的原生 mpv 子窗口，恒压在网页层之上；把面板做成**独立的透明窗口**
/// 后它才能浮在画面上，且不需要再把画面收小（不出现黑边与画面变形）。
#[tauri::command]
pub(crate) fn open_rate_overlay(app: AppHandle, state: State<'_, AppState>) -> std::result::Result<(), String> {
    // 窗口在启动时已经预创建（见 `precreate_overlays`），这里只做摆放与显示。
    let win = app
        .get_webview_window(RATE_OVERLAY_LABEL)
        .ok_or_else(|| {
            diag("倍速层窗口不存在（应在启动时预创建）");
            "倍速面板未就绪".to_string()
        })?;
    place_rate_overlay(&app, &win).map_err(|e| e.to_string())?;
    win.show().map_err(|e| e.to_string())?;
    let rate = state.playback_rate.lock().map(|r| *r).unwrap_or(1.0);
    let _ = app.emit_to("main", "rate-overlay-visible", true);
    let _ = win.emit("rate-overlay-show", rate);
    Ok(())
}

/// 收起倍速悬浮层（窗口保留，下次打开免去重建开销）。
#[tauri::command]
pub(crate) fn close_rate_overlay(app: AppHandle) {
    if let Some(win) = app.get_webview_window(RATE_OVERLAY_LABEL) {
        let _ = win.hide();
    }
    let _ = app.emit_to("main", "rate-overlay-visible", false);
}

/// 悬浮层首次加载时取当前倍率（页面加载先于事件到达，不能只靠事件）。
#[tauri::command]
pub(crate) fn rate_overlay_state(state: State<'_, AppState>) -> f64 {
    state.playback_rate.lock().map(|r| *r).unwrap_or(1.0)
}

/// 把悬浮层贴到控制条右上方：客户区右下角、避开控制条。
pub(crate) fn place_rate_overlay(app: &AppHandle, win: &tauri::WebviewWindow) -> tauri::Result<()> {
    let Some(main) = app.get_webview_window("main") else {
        return Ok(());
    };
    let scale = main.scale_factor()?;
    let size = main.inner_size()?;
    let pos = main.inner_position()?;
    let width = (RATE_OVERLAY_W * scale).round() as u32;
    let height = (RATE_OVERLAY_H * scale).round() as u32;
    let margin = (12.0 * scale).round() as i32;
    let bar = (CONTROL_BAR_PX as f64 * scale).round() as i32;
    win.set_size(tauri::PhysicalSize::new(width, height))?;
    let x = pos.x + size.width as i32 - width as i32 - margin;
    let y = pos.y + size.height as i32 - bar - height as i32 - margin;
    win.set_position(tauri::PhysicalPosition::new(x, y))?;
    Ok(())
}

/// 设置 / 字幕悬浮层。和倍速面板一样是预创建的透明窗口，浮在画面上，不把画面挤出黑边。
pub(crate) const FLOAT_PANEL_LABEL: &str = "float-panel";

pub(crate) struct FloatPanelSize {
    pub(crate) width: f64,
    pub(crate) height: f64,
}

pub(crate) static FLOAT_PANEL_SIZE: Mutex<FloatPanelSize> = Mutex::new(FloatPanelSize {
    width: 360.0,
    height: 280.0,
});

pub(crate) fn default_float_size(kind: &str) -> FloatPanelSize {
    match kind {
        "settings" => FloatPanelSize { width: 368.0, height: 360.0 },
        "more" => FloatPanelSize { width: 220.0, height: 148.0 },
        "subtitle" => FloatPanelSize { width: 392.0, height: 300.0 },
        "picture" => FloatPanelSize { width: 410.0, height: 440.0 },
        "privacy" | "failure" => FloatPanelSize { width: 440.0, height: 320.0 },
        "external" => FloatPanelSize { width: 420.0, height: 220.0 },
        _ => FloatPanelSize { width: 360.0, height: 280.0 },
    }
}

/// 把设置 / 字幕面板贴到控制条右上方。尺寸是 CSS 像素，按主窗口缩放换成物理像素。
pub(crate) fn place_float_panel_at(app: &AppHandle, win: &tauri::WebviewWindow, width_css: f64, height_css: f64) -> tauri::Result<()> {
    let Some(main) = app.get_webview_window("main") else {
        return Ok(());
    };
    let scale = main.scale_factor()?;
    let size = main.inner_size()?;
    let pos = main.inner_position()?;
    let margin = (12.0 * scale).round() as i32;
    let bar = (CONTROL_BAR_PX as f64 * scale).round() as i32;
    let width = (width_css.max(200.0) * scale).round() as u32;
    let mut height = (height_css.max(80.0) * scale).round() as u32;
    // 面板再高也不能顶出主窗口：高出的部分留在窗口内，由页面自己滚动
    let max_h = size.height.saturating_sub(bar.max(0) as u32 + (margin.max(0) as u32) * 2).max(80);
    if height > max_h {
        height = max_h;
    }
    win.set_size(tauri::PhysicalSize::new(width, height))?;
    let x = pos.x + size.width as i32 - width as i32 - margin;
    let mut y = pos.y + size.height as i32 - bar - height as i32 - margin;
    if y < pos.y + margin {
        y = pos.y + margin;
    }
    win.set_position(tauri::PhysicalPosition::new(x, y))?;
    Ok(())
}

/// 打开设置或字幕悬浮层。窗口在启动时已经建好，这里只摆放并显示。
#[tauri::command]
pub(crate) fn open_float_panel(app: AppHandle, kind: String) -> std::result::Result<(), String> {
    let win = app.get_webview_window(FLOAT_PANEL_LABEL).ok_or_else(|| {
        diag("播放面板窗口不存在（应在启动时预创建）");
        "播放面板未就绪".to_string()
    })?;
    let size = default_float_size(&kind);
    if let Ok(mut slot) = FLOAT_PANEL_SIZE.lock() {
        *slot = FloatPanelSize { width: size.width, height: size.height };
    }
    place_float_panel_at(&app, &win, size.width, size.height).map_err(|e| e.to_string())?;
    win.show().map_err(|e| e.to_string())?;
    // 这个面板里有输入框，需要能拿到焦点；倍速层只有按钮，才设成不抢焦点
    let _ = win.set_focus();
    let _ = app.emit_to("main", "float-panel-visible", true);
    Ok(())
}

/// 按页面量到的内容高度重贴面板，避免窗口比内容高一截或把列表切掉。
#[tauri::command]
pub(crate) fn place_float_panel(app: AppHandle, width: f64, height: f64) -> std::result::Result<(), String> {
    let win = app.get_webview_window(FLOAT_PANEL_LABEL).ok_or_else(|| "播放面板未就绪".to_string())?;
    let width = if width.is_finite() { width } else { 360.0 };
    let height = if height.is_finite() { height } else { 280.0 };
    if let Ok(mut slot) = FLOAT_PANEL_SIZE.lock() {
        slot.width = width;
        slot.height = height;
    }
    place_float_panel_at(&app, &win, width, height).map_err(|e| e.to_string())
}

/// 收起设置 / 字幕悬浮层，并把键盘焦点还给主窗口（方向键继续控制播放）。
#[tauri::command]
pub(crate) fn close_float_panel(app: AppHandle) {
    if let Some(win) = app.get_webview_window(FLOAT_PANEL_LABEL) {
        let _ = win.hide();
    }
    if let Some(main) = app.get_webview_window("main") {
        let _ = main.set_focus();
    }
    let _ = app.emit_to("main", "float-panel-visible", false);
}

/// 播放控制条悬浮层的窗口标签（逻辑高度与主页面共用 `CONTROL_BAR_PX`）。
pub(crate) const PLAYER_BAR_LABEL: &str = "player-bar-overlay";

/// 诊断日志：GUI 进程没有控制台，把关键失败写进数据目录下的 `app.log`，
/// 便于复现问题时定位（不要用它记录高频信息）。
pub(crate) fn diag(msg: &str) {
    use std::io::Write;
    let dir = default_data_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("app.log"))
    {
        let _ = writeln!(f, "[{}] {msg}", now_ms());
    }
}

/// 打开播放控制条悬浮层。
///
/// 与倍速面板同一套做法：控制条做成**独立透明窗口**浮在原生 mpv 画面之上，
/// 画面就能铺满整个客户区，不再为了给控制条腾位置而被压小。
#[tauri::command]
pub(crate) fn open_player_bar(app: AppHandle) -> std::result::Result<(), String> {
    // 窗口在启动时已经预创建（见 `precreate_overlays`），这里只做摆放与显示。
    let win = app.get_webview_window(PLAYER_BAR_LABEL).ok_or_else(|| {
        diag("控制条窗口不存在（应在启动时预创建）");
        "控制条窗口未就绪".to_string()
    })?;
    // 摆放失败不该连带控制条一起不显示：先记日志，仍然 show，最差也只是位置不对
    if let Err(e) = place_player_bar(&app, &win) {
        diag(&format!("控制条摆放失败: {e}"));
    }
    win.show().map_err(|e| {
        diag(&format!("控制条显示失败: {e}"));
        e.to_string()
    })?;
    Ok(())
}

/// 预创建两块悬浮层（控制条 / 倍速面板），必须在事件循环启动前完成。
///
/// 关键原因：`WebviewWindowBuilder::build()` 要等 WebView2 的创建回调，而回调只能由
/// 创建它的**同一条线程**的消息循环派发。在命令里现建时，那条线程正卡在 `build()`
/// 里等待，于是永远等不到回调 —— 主线程就此堵死：界面转黑、控制条不出现、之后的
/// 命令（如 `open_player`）全部排队不执行，表现就是「假死 / 黑屏且没有任何提示」。
pub(crate) fn precreate_overlays(app: &AppHandle) {
    for (label, url, width, height, no_activate) in [
        (PLAYER_BAR_LABEL, "playerbar.html", 800.0_f64, CONTROL_BAR_PX as f64, true),
        (RATE_OVERLAY_LABEL, "overlay.html", RATE_OVERLAY_W, RATE_OVERLAY_H, true),
        // 设置 / 字幕面板有输入框，不能加 NOACTIVATE，否则打不了字
        (FLOAT_PANEL_LABEL, "floatpanel.html", 360.0_f64, 280.0_f64, false),
    ] {
        if app.get_webview_window(label).is_some() {
            continue;
        }
        match build_overlay_window(app, label, url, width, height) {
            Ok(win) => {
                // 点悬浮层不抢主窗口焦点：否则方向键等键盘操作会失效。
                // 带输入框的播放面板除外，见上面的 `no_activate`。
                if no_activate {
                    if let Ok(hwnd) = win.hwnd() {
                        host_window::set_no_activate(hwnd.0 as i64);
                    }
                }
                diag(&format!("悬浮层已预创建: {label}"));
            }
            Err(e) => diag(&format!("悬浮层预创建失败 {label}: {e}")),
        }
    }
}

/// 建一个透明、无边框、不占任务栏、隐藏的悬浮层窗口（挂在主窗口下）。
pub(crate) fn build_overlay_window(
    app: &AppHandle,
    label: &str,
    url: &str,
    width: f64,
    height: f64,
) -> std::result::Result<tauri::WebviewWindow, String> {
    let main = app
        .get_webview_window("main")
        .ok_or_else(|| "主窗口不存在".to_string())?;
    tauri::WebviewWindowBuilder::new(app, label, tauri::WebviewUrl::App(url.into()))
        .parent(&main)
        .map_err(|e| e.to_string())?
        // 透明是前提：页面背景透明，条身 / 面板的半透明底色才能透出背后的视频
        .transparent(true)
        .decorations(false)
        .shadow(false)
        .resizable(false)
        .skip_taskbar(true)
        .focused(false)
        .visible(false)
        .inner_size(width, height)
        .build()
        .map_err(|e| e.to_string())
}

/// 收起控制条悬浮层（窗口保留，下次播放免去重建开销）。
#[tauri::command]
pub(crate) fn close_player_bar(app: AppHandle) {
    if let Some(win) = app.get_webview_window(PLAYER_BAR_LABEL) {
        let _ = win.hide();
    }
}

/// 把控制条贴到主窗口客户区底部，宽度与客户区一致。
pub(crate) fn place_player_bar(app: &AppHandle, win: &tauri::WebviewWindow) -> tauri::Result<()> {
    let Some(main) = app.get_webview_window("main") else {
        return Ok(());
    };
    let scale = main.scale_factor()?;
    let size = main.inner_size()?;
    let pos = main.inner_position()?;
    let height = (CONTROL_BAR_PX as f64 * scale).round() as u32;
    win.set_size(tauri::PhysicalSize::new(size.width, height))?;
    let x = pos.x;
    let y = pos.y + size.height as i32 - height as i32;
    win.set_position(tauri::PhysicalPosition::new(x, y))?;
    Ok(())
}

/// 主窗口尺寸或位置变化后，把已显示的悬浮层重新贴合（控制条贴底、倍速贴右下角）。
pub(crate) fn refresh_overlay_geometry(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(PLAYER_BAR_LABEL) {
        if win.is_visible().unwrap_or(false) {
            let _ = place_player_bar(app, &win);
        }
    }
    if let Some(win) = app.get_webview_window(RATE_OVERLAY_LABEL) {
        if win.is_visible().unwrap_or(false) {
            let _ = place_rate_overlay(app, &win);
        }
    }
    if let Some(win) = app.get_webview_window(FLOAT_PANEL_LABEL) {
        if win.is_visible().unwrap_or(false) {
            if let Ok(size) = FLOAT_PANEL_SIZE.lock() {
                let _ = place_float_panel_at(app, &win, size.width, size.height);
            }
        }
    }
}

/// 立即隐藏原生画面宿主子窗口（错误提示页显示时调用，确保页面按钮可点击不被截获）。
#[tauri::command]
pub(crate) fn hide_player_host(state: State<'_, AppState>) {
    if let Ok(hosts) = state.hosts.lock() {
        for host in hosts.screens.values() {
            host.hide();
        }
    }
}

/// 迷你画中画模式进入前的窗口尺寸与位置记忆（退出播放或关闭迷你窗时精确还原）。
struct MiniSavedRect {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
}

static MINI_PLAYER_SAVED: Mutex<Option<MiniSavedRect>> = Mutex::new(None);

fn restore_mini_player_if_active(app: &AppHandle) {
    let saved = MINI_PLAYER_SAVED.lock().ok().and_then(|mut g| g.take());
    if let Some(rect) = saved {
        if let Some(main) = app.get_webview_window("main") {
            let _ = main.set_always_on_top(false);
            let _ = main.set_size(tauri::PhysicalSize::new(rect.w, rect.h));
            let _ = main.set_position(tauri::PhysicalPosition::new(rect.x, rect.y));
        }
    }
}

/// 切换置顶迷你画中画小窗（Frame Player / IINA 风格：540×304 置顶小窗，支持一键还原）。
#[tauri::command]
pub(crate) fn toggle_mini_player(
    app: AppHandle,
    enable: Option<bool>,
) -> std::result::Result<bool, String> {
    let main = app
        .get_webview_window("main")
        .ok_or_else(|| "主窗口不存在".to_string())?;
    let currently_mini = MINI_PLAYER_SAVED
        .lock()
        .map(|g| g.is_some())
        .unwrap_or(false);
    let target = enable.unwrap_or(!currently_mini);
    if target == currently_mini {
        return Ok(currently_mini);
    }

    if target {
        let pos = main.outer_position().map_err(|e| e.to_string())?;
        let size = main.inner_size().map_err(|e| e.to_string())?;
        let scale = main.scale_factor().unwrap_or(1.0);
        if let Ok(mut g) = MINI_PLAYER_SAVED.lock() {
            *g = Some(MiniSavedRect {
                x: pos.x,
                y: pos.y,
                w: size.width,
                h: size.height,
            });
        }
        let mini_w = (540.0 * scale).round() as u32;
        let mini_h = (304.0 * scale).round() as u32;
        let _ = main.unmaximize();
        let _ = main.set_always_on_top(true);
        let _ = main.set_size(tauri::PhysicalSize::new(mini_w, mini_h));
        if let Ok(Some(mon)) = main.current_monitor() {
            let mpos = mon.position();
            let msize = mon.size();
            let margin = (24.0 * scale).round() as i32;
            let nx = mpos.x + msize.width as i32 - mini_w as i32 - margin;
            let ny = mpos.y + msize.height as i32 - mini_h as i32 - (64.0 * scale).round() as i32;
            let _ = main.set_position(tauri::PhysicalPosition::new(nx.max(mpos.x), ny.max(mpos.y)));
        }
        refresh_overlay_geometry(&app);
        Ok(true)
    } else {
        restore_mini_player_if_active(&app);
        refresh_overlay_geometry(&app);
        Ok(false)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ChapterView {
    pub(crate) title: String,
    pub(crate) time_ms: i64,
}

/// 读取当前播放影片的内嵌章节清单（供进度条章节刻度与自动跳过片头使用）。
#[tauri::command]
pub(crate) fn player_chapters(state: State<'_, AppState>) -> Vec<ChapterView> {
    let Some(slot) = current_slot(&state) else {
        return Vec::new();
    };
    let Some(core) = state.factory.screen(slot) else {
        return Vec::new();
    };
    core.chapters()
        .into_iter()
        .map(|(title, time_ms)| ChapterView { title, time_ms })
        .collect()
}

/// 实时调节字幕字号与垂直高度（同步作用于 libmpv 内嵌/外挂字幕）。
#[tauri::command]
pub(crate) fn player_set_subtitle_style(
    state: State<'_, AppState>,
    scale: f64,
    pos_pct: i64,
) {
    if let Some(slot) = current_slot(&state) {
        if let Some(core) = state.factory.screen(slot) {
            core.set_subtitle_style(scale, pos_pct);
        }
    }
}

/// 字幕句级跳转（`-1` 上一句 / `1` 下一句）。
#[tauri::command]
pub(crate) fn player_step_subtitle(state: State<'_, AppState>, dir: i32) {
    if let Some(slot) = current_slot(&state) {
        if let Some(core) = state.factory.screen(slot) {
            core.step_subtitle(dir);
            core.show_osd(if dir < 0 { "⏮ 上一句字幕" } else { "⏭ 下一句字幕" }, 900);
        }
    }
}

#[tauri::command]
pub(crate) async fn close_player(app: AppHandle) -> std::result::Result<(), String> {
    restore_mini_player_if_active(&app);
    {
        let state = app.state::<AppState>();
        state.player_extra_reserve.store(0, Ordering::Relaxed);
        // 第一时间隐藏所有原生画面窗口与悬浮窗，让用户瞬间回到海报墙，绝不因 mpv HTTP 流卡住主线程
        if let Ok(hosts) = state.hosts.lock() {
            for host in hosts.screens.values() {
                host.hide();
            }
        };
    }
    if let Some(win) = app.get_webview_window(PLAYER_BAR_LABEL) {
        let _ = win.hide();
    }
    if let Some(win) = app.get_webview_window(FLOAT_PANEL_LABEL) {
        let _ = win.hide();
    }
    if let Some(win) = app.get_webview_window(RATE_OVERLAY_LABEL) {
        let _ = win.hide();
    }
    // 异步在后台线程销毁 libmpv 与流下载连接，避免慢速网络流阻塞返回按钮
    let app_bg = app.clone();
    let _ = tauri::async_runtime::spawn_blocking(move || {
        let state = app_bg.state::<AppState>();
        close_all_screens_inner(&state, false);
    })
    .await;
    // Win32 DestroyWindow 必须在创建它的 UI 主线程执行，否则静默失败并永久泄漏 HWND 与轮询线程
    let app_ui = app.clone();
    let _ = app.run_on_main_thread(move || {
        let state = app_ui.state::<AppState>();
        if let Ok(mut hosts) = state.hosts.lock() {
            hosts.screens.clear();
        };
    });
    Ok(())
}

/// 单路播放时把画面底部再留出 `extra` 个物理像素。
///
/// 控制条、倍速、设置和字幕菜单都是独立悬浮层，画面默认铺满。
/// 只有实时字幕的两行字还画在页面层时，才把画面向上收一截，避免字被画面盖住。
#[tauri::command]
pub(crate) fn set_player_reserve(state: State<'_, AppState>, extra: i32) {
    let extra = extra.max(0);
    state.player_extra_reserve.store(extra, Ordering::Relaxed);
    if let Ok(hosts) = state.hosts.lock() {
        if let Some(host) = hosts.screens.get(&0) {
            host.fill_parent(state.parent, extra);
        }
    }
}

/// 当前画面的显示宽高比（宽 / 高）；供前端把字幕定位到**画面内**底部。
///
/// 宿主窗口与视频比例不一致时 mpv 会居中留黑边，字幕若贴在窗口底部就会落到黑边上。
///
/// 画面宽高比：打开播放后前端会连轮询多次，而 mpv 在网络停滞时读属性会阻塞，
/// 因此与心跳一样放到阻塞线程池，避免锁住主线程。
#[tauri::command]
pub(crate) async fn player_video_aspect(app: AppHandle, slot: Option<u32>) -> Option<f64> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        state
            .factory
            .screen(slot.unwrap_or(0))
            .and_then(|core| core.video_aspect())
    })
    .await
    .ok()
    .flatten()
}

// ---------------------------------------------------------------------------
// 悬停预览（FR-02）
// ---------------------------------------------------------------------------

/// 悬停预览与预告片共用：放置预览宿主并启动一路预览实例。
pub(crate) fn run_preview(
    state: &AppState,
    ref_: PlayableRef,
    has_highlight: bool,
    rect: (i32, i32, i32, i32),
) -> std::result::Result<PreviewResultView, String> {
    let (x, y, width, height) = rect;
    {
        let mut hosts = state
            .hosts
            .lock()
            .map_err(|_| "宿主窗口锁不可用".to_string())?;
        if hosts.preview.is_none() {
            let host =
                HostWindow::create(state.parent, "CinemaPreview").map_err(|e| e.reason().to_string())?;
            // 点击预览画面 = 直接进入播放页（画面压在页面上，点击只能在此截获）
            let app = state.app.clone();
            host.set_on_click(move || {
                let _ = app.emit("preview-click", ());
            });
            hosts.preview = Some(host);
        }
        if let Some(host) = &hosts.preview {
            host.place(x, y, width, height);
            state.factory.set_target(Some(host.wid()));
        }
    }

    let started = {
        let mut svc = state
            .playback
            .lock()
            .map_err(|_| "播放服务锁不可用".to_string())?;
        svc.start_preview(PreviewRequest { ref_, has_highlight })
    };

    match started {
        Ok(()) => Ok(PreviewResultView {
            started: true,
            reason: None,
        }),
        Err(rejection) => {
            stop_preview_inner(state);
            Ok(PreviewResultView {
                started: false,
                reason: Some(rejection.message().to_string()),
            })
        }
    }
}

#[tauri::command]
pub(crate) fn start_preview(
    state: State<'_, AppState>,
    item_id: String,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
) -> std::result::Result<PreviewResultView, String> {
    let enabled = state
        .playback
        .lock()
        .map_err(|_| "播放服务锁不可用".to_string())?
        .preview_enabled();
    if !enabled {
        return Ok(PreviewResultView {
            started: false,
            reason: Some("已关闭悬停自动预览".into()),
        });
    }

    let (item, src) = load_item(&state, &item_id)?;
    // 本地预告片优先：抓取时已落盘的预告片比「精华片段」更贴近需求，
    // 也与详情页的「播放预告片」保持同一份素材。
    let ref_ = match trailer_path(&item) {
        Some(path) => PlayableRef::local(path.to_string_lossy().to_string()),
        None => {
            // 在线源（边下边播）不提供悬停预览：预览要顺带把整部影片下载下来，
            // 代价远大于收益，也会挤占正在播放的下载。
            if src.kind == SourceKind::OnlineSite {
                return Ok(PreviewResultView {
                    started: false,
                    reason: Some("在线条目暂不提供悬停预览".into()),
                });
            }
            let provider = provider_for(&src, state.prober.as_ref(), &state.downloads)
                .map_err(|e| e.reason().to_string())?;
            provider.open(&item).map_err(|e| e.reason().to_string())?
        }
    };

    // 「是否有精华片段」由时长是否已探明决定；起始位置判定在 PRD 中标为 TBD，
    // 因此 M1 一律从片头开始（与 P-04 预览起点恒为 None 一致）。
    let has_highlight = item.duration_ms.is_some();
    run_preview(&state, ref_, has_highlight, (x, y, width, height))
}

#[tauri::command]
pub(crate) fn stop_preview(state: State<'_, AppState>) {
    stop_preview_inner(&state);
}

/// 悬停预览的声音开关：预览实例默认静音，打开后即时解除。
#[tauri::command]
pub(crate) fn set_preview_sound(state: State<'_, AppState>, enabled: bool) {
    if let Ok(mut svc) = state.playback.lock() {
        svc.set_preview_muted(!enabled);
    }
}

#[tauri::command]
pub(crate) fn set_preview_enabled(state: State<'_, AppState>, enabled: bool) {
    if let Ok(mut svc) = state.playback.lock() {
        svc.set_preview_enabled(enabled);
    }
    if !enabled {
        stop_preview_inner(&state);
    }
}

// ---------------------------------------------------------------------------
// 硬件解码 / 字幕偏移 / 隐私安全（老板键、应用锁、凭据加密）
// ---------------------------------------------------------------------------

/// 设置字幕时间轴偏移（毫秒；正数延迟字幕出现）。同步下发至 mpv 内核（内嵌字幕用）。
#[tauri::command]
pub(crate) fn player_set_subtitle_delay(state: State<'_, AppState>, slot: Option<u32>, delay_ms: i64) {
    let clamped = delay_ms.clamp(-60_000, 60_000);
    let target = slot.or_else(|| current_slot(&state));
    if let Some(s) = target {
        if let Ok(svc) = state.playback.lock() {
            svc.screen_command(s, PlayerCmd::SetSubtitleDelay(clamped));
        }
    }
}

/// 读取当前 GPU 硬件解码模式（默认 `auto-safe`）。
#[tauri::command]
pub(crate) fn get_hwdec_mode() -> String {
    cinema_adapters::mpv::hwdec_mode()
}

/// 更新 GPU 硬件解码模式并落库（新打开的播放实例立即生效）。
#[tauri::command]
pub(crate) fn set_hwdec_mode(
    state: State<'_, AppState>,
    mode: String,
) -> std::result::Result<String, String> {
    let effective = cinema_adapters::mpv::set_hwdec_mode(&mode);
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    SettingRepo::set(db.conn(), KEY_HWDEC_MODE, &effective).map_err(|e| e.to_string())?;
    Ok(effective)
}

/// 读取当前保存的进阶 `mpv.conf` 自定义文本。
#[tauri::command]
pub(crate) fn get_custom_mpv_conf(state: State<'_, AppState>) -> std::result::Result<String, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    Ok(SettingRepo::get(db.conn(), KEY_CUSTOM_MPV_CONF)
        .map_err(|e| e.to_string())?
        .unwrap_or_default())
}

/// 保存进阶 `mpv.conf` 自定义文本，并即时同步至播放器运行时（新开影片生效）。
#[tauri::command]
pub(crate) fn save_custom_mpv_conf(
    state: State<'_, AppState>,
    content: String,
) -> std::result::Result<usize, String> {
    let parsed_count = cinema_adapters::player::parse_mpv_conf_lines(&content).len();
    cinema_adapters::player::set_custom_mpv_conf(content.clone());
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    SettingRepo::set(db.conn(), KEY_CUSTOM_MPV_CONF, &content).map_err(|e| e.to_string())?;
    Ok(parsed_count)
}
