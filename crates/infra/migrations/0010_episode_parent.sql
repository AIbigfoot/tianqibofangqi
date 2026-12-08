-- 一部剧在片库里只占一条。各集挂在 parent_id 上，海报墙和检索不列出它们，
-- 但播放进度仍按集的条目 id 保存。
ALTER TABLE media_item ADD COLUMN parent_id TEXT;
CREATE INDEX idx_media_item_parent ON media_item (parent_id);
