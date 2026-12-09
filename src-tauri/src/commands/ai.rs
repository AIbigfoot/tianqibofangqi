//! 大模型设置与推荐看点总结。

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

use crate::commands::library::*;
use crate::commands::multi::*;
use crate::commands::online::*;
use crate::commands::playback::*;
use crate::commands::privacy_cmd::*;
use crate::commands::scrape::*;
use crate::commands::storage::*;

// ---------------------------------------------------------------------------
// 推荐看点（P-07）：高赞短评 → 大模型总结 → 主机模式横排
// ---------------------------------------------------------------------------

/// 从设置表读取大模型配置。未填写的项回落到默认值；密钥为空即视为未配置。
pub(crate) fn llm_config_from(db: &Database) -> LlmConfig {
    let read = |key: &str| {
        SettingRepo::get(db.conn(), key)
            .ok()
            .flatten()
            .unwrap_or_default()
    };
    let base = normalize_base_url(&read(KEY_LLM_BASE_URL));
    let model = read(KEY_LLM_MODEL).trim().to_owned();
    LlmConfig {
        base_url: if base.is_empty() {
            DEFAULT_LLM_BASE_URL.to_owned()
        } else {
            base
        },
        api_key: privacy::read_secret(db, KEY_LLM_API_KEY).trim().to_owned(),
        model: if model.is_empty() {
            DEFAULT_LLM_MODEL.to_owned()
        } else {
            model
        },
    }
}

pub(crate) fn llm_settings_view(config: &LlmConfig, provider: &str) -> LlmSettingsView {
    LlmSettingsView {
        provider: provider.to_owned(),
        base_url: config.base_url.clone(),
        model: config.model.clone(),
        has_key: !config.api_key.is_empty(),
    }
}

/// 识别当前服务商：优先用已保存的选择；没有记录时按接口地址推断。
pub(crate) fn llm_provider_from(db: &Database, config: &LlmConfig) -> &'static str {
    let stored = SettingRepo::get(db.conn(), KEY_LLM_PROVIDER)
        .ok()
        .flatten()
        .unwrap_or_default();
    match stored.trim() {
        "deepseek" => "deepseek",
        "openai" => "openai",
        "custom" => "custom",
        _ => {
            if config.base_url.contains("deepseek") {
                "deepseek"
            } else if config.base_url.contains("openai") {
                "openai"
            } else {
                "custom"
            }
        }
    }
}

/// 读取大模型配置（不回显密钥，只回报是否已配置）。
#[tauri::command]
pub(crate) fn llm_settings(state: State<'_, AppState>) -> std::result::Result<LlmSettingsView, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let config = llm_config_from(&db);
    let provider = llm_provider_from(&db, &config);
    Ok(llm_settings_view(&config, provider))
}

/// 保存大模型配置。密钥留空表示保留已保存的密钥（与 Cookie 的处理方式一致）。
///
/// 预置服务商（DeepSeek / OpenAI）的接口地址与可选模型由后端固化，界面只让用户选模型；
/// 「自定义」才使用界面上填的地址与模型名。
#[tauri::command]
pub(crate) fn save_llm_settings(
    state: State<'_, AppState>,
    provider: String,
    base_url: String,
    api_key: String,
    model: String,
) -> std::result::Result<LlmSettingsView, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let provider = match provider.trim() {
        "openai" => "openai",
        "custom" => "custom",
        _ => "deepseek",
    };
    let model = |fallback: &str| {
        let raw = model.trim();
        if raw.is_empty() {
            fallback.to_owned()
        } else {
            raw.to_owned()
        }
    };
    let (base, model) = match provider {
        "openai" => (OPENAI_BASE_URL.to_owned(), model("gpt-4o-mini")),
        "custom" => {
            let base = normalize_base_url(&base_url);
            let base = if base.is_empty() {
                DEFAULT_LLM_BASE_URL.to_owned()
            } else {
                base
            };
            (base, model(DEFAULT_LLM_MODEL))
        }
        _ => (DEFAULT_LLM_BASE_URL.to_owned(), model(DEFAULT_LLM_MODEL)),
    };
    // 预置服务商只接受列表内的模型名，避免手填错字导致每次都调用失败
    let allowed: &[&str] = match provider {
        "openai" => &OPENAI_MODELS,
        "custom" => &[],
        _ => &DEEPSEEK_MODELS,
    };
    let model = if allowed.is_empty() || allowed.contains(&model.as_str()) {
        model
    } else {
        allowed.first().copied().unwrap_or(DEFAULT_LLM_MODEL).to_owned()
    };
    let key = api_key.trim();
    if !key.is_empty() {
        privacy::write_secret(&db, KEY_LLM_API_KEY, key)?;
    }
    SettingRepo::set(db.conn(), KEY_LLM_PROVIDER, provider).map_err(|e| e.to_string())?;
    SettingRepo::set(db.conn(), KEY_LLM_BASE_URL, &base).map_err(|e| e.to_string())?;
    SettingRepo::set(db.conn(), KEY_LLM_MODEL, &model).map_err(|e| e.to_string())?;
    let config = llm_config_from(&db);
    Ok(llm_settings_view(&config, provider))
}

