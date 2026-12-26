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
//!
//! An item whose published revision has a newer one over it (a draft, one in review or one
//! scheduled) can be unpublished too. The table is about the item's own state, which that does
//! not change: it takes down the page visitors see and leaves the newer revision where it is
//! (`content::workflows::with_live_page`).
//!
//! These five statuses are the *shapes* custom workflows build on (`content::workflows`): a
//! workflow's states each have one, and a move between two states is the action that goes
//! between their shapes. Visitors see an item only in the `published` shape.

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

    /// For people: "In review".
    pub fn label(self) -> &'static str {
        match self {
            Status::Draft => "Draft",
            Status::InReview => "In review",
            Status::Scheduled => "Scheduled",
            Status::Published => "Published",
            Status::Archived => "Archived",
        }
    }

    /// The kit's status kind (`baseline_ui::mark_class`): `in-review`.
    pub fn kind(self) -> &'static str {
        match self {
            Status::InReview => "in-review",
            s => s.as_str(),
        }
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
    pub const ALL: [Action; 8] = [
        Action::Submit,
        Action::Return,
        Action::Schedule,
        Action::Unschedule,
        Action::Publish,
        Action::Unpublish,
        Action::Archive,
        Action::Unarchive,
    ];

    /// The name a move gets when it is not given one.
    pub fn label(self) -> &'static str {
        match self {
            Action::Submit => "Send for review",
            Action::Return => "Request changes",
            Action::Schedule => "Schedule",
            Action::Unschedule => "Unschedule",
            Action::Publish => "Publish",
            Action::Unpublish => "Unpublish",
            Action::Archive => "Archive",
            Action::Unarchive => "Unarchive",
        }
    }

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

/// The action that takes an item from `from` to `to`, if there is one. Each pair has at most
/// one.
pub fn action_between(from: Status, to: Status) -> Option<Action> {
    Action::ALL
        .into_iter()
        .find(|a| transition(from, *a) == Some(to))
}

/// The actions allowed from a status, for clients that draw buttons.
pub fn allowed(from: Status) -> Vec<Action> {
    Action::ALL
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
        assert_eq!(
            action_between(Status::InReview, Status::Draft),
            Some(Action::Return)
        );
        assert_eq!(
            action_between(Status::Scheduled, Status::Published),
            Some(Action::Publish)
        );
        assert_eq!(action_between(Status::Archived, Status::Published), None);
        assert_eq!(action_between(Status::Draft, Status::Draft), None);
        // Every (from, action) pair has exactly one inverse.
        for from in Status::ALL {
            for a in allowed(from) {
                let to = transition(from, a).unwrap();
                assert_eq!(action_between(from, to), Some(a));
            }
        }
    }
}
