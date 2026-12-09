//! 全局老板键、PIN 应用锁、系统托盘与零拷贝资产协议处理。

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
use crate::commands::scrape::*;
use crate::commands::storage::*;


#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PrivacyStatusView {
    pub(crate) pin_enabled: bool,
    pub(crate) locked: bool,
    pub(crate) idle_lock_minutes: u32,
    pub(crate) boss_key: String,
    pub(crate) boss_hidden: bool,
}

pub(crate) fn privacy_status_snapshot(state: &AppState) -> std::result::Result<PrivacyStatusView, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    Ok(PrivacyStatusView {
        pin_enabled: privacy::pin_enabled(&db),
        locked: state.privacy.is_locked(),
        idle_lock_minutes: privacy::idle_lock_minutes(&db),
        boss_key: privacy::boss_key_shortcut(&db),
        boss_hidden: state.privacy.is_boss_hidden(),
    })
}

#[tauri::command]
pub(crate) fn privacy_status(state: State<'_, AppState>) -> std::result::Result<PrivacyStatusView, String> {
    privacy_status_snapshot(&state)
}

#[tauri::command]
pub(crate) fn privacy_set_pin(
    state: State<'_, AppState>,
    current_pin: Option<String>,
    new_pin: String,
) -> std::result::Result<PrivacyStatusView, String> {
    {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let enabled = privacy::set_pin(&db, current_pin.as_deref(), &new_pin)?;
        if !enabled {
            state.privacy.set_locked(false);
        }
    }
    privacy_status_snapshot(&state)
}

pub(crate) fn hide_all_host_windows(state: &AppState) {
    if let Ok(hosts) = state.hosts.lock() {
        for host in hosts.screens.values() {
            host.hide();
        }
        if let Some(preview) = hosts.preview.as_ref() {
            preview.hide();
        }
    }
}

pub(crate) fn restore_single_host_if_active(state: &AppState) {
    let single = state
        .playback
        .lock()
        .map(|svc| svc.screen_count() == 1)
        .unwrap_or(false);
    if single {
        let extra = state.player_extra_reserve.load(Ordering::Relaxed);
        if let Ok(hosts) = state.hosts.lock() {
            if let Some(host) = hosts.screens.get(&0) {
                host.fill_parent(state.parent, extra.max(0));
            }
        }
    }
}

#[tauri::command]
pub(crate) fn privacy_verify_pin(
    state: State<'_, AppState>,
    pin: String,
) -> std::result::Result<bool, String> {
    let ok = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        privacy::verify_pin(&db, &pin)
    };
    if ok {
        state.privacy.set_locked(false);
        restore_single_host_if_active(&state);
    }
    Ok(ok)
}

#[tauri::command]
pub(crate) fn privacy_lock(state: State<'_, AppState>) -> std::result::Result<PrivacyStatusView, String> {
    let enabled = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        privacy::pin_enabled(&db)
    };
    if enabled {
        state.factory.mute_and_pause_all();
        hide_all_host_windows(&state);
        state.privacy.set_locked(true);
    }
    privacy_status_snapshot(&state)
}

#[tauri::command]
pub(crate) fn privacy_set_idle_minutes(
    state: State<'_, AppState>,
    minutes: u32,
) -> std::result::Result<PrivacyStatusView, String> {
    {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        privacy::set_idle_lock_minutes(&db, minutes)?;
    }
    privacy_status_snapshot(&state)
}

#[tauri::command]
pub(crate) fn privacy_set_boss_key(
    app: AppHandle,
    state: State<'_, AppState>,
    shortcut: String,
) -> std::result::Result<PrivacyStatusView, String> {
    let trimmed = shortcut.trim();
    let effective = if trimmed.is_empty() {
        privacy::DEFAULT_BOSS_KEY.to_owned()
    } else {
        trimmed.to_owned()
    };
    register_boss_shortcut(&app, &effective)?;
    {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        SettingRepo::set(db.conn(), privacy::KEY_BOSS_KEY, &effective)
            .map_err(|e| e.to_string())?;
    }
    privacy_status_snapshot(&state)
}

