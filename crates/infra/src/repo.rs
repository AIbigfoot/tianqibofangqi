//! L4 仓储：媒体源 / 条目 / 观看进度的读写。
//!
//! 写入一律幂等：条目以 `stable_key`（源 + 规范化相对路径 / URL）为稳定键 UPSERT，
//! 重复扫描不会产生重复行，也不会覆盖用户数据（标题 / 年份 / 海报 / 锁定字段）。
//! 这正是 PRD FR-01「同一物理文件被重复扫描时合并为一条条目」的落点。

use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension, Row};

use cinema_domain::model::{
    IdentifyState, ItemId, MediaItem, MediaSource, MetaState, Progress, ScrapedComment,
    ScrapedImage, ScrapeState, SourceId, SourceKind, SourceState,
};

use crate::error::Result;
use crate::now_ms;

// ---------------------------------------------------------------------------
// 枚举 ↔ 数据库文本
// ---------------------------------------------------------------------------

fn kind_to_str(kind: SourceKind) -> &'static str {
    match kind {
        SourceKind::LocalFolder => "local_folder",
        SourceKind::LanPath => "lan_path",
        SourceKind::DirectUrl => "direct_url",
        SourceKind::CloudDrive => "cloud_drive",
        SourceKind::OnlineSite => "online_site",
    }
}

/// 未知取值不猜测：回落到本地目录，避免因历史脏数据让整个库读不出来。
fn kind_from_str(raw: &str) -> SourceKind {
    match raw {
        "lan_path" => SourceKind::LanPath,
        "direct_url" => SourceKind::DirectUrl,
        "cloud_drive" => SourceKind::CloudDrive,
        "online_site" => SourceKind::OnlineSite,
        _ => SourceKind::LocalFolder,
    }
}

fn source_state_to_str(state: SourceState) -> &'static str {
    match state {
        SourceState::Idle => "idle",
        SourceState::Scanning => "scanning",
        SourceState::ScanFailed => "scan_failed",
    }
}

fn source_state_from_str(raw: &str) -> SourceState {
    match raw {
        "scanning" => SourceState::Scanning,
        "scan_failed" => SourceState::ScanFailed,
        _ => SourceState::Idle,
    }
}

fn identify_to_str(state: IdentifyState) -> &'static str {
    match state {
        IdentifyState::Identified => "identified",
        IdentifyState::Pending => "pending",
    }
}

fn identify_from_str(raw: &str) -> IdentifyState {
    match raw {
        "identified" => IdentifyState::Identified,
        _ => IdentifyState::Pending,
    }
}

fn meta_to_str(state: MetaState) -> &'static str {
    match state {
        MetaState::Complete => "complete",
        MetaState::PendingFill => "pending_fill",
    }
}

fn meta_from_str(raw: &str) -> MetaState {
    match raw {
        "complete" => MetaState::Complete,
        _ => MetaState::PendingFill,
    }
}

fn scrape_to_str(state: ScrapeState) -> &'static str {
    match state {
        ScrapeState::Pending => "pending",
        ScrapeState::Running => "running",
        ScrapeState::Done => "done",
        ScrapeState::Failed => "failed",
        ScrapeState::NoCode => "no_code",
    }
}

fn scrape_from_str(raw: &str) -> ScrapeState {
    match raw {
        "running" => ScrapeState::Running,
        "done" => ScrapeState::Done,
        "failed" => ScrapeState::Failed,
        "no_code" => ScrapeState::NoCode,
        _ => ScrapeState::Pending,
    }
}

// ---------------------------------------------------------------------------
// media_source
// ---------------------------------------------------------------------------

/// 媒体源仓储。
pub struct MediaSourceRepo;

impl MediaSourceRepo {
    /// 新增或覆盖一条源（按 id）。同名同路径重复添加不产生第二行。
    pub fn upsert(conn: &Connection, src: &MediaSource) -> Result<()> {
        conn.execute(
            "INSERT INTO media_source (id, kind, name, location, exclude_rules, state, last_scan_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(id) DO UPDATE SET
                 kind = excluded.kind,
                 name = excluded.name,
                 location = excluded.location,
                 exclude_rules = excluded.exclude_rules,
                 state = excluded.state,
                 last_scan_at = excluded.last_scan_at",
            params![
                src.id.as_str(),
                kind_to_str(src.kind),
                src.name,
                src.location,
                src.exclude_rules,
                source_state_to_str(src.state),
                src.last_scan_at,
            ],
        )?;
        Ok(())
    }

    pub fn get(conn: &Connection, id: &SourceId) -> Result<Option<MediaSource>> {
        let found = conn
            .query_row(
                "SELECT id, kind, name, location, exclude_rules, state, last_scan_at
                 FROM media_source WHERE id = ?1",
                params![id.as_str()],
                read_source,
            )
            .optional()?;
        Ok(found)
    }

