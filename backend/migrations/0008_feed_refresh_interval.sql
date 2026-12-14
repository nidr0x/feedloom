ALTER TABLE user_preferences
    ADD COLUMN feed_refresh_minutes INTEGER NOT NULL DEFAULT 0
    CHECK (feed_refresh_minutes IN (0, 5, 15, 20, 30, 60, 120, 360, 720, 1440));
