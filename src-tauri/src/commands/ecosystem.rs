//! Step 5 生态扩展命令面：
//! - WebDAV / NAS / 云盘挂载源；
//! - Kodi / Emby / Jellyfin 标准 `.nfo` 双向读写；
//! - 重复影片检测 + 模板化安全重命名（Dry-Run 预览 + 事务回滚）；
//! - qBittorrent / Aria2 下载闭环 + 油猴脚本生成；
//! - Bangumi / TMDB 多源通用刮削 + 内置站点登录辅助窗；
//! - 声明式在线站点源插件引擎 + 本地流式代理秒开 + 追更订阅。

#![allow(unused_imports)]

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager, State};

use cinema_adapters::downloader::{self, DownloaderConfig};
use cinema_adapters::media_server::{self, MediaServerConfig};
use cinema_adapters::nfo::{self, NfoMetadata};
use cinema_adapters::source_plugin::{self, SourcePlugin};
use cinema_adapters::universal_scraper::{self, UniversalScrapeCandidate};
use cinema_adapters::webdav::{self, WebDavConfig};
use cinema_domain::model::{ItemId, MediaItem, MediaSource, SourceId, SourceKind, SourceState};
use cinema_domain::tagging::{DIM_ACTOR, DIM_CATEGORY, DIM_DIRECTOR, DIM_MAKER, DIM_SERIES, DIM_YEAR};
use cinema_infra::repo::{MediaItemRepo, MediaSourceRepo, SubscriptionRepo};
use cinema_infra::subtitle_repo::SettingRepo;
use cinema_infra::tag_repo::{ItemTagRepo, SearchIndexRepo};

use crate::commands::scrape::item_video_file;
use crate::commands::storage::{data_dir, load_item, poster_dir, source_id_for};
use crate::local_proxy;
use crate::privacy;
use crate::state::AppState;

const KEY_DL_KIND: &str = "downloader.kind";
const KEY_DL_ENDPOINT: &str = "downloader.endpoint";
const KEY_DL_USER: &str = "downloader.username";
const KEY_DL_SECRET: &str = "downloader.secret";
const KEY_DL_SAVE_PATH: &str = "downloader.save_path";
const KEY_TMDB_API_KEY: &str = "scraper.tmdb_api_key";

pub(crate) fn webdav_user_key(source_id: &str) -> String {
    format!("webdav.user.{source_id}")
}

pub(crate) fn webdav_pass_key(source_id: &str) -> String {
    format!("webdav.pass.{source_id}")
}

pub(crate) fn media_server_token_key(source_id: &str) -> String {
    format!("media_server.token.{source_id}")
}

pub(crate) fn media_server_user_key(source_id: &str) -> String {
    format!("media_server.user_id.{source_id}")
}

pub(crate) fn load_media_server_token(
    db: &cinema_infra::db::Database,
    src: &MediaSource,
) -> Option<String> {
    let tok = privacy::read_secret(db, &media_server_token_key(src.id.as_str()));
    if tok.trim().is_empty() {
        None
    } else {
        Some(tok)
    }
}

pub(crate) fn load_media_server_user_id(
    db: &cinema_infra::db::Database,
    src: &MediaSource,
) -> Option<String> {
    SettingRepo::get(db.conn(), &media_server_user_key(src.id.as_str()))
        .ok()
        .flatten()
        .filter(|s| !s.trim().is_empty())
}

pub(crate) fn load_webdav_config(
    db: &cinema_infra::db::Database,
    src: &MediaSource,
) -> WebDavConfig {
    let username = SettingRepo::get(db.conn(), &webdav_user_key(src.id.as_str()))
        .ok()
        .flatten()
        .unwrap_or_default();
    let password = privacy::read_secret(db, &webdav_pass_key(src.id.as_str()));
    WebDavConfig {
        url: src.location.clone(),
        username,
        password,
    }
}

// ---------------------------------------------------------------------------
// 1. WebDAV / NAS / 云盘挂载源
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WebDavImportReportView {
    pub(crate) source_id: String,
    pub(crate) source_name: String,
    pub(crate) discovered: usize,
    pub(crate) stored: usize,
}

