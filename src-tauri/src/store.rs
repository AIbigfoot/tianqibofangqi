//! L1 持久化能力的实现：`ImportStore` + `ProgressStore` + `TagStore` + `SearchStore`。
//!
//! 这些 trait 由 L1（`cinema-app`）声明能力、由**组合根**提供实现，
//! 因此 L4（`cinema-infra`）不需要反向依赖应用层；仓储只做 SQL，流程判断留在 L1。

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use cinema_app::import_service::ImportStore;
use cinema_app::metadata_service::MetadataStore;
use cinema_app::portability_service::PortabilityStore;
use cinema_app::progress_service::ProgressStore;
use cinema_app::search_service::{ProgressState, SearchStore};
use cinema_app::subtitle_service::SubtitleStore;
use cinema_app::tag_service::TagStore;
use cinema_domain::error::{PortError, Result};
use cinema_domain::model::{
    DiscoveredItem, ItemId, MediaItem, MediaSource, Progress, ScrapedComment, ScrapedImage,
    ScrapeState, SourceId, SourceKind, SourceState, SubtitleKind, SubtitleTrack,
};
use cinema_domain::ports::tag_dimension::TagDimensionDef;
use cinema_domain::portability::{ExportOutcome, ImportOutcome};
use cinema_domain::rules::ItemTags;
use cinema_domain::tagging::{TagUsage, DIM_DOWNLOAD, DIM_SERIES, DOWNLOAD_DONE};
use cinema_infra::db::migration::MigrationRunner;
use cinema_infra::db::Database;
use cinema_infra::error::InfraError;
use cinema_infra::repo::{
    MediaItemRepo, MediaSourceRepo, MetadataRepo, PlaybackRepo,
};
use cinema_infra::subtitle_repo::{SettingRepo, SubtitleTrackRepo};
use cinema_infra::tag_repo::{DimensionRepo, ItemTagRepo, SearchIndexRepo, TagRepo};

/// 把 L4 错误折叠成端口错误：领域错误原样上抛，其余归为 `Backend`。
fn port_err(err: InfraError) -> PortError {
    match err {
        InfraError::Domain(p) => p,
        other => PortError::Backend(other.to_string()),
    }
}

/// 由「源 + 稳定键」派生条目 id：同一物理文件任意次扫描都得到同一 id，
/// 避免重复扫描在 `media_item.id` 主键上互相冲突。
fn item_id_for(stable_key: &str) -> ItemId {
    // FNV-1a 64 位
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in stable_key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    ItemId(format!("it-{hash:016x}"))
}

/// 启动时补齐年份标签（幂等）：为有年份信息、但 `year` 维度还没有标签的条目
/// 写入 `2015年` 形式的取值。覆盖历史库与「写入逻辑上线前」的条目。
///
/// 返回本次补写标签的条目数。
pub fn backfill_year_tags(db: &Database) -> Result<usize> {
    let conn = db.conn();
    let dimension = cinema_domain::tagging::DIM_YEAR;
    let rows = MediaItemRepo::items_missing_year_tag(conn, dimension).map_err(port_err)?;
    if rows.is_empty() {
        return Ok(0);
    }
    conn.execute_batch("BEGIN IMMEDIATE")
        .map_err(|e| PortError::Backend(e.to_string()))?;
    let mut count = 0usize;
    let res: Result<()> = (|| {
        for (id, year, release_date) in rows {
            let Some(label) =
                cinema_domain::tagging::year_label_from(release_date.as_deref(), year)
            else {
                continue;
            };
            ItemTagRepo::replace_metadata(conn, &id, dimension, &[label]).map_err(port_err)?;
            SearchIndexRepo::reindex_item(conn, &id).map_err(port_err)?;
            count += 1;
        }
        Ok(())
    })();
    match res {
        Ok(()) => {
            conn.execute_batch("COMMIT")
                .map_err(|e| PortError::Backend(e.to_string()))?;
            Ok(count)
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK");
            Err(err)
        }
    }
}

