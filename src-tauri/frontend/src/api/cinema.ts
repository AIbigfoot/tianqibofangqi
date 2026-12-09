/**
 * 强类型 Tauri IPC 客户端（L0 前端 ↔ Rust 组合根唯一契约边界）。
 */

export type PosterSize = 'large' | 'mid' | 'small';

export type HwdecMode = 'auto-safe' | 'd3d11va' | 'nvdec' | 'vulkan' | 'no';

export interface ItemView {
  id: string;
  title: string;
  durationMs: number | null;
  positionMs: number;
  resumePercent: number | null;
  watched: boolean;
  missing: boolean;
  hasPoster: boolean;
  episodeNote: string | null;
  downloadState: 'online' | 'downloaded' | 'downloading' | null;
}

export interface ItemDetailCommentView {
  author: string | null;
  score: number | null;
  content: string;
  likes: number;
  postedAt: string | null;
}

export interface ItemDetailView {
  id: string;
  title: string;
  code: string | null;
  releaseDate: string | null;
  durationMs: number | null;
  rating: number | null;
  detailUrl: string | null;
  hasPoster: boolean;
  screenshots: string[];
  comments: ItemDetailCommentView[];
  categories: string[];
  series: string[];
  maker: string[];
  director: string[];
  actors: string[];
  hasTrailer: boolean;
  trailerUrl: string | null;
  online: boolean;
  downloaded: boolean;
  scrapeState: string;
  scrapeError: string | null;
  overview: string | null;
  sizeBytes: number | null;
  relPath: string | null;
  sourceName: string | null;
  resolution: string | null;
  subtitleTags: string[];
  positionMs: number;
  watched: boolean;
}

export interface SeriesPeerView {
  itemId: string;
  title: string;
  code: string | null;
  hasPoster: boolean;
}

export interface SourceView {
  id: string;
  name: string;
  location: string;
  kind: string;
  state: string;
  itemCount: number;
  onlineCount: number;
  downloadedCount: number;
  downloadingCount: number;
  lastError: string | null;
  extraRoots: string[];
}

export interface SourceMetaStatsView {
  sourceId: string;
  total: number;
  poster: number;
  externalCode: number;
  releaseDate: number;
  actor: number;
  director: number;
  maker: number;
  series: number;
  category: number;
  trailer: number;
  screenshots: number;
  comments: number;
  duration: number;
  done: number;
  failed: number;
  pending: number;
  noCode: number;
}

export interface NextEpisodeView {
  id: string;
  title: string;
  hasPoster: boolean;
}

export interface DialogueHitView {
  itemId: string;
  title: string;
  hasPoster: boolean;
  lang: string;
  startMs: number;
  endMs: number;
  text: string;
}

export interface FolderItemEntryView {
  id: string;
  title: string;
  fileName: string;
  durationMs: number | null;
  sizeBytes: number | null;
  hasPoster: boolean;
  positionMs: number;
  watched: boolean;
}

export interface FolderGroupView {
  folderPath: string;
  displayName: string;
  sourceName: string;
  itemCount: number;
  sampleItemId: string | null;
  items: FolderItemEntryView[];
}

export interface SearchQueryView {
  text: string;
  filters: Record<string, string[]>;
  sort: string;
  sourceId: string | null;
}

export interface SearchPageView {
  items: ItemView[];
  total: number;
  offset: number;
  limit: number;
  hasMore: boolean;
}

export interface PrivacyStatusView {
  pinEnabled: boolean;
  locked: boolean;
  idleLockMinutes: number;
  bossKey: string;
  bossHidden: boolean;
}

export interface PlayerBarState {
  title?: string;
  paused?: boolean;
  positionMs?: number;
  durationMs?: number;
  volume?: number;
  rate?: number;
  forwardSeconds?: number;
  pictureOpen?: boolean;
  subtitleOpen?: boolean;
  settingsOpen?: boolean;
  moreOpen?: boolean;
  rateOpen?: boolean;
}