/// 推荐横排的一条候选：影片 + 该片的短评 + 可能已有的缓存。
pub(crate) struct RecommendPick {
    pub(crate) item: CommentedItem,
    pub(crate) comments: Vec<ScrapedComment>,
    pub(crate) cached: Option<CachedHighlight>,
}

/// 推荐看点：随机挑若干部带短评的影片，把高赞评论总结成一句核心看点。
///
/// 「换一批」优先取还没生成过的条目，确保每批都有新内容；生成过的直接读缓存，
/// 不再请求大模型。大模型不可用时退回本地提炼，不让界面空着。
#[tauri::command]
pub(crate) async fn recommend_highlights(
    state: State<'_, AppState>,
    limit: Option<usize>,
) -> std::result::Result<RecommendView, String> {
    let limit = limit.unwrap_or(RECOMMEND_LIMIT).clamp(1, 30);
    let (mut picks, config) = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let config = llm_config_from(&db);
        let candidates = MetadataRepo::commented_items(db.conn()).map_err(|e| e.to_string())?;
        if candidates.is_empty() {
            return Ok(RecommendView {
                items: Vec::new(),
                llm: config.ready(),
                requested: false,
                message: Some(
                    "库内还没有带短评的影片：先在「元数据」里补齐全库，再来看看推荐".into(),
                ),
            });
        }
        let cached = MetadataRepo::cached_highlights(db.conn()).map_err(|e| e.to_string())?;
        // 评论条数变了说明重新刮削过，旧看点已过期，按未生成处理
        let mut fresh: Vec<CommentedItem> = Vec::new();
        let mut known: Vec<(CommentedItem, CachedHighlight)> = Vec::new();
        for item in candidates {
            match cached.get(&item.id.0) {
                // 配置了大模型后，旧的「本地提炼」缓存视为未生成，让下次刷新改用大模型
                Some(highlight)
                    if highlight.comment_count == item.comment_count
                        && !(config.ready() && highlight.source == "local") =>
                {
                    known.push((item, highlight.clone()));
                }
                _ => fresh.push(item),
            }
        }
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x5eed);
        shuffle_in_place(&mut fresh, seed);
        shuffle_in_place(&mut known, seed ^ 0x9e37_79b9);

        let take_fresh = fresh.len().min(limit);
        let mut picks: Vec<RecommendPick> = Vec::new();
        for item in fresh.into_iter().take(take_fresh) {
            let comments = MetadataRepo::comments(db.conn(), &item.id).unwrap_or_default();
            picks.push(RecommendPick {
                item,
                comments,
                cached: None,
            });
        }
        for (item, highlight) in known.into_iter().take(limit - take_fresh) {
            let comments = MetadataRepo::comments(db.conn(), &item.id).unwrap_or_default();
            picks.push(RecommendPick {
                item,
                comments,
                cached: Some(highlight),
            });
        }
        (picks, config)
    };

    let mut message = None;
    let mut llm_used = config.ready();
    let mut requested = false;
    if picks.iter().any(|pick| pick.cached.is_none()) {
        // 先把要总结的条目整理成「标题 + 番号 + 高赞评论」，在阻塞线程里一次性请求
        let pending: Vec<usize> = picks
            .iter()
            .enumerate()
            .filter(|(_, pick)| pick.cached.is_none())
            .map(|(idx, _)| idx)
            .collect();
        let payload: Vec<HighlightInput> = pending
            .iter()
            .map(|&idx| {
                let pick = &picks[idx];
                HighlightInput {
                    title: pick.item.title.clone(),
                    code: pick.item.code.clone(),
                    overview: pick.item.overview.clone(),
                    tags: pick.item.tags.clone(),
                    comments: pick.comments.clone(),
                    web: Vec::new(),
                }
            })
            .collect();

        let mut generated: Vec<Option<String>> = vec![None; pending.len()];
        let mut extra_counts: Vec<usize> = vec![0; pending.len()];
        if config.ready() {
            let cfg = config.clone();
            requested = true;
            let result = tauri::async_runtime::spawn_blocking(move || {
                let mut extra_counts: Vec<usize> = Vec::with_capacity(payload.len());
                let enriched: Vec<HighlightInput> = payload
                    .into_iter()
                    .map(|mut input| {
                        // 联网检索：按番号精确过滤，避免把相邻番号的资料喂给模型
                        let query = recommend_search_query(&input.code, &input.title);
                        input.web = if query.is_empty() {
                            Vec::new()
                        } else {
                            search_snippets(&query, input.code.as_deref()).unwrap_or_default()
                        };
                        // 简介、标签与联网结果都算「短评之外的资料」
                        let extra = input.web.len()
                            + usize::from(!input.overview.trim().is_empty())
                            + input.tags.split('、').filter(|tag| !tag.trim().is_empty()).count();
                        extra_counts.push(extra);
                        std::thread::sleep(std::time::Duration::from_millis(250));
                        input
                    })
                    .collect();
                (summarize_highlights(&cfg, &enriched), extra_counts)
            })
            .await;
            match result {
                Ok((Ok(list), counts)) => {
                    generated = list;
                    extra_counts = counts;
                }
                Ok((Err(err), _)) => {
                    message = Some(format!("大模型总结失败，已改用本地提炼：{}", err.reason()));
                }
                Err(err) => message = Some(format!("总结任务异常，已改用本地提炼：{err}")),
            }
        } else {
            llm_used = false;
            message = Some(
                "未配置大模型：当前按高赞评论本地提炼；可在「元数据」里选择服务商并填写 API Key"
                    .into(),
            );
        }

        {
            let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
            for (slot, &idx) in pending.iter().enumerate() {
                let text = generated
                    .get(slot)
                    .and_then(|text| text.clone())
                    .unwrap_or_else(|| fallback_highlight(&picks[idx].comments));
                let source = if generated.get(slot).and_then(|t| t.as_ref()).is_some() {
                    "llm"
                } else {
                    "local"
                };
                let extra_count = if source == "llm" {
                    extra_counts.get(slot).copied().unwrap_or(0)
                } else {
                    0
                };
                let _ = MetadataRepo::save_highlight(
                    db.conn(),
                    &picks[idx].item.id,
                    &text,
                    picks[idx].item.comment_count,
                    extra_count as i64,
                    source,
                    if source == "llm" {
                        Some(config.model.as_str())
                    } else {
                        None
                    },
                );
                picks[idx].cached = Some(CachedHighlight {
                    text,
                    comment_count: picks[idx].item.comment_count,
                    source: source.to_owned(),
                    extra_count: extra_count as i64,
                });
            }
        }
    }

    let mut items: Vec<RecommendItemView> = picks
        .into_iter()
        .filter_map(|pick| {
            let highlight = pick.cached?;
            let text = if highlight.text.trim().is_empty() {
                fallback_highlight(&pick.comments)
            } else {
                highlight.text
            };
            Some(RecommendItemView {
                item_id: pick.item.id.0.clone(),
                title: pick.item.title.clone(),
                code: pick.item.code.clone(),
                rating: pick.item.rating,
                has_poster: pick.item.has_poster,
                highlight: text,
                likes: pick.comments.first().map(|c| c.likes).unwrap_or(0),
                comments: pick.comments.len().min(10),
                sources: highlight.extra_count.max(0) as usize,
                source: highlight.source,
            })
        })
        .collect();
    let order_seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1);
    shuffle_in_place(&mut items, order_seed);

    Ok(RecommendView {
        items,
        llm: llm_used,
        requested,
        message,
    })
}