/// 把「在线源、曾被复位为 pending、但实际抓取过（`scraped_at` 非空）」的条目恢复为
/// `done`（单条 SQL 原子完成，零内存加载）。
pub fn restore_reset_online_scrapes(db: &Database) -> Result<usize> {
    let conn = db.conn();
    let changed = conn
        .execute(
            "UPDATE media_item
             SET scrape_state = 'done', scrape_error = NULL
             WHERE scrape_state = 'pending'
               AND scraped_at IS NOT NULL
               AND source_id IN (SELECT id FROM media_source WHERE kind = 'online_site')",
            [],
        )
        .map_err(|e| PortError::Backend(e.to_string()))?;
    Ok(changed)
}

/// 系列解析的时间界线：在它之前抓过的在线条目需要重抓一次才能补上「系列」。
///
/// 首次调用时把当前时间写入设置表，之后一直沿用；重抓成功会刷新条目的
/// `scraped_at`，因此同一条目不会被反复纳入队列。
pub fn series_cutoff(db: &Database, setting_key: &str) -> Result<i64> {
    let conn = db.conn();
    if let Some(raw) = SettingRepo::get(conn, setting_key).map_err(port_err)? {
        if let Ok(value) = raw.trim().parse::<i64>() {
            return Ok(value);
        }
    }
    let now = cinema_infra::now_ms();
    SettingRepo::set(conn, setting_key, &now.to_string()).map_err(port_err)?;
    Ok(now)
}

/// SQLite 支撑的入库 / 进度仓储。
pub struct DbStore {
    db: Arc<Mutex<Database>>,
    /// 海报缓存目录（导出时若有海报则一并复制；当前无元数据源，通常为空）。
    poster_dir: Option<PathBuf>,
}

impl DbStore {
    /// 共享同一份数据库句柄（组合根的其他部分也要用它读海报墙）。
    pub fn shared(db: Arc<Mutex<Database>>, poster_dir: Option<PathBuf>) -> Self {
        Self { db, poster_dir }
    }

    fn with<T>(&self, f: impl FnOnce(&Database) -> Result<T>) -> Result<T> {
        let guard = self
            .db
            .lock()
            .map_err(|_| PortError::Backend("数据库锁不可用".into()))?;
        f(&guard)
    }

    /// 已刮削完成但没有短评的条目（手动补齐时重试短评用）。
    pub fn ids_done_without_comments(&self, source_id: Option<&SourceId>) -> Result<Vec<ItemId>> {
        self.with(|db| {
            MediaItemRepo::ids_done_without_comments(db.conn(), source_id).map_err(port_err)
        })
    }