export interface FloatSubtitleTrack {
  kind?: string;
  lang?: string;
  cueCount?: number;
  active?: boolean;
}

export interface FloatOnlineSubtitle {
  name?: string;
  url?: string;
  lang?: string;
  ext?: string;
  source?: string;
}

export interface FloatEngineItem {
  id: string;
  locality: 'local' | 'remote';
  authorized: boolean;
  selected: boolean;
}

export interface FloatPanelPayload {
  kind: 'more' | 'settings' | 'subtitle' | 'picture' | 'privacy' | 'failure' | 'external';
  settings?: { forward?: number; delay?: number; sound?: boolean; rate?: number };
  picture?: {
    itemId?: string | null;
    positionMs?: number;
    preset?: string;
    bookmarks?: BookmarkView[];
  };
  subtitle?: {
    stateText?: string;
    delayMs?: number;
    notices?: string[];
    tracks?: FloatSubtitleTrack[];
    status?: string;
    results?: FloatOnlineSubtitle[];
  };
  privacy?: { note?: string; engines?: FloatEngineItem[] };
  failure?: { reason?: string };
}

export const ASSET_ORIGIN =
  typeof navigator !== 'undefined' && /Windows/i.test(navigator.userAgent || '')
    ? 'http://cinema-asset.localhost'
    : 'cinema-asset://localhost';

export function assetUrl(kind: 'thumb' | 'poster' | 'shot' | 'sprite', id: string, bust = 1): string {
  return `${ASSET_ORIGIN}/${kind}/${encodeURIComponent(id)}?v=${bust}`;
}

export function hueOf(id: string): number {
  let hash = 0;
  for (let i = 0; i < id.length; i += 1) {
    hash = (hash * 31 + id.charCodeAt(i)) >>> 0;
  }
  return hash % 360;
}

export function formatDuration(ms: number | null | undefined): string {
  if (!ms || ms <= 0) return '';
  const totalSec = Math.floor(ms / 1000);
  const h = Math.floor(totalSec / 3600);
  const m = Math.floor((totalSec % 3600) / 60);
  const s = totalSec % 60;
  const pad = (n: number) => String(n).padStart(2, '0');
  return h > 0 ? `${h}:${pad(m)}:${pad(s)}` : `${m}:${pad(s)}`;
}

export function hasTauri(): boolean {
  return typeof window !== 'undefined' && !!window.__TAURI__?.core?.invoke;
}

export async function tauriInvoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> {
  const fn = window.__TAURI__?.core?.invoke;
  if (!fn) {
    throw new Error(`Tauri IPC 不可用（命令：${cmd}）`);
  }
  return fn<T>(cmd, args);
}

export async function tauriListen<T>(
  event: string,
  handler: (payload: T) => void,
): Promise<() => void> {
  const fn = window.__TAURI__?.event?.listen;
  if (!fn) return () => {};
  return fn<T>(event, (ev) => handler(ev.payload));
}

export async function tauriEmit(event: string, payload?: unknown): Promise<void> {
  const fn = window.__TAURI__?.event?.emit;
  if (!fn) return;
  await fn(event, payload);
}

