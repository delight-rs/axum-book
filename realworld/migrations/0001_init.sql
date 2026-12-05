-- Realworld schema v1.
-- 约定：UUID 存 BLOB；时间存固定 6 位小数的 RFC3339 UTC TEXT；
-- 软删除用可空 deleted_at；updated_at 由触发器兜底，应用也可显式写入。

CREATE TABLE IF NOT EXISTS tenants (
    id         BLOB PRIMARY KEY,
    name       TEXT NOT NULL,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    deleted_at TEXT
);

CREATE UNIQUE INDEX IF NOT EXISTS uniq_tenants_name_active
    ON tenants (name) WHERE deleted_at IS NULL;

CREATE TABLE IF NOT EXISTS users (
    id            BLOB    PRIMARY KEY,
    tenant_id     BLOB    NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    email         TEXT    NOT NULL,
    password_hash TEXT    NOT NULL,
    display_name  TEXT    NOT NULL,
    role          TEXT    NOT NULL DEFAULT 'member'
                          CHECK (role IN ('admin', 'member')),
    disabled      INTEGER NOT NULL DEFAULT 0
                          CHECK (disabled IN (0, 1)),
    created_at    TEXT    NOT NULL,
    updated_at    TEXT    NOT NULL,
    deleted_at    TEXT
);

CREATE UNIQUE INDEX IF NOT EXISTS uniq_users_tenant_email_active
    ON users (tenant_id, email) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS uniq_users_tenant_id
    ON users (tenant_id, id);
CREATE INDEX IF NOT EXISTS idx_users_tenant_created
    ON users (tenant_id, created_at, id);

CREATE TABLE IF NOT EXISTS projects (
    id          BLOB PRIMARY KEY,
    tenant_id   BLOB NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    owner_id    BLOB NOT NULL,
    name        TEXT NOT NULL,
    description TEXT,
    created_at  TEXT NOT NULL,
    updated_at  TEXT NOT NULL,
    deleted_at  TEXT,
    FOREIGN KEY (tenant_id, owner_id) REFERENCES users (tenant_id, id)
);

CREATE UNIQUE INDEX IF NOT EXISTS uniq_projects_tenant_name_active
    ON projects (tenant_id, name) WHERE deleted_at IS NULL;
CREATE UNIQUE INDEX IF NOT EXISTS uniq_projects_tenant_id
    ON projects (tenant_id, id);
CREATE INDEX IF NOT EXISTS idx_projects_tenant_created
    ON projects (tenant_id, deleted_at, created_at, id);
CREATE INDEX IF NOT EXISTS idx_projects_owner
    ON projects (owner_id);

CREATE TABLE IF NOT EXISTS tasks (
    id          BLOB    PRIMARY KEY,
    tenant_id   BLOB    NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    project_id  BLOB    NOT NULL,
    title       TEXT    NOT NULL,
    description TEXT,
    status      TEXT    NOT NULL DEFAULT 'todo'
                        CHECK (status IN ('todo', 'in_progress', 'done')),
    priority    INTEGER NOT NULL DEFAULT 3
                        CHECK (priority BETWEEN 1 AND 5),
    assignee_id BLOB,
    version     INTEGER NOT NULL DEFAULT 0 CHECK (version >= 0),
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL,
    deleted_at  TEXT,
    FOREIGN KEY (tenant_id, project_id)
        REFERENCES projects (tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, assignee_id)
        REFERENCES users (tenant_id, id)
);

CREATE UNIQUE INDEX IF NOT EXISTS uniq_tasks_tenant_id
    ON tasks (tenant_id, id);

CREATE INDEX IF NOT EXISTS idx_tasks_project_status
    ON tasks (tenant_id, project_id, status, deleted_at, created_at, id);
CREATE INDEX IF NOT EXISTS idx_tasks_assignee_status
    ON tasks (tenant_id, assignee_id, status, deleted_at);
CREATE INDEX IF NOT EXISTS idx_tasks_tenant_created
    ON tasks (tenant_id, deleted_at, created_at, id);

CREATE TABLE IF NOT EXISTS comments (
    id         BLOB PRIMARY KEY,
    tenant_id  BLOB NOT NULL REFERENCES tenants (id) ON DELETE CASCADE,
    task_id    BLOB NOT NULL,
    author_id  BLOB NOT NULL,
    body       TEXT NOT NULL CHECK (length(body) > 0),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    deleted_at TEXT,
    FOREIGN KEY (tenant_id, task_id)
        REFERENCES tasks (tenant_id, id) ON DELETE CASCADE,
    FOREIGN KEY (tenant_id, author_id)
        REFERENCES users (tenant_id, id)
);

CREATE INDEX IF NOT EXISTS idx_comments_task_created
    ON comments (tenant_id, task_id, deleted_at, created_at, id);
CREATE INDEX IF NOT EXISTS idx_comments_author
    ON comments (author_id);

-- updated_at 兜底：只有应用没有显式更新 updated_at 时才写入当前时间。
-- SQLite 的 %f 只有 3 位小数，这里补 3 个零，保持与应用的 6 位格式一致。
CREATE TRIGGER IF NOT EXISTS trg_tenants_updated_at
AFTER UPDATE ON tenants
FOR EACH ROW
WHEN NEW.updated_at = OLD.updated_at
BEGIN
    UPDATE tenants
    SET updated_at = replace(strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), 'Z', '000Z')
    WHERE id = NEW.id;
END;

CREATE TRIGGER IF NOT EXISTS trg_users_updated_at
AFTER UPDATE ON users
FOR EACH ROW
WHEN NEW.updated_at = OLD.updated_at
BEGIN
    UPDATE users
    SET updated_at = replace(strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), 'Z', '000Z')
    WHERE id = NEW.id;
END;

CREATE TRIGGER IF NOT EXISTS trg_projects_updated_at
AFTER UPDATE ON projects
FOR EACH ROW
WHEN NEW.updated_at = OLD.updated_at
BEGIN
    UPDATE projects
    SET updated_at = replace(strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), 'Z', '000Z')
    WHERE id = NEW.id;
END;

CREATE TRIGGER IF NOT EXISTS trg_tasks_updated_at
AFTER UPDATE ON tasks
FOR EACH ROW
WHEN NEW.updated_at = OLD.updated_at
BEGIN
    UPDATE tasks
    SET updated_at = replace(strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), 'Z', '000Z')
    WHERE id = NEW.id;
END;

CREATE TRIGGER IF NOT EXISTS trg_comments_updated_at
AFTER UPDATE ON comments
FOR EACH ROW
WHEN NEW.updated_at = OLD.updated_at
BEGIN
    UPDATE comments
    SET updated_at = replace(strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), 'Z', '000Z')
    WHERE id = NEW.id;
END;
