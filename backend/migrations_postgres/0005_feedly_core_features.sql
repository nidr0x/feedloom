CREATE TABLE boards (
    id TEXT PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    created_at BIGINT NOT NULL,
    UNIQUE (user_id, name)
);

CREATE TABLE board_entries (
    board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    entry_id TEXT NOT NULL,
    note TEXT,
    highlights_json TEXT,
    added_at BIGINT NOT NULL,
    PRIMARY KEY (board_id, entry_id)
);

CREATE INDEX board_entries_by_user ON board_entries(user_id, added_at DESC);

CREATE TABLE filter_rules (
    id TEXT PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    scope_type TEXT NOT NULL DEFAULT 'global' CHECK (scope_type IN ('global', 'folder', 'feed')),
    scope_value TEXT,
    match_field TEXT NOT NULL DEFAULT 'title' CHECK (match_field IN ('title', 'author', 'domain', 'any')),
    pattern TEXT NOT NULL,
    action TEXT NOT NULL DEFAULT 'mute' CHECK (action IN ('mute', 'priority')),
    target_board_id TEXT REFERENCES boards(id) ON DELETE SET NULL,
    created_at BIGINT NOT NULL
);

CREATE INDEX filter_rules_by_user ON filter_rules(user_id);

ALTER TABLE user_preferences ADD COLUMN mark_read_on_scroll BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE user_preferences ADD COLUMN dedup_enabled BOOLEAN NOT NULL DEFAULT FALSE;
ALTER TABLE subscriptions ADD COLUMN auto_full_text BOOLEAN NOT NULL DEFAULT FALSE;
