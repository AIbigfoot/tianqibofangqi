//! Step 6 (v1.0.0) 桌面端命令：多模态 AI（语义相似 + 以图搜片 + 时间轴高能曲线）、
//! 一核多端局域网服务（手机平板 PWA 串流 + 客厅无线遥控器）与更新检查。

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

use cinema_adapters::multimodal::{
    compute_energy_curve, compute_local_text_embedding, compute_visual_embedding_from_file,
    find_top_similar, SemanticItemInput,
};
use cinema_domain::model::ItemId;
use cinema_infra::repo::{
    BookmarkRepo, EmbeddingRepo, EnergyCurveRepo, EnergyCurveRow, MediaItemRepo, PlaybackRepo,
    PlaybackSnapshot,
};
use cinema_infra::subtitle_repo::SettingRepo;
use cinema_infra::tag_repo::ItemTagRepo;
use cinema_server::{detect_lan_ipv4, start_server, LanServerConfig, RemoteCommand};

use crate::commands::privacy_cmd::trigger_boss_key;
use crate::commands::storage::{poster_dir, resolve_data_dir};
use crate::platform::{self, PlatformInfo};
use crate::state::{AppState, ItemView};

const KEY_LAN_PORT: &str = "lan_server.port";
const KEY_LAN_PIN: &str = "lan_server.pin";

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MultimodalStatusView {
    pub(crate) total_items: usize,
    pub(crate) text_indexed: usize,
    pub(crate) visual_indexed: usize,
    pub(crate) energy_curves: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SimilarItemView {
    pub(crate) score: f32,
    pub(crate) item: ItemView,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct IndexBuildReport {
    pub(crate) indexed: usize,
    pub(crate) skipped: usize,
    pub(crate) total: usize,
    pub(crate) elapsed_ms: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct EnergyCurveView {
    pub(crate) item_id: String,
    pub(crate) buckets: Vec<f32>,
    pub(crate) peak_ms: i64,
    pub(crate) peak_score: f32,
    pub(crate) duration_ms: i64,
    pub(crate) source: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LanServerStatusView {
    pub(crate) running: bool,
    pub(crate) port: u16,
    pub(crate) lan_ip: String,
    pub(crate) lan_url: String,
    pub(crate) pin: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AppUpdateView {
    pub(crate) current_version: String,
    pub(crate) latest_version: Option<String>,
    pub(crate) has_update: bool,
    pub(crate) release_url: Option<String>,
    pub(crate) notes: Option<String>,
    pub(crate) platform: PlatformInfo,
    pub(crate) message: String,
}

fn to_item_view(
    it: &cinema_domain::model::MediaItem,
    progress_map: &HashMap<String, PlaybackSnapshot>,
) -> ItemView {
    let snap = progress_map.get(it.id.as_str());
    let pos = snap.map(|p| p.position_ms).unwrap_or(0);
    let dur = it.duration_ms.or_else(|| snap.and_then(|p| p.duration_ms));
    let resume_percent = match (pos, dur) {
        (p, Some(d)) if p > 5_000 && d > 0 => {
            let pct = ((p as f64 / d as f64) * 100.0).round() as u32;
            if pct >= 95 {
                None
            } else {
                Some(pct.max(1))
            }
        }
        _ => None,
    };
    let watched = snap.map(|p| p.watched).unwrap_or(false)
        || match (pos, dur) {
            (p, Some(d)) if d > 0 => (p as f64 / d as f64) >= 0.92,
            _ => false,
        };
    ItemView {
        id: it.id.as_str().to_string(),
        title: it.title.clone(),
        duration_ms: dur,
        position_ms: pos,
        resume_percent,
        watched,
        missing: false,
        has_poster: it.poster_id.as_deref().map(|s| !s.is_empty()).unwrap_or(false),
        episode_note: None,
        download_state: None,
    }
}

/// 查询多模态 AI 索引状态（语义向量、视觉向量、高能曲线数量）。
#[tauri::command]
pub(crate) fn ai_multimodal_status(state: State<'_, AppState>) -> Result<MultimodalStatusView, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let total_items = MediaItemRepo::count(db.conn()).unwrap_or(0) as usize;
    let text_indexed = EmbeddingRepo::count_by_kind(db.conn(), "text").unwrap_or(0);
    let visual_indexed = EmbeddingRepo::count_by_kind(db.conn(), "visual").unwrap_or(0);
    let energy_curves = EnergyCurveRepo::count(db.conn()).unwrap_or(0);
    Ok(MultimodalStatusView {
        total_items,
        text_indexed,
        visual_indexed,
        energy_curves,
    })
}

/// 为全库生成/刷新 128 维本地语义向量（锁外多核并行计算 + 单事务批量写入，万级片库毫秒级不卡 UI）。
#[tauri::command]
pub(crate) async fn ai_build_semantic_index(
    state: State<'_, AppState>,
) -> Result<IndexBuildReport, String> {
    let db_arc = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        let start = std::time::Instant::now();
        let (items, all_tags) = {
            let db = db_arc.lock().map_err(|_| "数据库锁不可用".to_string())?;
            let items = MediaItemRepo::list(db.conn(), None).map_err(|e| e.to_string())?;
            let all_tags = ItemTagRepo::all(db.conn()).unwrap_or_default();
            (items, all_tags)
        };
        let total = items.len();

        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        let chunk_size = (total.max(1) + workers - 1) / workers;
        let computed: Vec<(String, Vec<f32>)> = std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for chunk in items.chunks(chunk_size) {
                let tags_ref = &all_tags;
                handles.push(scope.spawn(move || {
                    let mut local = Vec::with_capacity(chunk.len());
                    for it in chunk {
                        let mut pairs: Vec<(&str, &str)> = Vec::new();
                        if let Some(m) = tags_ref.get(it.id.as_str()) {
                            for (dim, vals) in m {
                                for v in vals {
                                    pairs.push((dim.as_str(), v.as_str()));
                                }
                            }
                        }
                        let vec = compute_local_text_embedding(&SemanticItemInput {
                            title: &it.title,
                            original_title: it.title_origin.as_deref(),
                            external_code: it.external_code.as_deref(),
                            overview: it.overview.as_deref(),
                            year: it.year,
                            duration_ms: it.duration_ms,
                            tags: pairs,
                        });
                        local.push((it.id.as_str().to_string(), vec));
                    }
                    local
                }));
            }
            let mut merged = Vec::with_capacity(total);
            for h in handles {
                if let Ok(part) = h.join() {
                    merged.extend(part);
                }
            }
            merged
        });

        let mut indexed = 0usize;
        if !computed.is_empty() {
            let db = db_arc.lock().map_err(|_| "数据库锁不可用".to_string())?;
            let _ = db.conn().execute_batch("BEGIN IMMEDIATE;");
            for (id, vec) in &computed {
                if EmbeddingRepo::upsert(db.conn(), id, "text", vec, "local-hash-128").is_ok() {
                    indexed += 1;
                }
            }
            let _ = db.conn().execute_batch("COMMIT;");
        }

        Ok(IndexBuildReport {
            indexed,
            skipped: total.saturating_sub(indexed),
            total,
            elapsed_ms: start.elapsed().as_millis() as u64,
        })
    })
    .await
    .map_err(|e| format!("语义建库任务异常：{e}"))?
}

/// 查找与指定影片（或自然语言关键词）风格最相似的 Top-K 影片。
#[tauri::command]
pub(crate) async fn ai_find_similar_items(
    state: State<'_, AppState>,
    item_id: Option<String>,
    query_text: Option<String>,
    top_k: Option<usize>,
) -> Result<Vec<SimilarItemView>, String> {
    let k = top_k.unwrap_or(24).clamp(1, 80);
    let db_arc = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        let db = db_arc.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let mut corpus_rows = EmbeddingRepo::list_by_kind(db.conn(), "text").unwrap_or_default();

        // 若尚未建库，自动即时构建语义索引
        if corpus_rows.is_empty() {
            let items = MediaItemRepo::list(db.conn(), None).map_err(|e| e.to_string())?;
            let all_tags = ItemTagRepo::all(db.conn()).unwrap_or_default();
            let _ = db.conn().execute_batch("BEGIN IMMEDIATE;");
            for it in &items {
                let mut pairs: Vec<(&str, &str)> = Vec::new();
                if let Some(m) = all_tags.get(it.id.as_str()) {
                    for (dim, vals) in m {
                        for v in vals {
                            pairs.push((dim.as_str(), v.as_str()));
                        }
                    }
                }
                let vec = compute_local_text_embedding(&SemanticItemInput {
                    title: &it.title,
                    original_title: it.title_origin.as_deref(),
                    external_code: it.external_code.as_deref(),
                    overview: it.overview.as_deref(),
                    year: it.year,
                    duration_ms: it.duration_ms,
                    tags: pairs,
                });
                let _ = EmbeddingRepo::upsert(db.conn(), it.id.as_str(), "text", &vec, "local-hash-128");
            }
            let _ = db.conn().execute_batch("COMMIT;");
            corpus_rows = EmbeddingRepo::list_by_kind(db.conn(), "text").unwrap_or_default();
        }

        let query_vec = if let Some(ref id) = item_id {
            if let Some(existing) = corpus_rows.iter().find(|r| r.item_id == *id) {
                existing.vector.clone()
            } else {
                let Some(it) = MediaItemRepo::get(db.conn(), &ItemId(id.clone())).ok().flatten() else {
                    return Err("未找到目标影片".into());
                };
                let tag_map = ItemTagRepo::of_item(db.conn(), &it.id).unwrap_or_default();
                let mut pairs: Vec<(&str, &str)> = Vec::new();
                for (dim, vals) in &tag_map {
                    for v in vals {
                        pairs.push((dim.as_str(), v.as_str()));
                    }
                }
                compute_local_text_embedding(&SemanticItemInput {
                    title: &it.title,
                    original_title: it.title_origin.as_deref(),
                    external_code: it.external_code.as_deref(),
                    overview: it.overview.as_deref(),
                    year: it.year,
                    duration_ms: it.duration_ms,
                    tags: pairs,
                })
            }
        } else if let Some(ref q) = query_text {
            let clean = q.trim();
            if clean.is_empty() {
                return Err("请指定影片 ID 或输入风格描述".into());
            }
            compute_local_text_embedding(&SemanticItemInput {
                title: clean,
                original_title: None,
                external_code: None,
                overview: Some(clean),
                year: None,
                duration_ms: None,
                tags: vec![("category", clean)],
            })
        } else {
            return Err("需要提供 item_id 或 query_text".into());
        };

        let corpus: Vec<(String, Vec<f32>)> = corpus_rows
            .into_iter()
            .map(|r| (r.item_id, r.vector))
            .collect();
        let hits = find_top_similar(&query_vec, &corpus, item_id.as_deref(), k);

        let hit_ids: Vec<&str> = hits.iter().map(|h| h.item_id.as_str()).collect();
        let prog_map = PlaybackRepo::progress_for_ids(db.conn(), &hit_ids).unwrap_or_default();

        let mut out = Vec::with_capacity(hits.len());
        for h in hits {
            if let Ok(Some(it)) = MediaItemRepo::get(db.conn(), &ItemId(h.item_id.clone())) {
                out.push(SimilarItemView {
                    score: (h.score * 100.0).round() / 100.0,
                    item: to_item_view(&it, &prog_map),
                });
            }
        }
        Ok(out)
    })
    .await
    .map_err(|e| format!("相似检索异常：{e}"))?
}

