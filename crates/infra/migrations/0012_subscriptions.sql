-- 演员 / 系列 / 关键词 / 插件追更订阅表（Step 5）
CREATE TABLE IF NOT EXISTS subscription (
    id TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    name TEXT NOT NULL,
    query TEXT NOT NULL,
    plugin_id TEXT,
    last_checked_at INTEGER,
    last_count INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_subscription_kind ON subscription (kind);
