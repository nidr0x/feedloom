ALTER TABLE feeds
    ADD COLUMN consecutive_failures INTEGER NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0);

ALTER TABLE user_preferences
    ADD COLUMN article_retention_days INTEGER NOT NULL DEFAULT 0
    CHECK (article_retention_days IN (0, 90, 180, 365));

CREATE TABLE article_extractions (
    entry_id TEXT PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
    content_html TEXT NOT NULL,
    fetched_at INTEGER NOT NULL
);

CREATE VIRTUAL TABLE article_extractions_fts USING fts5(
    content_html,
    content='article_extractions',
    content_rowid='rowid',
    tokenize='unicode61 remove_diacritics 2'
);

CREATE TRIGGER article_extractions_fts_insert AFTER INSERT ON article_extractions BEGIN
    INSERT INTO article_extractions_fts (rowid, content_html)
    VALUES (new.rowid, new.content_html);
END;

CREATE TRIGGER article_extractions_fts_delete AFTER DELETE ON article_extractions BEGIN
    INSERT INTO article_extractions_fts (article_extractions_fts, rowid, content_html)
    VALUES ('delete', old.rowid, old.content_html);
END;

CREATE TRIGGER article_extractions_fts_update AFTER UPDATE ON article_extractions BEGIN
    INSERT INTO article_extractions_fts (article_extractions_fts, rowid, content_html)
    VALUES ('delete', old.rowid, old.content_html);
    INSERT INTO article_extractions_fts (rowid, content_html)
    VALUES (new.rowid, new.content_html);
END;

INSERT INTO article_extractions_fts (article_extractions_fts) VALUES ('rebuild');