export const cinemaApi = {
  searchItems: (query: SearchQueryView) => tauriInvoke<ItemView[]>('search_items', { query }),
  searchItemsPaged: (query: SearchQueryView, offset: number, limit: number) =>
    tauriInvoke<SearchPageView>('search_items_paged', { query, offset, limit }),
  itemDetail: (itemId: string) => tauriInvoke<ItemDetailView>('item_detail', { itemId }),
  seriesPeers: (itemId: string) => tauriInvoke<SeriesPeerView[]>('series_peers', { itemId }),
  itemScreenshot: (itemId: string, fileName: string) =>
    tauriInvoke<string | null>('item_screenshot', { itemId, fileName }),
  scrapeItem: (itemId: string, force = true) =>
    tauriInvoke<{ screenshots: number; comments: number; trailerSaved: boolean; message: string | null }>(
      'scrape_item',
      { itemId, force },
    ),
  enrichItem: (itemId: string, source = 'auto') =>
    tauriInvoke<{ applied: string[]; source: string | null; message: string | null }>('enrich_item', {
      itemId,
      source,
    }),
  clearItemProgress: (itemId: string) => tauriInvoke<void>('clear_item_progress', { itemId }),
  revealItemInExplorer: (itemId: string) => tauriInvoke<void>('reveal_item_in_explorer', { itemId }),
  listFolderEntries: (sourceId: string | null) =>
    tauriInvoke<FolderGroupView[]>('list_folder_entries', { sourceId }),
  nextEpisodeFor: (itemId: string) =>
    tauriInvoke<NextEpisodeView | null>('next_episode_for', { itemId }),
  listSources: () => tauriInvoke<SourceView[]>('list_sources'),
  sourceMetadataStats: () => tauriInvoke<SourceMetaStatsView[]>('source_metadata_stats'),
  scanSource: (sourceId: string) => tauriInvoke<unknown>('scan_source', { sourceId }),
  clearSource: (sourceId: string) => tauriInvoke<void>('clear_source', { sourceId }),

  getHwdecMode: () => tauriInvoke<HwdecMode>('get_hwdec_mode'),
  setHwdecMode: (mode: string) => tauriInvoke<HwdecMode>('set_hwdec_mode', { mode }),

  privacyStatus: () => tauriInvoke<PrivacyStatusView>('privacy_status'),
  privacySetPin: (currentPin: string | null, newPin: string) =>
    tauriInvoke<PrivacyStatusView>('privacy_set_pin', { currentPin, newPin }),
  privacyVerifyPin: (pin: string) => tauriInvoke<boolean>('privacy_verify_pin', { pin }),
  privacyLock: () => tauriInvoke<PrivacyStatusView>('privacy_lock'),
  privacySetIdleMinutes: (minutes: number) =>
    tauriInvoke<PrivacyStatusView>('privacy_set_idle_minutes', { minutes }),
  privacySetBossKey: (shortcut: string) =>
    tauriInvoke<PrivacyStatusView>('privacy_set_boss_key', { shortcut }),
  privacyBossToggle: () => tauriInvoke<void>('privacy_boss_toggle'),

  rateOverlayState: () => tauriInvoke<number>('rate_overlay_state'),
  setRate: (rate: number) => tauriInvoke<number | null>('set_rate', { rate }),
  closeRateOverlay: () => tauriInvoke<void>('close_rate_overlay'),
  placeFloatPanel: (width: number, height: number) =>
    tauriInvoke<void>('place_float_panel', { width, height }),
};


// ---- Step 3：AI 影院大脑类型与命令 ----

export interface AsrArtifactView {
  id: string;
  name: string;
  kind: 'model' | 'runtime';
  sizeMb: number;
  recommended: boolean;
  description: string;
  installed: boolean;
  installedPath: string | null;
  active: boolean;
}

export interface AsrModelsStatusView {
  artifacts: AsrArtifactView[];
  activeModelPath: string | null;
  engineReady: boolean;
  asrServerUrl: string;
  modelsDir: string;
  engineDir: string;
  llmReady: boolean;
}

export interface AsrDownloadProgressView {
  id: string;
  downloadedBytes: number;
  totalBytes: number | null;
  percent: number;
  done: boolean;
  error: string | null;
}

export interface NaturalSearchPlanView {
  text: string;
  filters: Record<string, string[]>;
  sort: string;
  explanation: string;
  engine: 'llm' | 'local';
}

export interface NaturalSearchResultView {
  plan: NaturalSearchPlanView;
  items: ItemView[];
  total: number;
}

export interface TagMergeSuggestionView {
  dimensionId: string;
  dimensionLabel: string;
  canonical: string;
  aliases: string[];
}

export interface WebSearchSettingsView {
  engine: string;
  endpoint: string;
  hasKey: boolean;
  proxyDetected: string | null;
}