/// 联网检索用的关键词：番号优先（能精确命中同一部片），再补片名与「影评 看点」。
pub(crate) fn recommend_search_query(code: &Option<String>, title: &str) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(code) = code.as_deref().map(str::trim).filter(|code| !code.is_empty()) {
        parts.push(code.to_owned());
    }
    let title = title.trim();
    if !title.is_empty() && !parts.iter().any(|part| part == title) {
        parts.push(title.to_owned());
    }
    if parts.is_empty() {
        return String::new();
    }
    parts.push("影评 看点".to_owned());
    parts.join(" ")
}

/// 本地兜底：评论太短或没有可用句子时，至少给一句原文摘录，避免出现空卡片。
pub(crate) fn fallback_highlight(comments: &[ScrapedComment]) -> String {
    let local = local_highlight(comments);
    if !local.is_empty() {
        return local;
    }
    comments
        .first()
        .map(|comment| comment.content.trim().chars().take(48).collect::<String>())
        .unwrap_or_default()
}

/// 无第三方依赖的洗牌（xorshift）：推荐只需要「每次顺序不同」，不需要密码学随机。
pub(crate) fn shuffle_in_place<T>(slice: &mut [T], seed: u64) {
    let mut state = seed | 1;
    for i in (1..slice.len()).rev() {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let j = (state % (i as u64 + 1)) as usize;
        slice.swap(i, j);
    }
}



