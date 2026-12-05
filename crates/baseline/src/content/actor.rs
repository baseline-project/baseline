//! Who is acting.
//!
//! `Actor` is the content module's handle on the signed-in principal: it reads
//! the session through `crate::auth::CurrentPrincipal`, so the content API works
//! with a session cookie (or `Authorization: Bearer`). For permission checks,
//! extract `CurrentPrincipal` directly and call `require`.
//!
//! In tests, and with the `dev-principal` feature only, an
//! `x-baseline-principal: <uuid>` header is accepted instead. A production
//! build never trusts that header.

use super::error::Problem;
use crate::AppState;
use crate::auth::CurrentPrincipal;
use axum::{
    extract::{FromRef, FromRequestParts, OptionalFromRequestParts},
    http::StatusCode,
    http::request::Parts,
};
use uuid::Uuid;

/// The principal (person or agent) making the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Actor(pub Uuid);

pub const PRINCIPAL_HEADER: &str = "x-baseline-principal";

fn unauthenticated() -> Problem {
    Problem::new(StatusCode::UNAUTHORIZED, "unauthenticated", "Sign in first")
}

impl<S> FromRequestParts<S> for Actor
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        #[cfg(any(test, feature = "dev-principal"))]
        if let Some(id) = parts
            .headers
            .get(PRINCIPAL_HEADER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| Uuid::parse_str(v).ok())
        {
            return Ok(Actor(id));
        }
        match <CurrentPrincipal as OptionalFromRequestParts<S>>::from_request_parts(parts, state)
            .await
        {
            Ok(Some(p)) => Ok(Actor(p.id)),
            Ok(None) => Err(unauthenticated()),
            Err(e) => Err(Problem::new(e.status, e.code, e.message)),
        }
    }
}