    /// 需要（重新）刮削的条目：缺封面、刮削未完成、或没有元数据标签。
    pub fn ids_missing_metadata(&self, source_id: Option<&SourceId>) -> Result<Vec<ItemId>> {
        let mut ids = self.with(|db| {
            MediaItemRepo::ids_missing_metadata(db.conn(), source_id).map_err(port_err)
        })?;
        // 库里登记了封面但文件不在：界面同样没有封面，属于必须补齐的对象。
        // SQL 看不到文件系统，只能在这里复核补进来。
        let mut seen: std::collections::HashSet<String> =
            ids.iter().map(|id| id.0.clone()).collect();
        for id in self.ids_cover_file_missing(source_id)? {
            if seen.insert(id.0.clone()) {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    /// 封面登记了但文件缺失的条目（SQL 看不到文件系统，需要在这里复核）。
    pub fn ids_cover_file_missing(&self, source_id: Option<&SourceId>) -> Result<Vec<ItemId>> {
        let refs = self
            .with(|db| MediaItemRepo::poster_refs(db.conn(), source_id).map_err(port_err))?;
        Ok(refs
            .into_iter()
            .filter_map(|(id, poster)| {
                let poster = poster.unwrap_or_default();
                (!poster.is_empty() && !self.poster_file_exists(&poster)).then_some(id)
            })
            .collect())
    }

    /// 元数据缺口：`(缺封面, 缺元数据标签)`。
    ///
    /// 封面按**文件**判定：登记了 `poster_id` 但文件缺失同样算缺。
    pub fn metadata_gaps(&self, source_id: Option<&SourceId>) -> Result<(usize, usize)> {
        let (db_covers, tags) =
            self.with(|db| MediaItemRepo::metadata_gaps(db.conn(), source_id).map_err(port_err))?;
        let file_covers = self.ids_cover_file_missing(source_id)?.len();
        Ok((db_covers + file_covers, tags))
    }

    /// 已登记的海报文件是否真的落盘（在线源封面是懒抓的，登记名不等于有文件）。
    pub fn poster_file_exists(&self, poster_id: &str) -> bool {
        self.poster_dir
            .as_ref()
            .map(|dir| dir.join(safe_name(poster_id)).is_file())
            .unwrap_or(false)
    }

    /// 条目当前已入库的截图列表（补足抽帧前先读一次，避免覆盖已有图）。
    pub fn screenshots(&self, id: &ItemId) -> Result<Vec<ScrapedImage>> {
        self.with(|db| MetadataRepo::screenshots(db.conn(), id).map_err(port_err))
    }

    /// 条目当前的标签（按维度）。外部补全合并标签时以它为基础，避免丢掉已有取值。
    pub fn item_tags(&self, id: &ItemId) -> Result<BTreeMap<String, Vec<String>>> {
        self.with(|db| ItemTagRepo::of_item(db.conn(), id).map_err(port_err))
    }

    /// 系列回填候选：在线源、已刮削完成、早于 `cutoff_ms` 且**还没有系列标签**的条目。
    ///
    /// 这些条目是在解析「清單」（系列列表）上线前抓的，需要重抓一次才能补上系列信息。
    /// 用 `scraped_at` 作界线：重抓成功会刷新时间，因此不会被反复纳入队列。
    ///
    /// 已有系列标签的条目直接跳过：抓取某条目时会顺带给库内同系列的其他作品打标，
    /// 因此一个系列通常只需访问一两部作品，不必逐条重抓。
    pub fn online_items_before_series_cutoff(
        &self,
        source_id: Option<&SourceId>,
        cutoff_ms: i64,
        limit: usize,
    ) -> Result<Vec<ItemId>> {
        let (online, items, tagged) = self.with(|db| {
            let online: std::collections::HashSet<SourceId> = MediaSourceRepo::list(db.conn())
                .map_err(port_err)?
                .into_iter()
                .filter(|src| src.kind == SourceKind::OnlineSite)
                .map(|src| src.id)
                .collect();
            let items = MediaItemRepo::list(db.conn(), source_id).map_err(port_err)?;
            let tagged: std::collections::HashSet<String> = ItemTagRepo::all(db.conn())
                .map_err(port_err)?
                .into_iter()
                .filter(|(_, tags)| tags.contains_key(DIM_SERIES))
                .map(|(id, _)| id)
                .collect();
            Ok((online, items, tagged))
        })?;
        Ok(items
            .into_iter()
            .filter(|item| online.contains(&item.source_id))
            .filter(|item| item.scrape_state == ScrapeState::Done)
            .filter(|item| item.scraped_at.map_or(true, |at| at < cutoff_ms))
            .filter(|item| !tagged.contains(&item.id.0))
            .take(limit)
            .map(|item| item.id)
            .collect())
    }

    /// 按详情页地址批量取库内条目 id（同系列关联时用）。
    pub fn item_ids_by_urls(&self, urls: &[String]) -> Result<Vec<ItemId>> {
        self.with(|db| MediaItemRepo::ids_by_urls(db.conn(), urls).map_err(port_err))
    }

    /// 全库条目（启动回填等维护任务用）。
    pub fn all_items(&self) -> Result<Vec<MediaItem>> {
        self.with(|db| MediaItemRepo::list(db.conn(), None).map_err(port_err))
    }

    /// 写入「已下载」派生标签（幂等）。只在完整文件落盘后调用。
    pub fn mark_downloaded(&self, id: &ItemId) -> Result<()> {
        self.with(|db| {
            ItemTagRepo::replace_derived(db.conn(), id, DIM_DOWNLOAD, &[DOWNLOAD_DONE.to_owned()])
                .map_err(|e| PortError::Backend(e.to_string()))?;
            SearchIndexRepo::reindex_item(db.conn(), id).map_err(port_err)
        })
    }
}

impl TagStore for DbStore {
    fn replace_derived_tags(
        &self,
        item_id: &ItemId,
        dimension_id: &str,
        values: &[String],
    ) -> Result<()> {
        self.with(|db| {
            ItemTagRepo::replace_derived(db.conn(), item_id, dimension_id, values).map_err(port_err)
        })
    }

    fn reindex_item(&self, item_id: &ItemId) -> Result<()> {
        self.with(|db| SearchIndexRepo::reindex_item(db.conn(), item_id).map_err(port_err))
    }
}

impl ImportStore for DbStore {
    fn upsert_discovered(
        &self,
        src: &MediaSource,
        candidate: &DiscoveredItem,
    ) -> Result<MediaItem> {
        self.with(|db| {
            let conn = db.conn();
            // 外键要求源先存在；重复写入同一源是幂等的
            MediaSourceRepo::upsert(conn, src).map_err(port_err)?;

            let mut item = MediaItem::pending_fill(
                item_id_for(&candidate.stable_key),
                src.id.clone(),
                candidate
                    .title_hint
                    .clone()
                    .unwrap_or_else(|| "未命名".into()),
            );
            item.stable_key = candidate.stable_key.clone();
            item.rel_path = candidate.rel_path.clone();
            item.url = candidate.url.clone();
            // 海报引用（在线站点源在发现时登记已缓存的封面文件名；本地源为 None）
            item.poster_id = candidate.poster_ref.clone();
            item.overview = candidate.note.clone();

            let id = MediaItemRepo::upsert(conn, &item).map_err(port_err)?;
            MediaItemRepo::get(conn, &id)
                .map_err(port_err)?
                .ok_or_else(|| PortError::Backend(format!("条目 {id} 写入后读取失败")))
        })
    }

    fn set_item_duration(&self, item_id: &ItemId, duration_ms: Option<i64>) -> Result<()> {
        self.with(|db| {
            MediaItemRepo::set_duration(db.conn(), item_id, duration_ms).map_err(port_err)
        })
    }

    fn set_source_state(&self, source_id: &SourceId, state: SourceState) -> Result<()> {
        self.with(|db| {
            MediaSourceRepo::set_scan_result(
                db.conn(),
                source_id,
                state,
                cinema_infra::now_ms(),
            )
            .map_err(port_err)
        })
    }

    fn set_source_error(&self, source_id: &SourceId, message: Option<&str>) -> Result<()> {
        self.with(|db| MediaSourceRepo::set_last_error(db.conn(), source_id, message).map_err(port_err))
    }

    fn has_derived_tag(&self, item_id: &ItemId, dimension_id: &str) -> Result<bool> {
        self.with(|db| {
            ItemTagRepo::has_on_dimension(db.conn(), item_id, dimension_id).map_err(port_err)
        })
    }
}

impl ProgressStore for DbStore {
    fn put(&self, item_id: &ItemId, progress: Progress) -> Result<()> {
        self.with(|db| PlaybackRepo::put(db.conn(), item_id, progress).map_err(port_err))
    }

    fn get(&self, item_id: &ItemId) -> Result<Option<Progress>> {
        self.with(|db| PlaybackRepo::get(db.conn(), item_id).map_err(port_err))
    }

    fn set_watched(&self, item_id: &ItemId, watched: bool) -> Result<()> {
        self.with(|db| PlaybackRepo::set_watched(db.conn(), item_id, watched).map_err(port_err))
    }
}

impl SearchStore for DbStore {
    fn dimensions(&self) -> Result<Vec<TagDimensionDef>> {
        self.with(|db| DimensionRepo::list(db.conn()).map_err(port_err))
    }

    fn tags_of_dimension(&self, dimension_id: &str) -> Result<Vec<TagUsage>> {
        self.with(|db| TagRepo::usage_by_dimension(db.conn(), dimension_id).map_err(port_err))
    }

    fn items(&self) -> Result<Vec<MediaItem>> {
        self.with(|db| MediaItemRepo::list(db.conn(), None).map_err(port_err))
    }

    fn items_for_source(&self, source_id: Option<&str>) -> Result<Vec<MediaItem>> {
        self.with(|db| {
            let sid = source_id.filter(|s| !s.is_empty()).map(SourceId::from);
            MediaItemRepo::list(db.conn(), sid.as_ref()).map_err(port_err)
        })
    }

    fn all_item_tags(&self) -> Result<BTreeMap<String, ItemTags>> {
        self.with(|db| ItemTagRepo::all(db.conn()).map_err(port_err))
    }

    fn match_ids(&self, text: &str) -> Result<Vec<ItemId>> {
        self.with(|db| SearchIndexRepo::match_ids(db.conn(), text).map_err(port_err))
    }

    fn progress_state(&self, item_id: &ItemId) -> Result<ProgressState> {
        self.with(|db| {
            let progress = PlaybackRepo::get(db.conn(), item_id).map_err(port_err)?;
            let watched = PlaybackRepo::is_watched(db.conn(), item_id).map_err(port_err)?;
            let last_watched_at =
                PlaybackRepo::last_updated_at(db.conn(), item_id).map_err(port_err)?;
            Ok(ProgressState {
                watched,
                // 有行即有有效进度：L1 只会写入通过门槛的进度
                has_progress: progress.is_some(),
                last_watched_at,
                position_ms: progress.map(|p| p.position_ms).unwrap_or(0),
                duration_ms: progress.and_then(|p| p.duration_ms),
            })
        })
    }

    fn all_progress_states(&self) -> Result<Option<HashMap<String, ProgressState>>> {
        self.all_progress_map().map(Some)
    }
}

impl DbStore {
    /// 一次性读取全库播放进度映射，避免列表渲染逐条回查数据库。
    pub fn all_progress_map(&self) -> Result<HashMap<String, ProgressState>> {
        self.with(|db| {
            let raw = PlaybackRepo::list_all(db.conn()).map_err(port_err)?;
            let mut out = HashMap::with_capacity(raw.len());
            for (id, snap) in raw {
                out.insert(
                    id,
                    ProgressState {
                        watched: snap.watched,
                        has_progress: true,
                        last_watched_at: snap.updated_at,
                        position_ms: snap.position_ms,
                        duration_ms: snap.duration_ms,
                    },
                );
            }
            Ok(out)
        })
    }
}

impl SubtitleStore for DbStore {
    fn save_track(&self, track: &SubtitleTrack) -> Result<()> {
        self.with(|db| SubtitleTrackRepo::upsert(db.conn(), track).map_err(port_err))
    }

    fn delete_tracks_of_kind(&self, item_id: &ItemId, kind: SubtitleKind) -> Result<()> {
        self.with(|db| {
            // 先列后删：仓储只提供按 id 删除，类型过滤留在本层
            let tracks = SubtitleTrackRepo::list_by_item(db.conn(), item_id).map_err(port_err)?;
            for track in tracks.into_iter().filter(|t| t.kind == kind) {
                SubtitleTrackRepo::delete(db.conn(), &track.id).map_err(port_err)?;
            }
            Ok(())
        })
    }

    fn list_tracks(&self, item_id: &ItemId) -> Result<Vec<SubtitleTrack>> {
        self.with(|db| SubtitleTrackRepo::list_by_item(db.conn(), item_id).map_err(port_err))
    }

    fn has_track_kind(&self, item_id: &ItemId, kind: SubtitleKind) -> Result<bool> {
        self.with(|db| SubtitleTrackRepo::exists_kind(db.conn(), item_id, kind).map_err(port_err))
    }

    fn setting(&self, key: &str) -> Result<Option<String>> {
        self.with(|db| SettingRepo::get(db.conn(), key).map_err(port_err))
    }

    fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.with(|db| SettingRepo::set(db.conn(), key, value).map_err(port_err))
    }
}

impl PortabilityStore for DbStore {
    fn export_package(&self, dest: &str) -> Result<ExportOutcome> {
        let poster_dir = self.poster_dir.clone();
        self.with(|db| {
            cinema_infra::portability::export_package(db.conn(), Path::new(dest), poster_dir.as_deref())
                .map_err(port_err)
        })
    }

    fn packaged_schema_version(&self, src: &str) -> Result<i64> {
        self.with(|_db| {
            cinema_infra::portability::packaged_schema_version(Path::new(src)).map_err(port_err)
        })
    }

    fn import_package(&self, src: &str) -> Result<ImportOutcome> {
        let poster_dir = self.poster_dir.clone();
        self.with(|db| {
            cinema_infra::portability::import_package(db.conn(), Path::new(src), poster_dir.as_deref())
                .map_err(port_err)
        })
    }

    fn local_schema_version(&self) -> Result<i64> {
        self.with(|db| MigrationRunner::current_version(db.conn()).map_err(port_err))
    }
}

impl MetadataStore for DbStore {
    fn item(&self, id: &ItemId) -> Result<MediaItem> {
        self.with(|db| {
            MediaItemRepo::get(db.conn(), id)
                .map_err(port_err)?
                .ok_or_else(|| PortError::NotFound(format!("条目不存在：{}", id.0)))
        })
    }

    fn save_scraped(&self, item: &MediaItem) -> Result<()> {
        self.with(|db| MediaItemRepo::save_scraped(db.conn(), item).map_err(port_err))
    }

    fn set_scrape_state(
        &self,
        id: &ItemId,
        state: ScrapeState,
        error: Option<&str>,
    ) -> Result<()> {
        self.with(|db| MediaItemRepo::set_scrape_state(db.conn(), id, state, error).map_err(port_err))
    }

    fn pending_ids(&self, source_id: Option<&SourceId>) -> Result<Vec<ItemId>> {
        self.with(|db| MediaItemRepo::ids_pending_scrape(db.conn(), source_id).map_err(port_err))
    }

    fn reset_running(&self) -> Result<usize> {
        self.with(|db| MediaItemRepo::reset_running_scrapes(db.conn()).map_err(port_err))
    }

    fn replace_screenshots(&self, id: &ItemId, shots: &[ScrapedImage]) -> Result<()> {
        self.with(|db| MetadataRepo::replace_screenshots(db.conn(), id, shots).map_err(port_err))
    }

    fn replace_comments(&self, id: &ItemId, comments: &[ScrapedComment]) -> Result<()> {
        self.with(|db| MetadataRepo::replace_comments(db.conn(), id, comments).map_err(port_err))
    }

    fn replace_metadata_tags(
        &self,
        id: &ItemId,
        dimension_id: &str,
        values: &[String],
    ) -> Result<()> {
        self.with(|db| {
            ItemTagRepo::replace_metadata(db.conn(), id, dimension_id, values).map_err(port_err)
        })
    }

    fn reindex_item(&self, id: &ItemId) -> Result<()> {
        self.with(|db| SearchIndexRepo::reindex_item(db.conn(), id).map_err(port_err))
    }

    fn write_poster(&self, id: &ItemId, bytes: &[u8]) -> Result<String> {
        let dir = self
            .poster_dir
            .clone()
            .ok_or_else(|| PortError::Backend("未配置海报目录".into()))?;
        std::fs::create_dir_all(&dir).map_err(|e| port_err(InfraError::Io(e)))?;
        // 文件名只由条目 id 决定：重复刮削直接覆盖，不会越积越多
        let name = format!("{}.{}", safe_name(&id.0), image_ext(bytes));
        std::fs::write(dir.join(&name), bytes).map_err(|e| port_err(InfraError::Io(e)))?;
        Ok(name)
    }

    fn write_screenshot(&self, id: &ItemId, file_name: &str, bytes: &[u8]) -> Result<()> {
        let dir = self.data_root()?.join("shots");
        std::fs::create_dir_all(&dir).map_err(|e| port_err(InfraError::Io(e)))?;
        let _ = id;
        std::fs::write(dir.join(safe_name(file_name)), bytes)
            .map_err(|e| port_err(InfraError::Io(e)))
    }

    fn trailer_dest(&self, id: &ItemId, ext: &str) -> Result<PathBuf> {
        let dir = self.data_root()?.join("trailers");
        std::fs::create_dir_all(&dir).map_err(|e| port_err(InfraError::Io(e)))?;
        let ext = ext.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>();
        Ok(dir.join(format!("{}.{}", safe_name(&id.0), ext)))
    }
}

impl DbStore {
    /// 数据目录：海报目录的父目录（组合根保证存在）。
    fn data_root(&self) -> Result<PathBuf> {
        self.poster_dir
            .as_ref()
            .and_then(|dir| dir.parent().map(Path::to_path_buf))
            .ok_or_else(|| PortError::Backend("未配置数据目录".into()))
    }
}

/// 只保留安全字符，防止外部文件名带路径分隔写穿目录。
fn safe_name(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c == '.' {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// 按文件头判断图片扩展名；识别不了时按 jpg（站点封面恒为 jpeg）。
fn image_ext(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8]) {
        "jpg"
    } else if bytes.starts_with(b"\x89PNG") {
        "png"
    } else if bytes.starts_with(b"RIFF") {
        "webp"
    } else {
        "jpg"
    }
}
