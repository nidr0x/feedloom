ALTER TABLE user_preferences
    ADD COLUMN keyboard_shortcuts_enabled INTEGER NOT NULL DEFAULT 1
    CHECK (keyboard_shortcuts_enabled IN (0, 1));

CREATE TABLE saved_articles (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    entry_id TEXT NOT NULL,
    feed_id TEXT NOT NULL,
    feed_url TEXT NOT NULL,
    feed_title TEXT NOT NULL,
    folder TEXT NOT NULL DEFAULT 'Inbox',
    guid TEXT NOT NULL,
    url TEXT,
    title TEXT NOT NULL,
    author TEXT,
    summary TEXT,
    content_html TEXT,
    full_text_html TEXT,
    published_at TEXT,
    is_read INTEGER NOT NULL DEFAULT 0 CHECK (is_read IN (0, 1)),
    saved_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, entry_id),
    UNIQUE (user_id, feed_url, guid)
);

CREATE INDEX saved_articles_by_account_date
    ON saved_articles(user_id, published_at DESC, saved_at DESC);

INSERT INTO saved_articles (
    user_id, entry_id, feed_id, feed_url, feed_title, folder, guid, url,
    title, author, summary, content_html, full_text_html, published_at,
    is_read, saved_at
)
SELECT es.user_id, e.id, e.feed_id, f.url, f.title, s.folder, e.guid, e.url,
       e.title, e.author, e.summary, e.content_html, ax.content_html, e.published_at,
       es.is_read, es.updated_at
FROM entry_states es
JOIN entries e ON e.id = es.entry_id
JOIN feeds f ON f.id = e.feed_id
JOIN subscriptions s ON s.user_id = es.user_id AND s.feed_id = e.feed_id
LEFT JOIN article_extractions ax ON ax.entry_id = e.id
WHERE es.is_saved = 1;
