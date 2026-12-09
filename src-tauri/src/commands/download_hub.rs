//! Nior 全协议下载中心（Step 7）：
//! - 原生纯 Rust `librqbit` 异步 BitTorrent 引擎（零外部程序支持 `magnet:?` 与 `.torrent` 种子）
//! - 磁链/种子「边下边播」本地 HTTP Range 流媒体服务（直出 `libmpv` 秒播可拖拽）
//! - 纯 Rust HTTP/HTTPS 断点续传直链下载器
//! - `ed2k://` 协议结构化解析 + Alist 云端离线秒传（115/PikPak/夸克）+ 本机迅雷/协议客户端联动

use std::collections::{HashMap, HashSet};
use std::num::NonZeroU32;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use librqbit::api::{Api, ApiTorrentListOpts, TorrentIdOrHash};
use librqbit::http_api::{HttpApi, HttpApiOptions};
use librqbit::limits::LimitsConfig;
use librqbit::{AddTorrent, AddTorrentOptions, Session, SessionOptions};
use serde::Serialize;
use tauri::{AppHandle, Emitter, State};
use tauri_plugin_dialog::DialogExt;

use cinema_adapters::p2p_download::{
    download_http_with_progress, enrich_magnet_with_trackers, is_video_filename, parse_any_link,
    push_to_alist_offline, AlistOfflineConfig, LinkProtocol,
};
use cinema_app::import_service::{ImportService, ScanControl};
use cinema_domain::model::{ItemId, MediaItem, MediaSource, SourceId, SourceKind, SourceState};
use cinema_infra::repo::{MediaItemRepo, MediaSourceRepo};
use cinema_infra::subtitle_repo::SettingRepo;

use crate::commands::storage::{provider_for, resolve_data_dir, source_id_for};
use crate::privacy;
use crate::state::AppState;

const KEY_ALIST_ENDPOINT: &str = "alist_offline.endpoint";
const KEY_ALIST_TOKEN: &str = "alist_offline.token";
const KEY_ALIST_PATH: &str = "alist_offline.target_path";
const KEY_ALIST_TOOL: &str = "alist_offline.tool";

/// 视频专属下载目录（与元数据目录 / 其他下载完全分离、独立可配置）
const KEY_VIDEO_DL_DIR: &str = "video_download.dir";
const KEY_VIDEO_SPEED_KBPS: &str = "video_download.speed_limit_kbps";
const KEY_VIDEO_AUTO_IMPORT: &str = "video_download.auto_import";

/// 默认仅下载视频与字幕的正则过滤（自动跳过 .txt / .url / .html / .jpg / .exe / 广告图文）
const VIDEO_AND_SUB_REGEX: &str =
    r"(?i)\.(mp4|mkv|avi|mov|wmv|flv|webm|m4v|ts|m2ts|rmvb|mpg|mpeg|srt|ass|ssa|vtt|sub|idx)$";

/// 主视频体积阈值：当种子内存在 >= 15MB 的主视频时，自动剔除 < 15MB 的贴片宣传/Sample 小视频
const MAIN_VIDEO_MIN_BYTES: u64 = 15 * 1024 * 1024;

/// 预检种子文件清单（尚未写入磁盘前返回给前端供用户勾选）
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentInspectView {
    pub source: String,
    pub is_file_path: bool,
    pub name: String,
    pub info_hash: String,
    pub total_bytes: u64,
    pub files: Vec<TorrentFileItemView>,
}

fn is_promo_or_sample_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("sample")
        || lower.contains("宣传")
        || lower.contains("广告")
        || lower.contains("扫码")
        || lower.contains("trailer")
}

/// 智能默认勾选策略：
/// 1. 仅选中视频 + 字幕文件；
/// 2. 若种子内存在 >= 15MB 的主视频，自动排除 < 15MB 的广告贴片/Sample 视频；
/// 3. 若整个种子不含任何视频/字幕（例如纯压缩包），兜底全选。
fn compute_smart_default_indices(
    files: &[librqbit::api::TorrentDetailsResponseFile],
) -> Vec<usize> {
    let has_main_video = files
        .iter()
        .any(|f| is_video_filename(&f.name) && f.length >= MAIN_VIDEO_MIN_BYTES);

    let mut picked = Vec::new();
    for (idx, f) in files.iter().enumerate() {
        let is_vid = is_video_filename(&f.name);
        let is_sub = is_subtitle_filename(&f.name);
        if is_sub {
            picked.push(idx);
        } else if is_vid {
            if has_main_video && (f.length < MAIN_VIDEO_MIN_BYTES || is_promo_or_sample_name(&f.name))
            {
                continue;
            }
            picked.push(idx);
        }
    }
    if picked.is_empty() {
        (0..files.len()).collect()
    } else {
        picked
    }
}

struct BtRuntime {
    api: Arc<Api>,
    stream_port: u16,
    download_dir: PathBuf,
}

static BT_RUNTIME: OnceLock<tokio::sync::Mutex<Option<BtRuntime>>> = OnceLock::new();

fn bt_cell() -> &'static tokio::sync::Mutex<Option<BtRuntime>> {
    BT_RUNTIME.get_or_init(|| tokio::sync::Mutex::new(None))
}

#[derive(Clone)]
struct LocalTaskRecord {
    id: String,
    protocol: String,
    name: String,
    uri: String,
    state: String,
    downloaded_bytes: u64,
    total_bytes: Option<u64>,
    speed_bps: u64,
    dest_path: Option<String>,
    error: Option<String>,
    cancel: Arc<AtomicBool>,
}

static LOCAL_TASKS: OnceLock<Mutex<HashMap<String, LocalTaskRecord>>> = OnceLock::new();

