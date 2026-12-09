#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

//! 组合根（启动装配）：仅负责模块组装、应用初始化、系统托盘与命令表注册。

mod commands;
mod host_window;
mod local_proxy;
mod platform;
mod player;
mod privacy;
mod protocol;
mod state;
mod store;
mod subtitle;

use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use tauri::Manager;

use cinema_adapters::javdb::JavdbProvider;
use cinema_adapters::mpv::MpvProber;
use cinema_adapters::online_site::{DownloadRegistry, OnlineSiteProvider};
use cinema_app::playback_service::PlaybackService;
use cinema_domain::model::{ItemId, MediaItem, MediaSource, SourceId, SourceKind, SourceState};
use cinema_domain::ports::tag_dimension::TagDimensionDef;
use cinema_infra::db::Database;
use cinema_infra::repo::{MediaItemRepo, MediaSourceRepo};
use cinema_infra::subtitle_repo::SettingRepo;
use cinema_infra::tag_repo::DimensionRepo;

pub(crate) use state::AppState;

use commands::ai::*;
use commands::cinema_pro::*;
use commands::download_hub::*;
use commands::ecosystem::*;
use commands::library::*;
use commands::multi::*;
use commands::online::*;
use commands::playback::*;
use commands::privacy_cmd::*;
use commands::scrape::*;
use commands::storage::*;
use commands::v1_hub::*;
use player::{FactoryHandle, MpvPlayerFactory};
use state::*;
use store::DbStore;

static STARTUP_LAUNCH_ARGS: OnceLock<Mutex<Vec<String>>> = OnceLock::new();

fn capture_startup_launch_args() {
    let args: Vec<String> = std::env::args()
        .skip(1)
        .map(|s| s.trim().trim_matches('"').to_owned())
        .filter(|s| !s.is_empty() && !s.starts_with('-'))
        .collect();
    let lock = STARTUP_LAUNCH_ARGS.get_or_init(|| Mutex::new(Vec::new()));
    if let Ok(mut guard) = lock.lock() {
        *guard = args;
    }
}

/// 消费启动时由操作系统双击/命令行传入的文件路径或磁链（仅消费一次）。
#[tauri::command]
fn consume_startup_launch_args() -> Vec<String> {
    STARTUP_LAUNCH_ARGS
        .get_or_init(|| Mutex::new(Vec::new()))
        .lock()
        .map(|mut g| std::mem::take(&mut *g))
        .unwrap_or_default()
}