export const aiApi = {
  asrModelsStatus: () => tauriInvoke<AsrModelsStatusView>('asr_models_status'),
  asrDownloadArtifact: (artifactId: string) =>
    tauriInvoke<string>('asr_download_artifact', { artifactId }),
  asrSelectModel: (modelPath: string | null, serverUrl: string | null) =>
    tauriInvoke<void>('asr_select_model', { modelPath, serverUrl }),
  subtitleExportFile: (itemId: string, format: 'srt' | 'ass', destPath: string) =>
    tauriInvoke<number>('subtitle_export_file', { itemId, format, destPath }),
  naturalSearch: (prompt: string) =>
    tauriInvoke<NaturalSearchResultView>('ai_natural_search', { prompt }),
  translateItem: (itemId: string) =>
    tauriInvoke<{ itemId: string; title: string; overview: string }>('ai_translate_item', {
      itemId,
    }),
  tagNormalizationPreview: () =>
    tauriInvoke<TagMergeSuggestionView[]>('ai_tag_normalization_preview'),
  tagNormalizationApply: (suggestions: TagMergeSuggestionView[]) =>
    tauriInvoke<number>('ai_tag_normalization_apply', { suggestions }),
  websearchSettings: () => tauriInvoke<WebSearchSettingsView>('websearch_settings'),
  saveWebsearchSettings: (engine: string, endpoint: string, apiKey: string) =>
    tauriInvoke<WebSearchSettingsView>('save_websearch_settings', { engine, endpoint, apiKey }),
  searchDialogue: (query: string, limit = 40) =>
    tauriInvoke<DialogueHitView[]>('ai_search_dialogue', { query, limit }),
};


// ---- Step 4：旗舰视听画质预设 / 书签 / 雪碧图 / 影院体检 ----

export interface ChapterView {
  title: string;
  timeMs: number;
}

export interface VideoPresetView {
  id: string;
  name: string;
  description: string;
}

export interface BookmarkView {
  id: string;
  itemId: string;
  positionMs: number;
  label: string;
  createdAt: number;
}

export interface SpriteMetaView {
  itemId: string;
  cols: number;
  rows: number;
  thumbW: number;
  thumbH: number;
  count: number;
  intervalSec: number;
  durationSec: number;
}

export interface DoctorCheckView {
  id: string;
  title: string;
  status: 'ok' | 'warn' | 'error';
  detail: string;
  action: string | null;
}

export interface CinemaDoctorReportView {
  checks: DoctorCheckView[];
  dataDir: string;
  dbSizeMb: number;
  thumbsCount: number;
  spritesCount: number;
}

export const proApi = {
  videoPresets: () => tauriInvoke<VideoPresetView[]>('video_presets'),
  applyPreset: (preset: string, slot: number | null = null) =>
    tauriInvoke<string>('player_apply_preset', { preset, slot }),
  setEq: (
    brightness: number,
    contrast: number,
    saturation: number,
    gamma: number,
    slot: number | null = null,
  ) => tauriInvoke<void>('player_set_eq', { brightness, contrast, saturation, gamma, slot }),
  setGeometry: (rotate: number, hflip: boolean, slot: number | null = null) =>
    tauriInvoke<void>('player_set_geometry', { rotate, hflip, slot }),
  setAbLoop: (aMs: number | null, bMs: number | null, slot: number | null = null) =>
    tauriInvoke<void>('player_set_ab_loop', { aMs, bMs, slot }),
  captureScreenshot: (slot: number | null = null) =>
    tauriInvoke<string>('player_capture_screenshot', { slot }),
  getChapters: () => tauriInvoke<ChapterView[]>('player_chapters'),
  setSubtitleStyle: (scale: number, posPct: number) =>
    tauriInvoke<void>('player_set_subtitle_style', { scale, posPct }),
  stepSubtitle: (dir: number) => tauriInvoke<void>('player_step_subtitle', { dir }),
  toggleMiniPlayer: (enable?: boolean) =>
    tauriInvoke<boolean>('toggle_mini_player', enable === undefined ? {} : { enable }),

  listBookmarks: (itemId: string) => tauriInvoke<BookmarkView[]>('list_bookmarks', { itemId }),
  addBookmark: (itemId: string, positionMs: number, label: string) =>
    tauriInvoke<BookmarkView>('add_bookmark', { itemId, positionMs, label }),
  deleteBookmark: (id: string) => tauriInvoke<number>('delete_bookmark', { id }),

  getTimelineSprite: (itemId: string) =>
    tauriInvoke<SpriteMetaView | null>('get_timeline_sprite', { itemId }),

  doctorReport: () => tauriInvoke<CinemaDoctorReportView>('cinema_doctor_report'),
  doctorClearThumbs: () => tauriInvoke<number>('cinema_doctor_clear_thumbs'),
};


