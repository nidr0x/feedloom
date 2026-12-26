ALTER TABLE entries ADD COLUMN media_url TEXT;
ALTER TABLE entries ADD COLUMN media_type TEXT;

ALTER TABLE saved_articles ADD COLUMN media_url TEXT;
ALTER TABLE saved_articles ADD COLUMN media_type TEXT;

CREATE TABLE subscription_folders (
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    feed_id TEXT NOT NULL REFERENCES feeds(id) ON DELETE CASCADE,
    folder TEXT NOT NULL,
    created_at BIGINT NOT NULL,
    PRIMARY KEY (user_id, feed_id, folder)
);

CREATE INDEX subscription_folders_by_user_folder ON subscription_folders(user_id, folder);

INSERT INTO subscription_folders (user_id, feed_id, folder, created_at)
SELECT user_id, feed_id, folder, created_at
FROM subscriptions
ON CONFLICT (user_id, feed_id, folder) DO NOTHING;