#[tauri::command]
pub(crate) fn privacy_boss_toggle(app: AppHandle) {
    trigger_boss_key(&app);
}

/// 注册全局老板键快捷键（替换旧绑定）。
pub(crate) fn register_boss_shortcut(app: &AppHandle, shortcut: &str) -> std::result::Result<(), String> {
    use tauri_plugin_global_shortcut::GlobalShortcutExt;
    let gs = app.global_shortcut();
    let _ = gs.unregister_all();
    gs.register(shortcut)
        .map_err(|e| format!("无法注册老板键「{shortcut}」：{e}"))
}

/// 执行老板键切换：
/// - 隐身：全路 mpv 瞬间静音暂停 + 隐藏原生视频宿主窗 + 隐藏主窗与全部悬浮层（驻留系统托盘）。
/// - 恢复：显示主窗口（若已启用 PIN 锁则自动进入锁定遮罩保护画面）。
pub(crate) fn trigger_boss_key(app: &AppHandle) {
    let state = app.state::<AppState>();
    let hiding = !state.privacy.is_boss_hidden();
    if hiding {
        state.privacy.set_boss_hidden(true);
        state.factory.mute_and_pause_all();
        hide_all_host_windows(&state);
        for label in [
            "main",
            PLAYER_BAR_LABEL,
            RATE_OVERLAY_LABEL,
            FLOAT_PANEL_LABEL,
        ] {
            if let Some(win) = app.get_webview_window(label) {
                let _ = win.hide();
            }
        }
        let _ = app.emit("cinema://boss-state", true);
    } else {
        state.privacy.set_boss_hidden(false);
        let need_pin = state
            .db
            .lock()
            .map(|db| privacy::pin_enabled(&db))
            .unwrap_or(false);
        if need_pin {
            state.privacy.set_locked(true);
        } else {
            restore_single_host_if_active(&state);
        }
        if let Some(win) = app.get_webview_window("main") {
            let _ = win.show();
            let _ = win.unminimize();
            let _ = win.set_focus();
        }
        let _ = app.emit("cinema://boss-state", false);
    }
}

fn poster_id_cache() -> &'static std::sync::RwLock<std::collections::HashMap<String, String>> {
    static CACHE: OnceLock<std::sync::RwLock<std::collections::HashMap<String, String>>> =
        OnceLock::new();
    CACHE.get_or_init(|| std::sync::RwLock::new(std::collections::HashMap::new()))
}