fn local_tasks() -> &'static Mutex<HashMap<String, LocalTaskRecord>> {
    LOCAL_TASKS.get_or_init(|| Mutex::new(HashMap::new()))
}

fn default_bt_download_dir() -> Result<PathBuf, String> {
    let dir = resolve_data_dir()?.join("video_downloads");
    std::fs::create_dir_all(&dir).map_err(|e| format!("创建视频下载目录失败：{e}"))?;
    Ok(dir)
}

fn resolve_video_download_dir(db: &cinema_infra::db::Database) -> Result<PathBuf, String> {
    if let Some(custom) = SettingRepo::get(db.conn(), KEY_VIDEO_DL_DIR)
        .ok()
        .flatten()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        let p = PathBuf::from(custom);
        std::fs::create_dir_all(&p).map_err(|e| format!("无法访问视频下载目录 {}: {e}", p.display()))?;
        return Ok(p);
    }
    default_bt_download_dir()
}

fn read_speed_limit_kbps(db: &cinema_infra::db::Database) -> u32 {
    SettingRepo::get(db.conn(), KEY_VIDEO_SPEED_KBPS)
        .ok()
        .flatten()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0)
}

fn read_auto_import(db: &cinema_infra::db::Database) -> bool {
    SettingRepo::get(db.conn(), KEY_VIDEO_AUTO_IMPORT)
        .ok()
        .flatten()
        .map(|s| s.trim() == "1" || s.trim().eq_ignore_ascii_case("true"))
        .unwrap_or(true)
}

fn kbps_to_nonzero_bps(kbps: u32) -> Option<NonZeroU32> {
    if kbps == 0 {
        None
    } else {
        NonZeroU32::new(kbps.saturating_mul(1024))
    }
}

async fn ensure_bt_runtime_with(
    base_dir: PathBuf,
    speed_limit_kbps: u32,
) -> Result<(Arc<Api>, u16, PathBuf), String> {
    let mut guard = bt_cell().lock().await;
    if let Some(rt) = guard.as_ref() {
        rt.api
            .session()
            .ratelimits
            .set_download_bps(kbps_to_nonzero_bps(speed_limit_kbps));
        return Ok((rt.api.clone(), rt.stream_port, rt.download_dir.clone()));
    }

    std::fs::create_dir_all(&base_dir).map_err(|e| format!("创建视频下载目录失败：{e}"))?;
    let mut opts = SessionOptions::default();
    opts.fastresume = true;
    opts.persistence = None;
    opts.ratelimits = LimitsConfig {
        download_bps: kbps_to_nonzero_bps(speed_limit_kbps),
        upload_bps: None,
    };

    let session = Session::new_with_opts(base_dir.clone(), opts)
        .await
        .map_err(|e| format!("初始化原生 BT 引擎失败：{e}"))?;
    let api = Arc::new(Api::new(session, None, None));

    // 启动仅限本机 127.0.0.1 的 HTTP Range 流媒体服务，实现「磁链/种子边下边播」
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("启动 BT 流媒体端口失败：{e}"))?;
    let port = listener
        .local_addr()
        .map_err(|e| format!("读取 BT 流媒体端口失败：{e}"))?
        .port();

    let http_api = HttpApi::new(
        (*api).clone(),
        Some(HttpApiOptions {
            read_only: true,
            basic_auth: None,
        }),
    );
    tokio::spawn(async move {
        let _ = http_api.make_http_api_and_run(listener, None).await;
    });

    *guard = Some(BtRuntime {
        api: api.clone(),
        stream_port: port,
        download_dir: base_dir.clone(),
    });
    Ok((api, port, base_dir))
}

