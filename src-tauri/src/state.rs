//! 桌面端全局状态、常量与前后端交互视图对象。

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
use crate::store::{self, DbStore};
use crate::subtitle;

/// 画面下方留给 webview 控制条的高度（与前端 CSS 一致）。
pub(crate) const CONTROL_BAR_PX: i32 = 92;

/// 同时播放上限在 `setting` 表中的键（PRD FR-06「路数上限」：默认 4，可调）。
pub(crate) const KEY_MAX_SCREENS: &str = "multi_screen.max_screens";

/// 并发发声开关在 `setting` 表中的键（默认关闭，硬约束 C6：新增能力默认关闭）。
pub(crate) const KEY_CONCURRENT_AUDIO: &str = "multi_screen.concurrent_audio";
/// 硬件解码策略在 `setting` 表中的键（默认 `auto-safe`）。
pub(crate) const KEY_HWDEC_MODE: &str = "player.hwdec_mode";
/// 进阶用户自定义 `mpv.conf` 文本在 `setting` 表中的键。
pub(crate) const KEY_CUSTOM_MPV_CONF: &str = "player.custom_mpv_conf";

/// 元数据数据源地址（`setting` 表）：站点域名会变，必须可配置。
pub(crate) const KEY_JAVDB_BASE_URL: &str = "javdb.base_url";
/// 元数据数据源登录 Cookie（`setting` 表）：评论与预告片需要登录态。
pub(crate) const KEY_JAVDB_COOKIE: &str = "javdb.cookie";
/// 默认站点：`javdb580.com` 早已失效，实测可用域名是 `javdb575.com`。
pub(crate) const DEFAULT_JAVDB_BASE_URL: &str = "https://javdb575.com";

/// 推荐看点所用大模型（OpenAI 兼容接口）的配置键。
pub(crate) const KEY_LLM_BASE_URL: &str = "llm.base_url";
pub(crate) const KEY_LLM_API_KEY: &str = "llm.api_key";
pub(crate) const KEY_LLM_MODEL: &str = "llm.model";
pub(crate) const KEY_LLM_PROVIDER: &str = "llm.provider";
/// 系列回填的时间界线：早于它抓取的在线条目需要重抓一次详情页（补「清單」信息）。
pub(crate) const KEY_SERIES_CUTOFF: &str = "online.series_cutoff_v1";
/// 单次「补齐元数据」最多追加的系列回填条目数，避免一次把全库塞进队列。
pub(crate) const SERIES_BATCH_LIMIT: usize = 400;
/// 默认接 DeepSeek 的 OpenAI 兼容端点：国内可直连，接口协议通用。
pub(crate) const DEFAULT_LLM_BASE_URL: &str = "https://api.deepseek.com/v1";
pub(crate) const DEFAULT_LLM_MODEL: &str = "deepseek-chat";
/// 预置服务商：用户只需选服务商 + 填密钥，地址与模型由这里固化。
pub(crate) const DEEPSEEK_MODELS: [&str; 2] = ["deepseek-chat", "deepseek-reasoner"];
pub(crate) const OPENAI_BASE_URL: &str = "https://api.openai.com/v1";
pub(crate) const OPENAI_MODELS: [&str; 2] = ["gpt-4o-mini", "gpt-4o"];
/// 推荐横排默认条数。
pub(crate) const RECOMMEND_LIMIT: usize = 10;

/// 画面宿主窗口：多屏按屏位各一个，另加一个悬停预览窗口（PRD FR-06）。
#[derive(Default)]
pub(crate) struct Hosts {
    pub(crate) screens: std::collections::BTreeMap<u32, HostWindow>,
    pub(crate) preview: Option<HostWindow>,
}

