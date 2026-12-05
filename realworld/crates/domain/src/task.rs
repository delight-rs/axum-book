//! 任务实体：项目下的可执行单元，带状态、优先级与乐观锁版本号。

use shared::Timestamp;
use uuid::Uuid;

use crate::{
    error::Error,
    value::{Priority, TaskStatus, TaskTitle, normalize_optional_text},
};

pub struct NewTask {
    pub tenant_id: Uuid,
    pub project_id: Uuid,
    pub title: TaskTitle,
    pub description: Option<String>,
    pub priority: Priority,
    pub assignee_id: Option<Uuid>,
}

#[derive(Debug, Clone)]
pub struct Task {
    id: Uuid,
    tenant_id: Uuid,
    project_id: Uuid,
    title: TaskTitle,
    description: Option<String>,
    status: TaskStatus,
    priority: Priority,
    assignee_id: Option<Uuid>,
    version: u32,
    created_at: Timestamp,
    updated_at: Timestamp,
    deleted_at: Option<Timestamp>,
}

impl Task {
    pub fn new(input: NewTask, now: Timestamp) -> Result<Self, Error> {
        let description = normalize_optional_text("task.description", input.description, 5_000)?;
        Ok(Self {
            id: Uuid::new_v4(),
            tenant_id: input.tenant_id,
            project_id: input.project_id,
            title: input.title,
            description,
            status: TaskStatus::Todo,
            priority: input.priority,
            assignee_id: input.assignee_id,
            version: 0,
            created_at: now,
            updated_at: now,
            deleted_at: None,
        })
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn tenant_id(&self) -> Uuid {
        self.tenant_id
    }

    pub fn project_id(&self) -> Uuid {
        self.project_id
    }

    pub fn title(&self) -> &TaskTitle {
        &self.title
    }

    pub fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    pub fn status(&self) -> TaskStatus {
        self.status
    }

    pub fn priority(&self) -> Priority {
        self.priority
    }

    pub fn assignee_id(&self) -> Option<Uuid> {
        self.assignee_id
    }

    pub fn version(&self) -> u32 {
        self.version
    }

    pub fn created_at(&self) -> Timestamp {
        self.created_at
    }

    pub fn updated_at(&self) -> Timestamp {
        self.updated_at
    }

    pub fn deleted_at(&self) -> Option<Timestamp> {
        self.deleted_at
    }

    // ANCHOR: task_transitions
    pub fn start(&mut self, now: Timestamp) -> Result<(), Error> {
        if self.status.is_done() {
            return Err(Error::invariant("a completed task cannot be started"));
        }
        self.status = TaskStatus::InProgress;
        self.updated_at = now;
        Ok(())
    }

    pub fn complete(&mut self, now: Timestamp) -> Result<(), Error> {
        if self.status.is_done() {
            return Err(Error::invariant("task is already completed"));
        }
        self.status = TaskStatus::Done;
        self.updated_at = now;
        Ok(())
    }
    // ANCHOR_END: task_transitions

    pub fn rename(&mut self, title: TaskTitle, now: Timestamp) {
        self.title = title;
        self.updated_at = now;
    }

    pub fn assign(&mut self, assignee_id: Option<Uuid>, now: Timestamp) {
        self.assignee_id = assignee_id;
        self.updated_at = now;
    }

    pub fn soft_delete(&mut self, now: Timestamp) {
        self.deleted_at = Some(now);
        self.updated_at = now;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use shared::now;

    fn new_task() -> Task {
        Task::new(
            NewTask {
                tenant_id: Uuid::new_v4(),
                project_id: Uuid::new_v4(),
                title: TaskTitle::parse("ship v1").expect("title"),
                description: None,
                priority: Priority::new(4).expect("priority"),
                assignee_id: None,
            },
            now(),
        )
        .expect("task")
    }

    #[test]
    fn new_task_starts_in_todo() {
        let task = new_task();
        assert_eq!(task.status(), TaskStatus::Todo);
        assert_eq!(task.version(), 0);
    }

    #[test]
    fn complete_moves_to_done_and_rejects_second_completion() {
        let mut task = new_task();
        task.complete(now()).expect("complete");
        assert_eq!(task.status(), TaskStatus::Done);
        assert!(task.complete(now()).is_err());
    }

    #[test]
    fn completed_task_cannot_start() {
        let mut task = new_task();
        task.complete(now()).expect("complete");
        assert!(task.start(now()).is_err());
    }
}