async fn ensure_bt_runtime() -> Result<(Arc<Api>, u16, PathBuf), String> {
    let dl_dir = default_bt_download_dir()?;
    ensure_bt_runtime_with(dl_dir, 0).await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ParsedLinkView {
    pub(crate) protocol: String,
    pub(crate) raw_uri: String,
    pub(crate) display_name: String,
    pub(crate) size_bytes: Option<u64>,
    pub(crate) hash: Option<String>,
    pub(crate) is_video_likely: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UnifiedDownloadTaskView {
    pub(crate) id: String,
    pub(crate) engine: String,
    pub(crate) protocol: String,
    pub(crate) name: String,
    pub(crate) state: String,
    pub(crate) progress: f64,
    pub(crate) downloaded_bytes: u64,
    pub(crate) total_bytes: u64,
    pub(crate) speed_bps: u64,
    pub(crate) peers: u32,
    pub(crate) can_stream: bool,
    pub(crate) stream_url: Option<String>,
    pub(crate) dest_path: Option<String>,
    pub(crate) raw_uri: Option<String>,
    pub(crate) error: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AlistSettingsView {
    pub(crate) endpoint: String,
    pub(crate) has_token: bool,
    pub(crate) target_path: String,
    pub(crate) tool: String,
    pub(crate) download_dir: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BtStreamPlayView {
    pub(crate) item_id: String,
    pub(crate) title: String,
    pub(crate) stream_url: String,
}

/// 批量解析粘贴板中的混合链接（magnet / .torrent / ed2k / http）。
#[tauri::command]
pub(crate) fn dl_parse_links(raw_text: String) -> Vec<ParsedLinkView> {
    raw_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(|line| {
            let p = parse_any_link(line);
            ParsedLinkView {
                protocol: p.protocol.as_str().to_string(),
                raw_uri: p.raw_uri,
                display_name: p.display_name,
                size_bytes: p.size_bytes,
                hash: p.hash,
                is_video_likely: p.is_video_likely,
            }
        })
        .collect()
}

/// 提交多行混合链接到最合适的下载引擎（原生 BT / HTTP / Alist 离线 / ED2K 队列）。
///
/// `video_only` 默认开启 (`true`)：BT/磁链自动过滤掉 .txt/.url/.html/.jpg/广告贴片等垃圾文件，
/// 仅下载主视频与字幕文件（避免默认下载种子内所有无关内容）。
#[tauri::command]
pub(crate) async fn dl_submit_links(
    state: State<'_, AppState>,
    raw_text: String,
    prefer_alist: Option<bool>,
    video_only: Option<bool>,
) -> Result<String, String> {
    let only_video_sub = video_only.unwrap_or(true);
    let lines: Vec<String> = raw_text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect();
    if lines.is_empty() {
        return Err("请至少粘贴一条磁链、ed2k 或直链地址".into());
    }

    let (alist_cfg, video_dir, speed_kbps) = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        (
            load_alist_config(&db),
            resolve_video_download_dir(&db)?,
            read_speed_limit_kbps(&db),
        )
    };
    let use_alist_first = prefer_alist.unwrap_or(false) && !alist_cfg.endpoint.is_empty();

    let mut bt_added = 0usize;
    let mut http_added = 0usize;
    let mut alist_uris: Vec<String> = Vec::new();
    let mut ed2k_queued = 0usize;

    for raw in lines {
        let parsed = parse_any_link(&raw);
        if use_alist_first
            && matches!(
                parsed.protocol,
                LinkProtocol::Ed2k | LinkProtocol::Magnet | LinkProtocol::Http
            )
        {
            alist_uris.push(raw);
            continue;
        }

        match parsed.protocol {
            LinkProtocol::Magnet => {
                let (api, _, _) = ensure_bt_runtime_with(video_dir.clone(), speed_kbps).await?;
                let enriched = enrich_magnet_with_trackers(&raw);
                let mut opts = AddTorrentOptions::default();
                opts.overwrite = true;
                opts.output_folder = Some(video_dir.to_string_lossy().into_owned());
                if only_video_sub {
                    opts.only_files_regex = Some(VIDEO_AND_SUB_REGEX.to_string());
                }
                let res = api
                    .api_add_torrent(AddTorrent::from_url(enriched.clone()), Some(opts))
                    .await;
                if let Err(err) = res {
                    if only_video_sub {
                        // 若该种子不含任何视频/字幕文件，回退为不限正则兜底添加
                        let mut fallback = AddTorrentOptions::default();
                        fallback.overwrite = true;
                        fallback.output_folder = Some(video_dir.to_string_lossy().into_owned());
                        api.api_add_torrent(AddTorrent::from_url(enriched), Some(fallback))
                            .await
                            .map_err(|e| format!("添加磁链失败：{e}（{err}）"))?;
                    } else {
                        return Err(format!("添加磁链失败：{err}"));
                    }
                }
                bt_added += 1;
            }
            LinkProtocol::Torrent => {
                let bytes = std::fs::read(&raw).map_err(|e| format!("读取 .torrent 文件失败：{e}"))?;
                let (api, _, _) = ensure_bt_runtime_with(video_dir.clone(), speed_kbps).await?;
                let smart_indices = if only_video_sub {
                    let mut inspect_opts = AddTorrentOptions::default();
                    inspect_opts.list_only = true;
                    api.api_add_torrent(AddTorrent::from_bytes(bytes.clone()), Some(inspect_opts))
                        .await
                        .ok()
                        .and_then(|resp| resp.details.files)
                        .map(|files| compute_smart_default_indices(&files))
                } else {
                    None
                };
                let mut opts = AddTorrentOptions::default();
                opts.overwrite = true;
                opts.output_folder = Some(video_dir.to_string_lossy().into_owned());
                if let Some(indices) = smart_indices {
                    opts.only_files = Some(indices);
                } else if only_video_sub {
                    opts.only_files_regex = Some(VIDEO_AND_SUB_REGEX.to_string());
                }
                api.api_add_torrent(AddTorrent::from_bytes(bytes), Some(opts))
                    .await
                    .map_err(|e| format!("解析 .torrent 种子失败：{e}"))?;
                bt_added += 1;
            }
            LinkProtocol::Http => {
                let dl_dir = video_dir.clone();
                let id = format!("http-{}", cinema_infra::now_ms());
                let cancel = Arc::new(AtomicBool::new(false));
                let rec = LocalTaskRecord {
                    id: id.clone(),
                    protocol: "http".into(),
                    name: parsed.display_name.clone(),
                    uri: raw.clone(),
                    state: "downloading".into(),
                    downloaded_bytes: 0,
                    total_bytes: parsed.size_bytes,
                    speed_bps: 0,
                    dest_path: None,
                    error: None,
                    cancel: cancel.clone(),
                };
                if let Ok(mut map) = local_tasks().lock() {
                    map.insert(id.clone(), rec);
                }
                let id_bg = id.clone();
                let name_bg = parsed.display_name;
                std::thread::spawn(move || {
                    let res = download_http_with_progress(
                        &raw,
                        &dl_dir,
                        &name_bg,
                        cancel,
                        |done, total, speed| {
                            if let Ok(mut map) = local_tasks().lock() {
                                if let Some(t) = map.get_mut(&id_bg) {
                                    t.downloaded_bytes = done;
                                    t.total_bytes = total;
                                    t.speed_bps = speed;
                                }
                            }
                        },
                    );
                    if let Ok(mut map) = local_tasks().lock() {
                        if let Some(t) = map.get_mut(&id_bg) {
                            match res {
                                Ok(path) => {
                                    t.state = "done".into();
                                    t.speed_bps = 0;
                                    t.dest_path = Some(path.to_string_lossy().into_owned());
                                }
                                Err(err) => {
                                    t.state = "error".into();
                                    t.speed_bps = 0;
                                    t.error = Some(err);
                                }
                            }
                        }
                    }
                });
                http_added += 1;
            }
            LinkProtocol::Ed2k => {
                if !alist_cfg.endpoint.is_empty() {
                    alist_uris.push(raw);
                } else {
                    let id = format!("ed2k-{}", cinema_infra::now_ms() + ed2k_queued as i64);
                    let rec = LocalTaskRecord {
                        id: id.clone(),
                        protocol: "ed2k".into(),
                        name: parsed.display_name,
                        uri: raw,
                        state: "ed2k_ready".into(),
                        downloaded_bytes: 0,
                        total_bytes: parsed.size_bytes,
                        speed_bps: 0,
                        dest_path: None,
                        error: Some("ED2K 可一键唤起本机迅雷/aMule，或在「云端离线」配置 Alist 秒传".into()),
                        cancel: Arc::new(AtomicBool::new(false)),
                    };
                    if let Ok(mut map) = local_tasks().lock() {
                        map.insert(id, rec);
                    }
                    ed2k_queued += 1;
                }
            }
            LinkProtocol::Unknown => {
                return Err(format!("暂不支持该链接格式：{}", parsed.display_name));
            }
        }
    }

    let mut summary = Vec::new();
    if bt_added > 0 {
        summary.push(format!("原生 BT 已开始 {bt_added} 个任务"));
    }
    if http_added > 0 {
        summary.push(format!("直链已开始 {http_added} 个任务"));
    }
    if !alist_uris.is_empty() {
        let msg = tauri::async_runtime::spawn_blocking(move || {
            push_to_alist_offline(&alist_cfg, &alist_uris)
        })
        .await
        .map_err(|e| format!("Alist 提交任务异常：{e}"))??;
        summary.push(msg);
    }
    if ed2k_queued > 0 {
        summary.push(format!("已解析 {ed2k_queued} 条 ED2K 链接（可点「唤起迅雷」或配 Alist 离线）"));
    }

    Ok(summary.join(" · "))
}

/// 弹出原生文件选择器导入本地 `.torrent` 种子文件并立即开下（默认仅下视频与字幕）。
#[tauri::command]
pub(crate) async fn dl_pick_and_add_torrent(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<String, String> {
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("选择 .torrent 种子文件")
            .add_filter("BitTorrent 种子", &["torrent"])
            .blocking_pick_file()
    })
    .await
    .map_err(|e| format!("打开种子文件选择器失败：{e}"))?;

    let Some(file) = picked else {
        return Ok(String::new());
    };
    let path = file
        .into_path()
        .map_err(|_| "仅支持本地种子路径".to_string())?;
    dl_submit_links(state, path.to_string_lossy().into_owned(), Some(false), Some(true)).await
}

/// 下载前预检磁链或 `.torrent` 种子内的完整文件清单（`list_only: true`，零落盘、不开始下载），
/// 并默认仅预选「主视频 + 字幕」，自动取消勾选广告图文/TXT/Sample 贴片。
#[tauri::command]
pub(crate) async fn dl_inspect_torrent(
    state: State<'_, AppState>,
    source: String,
    is_file_path: bool,
) -> Result<TorrentInspectView, String> {
    let trimmed = source.trim().to_string();
    if trimmed.is_empty() {
        return Err("请先输入磁链地址或选择 .torrent 文件".into());
    }
    let (video_dir, speed_kbps) = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        (resolve_video_download_dir(&db)?, read_speed_limit_kbps(&db))
    };
    let (api, _, _) = ensure_bt_runtime_with(video_dir, speed_kbps).await?;

    let mut opts = AddTorrentOptions::default();
    opts.list_only = true;

    let resp = if is_file_path {
        let bytes = std::fs::read(&trimmed).map_err(|e| format!("读取 .torrent 文件失败：{e}"))?;
        api.api_add_torrent(AddTorrent::from_bytes(bytes), Some(opts))
            .await
            .map_err(|e| format!("解析种子文件清单失败：{e}"))?
    } else {
        let enriched = enrich_magnet_with_trackers(&trimmed);
        tokio::time::timeout(
            std::time::Duration::from_secs(25),
            api.api_add_torrent(AddTorrent::from_url(enriched), Some(opts)),
        )
        .await
        .map_err(|_| "磁链元数据拉取超时（25s），节点较少，可直接点击「开始下载」并在队列中随时选文件".to_string())?
        .map_err(|e| format!("解析磁链元数据失败：{e}"))?
    };

    let raw_files = resp.details.files.unwrap_or_default();
    let smart_set: HashSet<usize> = compute_smart_default_indices(&raw_files).into_iter().collect();
    let total_bytes: u64 = raw_files.iter().map(|f| f.length).sum();
    let files = raw_files
        .into_iter()
        .enumerate()
        .map(|(index, f)| {
            let is_video = is_video_filename(&f.name);
            let is_subtitle = is_subtitle_filename(&f.name);
            TorrentFileItemView {
                index,
                name: f.name,
                length: f.length,
                included: smart_set.contains(&index),
                is_video,
                is_subtitle,
            }
        })
        .collect();

    Ok(TorrentInspectView {
        source: trimmed,
        is_file_path,
        name: resp
            .details
            .name
            .unwrap_or_else(|| format!("Torrent {}", &resp.details.info_hash[..8.min(resp.details.info_hash.len())])),
        info_hash: resp.details.info_hash,
        total_bytes,
        files,
    })
}

/// 弹出原生文件选择器选取 `.torrent` 并立即解析其文件清单（不直接开下，先给用户确认勾选）。
#[tauri::command]
pub(crate) async fn dl_pick_torrent_for_inspect(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<TorrentInspectView>, String> {
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("选择 .torrent 种子文件（先预览选文件）")
            .add_filter("BitTorrent 种子", &["torrent"])
            .blocking_pick_file()
    })
    .await
    .map_err(|e| format!("打开种子文件选择器失败：{e}"))?;

    let Some(file) = picked else {
        return Ok(None);
    };
    let path = file
        .into_path()
        .map_err(|_| "仅支持本地种子路径".to_string())?;
    let inspected = dl_inspect_torrent(state, path.to_string_lossy().into_owned(), true).await?;
    Ok(Some(inspected))
}

