-- 9.3 初始表结构：任务与审计事件。
-- SQLite 使用动态类型；主键 UUID 以 BLOB 存储，时间以固定宽度 RFC3339 TEXT 存储。
-- sqlx 会按文件名顺序应用迁移，并在 _sqlx_migrations 中记录版本与校验和。

CREATE TABLE IF NOT EXISTS tasks (
    id          BLOB PRIMARY KEY,
    tenant_id   BLOB    NOT NULL,
    title       TEXT    NOT NULL CHECK (length(title) BETWEEN 1 AND 200),
    description TEXT,
    status      TEXT    NOT NULL DEFAULT 'todo'
                        CHECK (status IN ('todo', 'in_progress', 'done')),
    priority    INTEGER NOT NULL DEFAULT 0 CHECK (priority BETWEEN 0 AND 5),
    version     INTEGER NOT NULL DEFAULT 0,
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL,
    deleted_at  TEXT
);

CREATE TABLE IF NOT EXISTS task_events (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id    BLOB    NOT NULL REFERENCES tasks (id) ON DELETE CASCADE,
    event_type TEXT    NOT NULL,
    payload    TEXT    NOT NULL DEFAULT '{}',
    created_at TEXT    NOT NULL
);
