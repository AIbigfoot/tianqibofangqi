//! 存储目录管理、迁移与通用媒体源工具。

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
use crate::commands::scrape::*;

// ---------------------------------------------------------------------------
// 工具
// ---------------------------------------------------------------------------

/// 由目录路径派生稳定的源 id，避免同一目录重复添加产生第二行。
pub(crate) fn source_id_for(path: &str) -> SourceId {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in path.to_lowercase().as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    SourceId(format!("src-local-{hash:016x}"))
}

pub(crate) fn dir_label(path: &str) -> String {
    std::path::Path::new(path)
        .file_name()
        .and_then(|s| s.to_str())
        .map(str::to_owned)
        .unwrap_or_else(|| path.to_owned())
}

/// 默认元数据目录（`%LOCALAPPDATA%\Cinema`）：数据库、封面、截图与预告片。
pub(crate) fn default_data_dir() -> PathBuf {
    std::env::var("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| std::env::temp_dir())
        .join("Cinema")
}

/// 默认视频下载目录（默认元数据目录下的 `streams`，与旧版本落盘位置一致）。
///
/// 视频文件与视频信息分开存放：这里只放联网播放 / 下载的视频。
pub(crate) fn default_download_dir() -> PathBuf {
    default_data_dir().join("streams")
}

/// 目录字符串归一化（去首尾空白，空串视为未设置）。
pub(crate) fn normalize_dir(raw: &str) -> Option<String> {
    let dir = raw.trim();
    (!dir.is_empty()).then(|| dir.to_owned())
}

/// 判断两个目录是否指向同一位置（Windows 下大小写与斜杠写法不同也算同一个）。
pub(crate) fn same_path(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

/// 环境变量指定的元数据目录（`CINEMA_DATA_DIR`），优先级最高。
pub(crate) fn env_data_dir() -> Option<String> {
    std::env::var("CINEMA_DATA_DIR")
        .ok()
        .and_then(|dir| normalize_dir(&dir))
}

/// 环境变量指定的视频下载目录（`CINEMA_DOWNLOAD_DIR`），优先级最高。
pub(crate) fn env_download_dir() -> Option<String> {
    std::env::var("CINEMA_DOWNLOAD_DIR")
        .ok()
        .and_then(|dir| normalize_dir(&dir))
}

/// 设置文件路径：固定放在默认目录下，不随数据目录迁移。
///
/// 否则换了目录就再也读不到自己选过哪里。数据目录搬家后，旧目录里只会留下这份很小的设置文件。
pub(crate) fn storage_config_path() -> PathBuf {
    default_data_dir().join("storage.json")
}

/// 设置文件版本：旧版本只记 `dataDir`，升级后按其目标补一次自动迁移。
pub(crate) const STORAGE_CONFIG_VERSION: u32 = 2;

/// `storage.json` 的内容：元数据目录与视频下载目录分开记录。
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StorageConfig {
    /// 配置版本。
    #[serde(default)]
    pub(crate) version: u32,
    /// 元数据目录（数据库、封面、截图、预告片）。兼容旧版本字段 `dataDir`。
    #[serde(default, alias = "dataDir")]
    pub(crate) metadata_dir: Option<String>,
    /// 联网视频的默认下载目录。
    #[serde(default)]
    pub(crate) download_dir: Option<String>,
    /// 尚未完成的迁移来源：启动时把该目录的元数据搬到目标目录，成功后清空。
    #[serde(default)]
    pub(crate) migrate_from: Option<String>,
}

pub(crate) fn read_storage_config() -> StorageConfig {
    std::fs::read_to_string(storage_config_path())
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub(crate) fn write_storage_config(config: &StorageConfig) -> std::result::Result<(), String> {
    let path = storage_config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let raw = serde_json::to_string_pretty(config).map_err(|e| e.to_string())?;
    std::fs::write(&path, raw).map_err(|e| e.to_string())
}

/// 本次运行实际生效的目录：启动时解析一次并固定，改设置后靠重启生效。
///
/// 固定下来还避免「已保存但尚未重启」时海报目录已经指向新位置、数据库却还在旧位置。
pub(crate) static ACTIVE_DATA_DIR: OnceLock<PathBuf> = OnceLock::new();
pub(crate) static ACTIVE_DOWNLOAD_DIR: OnceLock<PathBuf> = OnceLock::new();

pub(crate) fn ensure_dir(path: &Path, label: &str) -> std::result::Result<(), String> {
    std::fs::create_dir_all(path).map_err(|e| format!("{label}不可用：{e}"))
}

/// 落盘前探测目标目录可写（只读盘 / 权限不足当场报错，而不是重启后启动失败）。
pub(crate) fn write_probe(path: &Path) -> std::result::Result<(), String> {
    let probe = path.join(".cinema-write-test");
    std::fs::write(&probe, b"ok").map_err(|e| format!("目标目录不可写：{e}"))?;
    let _ = std::fs::remove_file(&probe);
    Ok(())
}

/// 按「环境变量 > 设置文件 > 默认」解析元数据目录（不做迁移）。
///
/// 设置文件里记录的目录若不可用（盘符拔掉、权限丢失），回退默认目录而不是启动失败。
pub(crate) fn resolve_data_dir() -> std::result::Result<PathBuf, String> {
    if let Some(dir) = env_data_dir() {
        let path = PathBuf::from(dir);
        ensure_dir(&path, "CINEMA_DATA_DIR 指向的目录")?;
        return Ok(path);
    }
    if let Some(dir) = read_storage_config()
        .metadata_dir
        .and_then(|dir| normalize_dir(&dir))
    {
        let path = PathBuf::from(&dir);
        if ensure_dir(&path, "设置的数据目录").is_ok() {
            return Ok(path);
        }
        eprintln!("[存储] 设置的数据目录不可用，回退默认目录：{dir}");
    }
    let path = default_data_dir();
    ensure_dir(&path, "默认数据目录")?;
    Ok(path)
}

/// 按「环境变量 > 设置文件 > 默认」解析视频下载目录。
pub(crate) fn resolve_download_dir() -> std::result::Result<PathBuf, String> {
    if let Some(dir) = env_download_dir() {
        let path = PathBuf::from(dir);
        ensure_dir(&path, "CINEMA_DOWNLOAD_DIR 指向的目录")?;
        return Ok(path);
    }
    if let Some(dir) = read_storage_config()
        .download_dir
        .and_then(|dir| normalize_dir(&dir))
    {
        let path = PathBuf::from(&dir);
        if ensure_dir(&path, "设置的下载目录").is_ok() {
            return Ok(path);
        }
        eprintln!("[存储] 设置的下载目录不可用，回退默认目录：{dir}");
    }
    let path = default_download_dir();
    ensure_dir(&path, "默认下载目录")?;
    Ok(path)
}

/// 生效的元数据目录：启动时固定，未初始化时才回落到动态解析。
pub(crate) fn data_dir() -> std::result::Result<PathBuf, String> {
    match ACTIVE_DATA_DIR.get() {
        Some(dir) => Ok(dir.clone()),
        None => resolve_data_dir(),
    }
}

/// 生效的视频下载目录：启动时固定，未初始化时才回落到动态解析。
pub(crate) fn download_dir() -> std::result::Result<PathBuf, String> {
    match ACTIVE_DOWNLOAD_DIR.get() {
        Some(dir) => Ok(dir.clone()),
        None => resolve_download_dir(),
    }
}

/// 递归复制目录内容（覆盖同名文件，保留目标目录里的其它文件）。
pub(crate) fn copy_dir_all(from: &Path, to: &Path) -> std::result::Result<(), String> {
    if !from.is_dir() {
        return Ok(());
    }
    std::fs::create_dir_all(to).map_err(|e| format!("创建 {} 失败：{e}", to.display()))?;
    for entry in std::fs::read_dir(from).map_err(|e| format!("读取 {} 失败：{e}", from.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        if src.is_dir() {
            copy_dir_all(&src, &dst)?;
        } else {
            std::fs::copy(&src, &dst).map_err(|e| format!("复制 {} 失败：{e}", src.display()))?;
        }
    }
    Ok(())
}

/// 迁移元数据（数据库 + 封面 + 截图 + 预告片），**不迁移视频文件**。
pub(crate) fn migrate_metadata(from: &Path, to: &Path) -> std::result::Result<(), String> {
    if same_path(from, to) {
        return Ok(());
    }
    std::fs::create_dir_all(to).map_err(|e| format!("创建 {} 失败：{e}", to.display()))?;
    // WAL 一并复制（强制退出时最新改动可能还在 WAL 里）；-shm 由 SQLite 自动重建
    for name in ["cinema.db", "cinema.db-wal"] {
        let src = from.join(name);
        if src.is_file() {
            std::fs::copy(&src, to.join(name))
                .map_err(|e| format!("复制 {} 失败：{e}", src.display()))?;
        }
    }
    for sub in ["posters", "shots", "trailers"] {
        copy_dir_all(&from.join(sub), &to.join(sub))?;
    }
    Ok(())
}

/// 启动时解析目录并完成待迁移的元数据，返回本次生效的元数据目录。
///
/// 迁移失败时继续使用旧目录：宁可这次不搬家，也不让用户看到一个空库。
pub(crate) fn init_storage() -> std::result::Result<PathBuf, String> {
    let env_meta = env_data_dir();
    let config = read_storage_config();
    let mut next = config.clone();

    // 目标元数据目录：环境变量优先，其余按设置文件 / 默认
    let target = match &env_meta {
        Some(dir) => PathBuf::from(dir),
        None => config
            .metadata_dir
            .clone()
            .and_then(|dir| normalize_dir(&dir))
            .map(PathBuf::from)
            .unwrap_or_else(default_data_dir),
    };

    // 迁移来源：记录的一次性迁移；旧版本设置把默认目录当作来源补一次自动迁移
    let mut migrate_from = if env_meta.is_some() {
        None
    } else {
        config
            .migrate_from
            .clone()
            .and_then(|dir| normalize_dir(&dir))
    };
    if migrate_from.is_none() && env_meta.is_none() && config.version < STORAGE_CONFIG_VERSION {
        let legacy_source = default_data_dir();
        if config.metadata_dir.is_some()
            && !target.join("cinema.db").exists()
            && legacy_source.join("cinema.db").exists()
        {
            migrate_from = Some(legacy_source.display().to_string());
        }
    }

    let mut active = target.clone();
    if let Err(err) = ensure_dir(&target, "元数据目录") {
        // 目标目录不可用（盘未接、权限丢失）：继续用旧目录，绝不让播放器打不开
        eprintln!("[存储] 目标元数据目录不可用，本次回退：{err}");
        let fallback = migrate_from
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(default_data_dir);
        ensure_dir(&fallback, "默认数据目录")?;
        active = fallback;
        // 保留 next.migrate_from，下次启动继续尝试
    } else if let Some(from) = migrate_from {
        let from_path = PathBuf::from(&from);
        if same_path(&from_path, &target) {
            next.migrate_from = None;
        } else {
            match migrate_metadata(&from_path, &target) {
                Ok(()) => {
                    next.migrate_from = None;
                    println!(
                        "[存储] 元数据已迁移：{} → {}",
                        from_path.display(),
                        target.display()
                    );
                }
                Err(err) => {
                    eprintln!("[存储] 元数据迁移失败，本次继续使用原目录：{err}");
                    active = from_path;
                }
            }
        }
    }
    next.version = STORAGE_CONFIG_VERSION;
    if let Err(err) = write_storage_config(&next) {
        eprintln!("[存储] 写设置文件失败：{err}");
    }

    let download = resolve_download_dir()?;
    let _ = ACTIVE_DATA_DIR.set(active.clone());
    let _ = ACTIVE_DOWNLOAD_DIR.set(download.clone());
    println!(
        "[存储] 元数据目录 = {}；下载目录 = {}",
        active.display(),
        download.display()
    );
    Ok(active)
}

/// 存储位置设置回执（`storage_settings` / `save_storage_settings`）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct StorageSettingsView {
    /// 本次运行实际使用的元数据目录（改设置后要重启才会变）。
    pub(crate) data_dir: String,
    /// 默认元数据目录（「恢复默认」会切回这里）。
    pub(crate) default_dir: String,
    /// 已保存但尚未生效的元数据目录。
    pub(crate) pending_dir: Option<String>,
    /// 本次运行实际使用的视频下载目录。
    pub(crate) download_dir: String,
    /// 默认视频下载目录。
    pub(crate) default_download_dir: String,
    /// 已保存但尚未生效的视频下载目录。
    pub(crate) pending_download_dir: Option<String>,
    /// 环境变量覆盖值；有值时对应区域禁止更改。
    pub(crate) env_dir: Option<String>,
    pub(crate) env_download_dir: Option<String>,
    /// 设置文件位置，便于备份与排查。
    pub(crate) config_path: String,
    /// 上次启动未完成的迁移来源（迁移失败时仍有值）。
    pub(crate) migrate_from: Option<String>,
}

pub(crate) fn storage_view() -> StorageSettingsView {
    let config = read_storage_config();
    let active = data_dir()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    let active_download = download_dir()
        .map(|path| path.display().to_string())
        .unwrap_or_default();
    // 待生效目标：设置文件里的值，没设置就是默认目录
    let target = config
        .metadata_dir
        .clone()
        .and_then(|dir| normalize_dir(&dir))
        .unwrap_or_else(|| default_data_dir().display().to_string());
    let download_target = config
        .download_dir
        .clone()
        .and_then(|dir| normalize_dir(&dir))
        .unwrap_or_else(|| default_download_dir().display().to_string());
    StorageSettingsView {
        data_dir: active.clone(),
        default_dir: default_data_dir().display().to_string(),
        pending_dir: (!same_path(Path::new(&target), Path::new(&active))).then_some(target),
        download_dir: active_download.clone(),
        default_download_dir: default_download_dir().display().to_string(),
        pending_download_dir: (!same_path(
            Path::new(&download_target),
            Path::new(&active_download),
        ))
        .then_some(download_target),
        env_dir: env_data_dir(),
        env_download_dir: env_download_dir(),
        config_path: storage_config_path().display().to_string(),
        migrate_from: config.migrate_from,
    }
}

/// 读取当前存储位置。界面打开设置时调用一次。
#[tauri::command]
pub(crate) fn storage_settings() -> StorageSettingsView {
    storage_view()
}

/// 保存存储位置。`None` 表示该项不修改；恢复默认由前端显式传入默认目录。
///
/// 元数据目录切到空目录时登记一次性迁移（重启后在打开数据库之前完成复制），
/// 切到已有 `cinema.db` 的目录则直接使用那个库，不覆盖。
#[tauri::command]
pub(crate) fn save_storage_settings(
    metadata_dir: Option<String>,
    download_dir: Option<String>,
) -> std::result::Result<StorageSettingsView, String> {
    let mut config = read_storage_config();
    config.version = STORAGE_CONFIG_VERSION;

    if let Some(raw) = metadata_dir {
        let dir = normalize_dir(&raw).ok_or("元数据目录不能为空")?;
        let path = PathBuf::from(&dir);
        if !path.is_absolute() {
            return Err("请选择绝对路径".into());
        }
        if let Some(env) = env_data_dir() {
            if env != dir {
                return Err(format!(
                    "当前由环境变量 CINEMA_DATA_DIR 指定元数据目录（{env}），请先移除该变量再更改"
                ));
            }
        }
        ensure_dir(&path, "元数据目录")?;
        write_probe(&path)?;
        let active = data_dir()?;
        if !same_path(&path, &active) {
            // 目标已有库：直接切过去；空目录：重启时自动迁移当前库
            config.migrate_from = if path.join("cinema.db").exists() {
                None
            } else {
                Some(active.display().to_string())
            };
        } else {
            config.migrate_from = None;
        }
        config.metadata_dir = (!same_path(&path, &default_data_dir())).then(|| dir);
    }

    if let Some(raw) = download_dir {
        let dir = normalize_dir(&raw).ok_or("下载目录不能为空")?;
        let path = PathBuf::from(&dir);
        if !path.is_absolute() {
            return Err("请选择绝对路径".into());
        }
        if let Some(env) = env_download_dir() {
            if env != dir {
                return Err(format!(
                    "当前由环境变量 CINEMA_DOWNLOAD_DIR 指定下载目录（{env}），请先移除该变量再更改"
                ));
            }
        }
        ensure_dir(&path, "下载目录")?;
        write_probe(&path)?;
        config.download_dir = (!same_path(&path, &default_download_dir())).then(|| dir);
    }

    write_storage_config(&config)?;
    Ok(storage_view())
}

/// 重启应用，让新的存储位置生效（元数据迁移在下次启动、打开数据库之前完成）。
#[tauri::command]
pub(crate) fn restart_app(app: AppHandle) {
    app.restart();
}

/// 海报缓存目录（与 `DbStore` 的门面一致：`<数据目录>/posters`），不存在则创建。
///
/// 在线站点源会把 yt-dlp 抓到的封面按确定性文件名落在这里；封面是**按需懒抓**的
/// （见 [`item_cover`]），所以这里只负责目录存在。
pub(crate) fn poster_dir() -> std::result::Result<PathBuf, String> {
    let dir = data_dir()?.join("posters");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// 在线影片下载 / 缓存目录（默认 `<默认元数据目录>/streams`，可在「存储」里单独改）。
///
/// 视频文件与视频信息分离：这里只放联网播放 / 下载的视频，元数据（数据库、封面、
/// 截图、预告片）仍在数据目录。在线源采用「边下边播」：yt-dlp 后台把影片写到这里
/// （`online-<hash>.mp4`），播放内核打开这个**正在增长**的文件（见 L3 `online_site.rs`）。
pub(crate) fn streams_dir() -> std::result::Result<PathBuf, String> {
    let dir = download_dir()?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

/// 在 PATH 中查找可执行文件（Windows 下额外补 `.exe`）。
pub(crate) fn on_path(name: &str) -> Option<PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        if cfg!(windows) && candidate.extension().is_none() {
            let with_exe = candidate.with_extension("exe");
            if with_exe.is_file() {
                return Some(with_exe);
            }
        }
    }
    None
}

/// 定位 yt-dlp：优先主程序同目录（运行时依赖约定：子进程可执行文件与动态库同目录），
/// 否则回落到 PATH。缺失时返回可读提示，由命令层直接呈现给用户。
pub(crate) fn ytdlp_path() -> std::result::Result<PathBuf, String> {
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(PathBuf::from))
    {
        for name in ["yt-dlp.exe", "yt-dlp"] {
            let candidate = dir.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    on_path("yt-dlp").ok_or_else(|| {
        "未找到 yt-dlp：请把 yt-dlp.exe 放到主程序同目录（或加入系统 PATH）后重试".to_string()
    })
}

/// 网站地址的主机名（小写、去掉端口与账号）。
pub(crate) fn http_host(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or("");
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or(authority);
    host.split(':').next().unwrap_or(host).trim().to_ascii_lowercase()
}

/// 一个网站只对应一个源：`https://host`，不带路径和页码。
pub(crate) fn site_origin(url: &str) -> std::result::Result<String, String> {
    let scheme = if url.starts_with("https://") {
        "https"
    } else if url.starts_with("http://") {
        "http"
    } else {
        return Err("请填写以 http:// 或 https:// 开头的网站地址".into());
    };
    let host = http_host(url);
    if host.is_empty() {
        return Err("请填写完整的网站地址".into());
    }
    Ok(format!("{scheme}://{host}"))
}

/// 同一主机上已经有的在线源。再次添加或刷新时沿用它的 id，避免进度被拆成两个源。
pub(crate) fn existing_online_source(state: &AppState, origin: &str) -> std::result::Result<Option<MediaSource>, String> {
    let host = http_host(origin);
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let sources = MediaSourceRepo::list(db.conn()).map_err(|e| e.to_string())?;
    Ok(sources.into_iter().find(|src| {
        src.kind == SourceKind::OnlineSite && http_host(&src.location) == host
    }))
}

/// 由网站地址派生源显示名：取主机名（如 `hanime1.me`），失败则回落到原 URL。
pub(crate) fn site_label(url: &str) -> String {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let host = rest
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(rest)
        .trim();
    if host.is_empty() {
        url.to_owned()
    } else {
        host.to_owned()
    }
}

/// 极简 base64 编码（标准表 + `=` 补齐）。
///
/// 只为把封面字节作为 data URL 交给前端 `<img>`，不值得为单一用途引入新依赖。
pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity((bytes.len() + 2) / 3 * 4);
    for chunk in bytes.chunks(3) {
        let b0 = u32::from(chunk[0]);
        let b1 = chunk.get(1).copied().map(u32::from).unwrap_or(0);
        let b2 = chunk.get(2).copied().map(u32::from).unwrap_or(0);
        let triple = (b0 << 16) | (b1 << 8) | b2;
        out.push(TABLE[((triple >> 18) & 0x3f) as usize] as char);
        out.push(TABLE[((triple >> 12) & 0x3f) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((triple >> 6) & 0x3f) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(triple & 0x3f) as usize] as char
        } else {
            '='
        });
    }
    out
}

/// 按源类型挑选提供者。新增源类型＝在此加一个分支，域层与流程不动。
pub(crate) fn provider_for(
    src: &MediaSource,
    prober: Option<&Arc<MpvProber>>,
    state_downloads: &Arc<DownloadRegistry>,
) -> PortResult<Box<dyn MediaSourceProvider>> {
    match src.kind {
        SourceKind::LocalFolder => {
            // 提供者的根目录必须与源 location 一致：open 用它把相对路径拼回绝对路径
            let root = PathBuf::from(&src.location);
            Ok(match prober {
                Some(p) => Box::new(LocalFolderProvider::with_prober(&root, Arc::clone(p))),
                None => Box::new(LocalFolderProvider::new(&root)),
            })
        }
        SourceKind::DirectUrl => Ok(Box::new(DirectUrlProvider)),
        // 在线站点源（M7 联网导入）：只为「列表页 URL」配一个 yt-dlp 子进程提供者；
        // yt-dlp 缺失属运行时依赖问题，在此转成可读提示。
        //
        // 播放走「边下边播」：`open` 只算缓存路径并起一个**分离**下载（毫秒级返回），
        // 因为同步命令跑在主线程上——任何前台 yt-dlp 调用都会冻结界面。
        SourceKind::OnlineSite => {
            let ytdlp = ytdlp_path().map_err(PortError::Backend)?;
            let covers = poster_dir().map_err(PortError::Backend)?;
            let streams = streams_dir().map_err(PortError::Backend)?;
            Ok(Box::new(OnlineSiteProvider::new(
                ytdlp,
                covers,
                streams,
                Arc::clone(state_downloads),
            )))
        }
        // 局域网路径源（M5 增量）：只在此登记一行，域层与流程不动
        SourceKind::LanPath => Ok(match prober {
            Some(p) => Box::new(LanPathProvider::with_prober(&src.location, Arc::clone(p))),
            None => Box::new(LanPathProvider::new(&src.location)),
        }),
        other => Err(PortError::Unsupported(format!("尚未实现该源类型：{other:?}"))),
    }
}

pub(crate) fn load_item(state: &AppState, item_id: &str) -> std::result::Result<(MediaItem, MediaSource), String> {
    let db = state
        .db
        .lock()
        .map_err(|_| "数据库锁不可用".to_string())?;
    let item = MediaItemRepo::get(db.conn(), &ItemId::from(item_id))
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("条目不存在：{item_id}"))?;
    let src = MediaSourceRepo::get(db.conn(), &item.source_id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("媒体源不存在：{}", item.source_id))?;
    Ok((item, src))
}