/// 按用户确认勾选的文件索引启动 BT / 磁链下载（精确落盘至视频下载目录，绝不下载未勾选的垃圾文件）。
#[tauri::command]
pub(crate) async fn dl_submit_bt_with_files(
    state: State<'_, AppState>,
    source: String,
    is_file_path: bool,
    only_files: Vec<usize>,
) -> Result<String, String> {
    if only_files.is_empty() {
        return Err("请至少勾选 1 个要下载的文件".into());
    }
    let (video_dir, speed_kbps) = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        (resolve_video_download_dir(&db)?, read_speed_limit_kbps(&db))
    };
    let (api, _, _) = ensure_bt_runtime_with(video_dir.clone(), speed_kbps).await?;

    let count = only_files.len();
    let mut opts = AddTorrentOptions::default();
    opts.overwrite = true;
    opts.output_folder = Some(video_dir.to_string_lossy().into_owned());
    opts.only_files = Some(only_files);

    if is_file_path {
        let bytes = std::fs::read(source.trim()).map_err(|e| format!("读取 .torrent 文件失败：{e}"))?;
        api.api_add_torrent(AddTorrent::from_bytes(bytes), Some(opts))
            .await
            .map_err(|e| format!("添加种子任务失败：{e}"))?;
    } else {
        let enriched = enrich_magnet_with_trackers(source.trim());
        api.api_add_torrent(AddTorrent::from_url(enriched), Some(opts))
            .await
            .map_err(|e| format!("添加磁链任务失败：{e}"))?;
    }
    Ok(format!("已开始精准下载（仅下载已选 {count} 个文件）"))
}

