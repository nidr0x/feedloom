CREATE TABLE users (
    id BIGSERIAL PRIMARY KEY,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    created_at BIGINT NOT NULL,
    UNIQUE (issuer, subject)
);

CREATE TABLE sessions (
    token_hash TEXT PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    expires_at BIGINT NOT NULL
);

CREATE TABLE oidc_states (
    state TEXT PRIMARY KEY,
    nonce TEXT NOT NULL,
    pkce_verifier TEXT NOT NULL,
    created_at BIGINT NOT NULL
);

CREATE TABLE feeds (
    id TEXT PRIMARY KEY,
    url TEXT NOT NULL UNIQUE,
    title TEXT NOT NULL,
    site_url TEXT,
    etag TEXT,
    last_modified TEXT,
    fetched_at BIGINT,
    last_attempted_at BIGINT,
    next_attempt_at BIGINT,
    last_error TEXT,
    consecutive_failures BIGINT NOT NULL DEFAULT 0 CHECK (consecutive_failures >= 0),
    refresh_lease_token TEXT,
    refresh_lease_until BIGINT
);

CREATE TABLE subscriptions (
    id TEXT PRIMARY KEY,
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    feed_id TEXT NOT NULL REFERENCES feeds(id) ON DELETE CASCADE,
    folder TEXT NOT NULL DEFAULT 'Inbox',
    created_at BIGINT NOT NULL,
    UNIQUE (user_id, feed_id)
);

CREATE TABLE entries (
    id TEXT PRIMARY KEY,
    feed_id TEXT NOT NULL REFERENCES feeds(id) ON DELETE CASCADE,
    guid TEXT NOT NULL,
    url TEXT,
    title TEXT NOT NULL,
    author TEXT,
    summary TEXT,
    content_html TEXT,
    published_at TEXT,
    created_at BIGINT NOT NULL,
    UNIQUE (feed_id, guid)
);

CREATE TABLE entry_states (
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    entry_id TEXT NOT NULL REFERENCES entries(id) ON DELETE CASCADE,
    is_read BOOLEAN NOT NULL DEFAULT FALSE,
    is_saved BOOLEAN NOT NULL DEFAULT FALSE,
    updated_at BIGINT NOT NULL,
    PRIMARY KEY (user_id, entry_id)
);

CREATE TABLE user_preferences (
    user_id BIGINT PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    theme TEXT NOT NULL DEFAULT 'light' CHECK (theme IN ('light', 'dark')),
    external_images_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    article_retention_days BIGINT NOT NULL DEFAULT 0 CHECK (article_retention_days IN (0, 90, 180, 365)),
    keyboard_shortcuts_enabled BOOLEAN NOT NULL DEFAULT TRUE,
    updated_at BIGINT NOT NULL DEFAULT 0
);

CREATE TABLE pending_entry_states (
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    feed_url TEXT NOT NULL,
    guid TEXT NOT NULL,
    is_read BOOLEAN NOT NULL DEFAULT FALSE,
    is_saved BOOLEAN NOT NULL DEFAULT FALSE,
    updated_at BIGINT NOT NULL,
    PRIMARY KEY (user_id, feed_url, guid)
);

CREATE TABLE article_extractions (
    entry_id TEXT PRIMARY KEY REFERENCES entries(id) ON DELETE CASCADE,
    content_html TEXT NOT NULL,
    fetched_at BIGINT NOT NULL
);

CREATE TABLE saved_articles (
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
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
    is_read BOOLEAN NOT NULL DEFAULT FALSE,
    saved_at BIGINT NOT NULL,
    PRIMARY KEY (user_id, entry_id),
    UNIQUE (user_id, feed_url, guid)
);

CREATE TABLE retention_read_markers (
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    feed_url TEXT NOT NULL,
    guid TEXT NOT NULL,
    updated_at BIGINT NOT NULL,
    PRIMARY KEY (user_id, feed_url, guid)
);

CREATE TABLE feed_view_preferences (
    user_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    feed_id TEXT NOT NULL REFERENCES feeds(id) ON DELETE CASCADE,
    layout_mode TEXT NOT NULL CHECK (layout_mode IN ('compact', 'magazine', 'cards')),
    layout_density TEXT NOT NULL CHECK (layout_density IN ('compact', 'comfortable')),
    updated_at BIGINT NOT NULL,
    PRIMARY KEY (user_id, feed_id)
);

CREATE INDEX entries_by_feed_date ON entries(feed_id, published_at DESC);
CREATE INDEX subscriptions_by_user ON subscriptions(user_id, folder);
CREATE INDEX sessions_by_expiry ON sessions(expires_at);
CREATE INDEX pending_entry_states_by_feed ON pending_entry_states(feed_url, guid);
CREATE INDEX saved_articles_by_account_date ON saved_articles(user_id, published_at DESC, saved_at DESC);
CREATE INDEX retention_read_markers_by_feed ON retention_read_markers(feed_url, guid);

CREATE INDEX entries_fts_gin ON entries USING GIN (
    to_tsvector(
        'simple',
        COALESCE(title, '') || ' ' || COALESCE(author, '') || ' ' || COALESCE(summary, '') || ' ' || COALESCE(content_html, '')
    )
);

CREATE INDEX article_extractions_fts_gin ON article_extractions USING GIN (
    to_tsvector('simple', COALESCE(content_html, ''))
);

CREATE OR REPLACE FUNCTION feedloom_parse_timestamptz(val TEXT)
RETURNS TIMESTAMPTZ
LANGUAGE plpgsql
IMMUTABLE
AS $$
BEGIN
    IF val IS NULL OR BTRIM(val) = '' THEN
        RETURN NULL;
    END IF;
    RETURN val::timestamptz;
EXCEPTION WHEN OTHERS THEN
    RETURN NULL;
END;
$$;