/// 直连 Emby / Jellyfin 媒体服务器：零刮削同步电影/剧集元数据与海报，并支持 libmpv 零落盘秒播。
#[tauri::command]
pub(crate) async fn add_media_server_source(
    state: State<'_, AppState>,
    kind: String,
    name: String,
    endpoint: String,
    username: String,
    password: String,
    api_key: String,
) -> std::result::Result<WebDavImportReportView, String> {
    let clean_url = endpoint.trim().trim_end_matches('/').to_owned();
    if !clean_url.starts_with("http://") && !clean_url.starts_with("https://") {
        return Err("服务器地址必须以 http:// 或 https:// 开头".into());
    }
    let cfg = MediaServerConfig {
        kind: kind.trim().to_owned(),
        endpoint: clean_url.clone(),
        username: username.trim().to_owned(),
        password,
        api_key: api_key.trim().to_owned(),
    };
    let posters = poster_dir()?;
    let (auth, fetched) = tauri::async_runtime::spawn_blocking(move || {
        let auth = media_server::authenticate(&cfg).map_err(|e| e.reason().to_owned())?;
        let items = media_server::fetch_library_items(&cfg.endpoint, &auth, 1500)
            .map_err(|e| e.reason().to_owned())?;
        // 同步前 120 张海报到本地海报缓存（其余可按需补拉，保证导入丝滑不卡顿）
        for item in items.iter().take(120) {
            if let Some(purl) = item.poster_url.as_deref() {
                let item_id = stable_hash_id(&format!("emby:{}:{}", cfg.endpoint, item.remote_id));
                let dest = posters.join(format!("{}.jpg", item_id.as_str()));
                if !dest.exists() {
                    let _ = media_server::download_poster_to(purl, &auth.access_token, &dest);
                }
            }
        }
        Ok::<_, String>((auth, items))
    })
    .await
    .map_err(|e| format!("Emby/Jellyfin 同步任务异常：{e}"))??;

    let clean_name = if name.trim().is_empty() {
        format!("{} · {}", if kind.eq_ignore_ascii_case("emby") { "Emby" } else { "Jellyfin" }, auth.server_name)
    } else {
        name.trim().to_owned()
    };
    let sid = source_id_for(&format!("mediaserver:{clean_url}"));
    let src = MediaSource {
        id: sid.clone(),
        kind: SourceKind::CloudDrive,
        name: clean_name.clone(),
        location: clean_url.clone(),
        exclude_rules: None,
        state: SourceState::Idle,
        last_scan_at: Some(cinema_infra::now_ms()),
    };

    let posters_check = poster_dir()?;
    let mut stored = 0usize;
    {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        MediaSourceRepo::upsert(db.conn(), &src).map_err(|e| e.to_string())?;
        privacy::write_secret(&db, &media_server_token_key(sid.as_str()), &auth.access_token)?;
        if let Some(uid) = auth.user_id.as_deref() {
            let _ = SettingRepo::set(db.conn(), &media_server_user_key(sid.as_str()), uid);
        }

        for entry in &fetched {
            let stable_key = format!("emby:{clean_url}:{}", entry.remote_id);
            let item_id = stable_hash_id(&stable_key);
            let mut item = MediaItem::pending_fill(item_id.clone(), sid.clone(), entry.title.clone());
            item.stable_key = stable_key;
            item.url = Some(entry.stream_url.clone());
            item.rel_path = entry.path.clone();
            item.year = entry.year;
            item.overview = entry.overview.clone();
            item.rating = entry.rating;
            item.duration_ms = entry.duration_ms;
            if posters_check.join(format!("{}.jpg", item_id.as_str())).exists() {
                item.poster_id = Some(format!("{}.jpg", item_id.as_str()));
            }
            if MediaItemRepo::upsert(db.conn(), &item).is_ok() {
                stored += 1;
                let id_ref = item_id;
                if !entry.genres.is_empty() {
                    let _ = ItemTagRepo::replace_derived(db.conn(), &id_ref, DIM_CATEGORY, &entry.genres);
                }
                if !entry.studios.is_empty() {
                    let _ = ItemTagRepo::replace_derived(db.conn(), &id_ref, DIM_MAKER, &entry.studios);
                }
                if !entry.directors.is_empty() {
                    let _ = ItemTagRepo::replace_derived(db.conn(), &id_ref, DIM_DIRECTOR, &entry.directors);
                }
                if !entry.actors.is_empty() {
                    let _ = ItemTagRepo::replace_derived(db.conn(), &id_ref, DIM_ACTOR, &entry.actors);
                }
                if let Some(series) = entry.series_name.as_deref() {
                    let _ = ItemTagRepo::replace_derived(db.conn(), &id_ref, DIM_SERIES, &[series.to_owned()]);
                }
                let _ = SearchIndexRepo::reindex_item(db.conn(), &id_ref);
            }
        }
    }

    Ok(WebDavImportReportView {
        source_id: sid.0,
        source_name: clean_name,
        discovered: fetched.len(),
        stored,
    })
}

#[tauri::command]
pub(crate) async fn add_webdav_source(
    state: State<'_, AppState>,
    name: String,
    url: String,
    username: String,
    password: String,
) -> std::result::Result<WebDavImportReportView, String> {
    let clean_url = url.trim().trim_end_matches('/').to_owned();
    if !clean_url.starts_with("http://") && !clean_url.starts_with("https://") {
        return Err("WebDAV 地址必须以 http:// 或 https:// 开头".into());
    }
    let clean_name = if name.trim().is_empty() {
        format!("WebDAV · {clean_url}")
    } else {
        name.trim().to_owned()
    };
    let cfg = WebDavConfig {
        url: clean_url.clone(),
        username: username.trim().to_owned(),
        password,
    };

    let cfg_clone = cfg.clone();
    let discovered = tauri::async_runtime::spawn_blocking(move || {
        webdav::discover_webdav_videos(&cfg_clone, 4)
    })
    .await
    .map_err(|e| format!("WebDAV 扫描任务异常：{e}"))?
    .map_err(|e| e.reason().to_owned())?;

    let sid = source_id_for(&format!("webdav:{clean_url}"));
    let src = MediaSource {
        id: sid.clone(),
        kind: SourceKind::CloudDrive,
        name: clean_name.clone(),
        location: clean_url,
        exclude_rules: None,
        state: SourceState::Idle,
        last_scan_at: Some(cinema_infra::now_ms()),
    };

    let mut stored = 0usize;
    {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        MediaSourceRepo::upsert(db.conn(), &src).map_err(|e| e.to_string())?;
        SettingRepo::set(db.conn(), &webdav_user_key(sid.as_str()), &cfg.username)
            .map_err(|e| e.to_string())?;
        privacy::write_secret(&db, &webdav_pass_key(sid.as_str()), &cfg.password)?;

        for cand in &discovered {
            let item_id = stable_hash_id(&cand.stable_key);
            let mut item = MediaItem::pending_fill(
                item_id.clone(),
                sid.clone(),
                cand.title_hint.clone().unwrap_or_else(|| "未命名视频".into()),
            );
            item.stable_key = cand.stable_key.clone();
            item.url = cand.url.clone();
            item.overview = cand.note.clone();
            let id = MediaItemRepo::upsert(db.conn(), &item).map_err(|e| e.to_string())?;
            let _ = SearchIndexRepo::reindex_item(db.conn(), &id);
            stored += 1;
        }
    }

    Ok(WebDavImportReportView {
        source_id: sid.0,
        source_name: clean_name,
        discovered: discovered.len(),
        stored,
    })
}