/// 已经触发过「下载完成自动入库」的任务集合，避免轮询重复扫描。
fn auto_imported_ids() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(|| Mutex::new(HashSet::new()))
}

fn maybe_trigger_auto_import(app: &AppHandle, state: &AppState, task_key: &str, task_name: &str) {
    let should_run = {
        let Ok(mut set) = auto_imported_ids().lock() else {
            return;
        };
        set.insert(task_key.to_owned())
    };
    if !should_run {
        return;
    }
    let auto_on = state
        .db
        .lock()
        .ok()
        .map(|db| read_auto_import(&db))
        .unwrap_or(false);
    if !auto_on {
        return;
    }
    let db_arc = Arc::clone(&state.db);
    let store = Arc::clone(&state.store);
    let prober = state.prober.clone();
    let downloads = Arc::clone(&state.downloads);
    let app_bg = app.clone();
    let name_owned = task_name.to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        let Ok(dir) = db_arc.lock().ok().and_then(|db| resolve_video_download_dir(&db).ok()).ok_or(()) else {
            return;
        };
        let dir_str = dir.to_string_lossy().into_owned();
        let sid = source_id_for(&dir_str);
        let src = MediaSource {
            id: sid,
            kind: SourceKind::LocalFolder,
            name: "Nior 视频下载".into(),
            location: dir_str,
            exclude_rules: None,
            state: SourceState::Idle,
            last_scan_at: Some(cinema_infra::now_ms()),
        };
        if let Ok(db) = db_arc.lock() {
            let _ = MediaSourceRepo::upsert(db.conn(), &src);
        }
        if let Ok(provider) = provider_for(&src, prober.as_ref(), &downloads) {
            if let Ok(report) = ImportService::import_with(
                store.as_ref(),
                provider.as_ref(),
                &src,
                &ScanControl::default(),
            ) {
                let _ = app_bg.emit(
                    "cinema://auto-imported",
                    serde_json::json!({ "name": name_owned, "stored": report.stored }),
                );
            }
        }
    });
}

