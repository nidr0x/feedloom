CREATE TABLE feed_view_preferences (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    feed_id TEXT NOT NULL REFERENCES feeds(id) ON DELETE CASCADE,
    layout_mode TEXT NOT NULL CHECK (layout_mode IN ('compact', 'magazine', 'cards')),
    layout_density TEXT NOT NULL CHECK (layout_density IN ('compact', 'comfortable')),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, feed_id)
);
