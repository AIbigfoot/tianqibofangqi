//! Step 4 旗舰视听与诊断命令面：
//! - GLSL 画质超分预设（Anime4K / CAS / HDR / 暗部提亮）+ 实时 EQ / 旋转翻转 / A-B 循环 / 高清截图；
//! - 精彩时间点书签 CRUD；
//! - 零 FFmpeg 进度条雪碧图缩略图生成（WebP Sprite）；
//! - 内置「影院体检面板（Cinema Doctor）」全链路诊断。

#![allow(unused_imports)]

use std::collections::HashSet;
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};

use image::imageops::FilterType;
use image::{GenericImage, ImageFormat, RgbaImage};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, State};

use cinema_adapters::mpv::{hwdec_mode, MpvLib};
use cinema_adapters::shaders::VIDEO_PRESETS;
use cinema_domain::model::ItemId;
use cinema_infra::repo::{BookmarkRepo, MediaItemRepo};
use cinema_infra::subtitle_repo::SettingRepo;

use crate::commands::ai::{asr_engine_dir, asr_models_dir, llm_config_from};
use crate::commands::online::downloaded_play_ref;
use crate::commands::playback::current_slot;
use crate::commands::scrape::item_video_file;
use crate::commands::storage::{data_dir, load_item, poster_dir, ytdlp_path};
use crate::privacy;
use crate::state::AppState;

pub(crate) const KEY_VIDEO_PRESET: &str = "player.video_preset";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VideoPresetView {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) description: String,
}

#[tauri::command]
pub(crate) fn video_presets() -> Vec<VideoPresetView> {
    VIDEO_PRESETS
        .iter()
        .map(|(id, name, desc)| VideoPresetView {
            id: (*id).to_owned(),
            name: (*name).to_owned(),
            description: (*desc).to_owned(),
        })
        .collect()
}

fn target_core(
    state: &AppState,
    slot: Option<u32>,
) -> Option<std::sync::Arc<cinema_adapters::player::MpvPlayerCore>> {
    let s = slot.or_else(|| current_slot(state))?;
    state.factory.screen(s)
}

#[tauri::command]
pub(crate) fn player_apply_preset(
    state: State<'_, AppState>,
    preset: String,
    slot: Option<u32>,
) -> std::result::Result<String, String> {
    let shaders_dir = data_dir()?.join("shaders");
    let effective = cinema_adapters::shaders::normalize_preset(&preset).to_owned();
    if let Some(core) = target_core(&state, slot) {
        core.apply_video_preset(&effective, &shaders_dir)
            .map_err(|e| e.reason().to_owned())?;
    } else {
        let _ = cinema_adapters::shaders::ensure_shader_files(&shaders_dir);
    }
    if let Ok(db) = state.db.lock() {
        let _ = SettingRepo::set(db.conn(), KEY_VIDEO_PRESET, &effective);
    }
    Ok(effective)
}

#[tauri::command]
pub(crate) fn player_set_eq(
    state: State<'_, AppState>,
    brightness: i32,
    contrast: i32,
    saturation: i32,
    gamma: i32,
    slot: Option<u32>,
) {
    if let Some(core) = target_core(&state, slot) {
        core.set_video_eq(brightness, contrast, saturation, gamma);
    }
}

#[tauri::command]
pub(crate) fn player_set_geometry(
    state: State<'_, AppState>,
    rotate: i32,
    hflip: bool,
    slot: Option<u32>,
) {
    if let Some(core) = target_core(&state, slot) {
        core.set_video_geometry(rotate, hflip);
    }
}

#[tauri::command]
pub(crate) fn player_set_ab_loop(
    state: State<'_, AppState>,
    a_ms: Option<i64>,
    b_ms: Option<i64>,
    slot: Option<u32>,
) {
    if let Some(core) = target_core(&state, slot) {
        core.set_ab_loop(a_ms, b_ms);
    }
}

#[tauri::command]
pub(crate) fn player_capture_screenshot(
    state: State<'_, AppState>,
    slot: Option<u32>,
) -> std::result::Result<String, String> {
    let core = target_core(&state, slot).ok_or_else(|| "当前没有正在播放的视频".to_string())?;
    let captures = data_dir()?.join("captures");
    let ts = cinema_infra::now_ms();
    let dest = captures.join(format!("cinema-shot-{ts}.png"));
    core.screenshot_to_file(&dest)
        .map_err(|e| e.reason().to_owned())?;
    Ok(dest.to_string_lossy().into_owned())
}

// ---------------------------------------------------------------------------
// 精彩时间点书签（CRUD）
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BookmarkView {
    pub(crate) id: String,
    pub(crate) item_id: String,
    pub(crate) position_ms: i64,
    pub(crate) label: String,
    pub(crate) created_at: i64,
}

