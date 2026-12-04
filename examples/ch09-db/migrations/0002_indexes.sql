-- 9.3 / 9.6 / 9.7 查询所需的索引。
-- 部分索引只覆盖未软删除的行，和仓库层的 WHERE 条件一一对应。

CREATE INDEX IF NOT EXISTS idx_tasks_tenant_created
    ON tasks (tenant_id, created_at DESC, id DESC)
    WHERE deleted_at IS NULL;

CREATE INDEX IF NOT EXISTS idx_tasks_tenant_status_created
    ON tasks (tenant_id, status, created_at DESC)
    WHERE deleted_at IS NULL;

-- 9.5 的 claim_next：按 priority 降序、created_at 升序取任务。
CREATE INDEX IF NOT EXISTS idx_tasks_tenant_claim
    ON tasks (tenant_id, priority DESC, created_at)
    WHERE deleted_at IS NULL AND status = 'todo';

CREATE INDEX IF NOT EXISTS idx_task_events_task_created
    ON task_events (task_id, created_at);