// ---- Step 5：生态扩展（WebDAV / NFO / 资产治理 / 下载器 / 多源刮削 / 插件与订阅） ----

export interface WebDavImportReportView {
  sourceId: string;
  sourceName: string;
  discovered: number;
  stored: number;
}

export interface NfoSyncReportView {
  scanned: number;
  updated: number;
  postersImported: number;
}

export interface DuplicateEntryView {
  id: string;
  title: string;
  code: string | null;
  durationMs: number | null;
  sizeBytes: number | null;
  location: string;
}

export interface DuplicateGroupView {
  key: string;
  reason: string;
  items: DuplicateEntryView[];
}

export interface RenameOpView {
  itemId: string;
  fromPath: string;
  toPath: string;
  newRelPath: string;
  conflict: string | null;
}

export interface DownloaderSettingsView {
  kind: string;
  endpoint: string;
  username: string;
  hasSecret: boolean;
  savePath: string;
}

export interface RemoteTaskView {
  id: string;
  name: string;
  progressPct: number;
  state: string;
  speedBps: number;
}

export interface UserscriptInfoView {
  port: number;
  token: string;
  script: string;
}

export interface UniversalCandidateView {
  provider: string;
  externalId: string;
  title: string;
  originalTitle: string | null;
  year: number | null;
  releaseDate: string | null;
  rating: number | null;
  overview: string;
  posterUrl: string | null;
  tags: string[];
}

export interface SourcePluginView {
  id: string;
  name: string;
  version: string;
  baseUrl: string;
  hasRankings: boolean;
  hasSearch: boolean;
}

export interface PluginFeedItemView {
  pluginId: string;
  title: string;
  detailUrl: string;
  coverUrl: string | null;
}

export interface SubscriptionView {
  id: string;
  kind: string;
  name: string;
  query: string;
  pluginId: string | null;
  lastCheckedAt: number | null;
  lastCount: number;
}