// ---------------------------------------------------------------------------
// Step 3：AI 影院大脑命令面（GPU ASR 模型管理 / 双语字幕导出 / 自然语言搜片 /
//         AI 元数据翻译 / 同义标签归一 / 代理多引擎联网检索）
// ---------------------------------------------------------------------------

pub(crate) const KEY_ASR_MODEL_PATH: &str = "asr.model_path";
pub(crate) const KEY_ASR_SERVER_URL: &str = "asr.server_url";
pub(crate) const KEY_WEBSEARCH_ENGINE: &str = "search.engine";
pub(crate) const KEY_WEBSEARCH_ENDPOINT: &str = "search.endpoint";
pub(crate) const KEY_WEBSEARCH_API_KEY: &str = "search.api_key";

pub(crate) fn asr_models_dir() -> std::result::Result<PathBuf, String> {
    Ok(data_dir()?.join("ai_models").join("asr"))
}

pub(crate) fn asr_engine_dir() -> std::result::Result<PathBuf, String> {
    Ok(data_dir()?.join("ai_models").join("runtime"))
}

/// 同步 DB 中的模型路径、LLM 凭据与影片术语表到 `cinema_adapters::subtitle` 运行期覆盖项。
pub(crate) fn sync_asr_runtime_from_db(db: &Database, glossary: Option<String>) {
    let models_dir = asr_models_dir().ok();
    let engine_dir = asr_engine_dir().ok();

    let mut active_model = SettingRepo::get(db.conn(), KEY_ASR_MODEL_PATH)
        .ok()
        .flatten()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty() && Path::new(s).exists());

    // 若未显式选定，自动检测模型目录中已安装的任意模型
    if active_model.is_none() {
        if let (Some(md), Some(ed)) = (models_dir.as_deref(), engine_dir.as_deref()) {
            for spec in cinema_adapters::asr_models::ASR_CATALOG {
                if spec.kind == cinema_adapters::asr_models::ArtifactKind::Model {
                    if let Some(p) = cinema_adapters::asr_models::installed_path(spec, md, ed) {
                        active_model = Some(p.to_string_lossy().into_owned());
                        break;
                    }
                }
            }
        }
    }

    let server_url = SettingRepo::get(db.conn(), KEY_ASR_SERVER_URL)
        .ok()
        .flatten()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let llm = llm_config_from(db);
    let (llm_base, llm_key, llm_model) = if llm.ready() {
        (Some(llm.base_url), Some(llm.api_key), Some(llm.model))
    } else {
        (None, None, None)
    };

    cinema_adapters::subtitle::set_local_asr_override(
        cinema_adapters::subtitle::LocalAsrRuntimeOverride {
            model_path: active_model,
            engine_dir: engine_dir.map(|p| p.to_string_lossy().into_owned()),
            server_url,
            llm_base,
            llm_key,
            llm_model,
            glossary,
        },
    );
}

/// 在启动实时字幕会话前，同步当前播放影片的片名/演员/系列/类别作为语境翻译词典。
pub(crate) fn sync_asr_runtime_for_item(state: &AppState, item_id: Option<&ItemId>) {
    let Ok(db) = state.db.lock() else {
        return;
    };
    let glossary = item_id.and_then(|id| {
        let item = MediaItemRepo::get(db.conn(), id).ok()??;
        let tags_map = ItemTagRepo::all(db.conn()).ok().unwrap_or_default();
        let mut parts = vec![item.title];
        if let Some(code) = item.external_code.filter(|c| !c.trim().is_empty()) {
            parts.push(code);
        }
        if let Some(item_tags) = tags_map.get(id.as_str()) {
            for dim in [DIM_ACTOR, DIM_SERIES, DIM_CATEGORY, DIM_MAKER] {
                if let Some(vals) = item_tags.get(dim) {
                    for v in vals.iter().take(6) {
                        parts.push(v.clone());
                    }
                }
            }
        }
        Some(parts.join(" / "))
    });
    sync_asr_runtime_from_db(&db, glossary);
}

