-- Ch 12：认证、邮箱激活、刷新令牌、RBAC 与审计日志。
-- 已存在的用户视为已验证（升级兼容）；新注册用户由应用写入 NULL。

ALTER TABLE users ADD COLUMN email_verified_at TEXT;
ALTER TABLE users ADD COLUMN token_version INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN failed_login_attempts INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN locked_until TEXT;

UPDATE users
SET email_verified_at = created_at
WHERE email_verified_at IS NULL;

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

CREATE TABLE IF NOT EXISTS account_tokens (
    id          BLOB PRIMARY KEY,
    user_id     BLOB NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    kind        TEXT NOT NULL
                CHECK (kind IN ('email_verification', 'password_reset')),
    token_hash  TEXT NOT NULL UNIQUE,
    expires_at  TEXT NOT NULL,
    consumed_at TEXT,
    created_at  TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_account_tokens_user
    ON account_tokens (user_id, kind);
CREATE INDEX IF NOT EXISTS idx_account_tokens_expires
    ON account_tokens (expires_at);

CREATE TABLE IF NOT EXISTS audit_logs (
    id          BLOB PRIMARY KEY,
    tenant_id   BLOB NOT NULL,
    actor_id    BLOB,
    action      TEXT NOT NULL,
    target_type TEXT,
    target_id   BLOB,
    metadata    TEXT,
    created_at  TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_audit_tenant_created
    ON audit_logs (tenant_id, created_at, id);
CREATE INDEX IF NOT EXISTS idx_audit_actor_created
    ON audit_logs (actor_id, created_at, id);

CREATE TABLE IF NOT EXISTS roles (
    name        TEXT PRIMARY KEY,
    description TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS permissions (
    name        TEXT PRIMARY KEY,
    description TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS role_permissions (
    role       TEXT NOT NULL REFERENCES roles (name) ON DELETE CASCADE,
    permission TEXT NOT NULL REFERENCES permissions (name) ON DELETE CASCADE,
    PRIMARY KEY (role, permission)
);

INSERT OR IGNORE INTO roles (name, description) VALUES
    ('admin', 'tenant administrator'),
    ('member', 'regular tenant member');

INSERT OR IGNORE INTO permissions (name, description) VALUES
    ('project:read', 'read projects'),
    ('project:write', 'create and update projects'),
    ('project:delete', 'soft delete projects'),
    ('user:read', 'list users in the tenant'),
    ('role:manage', 'manage roles and permissions');

INSERT OR IGNORE INTO role_permissions (role, permission) VALUES
    ('admin', 'project:read'),
    ('admin', 'project:write'),
    ('admin', 'project:delete'),
    ('admin', 'user:read'),
    ('admin', 'role:manage'),
    ('member', 'project:read'),
    ('member', 'project:write');