/// 增量构建海报/缩略图 64 维视觉指纹库（用于「以图搜片」）。
#[tauri::command]
pub(crate) async fn ai_build_visual_index(
    state: State<'_, AppState>,
    max_batch: Option<usize>,
) -> Result<IndexBuildReport, String> {
    let limit = max_batch.unwrap_or(1200).clamp(50, 10_000);
    let db_arc = Arc::clone(&state.db);
    let posters = poster_dir()?;
    let thumbs = resolve_data_dir()?.join("thumbs");

    tauri::async_runtime::spawn_blocking(move || {
        let start = std::time::Instant::now();
        let (items, existing_ids) = {
            let db = db_arc.lock().map_err(|_| "数据库锁不可用".to_string())?;
            let items = MediaItemRepo::list(db.conn(), None).map_err(|e| e.to_string())?;
            let existing: std::collections::HashSet<String> =
                EmbeddingRepo::list_by_kind(db.conn(), "visual")
                    .unwrap_or_default()
                    .into_iter()
                    .map(|r| r.item_id)
                    .collect();
            (items, existing)
        };
        let total = items.len();
        let mut candidates: Vec<(String, PathBuf)> = Vec::new();
        let mut skipped = 0usize;

        for it in &items {
            if existing_ids.contains(it.id.as_str()) {
                skipped += 1;
                continue;
            }
            if candidates.len() >= limit {
                break;
            }
            // 优先解码轻量 WebP 缩略图，其次原始海报
            let thumb_candidate = thumbs.join(format!("{}.webp", it.id.as_str()));
            let img_path = if thumb_candidate.is_file() {
                Some(thumb_candidate)
            } else {
                it.poster_id
                    .as_deref()
                    .and_then(|pid| {
                        let direct = posters.join(pid);
                        if direct.is_file() {
                            return Some(direct);
                        }
                        for ext in ["jpg", "webp", "png", "jpeg"] {
                            let p = posters.join(format!("{pid}.{ext}"));
                            if p.is_file() {
                                return Some(p);
                            }
                        }
                        None
                    })
            };
            let Some(path) = img_path else {
                skipped += 1;
                continue;
            };
            candidates.push((it.id.as_str().to_string(), path));
        }

        // 多核并行解码图片并提取 64 维 HSV/梯度视觉指纹（完全在 DB 锁外执行）
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .clamp(1, 8);
        let chunk_size = (candidates.len().max(1) + workers - 1) / workers;
        let computed: Vec<(String, Vec<f32>)> = if candidates.is_empty() {
            Vec::new()
        } else {
            std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for chunk in candidates.chunks(chunk_size) {
                    handles.push(scope.spawn(move || {
                        let mut local = Vec::with_capacity(chunk.len());
                        for (id, path) in chunk {
                            if let Ok(vec) = compute_visual_embedding_from_file(path) {
                                local.push((id.clone(), vec));
                            }
                        }
                        local
                    }));
                }
                let mut merged = Vec::with_capacity(candidates.len());
                for h in handles {
                    if let Ok(part) = h.join() {
                        merged.extend(part);
                    }
                }
                merged
            })
        };

        let indexed = computed.len();
        if !computed.is_empty() {
            let db = db_arc.lock().map_err(|_| "数据库锁不可用".to_string())?;
            let _ = db.conn().execute_batch("BEGIN IMMEDIATE;");
            for (id, vec) in &computed {
                let _ = EmbeddingRepo::upsert(db.conn(), id, "visual", vec, "local-hsv-grad-64");
            }
            let _ = db.conn().execute_batch("COMMIT;");
        }

        Ok(IndexBuildReport {
            indexed,
            skipped,
            total,
            elapsed_ms: start.elapsed().as_millis() as u64,
        })
    })
    .await
    .map_err(|e| format!("视觉建库任务异常：{e}"))?
}