/// 列出所有下载任务（原生 librqbit BT 任务 + HTTP 直链 + ED2K 队列）。
#[tauri::command]
pub(crate) async fn dl_list_tasks(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Vec<UnifiedDownloadTaskView>, String> {
    let mut out = Vec::new();

    // 1. 原生 librqbit BT 任务（若尚未初始化则返回空，绝不拖慢首次打开）
    let bt_opt = {
        let guard = bt_cell().lock().await;
        guard
            .as_ref()
            .map(|rt| (rt.api.clone(), rt.stream_port))
    };

    if let Some((api, port)) = bt_opt {
        let list = api.api_torrent_list_ext(ApiTorrentListOpts { with_stats: true });
        for t in list.torrents {
            let tid = match t.id {
                Some(i) => i,
                None => continue,
            };
            let stats = t.stats;
            let (state_str, prog_bytes, total_bytes, speed_bps, peers, err) = match &stats {
                Some(s) => {
                    let st = if s.finished {
                        "done".to_string()
                    } else {
                        s.state.to_string()
                    };
                    let spd = s
                        .live
                        .as_ref()
                        .map(|l| (l.download_speed.mbps * 1_000_000.0 / 8.0) as u64)
                        .unwrap_or(0);
                    let p = s
                        .live
                        .as_ref()
                        .map(|l| l.snapshot.peer_stats.live as u32)
                        .unwrap_or(0);
                    (st, s.progress_bytes, s.total_bytes, spd, p, s.error.clone())
                }
                None => ("initializing".into(), 0, 0, 0, 0, None),
            };
            let progress = if total_bytes > 0 {
                ((prog_bytes as f64 / total_bytes as f64) * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            };

            // 找出种子内已勾选的最大视频文件，生成「边下边播」HTTP Range 串流地址
            let best_video_idx = api
                .api_torrent_details(TorrentIdOrHash::Id(tid))
                .ok()
                .and_then(|det| det.files)
                .and_then(|files| {
                    files
                        .iter()
                        .enumerate()
                        .filter(|(_, f)| f.included && is_video_filename(&f.name))
                        .max_by_key(|(_, f)| f.length)
                        .or_else(|| {
                            files
                                .iter()
                                .enumerate()
                                .filter(|(_, f)| is_video_filename(&f.name))
                                .max_by_key(|(_, f)| f.length)
                        })
                        .or_else(|| files.iter().enumerate().max_by_key(|(_, f)| f.length))
                        .map(|(idx, _)| idx)
                });
            let stream_url = best_video_idx
                .map(|fidx| format!("http://127.0.0.1:{port}/torrents/{tid}/stream/{fidx}"));

            let task_id_str = format!("bt-{tid}");
            let task_name = t.name.unwrap_or_else(|| format!("Torrent #{tid}"));
            if state_str == "done" {
                maybe_trigger_auto_import(&app, &state, &task_id_str, &task_name);
            }
            out.push(UnifiedDownloadTaskView {
                id: task_id_str,
                engine: "librqbit".into(),
                protocol: "magnet".into(),
                name: task_name,
                state: state_str,
                progress,
                downloaded_bytes: prog_bytes,
                total_bytes,
                speed_bps,
                peers,
                can_stream: stream_url.is_some(),
                stream_url,
                dest_path: Some(t.output_folder),
                raw_uri: None,
                error: err,
            });
        }
    }

    // 2. 本地 HTTP & ED2K 任务
    if let Ok(map) = local_tasks().lock() {
        for rec in map.values() {
            let total = rec.total_bytes.unwrap_or(0);
            let progress = if rec.state == "done" {
                100.0
            } else if total > 0 {
                ((rec.downloaded_bytes as f64 / total as f64) * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            };
            out.push(UnifiedDownloadTaskView {
                id: rec.id.clone(),
                engine: if rec.protocol == "ed2k" { "ed2k".into() } else { "http".into() },
                protocol: rec.protocol.clone(),
                name: rec.name.clone(),
                state: rec.state.clone(),
                progress,
                downloaded_bytes: rec.downloaded_bytes,
                total_bytes: total,
                speed_bps: rec.speed_bps,
                peers: 0,
                can_stream: false,
                stream_url: None,
                dest_path: rec.dest_path.clone(),
                raw_uri: Some(rec.uri.clone()),
                error: rec.error.clone(),
            });
        }
    }

    Ok(out)
}

/// 控制下载任务：`pause` / `resume` / `delete` / `open_folder`。
#[tauri::command]
pub(crate) async fn dl_task_action(task_id: String, action: String) -> Result<(), String> {
    if let Some(id_str) = task_id.strip_prefix("bt-") {
        let tid: usize = id_str.parse().map_err(|_| "无效的 BT 任务 ID".to_string())?;
        let (api, _, dl_dir) = ensure_bt_runtime().await?;
        let idx = TorrentIdOrHash::Id(tid);
        match action.as_str() {
            "pause" => {
                api.api_torrent_action_pause(idx)
                    .await
                    .map_err(|e| format!("暂停失败：{e}"))?;
            }
            "resume" => {
                api.api_torrent_action_start(idx)
                    .await
                    .map_err(|e| format!("恢复失败：{e}"))?;
            }
            "delete" => {
                api.api_torrent_action_delete(idx)
                    .await
                    .map_err(|e| format!("删除任务失败：{e}"))?;
            }
            "forget" => {
                api.api_torrent_action_forget(idx)
                    .await
                    .map_err(|e| format!("移除记录失败：{e}"))?;
            }
            "open_folder" => {
                let _ = std::process::Command::new("explorer")
                    .arg(dl_dir)
                    .spawn();
            }
            _ => return Err(format!("未知任务操作：{action}")),
        }
        return Ok(());
    }

    if let Ok(mut map) = local_tasks().lock() {
        match action.as_str() {
            "pause" | "delete" | "forget" => {
                if let Some(rec) = map.remove(&task_id) {
                    rec.cancel.store(true, Ordering::Relaxed);
                }
            }
            "open_folder" => {
                let dir = default_bt_download_dir()?;
                let _ = std::process::Command::new("explorer").arg(dir).spawn();
            }
            _ => {}
        }
    }
    Ok(())
}

/// 「磁链/种子边下边播」：登记一个 DirectUrl 播放条目，直接把 librqbit 本地 Range 流喂给 libmpv！
#[tauri::command]
pub(crate) async fn dl_play_bt_stream(
    state: State<'_, AppState>,
    task_id: String,
) -> Result<BtStreamPlayView, String> {
    let tid: usize = task_id
        .strip_prefix("bt-")
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "仅 BT/磁链任务支持原生边下边播".to_string())?;

    let (api, port, _) = ensure_bt_runtime().await?;
    let det = api
        .api_torrent_details(TorrentIdOrHash::Id(tid))
        .map_err(|e| format!("获取种子文件信息失败：{e}"))?;
    let files = det
        .files
        .ok_or_else(|| "正在解析种子元数据，请等待 2~3 秒后重试边下边播".to_string())?;
    let (file_idx, file_info) = files
        .iter()
        .enumerate()
        .filter(|(_, f)| is_video_filename(&f.name))
        .max_by_key(|(_, f)| f.length)
        .or_else(|| files.iter().enumerate().max_by_key(|(_, f)| f.length))
        .ok_or_else(|| "种子内未找到可播放文件".to_string())?;

    let stream_url = format!("http://127.0.0.1:{port}/torrents/{tid}/stream/{file_idx}");
    let title = det.name.unwrap_or_else(|| file_info.name.clone());
    let sid = SourceId("nior-bt-stream".into());
    let item_id = ItemId(format!("bt-stream-{}-{file_idx}", det.info_hash));

    {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        MediaSourceRepo::upsert(
            db.conn(),
            &MediaSource {
                id: sid.clone(),
                kind: SourceKind::DirectUrl,
                name: "BT 边下边播".into(),
                location: format!("http://127.0.0.1:{port}"),
                exclude_rules: None,
                state: SourceState::Idle,
                last_scan_at: Some(cinema_infra::now_ms()),
            },
        )
        .map_err(|e| e.to_string())?;

        let mut item = MediaItem::pending_fill(item_id.clone(), sid, title.clone());
        item.stable_key = format!("bt-stream|{}|{file_idx}", det.info_hash);
        item.url = Some(stream_url.clone());
        MediaItemRepo::upsert(db.conn(), &item).map_err(|e| e.to_string())?;
    }

    Ok(BtStreamPlayView {
        item_id: item_id.as_str().to_string(),
        title,
        stream_url,
    })
}

/// 一键唤起本机已关联 `ed2k://` / `magnet:?` 协议的客户端（如迅雷 / aMule）。
#[tauri::command]
pub(crate) fn dl_open_external_uri(uri: String) -> Result<(), String> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return Err("链接为空".into());
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("cmd")
            .args(["/C", "start", "", trimmed])
            .spawn()
            .map_err(|e| format!("无法唤起外部下载客户端：{e}"))?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = trimmed;
    }
    Ok(())
}