/// 启动时加载代理多引擎联网检索配置。
pub(crate) fn init_websearch_from_db(db: &Database) {
    let engine = SettingRepo::get(db.conn(), KEY_WEBSEARCH_ENGINE)
        .ok()
        .flatten()
        .unwrap_or_else(|| "auto".into());
    let endpoint = SettingRepo::get(db.conn(), KEY_WEBSEARCH_ENDPOINT)
        .ok()
        .flatten()
        .unwrap_or_default();
    let api_key = privacy::read_secret(db, KEY_WEBSEARCH_API_KEY);
    cinema_adapters::websearch::set_websearch_config(cinema_adapters::websearch::WebSearchConfig {
        engine,
        endpoint,
        api_key,
    });
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AsrArtifactView {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) kind: String,
    pub(crate) size_mb: u32,
    pub(crate) recommended: bool,
    pub(crate) description: String,
    pub(crate) installed: bool,
    pub(crate) installed_path: Option<String>,
    pub(crate) active: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AsrModelsStatusView {
    pub(crate) artifacts: Vec<AsrArtifactView>,
    pub(crate) active_model_path: Option<String>,
    pub(crate) engine_ready: bool,
    pub(crate) asr_server_url: String,
    pub(crate) models_dir: String,
    pub(crate) engine_dir: String,
    pub(crate) llm_ready: bool,
}

#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AsrDownloadProgressView {
    pub(crate) id: String,
    pub(crate) downloaded_bytes: u64,
    pub(crate) total_bytes: Option<u64>,
    pub(crate) percent: u32,
    pub(crate) done: bool,
    pub(crate) error: Option<String>,
}

#[tauri::command]
pub(crate) fn asr_models_status(
    state: State<'_, AppState>,
) -> std::result::Result<AsrModelsStatusView, String> {
    let models_dir = asr_models_dir()?;
    let engine_dir = asr_engine_dir()?;
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    sync_asr_runtime_from_db(&db, None);

    let ov = cinema_adapters::subtitle::local_asr_override();
    let active_model_path = ov.model_path.clone();
    let asr_server_url = ov.server_url.unwrap_or_default();
    let llm_ready = llm_config_from(&db).ready();

    let mut engine_ready = !asr_server_url.is_empty();
    let mut artifacts = Vec::new();
    for spec in cinema_adapters::asr_models::ASR_CATALOG {
        let installed_p =
            cinema_adapters::asr_models::installed_path(spec, &models_dir, &engine_dir);
        if spec.kind == cinema_adapters::asr_models::ArtifactKind::Runtime && installed_p.is_some()
        {
            engine_ready = true;
        }
        let path_str = installed_p.as_ref().map(|p| p.to_string_lossy().into_owned());
        let active = path_str.is_some() && path_str == active_model_path;
        artifacts.push(AsrArtifactView {
            id: spec.id.to_owned(),
            name: spec.name.to_owned(),
            kind: match spec.kind {
                cinema_adapters::asr_models::ArtifactKind::Model => "model".into(),
                cinema_adapters::asr_models::ArtifactKind::Runtime => "runtime".into(),
            },
            size_mb: spec.size_mb,
            recommended: spec.recommended,
            description: spec.description.to_owned(),
            installed: installed_p.is_some(),
            installed_path: path_str,
            active,
        });
    }

    Ok(AsrModelsStatusView {
        artifacts,
        active_model_path,
        engine_ready,
        asr_server_url,
        models_dir: models_dir.to_string_lossy().into_owned(),
        engine_dir: engine_dir.to_string_lossy().into_owned(),
        llm_ready,
    })
}

#[tauri::command]
pub(crate) async fn asr_download_artifact(
    app: AppHandle,
    state: State<'_, AppState>,
    artifact_id: String,
) -> std::result::Result<String, String> {
    let spec = cinema_adapters::asr_models::find_spec(&artifact_id)
        .ok_or_else(|| format!("未知的模型或组件 id：{artifact_id}"))?;
    let models_dir = asr_models_dir()?;
    let engine_dir = asr_engine_dir()?;
    let db_arc = Arc::clone(&state.db);
    let app_emit = app.clone();
    let id_clone = artifact_id.clone();

    let saved = tauri::async_runtime::spawn_blocking(move || {
        let res = cinema_adapters::asr_models::download_artifact(
            spec,
            &models_dir,
            &engine_dir,
            |done, total| {
                let percent = total
                    .filter(|&t| t > 0)
                    .map(|t| ((done.saturating_mul(100)) / t).min(100) as u32)
                    .unwrap_or(0);
                let _ = app_emit.emit(
                    "cinema://asr-download-progress",
                    AsrDownloadProgressView {
                        id: id_clone.clone(),
                        downloaded_bytes: done,
                        total_bytes: total,
                        percent,
                        done: false,
                        error: None,
                    },
                );
            },
        );
        match res {
            Ok(path) => {
                let path_str = path.to_string_lossy().into_owned();
                if spec.kind == cinema_adapters::asr_models::ArtifactKind::Model {
                    if let Ok(db) = db_arc.lock() {
                        let _ = SettingRepo::set(db.conn(), KEY_ASR_MODEL_PATH, &path_str);
                        sync_asr_runtime_from_db(&db, None);
                    }
                } else if let Ok(db) = db_arc.lock() {
                    sync_asr_runtime_from_db(&db, None);
                }
                let _ = app_emit.emit(
                    "cinema://asr-download-progress",
                    AsrDownloadProgressView {
                        id: id_clone,
                        downloaded_bytes: 0,
                        total_bytes: None,
                        percent: 100,
                        done: true,
                        error: None,
                    },
                );
                Ok(path_str)
            }
            Err(err) => {
                let msg = err.reason().to_owned();
                let _ = app_emit.emit(
                    "cinema://asr-download-progress",
                    AsrDownloadProgressView {
                        id: id_clone,
                        downloaded_bytes: 0,
                        total_bytes: None,
                        percent: 0,
                        done: true,
                        error: Some(msg.clone()),
                    },
                );
                Err(msg)
            }
        }
    })
    .await
    .map_err(|e| format!("下载任务异常：{e}"))??;

    Ok(saved)
}

