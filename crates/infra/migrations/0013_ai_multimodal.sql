-- Step 6 (v1.0.0): 多模态向量索引（语义相似 + 视觉以图搜片）与时间轴高能曲线缓存

CREATE TABLE IF NOT EXISTS item_embedding (
    item_id     TEXT NOT NULL,
    kind        TEXT NOT NULL, -- 'text' | 'visual'
    dim         INTEGER NOT NULL,
    vector      BLOB NOT NULL, -- 小端 f32 数组（已 L2 归一化）
    model       TEXT NOT NULL,
    updated_at  INTEGER NOT NULL,
    PRIMARY KEY (item_id, kind)
);

CREATE INDEX IF NOT EXISTS idx_item_embedding_kind ON item_embedding(kind);

CREATE TABLE IF NOT EXISTS item_energy_curve (
    item_id      TEXT PRIMARY KEY,
    buckets_json TEXT NOT NULL, -- 长度 48 的归一化浮点数组 [0.0..1.0]
    peak_ms      INTEGER NOT NULL,
    peak_score   REAL NOT NULL,
    duration_ms  INTEGER NOT NULL,
    source       TEXT NOT NULL, -- 'sprite' | 'shots' | 'hybrid'
    updated_at   INTEGER NOT NULL
);