fn stable_hash_id(key: &str) -> ItemId {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in key.as_bytes() {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    ItemId(format!("it-{hash:016x}"))
}

// ---------------------------------------------------------------------------
// 2. Kodi / Emby / Jellyfin / Peach 标准 .nfo 双向读写
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NfoSyncReportView {
    pub(crate) scanned: usize,
    pub(crate) updated: usize,
    pub(crate) posters_imported: usize,
}

#[tauri::command]
pub(crate) fn nfo_import_local(
    state: State<'_, AppState>,
    source_id: Option<String>,
) -> std::result::Result<NfoSyncReportView, String> {
    let posters = poster_dir()?;
    std::fs::create_dir_all(&posters).map_err(|e| e.to_string())?;

    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let conn = db.conn();
    let sid = source_id.filter(|s| !s.trim().is_empty()).map(SourceId::from);
    let items = MediaItemRepo::list(conn, sid.as_ref()).map_err(|e| e.to_string())?;
    let sources: HashMap<String, MediaSource> = MediaSourceRepo::list(conn)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|s| (s.id.0.clone(), s))
        .collect();

    let mut scanned = 0usize;
    let mut updated = 0usize;
    let mut posters_imported = 0usize;

    for mut item in items {
        let Some(src) = sources.get(&item.source_id.0) else {
            continue;
        };
        if src.kind != SourceKind::LocalFolder && src.kind != SourceKind::LanPath {
            continue;
        }
        let Some(video_path) = item_video_file(&item, src) else {
            continue;
        };
        scanned += 1;

        let mut changed = false;
        if let Some(nfo_path) = nfo::find_sidecar_nfo(&video_path) {
            if let Ok(xml) = std::fs::read_to_string(&nfo_path) {
                let meta = nfo::parse_nfo(&xml);
                let locked = item.field_locks.as_deref().unwrap_or("");
                if !meta.title.is_empty() && !locked.contains("title") {
                    item.title = meta.title;
                    changed = true;
                }
                if meta.original_title.is_some() {
                    item.title_origin = meta.original_title;
                    changed = true;
                }
                if meta.code.is_some() {
                    item.external_code = meta.code;
                    changed = true;
                }
                if meta.year.is_some() {
                    item.year = meta.year;
                    changed = true;
                }
                if meta.release_date.is_some() {
                    item.release_date = meta.release_date;
                    changed = true;
                }
                if meta.rating.is_some() {
                    item.rating = meta.rating;
                    changed = true;
                }
                if meta.overview.is_some() && !locked.contains("overview") {
                    item.overview = meta.overview;
                    changed = true;
                }
                if !meta.genres.is_empty() {
                    let _ = ItemTagRepo::replace_metadata(conn, &item.id, DIM_CATEGORY, &meta.genres);
                }
                if !meta.actors.is_empty() {
                    let _ = ItemTagRepo::replace_metadata(conn, &item.id, DIM_ACTOR, &meta.actors);
                }
                if let Some(maker) = meta.studio {
                    let _ = ItemTagRepo::replace_metadata(conn, &item.id, DIM_MAKER, &[maker]);
                }
                if let Some(dir) = meta.director {
                    let _ = ItemTagRepo::replace_metadata(conn, &item.id, DIM_DIRECTOR, &[dir]);
                }
                if let Some(series) = meta.series {
                    let _ = ItemTagRepo::replace_metadata(conn, &item.id, DIM_SERIES, &[series]);
                }
                if let Some(y_label) =
                    cinema_domain::tagging::year_label_from(item.release_date.as_deref(), item.year)
                {
                    let _ = ItemTagRepo::replace_metadata(conn, &item.id, DIM_YEAR, &[y_label]);
                }
            }
        }

        if item.poster_id.is_none() {
            if let Some(p_src) = nfo::find_sidecar_poster(&video_path) {
                if let Ok(bytes) = std::fs::read(&p_src) {
                    let ext = if bytes.starts_with(b"\x89PNG") { "png" } else { "jpg" };
                    let file_name = format!("{}.{ext}", item.id.0);
                    if std::fs::write(posters.join(&file_name), &bytes).is_ok() {
                        item.poster_id = Some(file_name);
                        posters_imported += 1;
                        changed = true;
                    }
                }
            }
        }

        if changed {
            MediaItemRepo::save_scraped(conn, &item).map_err(|e| e.to_string())?;
            let _ = SearchIndexRepo::reindex_item(conn, &item.id);
            updated += 1;
        }
    }

    Ok(NfoSyncReportView {
        scanned,
        updated,
        posters_imported,
    })
}

