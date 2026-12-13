CREATE VIRTUAL TABLE entries_fts USING fts5(
    title,
    author,
    summary,
    content_html,
    content='entries',
    content_rowid='rowid',
    tokenize='unicode61 remove_diacritics 2'
);

CREATE TRIGGER entries_fts_insert AFTER INSERT ON entries BEGIN
    INSERT INTO entries_fts (rowid, title, author, summary, content_html)
    VALUES (new.rowid, new.title, new.author, new.summary, new.content_html);
END;

CREATE TRIGGER entries_fts_delete AFTER DELETE ON entries BEGIN
    INSERT INTO entries_fts (entries_fts, rowid, title, author, summary, content_html)
    VALUES ('delete', old.rowid, old.title, old.author, old.summary, old.content_html);
END;

CREATE TRIGGER entries_fts_update AFTER UPDATE ON entries BEGIN
    INSERT INTO entries_fts (entries_fts, rowid, title, author, summary, content_html)
    VALUES ('delete', old.rowid, old.title, old.author, old.summary, old.content_html);
    INSERT INTO entries_fts (rowid, title, author, summary, content_html)
    VALUES (new.rowid, new.title, new.author, new.summary, new.content_html);
END;

INSERT INTO entries_fts (entries_fts) VALUES ('rebuild');

CREATE TABLE pending_entry_states (
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    feed_url TEXT NOT NULL,
    guid TEXT NOT NULL,
    is_read INTEGER NOT NULL DEFAULT 0 CHECK (is_read IN (0, 1)),
    is_saved INTEGER NOT NULL DEFAULT 0 CHECK (is_saved IN (0, 1)),
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, feed_url, guid)
);

CREATE INDEX pending_entry_states_by_feed ON pending_entry_states(feed_url, guid);
