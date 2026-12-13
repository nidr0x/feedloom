ALTER TABLE feeds ADD COLUMN last_attempted_at INTEGER;
ALTER TABLE feeds ADD COLUMN next_attempt_at INTEGER;
ALTER TABLE feeds ADD COLUMN last_error TEXT;

CREATE TABLE user_preferences (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    theme TEXT NOT NULL DEFAULT 'light' CHECK (theme IN ('light', 'dark')),
    external_images_enabled INTEGER NOT NULL DEFAULT 1 CHECK (external_images_enabled IN (0, 1)),
    updated_at INTEGER NOT NULL DEFAULT 0
);
