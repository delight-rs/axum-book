-- 10.5 刷新令牌：只存 SHA-256 摘要，支持轮换、复用检测与按 family 吊销。

CREATE TABLE IF NOT EXISTS refresh_tokens (
    id          BLOB PRIMARY KEY,
    user_id     BLOB NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    family_id   BLOB NOT NULL,
    token_hash  TEXT NOT NULL UNIQUE,
    expires_at  TEXT NOT NULL,
    revoked_at  TEXT,
    created_at  TEXT NOT NULL,
    replaced_by BLOB
);

CREATE INDEX IF NOT EXISTS idx_refresh_user
    ON refresh_tokens (user_id);

CREATE INDEX IF NOT EXISTS idx_refresh_family
    ON refresh_tokens (family_id);

CREATE INDEX IF NOT EXISTS idx_refresh_expires
    ON refresh_tokens (expires_at);
