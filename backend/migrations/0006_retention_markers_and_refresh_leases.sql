CREATE TABLE retention_read_markers (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    feed_url TEXT NOT NULL,
    guid TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, feed_url, guid)
);

CREATE INDEX retention_read_markers_by_feed
    ON retention_read_markers(feed_url, guid);

ALTER TABLE feeds ADD COLUMN refresh_lease_token TEXT;
ALTER TABLE feeds ADD COLUMN refresh_lease_until INTEGER;