#[tauri::command]
pub(crate) fn nfo_export_local(
    state: State<'_, AppState>,
    source_id: Option<String>,
) -> std::result::Result<NfoSyncReportView, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let conn = db.conn();
    let sid = source_id.filter(|s| !s.trim().is_empty()).map(SourceId::from);
    let items = MediaItemRepo::list(conn, sid.as_ref()).map_err(|e| e.to_string())?;
    let all_tags = ItemTagRepo::all(conn).map_err(|e| e.to_string())?;
    let sources: HashMap<String, MediaSource> = MediaSourceRepo::list(conn)
        .map_err(|e| e.to_string())?
        .into_iter()
        .map(|s| (s.id.0.clone(), s))
        .collect();

    let mut scanned = 0usize;
    let mut updated = 0usize;

    for item in items {
        let Some(src) = sources.get(&item.source_id.0) else {
            continue;
        };
        if src.kind != SourceKind::LocalFolder && src.kind != SourceKind::LanPath {
            continue;
        }
        let Some(video_path) = item_video_file(&item, src) else {
            continue;
        };
        scanned += 1;
        let tags = all_tags.get(item.id.as_str());
        let get_vec = |dim: &str| -> Vec<String> {
            tags.and_then(|m| m.get(dim)).cloned().unwrap_or_default()
        };
        let meta = NfoMetadata {
            title: item.title.clone(),
            original_title: item.title_origin.clone(),
            code: item.external_code.clone(),
            year: item.year,
            release_date: item.release_date.clone(),
            rating: item.rating,
            overview: item.overview.clone(),
            studio: get_vec(DIM_MAKER).into_iter().next(),
            director: get_vec(DIM_DIRECTOR).into_iter().next(),
            series: get_vec(DIM_SERIES).into_iter().next(),
            genres: get_vec(DIM_CATEGORY),
            tags: Vec::new(),
            actors: get_vec(DIM_ACTOR),
        };
        let nfo_path = video_path.with_extension("nfo");
        if std::fs::write(&nfo_path, nfo::render_nfo(&meta)).is_ok() {
            updated += 1;
        }
    }

    Ok(NfoSyncReportView {
        scanned,
        updated,
        posters_imported: 0,
    })
}

// ---------------------------------------------------------------------------
// 3. 资产治理工作台（重复影片检测 + 模板安全重命名 Dry-Run & 回滚）
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DuplicateEntryView {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) code: Option<String>,
    pub(crate) duration_ms: Option<i64>,
    pub(crate) size_bytes: Option<u64>,
    pub(crate) location: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DuplicateGroupView {
    pub(crate) key: String,
    pub(crate) reason: String,
    pub(crate) items: Vec<DuplicateEntryView>,
}

#[tauri::command]
pub(crate) fn library_find_duplicates(
    state: State<'_, AppState>,
) -> std::result::Result<Vec<DuplicateGroupView>, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let items = MediaItemRepo::list(db.conn(), None).map_err(|e| e.to_string())?;
    let mut by_key: BTreeMap<String, (String, Vec<DuplicateEntryView>)> = BTreeMap::new();

    for it in items {
        let (group_key, reason) = if let Some(code) = it
            .external_code
            .as_deref()
            .map(|c| {
                c.chars()
                    .filter(|ch| ch.is_ascii_alphanumeric())
                    .map(|ch| ch.to_ascii_uppercase())
                    .collect::<String>()
            })
            .filter(|c| c.len() >= 4)
        {
            (format!("code:{code}"), format!("相同番号：{code}"))
        } else {
            let norm_title: String = it
                .title
                .chars()
                .filter(|c| !c.is_whitespace())
                .map(|c| c.to_ascii_lowercase())
                .collect();
            if norm_title.chars().count() < 3 {
                continue;
            }
            let dur_bucket = it.duration_ms.unwrap_or(0) / 10_000;
            (
                format!("title:{norm_title}:{dur_bucket}"),
                format!("相同标题与相近时长：{}", it.title),
            )
        };

        let entry = DuplicateEntryView {
            id: it.id.0,
            title: it.title,
            code: it.external_code,
            duration_ms: it.duration_ms,
            size_bytes: it.size_bytes,
            location: it.rel_path.or(it.url).unwrap_or_default(),
        };
        by_key
            .entry(group_key)
            .or_insert_with(|| (reason, Vec::new()))
            .1
            .push(entry);
    }

    let mut groups: Vec<DuplicateGroupView> = by_key
        .into_iter()
        .filter(|(_, (_, list))| list.len() >= 2)
        .map(|(key, (reason, items))| DuplicateGroupView { key, reason, items })
        .collect();
    groups.truncate(100);
    Ok(groups)
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RenameOpView {
    pub(crate) item_id: String,
    pub(crate) from_path: String,
    pub(crate) to_path: String,
    pub(crate) new_rel_path: String,
    pub(crate) conflict: Option<String>,
}