/// 处理 `cinema-asset://` 自定义协议请求：异步零阻塞返回 360px WebP 缩略图、海报原图与截图。
/// 已落盘的 `item_id -> poster_id` 走内存读写锁缓存，滚动 8,600 张海报时零 DB 锁竞争。
pub(crate) fn handle_asset_protocol(
    app: &AppHandle,
    uri_path: &str,
) -> tauri::http::Response<Vec<u8>> {
    let resp = |status: u16, mime: &str, body: Vec<u8>, cache: &str| {
        tauri::http::Response::builder()
            .status(status)
            .header("Content-Type", mime)
            .header("Cache-Control", cache)
            .header("Access-Control-Allow-Origin", "*")
            .body(body)
            .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()))
    };

    let Some(route) = protocol::parse_asset_route(uri_path) else {
        return resp(400, "text/plain", b"bad asset path".to_vec(), "no-store");
    };

    let Ok(root) = data_dir() else {
        return resp(500, "text/plain", b"data dir unavailable".to_vec(), "no-store");
    };

    match route {
        protocol::AssetRoute::Thumb(item_id) | protocol::AssetRoute::Poster(item_id) => {
            let is_thumb = uri_path.starts_with("/thumb/");
            let posters_dir = root.join("posters");

            // 快速路径：命中内存 poster_id 缓存且文件存在，彻底绕过 Mutex<Database>
            let cached_poster = poster_id_cache()
                .read()
                .ok()
                .and_then(|map| map.get(&item_id).cloned());
            let poster_path = if let Some(ref poster) = cached_poster {
                let candidate = posters_dir.join(poster);
                if candidate.is_file() {
                    Some(candidate)
                } else {
                    None
                }
            } else {
                None
            };

            let poster_path = match poster_path {
                Some(p) => p,
                None => {
                    let state = app.state::<AppState>();
                    let Ok((item, src)) = load_item(&state, &item_id) else {
                        return resp(404, "text/plain", Vec::new(), "no-store");
                    };
                    let Some(poster) = item.poster_id.as_deref() else {
                        return resp(404, "text/plain", Vec::new(), "no-store");
                    };
                    if !protocol::is_safe_segment(poster) {
                        return resp(400, "text/plain", Vec::new(), "no-store");
                    }
                    let path = posters_dir.join(poster);
                    if !path.is_file() {
                        spawn_cover_fetch(&state, &src);
                        return resp(404, "text/plain", Vec::new(), "no-store");
                    }
                    if let Ok(mut map) = poster_id_cache().write() {
                        if map.len() > 20_000 {
                            map.clear();
                        }
                        map.insert(item_id, poster.to_owned());
                    }
                    path
                }
            };

            let result = if is_thumb {
                protocol::load_or_build_thumb(&poster_path, &root.join("thumbs"))
            } else {
                std::fs::read(&poster_path).map(|b| {
                    let mime = protocol::sniff_mime(&b);
                    (b, mime)
                })
            };
            match result {
                Ok((bytes, mime)) => {
                    resp(200, mime, bytes, "public, max-age=31536000, immutable")
                }
                Err(_) => resp(404, "text/plain", Vec::new(), "no-store"),
            }
        }
        protocol::AssetRoute::Shot(file_name) => {
            let shot_path = root.join("shots").join(&file_name);
            match std::fs::read(&shot_path) {
                Ok(bytes) => {
                    let mime = protocol::sniff_mime(&bytes);
                    resp(200, mime, bytes, "public, max-age=31536000, immutable")
                }
                Err(_) => resp(404, "text/plain", Vec::new(), "no-store"),
            }
        }
        protocol::AssetRoute::Sprite(item_id) => {
            let stem: String = item_id
                .chars()
                .map(|c| {
                    if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                        c
                    } else {
                        '_'
                    }
                })
                .collect();
            let sprite_path = root.join("sprites").join(format!("{stem}.webp"));
            match std::fs::read(&sprite_path) {
                Ok(bytes) => resp(200, "image/webp", bytes, "public, max-age=31536000, immutable"),
                Err(_) => resp(404, "text/plain", Vec::new(), "no-store"),
            }
        }
    }
}

/// 初始化系统托盘：供老板键隐身后一键恢复或退出。
pub(crate) fn setup_tray(app: &tauri::App) -> std::result::Result<(), Box<dyn std::error::Error>> {
    use tauri::menu::{Menu, MenuItem};
    use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};

    let show_item = MenuItem::with_id(app, "tray_show", "恢复 Nior", true, None::<&str>)?;
    let boss_item = MenuItem::with_id(app, "tray_boss", "老板键隐身 / 恢复", true, None::<&str>)?;
    let quit_item = MenuItem::with_id(app, "tray_quit", "退出 Nior", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&show_item, &boss_item, &quit_item])?;

    let mut builder = TrayIconBuilder::with_id("cinema-tray")
        .menu(&menu)
        .tooltip("Nior · Private Cinema")
        .on_menu_event(|app, event| match event.id().as_ref() {
            "tray_show" => {
                let state = app.state::<AppState>();
                if state.privacy.is_boss_hidden() {
                    trigger_boss_key(app);
                } else if let Some(win) = app.get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.unminimize();
                    let _ = win.set_focus();
                }
            }
            "tray_boss" => trigger_boss_key(app),
            "tray_quit" => app.exit(0),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                let app = tray.app_handle();
                let state = app.state::<AppState>();
                if state.privacy.is_boss_hidden() {
                    trigger_boss_key(app);
                } else if let Some(win) = app.get_webview_window("main") {
                    let _ = win.show();
                    let _ = win.unminimize();
                    let _ = win.set_focus();
                }
            }
        });
    if let Ok(icon) = tauri::image::Image::from_bytes(include_bytes!("../../icons/icon.png")) {
        builder = builder.icon(icon);
    } else if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