fn load_alist_config(db: &cinema_infra::db::Database) -> AlistOfflineConfig {
    let get = |k: &str| {
        SettingRepo::get(db.conn(), k)
            .ok()
            .flatten()
            .unwrap_or_default()
    };
    AlistOfflineConfig {
        endpoint: get(KEY_ALIST_ENDPOINT),
        token: privacy::read_secret(db, KEY_ALIST_TOKEN),
        target_path: get(KEY_ALIST_PATH),
        tool: get(KEY_ALIST_TOOL),
    }
}

#[tauri::command]
pub(crate) fn dl_alist_settings(state: State<'_, AppState>) -> Result<AlistSettingsView, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let cfg = load_alist_config(&db);
    let download_dir = default_bt_download_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_default();
    Ok(AlistSettingsView {
        endpoint: cfg.endpoint,
        has_token: !cfg.token.is_empty(),
        target_path: if cfg.target_path.is_empty() {
            "/Downloads".into()
        } else {
            cfg.target_path
        },
        tool: if cfg.tool.is_empty() {
            "SimpleHttp".into()
        } else {
            cfg.tool
        },
        download_dir,
    })
}

#[tauri::command]
pub(crate) fn dl_save_alist_settings(
    state: State<'_, AppState>,
    endpoint: String,
    token: String,
    target_path: String,
    tool: String,
) -> Result<AlistSettingsView, String> {
    {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        SettingRepo::set(db.conn(), KEY_ALIST_ENDPOINT, endpoint.trim()).map_err(|e| e.to_string())?;
        SettingRepo::set(db.conn(), KEY_ALIST_PATH, target_path.trim()).map_err(|e| e.to_string())?;
        SettingRepo::set(db.conn(), KEY_ALIST_TOOL, tool.trim()).map_err(|e| e.to_string())?;
        if !token.trim().is_empty() {
            privacy::write_secret(&db, KEY_ALIST_TOKEN, token.trim())?;
        }
    }
    dl_alist_settings(state)
}

// ---------------------------------------------------------------------------
// 独立视频下载目录、实时限速、种子内选文件下载与一键扫描入库
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct VideoDownloadSettingsView {
    pub(crate) video_dir: String,
    pub(crate) speed_limit_kbps: u32,
    pub(crate) auto_import: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TorrentFileItemView {
    pub(crate) index: usize,
    pub(crate) name: String,
    pub(crate) length: u64,
    pub(crate) included: bool,
    pub(crate) is_video: bool,
    pub(crate) is_subtitle: bool,
}

fn is_subtitle_filename(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [".srt", ".ass", ".ssa", ".vtt", ".sub", ".sup"]
        .iter()
        .any(|ext| lower.ends_with(ext))
}

#[tauri::command]
pub(crate) fn dl_video_settings(
    state: State<'_, AppState>,
) -> Result<VideoDownloadSettingsView, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let dir = resolve_video_download_dir(&db)?;
    Ok(VideoDownloadSettingsView {
        video_dir: dir.to_string_lossy().into_owned(),
        speed_limit_kbps: read_speed_limit_kbps(&db),
        auto_import: read_auto_import(&db),
    })
}

#[tauri::command]
pub(crate) async fn dl_pick_video_download_dir(
    app: AppHandle,
    state: State<'_, AppState>,
) -> Result<Option<VideoDownloadSettingsView>, String> {
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("选择 Nior 视频专属下载目录（与元数据目录独立）")
            .blocking_pick_folder()
    })
    .await
    .map_err(|e| format!("打开文件夹选择器失败：{e}"))?;

    let Some(folder) = picked else {
        return Ok(None);
    };
    let path = folder
        .into_path()
        .map_err(|_| "仅支持本机磁盘目录".to_string())?;
    let path_str = path.to_string_lossy().into_owned();

    let (kbps, auto_imp) = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        SettingRepo::set(db.conn(), KEY_VIDEO_DL_DIR, &path_str).map_err(|e| e.to_string())?;
        (read_speed_limit_kbps(&db), read_auto_import(&db))
    };
    Ok(Some(VideoDownloadSettingsView {
        video_dir: path_str,
        speed_limit_kbps: kbps,
        auto_import: auto_imp,
    }))
}

