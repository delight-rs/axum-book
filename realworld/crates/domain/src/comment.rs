//! 评论实体：依附于任务，正文在写入前完成长度校验。

use shared::Timestamp;
use uuid::Uuid;

use crate::{error::Error, value::CommentBody};

pub struct NewComment {
    pub tenant_id: Uuid,
    pub task_id: Uuid,
    pub author_id: Uuid,
    pub body: CommentBody,
}

#[derive(Debug, Clone)]
pub struct Comment {
    id: Uuid,
    tenant_id: Uuid,
    task_id: Uuid,
    author_id: Uuid,
    body: CommentBody,
    created_at: Timestamp,
    updated_at: Timestamp,
    deleted_at: Option<Timestamp>,
}

impl Comment {
    pub fn new(input: NewComment, now: Timestamp) -> Self {
        Self {
            id: Uuid::new_v4(),
            tenant_id: input.tenant_id,
            task_id: input.task_id,
            author_id: input.author_id,
            body: input.body,
            created_at: now,
            updated_at: now,
            deleted_at: None,
        }
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn tenant_id(&self) -> Uuid {
        self.tenant_id
    }

    pub fn task_id(&self) -> Uuid {
        self.task_id
    }

    pub fn author_id(&self) -> Uuid {
        self.author_id
    }

    pub fn body(&self) -> &CommentBody {
        &self.body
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

    pub fn edit(&mut self, body: CommentBody, now: Timestamp) -> Result<(), Error> {
        if self.deleted_at.is_some() {
            return Err(Error::invariant("cannot edit a deleted comment"));
        }
        self.body = body;
        self.updated_at = now;
        Ok(())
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

    #[test]
    fn edit_updates_body_and_timestamp() {
        let mut comment = Comment::new(
            NewComment {
                tenant_id: Uuid::new_v4(),
                task_id: Uuid::new_v4(),
                author_id: Uuid::new_v4(),
                body: CommentBody::parse("first").expect("body"),
            },
            now(),
        );
        let before = comment.updated_at();
        comment
            .edit(CommentBody::parse("second").expect("body"), now())
            .expect("edit");
        assert_eq!(comment.body().as_str(), "second");
        assert!(comment.updated_at() >= before);
    }

    #[test]
    fn deleted_comment_cannot_be_edited() {
        let mut comment = Comment::new(
            NewComment {
                tenant_id: Uuid::new_v4(),
                task_id: Uuid::new_v4(),
                author_id: Uuid::new_v4(),
                body: CommentBody::parse("first").expect("body"),
            },
            now(),
        );
        comment.soft_delete(now());
        assert!(
            comment
                .edit(CommentBody::parse("second").expect("body"), now())
                .is_err()
        );
    }
}