#[tauri::command]
pub(crate) fn library_rename_preview(
    state: State<'_, AppState>,
    source_id: String,
    template: String,
) -> std::result::Result<Vec<RenameOpView>, String> {
    let tpl = if template.trim().is_empty() {
        "{code} - {title}"
    } else {
        template.trim()
    };
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let conn = db.conn();
    let sid = SourceId::from(source_id.as_str());
    let src = MediaSourceRepo::get(conn, &sid)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| "媒体源不存在".to_string())?;
    if src.kind != SourceKind::LocalFolder {
        return Err("仅支持对本地目录源执行安全重命名".into());
    }
    let root = PathBuf::from(&src.location);
    let items = MediaItemRepo::list(conn, Some(&sid)).map_err(|e| e.to_string())?;
    let all_tags = ItemTagRepo::all(conn).map_err(|e| e.to_string())?;

    let mut seen_targets = std::collections::HashSet::new();
    let mut ops = Vec::new();
    for item in items {
        let Some(from_path) = item_video_file(&item, &src) else {
            continue;
        };
        let ext = from_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("mp4");
        let maker = all_tags
            .get(item.id.as_str())
            .and_then(|m| m.get(DIM_MAKER))
            .and_then(|v| v.first())
            .cloned()
            .unwrap_or_default();
        let year = item.year.map(|y| y.to_string()).unwrap_or_default();
        let code = item.external_code.clone().unwrap_or_default();

        let rendered = tpl
            .replace("{code}", &sanitize_filename_part(&code))
            .replace("{title}", &sanitize_filename_part(&item.title))
            .replace("{year}", &sanitize_filename_part(&year))
            .replace("{maker}", &sanitize_filename_part(&maker));
        let clean_stem = rendered
            .trim()
            .trim_matches(|c: char| c == '-' || c == '_' || c == ' ')
            .to_owned();
        if clean_stem.is_empty() {
            continue;
        }
        let parent = from_path.parent().unwrap_or(&root);
        let to_path = parent.join(format!("{clean_stem}.{ext}"));
        if to_path == from_path {
            continue;
        }
        let key_lower = to_path.to_string_lossy().to_ascii_lowercase();
        let conflict = if !seen_targets.insert(key_lower) {
            Some("批内目标文件名冲突".into())
        } else if to_path.exists() {
            Some("磁盘已存在同名文件".into())
        } else {
            None
        };
        let new_rel = to_path
            .strip_prefix(&root)
            .unwrap_or(&to_path)
            .to_string_lossy()
            .into_owned();
        ops.push(RenameOpView {
            item_id: item.id.0,
            from_path: from_path.to_string_lossy().into_owned(),
            to_path: to_path.to_string_lossy().into_owned(),
            new_rel_path: new_rel,
            conflict,
        });
    }
    Ok(ops)
}

#[tauri::command]
pub(crate) fn library_rename_apply(
    state: State<'_, AppState>,
    ops: Vec<RenameOpView>,
) -> std::result::Result<usize, String> {
    let journal_path = data_dir()?.join("rename_last_journal.json");
    let mut done_ops: Vec<RenameOpView> = Vec::new();
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let conn = db.conn();

    for op in ops {
        if op.conflict.is_some() {
            continue;
        }
        let from = PathBuf::from(&op.from_path);
        let to = PathBuf::from(&op.to_path);
        if !from.is_file() || to.exists() {
            continue;
        }
        if std::fs::rename(&from, &to).is_ok() {
            let _ = MediaItemRepo::set_rel_path(conn, &ItemId::from(op.item_id.as_str()), &op.new_rel_path);
            done_ops.push(op);
        }
    }
    if !done_ops.is_empty() {
        if let Ok(json) = serde_json::to_string_pretty(&done_ops) {
            let _ = std::fs::write(&journal_path, json);
        }
    }
    Ok(done_ops.len())
}

#[tauri::command]
pub(crate) fn library_rename_rollback(
    state: State<'_, AppState>,
) -> std::result::Result<usize, String> {
    let journal_path = data_dir()?.join("rename_last_journal.json");
    let raw = std::fs::read_to_string(&journal_path)
        .map_err(|_| "没有找到可回滚的重命名操作记录".to_string())?;
    let ops: Vec<RenameOpView> = serde_json::from_str(&raw).map_err(|e| e.to_string())?;
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let conn = db.conn();

    let mut rolled = 0usize;
    for op in ops.into_iter().rev() {
        let from = PathBuf::from(&op.from_path);
        let to = PathBuf::from(&op.to_path);
        if to.is_file() && !from.exists() && std::fs::rename(&to, &from).is_ok() {
            if let Ok(Some(item)) = MediaItemRepo::get(conn, &ItemId::from(op.item_id.as_str())) {
                if let Ok(Some(src)) = MediaSourceRepo::get(conn, &item.source_id) {
                    let root = PathBuf::from(&src.location);
                    let orig_rel = from
                        .strip_prefix(&root)
                        .unwrap_or(&from)
                        .to_string_lossy()
                        .into_owned();
                    let _ = MediaItemRepo::set_rel_path(conn, &ItemId::from(op.item_id.as_str()), &orig_rel);
                }
            }
            rolled += 1;
        }
    }
    let _ = std::fs::remove_file(&journal_path);
    Ok(rolled)
}