#[tauri::command]
pub(crate) async fn dl_save_video_settings(
    state: State<'_, AppState>,
    video_dir: String,
    speed_limit_kbps: u32,
    auto_import: bool,
) -> Result<VideoDownloadSettingsView, String> {
    let clean_dir = video_dir.trim().to_string();
    if !clean_dir.is_empty() {
        std::fs::create_dir_all(&clean_dir)
            .map_err(|e| format!("无法创建视频下载目录 {clean_dir}: {e}"))?;
    }
    {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        if !clean_dir.is_empty() {
            SettingRepo::set(db.conn(), KEY_VIDEO_DL_DIR, &clean_dir)
                .map_err(|e| e.to_string())?;
        }
        SettingRepo::set(db.conn(), KEY_VIDEO_SPEED_KBPS, &speed_limit_kbps.to_string())
            .map_err(|e| e.to_string())?;
        SettingRepo::set(
            db.conn(),
            KEY_VIDEO_AUTO_IMPORT,
            if auto_import { "1" } else { "0" },
        )
        .map_err(|e| e.to_string())?;
    }

    // 实时热更新运行中 BT 会话限速（无需重启任何任务！）
    let guard = bt_cell().lock().await;
    if let Some(rt) = guard.as_ref() {
        rt.api
            .session()
            .ratelimits
            .set_download_bps(kbps_to_nonzero_bps(speed_limit_kbps));
    }
    drop(guard);

    dl_video_settings(state)
}

/// 获取指定 BT/磁链任务内的全部文件列表（供用户勾选只下视频与字幕，过滤广告图/垃圾文本）。
#[tauri::command]
pub(crate) async fn dl_torrent_files(task_id: String) -> Result<Vec<TorrentFileItemView>, String> {
    let tid: usize = task_id
        .strip_prefix("bt-")
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "仅 BT/磁链任务支持选文件下载".to_string())?;

    let (api, _, _) = ensure_bt_runtime().await?;
    let det = api
        .api_torrent_details(TorrentIdOrHash::Id(tid))
        .map_err(|e| format!("读取种子文件清单失败：{e}"))?;
    let files = det
        .files
        .ok_or_else(|| "正在获取种子元数据，请稍等 2 秒再试".to_string())?;

    Ok(files
        .into_iter()
        .enumerate()
        .map(|(idx, f)| TorrentFileItemView {
            index: idx,
            is_video: is_video_filename(&f.name),
            is_subtitle: is_subtitle_filename(&f.name),
            name: f.name,
            length: f.length,
            included: f.included,
        })
        .collect())
}

/// 更新 BT/磁链任务中勾选下载的文件下标集合（`only_files`）。
#[tauri::command]
pub(crate) async fn dl_update_torrent_files(
    task_id: String,
    only_files: Vec<usize>,
) -> Result<usize, String> {
    if only_files.is_empty() {
        return Err("请至少保留勾选 1 个文件".into());
    }
    let tid: usize = task_id
        .strip_prefix("bt-")
        .and_then(|s| s.parse().ok())
        .ok_or_else(|| "无效的 BT 任务 ID".to_string())?;
    let (api, _, _) = ensure_bt_runtime().await?;
    let set: HashSet<usize> = only_files.into_iter().collect();
    let count = set.len();
    api.api_torrent_action_update_only_files(TorrentIdOrHash::Id(tid), &set)
        .await
        .map_err(|e| format!("更新选文件列表失败：{e}"))?;
    Ok(count)
}

/// 一键将「视频专属下载目录」登记为 Nior 片库来源并扫描最新下载完成的视频入库。
#[tauri::command]
pub(crate) async fn dl_import_video_dir_to_library(
    state: State<'_, AppState>,
) -> Result<usize, String> {
    let db_arc = Arc::clone(&state.db);
    let store = Arc::clone(&state.store);
    let prober = state.prober.clone();
    let downloads = Arc::clone(&state.downloads);
    tauri::async_runtime::spawn_blocking(move || {
        let dir = {
            let db = db_arc.lock().map_err(|_| "数据库锁不可用".to_string())?;
            resolve_video_download_dir(&db)?
        };
        let dir_str = dir.to_string_lossy().into_owned();
        let sid = source_id_for(&dir_str);
        let src = MediaSource {
            id: sid,
            kind: SourceKind::LocalFolder,
            name: "Nior 视频下载".into(),
            location: dir_str,
            exclude_rules: None,
            state: SourceState::Idle,
            last_scan_at: Some(cinema_infra::now_ms()),
        };

        {
            let db = db_arc.lock().map_err(|_| "数据库锁不可用".to_string())?;
            MediaSourceRepo::upsert(db.conn(), &src).map_err(|e| e.to_string())?;
        }

        let provider = provider_for(&src, prober.as_ref(), &downloads)
            .map_err(|e| format!("初始化视频下载目录扫描失败：{}", e.reason()))?;
        let report = ImportService::import_with(
            store.as_ref(),
            provider.as_ref(),
            &src,
            &ScanControl::default(),
        )
        .map_err(|e| format!("扫描视频下载目录失败：{}", e.reason()))?;
        Ok(report.stored as usize)
    })
    .await
    .map_err(|e| format!("扫描入库任务异常：{e}"))?
}