export const ecoApi = {
  addWebDavSource: (name: string, url: string, username: string, password: string) =>
    tauriInvoke<WebDavImportReportView>('add_webdav_source', { name, url, username, password }),
  addMediaServerSource: (
    kind: 'jellyfin' | 'emby',
    name: string,
    endpoint: string,
    username: string,
    password: string,
    apiKey: string,
  ) =>
    tauriInvoke<WebDavImportReportView>('add_media_server_source', {
      kind,
      name,
      endpoint,
      username,
      password,
      apiKey,
    }),

  nfoImportLocal: (sourceId: string | null = null) =>
    tauriInvoke<NfoSyncReportView>('nfo_import_local', { sourceId }),
  nfoExportLocal: (sourceId: string | null = null) =>
    tauriInvoke<NfoSyncReportView>('nfo_export_local', { sourceId }),

  findDuplicates: () => tauriInvoke<DuplicateGroupView[]>('library_find_duplicates'),
  renamePreview: (sourceId: string, template: string) =>
    tauriInvoke<RenameOpView[]>('library_rename_preview', { sourceId, template }),
  renameApply: (ops: RenameOpView[]) => tauriInvoke<number>('library_rename_apply', { ops }),
  renameRollback: () => tauriInvoke<number>('library_rename_rollback'),

  downloaderSettings: () => tauriInvoke<DownloaderSettingsView>('downloader_settings'),
  saveDownloaderSettings: (
    kind: string,
    endpoint: string,
    username: string,
    secret: string,
    savePath: string,
  ) =>
    tauriInvoke<DownloaderSettingsView>('save_downloader_settings', {
      kind,
      endpoint,
      username,
      secret,
      savePath,
    }),
  downloaderPush: (uri: string, category: string | null = null) =>
    tauriInvoke<string>('downloader_push', { uri, category }),
  downloaderTasks: () => tauriInvoke<RemoteTaskView[]>('downloader_tasks'),
  userscriptInfo: () => tauriInvoke<UserscriptInfoView>('userscript_info'),

  saveTmdbKey: (apiKey: string) => tauriInvoke<boolean>('save_tmdb_api_key', { apiKey }),
  universalSearch: (provider: 'bangumi' | 'tmdb', query: string) =>
    tauriInvoke<UniversalCandidateView[]>('universal_scrape_search', { provider, query }),
  applyManualMetadata: (payload: {
    itemId: string;
    title: string;
    year: number | null;
    releaseDate: string | null;
    rating: number | null;
    overview: string | null;
    posterUrl: string | null;
    tags: string[];
  }) => tauriInvoke<void>('apply_manual_metadata', payload),
  openSiteLogin: (url: string) => tauriInvoke<void>('open_site_login_window', { url }),

  pluginList: () => tauriInvoke<SourcePluginView[]>('plugin_list'),
  pluginTemplate: () => tauriInvoke<string>('plugin_template'),
  pluginSave: (rawJson: string) => tauriInvoke<SourcePluginView>('plugin_save', { rawJson }),
  pluginDelete: (pluginId: string) => tauriInvoke<void>('plugin_delete', { pluginId }),
  pluginDiscover: (pluginId: string, query: string | null = null) =>
    tauriInvoke<PluginFeedItemView[]>('plugin_discover', { pluginId, query }),

  subscriptionList: () => tauriInvoke<SubscriptionView[]>('subscription_list'),
  subscriptionAdd: (kind: string, name: string, query: string, pluginId: string | null = null) =>
    tauriInvoke<SubscriptionView>('subscription_add', { kind, name, query, pluginId }),
  subscriptionDelete: (id: string) => tauriInvoke<number>('subscription_delete', { id }),
};

// ---------------------------------------------------------------------------
// Step 6 (v1.0.0): 多模态 AI + 一核多端局域网服务 + 平台更新检查
// ---------------------------------------------------------------------------

export interface MultimodalStatusView {
  totalItems: number;
  textIndexed: number;
  visualIndexed: number;
  energyCurves: number;
}

export interface SimilarItemView {
  score: number;
  item: ItemView;
}

export interface IndexBuildReport {
  indexed: number;
  skipped: number;
  total: number;
  elapsedMs: number;
}

export interface EnergyCurveView {
  itemId: string;
  buckets: number[];
  peakMs: number;
  peakScore: number;
  durationMs: number;
  source: string;
}

export interface LanServerStatusView {
  running: boolean;
  port: number;
  lanIp: string;
  lanUrl: string;
  pin: string;
}

export interface PlatformInfoView {
  os: string;
  arch: string;
  version: string;
  hwdecRecommended: string;
  keyringBackend: string;
}

export interface AppUpdateView {
  currentVersion: string;
  latestVersion: string | null;
  hasUpdate: boolean;
  releaseUrl: string | null;
  notes: string | null;
  platform: PlatformInfoView;
  message: string;
}