#[tauri::command]
pub(crate) fn list_bookmarks(
    state: State<'_, AppState>,
    item_id: String,
) -> std::result::Result<Vec<BookmarkView>, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let rows = BookmarkRepo::list(db.conn(), &ItemId::from(item_id.as_str()))
        .map_err(|e| e.to_string())?;
    Ok(rows
        .into_iter()
        .map(|b| BookmarkView {
            id: b.id,
            item_id: b.item_id,
            position_ms: b.position_ms,
            label: b.label,
            created_at: b.created_at,
        })
        .collect())
}

#[tauri::command]
pub(crate) fn add_bookmark(
    state: State<'_, AppState>,
    item_id: String,
    position_ms: i64,
    label: String,
) -> std::result::Result<BookmarkView, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let b = BookmarkRepo::add(db.conn(), &ItemId::from(item_id.as_str()), position_ms, &label)
        .map_err(|e| e.to_string())?;
    Ok(BookmarkView {
        id: b.id,
        item_id: b.item_id,
        position_ms: b.position_ms,
        label: b.label,
        created_at: b.created_at,
    })
}

#[tauri::command]
pub(crate) fn delete_bookmark(
    state: State<'_, AppState>,
    id: String,
) -> std::result::Result<usize, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    BookmarkRepo::delete(db.conn(), &id).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// 进度条雪碧图缩略图预览（WebP Sprite）
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SpriteMetaView {
    pub(crate) item_id: String,
    pub(crate) cols: u32,
    pub(crate) rows: u32,
    pub(crate) thumb_w: u32,
    pub(crate) thumb_h: u32,
    pub(crate) count: u32,
    pub(crate) interval_sec: f64,
    pub(crate) duration_sec: f64,
}

fn sprites_inflight() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

