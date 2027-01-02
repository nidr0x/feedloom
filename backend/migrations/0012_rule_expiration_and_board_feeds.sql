ALTER TABLE filter_rules ADD COLUMN expires_at INTEGER;
ALTER TABLE boards ADD COLUMN feed_token TEXT;
CREATE UNIQUE INDEX boards_by_feed_token ON boards(feed_token) WHERE feed_token IS NOT NULL;