/// 一个屏位的播放状态（多屏时每格一份；单路播放即只有 0 号屏位）。
#[derive(Clone)]
pub(crate) struct ScreenSlot {
    /// 该格正在播放的条目。进度按**条目维度**持久化，与屏位无关（架构 §7 图 4）。
    pub(crate) item_id: ItemId,
    /// 界面标题（错误卡与格位标签使用）。
    pub(crate) title: String,
    /// 打开播放时探测得到的流事实（含内嵌字幕清单），供实时字幕入口判定。
    pub(crate) facts: Option<StreamFacts>,
    /// 该格故障信息：解码 / 加载失败时显示错误卡，其余格继续（PRD FR-06 异常表）。
    pub(crate) fault: Option<String>,
    /// 该格是否正在缓冲 / 重连（在线地址网络中断，不中断其他格）。
    pub(crate) buffering: bool,
    /// 在线源（边下边播）的本地缓存文件；本地源为 `None`。
    ///
    /// 有值时心跳需要按它查下载状态：下载仍在进行时，mpv 读到「已下载到的位置」会
    /// 报 EOF，这在语义上不是「看完了」，必须补一次跳转续看；下载失败才报故障。
    pub(crate) stream: Option<PathBuf>,
    /// 上一次重试装载的时间（节流用，避免心跳每 400ms 都发一次 `loadfile`）。
    pub(crate) stream_retry_at: Option<std::time::Instant>,
    /// 上一次「下载前沿 EOF」时观察到的文件字节数。
    ///
    /// 用来防止「在下载前沿来回空转」：只有文件确实长大了才补一次续看，否则同一段
    /// 结尾会被反复重播（看上去像卡死在结尾循环）。
    pub(crate) stream_bytes: u64,
    /// 该格开始装载的时刻：用于判断「已显示但迟迟读不到媒体」，见 `check_slot_load_timeout`。
    pub(crate) opened_at: std::time::Instant,
}

/// 应用状态：装配结果 + 播放期可变状态。
pub(crate) struct AppState {
    /// 主窗口句柄。
    pub(crate) parent: i64,
    /// 应用句柄：画面窗口的点击要经它转发回前端。
    pub(crate) app: AppHandle,
    pub(crate) db: Arc<Mutex<Database>>,
    pub(crate) store: Arc<DbStore>,
    pub(crate) factory: Arc<MpvPlayerFactory>,
    pub(crate) playback: Mutex<PlaybackService<FactoryHandle>>,
    /// libmpv 不可用时为 `None`：入库照常，只是暂时没有时长 → 无预览、无续播。
    pub(crate) prober: Option<Arc<MpvProber>>,
    pub(crate) hosts: Mutex<Hosts>,
    /// 屏位 → 该格的条目与状态（预览从不写入这里）。
    pub(crate) screens: Mutex<std::collections::BTreeMap<u32, ScreenSlot>>,
    /// 实时字幕运行时（服务 + 注册表）。
    pub(crate) subtitles: Mutex<subtitle::SubtitleRuntime>,
    /// 在线源「边下边播」的下载登记表（跨命令存活：重复点播放不重复下载）。
    pub(crate) downloads: Arc<DownloadRegistry>,
    /// 正在后台抓列表页封面的在线源（源 id → 开始时间），避免同一源被反复抓取。
    pub(crate) covers_inflight: Arc<Mutex<std::collections::HashMap<String, std::time::Instant>>>,
    /// 联网视频下载任务（条目 id → 进度快照），跨命令存活供界面查询与续看。
    pub(crate) online_downloads: Arc<Mutex<std::collections::HashMap<String, OnlineDownloadView>>>,
    /// 联网下载的全局暂停位：置位后不再出队新任务（正在下的一部会下完）。
    pub(crate) online_downloads_paused: Arc<AtomicBool>,
    /// 当前扫描的取消位。界面点「取消」置位，扫描就地收尾（见 `cancel_scan`）。
    pub(crate) scan_cancel: Arc<AtomicBool>,
    /// 元数据数据源客户端（HTTP 抓取与解析）。
    pub(crate) javdb: Arc<JavdbProvider>,
    /// 正在刮削的条目 id：自动刮削与手动重刮可能并发，同一时间只允许一条在途。
    pub(crate) scraping: Arc<Mutex<std::collections::HashSet<String>>>,
    /// 单路播放时画面底部额外留出的物理像素（字幕菜单 / 弹层打开时让出空间，
    /// 否则原生画面窗口会盖住这些 HTML 控件，点击落到画面上表现为「控件没反应」）。
    pub(crate) player_extra_reserve: AtomicI32,
    /// 当前播放倍速（1.0 为原速）。倍速面板在独立悬浮层里，需要跨窗口共享这一值。
    pub(crate) playback_rate: Mutex<f64>,
    /// 隐私护盾运行态（应用锁 + 老板键隐身态）。
    pub(crate) privacy: Arc<privacy::PrivacyRuntime>,
    /// 内嵌局域网多端串流 & 客厅无线遥控器服务句柄（Step 6 · v1.0.0）。
    pub(crate) lan_server: Mutex<Option<cinema_server::LanServerHandle>>,
}