/// 弹出原生图片选择器并执行「以图搜片」（视觉特征余弦检索）。
#[tauri::command]
pub(crate) async fn ai_pick_and_search_image(
    app: AppHandle,
    state: State<'_, AppState>,
    top_k: Option<usize>,
) -> Result<Vec<SimilarItemView>, String> {
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app.dialog()
            .file()
            .set_title("选择一张海报或视频截图进行以图搜片")
            .add_filter("图片文件", &["jpg", "jpeg", "png", "webp"])
            .blocking_pick_file()
    })
    .await
    .map_err(|e| format!("打开文件对话框失败：{e}"))?;

    let Some(file) = picked else {
        return Ok(Vec::new());
    };
    let path = file
        .into_path()
        .map_err(|_| "仅支持本地图片路径".to_string())?;
    ai_search_by_image(state, path.to_string_lossy().into_owned(), top_k).await
}

/// 按本地图片路径执行「以图搜片」。
#[tauri::command]
pub(crate) async fn ai_search_by_image(
    state: State<'_, AppState>,
    image_path: String,
    top_k: Option<usize>,
) -> Result<Vec<SimilarItemView>, String> {
    let k = top_k.unwrap_or(24).clamp(1, 80);
    let path = PathBuf::from(image_path.trim());
    if !path.is_file() {
        return Err("指定的图片文件不存在".into());
    }
    // 如果视觉索引为空，先自动索引一批海报（最多 600 张），保证开箱即用
    let need_bootstrap = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        EmbeddingRepo::count_by_kind(db.conn(), "visual").unwrap_or(0) == 0
    };
    if need_bootstrap {
        let _ = ai_build_visual_index(state.clone(), Some(600)).await;
    }

    let db_arc = Arc::clone(&state.db);
    tauri::async_runtime::spawn_blocking(move || {
        let query_vec = compute_visual_embedding_from_file(&path)?;
        let db = db_arc.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let corpus_rows = EmbeddingRepo::list_by_kind(db.conn(), "visual").unwrap_or_default();
        let corpus: Vec<(String, Vec<f32>)> = corpus_rows
            .into_iter()
            .map(|r| (r.item_id, r.vector))
            .collect();
        let hits = find_top_similar(&query_vec, &corpus, None, k);

        let hit_ids: Vec<&str> = hits.iter().map(|h| h.item_id.as_str()).collect();
        let prog_map = PlaybackRepo::progress_for_ids(db.conn(), &hit_ids).unwrap_or_default();

        let mut out = Vec::with_capacity(hits.len());
        for h in hits {
            if let Ok(Some(it)) = MediaItemRepo::get(db.conn(), &ItemId(h.item_id.clone())) {
                out.push(SimilarItemView {
                    score: (h.score * 100.0).round() / 100.0,
                    item: to_item_view(&it, &prog_map),
                });
            }
        }
        Ok(out)
    })
    .await
    .map_err(|e| format!("以图搜片异常：{e}"))?
}

