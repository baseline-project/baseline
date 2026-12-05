//! The v1 workflow, fixed: Draft, In review, Scheduled, Published, Archived.
//!
//! | Action | From | To |
//! |---|---|---|
//! | `submit` | draft | in_review |
//! | `return` | in_review | draft |
//! | `schedule` (needs `publish_at` in the future) | draft, in_review | scheduled |
//! | `unschedule` | scheduled | draft |
//! | `publish` | draft, in_review, scheduled | published |
//! | `unpublish` | published | draft |
//! | `archive` | draft, in_review, published | archived |
//! | `unarchive` | archived | draft |
//!
//! Saving a draft is not a transition: it makes a new revision and moves `published` and
//! `scheduled` items back to `draft` (visitors keep seeing the published revision), while
//! `in_review` stays in review. Archived items must be unarchived before editing.
//! Roles and per-type workflows (S02 "Review, then publish") come later.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Draft,
    InReview,
    Scheduled,
    Published,
    Archived,
}

impl Status {
    pub const ALL: [Status; 5] = [
        Status::Draft,
        Status::InReview,
        Status::Scheduled,
        Status::Published,
        Status::Archived,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Status::Draft => "draft",
            Status::InReview => "in_review",
            Status::Scheduled => "scheduled",
            Status::Published => "published",
            Status::Archived => "archived",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|x| x.as_str() == s)
    }

    /// The status after a draft is saved over this one, or `None` if editing isn't allowed.
    pub fn after_save(self) -> Option<Status> {
        match self {
            Status::Draft | Status::Published | Status::Scheduled => Some(Status::Draft),
            Status::InReview => Some(Status::InReview),
            Status::Archived => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Submit,
    Return,
    Schedule,
    Unschedule,
    Publish,
    Unpublish,
    Archive,
    Unarchive,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Submit => "submit",
            Action::Return => "return",
            Action::Schedule => "schedule",
            Action::Unschedule => "unschedule",
            Action::Publish => "publish",
            Action::Unpublish => "unpublish",
            Action::Archive => "archive",
            Action::Unarchive => "unarchive",
        }
    }
}

/// Where `action` takes an item in `from`, or `None` if the workflow forbids it.
pub fn transition(from: Status, action: Action) -> Option<Status> {
    use Action::*;
    use Status::*;
    match (from, action) {
        (Draft, Submit) => Some(InReview),
        (InReview, Return) => Some(Draft),
        (Draft | InReview, Schedule) => Some(Scheduled),
        (Scheduled, Unschedule) => Some(Draft),
        (Draft | InReview | Scheduled, Publish) => Some(Published),
        (Published, Unpublish) => Some(Draft),
        (Draft | InReview | Published, Archive) => Some(Archived),
        (Archived, Unarchive) => Some(Draft),
        _ => None,
    }
}

/// The actions allowed from a status, for clients that draw buttons.
pub fn allowed(from: Status) -> Vec<Action> {
    use Action::*;
    [
        Submit, Return, Schedule, Unschedule, Publish, Unpublish, Archive, Unarchive,
    ]
    .into_iter()
    .filter(|a| transition(from, *a).is_some())
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table() {
        assert_eq!(
            transition(Status::Draft, Action::Submit),
            Some(Status::InReview)
        );
        assert_eq!(transition(Status::Published, Action::Submit), None);
        assert_eq!(transition(Status::Archived, Action::Publish), None);
        assert_eq!(transition(Status::Published, Action::Publish), None);
        assert_eq!(allowed(Status::Archived), vec![Action::Unarchive]);
        for s in Status::ALL {
            assert_eq!(Status::parse(s.as_str()), Some(s));
        }
    }
}