// ---------------------------------------------------------------------------
// 视图对象
// ---------------------------------------------------------------------------

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SourceView {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) location: String,
    /// `local_folder` | `lan_path` | `direct_url` | `online_site`。
    pub(crate) kind: String,
    pub(crate) state: String,
    /// 该源当前入库的条目数（「库管理」据此展示清除的影响面）。
    pub(crate) item_count: u64,
    /// 在线源里尚未「下载保存」、也不在下载中的条数。本地源为 0。
    pub(crate) online_count: u64,
    /// 已「下载保存」并打上「已下载」的条数。本地源为 0。
    pub(crate) downloaded_count: u64,
    /// 下载保存进行中（排队 / 下载中 / 暂停）的条数。本地源为 0。
    pub(crate) downloading_count: u64,
    /// 最近一次扫描失败的原因（PRD FR-01 异常表）。无失败时为 `None`。
    pub(crate) last_error: Option<String>,
    /// 合并进来的附加目录（只登记，不移动文件）。
    pub(crate) extra_roots: Vec<String>,
}

/// 源类型的界面标识（前端据此只对在线源展示「下载视频」）。
pub(crate) fn source_kind_label(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::LocalFolder => "local_folder",
        SourceKind::LanPath => "lan_path",
        SourceKind::DirectUrl => "direct_url",
        SourceKind::CloudDrive => "cloud_drive",
        SourceKind::OnlineSite => "online_site",
    }
}

/// 一条联网视频下载任务（进度事件与查询命令共用）。
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OnlineDownloadView {
    pub(crate) item_id: String,
    pub(crate) title: String,
    /// `running` | `done` | `failed` | `skipped`（磁盘上已有同名视频）。
    pub(crate) state: String,
    /// 0–100；已完成时恒为 100。
    pub(crate) percent: f64,
    /// 落盘路径（已完成时给出）。
    pub(crate) dest: Option<String>,
    /// 失败原因。
    pub(crate) error: Option<String>,
}

/// 导出 / 导入的回执（PRD FR-07）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PortabilityReportView {
    pub(crate) sources: usize,
    pub(crate) items: usize,
    /// 导入后按本机路径判定不可访问、被标记「缺失」的条目数。
    pub(crate) items_missing: usize,
    pub(crate) user_tags: usize,
    pub(crate) collections: usize,
    pub(crate) settings: usize,
    pub(crate) subtitle_tracks: usize,
    /// 导入时按进度事实重算观看状态的条目数（导出恒为 0）。
    pub(crate) restored_progress: usize,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ItemView {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) duration_ms: Option<i64>,
    pub(crate) position_ms: i64,
    /// 有值时表示「继续观看 N%」。
    pub(crate) resume_percent: Option<u32>,
    pub(crate) watched: bool,
    pub(crate) missing: bool,
    /// 有真实封面可展示（在线站点源抓到的封面；本地源一律为 false，由前端生成占位图）。
    pub(crate) has_poster: bool,
    /// 目录卡片上的集数说明，例如「更新至18集」。
    pub(crate) episode_note: Option<String>,
    /// 在线源条目的保存状态：`online` | `downloaded` | `downloading`。本地条目为 `None`。
    pub(crate) download_state: Option<String>,
}

/// 元数据数据源设置回执（`javdb_settings` / `save_javdb_settings`）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct JavdbSettingsView {
    pub(crate) base_url: String,
    pub(crate) has_cookie: bool,
    pub(crate) logged_in: bool,
    pub(crate) username: Option<String>,
    /// 站点或探测过程给出的可读提示（Cookie 失效 / 站点不可达 / 登录成功）。
    pub(crate) message: Option<String>,
}

/// 一次刮削的回执。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScrapeResultView {
    pub(crate) item_id: String,
    pub(crate) state: String,
    pub(crate) comments: usize,
    pub(crate) screenshots: usize,
    pub(crate) trailer_saved: bool,
    /// 失败原因（成功时为 `None`）。
    pub(crate) message: Option<String>,
}

/// 批量刮削的进度事件（`scrape-progress`）载荷。
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScrapeProgressView {
    pub(crate) item_id: String,
    pub(crate) done: usize,
    pub(crate) total: usize,
}

/// 详情页里的一条短评。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CommentView {
    pub(crate) author: Option<String>,
    pub(crate) score: Option<i32>,
    pub(crate) content: String,
    pub(crate) likes: u32,
    pub(crate) posted_at: Option<String>,
}