#[tauri::command]
pub(crate) fn asr_select_model(
    state: State<'_, AppState>,
    model_path: Option<String>,
    server_url: Option<String>,
) -> std::result::Result<(), String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    if let Some(path) = model_path {
        let trimmed = path.trim();
        if !trimmed.is_empty() && !Path::new(trimmed).exists() {
            return Err(format!("模型文件不存在：{trimmed}"));
        }
        SettingRepo::set(db.conn(), KEY_ASR_MODEL_PATH, trimmed).map_err(|e| e.to_string())?;
    }
    if let Some(url) = server_url {
        SettingRepo::set(db.conn(), KEY_ASR_SERVER_URL, url.trim()).map_err(|e| e.to_string())?;
    }
    sync_asr_runtime_from_db(&db, None);
    Ok(())
}

/// 将指定条目的字幕轨道导出为标准双语 `.srt` 或 `.ass` 文件。
#[tauri::command]
pub(crate) fn subtitle_export_file(
    state: State<'_, AppState>,
    item_id: String,
    format: String,
    dest_path: String,
) -> std::result::Result<usize, String> {
    let id = ItemId::from(item_id.as_str());
    let (title, tracks) = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let item = MediaItemRepo::get(db.conn(), &id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "条目不存在".to_string())?;
        let tracks = cinema_infra::subtitle_repo::SubtitleTrackRepo::list_by_item(db.conn(), &id)
            .map_err(|e| e.to_string())?;
        (item.title, tracks)
    };
    let track = tracks
        .into_iter()
        .find(|t| !t.cues.is_empty())
        .ok_or_else(|| "当前影片没有可导出的已保存字幕轨道".to_string())?;
    let content = if format.eq_ignore_ascii_case("ass") {
        cinema_adapters::asr_models::format_ass(&track.cues, &title)
    } else {
        cinema_adapters::asr_models::format_srt(&track.cues)
    };
    std::fs::write(&dest_path, content.as_bytes())
        .map_err(|e| format!("写入字幕文件失败：{e}"))?;
    Ok(track.cues.len())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NaturalSearchPlanView {
    pub(crate) text: String,
    pub(crate) filters: std::collections::BTreeMap<String, Vec<String>>,
    pub(crate) sort: String,
    pub(crate) explanation: String,
    pub(crate) engine: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct NaturalSearchResultView {
    pub(crate) plan: NaturalSearchPlanView,
    pub(crate) items: Vec<ItemView>,
    pub(crate) total: usize,
}

/// AI 自然语言搜片：解析自然语言意图为结构化检索方案并返回命中影片。
#[tauri::command]
pub(crate) async fn ai_natural_search(
    state: State<'_, AppState>,
    prompt: String,
) -> std::result::Result<NaturalSearchResultView, String> {
    let (llm_cfg, catalog) = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let llm_cfg = llm_config_from(&db);
        let dims = DimensionRepo::list(db.conn()).map_err(|e| e.to_string())?;
        let mut catalog = Vec::with_capacity(dims.len());
        for d in dims {
            let tags = TagRepo::usage_by_dimension(db.conn(), &d.id)
                .unwrap_or_default()
                .into_iter()
                .take(40)
                .map(|u| u.name)
                .collect();
            catalog.push(cinema_adapters::llm::DimensionCatalogEntry {
                id: d.id,
                label: d.label,
                sample_tags: tags,
            });
        }
        (llm_cfg, catalog)
    };

    let plan = tauri::async_runtime::spawn_blocking(move || {
        cinema_adapters::llm::parse_natural_query(&llm_cfg, &prompt, &catalog)
    })
    .await
    .map_err(|e| format!("自然语言解析失败：{e}"))?;

    let hits = SearchService::search(
        state.store.as_ref(),
        &SearchQuery {
            text: plan.text.clone(),
            filters: plan.filters.clone(),
            sort: SortMode::from_tag(&plan.sort),
            source_id: None,
        },
    )
    .map_err(|e| e.reason().to_string())?;
    let total = hits.len();
    let items = build_item_views(&state, hits)?;

    Ok(NaturalSearchResultView {
        plan: NaturalSearchPlanView {
            text: plan.text,
            filters: plan.filters,
            sort: plan.sort,
            explanation: plan.explanation,
            engine: plan.engine,
        },
        items,
        total,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TranslateItemView {
    pub(crate) item_id: String,
    pub(crate) title: String,
    pub(crate) overview: String,
}

/// AI 翻译单部影片的标题与简介（遵守人工锁定字段保护）。
#[tauri::command]
pub(crate) async fn ai_translate_item(
    state: State<'_, AppState>,
    item_id: String,
) -> std::result::Result<TranslateItemView, String> {
    let id = ItemId::from(item_id.as_str());
    let (llm_cfg, item) = {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        let cfg = llm_config_from(&db);
        let item = MediaItemRepo::get(db.conn(), &id)
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "条目不存在".to_string())?;
        (cfg, item)
    };

    let orig_title = item.title.clone();
    let orig_overview = item.overview.clone().unwrap_or_default();
    let translated = tauri::async_runtime::spawn_blocking(move || {
        cinema_adapters::llm::translate_metadata(&llm_cfg, &orig_title, &orig_overview)
    })
    .await
    .map_err(|e| format!("AI 翻译任务失败：{e}"))?
    .map_err(|e| e.reason().to_owned())?;

    let mut updated = item;
    let locked = updated.field_locks.as_deref().unwrap_or("");
    if !locked.contains("title") && !translated.title.is_empty() {
        if updated.title_origin.is_none() {
            updated.title_origin = Some(updated.title.clone());
        }
        updated.title = translated.title.clone();
    }
    if !locked.contains("overview") && !translated.overview.is_empty() {
        updated.overview = Some(translated.overview.clone());
    }
    {
        let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
        MediaItemRepo::save_scraped(db.conn(), &updated).map_err(|e| e.to_string())?;
        SearchIndexRepo::reindex_item(db.conn(), &id).map_err(|e| e.to_string())?;
    }

    Ok(TranslateItemView {
        item_id,
        title: updated.title,
        overview: updated.overview.unwrap_or_default(),
    })
}

#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TagMergeSuggestionView {
    pub(crate) dimension_id: String,
    pub(crate) dimension_label: String,
    pub(crate) canonical: String,
    pub(crate) aliases: Vec<String>,
}

/// 扫描全库标签维度，预览可安全归并的同义标签（不改库）。
#[tauri::command]
pub(crate) fn ai_tag_normalization_preview(
    state: State<'_, AppState>,
) -> std::result::Result<Vec<TagMergeSuggestionView>, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let dims = DimensionRepo::list(db.conn()).map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for dim in dims {
        let names: Vec<String> = TagRepo::usage_by_dimension(db.conn(), &dim.id)
            .unwrap_or_default()
            .into_iter()
            .map(|u| u.name)
            .collect();
        for sug in cinema_adapters::llm::suggest_tag_normalizations(&dim.id, &names) {
            out.push(TagMergeSuggestionView {
                dimension_id: sug.dimension_id,
                dimension_label: dim.label.clone(),
                canonical: sug.canonical,
                aliases: sug.aliases,
            });
        }
    }
    Ok(out)
}