fn sanitize_filename_part(s: &str) -> String {
    s.chars()
        .map(|c| match c {
            '\\' | '/' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => ' ',
            _ => c,
        })
        .collect::<String>()
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

// ---------------------------------------------------------------------------
// 4. 下载器联动（qBittorrent / Aria2）+ 油猴脚本信息
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DownloaderSettingsView {
    pub(crate) kind: String,
    pub(crate) endpoint: String,
    pub(crate) username: String,
    pub(crate) has_secret: bool,
    pub(crate) save_path: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RemoteTaskView {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) progress_pct: f64,
    pub(crate) state: String,
    pub(crate) speed_bps: u64,
}

fn read_downloader_cfg(db: &cinema_infra::db::Database) -> DownloaderConfig {
    let get = |k: &str| {
        SettingRepo::get(db.conn(), k)
            .ok()
            .flatten()
            .unwrap_or_default()
    };
    let kind = get(KEY_DL_KIND);
    DownloaderConfig {
        kind: if kind.is_empty() { "qbittorrent".into() } else { kind },
        endpoint: get(KEY_DL_ENDPOINT),
        username: get(KEY_DL_USER),
        secret: privacy::read_secret(db, KEY_DL_SECRET),
        save_path: get(KEY_DL_SAVE_PATH),
    }
}

#[tauri::command]
pub(crate) fn downloader_settings(
    state: State<'_, AppState>,
) -> std::result::Result<DownloaderSettingsView, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let cfg = read_downloader_cfg(&db);
    Ok(DownloaderSettingsView {
        kind: cfg.kind,
        endpoint: cfg.endpoint,
        username: cfg.username,
        has_secret: !cfg.secret.is_empty(),
        save_path: cfg.save_path,
    })
}

#[tauri::command]
pub(crate) fn save_downloader_settings(
    state: State<'_, AppState>,
    kind: String,
    endpoint: String,
    username: String,
    secret: String,
    save_path: String,
) -> std::result::Result<DownloaderSettingsView, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let norm_kind = if kind.trim().eq_ignore_ascii_case("aria2") {
        "aria2"
    } else {
        "qbittorrent"
    };
    SettingRepo::set(db.conn(), KEY_DL_KIND, norm_kind).map_err(|e| e.to_string())?;
    SettingRepo::set(db.conn(), KEY_DL_ENDPOINT, endpoint.trim()).map_err(|e| e.to_string())?;
    SettingRepo::set(db.conn(), KEY_DL_USER, username.trim()).map_err(|e| e.to_string())?;
    SettingRepo::set(db.conn(), KEY_DL_SAVE_PATH, save_path.trim()).map_err(|e| e.to_string())?;
    if !secret.trim().is_empty() {
        privacy::write_secret(&db, KEY_DL_SECRET, secret.trim())?;
    }
    let cfg = read_downloader_cfg(&db);
    Ok(DownloaderSettingsView {
        kind: cfg.kind,
        endpoint: cfg.endpoint,
        username: cfg.username,
        has_secret: !cfg.secret.is_empty(),
        save_path: cfg.save_path,
    })
}

#[tauri::command]
pub(crate) async fn downloader_push(
    state: State<'_, AppState>,
    uri: String,
    category: Option<String>,
) -> std::result::Result<String, String> {
    let cfg = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        read_downloader_cfg(&db)
    };
    tauri::async_runtime::spawn_blocking(move || {
        downloader::push_download(&cfg, &uri, category.as_deref())
    })
    .await
    .map_err(|e| format!("推送任务异常：{e}"))?
    .map_err(|e| e.reason().to_owned())
}

#[tauri::command]
pub(crate) async fn downloader_tasks(
    state: State<'_, AppState>,
) -> std::result::Result<Vec<RemoteTaskView>, String> {
    let cfg = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        read_downloader_cfg(&db)
    };
    let tasks = tauri::async_runtime::spawn_blocking(move || downloader::list_remote_tasks(&cfg))
        .await
        .map_err(|e| format!("查询任务异常：{e}"))?
        .map_err(|e| e.reason().to_owned())?;
    Ok(tasks
        .into_iter()
        .map(|t| RemoteTaskView {
            id: t.id,
            name: t.name,
            progress_pct: t.progress_pct,
            state: t.state,
            speed_bps: t.speed_bps,
        })
        .collect())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UserscriptInfoView {
    pub(crate) port: u16,
    pub(crate) token: String,
    pub(crate) script: String,
}

#[tauri::command]
pub(crate) fn userscript_info() -> std::result::Result<UserscriptInfoView, String> {
    let (port, token) = local_proxy::local_proxy_info()
        .ok_or_else(|| "本地 RPC 服务尚未启动".to_string())?;
    let script = local_proxy::generate_userscript(port, &token);
    Ok(UserscriptInfoView {
        port,
        token,
        script,
    })
}

// ---------------------------------------------------------------------------
// 5. 多源通用刮削（Bangumi / TMDB）+ 内置登录辅助窗
// ---------------------------------------------------------------------------

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UniversalCandidateView {
    pub(crate) provider: String,
    pub(crate) external_id: String,
    pub(crate) title: String,
    pub(crate) original_title: Option<String>,
    pub(crate) year: Option<i32>,
    pub(crate) release_date: Option<String>,
    pub(crate) rating: Option<f32>,
    pub(crate) overview: String,
    pub(crate) poster_url: Option<String>,
    pub(crate) tags: Vec<String>,
}