/// 获取或即时计算指定影片的 48 桶时间轴高能曲线（结合进度条雪碧图与书签）。
#[tauri::command]
pub(crate) async fn ai_get_energy_curve(
    state: State<'_, AppState>,
    item_id: String,
    force_recompute: Option<bool>,
) -> Result<EnergyCurveView, String> {
    let force = force_recompute.unwrap_or(false);
    let data_dir = resolve_data_dir()?;
    let db_arc = Arc::clone(&state.db);

    tauri::async_runtime::spawn_blocking(move || {
        let (cached, duration_ms, bookmarks) = {
            let db = db_arc.lock().map_err(|_| "数据库锁不可用".to_string())?;
            let cached = if force {
                None
            } else {
                EnergyCurveRepo::get(db.conn(), &item_id).ok().flatten()
            };
            let dur = MediaItemRepo::get(db.conn(), &ItemId(item_id.clone()))
                .ok()
                .flatten()
                .and_then(|it| it.duration_ms)
                .unwrap_or(600_000);
            let bms: Vec<i64> = BookmarkRepo::list(db.conn(), &ItemId(item_id.clone()))
                .unwrap_or_default()
                .into_iter()
                .map(|b| b.position_ms)
                .collect();
            (cached, dur, bms)
        };

        let sprite_path = data_dir.join("sprites").join(format!("{item_id}.webp"));
        let has_sprite = sprite_path.is_file();

        // 如果缓存存在且（没有新雪碧图或缓存已基于雪碧图），直接返回缓存
        if let Some(row) = cached {
            if !has_sprite || row.source == "sprite" || row.source == "hybrid" {
                return Ok(EnergyCurveView {
                    item_id: row.item_id,
                    buckets: row.buckets,
                    peak_ms: row.peak_ms,
                    peak_score: row.peak_score,
                    duration_ms: row.duration_ms,
                    source: row.source,
                });
            }
        }

        let res = compute_energy_curve(
            if has_sprite {
                Some(sprite_path.as_path())
            } else {
                None
            },
            6,
            5,
            duration_ms,
            &bookmarks,
        );

        let row = EnergyCurveRow {
            item_id: item_id.clone(),
            buckets: res.buckets.clone(),
            peak_ms: res.peak_ms,
            peak_score: res.peak_score,
            duration_ms,
            source: res.source.clone(),
            updated_at: cinema_infra::now_ms(),
        };
        if let Ok(db) = db_arc.lock() {
            let _ = EnergyCurveRepo::upsert(db.conn(), &row);
        }

        Ok(EnergyCurveView {
            item_id,
            buckets: res.buckets,
            peak_ms: res.peak_ms,
            peak_score: res.peak_score,
            duration_ms,
            source: res.source,
        })
    })
    .await
    .map_err(|e| format!("计算高能曲线失败：{e}"))?
}

