-- 10.2 / 10.4 用户表：密码只存 Argon2 PHC 字符串。
-- UUID 以 BLOB 存储，时间以固定宽度 RFC3339 TEXT 存储。

CREATE TABLE IF NOT EXISTS users (
    id            BLOB    PRIMARY KEY,
    tenant_id     BLOB    NOT NULL,
    email         TEXT    NOT NULL,
    password_hash TEXT    NOT NULL,
    display_name  TEXT    NOT NULL,
    role          TEXT    NOT NULL DEFAULT 'member'
                          CHECK (role IN ('admin', 'member')),
    disabled      INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT    NOT NULL,
    updated_at    TEXT    NOT NULL,
    UNIQUE (tenant_id, email)
);