#[tauri::command]
pub(crate) fn save_tmdb_api_key(
    state: State<'_, AppState>,
    api_key: String,
) -> std::result::Result<bool, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    privacy::write_secret(&db, KEY_TMDB_API_KEY, api_key.trim())?;
    Ok(!api_key.trim().is_empty())
}

#[tauri::command]
pub(crate) async fn universal_scrape_search(
    state: State<'_, AppState>,
    provider: String,
    query: String,
) -> std::result::Result<Vec<UniversalCandidateView>, String> {
    let tmdb_key = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        privacy::read_secret(&db, KEY_TMDB_API_KEY)
    };
    let list = tauri::async_runtime::spawn_blocking(move || match provider.as_str() {
        "tmdb" => universal_scraper::search_tmdb(&tmdb_key, &query),
        _ => universal_scraper::search_bangumi(&query),
    })
    .await
    .map_err(|e| format!("刮削任务失败：{e}"))?
    .map_err(|e| e.reason().to_owned())?;

    Ok(list
        .into_iter()
        .map(|c| UniversalCandidateView {
            provider: c.provider,
            external_id: c.external_id,
            title: c.title,
            original_title: c.original_title,
            year: c.year,
            release_date: c.release_date,
            rating: c.rating,
            overview: c.overview,
            poster_url: c.poster_url,
            tags: c.tags,
        })
        .collect())
}

/// 详情页「手动刮削纠错」（对标 VidHub）：将用户点选的 TMDB / Bangumi 候选条目写入当前影片，
/// 并自动下载新海报覆盖本地缓存，同时刷新 FTS5 搜索索引。
#[tauri::command]
pub(crate) async fn apply_manual_metadata(
    state: State<'_, AppState>,
    item_id: String,
    title: String,
    year: Option<i32>,
    release_date: Option<String>,
    rating: Option<f32>,
    overview: Option<String>,
    poster_url: Option<String>,
    tags: Vec<String>,
) -> std::result::Result<(), String> {
    let posters = poster_dir()?;
    let id_clone = item_id.clone();
    let downloaded_poster = if let Some(url) = poster_url.filter(|u| u.starts_with("http")) {
        let dest = posters.join(format!("{id_clone}.jpg"));
        tauri::async_runtime::spawn_blocking(move || {
            media_server::download_poster_to(&url, "", &dest)
        })
        .await
        .unwrap_or(false)
    } else {
        false
    };

    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let id = ItemId::from(item_id);
    let mut item = MediaItemRepo::get(db.conn(), &id)
        .map_err(|e| e.to_string())?
        .ok_or_else(|| format!("条目不存在：{}", id.0))?;
    if !title.trim().is_empty() {
        item.title = title.trim().to_owned();
    }
    if year.is_some() {
        item.year = year;
    }
    if let Some(rd) = release_date.filter(|s| !s.trim().is_empty()) {
        item.release_date = Some(rd);
    }
    if rating.is_some() {
        item.rating = rating;
    }
    if let Some(ov) = overview.filter(|s| !s.trim().is_empty()) {
        item.overview = Some(ov);
    }
    if downloaded_poster {
        item.poster_id = Some(format!("{}.jpg", id.as_str()));
    }
    MediaItemRepo::upsert(db.conn(), &item).map_err(|e| e.to_string())?;
    if !tags.is_empty() {
        let _ = ItemTagRepo::replace_derived(db.conn(), &id, DIM_CATEGORY, &tags);
    }
    let _ = SearchIndexRepo::reindex_item(db.conn(), &id);
    Ok(())
}

/// 打开内置 Tauri 辅助登录窗口（告别 F12 手动复制 Cookie）。
#[tauri::command]
pub(crate) fn open_site_login_window(
    app: AppHandle,
    url: String,
) -> std::result::Result<(), String> {
    let target = url.trim();
    if !target.starts_with("http://") && !target.starts_with("https://") {
        return Err("请填写以 http:// 或 https:// 开头的站点地址".into());
    }
    let parsed = tauri::Url::parse(target).map_err(|e| format!("站点地址无效：{e}"))?;
    if let Some(existing) = app.get_webview_window("site-login") {
        let _ = existing.navigate(parsed);
        let _ = existing.show();
        let _ = existing.set_focus();
        return Ok(());
    }
    tauri::WebviewWindowBuilder::new(&app, "site-login", tauri::WebviewUrl::External(parsed))
        .title("站点登录辅助窗（登录完成后关闭窗口即可）")
        .inner_size(1024.0, 740.0)
        .center()
        .build()
        .map_err(|e| format!("无法打开登录辅助窗：{e}"))?;
    Ok(())
}

// ---------------------------------------------------------------------------
// 6. 声明式站点源插件 + 本地流式代理 + 追更订阅
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SourcePluginView {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) base_url: String,
    pub(crate) has_rankings: bool,
    pub(crate) has_search: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PluginFeedItemView {
    pub(crate) plugin_id: String,
    pub(crate) title: String,
    pub(crate) detail_url: String,
    pub(crate) cover_url: Option<String>,
}

fn plugins_dir() -> std::result::Result<PathBuf, String> {
    let dir = data_dir()?.join("plugins");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir)
}