// ---------------------------------------------------------------------------
// 一核多端：内嵌局域网服务（手机/平板 PWA 串流 + 客厅无线遥控器）
// ---------------------------------------------------------------------------

#[tauri::command]
pub(crate) fn lan_server_status(state: State<'_, AppState>) -> Result<LanServerStatusView, String> {
    let guard = state
        .lan_server
        .lock()
        .map_err(|_| "局域网服务锁不可用".to_string())?;
    if let Some(handle) = guard.as_ref() {
        return Ok(LanServerStatusView {
            running: handle.is_running(),
            port: handle.port,
            lan_ip: handle.lan_ip.clone(),
            lan_url: handle.lan_url(),
            pin: handle.pin.clone().unwrap_or_default(),
        });
    }
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let port = SettingRepo::get(db.conn(), KEY_LAN_PORT)
        .ok()
        .flatten()
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(8765);
    let pin = SettingRepo::get(db.conn(), KEY_LAN_PIN)
        .ok()
        .flatten()
        .unwrap_or_default();
    let lan_ip = detect_lan_ipv4();
    Ok(LanServerStatusView {
        running: false,
        port,
        lan_ip: lan_ip.clone(),
        lan_url: format!("http://{lan_ip}:{port}"),
        pin,
    })
}

#[tauri::command]
pub(crate) fn lan_server_start(
    app: AppHandle,
    state: State<'_, AppState>,
    port: Option<u16>,
    pin: Option<String>,
) -> Result<LanServerStatusView, String> {
    let port = port.unwrap_or(8765).max(1024);
    let clean_pin = pin
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    // 持久化端口与配对 PIN
    {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let _ = SettingRepo::set(db.conn(), KEY_LAN_PORT, &port.to_string());
        let _ = SettingRepo::set(
            db.conn(),
            KEY_LAN_PIN,
            clean_pin.as_deref().unwrap_or(""),
        );
    }

    let data_dir = resolve_data_dir()?;
    let app_for_remote = app.clone();
    let remote_handler = Arc::new(move |cmd: RemoteCommand| {
        if cmd.action == "boss_key" {
            trigger_boss_key(&app_for_remote);
            return;
        }
        // 将手机遥控器指令广播给桌面主窗口与悬浮播放条
        let _ = app_for_remote.emit("cinema://remote-control", &cmd);
        // 同时唤醒并聚焦主窗口以便方向键响应
        if cmd.action == "play_item" {
            if let Some(w) = app_for_remote.get_webview_window("main") {
                let _ = w.show();
                let _ = w.set_focus();
            }
        }
    });

    let mut guard = state
        .lan_server
        .lock()
        .map_err(|_| "局域网服务锁不可用".to_string())?;
    if let Some(old) = guard.take() {
        old.stop();
    }

    let handle = start_server(
        LanServerConfig {
            bind_addr: "0.0.0.0".into(),
            port,
            pin: clean_pin.clone(),
            data_dir,
            allow_remote: true,
        },
        Some(remote_handler),
    )?;

    let view = LanServerStatusView {
        running: true,
        port: handle.port,
        lan_ip: handle.lan_ip.clone(),
        lan_url: handle.lan_url(),
        pin: clean_pin.unwrap_or_default(),
    };
    *guard = Some(handle);
    Ok(view)
}