/// 条目详情（海报单击进入）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ItemDetailView {
    pub(crate) id: String,
    pub(crate) title: String,
    pub(crate) code: Option<String>,
    pub(crate) release_date: Option<String>,
    pub(crate) duration_ms: Option<i64>,
    pub(crate) rating: Option<f32>,
    pub(crate) detail_url: Option<String>,
    pub(crate) has_poster: bool,
    /// 截图文件名（前端再调 `item_screenshot` 取 data URL）。
    pub(crate) screenshots: Vec<String>,
    pub(crate) comments: Vec<CommentView>,
    pub(crate) categories: Vec<String>,
    pub(crate) series: Vec<String>,
    pub(crate) maker: Vec<String>,
    pub(crate) director: Vec<String>,
    pub(crate) actors: Vec<String>,
    pub(crate) has_trailer: bool,
    pub(crate) trailer_url: Option<String>,
    /// 该条目属于在线站点源（界面据此显示「下载视频」）。
    pub(crate) online: bool,
    /// 视频文件已经在下载目录里：详情页不再显示下载入口。
    pub(crate) downloaded: bool,
    /// `pending` | `running` | `done` | `failed` | `no_code`。
    pub(crate) scrape_state: String,
    pub(crate) scrape_error: Option<String>,
    /// 扩展影院规格与路径信息（Infuse / SenPlayer 详情页徽章）
    pub(crate) overview: Option<String>,
    pub(crate) size_bytes: Option<u64>,
    pub(crate) rel_path: Option<String>,
    pub(crate) source_name: Option<String>,
    pub(crate) resolution: Option<String>,
    pub(crate) subtitle_tags: Vec<String>,
    pub(crate) position_ms: i64,
    pub(crate) watched: bool,
}

/// 大模型配置回执（界面只关心是否已配置，不回显密钥）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LlmSettingsView {
    /// `deepseek` | `openai` | `custom`。
    pub(crate) provider: String,
    pub(crate) base_url: String,
    pub(crate) model: String,
    pub(crate) has_key: bool,
}

/// 推荐横排的一张卡片：影片信息 + 一句核心看点。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecommendItemView {
    pub(crate) item_id: String,
    pub(crate) title: String,
    pub(crate) code: Option<String>,
    pub(crate) rating: Option<f32>,
    pub(crate) has_poster: bool,
    /// 由高赞短评总结出的核心看点。
    pub(crate) highlight: String,
    /// 用来展示「多少人认同」的最高赞数。
    pub(crate) likes: u32,
    /// 参与总结的高赞短评条数（界面标注来源用）。
    pub(crate) comments: usize,
    /// 除短评外参与总结的资料条数（简介 / 标签 / 联网结果）。
    pub(crate) sources: usize,
    /// `llm` | `local`。
    pub(crate) source: String,
}

/// 一次推荐的结果。`llm=false` 表示本次走的是本地兜底提炼。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecommendView {
    pub(crate) items: Vec<RecommendItemView>,
    pub(crate) llm: bool,
    /// 本次是否真的发起了大模型请求（都命中缓存时为 false）。
    pub(crate) requested: bool,
    pub(crate) message: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ImportReportView {
    pub(crate) discovered: u64,
    pub(crate) stored: u64,
    pub(crate) probed: u64,
    /// 不可读 / 主动避开而跳过的目录与条目数。
    pub(crate) skipped: u64,
    /// 是否被用户取消（取消不算失败，已入库条目保留）。
    pub(crate) cancelled: bool,
}

/// 扫描进度事件（`scan-progress`）的载荷。
///
/// 时间与总数由 L1/L3 计算，本层只做搬运与序列化：界面拿到的就是「扫描到哪了」。
#[derive(Serialize, Clone)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ScanProgressView {
    /// 正在扫描的源 id（一次扫描只对应一个源）。
    pub(crate) source_id: String,
    /// `discovering` | `probing`。
    pub(crate) stage: String,
    pub(crate) dirs_scanned: u64,
    pub(crate) files_seen: u64,
    pub(crate) discovered: u64,
    pub(crate) skipped: u64,
    pub(crate) probe_current: u64,
    pub(crate) probe_total: u64,
    /// 当前正在处理的路径（探测阶段为条目标题）。
    pub(crate) current: Option<String>,
    pub(crate) cancelled: bool,
}

impl ScanProgressView {
    fn new(source_id: &str, progress: &ScanProgress) -> Self {
        Self {
            source_id: source_id.to_owned(),
            stage: match progress.stage {
                ScanStage::Discovering => "discovering",
                ScanStage::Probing => "probing",
            }
            .into(),
            dirs_scanned: progress.dirs_scanned,
            files_seen: progress.files_seen,
            discovered: progress.discovered,
            skipped: progress.skipped,
            probe_current: progress.probe_current,
            probe_total: progress.probe_total,
            current: progress.current.clone(),
            cancelled: progress.cancelled,
        }
    }
}

/// 把入库编排上报的进度转成前端事件。
pub(crate) struct EmitScanReporter {
    pub(crate) app: AppHandle,
    pub(crate) source_id: String,
}

