//! 值对象：在进入实体之前完成格式、长度与枚举取值校验。

use crate::error::Error;

// ANCHOR: text_value_objects
macro_rules! text_value {
    ($name:ident, $field:literal, $max:expr) => {
        #[derive(Debug, Clone, PartialEq, Eq)]
        pub struct $name(String);

        impl $name {
            pub fn parse(raw: impl Into<String>) -> Result<Self, Error> {
                let value = raw.into().trim().to_owned();
                validate_len($field, &value, 1, $max)?;
                Ok(Self(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }

            pub fn into_string(self) -> String {
                self.0
            }
        }
    };
}

text_value!(TenantName, "tenant.name", 100);
text_value!(DisplayName, "user.display_name", 50);
text_value!(ProjectName, "project.name", 100);
text_value!(TaskTitle, "task.title", 200);
text_value!(CommentBody, "comment.body", 5_000);
// ANCHOR_END: text_value_objects

/// 邮箱地址；保存前去空白并转为小写。
// ANCHOR: email_value
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Email(String);

impl Email {
    pub fn parse(raw: impl Into<String>) -> Result<Self, Error> {
        let value = raw.into().trim().to_lowercase();
        let valid = value.len() <= 254
            && value.matches('@').count() == 1
            && !value.starts_with('@')
            && !value.ends_with('@')
            && !value.contains(char::is_whitespace);
        if !valid {
            return Err(Error::validation("email", "must be a valid address"));
        }
        Ok(Self(value))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    pub fn into_string(self) -> String {
        self.0
    }
}
// ANCHOR_END: email_value

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Role {
    Admin,
    #[default]
    Member,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
            Self::Member => "member",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, Error> {
        match raw {
            "admin" => Ok(Self::Admin),
            "member" => Ok(Self::Member),
            _ => Err(Error::validation("role", "must be admin or member")),
        }
    }
}

// ANCHOR: task_status
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaskStatus {
    #[default]
    Todo,
    InProgress,
    Done,
}

impl TaskStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::InProgress => "in_progress",
            Self::Done => "done",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, Error> {
        match raw {
            "todo" => Ok(Self::Todo),
            "in_progress" => Ok(Self::InProgress),
            "done" => Ok(Self::Done),
            _ => Err(Error::validation(
                "task.status",
                "must be todo, in_progress or done",
            )),
        }
    }

    pub fn is_done(self) -> bool {
        matches!(self, Self::Done)
    }
}
// ANCHOR_END: task_status

/// 任务优先级：1（最低）到 5（最高）。
// ANCHOR: priority
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Priority(u8);

impl Priority {
    pub const MIN: u8 = 1;
    pub const MAX: u8 = 5;

    pub fn new(value: u8) -> Result<Self, Error> {
        if !(Self::MIN..=Self::MAX).contains(&value) {
            return Err(Error::validation(
                "task.priority",
                format!("must be between {} and {}", Self::MIN, Self::MAX),
            ));
        }
        Ok(Self(value))
    }

    pub fn get(self) -> u8 {
        self.0
    }
}

impl Default for Priority {
    fn default() -> Self {
        Self(3)
    }
}
// ANCHOR_END: priority

pub(crate) fn validate_len(
    field: &'static str,
    value: &str,
    min: usize,
    max: usize,
) -> Result<(), Error> {
    let length = value.chars().count();
    if length < min {
        return Err(Error::validation(
            field,
            format!("must be at least {min} characters"),
        ));
    }
    if length > max {
        return Err(Error::validation(
            field,
            format!("must be at most {max} characters"),
        ));
    }
    Ok(())
}

pub(crate) fn normalize_optional_text(
    field: &'static str,
    raw: Option<String>,
    max: usize,
) -> Result<Option<String>, Error> {
    let Some(value) = raw else {
        return Ok(None);
    };
    let value = value.trim().to_owned();
    if value.is_empty() {
        return Ok(None);
    }
    validate_len(field, &value, 1, max)?;
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn email_is_normalized() {
        let email = Email::parse("  Alice@Example.COM ").expect("valid");
        assert_eq!(email.as_str(), "alice@example.com");
    }

    #[test]
    fn invalid_emails_are_rejected() {
        assert!(Email::parse("alice").is_err());
        assert!(Email::parse("@example.com").is_err());
        assert!(Email::parse("a b@example.com").is_err());
    }

    #[test]
    fn names_are_trimmed_and_limited() {
        let name = ProjectName::parse("  Apollo  ").expect("valid");
        assert_eq!(name.as_str(), "Apollo");
        assert!(ProjectName::parse("   ").is_err());
        assert!(ProjectName::parse("x".repeat(101)).is_err());
    }

    #[test]
    fn priority_range_is_enforced() {
        assert!(Priority::new(0).is_err());
        assert!(Priority::new(6).is_err());
        assert_eq!(Priority::new(5).expect("valid").get(), 5);
    }

    #[test]
    fn enums_round_trip_through_text() {
        assert_eq!(Role::parse("admin").expect("role"), Role::Admin);
        assert_eq!(
            TaskStatus::parse("in_progress").expect("status"),
            TaskStatus::InProgress
        );
        assert!(TaskStatus::parse("blocked").is_err());
    }

    #[test]
    fn blank_optional_text_becomes_none() {
        assert_eq!(
            normalize_optional_text("project.description", Some("  ".to_owned()), 100)
                .expect("valid"),
            None
        );
    }
}