#[tauri::command]
pub(crate) fn plugin_list() -> std::result::Result<Vec<SourcePluginView>, String> {
    let dir = plugins_dir()?;
    Ok(source_plugin::load_plugins(&dir)
        .into_iter()
        .map(|p| SourcePluginView {
            id: p.id,
            name: p.name,
            version: p.version,
            base_url: p.base_url,
            has_rankings: p.rankings_url.is_some(),
            has_search: p.search_url.is_some(),
        })
        .collect())
}

#[tauri::command]
pub(crate) fn plugin_template() -> String {
    source_plugin::sample_plugin_template().to_owned()
}

#[tauri::command]
pub(crate) fn plugin_save(raw_json: String) -> std::result::Result<SourcePluginView, String> {
    let parsed = source_plugin::parse_plugin_json(&raw_json).map_err(|e| e.reason().to_owned())?;
    let safe_id: String = parsed
        .id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if safe_id.is_empty() {
        return Err("插件 id 只能包含字母、数字、- 和 _".into());
    }
    let dir = plugins_dir()?;
    std::fs::write(dir.join(format!("{safe_id}.json")), raw_json)
        .map_err(|e| format!("保存插件失败：{e}"))?;
    Ok(SourcePluginView {
        id: parsed.id,
        name: parsed.name,
        version: parsed.version,
        base_url: parsed.base_url,
        has_rankings: parsed.rankings_url.is_some(),
        has_search: parsed.search_url.is_some(),
    })
}

#[tauri::command]
pub(crate) fn plugin_delete(plugin_id: String) -> std::result::Result<(), String> {
    let safe_id: String = plugin_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    let path = plugins_dir()?.join(format!("{safe_id}.json"));
    if path.is_file() {
        std::fs::remove_file(path).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn plugin_discover(
    plugin_id: String,
    query: Option<String>,
) -> std::result::Result<Vec<PluginFeedItemView>, String> {
    let dir = plugins_dir()?;
    let plugin = source_plugin::load_plugins(&dir)
        .into_iter()
        .find(|p| p.id == plugin_id)
        .ok_or_else(|| format!("未找到插件：{plugin_id}"))?;
    let list = tauri::async_runtime::spawn_blocking(move || {
        source_plugin::run_plugin_discover(&plugin, query.as_deref())
    })
    .await
    .map_err(|e| format!("插件发现任务失败：{e}"))?
    .map_err(|e| e.reason().to_owned())?;
    Ok(list
        .into_iter()
        .map(|i| PluginFeedItemView {
            plugin_id: i.plugin_id,
            title: i.title,
            detail_url: i.detail_url,
            cover_url: i.cover_url,
        })
        .collect())
}

#[tauri::command]
pub(crate) async fn plugin_resolve_proxy_stream(
    plugin_id: String,
    detail_url: String,
) -> std::result::Result<String, String> {
    let dir = plugins_dir()?;
    let plugin = source_plugin::load_plugins(&dir)
        .into_iter()
        .find(|p| p.id == plugin_id)
        .ok_or_else(|| format!("未找到插件：{plugin_id}"))?;
    let referer = plugin.base_url.clone();
    let stream_url = tauri::async_runtime::spawn_blocking(move || {
        source_plugin::resolve_plugin_stream(&plugin, &detail_url)
    })
    .await
    .map_err(|e| format!("流地址解析异常：{e}"))?
    .map_err(|e| e.reason().to_owned())?;
    let proxied = local_proxy::register_stream(
        stream_url.clone(),
        vec![("Referer".into(), referer)],
    )
    .unwrap_or(stream_url);
    Ok(proxied)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SubscriptionView {
    pub(crate) id: String,
    pub(crate) kind: String,
    pub(crate) name: String,
    pub(crate) query: String,
    pub(crate) plugin_id: Option<String>,
    pub(crate) last_checked_at: Option<i64>,
    pub(crate) last_count: i64,
}

#[tauri::command]
pub(crate) fn subscription_list(
    state: State<'_, AppState>,
) -> std::result::Result<Vec<SubscriptionView>, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let list = SubscriptionRepo::list(db.conn()).map_err(|e| e.to_string())?;
    Ok(list
        .into_iter()
        .map(|s| SubscriptionView {
            id: s.id,
            kind: s.kind,
            name: s.name,
            query: s.query,
            plugin_id: s.plugin_id,
            last_checked_at: s.last_checked_at,
            last_count: s.last_count,
        })
        .collect())
}

#[tauri::command]
pub(crate) fn subscription_add(
    state: State<'_, AppState>,
    kind: String,
    name: String,
    query: String,
    plugin_id: Option<String>,
) -> std::result::Result<SubscriptionView, String> {
    if name.trim().is_empty() || query.trim().is_empty() {
        return Err("请填写订阅名称与追更关键词".into());
    }
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let s = SubscriptionRepo::add(
        db.conn(),
        &kind,
        &name,
        &query,
        plugin_id.as_deref().filter(|p| !p.trim().is_empty()),
    )
    .map_err(|e| e.to_string())?;
    Ok(SubscriptionView {
        id: s.id,
        kind: s.kind,
        name: s.name,
        query: s.query,
        plugin_id: s.plugin_id,
        last_checked_at: s.last_checked_at,
        last_count: s.last_count,
    })
}

#[tauri::command]
pub(crate) fn subscription_delete(
    state: State<'_, AppState>,
    id: String,
) -> std::result::Result<usize, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    SubscriptionRepo::delete(db.conn(), &id).map_err(|e| e.to_string())
}