fn safe_sprite_stem(item_id: &str) -> String {
    item_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// 获取指定影片的进度条雪碧图元数据；若未生成且有本地/已下载视频文件，后台静默生成并通过事件推送。
#[tauri::command]
pub(crate) fn get_timeline_sprite(
    app: AppHandle,
    state: State<'_, AppState>,
    item_id: String,
) -> std::result::Result<Option<SpriteMetaView>, String> {
    let sprites_dir = data_dir()?.join("sprites");
    let stem = safe_sprite_stem(&item_id);
    let meta_path = sprites_dir.join(format!("{stem}.json"));
    let img_path = sprites_dir.join(format!("{stem}.webp"));

    if meta_path.is_file() && img_path.is_file() {
        if let Ok(raw) = std::fs::read_to_string(&meta_path) {
            if let Ok(meta) = serde_json::from_str::<SpriteMetaView>(&raw) {
                return Ok(Some(meta));
            }
        }
    }

    let Ok((item, src)) = load_item(&state, &item_id) else {
        return Ok(None);
    };
    let duration_sec = item
        .duration_ms
        .map(|ms| ms as f64 / 1000.0)
        .unwrap_or(0.0);
    if duration_sec < 10.0 {
        return Ok(None);
    }

    let local_video = item_video_file(&item, &src).or_else(|| {
        downloaded_play_ref(state.store.as_ref(), &item, &src).map(|r| PathBuf::from(r.location))
    });
    let Some(video_path) = local_video.filter(|p| p.is_file()) else {
        return Ok(None);
    };

    // 同一条目只触发一次后台抽帧拼图
    {
        let Ok(mut set) = sprites_inflight().lock() else {
            return Ok(None);
        };
        if !set.insert(item_id.clone()) {
            return Ok(None);
        }
    }

    let item_clone = item_id.clone();
    std::thread::spawn(move || {
        let res = build_sprite_sheet(&video_path, duration_sec, &sprites_dir, &item_clone);
        if let Ok(mut set) = sprites_inflight().lock() {
            set.remove(&item_clone);
        }
        if let Ok(meta) = res {
            let _ = app.emit("cinema://sprite-ready", meta);
        }
    });

    Ok(None)
}

fn build_sprite_sheet(
    video: &Path,
    duration_sec: f64,
    sprites_dir: &Path,
    item_id: &str,
) -> std::result::Result<SpriteMetaView, String> {
    std::fs::create_dir_all(sprites_dir).map_err(|e| e.to_string())?;
    let cols: u32 = 5;
    let count: u32 = if duration_sec < 300.0 {
        15
    } else if duration_sec < 1800.0 {
        25
    } else {
        35
    };
    let rows = (count + cols - 1) / cols;
    let thumb_w: u32 = 160;
    let thumb_h: u32 = 90;
    let interval_sec = duration_sec / (count as f64);

    let mut canvas = RgbaImage::new(cols * thumb_w, rows * thumb_h);
    let tmp_root = std::env::temp_dir().join(format!(
        "cinema-sprite-{}-{}",
        std::process::id(),
        safe_sprite_stem(item_id)
    ));

    let mut extracted = 0u32;
    for i in 0..count {
        let at = ((i as f64) + 0.5) * interval_sec;
        let frame_dir = tmp_root.join(format!("f{i}"));
        if let Ok(jpg) = cinema_adapters::thumbs::extract_frame(video, at, &frame_dir) {
            if let Ok(img) = image::open(&jpg) {
                let thumb = img
                    .resize_exact(thumb_w, thumb_h, FilterType::Triangle)
                    .to_rgba8();
                let x = (i % cols) * thumb_w;
                let y = (i / cols) * thumb_h;
                let _ = canvas.copy_from(&thumb, x, y);
                extracted += 1;
            }
        }
        let _ = std::fs::remove_dir_all(&frame_dir);
    }
    let _ = std::fs::remove_dir_all(&tmp_root);

    if extracted == 0 {
        return Err("抽帧失败，未能生成雪碧图".into());
    }

    let stem = safe_sprite_stem(item_id);
    let webp_path = sprites_dir.join(format!("{stem}.webp"));
    let meta_path = sprites_dir.join(format!("{stem}.json"));
    let mut buf = Cursor::new(Vec::new());
    image::DynamicImage::ImageRgba8(canvas)
        .write_to(&mut buf, ImageFormat::WebP)
        .map_err(|e| format!("编码雪碧图失败：{e}"))?;
    std::fs::write(&webp_path, buf.into_inner()).map_err(|e| e.to_string())?;

    let meta = SpriteMetaView {
        item_id: item_id.to_owned(),
        cols,
        rows,
        thumb_w,
        thumb_h,
        count,
        interval_sec,
        duration_sec,
    };
    let json = serde_json::to_string(&meta).map_err(|e| e.to_string())?;
    std::fs::write(&meta_path, json).map_err(|e| e.to_string())?;
    Ok(meta)
}

// ---------------------------------------------------------------------------
// 影院体检面板（Cinema Doctor）
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DoctorCheckView {
    pub(crate) id: String,
    pub(crate) title: String,
    /// `ok` | `warn` | `error`
    pub(crate) status: String,
    pub(crate) detail: String,
    pub(crate) action: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CinemaDoctorReportView {
    pub(crate) checks: Vec<DoctorCheckView>,
    pub(crate) data_dir: String,
    pub(crate) db_size_mb: f64,
    pub(crate) thumbs_count: usize,
    pub(crate) sprites_count: usize,
}

#[tauri::command]
pub(crate) async fn cinema_doctor_report(
    app: AppHandle,
) -> std::result::Result<CinemaDoctorReportView, String> {
    use tauri::Manager;
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        cinema_doctor_report_sync(&state)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn cinema_doctor_report_sync(
    state: &AppState,
) -> std::result::Result<CinemaDoctorReportView, String> {
    let root = data_dir()?;
    let mut checks = Vec::new();

    // 1. libmpv 与 GPU 硬解
    let mpv_ok = MpvLib::shared().is_ok();
    let hwdec = hwdec_mode();
    checks.push(DoctorCheckView {
        id: "libmpv".into(),
        title: "libmpv 播放内核与 GPU 硬件解码".into(),
        status: if mpv_ok && hwdec != "no" {
            "ok"
        } else if mpv_ok {
            "warn"
        } else {
            "error"
        }
        .into(),
        detail: if mpv_ok {
            format!("libmpv-2.dll 已加载 · 当前硬解模式：{hwdec}")
        } else {
            "未检测到 libmpv-2.dll，播放与抽帧功能不可用".into()
        },
        action: if !mpv_ok || hwdec == "no" {
            Some("privacy".into())
        } else {
            None
        },
    });

    // 2. 外部依赖工具（yt-dlp & cinema-asr）
    let ytdlp_ok = ytdlp_path().is_ok();
    let asr_bin_ok = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.join("cinema-asr.exe").is_file()))
        .unwrap_or(false);
    checks.push(DoctorCheckView {
        id: "sidecars".into(),
        title: "辅助工具（yt-dlp / cinema-asr）".into(),
        status: if ytdlp_ok && asr_bin_ok { "ok" } else { "warn" }.into(),
        detail: format!(
            "yt-dlp：{} · cinema-asr：{}",
            if ytdlp_ok { "就绪" } else { "缺失（在线站点解析受限）" },
            if asr_bin_ok { "就绪" } else { "缺失" }
        ),
        action: None,
    });

    // 3. SQLite 完整性与片库规模
    let db_path = root.join("cinema.db");
    let db_size_mb = std::fs::metadata(&db_path)
        .map(|m| (m.len() as f64) / (1024.0 * 1024.0))
        .unwrap_or(0.0);
    let (db_ok, item_count, llm_ready, pin_on, boss_key) = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let quick: String = db
            .conn()
            .query_row("PRAGMA quick_check", [], |r| r.get(0))
            .unwrap_or_else(|e| e.to_string());
        let count = MediaItemRepo::count(db.conn()).unwrap_or(0);
        let llm = llm_config_from(&db).ready();
        let pin = privacy::pin_enabled(&db);
        let boss = privacy::boss_key_shortcut(&db);
        (quick.eq_ignore_ascii_case("ok"), count, llm, pin, boss)
    };
    let thumbs_count = count_files(&root.join("thumbs"));
    let sprites_count = count_files(&root.join("sprites")) / 2;
    let posters_count = poster_dir().map(|p| count_files(&p)).unwrap_or(0);

    checks.push(DoctorCheckView {
        id: "sqlite".into(),
        title: "SQLite 数据库完整性与资产统计".into(),
        status: if db_ok { "ok" } else { "error" }.into(),
        detail: format!(
            "PRAGMA quick_check={} · 数据库 {:.1} MB · {} 部影片 · {} 张海报 · {} 张 WebP 缩略图 · {} 份进度雪碧图",
            if db_ok { "OK" } else { "异常" },
            db_size_mb,
            item_count,
            posters_count,
            thumbs_count,
            sprites_count
        ),
        action: None,
    });

    // 4. 系统代理与联网检索
    let proxy = cinema_adapters::websearch::detect_system_proxy();
    let ws_cfg = cinema_adapters::websearch::websearch_config();
    checks.push(DoctorCheckView {
        id: "network".into(),
        title: "网络代理与多引擎联网检索".into(),
        status: "ok".into(),
        detail: format!(
            "系统代理：{} · 联网引擎：{}",
            proxy.as_deref().unwrap_or("直连"),
            ws_cfg.engine
        ),
        action: Some("ai".into()),
    });

    // 5. AI GPU 实时字幕与大模型
    let ov = cinema_adapters::subtitle::local_asr_override();
    let models_ok = ov.model_path.as_deref().map(|p| Path::new(p).exists()).unwrap_or(false);
    let runtime_ok = asr_engine_dir()
        .ok()
        .map(|d| d.join("whisper-server.exe").is_file() || d.join("whisper-cli.exe").is_file())
        .unwrap_or(false)
        || ov.server_url.is_some();
    checks.push(DoctorCheckView {
        id: "ai".into(),
        title: "端侧 GPU 实时双语字幕与大模型".into(),
        status: if models_ok && runtime_ok && llm_ready {
            "ok"
        } else {
            "warn"
        }
        .into(),
        detail: format!(
            "Whisper 内核：{} · 语音模型：{} · LLM 语境翻译：{}",
            if runtime_ok { "就绪" } else { "未安装" },
            if models_ok { "已激活" } else { "未下载" },
            if llm_ready { "已配置" } else { "未配置" }
        ),
        action: Some("ai".into()),
    });

    // 6. 隐私安全态势
    checks.push(DoctorCheckView {
        id: "privacy".into(),
        title: "隐私护盾（凭据加密 / 老板键 / PIN 锁）".into(),
        status: if pin_on { "ok" } else { "warn" }.into(),
        detail: format!(
            "Windows 凭据管理器加密托管已开启 · 老板键：{boss_key} · PIN 应用锁：{}",
            if pin_on { "已开启" } else { "未开启" }
        ),
        action: Some("privacy".into()),
    });

    Ok(CinemaDoctorReportView {
        checks,
        data_dir: root.to_string_lossy().into_owned(),
        db_size_mb: (db_size_mb * 10.0).round() / 10.0,
        thumbs_count,
        sprites_count,
    })
}

/// 安全清理 360px WebP 缩略图缓存（不影响原图，访问时按需自动重建；后台线程执行不卡 UI）。
#[tauri::command]
pub(crate) async fn cinema_doctor_clear_thumbs() -> std::result::Result<usize, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let dir = data_dir()?.join("thumbs");
        if !dir.is_dir() {
            return Ok(0);
        }
        let mut removed = 0usize;
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if entry.path().is_file() && std::fs::remove_file(entry.path()).is_ok() {
                    removed += 1;
                }
            }
        }
        Ok(removed)
    })
    .await
    .map_err(|e| e.to_string())?
}

fn count_files(dir: &Path) -> usize {
    std::fs::read_dir(dir)
        .map(|rd| rd.flatten().filter(|e| e.path().is_file()).count())
        .unwrap_or(0)
}
