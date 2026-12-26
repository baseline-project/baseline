//! Who is acting, and what they may do.
//!
//! `Actor` is the content module's handle on the signed-in principal: it reads
//! the session through `crate::auth::CurrentPrincipal`, so the content API works
//! with a session cookie (or `Authorization: Bearer`). Every service function in
//! `items`, `suggestions` and `redirects` takes an `&Actor` and checks its
//! permission first (`Actor::require`), so the JSON API, the admin screens and
//! MCP tools are all held to the same rules:
//!
//! | Permission | Allows |
//! |---|---|
//! | `content.view` | lists, items, revisions, compare, the trash, suggestions, redirects |
//! | `content.edit` | create, save, restore a revision, submit, unarchive, suggestions; trash, untrash, the address, title for search and sharing image of a page that is not live |
//! | `content.review` | return from review |
//! | `content.publish` | publish, schedule, unschedule, unpublish, archive, "Unpublish on"; with `content.edit`, trash, untrash, the address, title for search and sharing image of a live or scheduled page |
//! | `content.delete` | delete for good |
//! | `structure.change` | add, change and remove redirects (one made by an address change is part of that change) |
//!
//! In tests, and with the `dev-principal` feature only, an
//! `x-baseline-principal: <uuid>` header is accepted instead, with every
//! permission unless `x-baseline-permissions: a,b` lists them. A production
//! build never trusts those headers.

use super::error::Problem;
use super::workflow::Action;
use crate::AppState;
#[cfg(feature = "manage")]
use crate::auth::CurrentPrincipal;
use crate::permissions as perm;
use axum::{
    extract::{FromRef, FromRequestParts, OptionalFromRequestParts},
    http::StatusCode,
    http::request::Parts,
};
use uuid::Uuid;

/// The principal (person or agent) making the request, with its permissions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Actor {
    pub id: Uuid,
    /// `None`: every permission (the scheduler, tests, dev builds).
    permissions: Option<Vec<String>>,
}

pub const PRINCIPAL_HEADER: &str = "x-baseline-principal";
pub const PERMISSIONS_HEADER: &str = "x-baseline-permissions";

#[cfg(feature = "manage")]
fn unauthenticated() -> Problem {
    Problem::new(StatusCode::UNAUTHORIZED, "unauthenticated", "Sign in first")
}

impl Actor {
    pub fn new(id: Uuid, permissions: Vec<String>) -> Self {
        Actor {
            id,
            permissions: Some(permissions),
        }
    }

    /// Acting for the system (scheduled publishing, emptying the trash), or in tests.
    pub fn system(id: Uuid) -> Self {
        Actor {
            id,
            permissions: None,
        }
    }

    /// The system (or a test or dev placeholder with every permission): no person or agent
    /// to hold to a workflow's roles.
    pub fn is_system(&self) -> bool {
        self.permissions.is_none()
    }

    #[cfg(feature = "manage")]
    pub fn from_principal(p: &CurrentPrincipal) -> Self {
        Actor::new(p.id, p.permissions.clone())
    }

    /// `*` grants everything; `content.*` grants everything in content.
    pub fn can(&self, permission: &str) -> bool {
        let Some(list) = &self.permissions else {
            return true;
        };
        list.iter().any(|p| {
            p == perm::ALL
                || p == permission
                || p.strip_suffix(".*").is_some_and(|area| {
                    permission
                        .strip_prefix(area)
                        .is_some_and(|rest| rest.starts_with('.'))
                })
        })
    }

    /// `Err(403 forbidden)` unless the actor has `permission`.
    pub fn require(&self, permission: &str) -> Result<(), Problem> {
        if self.can(permission) {
            Ok(())
        } else {
            Err(forbidden(permission))
        }
    }
}

pub fn forbidden(permission: &str) -> Problem {
    Problem::new(
        StatusCode::FORBIDDEN,
        "forbidden",
        "You do not have permission to do this",
    )
    .detail(format!(
        "This needs the {permission} permission. Ask a site administrator to add it to one of your roles."
    ))
}

/// `403 forbidden` for changing what visitors see of a live page (`doing`: "changing its
/// address", "moving it to the trash") without `content.publish`; `live` is how it is live
/// (`items::Live::words`). See `items::ItemRow::publisher_only`.
pub fn forbidden_live(live: &str, doing: &str) -> Problem {
    Problem::new(
        StatusCode::FORBIDDEN,
        "forbidden",
        "You do not have permission to do this",
    )
    .detail(format!(
        "This page {live}, so {doing} needs the {} permission. Ask a site administrator to add it to one of your roles.",
        perm::CONTENT_PUBLISH
    ))
}

/// The permission a workflow action needs.
pub fn action_permission(action: Action) -> &'static str {
    match action {
        Action::Submit | Action::Unarchive => perm::CONTENT_EDIT,
        Action::Return => perm::CONTENT_REVIEW,
        Action::Schedule
        | Action::Unschedule
        | Action::Publish
        | Action::Unpublish
        | Action::Archive => perm::CONTENT_PUBLISH,
    }
}

#[cfg(all(feature = "dev-principal", not(debug_assertions)))]
compile_error!(
    "the dev-principal feature lets a request header act as anyone with every permission; \
     it is for development builds and cannot be compiled into a release"
);

/// Dev and test builds only: the placeholder headers.
#[cfg(any(test, feature = "dev-principal"))]
pub fn dev_actor(headers: &axum::http::HeaderMap) -> Option<Actor> {
    let id = headers
        .get(PRINCIPAL_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| Uuid::parse_str(v.trim()).ok())?;
    Some(
        match headers
            .get(PERMISSIONS_HEADER)
            .and_then(|v| v.to_str().ok())
        {
            Some(list) => Actor::new(
                id,
                list.split(',')
                    .map(|p| p.trim().to_string())
                    .filter(|p| !p.is_empty())
                    .collect(),
            ),
            None => Actor::system(id),
        },
    )
}

#[cfg(not(any(test, feature = "dev-principal")))]
pub fn dev_actor(_headers: &axum::http::HeaderMap) -> Option<Actor> {
    None
}

#[cfg(feature = "manage")]
impl<S> FromRequestParts<S> for Actor
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        if let Some(a) = dev_actor(&parts.headers) {
            return Ok(a);
        }
        match <CurrentPrincipal as OptionalFromRequestParts<S>>::from_request_parts(parts, state)
            .await
        {
            Ok(Some(p)) => Ok(Actor::from_principal(&p)),
            Ok(None) => Err(unauthenticated()),
            Err(e) => Err(Problem::new(e.status, e.code, e.message)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions() {
        let id = Uuid::now_v7();
        let editor = Actor::new(
            id,
            vec![
                "content.view".into(),
                "content.edit".into(),
                "content.review".into(),
            ],
        );
        assert!(editor.can("content.edit"));
        assert!(!editor.can("content.publish"));
        let e = editor.require("content.publish").unwrap_err();
        assert_eq!(e.status, StatusCode::FORBIDDEN);
        assert_eq!(e.kind, "forbidden");
        assert!(Actor::new(id, vec!["content.*".into()]).can("content.delete"));
        assert!(!Actor::new(id, vec!["content.*".into()]).can("contentx.delete"));
        assert!(Actor::new(id, vec!["*".into()]).can("content.delete"));
        assert!(Actor::system(id).can("content.delete"));
        assert_eq!(action_permission(Action::Archive), "content.publish");
        assert_eq!(action_permission(Action::Return), "content.review");
        assert_eq!(action_permission(Action::Submit), "content.edit");
    }
}