export const v1Api = {
  multimodalStatus: () => tauriInvoke<MultimodalStatusView>('ai_multimodal_status'),
  buildSemanticIndex: () => tauriInvoke<IndexBuildReport>('ai_build_semantic_index'),
  findSimilarItems: (
    itemId: string | null,
    queryText: string | null,
    topK = 24,
  ) =>
    tauriInvoke<SimilarItemView[]>('ai_find_similar_items', { itemId, queryText, topK }),
  buildVisualIndex: (maxBatch = 1200) =>
    tauriInvoke<IndexBuildReport>('ai_build_visual_index', { maxBatch }),
  pickAndSearchImage: (topK = 24) =>
    tauriInvoke<SimilarItemView[]>('ai_pick_and_search_image', { topK }),
  getEnergyCurve: (itemId: string, forceRecompute = false) =>
    tauriInvoke<EnergyCurveView>('ai_get_energy_curve', { itemId, forceRecompute }),

  lanServerStatus: () => tauriInvoke<LanServerStatusView>('lan_server_status'),
  lanServerStart: (port: number, pin: string) =>
    tauriInvoke<LanServerStatusView>('lan_server_start', { port, pin: pin || null }),
  lanServerStop: () => tauriInvoke<LanServerStatusView>('lan_server_stop'),

  checkAppUpdate: () => tauriInvoke<AppUpdateView>('check_app_update'),

  getCustomMpvConf: () => tauriInvoke<string>('get_custom_mpv_conf'),
  saveCustomMpvConf: (content: string) =>
    tauriInvoke<number>('save_custom_mpv_conf', { content }),
  consumeStartupLaunchArgs: () => tauriInvoke<string[]>('consume_startup_launch_args'),
  openExternalVideoFile: (path: string) =>
    tauriInvoke<string>('open_external_video_file', { path }),
};

// ---------------------------------------------------------------------------
// Nior Console Mode 2.0 专属接口（推荐看点 / 详情 / 维度 / 片源）
// ---------------------------------------------------------------------------

export interface RecommendItemView {
  itemId: string;
  title: string;
  code: string | null;
  rating: number | null;
  hasPoster: boolean;
  highlight: string;
  likes: number;
  comments: number;
  sources: number;
  source: string;
}

export interface RecommendView {
  items: RecommendItemView[];
  llm: boolean;
  requested: boolean;
  message: string | null;
}

export interface ItemDetailView {
  id: string;
  title: string;
  code: string | null;
  releaseDate: string | null;
  durationMs: number | null;
  rating: number | null;
  detailUrl: string | null;
  hasPoster: boolean;
  screenshots: string[];
  comments: Array<{
    author: string | null;
    score: number | null;
    content: string;
    likes: number;
    postedAt: string | null;
  }>;
  categories: string[];
  series: string[];
  maker: string[];
  director: string[];
  actors: string[];
  hasTrailer: boolean;
  trailerUrl: string | null;
  online: boolean;
  downloaded: boolean;
  scrapeState: string;
  scrapeError: string | null;
}

export interface DimensionView {
  id: string;
  label: string;
  selector: string;
  source: string;
  order: number;
  editable: boolean;
  lockable: boolean;
}

export interface TagUsageView {
  id: string;
  name: string;
  count: number;
}

export interface SourceView {
  id: string;
  name: string;
  location: string;
  kind: string;
  state: string;
  itemCount: number;
}

export const consoleApi = {
  recommendHighlights: (limit = 12, refresh = false) =>
    tauriInvoke<RecommendView>('recommend_highlights', { limit, refresh }),
  itemDetail: (itemId: string) => tauriInvoke<ItemDetailView>('item_detail', { itemId }),
  listDimensions: () => tauriInvoke<DimensionView[]>('list_dimensions'),
  listDimensionTags: (dimensionId: string) =>
    tauriInvoke<TagUsageView[]>('list_dimension_tags', { dimensionId }),
  listSources: () => tauriInvoke<SourceView[]>('list_sources'),
};

// ---------------------------------------------------------------------------
// Nior 全协议下载中心 API（librqbit 原生磁链/种子 + 边下边播 + HTTP + ED2K/Alist）
// ---------------------------------------------------------------------------

export interface ParsedLinkView {
  protocol: 'magnet' | 'torrent' | 'ed2k' | 'http' | 'unknown';
  rawUri: string;
  displayName: string;
  sizeBytes: number | null;
  hash: string | null;
  isVideoLikely: boolean;
}