/// 执行同义标签归并：将旧别名下的全部影片统一迁移到标准标签（同时登记别名），并清理冗余别名标签。
#[tauri::command]
pub(crate) fn ai_tag_normalization_apply(
    state: State<'_, AppState>,
    suggestions: Vec<TagMergeSuggestionView>,
) -> std::result::Result<usize, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let conn = db.conn();
    let mut merged_items = 0usize;
    for sug in suggestions {
        let canonical_id =
            TagRepo::ensure(conn, &sug.dimension_id, &sug.canonical, &sug.aliases)
                .map_err(|e| e.to_string())?;
        let existing_rows =
            TagRepo::list_by_dimension(conn, &sug.dimension_id).map_err(|e| e.to_string())?;
        for alias in &sug.aliases {
            let ids = ItemTagRepo::item_ids_named(conn, &sug.dimension_id, alias)
                .map_err(|e| e.to_string())?;
            for raw_id in &ids {
                let item_id = ItemId::from(raw_id.as_str());
                ItemTagRepo::set(
                    conn,
                    &item_id,
                    &canonical_id,
                    cinema_infra::tag_repo::TagOrigin::User,
                    false,
                )
                .map_err(|e| e.to_string())?;
                SearchIndexRepo::reindex_item(conn, &item_id).map_err(|e| e.to_string())?;
                merged_items += 1;
            }
            if let Some(alias_row) = existing_rows
                .iter()
                .find(|r| r.name.eq_ignore_ascii_case(alias) && r.id != canonical_id)
            {
                let _ = TagRepo::delete_value(conn, &alias_row.id);
            }
        }
    }
    Ok(merged_items)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WebSearchSettingsView {
    pub(crate) engine: String,
    pub(crate) endpoint: String,
    pub(crate) has_key: bool,
    pub(crate) proxy_detected: Option<String>,
}