impl ScanReporter for EmitScanReporter {
    fn report(&self, progress: &ScanProgress) {
        let _ = self
            .app
            .emit("scan-progress", ScanProgressView::new(&self.source_id, progress));
    }
}

/// 检索区提交的查询：文本 + 维度筛选 + 排序。
///
/// `filters` 是「维度 id → 选中取值」，组合语义（同维度 OR、跨维度 AND）由 L2 决定，
/// 本层只做搬运。
#[derive(serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SearchQueryView {
    #[serde(default)]
    pub(crate) text: String,
    #[serde(default)]
    pub(crate) filters: std::collections::BTreeMap<String, Vec<String>>,
    /// 排序标记（`title` / `year` / ...），未知取值由 L2 回落到「最近添加」。
    #[serde(default)]
    pub(crate) sort: String,
    /// 只浏览某一个媒体源。空表示全部来源。
    #[serde(default)]
    pub(crate) source_id: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct DimensionView {
    pub(crate) id: String,
    pub(crate) label: String,
    /// `single` | `multi`。
    pub(crate) selector: String,
    /// `metadata` | `derived` | `user`。
    pub(crate) source: String,
    pub(crate) order: u32,
    pub(crate) editable: bool,
    pub(crate) lockable: bool,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TagUsageView {
    pub(crate) id: String,
    pub(crate) name: String,
    /// 该取值被多少条目使用（检索区按此排序，超出部分折叠）。
    pub(crate) count: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ResumeOfferView {
    pub(crate) position_ms: i64,
    pub(crate) percent: u32,
    pub(crate) duration_ms: Option<i64>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PlaybackStatusView {
    pub(crate) playing: bool,
    pub(crate) ended: bool,
    pub(crate) position_ms: i64,
    pub(crate) duration_ms: Option<i64>,
    /// 在线源（边下边播）：影片还在下载 / 尚未装载成功，界面提示「正在准备」。
    pub(crate) buffering: bool,
    /// 该格的故障信息（取流失败等）。界面弹一次提示，避免「无明确响应」。
    pub(crate) fault: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PreviewResultView {
    pub(crate) started: bool,
    pub(crate) reason: Option<String>,
}

/// 预告片播放进度（详情页画面下方的进度条用）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TrailerStatusView {
    /// 预览实例是否仍在（停止后为 false）。
    pub(crate) active: bool,
    pub(crate) position_ms: i64,
    pub(crate) duration_ms: Option<i64>,
}

/// 一路多屏窗口的状态（PRD FR-06「每格能力与规则」）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MultiSlotView {
    pub(crate) slot: u32,
    pub(crate) item_id: String,
    pub(crate) title: String,
    pub(crate) playing: bool,
    pub(crate) position_ms: i64,
    pub(crate) duration_ms: Option<i64>,
    pub(crate) ended: bool,
    /// 是否为本格发声窗口（单声道输出：同一时刻只有一路发声）。
    pub(crate) speaker: bool,
    /// 该格是否正在缓冲 / 重连。
    pub(crate) buffering: bool,
    /// 该格故障信息；有值时界面显示错误卡与「重试 / 更换影片」。
    pub(crate) fault: Option<String>,
}

/// 多屏整体状态。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MultiScreenView {
    pub(crate) slots: Vec<MultiSlotView>,
    pub(crate) speaker: Option<u32>,
    /// 布局标记（`1x2` / `2x1` / `2x2` / `1plus3` / `3x3`）。
    pub(crate) layout: String,
    pub(crate) layout_label: String,
    /// 同时播放上限（默认 4，可在设置中调整）。
    pub(crate) limit: usize,
    /// 并发发声是否开启（默认关闭）：开启后多路同时出声，
    /// 每格右上角「发声切换」退化为单条命令的作用对象。
    pub(crate) concurrent_audio: bool,
    /// 是否处于多屏播放（≥ 2 路）。
    pub(crate) multi_screen: bool,
    /// 多屏播放期间是否提供悬停预览（恒 false，供界面标注原因）。
    pub(crate) preview_available: bool,
}

/// 界面可选的布局与上限（PRD FR-06「布局」表 / 「路数上限」）。
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct MultiLayoutView {
    pub(crate) tag: String,
    pub(crate) label: String,
    pub(crate) slots: u32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UiConstants {
    pub(crate) preview_trigger_ms: u64,
    pub(crate) preview_segment_ms: i64,
    pub(crate) control_bar_px: i32,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct LibraryStats {
    pub(crate) sources: usize,
    pub(crate) items: u64,
    /// libmpv 是否可用：决定预览与续播能否工作。
    pub(crate) decoder_ready: bool,
}

