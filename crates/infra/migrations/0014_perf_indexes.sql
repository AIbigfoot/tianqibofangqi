-- 0014: 万级片库核心查询与标签关联性能索引（Wave A 审计优化）

-- item_tag 反向索引：加速按标签维度统计、已下载过滤与删除标签值
CREATE INDEX IF NOT EXISTS idx_item_tag_tag_id
    ON item_tag (tag_id, item_id);

-- item_tag 按来源类型索引：加速 metadata / derived 替换与统计聚合
CREATE INDEX IF NOT EXISTS idx_item_tag_item_origin
    ON item_tag (item_id, origin);

-- tag 同维度名称精确查找索引：消除 TagRepo::ensure 的 O(T) 全维度线性扫描
CREATE INDEX IF NOT EXISTS idx_tag_dim_name
    ON tag (dimension_id, name);

-- media_item 按源 + 顶层条目 + 更新时间复合索引：加速切源与排序分页
CREATE INDEX IF NOT EXISTS idx_media_item_source_parent_upd
    ON media_item (source_id, parent_id, updated_at DESC);

-- media_item URL 查找索引：加速在线源去重与回查
CREATE INDEX IF NOT EXISTS idx_media_item_url
    ON media_item (url);

-- media_item 刮削队列与缺失过滤索引：加速补齐元数据与后台回填
CREATE INDEX IF NOT EXISTS idx_media_item_scrape_missing
    ON media_item (scrape_state, missing_at);