export interface UnifiedDownloadTaskView {
  id: string;
  engine: string;
  protocol: string;
  name: string;
  state: string;
  progress: number;
  downloadedBytes: number;
  totalBytes: number;
  speedBps: number;
  peers: number;
  canStream: boolean;
  streamUrl: string | null;
  destPath: string | null;
  rawUri: string | null;
  error: string | null;
}

export interface AlistSettingsView {
  endpoint: string;
  hasToken: boolean;
  targetPath: string;
  tool: string;
  downloadDir: string;
}

export interface BtStreamPlayView {
  itemId: string;
  title: string;
  streamUrl: string;
}

export interface VideoDownloadSettingsView {
  videoDir: string;
  speedLimitKbps: number;
  autoImport: boolean;
}

export interface TorrentFileItemView {
  index: number;
  name: string;
  length: number;
  included: boolean;
  isVideo: boolean;
  isSubtitle: boolean;
}

export interface TorrentInspectView {
  source: string;
  isFilePath: boolean;
  name: string;
  infoHash: string;
  totalBytes: number;
  files: TorrentFileItemView[];
}

export const dlApi = {
  parseLinks: (rawText: string) => tauriInvoke<ParsedLinkView[]>('dl_parse_links', { rawText }),
  submitLinks: (rawText: string, preferAlist = false, videoOnly = true) =>
    tauriInvoke<string>('dl_submit_links', { rawText, preferAlist, videoOnly }),
  pickAndAddTorrent: () => tauriInvoke<string>('dl_pick_and_add_torrent'),
  inspectTorrent: (source: string, isFilePath: boolean) =>
    tauriInvoke<TorrentInspectView>('dl_inspect_torrent', { source, isFilePath }),
  pickTorrentForInspect: () => tauriInvoke<TorrentInspectView | null>('dl_pick_torrent_for_inspect'),
  submitBtWithFiles: (source: string, isFilePath: boolean, onlyFiles: number[]) =>
    tauriInvoke<string>('dl_submit_bt_with_files', { source, isFilePath, onlyFiles }),
  listTasks: () => tauriInvoke<UnifiedDownloadTaskView[]>('dl_list_tasks'),
  taskAction: (taskId: string, action: 'pause' | 'resume' | 'delete' | 'forget' | 'open_folder') =>
    tauriInvoke<void>('dl_task_action', { taskId, action }),
  playBtStream: (taskId: string) => tauriInvoke<BtStreamPlayView>('dl_play_bt_stream', { taskId }),
  openExternalUri: (uri: string) => tauriInvoke<void>('dl_open_external_uri', { uri }),
  alistSettings: () => tauriInvoke<AlistSettingsView>('dl_alist_settings'),
  saveAlistSettings: (endpoint: string, token: string, targetPath: string, tool: string) =>
    tauriInvoke<AlistSettingsView>('dl_save_alist_settings', {
      endpoint,
      token,
      targetPath,
      tool,
    }),
  videoSettings: () => tauriInvoke<VideoDownloadSettingsView>('dl_video_settings'),
  pickVideoDownloadDir: () =>
    tauriInvoke<VideoDownloadSettingsView | null>('dl_pick_video_download_dir'),
  saveVideoSettings: (videoDir: string, speedLimitKbps: number, autoImport: boolean) =>
    tauriInvoke<VideoDownloadSettingsView>('dl_save_video_settings', {
      videoDir,
      speedLimitKbps,
      autoImport,
    }),
  torrentFiles: (taskId: string) =>
    tauriInvoke<TorrentFileItemView[]>('dl_torrent_files', { taskId }),
  updateTorrentFiles: (taskId: string, onlyFiles: number[]) =>
    tauriInvoke<number>('dl_update_torrent_files', { taskId, onlyFiles }),
  importVideoDirToLibrary: () => tauriInvoke<number>('dl_import_video_dir_to_library'),
};
