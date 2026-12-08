-- 精彩时间点书签（Step 4）：按影片维度保存，进度条上直接可视化打点并支持一键跳转。
CREATE TABLE IF NOT EXISTS item_bookmark (
    id TEXT PRIMARY KEY,
    item_id TEXT NOT NULL,
    position_ms INTEGER NOT NULL,
    label TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_item_bookmark_item_pos ON item_bookmark (item_id, position_ms);
