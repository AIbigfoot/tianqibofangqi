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