#[tauri::command]
pub(crate) fn websearch_settings(
    state: State<'_, AppState>,
) -> std::result::Result<WebSearchSettingsView, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let engine = SettingRepo::get(db.conn(), KEY_WEBSEARCH_ENGINE)
        .ok()
        .flatten()
        .unwrap_or_else(|| "auto".into());
    let endpoint = SettingRepo::get(db.conn(), KEY_WEBSEARCH_ENDPOINT)
        .ok()
        .flatten()
        .unwrap_or_default();
    let key = privacy::read_secret(&db, KEY_WEBSEARCH_API_KEY);
    Ok(WebSearchSettingsView {
        engine,
        endpoint,
        has_key: !key.is_empty(),
        proxy_detected: cinema_adapters::websearch::detect_system_proxy(),
    })
}

#[tauri::command]
pub(crate) fn save_websearch_settings(
    state: State<'_, AppState>,
    engine: String,
    endpoint: String,
    api_key: String,
) -> std::result::Result<WebSearchSettingsView, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let eff_key = if api_key.trim().is_empty() {
        privacy::read_secret(&db, KEY_WEBSEARCH_API_KEY)
    } else {
        let trimmed = api_key.trim().to_owned();
        privacy::write_secret(&db, KEY_WEBSEARCH_API_KEY, &trimmed)?;
        trimmed
    };
    let effective = cinema_adapters::websearch::set_websearch_config(
        cinema_adapters::websearch::WebSearchConfig {
            engine,
            endpoint,
            api_key: eff_key,
        },
    );
    SettingRepo::set(db.conn(), KEY_WEBSEARCH_ENGINE, &effective.engine)
        .map_err(|e| e.to_string())?;
    SettingRepo::set(db.conn(), KEY_WEBSEARCH_ENDPOINT, &effective.endpoint)
        .map_err(|e| e.to_string())?;
    Ok(WebSearchSettingsView {
        engine: effective.engine,
        endpoint: effective.endpoint,
        has_key: !effective.api_key.is_empty(),
        proxy_detected: cinema_adapters::websearch::detect_system_proxy(),
    })
}

/// 台词全文检索命中项（AI 影院 2.0：搜一句台词直达视频对应秒数）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DialogueHitView {
    pub(crate) item_id: String,
    pub(crate) title: String,
    pub(crate) has_poster: bool,
    pub(crate) lang: String,
    pub(crate) start_ms: i64,
    pub(crate) end_ms: i64,
    pub(crate) text: String,
}

#[tauri::command]
pub(crate) fn ai_search_dialogue(
    state: State<'_, AppState>,
    query: String,
    limit: Option<usize>,
) -> std::result::Result<Vec<DialogueHitView>, String> {
    let db = state.db.lock().map_err(|_| "数据库锁不可用".to_string())?;
    let hits = cinema_infra::subtitle_repo::SubtitleTrackRepo::search_dialogue(
        db.conn(),
        &query,
        limit.unwrap_or(40),
    )
        .map_err(|e| e.to_string())?;
    let mut item_cache: std::collections::HashMap<String, (String, bool)> =
        std::collections::HashMap::new();
    let mut out = Vec::with_capacity(hits.len());
    for (item_id, lang, start_ms, end_ms, text) in hits {
        let key = item_id.0.clone();
        let (title, has_poster) = if let Some(cached) = item_cache.get(&key) {
            cached.clone()
        } else {
            let info = MediaItemRepo::get(db.conn(), &item_id)
                .ok()
                .flatten()
                .map(|m| (m.title, m.poster_id.is_some()))
                .unwrap_or_else(|| ("未知影片".into(), false));
            item_cache.insert(key.clone(), info.clone());
            info
        };
        out.push(DialogueHitView {
            item_id: key,
            title,
            has_poster,
            lang,
            start_ms,
            end_ms,
            text,
        });
    }
    Ok(out)
}