#[tauri::command]
pub(crate) fn lan_server_stop(state: State<'_, AppState>) -> Result<LanServerStatusView, String> {
    {
        let mut guard = state
            .lan_server
            .lock()
            .map_err(|_| "局域网服务锁不可用".to_string())?;
        if let Some(old) = guard.take() {
            old.stop();
        }
    }
    lan_server_status(state)
}

// ---------------------------------------------------------------------------
// 平台信息与在线版本检查（v1.0.0 更新通道骨架）
// ---------------------------------------------------------------------------

#[tauri::command]
pub(crate) async fn check_app_update() -> Result<AppUpdateView, String> {
    let platform = platform::current_platform_info();
    let current = platform.version.clone();

    let fetched = tauri::async_runtime::spawn_blocking(|| {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(8))
            .build();
        let resp = agent
            .get("https://api.github.com/repos/AIbigfoot/tianqibofangqi/releases/latest")
            .set("User-Agent", "AI-Cinema/1.0.0")
            .set("Accept", "application/vnd.github+json")
            .call();
        match resp {
            Ok(r) => r.into_string().ok(),
            Err(_) => None,
        }
    })
    .await
    .ok()
    .flatten();

    if let Some(body) = fetched {
        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) {
            let tag = v
                .get("tag_name")
                .and_then(|s| s.as_str())
                .map(|s| s.trim_start_matches('v').to_string());
            let url = v
                .get("html_url")
                .and_then(|s| s.as_str())
                .map(str::to_string);
            let notes = v
                .get("body")
                .and_then(|s| s.as_str())
                .map(|s| s.chars().take(400).collect::<String>());
            let has_update = tag
                .as_deref()
                .map(|t| !t.is_empty() && t != current.as_str())
                .unwrap_or(false);
            let message = if has_update {
                format!("发现新版本 v{}", tag.as_deref().unwrap_or(""))
            } else {
                format!("当前已是最新旗舰版 v{current}")
            };
            return Ok(AppUpdateView {
                current_version: current,
                latest_version: tag,
                has_update,
                release_url: url,
                notes,
                platform,
                message,
            });
        }
    }

    Ok(AppUpdateView {
        current_version: current.clone(),
        latest_version: None,
        has_update: false,
        release_url: Some("https://github.com/AIbigfoot/tianqibofangqi/releases".into()),
        notes: None,
        platform,
        message: format!("当前版本 v{current}（离线或暂无远端 Release 标签）"),
    })
}