/// 将外部双击传入的本地视频文件登记到「外部打开」源并返回可立即播放的 `item_id`。
#[tauri::command]
fn open_external_video_file(
    state: tauri::State<'_, AppState>,
    path: String,
) -> std::result::Result<String, String> {
    let trimmed = path.trim();
    let p = std::path::Path::new(trimmed);
    if !p.is_file() {
        return Err(format!("文件不存在或不可读：{trimmed}"));
    }
    let abs = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    // 去掉 Windows `\\?\` 扩展前缀，避免 libmpv 或标题展示异常
    let clean_path = abs
        .to_string_lossy()
        .strip_prefix(r"\\?\")
        .map(str::to_owned)
        .unwrap_or_else(|| abs.to_string_lossy().into_owned());
    let title = p
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("外部视频")
        .to_owned();

    // 确定性 FNV-1a 64-bit 哈希：重复双击同一视频保留续播进度
    let mut hash: u64 = 0xcbf29ce484222325;
    for b in clean_path.to_ascii_lowercase().as_bytes() {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let sid = SourceId("nior-external-open".into());
    let item_id = ItemId(format!("ext-{hash:016x}"));

    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    MediaSourceRepo::upsert(
        db.conn(),
        &MediaSource {
            id: sid.clone(),
            kind: SourceKind::LocalFolder,
            name: "外部打开".into(),
            location: "__external__".into(),
            exclude_rules: None,
            state: SourceState::Idle,
            last_scan_at: Some(cinema_infra::now_ms()),
        },
    )
    .map_err(|e| e.to_string())?;

    let mut item = MediaItem::pending_fill(item_id.clone(), sid, title);
    item.stable_key = format!("ext|{}", clean_path.to_ascii_lowercase());
    item.rel_path = Some(clean_path);
    MediaItemRepo::upsert(db.conn(), &item).map_err(|e| e.to_string())?;
    Ok(item_id.0)
}

// ---------------------------------------------------------------------------
// 启动
// ---------------------------------------------------------------------------

fn main() {
    capture_startup_launch_args();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(
            tauri_plugin_global_shortcut::Builder::new()
                .with_handler(|app, _shortcut, event| {
                    if event.state() == tauri_plugin_global_shortcut::ShortcutState::Pressed {
                        trigger_boss_key(app);
                    }
                })
                .build(),
        )
        .register_asynchronous_uri_scheme_protocol("cinema-asset", |ctx, request, responder| {
            let app = ctx.app_handle().clone();
            let uri_path = request.uri().path().to_owned();
            tauri::async_runtime::spawn_blocking(move || {
                let response = handle_asset_protocol(&app, &uri_path);
                responder.respond(response);
            });
        })
        .setup(|app| {
            let window = app
                .get_webview_window("main")
                .ok_or("主窗口 main 未创建")?;
            // 显式以 256px PNG 刷新 Windows 任务栏 ICON_BIG 与标题栏 ICON_SMALL，彻底穿透旧图标缓存
            if let Ok(icon) = tauri::image::Image::from_bytes(include_bytes!("../icons/icon.png")) {
                let _ = window.set_icon(icon);
            }
            let parent = window.hwnd().map_err(|e| e.to_string())?.0 as i64;

            // 存储目录：先解析并完成待迁移的元数据，再打开数据库（避免复制正在使用的库）
            let data_dir = init_storage()?;
            let db = Database::open(data_dir.join("cinema.db")).map_err(|e| e.to_string())?;
            let version = db.migrate().map_err(|e| e.to_string())?;

            // 播种内置标签维度：幂等，已存在的 id 不覆盖（用户改过的配置优先）
            DimensionRepo::seed(db.conn(), &TagDimensionDef::builtin_defaults())
                .map_err(|e| e.to_string())?;
            // 单条 SQL 秒级恢复误复位条目，不再阻塞启动加载全库
            match store::restore_reset_online_scrapes(&db) {
                Ok(0) => {}
                Ok(count) => println!("[系列] 恢复 {count} 条在线条目为已完成"),
                Err(err) => eprintln!("[系列] 恢复失败：{err}"),
            }
            match store::series_cutoff(&db, KEY_SERIES_CUTOFF) {
                Ok(cutoff) => println!("[系列] 重抓界线 = {cutoff}"),
                Err(err) => eprintln!("[系列] 读取重抓界线失败：{err}"),
            }

            println!("[M2] 数据库 = {}（schema v{version}）", data_dir.display());

            // 【隐私迁移】将历史明文保存在 setting 表中的敏感凭据迁入系统凭据管理器（keyring）
            let migrated_secrets = privacy::migrate_plaintext_secrets(
                &db,
                &[KEY_LLM_API_KEY, KEY_JAVDB_COOKIE, KEY_WEBSEARCH_API_KEY],
            );
            if migrated_secrets > 0 {
                println!("[安全] 已将 {migrated_secrets} 项敏感凭据加密迁移至系统凭据管理器");
            }
            // 【AI 初始化】同步本地 GPU ASR 模型配置与多引擎代理联网检索配置
            sync_asr_runtime_from_db(&db, None);
            init_websearch_from_db(&db);

            // 【硬件解码】恢复上次保存的 GPU 硬解策略（默认 auto-safe）
            if let Some(hwdec) = SettingRepo::get(db.conn(), KEY_HWDEC_MODE)
                .map_err(|e| e.to_string())?
            {
                let effective = cinema_adapters::mpv::set_hwdec_mode(&hwdec);
                println!("[解码] 硬件解码模式 = {effective}");
            } else {
                println!(
                    "[解码] 硬件解码模式 = {}（默认）",
                    cinema_adapters::mpv::hwdec_mode()
                );
            }

            // 【进阶 mpv.conf】恢复用户自定义 libmpv 参数
            if let Some(conf) = SettingRepo::get(db.conn(), KEY_CUSTOM_MPV_CONF)
                .map_err(|e| e.to_string())?
            {
                let count = cinema_adapters::player::parse_mpv_conf_lines(&conf).len();
                cinema_adapters::player::set_custom_mpv_conf(conf);
                if count > 0 {
                    println!("[mpv.conf] 已加载 {count} 条自定义内核参数");
                }
            }

            let start_locked = privacy::pin_enabled(&db);
            let boss_shortcut = privacy::boss_key_shortcut(&db);

            let db = Arc::new(Mutex::new(db));

            // 探测实例：libmpv 不可用时降级，入库照常进行
            let prober = match MpvProber::new() {
                Ok(prober) => {
                    println!("[M1] libmpv 就绪，时长探测可用");
                    Some(Arc::new(prober))
                }
                Err(err) => {
                    eprintln!("[M1] libmpv 不可用，降级：无时长 → 无预览 / 无续播（{err}）");
                    None
                }
            };

            let factory = Arc::new(MpvPlayerFactory::new());
            let mut playback = PlaybackService::new(FactoryHandle(Arc::clone(&factory)));
            // 同时播放上限沿用上次设置（键 `multi_screen.max_screens`）；无设置则用默认 4 路
            if let Some(limit) = SettingRepo::get(&db.lock().map_err(|_| "数据库锁不可用".to_string())?.conn(), KEY_MAX_SCREENS)
                .map_err(|e| e.to_string())?
                .and_then(|raw| raw.trim().parse::<usize>().ok())
            {
                playback.set_limit(limit.max(1));
            }
            // 并发发声开关沿用上次设置（键 `multi_screen.concurrent_audio`）；无设置则为默认关闭
            let concurrent_audio = SettingRepo::get(
                &db.lock().map_err(|_| "数据库锁不可用".to_string())?.conn(),
                KEY_CONCURRENT_AUDIO,
            )
            .map_err(|e| e.to_string())?
            .map(|raw| raw.trim() == "true")
            .unwrap_or(false);
            playback.set_concurrent_audio(concurrent_audio);

            app.manage(AppState {
                parent,
                app: app.handle().clone(),
                store: Arc::new(DbStore::shared(
                    Arc::clone(&db),
                    Some(data_dir.join("posters")),
                )),
                db,
                factory,
                playback: Mutex::new(playback),
                prober,
                hosts: Mutex::new(Hosts::default()),
                screens: Mutex::new(std::collections::BTreeMap::new()),
                subtitles: Mutex::new(subtitle::SubtitleRuntime::new()),
                downloads: Arc::new(DownloadRegistry::new()),
                covers_inflight: Arc::new(Mutex::new(std::collections::HashMap::new())),
                online_downloads: Arc::new(Mutex::new(std::collections::HashMap::new())),
                online_downloads_paused: Arc::new(AtomicBool::new(false)),
                // 与本次会话的扫描一一对应；`scan_source` 每次开跑都会先清零
                scan_cancel: Arc::new(AtomicBool::new(false)),
                javdb: Arc::new(JavdbProvider::new()),
                scraping: Arc::new(Mutex::new(std::collections::HashSet::new())),
                player_extra_reserve: AtomicI32::new(0),
                playback_rate: Mutex::new(1.0),
                privacy: Arc::new(privacy::PrivacyRuntime::new(start_locked)),
                lan_server: Mutex::new(None),
            });

            // 初始化系统托盘与全局老板键（失败仅告警，不阻断主应用启动）
            if let Err(err) = setup_tray(app) {
                eprintln!("[托盘] 初始化失败：{err}");
            }
            if let Err(err) = register_boss_shortcut(app.handle(), &boss_shortcut) {
                eprintln!("[老板键] {err}");
            } else {
                println!("[老板键] 已注册全局快捷键：{boss_shortcut}");
            }
            // 启动 127.0.0.1 本地流式代理与油猴脚本 RPC 服务
            let _ = local_proxy::start_local_proxy(app.handle().clone());

            // 【启动自愈】上次退出时仍在 `running` 的刮削已不可能完成，复位为 `pending`，
            // 否则这些条目永远不会再被「补齐元数据」选中。
            {
                let state = app.state::<AppState>();
                let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
                let _ = MediaItemRepo::reset_running_scrapes(db.conn());
            }

            // 【启动自愈 · 后台化】年份标签回填 + 在线源缺图巡检（单次 read_dir 替代 8600 次 is_file()）
            {
                let bg_app = app.handle().clone();
                std::thread::spawn(move || {
                    let state = bg_app.state::<AppState>();
                    if let Ok(db) = state.db.lock() {
                        match store::backfill_year_tags(&db) {
                            Ok(0) => {}
                            Ok(count) => println!("[标签] 后台已补齐 {count} 个条目的年份标签"),
                            Err(err) => eprintln!("[标签] 年份标签补齐失败：{err}"),
                        }
                    }
                    let Ok(covers) = poster_dir() else {
                        return;
                    };
                    let existing_files: std::collections::HashSet<std::ffi::OsString> =
                        std::fs::read_dir(&covers)
                            .ok()
                            .map(|rd| {
                                rd.filter_map(|e| e.ok())
                                    .map(|e| e.file_name())
                                    .collect()
                            })
                            .unwrap_or_default();
                    let sources = {
                        let Ok(db) = state.db.lock() else {
                            return;
                        };
                        MediaSourceRepo::list(db.conn()).unwrap_or_default()
                    };
                    for s in sources.iter().filter(|s| s.kind == SourceKind::OnlineSite) {
                        let has_missing = {
                            let Ok(db) = state.db.lock() else {
                                break;
                            };
                            let items = MediaItemRepo::list(db.conn(), Some(&s.id))
                                .unwrap_or_default();
                            items.iter().any(|it| {
                                it.poster_id
                                    .as_deref()
                                    .map(|p| !existing_files.contains(std::ffi::OsStr::new(p)))
                                    .unwrap_or(true)
                            })
                        };
                        if has_missing {
                            spawn_cover_fetch(&state, s);
                        }
                    }
                });
            }

            // 【启动回填】下载目录里已完成的视频对应的条目，补上「已下载」标签。
            // 下载目录可能位于网络盘，放到后台线程避免拖慢启动。
            {
                let store = Arc::clone(&app.state::<AppState>().store);
                std::thread::spawn(move || backfill_download_tags(store.as_ref()));
            }

            // 【启动回填】系列信息：解析「清單」上线前抓过的在线条目没有系列，
            // 后台按 cutoff 分批重抓（每条间隔 1.5s 限流）。已有系列标签的条目会被
            // 跳过（抓一部作品会给同系列其他作品一并打标），本次会话内每条只尝试
            // 一次，失败的留到下次启动重试，避免死循环。
            {
                let state = app.state::<AppState>();
                let store = Arc::clone(&state.store);
                let scrapes = Arc::clone(&state.scraping);
                let downloads = Arc::clone(&state.downloads);
                let db_handle = Arc::clone(&state.db);
                std::thread::spawn(move || {
                    let cutoff = {
                        let Ok(db) = db_handle.lock() else {
                            return;
                        };
                        store::series_cutoff(&db, KEY_SERIES_CUTOFF).unwrap_or(i64::MAX)
                    };
                    let (Ok(ytdlp), Ok(covers), Ok(streams)) =
                        (ytdlp_path(), poster_dir(), streams_dir())
                    else {
                        return;
                    };
                    let provider = OnlineSiteProvider::new(ytdlp, covers, streams, downloads);
                    let mut attempted: std::collections::HashSet<String> =
                        std::collections::HashSet::new();
                    let mut done = 0usize;
                    loop {
                        // 候选按 id 升序取前 N：把已尝试过的也算进窗口，避免失败条目
                        // 占满前 400 后让队列永远推进不下去。
                        let window = attempted.len() + SERIES_BATCH_LIMIT;
                        let Ok(batch) =
                            store.online_items_before_series_cutoff(None, cutoff, window)
                        else {
                            break;
                        };
                        let mut progressed = 0usize;
                        for id in batch {
                            if attempted.contains(&id.0) {
                                continue;
                            }
                            if progressed >= SERIES_BATCH_LIMIT {
                                break;
                            }
                            attempted.insert(id.0.clone());
                            progressed += 1;
                            if begin_scrape(&scrapes, &id.0) {
                                let _ = scrape_online_item(store.as_ref(), &provider, &id);
                                end_scrape(&scrapes, &id.0);
                                done += 1;
                                if done % 20 == 0 {
                                    println!("[系列] 后台回填已处理 {done} 条");
                                }
                            }
                            std::thread::sleep(std::time::Duration::from_millis(1500));
                        }
                        if progressed == 0 {
                            break;
                        }
                    }
                    if done > 0 {
                        println!("[系列] 后台回填结束，共处理 {done} 条");
                    }
                });
            }

            // 【启动自愈】上一次运行若在扫描中途退出（关窗 / 崩溃），源会永远停在
            // `scanning`，界面一直转圈——而进度浮层只属于本会话。扫描不是可跨会话续跑
            // 的任务，因此启动时把遗留的 `scanning` 复位为 `idle`。
            {
                let state = app.state::<AppState>();
                let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
                let sources = MediaSourceRepo::list(db.conn()).map_err(|e| e.to_string())?;
                for s in sources.iter().filter(|s| s.state == SourceState::Scanning) {
                    MediaSourceRepo::set_scan_result(
                        db.conn(),
                        &s.id,
                        SourceState::Idle,
                        cinema_infra::now_ms(),
                    )
                    .map_err(|e| e.to_string())?;
                }
            }

            // 窗口尺寸变化：单路播放时画面重新贴合（控制条高度始终留出）；
            // 多屏每格的矩形由前端按布局重新上报（`multi_place`）。
            let handle = app.handle().clone();
            window.on_window_event(move |event| {
                match event {
                    tauri::WindowEvent::Resized(_) => {
                        let state = handle.state::<AppState>();
                        let parent = state.parent;
                        let single = state
                            .playback
                            .lock()
                            .map(|svc| svc.screen_count() <= 1)
                            .unwrap_or(true);
                        if single {
                            let extra = state.player_extra_reserve.load(Ordering::Relaxed);
                            if let Ok(hosts) = state.hosts.lock() {
                                if let Some(host) = hosts.screens.get(&0) {
                                    host.fill_parent(parent, extra.max(0));
                                }
                            }
                        }
                        refresh_overlay_geometry(&handle);
                    }
                    // 移动窗口时悬浮层要跟着走，否则会脱在主窗口原来的位置
                    tauri::WindowEvent::Moved(_) => refresh_overlay_geometry(&handle),
                    _ => {}
                }
            });

            // 悬浮层必须在事件循环启动前建好（详见 `precreate_overlays` 的注释）：
            // 放到命令里现建会卡死主线程，表现为点播放后一直黑屏、控制条也不出现。
            precreate_overlays(app.handle());

            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            add_local_source,
            list_sources,
            source_metadata_stats,
            scan_source,
            cancel_scan,
            online_import,
            list_source_items,
            item_cover,
            export_library,
            import_library,
            search_items,
            search_items_paged,
            list_dimensions,
            list_dimension_tags,
            resume_offer,
            open_player,
            tick,
            set_paused,
            seek,
            set_volume,
            player_volume,
            set_rate,
            player_set_subtitle_delay,
            get_hwdec_mode,
            set_hwdec_mode,
            get_custom_mpv_conf,
            save_custom_mpv_conf,
            consume_startup_launch_args,
            open_external_video_file,
            video_presets,
            player_apply_preset,
            player_set_eq,
            player_set_geometry,
            player_set_ab_loop,
            player_capture_screenshot,
            list_bookmarks,
            add_bookmark,
            delete_bookmark,
            get_timeline_sprite,
            cinema_doctor_report,
            cinema_doctor_clear_thumbs,
            add_webdav_source,
            add_media_server_source,
            nfo_import_local,
            nfo_export_local,
            library_find_duplicates,
            library_rename_preview,
            library_rename_apply,
            library_rename_rollback,
            downloader_settings,
            save_downloader_settings,
            downloader_push,
            downloader_tasks,
            userscript_info,
            save_tmdb_api_key,
            universal_scrape_search,
            apply_manual_metadata,
            open_site_login_window,
            plugin_list,
            plugin_template,
            plugin_save,
            plugin_delete,
            plugin_discover,
            plugin_resolve_proxy_stream,
            subscription_list,
            subscription_add,
            subscription_delete,
            ai_multimodal_status,
            ai_build_semantic_index,
            ai_find_similar_items,
            ai_build_visual_index,
            ai_pick_and_search_image,
            ai_search_by_image,
            ai_get_energy_curve,
            lan_server_status,
            lan_server_start,
            lan_server_stop,
            check_app_update,
            dl_parse_links,
            dl_submit_links,
            dl_pick_and_add_torrent,
            dl_inspect_torrent,
            dl_pick_torrent_for_inspect,
            dl_submit_bt_with_files,
            dl_list_tasks,
            dl_task_action,
            dl_play_bt_stream,
            dl_open_external_uri,
            dl_alist_settings,
            dl_save_alist_settings,
            dl_video_settings,
            dl_pick_video_download_dir,
            dl_save_video_settings,
            dl_torrent_files,
            dl_update_torrent_files,
            dl_import_video_dir_to_library,
            privacy_status,
            privacy_set_pin,
            privacy_verify_pin,
            privacy_lock,
            privacy_set_idle_minutes,
            privacy_set_boss_key,
            privacy_boss_toggle,
            open_rate_overlay,
            close_rate_overlay,
            rate_overlay_state,
            open_float_panel,
            place_float_panel,
            close_float_panel,
            open_player_bar,
            close_player_bar,
            hide_player_host,
            toggle_mini_player,
            player_chapters,
            player_set_subtitle_style,
            player_step_subtitle,
            close_player,
            set_player_reserve,
            player_video_aspect,
            remove_items,
            clear_source,
            add_source_root,
            remove_source_root,
            add_videos_to_source,
            delete_dimension_tag,
            start_preview,
            stop_preview,
            set_preview_sound,
            set_preview_enabled,
            set_console_fullscreen,
            ui_constants,
            library_stats,
            clear_item_progress,
            reveal_item_in_explorer,
            list_folder_entries,
            next_episode_for,
            storage_settings,
            save_storage_settings,
            restart_app,
            javdb_settings,
            save_javdb_settings,
            llm_settings,
            save_llm_settings,
            recommend_highlights,
            asr_models_status,
            asr_download_artifact,
            asr_select_model,
            subtitle_export_file,
            ai_natural_search,
            ai_translate_item,
            ai_tag_normalization_preview,
            ai_tag_normalization_apply,
            websearch_settings,
            save_websearch_settings,
            ai_search_dialogue,
            enrich_item,
            scrape_item,
            scrape_missing,
            start_online_download,
            download_online_source,
            online_download_status,
            pause_online_downloads,
            resume_online_downloads,
            item_detail,
            series_outline,
            series_peers,
            item_screenshot,
            fill_screenshots,
            play_trailer,
            trailer_status,
            trailer_seek,
            multi_layouts,
            multi_status,
            multi_set_layout,
            multi_set_limit,
            multi_open,
            multi_place,
            multi_remove,
            multi_set_speaker,
            multi_set_paused,
            multi_seek,
            multi_set_rate,
            multi_select_track,
            multi_hide_all,
            multi_hide_slot,
            multi_audio_tracks,
            multi_exit,
            multi_set_concurrent_audio,
            subtitle::subtitle_info,
            subtitle::subtitle_set_enabled,
            subtitle::subtitle_start,
            subtitle::subtitle_set_display,
            subtitle::subtitle_poll,
            subtitle::subtitle_save,
            subtitle::subtitle_close,
            subtitle::subtitle_add_external,
            subtitle::subtitle_online_search,
            subtitle::subtitle_online_load,
            subtitle::subtitle_tracks,
            subtitle::subtitle_entry_visible
        ])
        .build(tauri::generate_context!())
        .expect("启动桌面客户端失败")
        .run(|handle, event| {
            // 退出时收尾「边下边播」的下载子进程：Windows 下父进程退出不会带走子进程，
            // 不显式终止就会留下孤儿 yt-dlp（硬约束 C5）
            if let tauri::RunEvent::Exit = event {
                let state = handle.state::<AppState>();
                state.downloads.stop_all();
            }
        });
}



