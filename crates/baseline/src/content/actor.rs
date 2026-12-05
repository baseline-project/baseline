//! Who is acting.
//!
//! TODO(auth): replace `Actor` with the real `CurrentPrincipal` extractor from the auth work
//! when the branches merge. Until then the principal id is read from the
//! `x-baseline-principal` header, and only in tests or with the `dev-principal` feature
//! (`cargo run -p baseline --features dev-principal`). Without either, every content API call
//! is refused, so a production build can never trust a header.

use super::error::Problem;
use axum::{extract::FromRequestParts, http::StatusCode, http::request::Parts};
use uuid::Uuid;

/// The principal (person or agent) making the request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Actor(pub Uuid);

pub const PRINCIPAL_HEADER: &str = "x-baseline-principal";

impl<S: Send + Sync> FromRequestParts<S> for Actor {
    type Rejection = Problem;

    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        #[cfg(any(test, feature = "dev-principal"))]
        {
            // TODO(auth): dev and test only. See the module docs.
            parts
                .headers
                .get(PRINCIPAL_HEADER)
                .and_then(|v| v.to_str().ok())
                .and_then(|v| Uuid::parse_str(v).ok())
                .map(Actor)
                .ok_or_else(|| {
                    Problem::new(StatusCode::UNAUTHORIZED, "unauthenticated", "Sign in first")
                        .detail(format!(
                            "Send a principal uuid in {PRINCIPAL_HEADER} (dev only)."
                        ))
                })
        }
        #[cfg(not(any(test, feature = "dev-principal")))]
        {
            let _ = parts;
            Err(
                Problem::new(StatusCode::UNAUTHORIZED, "unauthenticated", "Sign in first").detail(
                    "TODO(auth): the content API waits for the CurrentPrincipal extractor.",
                ),
            )
        }
    }
}