    /// 全部源，按创建顺序（SQLite 无隐式顺序，这里按 id 稳定排序）。
    pub fn list(conn: &Connection) -> Result<Vec<MediaSource>> {
        let mut stmt = conn.prepare(
            "SELECT id, kind, name, location, exclude_rules, state, last_scan_at
             FROM media_source ORDER BY id",
        )?;
        let rows = stmt.query_map(params![], read_source)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// 记录一次扫描的结局。某源失败只置该源为 `scan_failed`，不影响其他源。
    pub fn set_scan_result(
        conn: &Connection,
        id: &SourceId,
        state: SourceState,
        scanned_at: i64,
    ) -> Result<()> {
        conn.execute(
            "UPDATE media_source SET state = ?2, last_scan_at = ?3 WHERE id = ?1",
            params![id.as_str(), source_state_to_str(state), scanned_at],
        )?;
        Ok(())
    }

    /// 记录 / 清除「最近一次扫描失败原因」（PRD FR-01 异常表：路径不可访问时要提示原因）。
    ///
    /// 该列不在 [`MediaSource`] 模型里：原因属于「一次扫描的结局」，与源的身份无关，
    /// 因此单独读写，避免为了一个诊断字段改动领域模型。
    pub fn set_last_error(conn: &Connection, id: &SourceId, message: Option<&str>) -> Result<()> {
        conn.execute(
            "UPDATE media_source SET last_error = ?2 WHERE id = ?1",
            params![id.as_str(), message],
        )?;
        Ok(())
    }

    pub fn last_error(conn: &Connection, id: &SourceId) -> Result<Option<String>> {
        let found: Option<Option<String>> = conn
            .query_row(
                "SELECT last_error FROM media_source WHERE id = ?1",
                params![id.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.flatten())
    }

    /// 移除源及其全部条目（库内记录），返回被清掉的条目数。
    ///
    /// 条目由外键 `ON DELETE CASCADE` 一并移除；`item_fts` 没有触发器，
    /// 因此先按源删索引、再删源，并放在同一事务里。
    /// **只删库内记录，不动磁盘文件**。「保留用户数据并标记文件缺失」的路径由 L1 决定，
    /// 不在仓储内隐式处理。
    pub fn remove(conn: &Connection, id: &SourceId) -> Result<usize> {
        let tx = conn.unchecked_transaction()?;
        let items = tx.execute(
            "DELETE FROM item_fts WHERE item_id IN (SELECT id FROM media_item WHERE source_id = ?1)",
            params![id.as_str()],
        )?;
        tx.execute("DELETE FROM media_source WHERE id = ?1", params![id.as_str()])?;
        // 合并目录的登记随源一起消失，避免残留指向已删源的根目录
        tx.execute(
            "DELETE FROM source_extra_root WHERE source_id = ?1",
            params![id.as_str()],
        )?;
        tx.commit()?;
        Ok(items)
    }
}

fn read_source(row: &Row<'_>) -> rusqlite::Result<MediaSource> {
    let kind: String = row.get(1)?;
    let state: String = row.get(5)?;
    Ok(MediaSource {
        id: SourceId(row.get(0)?),
        kind: kind_from_str(&kind),
        name: row.get(2)?,
        location: row.get(3)?,
        exclude_rules: row.get(4)?,
        state: source_state_from_str(&state),
        last_scan_at: row.get(6)?,
    })
}

// ---------------------------------------------------------------------------
// source_extra_root（合并目录：只登记附加根，不移动文件）
// ---------------------------------------------------------------------------

/// 媒体源附加根目录仓储。
pub struct SourceRootRepo;

impl SourceRootRepo {
    pub fn list(conn: &Connection, source_id: &SourceId) -> Result<Vec<String>> {
        let mut stmt = conn.prepare(
            "SELECT path FROM source_extra_root WHERE source_id = ?1 ORDER BY created_at, path",
        )?;
        let rows = stmt.query_map(params![source_id.as_str()], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn add(conn: &Connection, source_id: &SourceId, path: &str) -> Result<()> {
        conn.execute(
            "INSERT INTO source_extra_root (source_id, path, created_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(source_id, path) DO NOTHING",
            params![source_id.as_str(), path, now_ms()],
        )?;
        Ok(())
    }

    pub fn remove(conn: &Connection, source_id: &SourceId, path: &str) -> Result<()> {
        conn.execute(
            "DELETE FROM source_extra_root WHERE source_id = ?1 AND path = ?2",
            params![source_id.as_str(), path],
        )?;
        Ok(())
    }

    /// 该附加根下已入库的条目 id（`rel_path` 记的是绝对路径）。
    pub fn item_ids_under(
        conn: &Connection,
        source_id: &SourceId,
        root: &str,
    ) -> Result<Vec<String>> {
        let normalized = root.replace('\\', "/");
        let prefix = format!("{}/%", normalized.trim_end_matches('/'));
        let mut stmt = conn.prepare(
            "SELECT id FROM media_item WHERE source_id = ?1 AND (rel_path = ?2 OR rel_path LIKE ?3)",
        )?;
        let rows = stmt.query_map(
            params![source_id.as_str(), normalized, prefix],
            |row| row.get::<_, String>(0),
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------
// media_item
// ---------------------------------------------------------------------------

/// 媒体条目仓储。
pub struct MediaItemRepo;

/// 单个媒体源的元数据覆盖情况（库管理展示用）。
///
/// 统计口径：只算未标记缺失的条目；每项计数是「已具备该字段的条目数」，
/// 缺失量由前端用 `total - 已具备` 得出。
#[derive(Debug, Clone, Default)]
pub struct SourceMetaStats {
    pub total: u64,
    /// 有封面。
    pub poster: u64,
    /// 有番号（外部编号）。
    pub external_code: u64,
    /// 有发行日期。
    pub release_date: u64,
    /// 演员 / 导演 / 片商 / 系列 / 类别（有该维度的元数据标签）。
    pub actor: u64,
    pub director: u64,
    pub maker: u64,
    pub series: u64,
    pub category: u64,
    /// 有本地预告片。
    pub trailer: u64,
    /// 有截图（至少一张）。
    pub screenshots: u64,
    /// 有短评（至少一条）。
    pub comments: u64,
    /// 已知时长。
    pub duration: u64,
    /// 抓取状态分布。
    pub done: u64,
    pub failed: u64,
    pub pending: u64,
    pub no_code: u64,
    /// 最近一次抓取完成时间（毫秒）。
    pub last_scraped_at: Option<i64>,
}

impl MediaItemRepo {
    /// 幂等 UPSERT，返回条目标识。
    ///
    /// 命中 `stable_key` 时只更新「跟着文件走」的字段（相对路径 / URL / 大小 / 修改时间），
    /// 并清空 `missing_at`（文件回来了）。标题、年份、海报、锁定字段等可能承载用户
    /// 修改的字段一律保留 —— 这是 PRD FR-01「已识别的元数据与用户标签不被覆盖」。
    pub fn upsert(conn: &Connection, item: &MediaItem) -> Result<ItemId> {
        let ts = now_ms();
        let id: String = conn.query_row(
            "INSERT INTO media_item (
                 id, source_id, stable_key, rel_path, url, title, year, duration_ms, rating,
                 overview, poster_id, size_bytes, mtime, identify_state, meta_state, field_locks,
                 missing_at, created_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16,
                       NULL, ?17, ?17)
             ON CONFLICT(stable_key) DO UPDATE SET
                 rel_path = excluded.rel_path,
                 url = excluded.url,
                 size_bytes = excluded.size_bytes,
                 mtime = excluded.mtime,
                 missing_at = NULL,
                 updated_at = excluded.updated_at
             RETURNING id",
            params![
                item.id.as_str(),
                item.source_id.as_str(),
                item.stable_key,
                item.rel_path,
                item.url,
                item.title,
                item.year,
                item.duration_ms,
                item.rating.map(f64::from),
                item.overview,
                item.poster_id,
                item.size_bytes.map(|v| v as i64),
                item.mtime,
                identify_to_str(item.identify_state),
                meta_to_str(item.meta_state),
                item.field_locks,
                ts,
            ],
            |row| row.get::<_, String>(0),
        )?;
        Ok(ItemId(id))
    }

    /// 把一集登记在某部剧下面。片库列表不展示它，进度按这一集的 id 保存。
    ///
    /// 再次刷新只更新标题和地址，不碰观看进度。
    pub fn upsert_episode(
        conn: &Connection,
        id: &ItemId,
        parent_id: &ItemId,
        source_id: &SourceId,
        stable_key: &str,
        url: &str,
        title: &str,
    ) -> Result<ItemId> {
        let ts = now_ms();
        let saved: String = conn.query_row(
            "INSERT INTO media_item (
                 id, source_id, stable_key, rel_path, url, title, year, duration_ms, rating,
                 overview, poster_id, size_bytes, mtime, identify_state, meta_state, field_locks,
                 missing_at, created_at, updated_at, parent_id
             ) VALUES (?1, ?2, ?3, NULL, ?4, ?5, NULL, NULL, NULL,
                       NULL, NULL, NULL, NULL, 'pending', 'pending_fill', NULL,
                       NULL, ?6, ?6, ?7)
             ON CONFLICT(stable_key) DO UPDATE SET
                 url = excluded.url,
                 title = excluded.title,
                 parent_id = excluded.parent_id,
                 missing_at = NULL,
                 updated_at = excluded.updated_at
             RETURNING id",
            params![
                id.as_str(),
                source_id.as_str(),
                stable_key,
                url,
                title,
                ts,
                parent_id.as_str()
            ],
            |row| row.get(0),
        )?;
        Ok(ItemId(saved))
    }

    pub fn get(conn: &Connection, id: &ItemId) -> Result<Option<MediaItem>> {
        let found = conn
            .query_row(
                &format!("SELECT {ITEM_COLUMNS} FROM media_item WHERE id = ?1"),
                params![id.as_str()],
                read_item,
            )
            .optional()?;
        Ok(found)
    }

    /// 条目清单。`source_id` 为 `None` 时返回全库，供海报墙使用。
    pub fn list(conn: &Connection, source_id: Option<&SourceId>) -> Result<Vec<MediaItem>> {
        let (sql, args): (String, Vec<String>) = match source_id {
            Some(id) => (
                format!("SELECT {ITEM_COLUMNS} FROM media_item WHERE source_id = ?1 AND parent_id IS NULL ORDER BY id"),
                vec![id.0.clone()],
            ),
            None => (
                format!("SELECT {ITEM_COLUMNS} FROM media_item WHERE parent_id IS NULL ORDER BY id"),
                Vec::new(),
            ),
        };
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args), read_item)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// 按详情页地址批量取条目 id（同系列关联时用，避免逐条查询）。
    ///
    /// 只做 `url IN (...)` 匹配：地址由站点给出、已入库时原样保存，不做归一化。
    pub fn ids_by_urls(conn: &Connection, urls: &[String]) -> Result<Vec<ItemId>> {
        if urls.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = (1..=urls.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!("SELECT id FROM media_item WHERE url IN ({placeholders}) ORDER BY id");
        let mut stmt = conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(urls.iter()), |row| {
            row.get::<_, String>(0).map(ItemId)
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// 某维度下命中任意给定取值的条目 id（详情页「系列」列表等聚合用）。
    ///
    /// `names` 为空时直接返回空；同一取值可能挂在多个条目上，`DISTINCT` 去重。
    pub fn ids_by_tag_names(
        conn: &Connection,
        dimension_id: &str,
        names: &[String],
    ) -> Result<Vec<ItemId>> {
        if names.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = (2..=names.len() + 1)
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let sql = format!(
            "SELECT DISTINCT m.id FROM media_item m
             JOIN item_tag it ON it.item_id = m.id
             JOIN tag t ON t.id = it.tag_id
             WHERE m.missing_at IS NULL AND t.dimension_id = ?1 AND t.name IN ({placeholders})
             ORDER BY m.id"
        );
        let mut stmt = conn.prepare(&sql)?;
        let mut args: Vec<&dyn rusqlite::ToSql> = vec![&dimension_id];
        for name in names {
            args.push(name);
        }
        let rows = stmt.query_map(args.as_slice(), |row| row.get::<_, String>(0).map(ItemId))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// 全部条目的 `(id, poster_id)`，供调用方按**文件是否存在**判定封面缺口。
    ///
    /// 封面是否可用是文件系统事实，SQL 看不到；仓储只提供登记名，由组合根复核。
    pub fn poster_refs(
        conn: &Connection,
        source_id: Option<&SourceId>,
    ) -> Result<Vec<(ItemId, Option<String>)>> {
        let sql = match source_id {
            Some(_) => {
                "SELECT id, poster_id FROM media_item
                 WHERE source_id = ?1 AND missing_at IS NULL ORDER BY id"
            }
            None => "SELECT id, poster_id FROM media_item WHERE missing_at IS NULL ORDER BY id",
        };
        let mut stmt = conn.prepare(sql)?;
        let mut out = Vec::new();
        if let Some(id) = source_id {
            let rows = stmt.query_map(params![id.as_str()], |row| {
                Ok((
                    ItemId(row.get::<_, String>(0)?),
                    row.get::<_, Option<String>>(1)?,
                ))
            })?;
            for row in rows {
                out.push(row?);
            }
        } else {
            let rows = stmt.query_map(params![], |row| {
                Ok((
                    ItemId(row.get::<_, String>(0)?),
                    row.get::<_, Option<String>>(1)?,
                ))
            })?;
            for row in rows {
                out.push(row?);
            }
        }
        Ok(out)
    }

    /// 有年份信息、但指定维度还没有标签的条目：`(id, year, release_date)`。
    /// 供启动时补齐年份标签使用。
    pub fn items_missing_year_tag(
        conn: &Connection,
        dimension_id: &str,
    ) -> Result<Vec<(ItemId, Option<i32>, Option<String>)>> {
        let mut stmt = conn.prepare(
            "SELECT m.id, m.year, m.release_date
             FROM media_item m
             WHERE (m.year IS NOT NULL OR m.release_date IS NOT NULL)
               AND NOT EXISTS (
                 SELECT 1 FROM item_tag it JOIN tag t ON t.id = it.tag_id
                 WHERE it.item_id = m.id AND t.dimension_id = ?1
               )",
        )?;
        let rows = stmt.query_map(params![dimension_id], |row| {
            Ok((
                ItemId(row.get(0)?),
                row.get::<_, Option<i32>>(1)?,
                row.get::<_, Option<String>>(2)?,
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// 探测得到的时长回填（`probe` 的结果，系统自动不可编辑）。
    pub fn set_duration(conn: &Connection, id: &ItemId, duration_ms: Option<i64>) -> Result<()> {
        conn.execute(
            "UPDATE media_item SET duration_ms = ?2, updated_at = ?3 WHERE id = ?1",
            params![id.as_str(), duration_ms, now_ms()],
        )?;
        Ok(())
    }

    /// 安全重命名后同步更新条目的相对路径。
    pub fn set_rel_path(conn: &Connection, id: &ItemId, rel_path: &str) -> Result<()> {
        conn.execute(
            "UPDATE media_item SET rel_path = ?2, updated_at = ?3 WHERE id = ?1",
            params![id.as_str(), rel_path, now_ms()],
        )?;
        Ok(())
    }

    /// 回填入库时间。仅用于**导入**：`upsert` 的插入路径以当前时间为入库时间，
    /// 而「最近添加」排序要按原库的入库时间还原（PRD FR-07）。
    pub fn set_created_at(conn: &Connection, id: &ItemId, created_at: i64) -> Result<()> {
        conn.execute(
            "UPDATE media_item SET created_at = ?2 WHERE id = ?1",
            params![id.as_str(), created_at],
        )?;
        Ok(())
    }

    /// 该稳定键是否已有条目（导入时判定「本机是否已有此条目」，据此决定用户数据归属）。
    pub fn id_by_stable_key(conn: &Connection, stable_key: &str) -> Result<Option<ItemId>> {
        let found: Option<String> = conn
            .query_row(
                "SELECT id FROM media_item WHERE stable_key = ?1",
                params![stable_key],
                |row| row.get(0),
            )
            .optional()?;
        Ok(found.map(ItemId))
    }

    /// 标记 / 清除「文件缺失」（PRD 异常表：条目保留但置灰，不进入播放）。
    pub fn set_missing(conn: &Connection, id: &ItemId, missing: bool) -> Result<()> {
        let value = if missing { Some(now_ms()) } else { None };
        conn.execute(
            "UPDATE media_item SET missing_at = ?2, updated_at = ?3 WHERE id = ?1",
            params![id.as_str(), value, now_ms()],
        )?;
        Ok(())
    }

    pub fn is_missing(conn: &Connection, id: &ItemId) -> Result<bool> {
        let value: Option<Option<i64>> = conn
            .query_row(
                "SELECT missing_at FROM media_item WHERE id = ?1",
                params![id.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(matches!(value, Some(Some(_))))
    }

    /// 全部「文件缺失」条目的 id。一次查询取全量，避免海报墙逐条目回查。
    pub fn missing_ids(conn: &Connection) -> Result<Vec<ItemId>> {
        let mut stmt = conn.prepare("SELECT id FROM media_item WHERE missing_at IS NOT NULL")?;
        let rows = stmt.query_map(params![], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for row in rows {
            out.push(ItemId(row?));
        }
        Ok(out)
    }

    pub fn count(conn: &Connection) -> Result<u64> {
        let n: i64 = conn.query_row(
            "SELECT count(*) FROM media_item WHERE parent_id IS NULL",
            params![],
            |row| row.get(0),
        )?;
        Ok(n as u64)
    }

    /// 某源下的条目数（「库管理」列源时展示，也让用户判断清除的影响面）。
    pub fn count_by_source(conn: &Connection, source_id: &SourceId) -> Result<u64> {
        let n: i64 = conn.query_row(
            "SELECT count(*) FROM media_item WHERE source_id = ?1 AND parent_id IS NULL",
            params![source_id.as_str()],
            |row| row.get(0),
        )?;
        Ok(n as u64)
    }

    /// 某源最近更新的条目（id, 标题），供库管理列出。刷新源只追加/合并，不改这条查询的语义。
    pub fn recent_titles(
        conn: &Connection,
        source_id: &SourceId,
        limit: u32,
    ) -> Result<Vec<(String, String)>> {
        let mut stmt = conn.prepare(
            "SELECT id, title FROM media_item
             WHERE source_id = ?1 AND parent_id IS NULL
             ORDER BY updated_at DESC
             LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![source_id.as_str(), limit], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// 某源里「带 / 不带」指定标签取值的最近条目。
    ///
    /// 维度与取值都是参数：库管理用它区分「已下载」和「仍在线」，仓储本身不写死取值。
    pub fn recent_titles_by_tag(
        conn: &Connection,
        source_id: &SourceId,
        dimension_id: &str,
        tag_name: &str,
        present: bool,
        limit: u32,
    ) -> Result<Vec<(String, String)>> {
        let sql = if present {
            "SELECT m.id, m.title FROM media_item m
             WHERE m.source_id = ?1 AND m.parent_id IS NULL AND EXISTS (
               SELECT 1 FROM item_tag it
               JOIN tag t ON t.id = it.tag_id
               WHERE it.item_id = m.id AND t.dimension_id = ?2 AND t.name = ?3
             )
             ORDER BY m.updated_at DESC
             LIMIT ?4"
        } else {
            "SELECT m.id, m.title FROM media_item m
             WHERE m.source_id = ?1 AND m.parent_id IS NULL AND NOT EXISTS (
               SELECT 1 FROM item_tag it
               JOIN tag t ON t.id = it.tag_id
               WHERE it.item_id = m.id AND t.dimension_id = ?2 AND t.name = ?3
             )
             ORDER BY m.updated_at DESC
             LIMIT ?4"
        };
        let mut stmt = conn.prepare(sql)?;
        let rows = stmt.query_map(
            params![source_id.as_str(), dimension_id, tag_name, limit],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// 批量移除条目，返回实际删除的条数。
    ///
    /// **只删库内记录，绝不动磁盘文件**——这是「清除入库」与「删除视频」的分界线。
    /// `item_fts` 是独立的 FTS5 表（没有触发器随条目级联），必须同批删除，
    /// 否则搜索仍会命中已清除的条目。整批放在一个事务里：中途失败不留半截数据。
    pub fn remove_many(conn: &Connection, ids: &[ItemId]) -> Result<usize> {
        if ids.is_empty() {
            return Ok(0);
        }
        let tx = conn.unchecked_transaction()?;
        let mut removed = 0usize;
        {
            let mut del_index = tx.prepare("DELETE FROM item_fts WHERE item_id = ?1")?;
            let mut del_item = tx.prepare("DELETE FROM media_item WHERE id = ?1")?;
            for id in ids {
                del_index.execute(params![id.as_str()])?;
                removed += del_item.execute(params![id.as_str()])?;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    /// 写入一次成功刮削的结果（L1 已完成字段合并与用户锁定过滤）。
    ///
    /// 可空字段用 `COALESCE` 保留旧值：本次没抓到封面/预告片时，不把上次下载好的丢掉。
    pub fn save_scraped(conn: &Connection, item: &MediaItem) -> Result<()> {
        conn.execute(
            "UPDATE media_item SET
                 title = ?2,
                 year = ?3,
                 duration_ms = COALESCE(?4, duration_ms),
                 rating = COALESCE(?5, rating),
                 poster_id = COALESCE(?6, poster_id),
                 external_code = COALESCE(?7, external_code),
                 title_origin = COALESCE(?8, title_origin),
                 release_date = COALESCE(?9, release_date),
                 detail_url = COALESCE(?10, detail_url),
                 trailer_file = COALESCE(?11, trailer_file),
                 trailer_url = COALESCE(?12, trailer_url),
                 trailer_fetched_at = COALESCE(?13, trailer_fetched_at),
                 scraped_at = COALESCE(?14, scraped_at),
                 scrape_state = ?15,
                 scrape_error = ?16,
                 identify_state = ?17,
                 meta_state = ?18,
                 updated_at = ?19
             WHERE id = ?1",
            params![
                item.id.as_str(),
                item.title,
                item.year,
                item.duration_ms,
                item.rating.map(f64::from),
                item.poster_id,
                item.external_code,
                item.title_origin,
                item.release_date,
                item.detail_url,
                item.trailer_file,
                item.trailer_url,
                item.trailer_fetched_at,
                item.scraped_at,
                scrape_to_str(item.scrape_state),
                item.scrape_error,
                identify_to_str(item.identify_state),
                meta_to_str(item.meta_state),
                now_ms(),
            ],
        )?;
        Ok(())
    }

    /// 只更新刮削状态与失败原因（不触碰任何元数据字段）。
    pub fn set_scrape_state(
        conn: &Connection,
        id: &ItemId,
        state: ScrapeState,
        error: Option<&str>,
    ) -> Result<()> {
        conn.execute(
            "UPDATE media_item SET scrape_state = ?2, scrape_error = ?3, updated_at = ?4
             WHERE id = ?1",
            params![id.as_str(), scrape_to_str(state), error, now_ms()],
        )?;
        Ok(())
    }

    /// 待刮削的条目 id（`pending` / `failed` / `no_code`，且文件未缺失）。
    ///
    /// `no_code` 也纳入：番号识别规则升级后，之前的「无法识别」条目需要再试一次；
    /// 仍识别不出时只会重新标记，不产生网络请求。
    pub fn ids_pending_scrape(conn: &Connection, source_id: Option<&SourceId>) -> Result<Vec<ItemId>> {
        let sql = match source_id {
            Some(_) => {
                "SELECT id FROM media_item
                 WHERE source_id = ?1 AND missing_at IS NULL
                   AND scrape_state IN ('pending', 'failed', 'no_code')
                 ORDER BY id"
            }
            None => {
                "SELECT id FROM media_item
                 WHERE missing_at IS NULL AND scrape_state IN ('pending', 'failed', 'no_code')
                 ORDER BY id"
            }
        };
        let mut stmt = conn.prepare(sql)?;
        let mut out: Vec<ItemId> = Vec::new();
        if let Some(id) = source_id {
            let rows = stmt.query_map(params![id.as_str()], |row| row.get::<_, String>(0))?;
            for row in rows {
                out.push(ItemId(row?));
            }
        } else {
            let rows = stmt.query_map(params![], |row| row.get::<_, String>(0))?;
            for row in rows {
                out.push(ItemId(row?));
            }
        }
        Ok(out)
    }

    /// 需要（重新）刮削的条目：刮削未完成、缺封面，或没有任何元数据来源的标签。
    ///
    /// 与 [`Self::ids_pending_scrape`] 的区别：把「已标记 done 但封面 / 标签缺失」的
    /// 条目也算进来。数据源偶发失败时条目仍会被置为 done，只靠 pending 永远补不回来。
    pub fn ids_missing_metadata(
        conn: &Connection,
        source_id: Option<&SourceId>,
    ) -> Result<Vec<ItemId>> {
        let sql = match source_id {
            Some(_) => {
                "SELECT m.id FROM media_item m
                 WHERE m.source_id = ?1 AND m.missing_at IS NULL
                   AND (
                     m.poster_id IS NULL OR m.poster_id = ''
                     OR m.scrape_state IN ('pending', 'failed', 'running', 'no_code')
                     OR NOT EXISTS (
                       SELECT 1 FROM item_tag it
                       WHERE it.item_id = m.id AND it.origin = 'metadata'
                     )
                   )
                 ORDER BY m.id"
            }
            None => {
                "SELECT m.id FROM media_item m
                 WHERE m.missing_at IS NULL
                   AND (
                     m.poster_id IS NULL OR m.poster_id = ''
                     OR m.scrape_state IN ('pending', 'failed', 'running', 'no_code')
                     OR NOT EXISTS (
                       SELECT 1 FROM item_tag it
                       WHERE it.item_id = m.id AND it.origin = 'metadata'
                     )
                   )
                 ORDER BY m.id"
            }
        };
        let mut stmt = conn.prepare(sql)?;
        let mut out: Vec<ItemId> = Vec::new();
        if let Some(id) = source_id {
            let rows = stmt.query_map(params![id.as_str()], |row| row.get::<_, String>(0))?;
            for row in rows {
                out.push(ItemId(row?));
            }
        } else {
            let rows = stmt.query_map(params![], |row| row.get::<_, String>(0))?;
            for row in rows {
                out.push(ItemId(row?));
            }
        }
        Ok(out)
    }

    /// 元数据缺口：`(缺封面的条目数, 没有元数据标签的条目数)`。
    ///
    /// 供补齐结束后如实汇报「还剩多少没补上」，而不是笼统地说全部完成。
    pub fn metadata_gaps(
        conn: &Connection,
        source_id: Option<&SourceId>,
    ) -> Result<(usize, usize)> {
        let sql = match source_id {
            Some(_) => {
                "SELECT
                   COALESCE(SUM(CASE WHEN m.poster_id IS NULL OR m.poster_id = '' THEN 1 ELSE 0 END), 0),
                   COALESCE(SUM(CASE WHEN NOT EXISTS (
                     SELECT 1 FROM item_tag it WHERE it.item_id = m.id AND it.origin = 'metadata'
                   ) THEN 1 ELSE 0 END), 0)
                 FROM media_item m
                 WHERE m.source_id = ?1 AND m.missing_at IS NULL"
            }
            None => {
                "SELECT
                   COALESCE(SUM(CASE WHEN m.poster_id IS NULL OR m.poster_id = '' THEN 1 ELSE 0 END), 0),
                   COALESCE(SUM(CASE WHEN NOT EXISTS (
                     SELECT 1 FROM item_tag it WHERE it.item_id = m.id AND it.origin = 'metadata'
                   ) THEN 1 ELSE 0 END), 0)
                 FROM media_item m
                 WHERE m.missing_at IS NULL"
            }
        };
        let (covers, tags): (i64, i64) = match source_id {
            Some(id) => conn.query_row(sql, params![id.as_str()], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })?,
            None => conn.query_row(sql, params![], |row| Ok((row.get(0)?, row.get(1)?)))?,
        };
        Ok((covers as usize, tags as usize))
    }

    /// 各媒体源的元数据覆盖统计：源 id → [`SourceMetaStats`]。
    ///
    /// 一条 SQL 聚合全部源，避免界面按源逐个查询；只统计未标记缺失的条目。
    /// 「某维度有没有元数据标签」用带 `dimension_id` 的相关子查询判定，
    /// 因此新增标签维度只需在这里加一列，不涉及表结构。
    pub fn source_metadata_stats(conn: &Connection) -> Result<Vec<(String, SourceMetaStats)>> {
        let mut stmt = conn.prepare(
            "WITH tag_flags AS (
                 SELECT it.item_id,
                        MAX(CASE WHEN t.dimension_id = 'actor' THEN 1 ELSE 0 END) AS has_actor,
                        MAX(CASE WHEN t.dimension_id = 'director' THEN 1 ELSE 0 END) AS has_director,
                        MAX(CASE WHEN t.dimension_id = 'maker' THEN 1 ELSE 0 END) AS has_maker,
                        MAX(CASE WHEN t.dimension_id = 'series' THEN 1 ELSE 0 END) AS has_series,
                        MAX(CASE WHEN t.dimension_id = 'category' THEN 1 ELSE 0 END) AS has_category
                 FROM item_tag it
                 JOIN tag t ON t.id = it.tag_id
                 WHERE it.origin = 'metadata'
                 GROUP BY it.item_id
             ),
             ss_items AS (
                 SELECT DISTINCT item_id FROM item_screenshot
             ),
             cm_items AS (
                 SELECT DISTINCT item_id FROM item_comment
             )
             SELECT m.source_id,
                    COUNT(*),
                    SUM(CASE WHEN m.poster_id IS NOT NULL AND m.poster_id <> '' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN m.external_code IS NOT NULL AND m.external_code <> '' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN m.release_date IS NOT NULL AND m.release_date <> '' THEN 1 ELSE 0 END),
                    SUM(COALESCE(tf.has_actor, 0)),
                    SUM(COALESCE(tf.has_director, 0)),
                    SUM(COALESCE(tf.has_maker, 0)),
                    SUM(COALESCE(tf.has_series, 0)),
                    SUM(COALESCE(tf.has_category, 0)),
                    SUM(CASE WHEN m.trailer_file IS NOT NULL AND m.trailer_file <> '' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN ss.item_id IS NOT NULL THEN 1 ELSE 0 END),
                    SUM(CASE WHEN cm.item_id IS NOT NULL THEN 1 ELSE 0 END),
                    SUM(CASE WHEN m.duration_ms IS NOT NULL AND m.duration_ms > 0 THEN 1 ELSE 0 END),
                    SUM(CASE WHEN m.scrape_state = 'done' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN m.scrape_state = 'failed' THEN 1 ELSE 0 END),
                    SUM(CASE WHEN m.scrape_state IN ('pending', 'running') THEN 1 ELSE 0 END),
                    SUM(CASE WHEN m.scrape_state = 'no_code' THEN 1 ELSE 0 END),
                    MAX(m.scraped_at)
             FROM media_item m
             LEFT JOIN tag_flags tf ON tf.item_id = m.id
             LEFT JOIN ss_items ss ON ss.item_id = m.id
             LEFT JOIN cm_items cm ON cm.item_id = m.id
             WHERE m.missing_at IS NULL
             GROUP BY m.source_id",
        )?;
        let rows = stmt.query_map(params![], |row| {
            // 聚合列在 GROUP BY 下不会是 NULL，这里仍按 0 兜底，避免脏数据让整表读不出来
            let n = |idx: usize| {
                row.get::<_, Option<i64>>(idx)
                    .ok()
                    .flatten()
                    .unwrap_or(0)
                    .max(0) as u64
            };
            Ok((
                row.get::<_, String>(0)?,
                SourceMetaStats {
                    total: n(1),
                    poster: n(2),
                    external_code: n(3),
                    release_date: n(4),
                    actor: n(5),
                    director: n(6),
                    maker: n(7),
                    series: n(8),
                    category: n(9),
                    trailer: n(10),
                    screenshots: n(11),
                    comments: n(12),
                    duration: n(13),
                    done: n(14),
                    failed: n(15),
                    pending: n(16),
                    no_code: n(17),
                    last_scraped_at: row.get::<_, Option<i64>>(18)?,
                },
            ))
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// 已刮削完成、但库里一条短评都没有的条目。
    ///
    /// 手动「补齐元数据」时用它在登录 Cookie 可用后重试短评：自动刮削仍只看
    /// `pending / failed`，避免每次扫描都把全库重抓一遍。
    pub fn ids_done_without_comments(
        conn: &Connection,
        source_id: Option<&SourceId>,
    ) -> Result<Vec<ItemId>> {
        let sql = match source_id {
            Some(_) => {
                "SELECT id FROM media_item
                 WHERE source_id = ?1 AND missing_at IS NULL AND scrape_state = 'done'
                   AND NOT EXISTS (SELECT 1 FROM item_comment c WHERE c.item_id = media_item.id)
                 ORDER BY id"
            }
            None => {
                "SELECT id FROM media_item
                 WHERE missing_at IS NULL AND scrape_state = 'done'
                   AND NOT EXISTS (SELECT 1 FROM item_comment c WHERE c.item_id = media_item.id)
                 ORDER BY id"
            }
        };
        let mut stmt = conn.prepare(sql)?;
        let mut out: Vec<ItemId> = Vec::new();
        if let Some(id) = source_id {
            let rows = stmt.query_map(params![id.as_str()], |row| row.get::<_, String>(0))?;
            for row in rows {
                out.push(ItemId(row?));
            }
        } else {
            let rows = stmt.query_map(params![], |row| row.get::<_, String>(0))?;
            for row in rows {
                out.push(ItemId(row?));
            }
        }
        Ok(out)
    }

    /// 上一次应用异常退出时遗留的 `running` 复位为 `pending`（跨命令兜底）。
    pub fn reset_running_scrapes(conn: &Connection) -> Result<usize> {
        let n = conn.execute(
            "UPDATE media_item SET scrape_state = 'pending'
             WHERE scrape_state = 'running'",
            params![],
        )?;
        Ok(n)
    }
}

// ---------------------------------------------------------------------------
// 截图与评论（刮削产物，一对多）
// ---------------------------------------------------------------------------

/// 截图与评论仓储：**整体替换**语义——一次刮削得到的就是该条目当前的完整集合。
pub struct MetadataRepo;

impl MetadataRepo {
    pub fn replace_screenshots(
        conn: &Connection,
        item_id: &ItemId,
        shots: &[ScrapedImage],
    ) -> Result<()> {
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM item_screenshot WHERE item_id = ?1",
            params![item_id.as_str()],
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO item_screenshot (item_id, ord, file_name, source_url)
                 VALUES (?1, ?2, ?3, ?4)",
            )?;
            for (ord, shot) in shots.iter().enumerate() {
                stmt.execute(params![
                    item_id.as_str(),
                    ord as i64,
                    shot.file_name,
                    shot.source_url
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 按各自入库序号返回截图（刮削时已按展示顺序排列）。
    pub fn screenshots(conn: &Connection, item_id: &ItemId) -> Result<Vec<ScrapedImage>> {
        let mut stmt = conn.prepare(
            "SELECT file_name, source_url FROM item_screenshot
             WHERE item_id = ?1 ORDER BY ord",
        )?;
        let rows = stmt.query_map(params![item_id.as_str()], |row| {
            Ok(ScrapedImage {
                file_name: row.get(0)?,
                source_url: row.get(1)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    pub fn replace_comments(
        conn: &Connection,
        item_id: &ItemId,
        comments: &[ScrapedComment],
    ) -> Result<()> {
        let tx = conn.unchecked_transaction()?;
        tx.execute(
            "DELETE FROM item_comment WHERE item_id = ?1",
            params![item_id.as_str()],
        )?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO item_comment (item_id, ord, author, score, content, likes, posted_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            )?;
            for (ord, comment) in comments.iter().enumerate() {
                stmt.execute(params![
                    item_id.as_str(),
                    ord as i64,
                    comment.author,
                    comment.score,
                    comment.content,
                    comment.likes as i64,
                    comment.posted_at
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// 已按赞数降序落库的评论（展示序号即排序）。
    pub fn comments(conn: &Connection, item_id: &ItemId) -> Result<Vec<ScrapedComment>> {
        let mut stmt = conn.prepare(
            "SELECT author, score, content, likes, posted_at FROM item_comment
             WHERE item_id = ?1 ORDER BY ord",
        )?;
        let rows = stmt.query_map(params![item_id.as_str()], |row| {
            Ok(ScrapedComment {
                author: row.get(0)?,
                score: row.get(1)?,
                content: row.get(2)?,
                likes: row.get::<_, i64>(3)?.max(0) as u32,
                posted_at: row.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// 推荐候选：带短评的条目（按评论条数聚合计数）。
    ///
    /// 没有评论的条目无从总结看点，因此一律不进入候选池。
    pub fn commented_items(conn: &Connection) -> Result<Vec<CommentedItem>> {
        let mut stmt = conn.prepare(
            "SELECT m.id, m.title, m.external_code, m.rating,
                    CASE WHEN m.poster_id IS NULL THEN 0 ELSE 1 END,
                    COUNT(c.item_id),
                    COALESCE(m.overview, ''),
                    COALESCE((SELECT GROUP_CONCAT(t.name, '、')
                              FROM item_tag it JOIN tag t ON t.id = it.tag_id
                              WHERE it.item_id = m.id), '')
             FROM media_item m
             JOIN item_comment c ON c.item_id = m.id
             GROUP BY m.id",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(CommentedItem {
                id: ItemId(row.get(0)?),
                title: row.get(1)?,
                code: row.get(2)?,
                rating: row.get(3)?,
                has_poster: row.get::<_, i64>(4)? != 0,
                comment_count: row.get(5)?,
                overview: row.get(6)?,
                tags: row.get(7)?,
            })
        })?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row?);
        }
        Ok(out)
    }

    /// 全部已缓存的核心看点（`item_id` → 看点）。
    pub fn cached_highlights(conn: &Connection) -> Result<HashMap<String, CachedHighlight>> {
        let mut stmt = conn.prepare(
            "SELECT item_id, highlight, comment_count, source, extra_count FROM item_highlight",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                CachedHighlight {
                    text: row.get(1)?,
                    comment_count: row.get(2)?,
                    source: row.get(3)?,
                    extra_count: row.get(4)?,
                },
            ))
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let (id, highlight) = row?;
            out.insert(id, highlight);
        }
        Ok(out)
    }

    /// 写入（或覆盖）一条核心看点缓存。
    ///
    /// `extra_count` 是除短评外参与总结的资料条数（简介 / 标签 / 联网结果），
    /// 只用于界面标注来源，不参与过期判定。
    pub fn save_highlight(
        conn: &Connection,
        item_id: &ItemId,
        text: &str,
        comment_count: i64,
        extra_count: i64,
        source: &str,
        model: Option<&str>,
    ) -> Result<()> {
        conn.execute(
            "INSERT INTO item_highlight (
                 item_id, highlight, comment_count, extra_count, source, model, created_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(item_id) DO UPDATE SET
                 highlight = excluded.highlight,
                 comment_count = excluded.comment_count,
                 extra_count = excluded.extra_count,
                 source = excluded.source,
                 model = excluded.model,
                 created_at = excluded.created_at",
            params![
                item_id.as_str(),
                text,
                comment_count,
                extra_count,
                source,
                model,
                now_ms()
            ],
        )?;
        Ok(())
    }
}

/// 一条可用于推荐的候选影片（带短评的条目）。
#[derive(Debug, Clone)]
pub struct CommentedItem {
    pub id: ItemId,
    pub title: String,
    pub code: Option<String>,
    pub rating: Option<f32>,
    pub has_poster: bool,
    pub comment_count: i64,
    /// 数据源写入的剧情简介，总结看点时作为评论之外的资料。
    pub overview: String,
    /// 已抓取的标签（类别 / 系列 / 片商 / 导演 / 演员），顿号分隔。
    pub tags: String,
}

/// 已缓存的核心看点。
#[derive(Debug, Clone)]
pub struct CachedHighlight {
    pub text: String,
    pub comment_count: i64,
    /// `llm`（大模型总结）或 `local`（本地兜底提炼）。
    pub source: String,
    /// 生成时参与总结的额外资料条数（简介 / 标签 / 联网结果）。
    pub extra_count: i64,
}

/// 读列顺序必须与 [`ITEM_COLUMNS`] 一致。
const ITEM_COLUMNS: &str = "id, source_id, stable_key, rel_path, url, title, year, duration_ms, \
                            rating, overview, poster_id, size_bytes, mtime, identify_state, \
                            meta_state, field_locks, created_at, external_code, title_origin, \
                            release_date, detail_url, trailer_file, trailer_url, \
                            trailer_fetched_at, scraped_at, scrape_state, scrape_error";

fn read_item(row: &Row<'_>) -> rusqlite::Result<MediaItem> {
    let identify: String = row.get(13)?;
    let meta: String = row.get(14)?;
    let scrape: String = row.get(25)?;
    Ok(MediaItem {
        id: ItemId(row.get(0)?),
        source_id: SourceId(row.get(1)?),
        stable_key: row.get(2)?,
        rel_path: row.get(3)?,
        url: row.get(4)?,
        title: row.get(5)?,
        year: row.get(6)?,
        duration_ms: row.get(7)?,
        rating: row.get::<_, Option<f64>>(8)?.map(|v| v as f32),
        overview: row.get(9)?,
        poster_id: row.get(10)?,
        size_bytes: row.get::<_, Option<i64>>(11)?.map(|v| v as u64),
        mtime: row.get(12)?,
        identify_state: identify_from_str(&identify),
        meta_state: meta_from_str(&meta),
        field_locks: row.get(15)?,
        created_at: row.get(16)?,
        external_code: row.get(17)?,
        title_origin: row.get(18)?,
        release_date: row.get(19)?,
        detail_url: row.get(20)?,
        trailer_file: row.get(21)?,
        trailer_url: row.get(22)?,
        trailer_fetched_at: row.get(23)?,
        scraped_at: row.get(24)?,
        scrape_state: scrape_from_str(&scrape),
        scrape_error: row.get(26)?,
    })
}

// ---------------------------------------------------------------------------
// playback_state
// ---------------------------------------------------------------------------

/// 观看进度仓储。
///
/// 进度按**条目**维度保存，与屏位无关 —— 多屏不新增表（架构文档 §8）。
/// 是否**值得**写入由 L2 [`cinema_domain::rules::ResumePolicy`] 决定，仓储只负责落库。
pub struct PlaybackRepo;

impl PlaybackRepo {
    pub fn put(conn: &Connection, item_id: &ItemId, progress: Progress) -> Result<()> {
        conn.execute(
            "INSERT INTO playback_state (item_id, position_ms, duration_ms, watched, updated_at)
             VALUES (?1, ?2, ?3, 0, ?4)
             ON CONFLICT(item_id) DO UPDATE SET
                 position_ms = excluded.position_ms,
                 duration_ms = COALESCE(excluded.duration_ms, playback_state.duration_ms),
                 updated_at = excluded.updated_at",
            params![
                item_id.as_str(),
                progress.position_ms,
                progress.duration_ms,
                now_ms()
            ],
        )?;
        Ok(())
    }

    pub fn get(conn: &Connection, item_id: &ItemId) -> Result<Option<Progress>> {
        let found = conn
            .query_row(
                "SELECT position_ms, duration_ms FROM playback_state WHERE item_id = ?1",
                params![item_id.as_str()],
                |row| {
                    Ok(Progress {
                        position_ms: row.get(0)?,
                        duration_ms: row.get(1)?,
                    })
                },
            )
            .optional()?;
        Ok(found)
    }

    /// 按主键批量点查给定条目集合的观看进度快照，供分页视图按页精准回表。
    pub fn progress_for_ids(
        conn: &Connection,
        ids: &[&str],
    ) -> Result<HashMap<String, PlaybackSnapshot>> {
        let mut out = HashMap::with_capacity(ids.len());
        if ids.is_empty() {
            return Ok(out);
        }
        let mut stmt = conn.prepare_cached(
            "SELECT position_ms, duration_ms, watched, updated_at FROM playback_state WHERE item_id = ?1",
        )?;
        for id in ids {
            if let Some(snap) = stmt
                .query_row(params![id], |row| {
                    let watched: i64 = row.get(2)?;
                    Ok(PlaybackSnapshot {
                        position_ms: row.get(0)?,
                        duration_ms: row.get(1)?,
                        watched: watched != 0,
                        updated_at: row.get(3)?,
                    })
                })
                .optional()?
            {
                out.insert((*id).to_owned(), snap);
            }
        }
        Ok(out)
    }

    pub fn set_watched(conn: &Connection, item_id: &ItemId, watched: bool) -> Result<()> {
        conn.execute(
            "UPDATE playback_state SET watched = ?2, updated_at = ?3 WHERE item_id = ?1",
            params![item_id.as_str(), i64::from(watched), now_ms()],
        )?;
        Ok(())
    }

    pub fn is_watched(conn: &Connection, item_id: &ItemId) -> Result<bool> {
        let value: Option<i64> = conn
            .query_row(
                "SELECT watched FROM playback_state WHERE item_id = ?1",
                params![item_id.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value.unwrap_or(0) != 0)
    }

    /// 最近一次进度更新时间；从未播放返回 `None`（「最近观看」排序使用）。
    pub fn last_updated_at(conn: &Connection, item_id: &ItemId) -> Result<Option<i64>> {
        let value: Option<Option<i64>> = conn
            .query_row(
                "SELECT updated_at FROM playback_state WHERE item_id = ?1",
                params![item_id.as_str()],
                |row| row.get(0),
            )
            .optional()?;
        Ok(value.flatten())
    }

    /// 清除进度（用户选「从头播放」或手动拖到片尾时覆盖既有进度）。
    pub fn clear(conn: &Connection, item_id: &ItemId) -> Result<()> {
        conn.execute(
            "DELETE FROM playback_state WHERE item_id = ?1",
            params![item_id.as_str()],
        )?;
        Ok(())
    }

    /// 一次性读取全库播放进度快照（`item_id -> PlaybackSnapshot`），彻底消除检索列表 N+1 查询。
    pub fn list_all(conn: &Connection) -> Result<HashMap<String, PlaybackSnapshot>> {
        let mut stmt = conn.prepare(
            "SELECT item_id, position_ms, duration_ms, watched, updated_at FROM playback_state",
        )?;
        let rows = stmt.query_map([], |row| {
            let item_id: String = row.get(0)?;
            let position_ms: i64 = row.get(1)?;
            let duration_ms: Option<i64> = row.get(2)?;
            let watched: i64 = row.get(3)?;
            let updated_at: Option<i64> = row.get(4)?;
            Ok((
                item_id,
                PlaybackSnapshot {
                    position_ms,
                    duration_ms,
                    watched: watched != 0,
                    updated_at,
                },
            ))
        })?;
        let mut map = HashMap::new();
        for row in rows {
            let (id, snap) = row?;
            map.insert(id, snap);
        }
        Ok(map)
    }
}

/// 批量进度查询的单条快照（与 `playback_state` 一一对应）。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PlaybackSnapshot {
    pub position_ms: i64,
    pub duration_ms: Option<i64>,
    pub watched: bool,
    pub updated_at: Option<i64>,
}

// ---------------------------------------------------------------------------
// item_bookmark（精彩时间点书签 · Step 4）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ItemBookmark {
    pub id: String,
    pub item_id: String,
    pub position_ms: i64,
    pub label: String,
    pub created_at: i64,
}

pub struct BookmarkRepo;

impl BookmarkRepo {
    pub fn add(
        conn: &Connection,
        item_id: &ItemId,
        position_ms: i64,
        label: &str,
    ) -> Result<ItemBookmark> {
        let now = now_ms();
        let id = format!("bm-{}-{now}", position_ms.max(0));
        let clean_label = if label.trim().is_empty() {
            "精彩时刻".to_owned()
        } else {
            label.trim().to_owned()
        };
        conn.execute(
            "INSERT INTO item_bookmark (id, item_id, position_ms, label, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, item_id.as_str(), position_ms.max(0), clean_label, now],
        )?;
        Ok(ItemBookmark {
            id,
            item_id: item_id.as_str().to_owned(),
            position_ms: position_ms.max(0),
            label: clean_label,
            created_at: now,
        })
    }

    pub fn list(conn: &Connection, item_id: &ItemId) -> Result<Vec<ItemBookmark>> {
        let mut stmt = conn.prepare(
            "SELECT id, item_id, position_ms, label, created_at
             FROM item_bookmark
             WHERE item_id = ?1
             ORDER BY position_ms ASC",
        )?;
        let rows = stmt.query_map(params![item_id.as_str()], |row| {
            Ok(ItemBookmark {
                id: row.get(0)?,
                item_id: row.get(1)?,
                position_ms: row.get(2)?,
                label: row.get(3)?,
                created_at: row.get(4)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn delete(conn: &Connection, id: &str) -> Result<usize> {
        let n = conn.execute("DELETE FROM item_bookmark WHERE id = ?1", params![id])?;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cinema_domain::model::MediaSource;

    fn db() -> crate::db::Database {
        let db = crate::db::Database::open_in_memory().expect("打开内存库");
        db.migrate().expect("迁移应成功");
        db
    }

    fn sample_source() -> MediaSource {
        MediaSource {
            id: SourceId::from("src-1"),
            kind: SourceKind::LocalFolder,
            name: "本地目录".into(),
            location: "D:/media".into(),
            exclude_rules: None,
            state: SourceState::Idle,
            last_scan_at: None,
        }
    }

    fn sample_item(key: &str, title: &str) -> MediaItem {
        let mut item = MediaItem::pending_fill("it-1", "src-1", title);
        item.stable_key = key.into();
        item.rel_path = Some("a/b.mp4".into());
        item
    }

    #[test]
    fn source_roundtrip() {
        let db = db();
        MediaSourceRepo::upsert(db.conn(), &sample_source()).expect("写入源");

        let loaded = MediaSourceRepo::get(db.conn(), &SourceId::from("src-1"))
            .expect("读取源")
            .expect("源应存在");
        assert_eq!(loaded.kind, SourceKind::LocalFolder);
        assert_eq!(loaded.location, "D:/media");

        MediaSourceRepo::set_scan_result(db.conn(), &SourceId::from("src-1"), SourceState::ScanFailed, 123)
            .expect("记录扫描结果");
        assert_eq!(
            MediaSourceRepo::get(db.conn(), &SourceId::from("src-1"))
                .unwrap()
                .unwrap()
                .state,
            SourceState::ScanFailed
        );
    }

    #[test]
    fn item_upsert_is_idempotent_by_stable_key() {
        let db = db();
        MediaSourceRepo::upsert(db.conn(), &sample_source()).expect("写入源");

        let first = MediaItemRepo::upsert(db.conn(), &sample_item("src-1|a/b.mp4", "第一部"))
            .expect("首次入库");

        // 同一物理文件再次扫描：必须合并为同一条，不新增行
        let mut again = sample_item("src-1|a/b.mp4", "被改写的标题");
        again.rel_path = Some("a/c.mp4".into()); // 目录改名
        let second = MediaItemRepo::upsert(db.conn(), &again).expect("重复入库");

        assert_eq!(first, second, "同一稳定键必须复用同一 id");
        assert_eq!(MediaItemRepo::count(db.conn()).expect("统计"), 1, "不得产生重复条目");

        let stored = MediaItemRepo::get(db.conn(), &first).unwrap().unwrap();
        assert_eq!(stored.title, "第一部", "重复扫描不得覆盖既有标题");
        assert_eq!(stored.rel_path.as_deref(), Some("a/c.mp4"), "路径应跟随文件更新");
    }

    /// 刷新在线源会再次 UPSERT 同一稳定键。进度和「已下载」标签必须留在原条目上。
    #[test]
    fn rescan_keeps_progress_and_named_tag() {
        use cinema_domain::ports::tag_dimension::TagDimensionDef;
        use cinema_domain::tagging::{DIM_DOWNLOAD, DOWNLOAD_DONE};

        use crate::tag_repo::{DimensionRepo, ItemTagRepo, TagOrigin, TagRepo};

        let db = db();
        MediaSourceRepo::upsert(db.conn(), &sample_source()).expect("写入源");
        DimensionRepo::seed(db.conn(), &TagDimensionDef::builtin_defaults()).expect("播种维度");
        let id = MediaItemRepo::upsert(db.conn(), &sample_item("src-1|https://ex/a", "第一部"))
            .expect("首次入库");
        PlaybackRepo::put(
            db.conn(),
            &id,
            Progress {
                position_ms: 12_000,
                duration_ms: Some(90_000),
            },
        )
        .expect("写入进度");
        let tag_id = TagRepo::ensure(db.conn(), DIM_DOWNLOAD, DOWNLOAD_DONE, &[]).expect("建标签");
        ItemTagRepo::set(db.conn(), &id, &tag_id, TagOrigin::Derived, false).expect("标已下载");

        let again = MediaItemRepo::upsert(db.conn(), &sample_item("src-1|https://ex/a", "刷新后的标题"))
            .expect("刷新合并");
        assert_eq!(again, id, "刷新必须复用原条目");
        let progress = PlaybackRepo::get(db.conn(), &id).expect("读进度").expect("进度还在");
        assert_eq!(progress.position_ms, 12_000);
        let tagged = ItemTagRepo::item_ids_named(db.conn(), DIM_DOWNLOAD, DOWNLOAD_DONE).expect("读标签");
        assert_eq!(tagged, vec![id.as_str().to_string()]);
        let counts =
            ItemTagRepo::counts_named_by_source(db.conn(), DIM_DOWNLOAD, DOWNLOAD_DONE).expect("计数");
        assert_eq!(counts, vec![("src-1".to_string(), 1)]);
    }

    #[test]
    fn missing_flag_roundtrip() {
        let db = db();
        MediaSourceRepo::upsert(db.conn(), &sample_source()).unwrap();
        let id = MediaItemRepo::upsert(db.conn(), &sample_item("k1", "t")).unwrap();

        assert!(!MediaItemRepo::is_missing(db.conn(), &id).unwrap());
        MediaItemRepo::set_missing(db.conn(), &id, true).unwrap();
        assert!(MediaItemRepo::is_missing(db.conn(), &id).unwrap());
        assert_eq!(MediaItemRepo::missing_ids(db.conn()).unwrap(), vec![id.clone()]);
        // 重新扫描到该文件时应清除缺失标记
        MediaItemRepo::upsert(db.conn(), &sample_item("k1", "t")).unwrap();
        assert!(!MediaItemRepo::is_missing(db.conn(), &id).unwrap());
        assert!(MediaItemRepo::missing_ids(db.conn()).unwrap().is_empty());
    }

    #[test]
    fn progress_roundtrip_and_clear() {
        let db = db();
        MediaSourceRepo::upsert(db.conn(), &sample_source()).unwrap();
        let id = MediaItemRepo::upsert(db.conn(), &sample_item("k1", "t")).unwrap();

        assert!(PlaybackRepo::get(db.conn(), &id).unwrap().is_none());

        PlaybackRepo::put(
            db.conn(),
            &id,
            Progress {
                position_ms: 360_000,
                duration_ms: Some(600_000),
            },
        )
        .unwrap();
        let stored = PlaybackRepo::get(db.conn(), &id).unwrap().unwrap();
        assert_eq!(stored.position_ms, 360_000);
        assert_eq!(stored.duration_ms, Some(600_000));

        // 续播规则可直接作用于仓储读出的进度
        assert!(
            cinema_domain::rules::ResumePolicy::resume_offer(
                PlaybackRepo::get(db.conn(), &id).unwrap(),
                None
            )
            .is_some(),
            "360s/600s 应给出续播提示"
        );

        PlaybackRepo::clear(db.conn(), &id).unwrap();
        assert!(PlaybackRepo::get(db.conn(), &id).unwrap().is_none());
    }

    #[test]
    fn duration_backfill_keeps_duration_when_put_without_it() {
        let db = db();
        MediaSourceRepo::upsert(db.conn(), &sample_source()).unwrap();
        let id = MediaItemRepo::upsert(db.conn(), &sample_item("k1", "t")).unwrap();

        PlaybackRepo::put(
            db.conn(),
            &id,
            Progress {
                position_ms: 60_000,
                duration_ms: Some(600_000),
            },
        )
        .unwrap();
        // 后续心跳只带位置，不带时长：不得把已有时长覆盖为空
        PlaybackRepo::put(
            db.conn(),
            &id,
            Progress {
                position_ms: 90_000,
                duration_ms: None,
            },
        )
        .unwrap();
        let stored = PlaybackRepo::get(db.conn(), &id).unwrap().unwrap();
        assert_eq!(stored.duration_ms, Some(600_000), "时长应保留");
        assert_eq!(stored.position_ms, 90_000);
    }

    #[test]
    fn source_metadata_stats_counts_fields() {
        let db = db();
        MediaSourceRepo::upsert(db.conn(), &sample_source()).unwrap();

        // 两部条目：A 已补齐，B 仍是待抓取
        let mut first = sample_item("k1", "已补齐");
        first.id = ItemId("it-a".into());
        let mut second = sample_item("k2", "待补齐");
        second.id = ItemId("it-b".into());
        let a = MediaItemRepo::upsert(db.conn(), &first).unwrap();
        let _b = MediaItemRepo::upsert(db.conn(), &second).unwrap();

        db.conn()
            .execute(
                "UPDATE media_item
                 SET poster_id = 'p1', external_code = 'SSIS-001', release_date = '2024-01-01',
                     duration_ms = 1000, trailer_file = 't.mp4', scrape_state = 'done',
                     scraped_at = 111
                 WHERE id = ?1",
                params![a.as_str()],
            )
            .unwrap();
        db.conn()
            .execute(
                "INSERT INTO tag_dimension (id, label, selector, source_kind, order_idx, editable, lockable)
                 VALUES ('actor', '演员', 'multi', 'metadata', 0, 1, 1)",
                [],
            )
            .unwrap();
        db.conn()
            .execute("INSERT INTO tag (id, dimension_id, name) VALUES ('tg1', 'actor', '某演员')", [])
            .unwrap();
        db.conn()
            .execute(
                "INSERT INTO item_tag (item_id, tag_id, origin, locked) VALUES (?1, 'tg1', 'metadata', 0)",
                params![a.as_str()],
            )
            .unwrap();
        db.conn()
            .execute(
                "INSERT INTO item_screenshot (item_id, ord, file_name) VALUES (?1, 1, 's1.jpg')",
                params![a.as_str()],
            )
            .unwrap();
        db.conn()
            .execute(
                "INSERT INTO item_comment (item_id, ord, content) VALUES (?1, 1, '不错')",
                params![a.as_str()],
            )
            .unwrap();

        let rows = MediaItemRepo::source_metadata_stats(db.conn()).unwrap();
        assert_eq!(rows.len(), 1, "两个条目属于同一个源");
        let (source_id, stats) = &rows[0];
        assert_eq!(source_id, "src-1");
        assert_eq!(stats.total, 2);
        assert_eq!(stats.poster, 1);
        assert_eq!(stats.external_code, 1);
        assert_eq!(stats.release_date, 1);
        assert_eq!(stats.actor, 1);
        assert_eq!(stats.trailer, 1);
        assert_eq!(stats.screenshots, 1);
        assert_eq!(stats.comments, 1);
        assert_eq!(stats.duration, 1);
        assert_eq!(stats.done, 1);
        assert_eq!(stats.pending, 1);
        assert_eq!(stats.last_scraped_at, Some(111));
    }
}


// ---------------------------------------------------------------------------
// subscription（追更订阅 · Step 5）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Subscription {
    pub id: String,
    /// `actor` | `series` | `keyword` | `plugin`
    pub kind: String,
    pub name: String,
    pub query: String,
    pub plugin_id: Option<String>,
    pub last_checked_at: Option<i64>,
    pub last_count: i64,
    pub created_at: i64,
}

pub struct SubscriptionRepo;

impl SubscriptionRepo {
    pub fn add(
        conn: &Connection,
        kind: &str,
        name: &str,
        query: &str,
        plugin_id: Option<&str>,
    ) -> Result<Subscription> {
        let now = now_ms();
        let id = format!("sub-{now}");
        conn.execute(
            "INSERT INTO subscription (id, kind, name, query, plugin_id, last_checked_at, last_count, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, NULL, 0, ?6)",
            params![id, kind.trim(), name.trim(), query.trim(), plugin_id, now],
        )?;
        Ok(Subscription {
            id,
            kind: kind.trim().to_owned(),
            name: name.trim().to_owned(),
            query: query.trim().to_owned(),
            plugin_id: plugin_id.map(str::to_owned),
            last_checked_at: None,
            last_count: 0,
            created_at: now,
        })
    }

    pub fn list(conn: &Connection) -> Result<Vec<Subscription>> {
        let mut stmt = conn.prepare(
            "SELECT id, kind, name, query, plugin_id, last_checked_at, last_count, created_at
             FROM subscription ORDER BY created_at DESC",
        )?;
        let rows = stmt.query_map([], |row| {
            Ok(Subscription {
                id: row.get(0)?,
                kind: row.get(1)?,
                name: row.get(2)?,
                query: row.get(3)?,
                plugin_id: row.get(4)?,
                last_checked_at: row.get(5)?,
                last_count: row.get(6)?,
                created_at: row.get(7)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn update_check(conn: &Connection, id: &str, count: i64) -> Result<()> {
        conn.execute(
            "UPDATE subscription SET last_checked_at = ?2, last_count = ?3 WHERE id = ?1",
            params![id, now_ms(), count],
        )?;
        Ok(())
    }

    pub fn delete(conn: &Connection, id: &str) -> Result<usize> {
        let n = conn.execute("DELETE FROM subscription WHERE id = ?1", params![id])?;
        Ok(n)
    }
}

// ---------------------------------------------------------------------------
// item_embedding & item_energy_curve（多模态 AI 向量 + 高能曲线 · Step 6 v1.0.0）
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct EmbeddingRow {
    pub item_id: String,
    pub kind: String,
    pub dim: usize,
    pub vector: Vec<f32>,
    pub model: String,
    pub updated_at: i64,
}

fn encode_f32_le(v: &[f32]) -> Vec<u8> {
    let mut out = Vec::with_capacity(v.len() * 4);
    for &x in v {
        out.extend_from_slice(&x.to_le_bytes());
    }
    out
}

fn decode_f32_le(bytes: &[u8]) -> Vec<f32> {
    bytes
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect()
}

pub struct EmbeddingRepo;

impl EmbeddingRepo {
    pub fn upsert(
        conn: &Connection,
        item_id: &str,
        kind: &str,
        vector: &[f32],
        model: &str,
    ) -> Result<()> {
        let blob = encode_f32_le(vector);
        conn.execute(
            "INSERT INTO item_embedding (item_id, kind, dim, vector, model, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(item_id, kind) DO UPDATE SET
               dim = excluded.dim,
               vector = excluded.vector,
               model = excluded.model,
               updated_at = excluded.updated_at",
            params![item_id, kind, vector.len() as i64, blob, model, now_ms()],
        )?;
        Ok(())
    }

    pub fn get(conn: &Connection, item_id: &str, kind: &str) -> Result<Option<EmbeddingRow>> {
        let row = conn
            .query_row(
                "SELECT item_id, kind, dim, vector, model, updated_at
                 FROM item_embedding WHERE item_id = ?1 AND kind = ?2",
                params![item_id, kind],
                |r| {
                    let blob: Vec<u8> = r.get(3)?;
                    Ok(EmbeddingRow {
                        item_id: r.get(0)?,
                        kind: r.get(1)?,
                        dim: r.get::<_, i64>(2)?.max(0) as usize,
                        vector: decode_f32_le(&blob),
                        model: r.get(4)?,
                        updated_at: r.get(5)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn list_by_kind(conn: &Connection, kind: &str) -> Result<Vec<EmbeddingRow>> {
        let mut stmt = conn.prepare(
            "SELECT item_id, kind, dim, vector, model, updated_at
             FROM item_embedding WHERE kind = ?1",
        )?;
        let rows = stmt.query_map(params![kind], |r| {
            let blob: Vec<u8> = r.get(3)?;
            Ok(EmbeddingRow {
                item_id: r.get(0)?,
                kind: r.get(1)?,
                dim: r.get::<_, i64>(2)?.max(0) as usize,
                vector: decode_f32_le(&blob),
                model: r.get(4)?,
                updated_at: r.get(5)?,
            })
        })?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        Ok(out)
    }

    pub fn count_by_kind(conn: &Connection, kind: &str) -> Result<usize> {
        let n: i64 = conn.query_row(
            "SELECT count(*) FROM item_embedding WHERE kind = ?1",
            params![kind],
            |r| r.get(0),
        )?;
        Ok(n.max(0) as usize)
    }
}

#[derive(Debug, Clone)]
pub struct EnergyCurveRow {
    pub item_id: String,
    pub buckets: Vec<f32>,
    pub peak_ms: i64,
    pub peak_score: f32,
    pub duration_ms: i64,
    pub source: String,
    pub updated_at: i64,
}

pub struct EnergyCurveRepo;

impl EnergyCurveRepo {
    pub fn upsert(conn: &Connection, row: &EnergyCurveRow) -> Result<()> {
        let json = serde_json::to_string(&row.buckets).unwrap_or_else(|_| "[]".into());
        conn.execute(
            "INSERT INTO item_energy_curve (item_id, buckets_json, peak_ms, peak_score, duration_ms, source, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(item_id) DO UPDATE SET
               buckets_json = excluded.buckets_json,
               peak_ms = excluded.peak_ms,
               peak_score = excluded.peak_score,
               duration_ms = excluded.duration_ms,
               source = excluded.source,
               updated_at = excluded.updated_at",
            params![
                row.item_id,
                json,
                row.peak_ms,
                row.peak_score as f64,
                row.duration_ms,
                row.source,
                now_ms(),
            ],
        )?;
        Ok(())
    }

    pub fn get(conn: &Connection, item_id: &str) -> Result<Option<EnergyCurveRow>> {
        let row = conn
            .query_row(
                "SELECT item_id, buckets_json, peak_ms, peak_score, duration_ms, source, updated_at
                 FROM item_energy_curve WHERE item_id = ?1",
                params![item_id],
                |r| {
                    let json: String = r.get(1)?;
                    let buckets: Vec<f32> = serde_json::from_str(&json).unwrap_or_default();
                    Ok(EnergyCurveRow {
                        item_id: r.get(0)?,
                        buckets,
                        peak_ms: r.get(2)?,
                        peak_score: r.get::<_, f64>(3)? as f32,
                        duration_ms: r.get(4)?,
                        source: r.get(5)?,
                        updated_at: r.get(6)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn count(conn: &Connection) -> Result<usize> {
        let n: i64 = conn.query_row("SELECT count(*) FROM item_energy_curve", [], |r| r.get(0))?;
        Ok(n.max(0) as usize)
    }
}
