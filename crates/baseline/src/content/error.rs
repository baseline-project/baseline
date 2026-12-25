//! API errors as RFC 9457 problem details (`application/problem+json`).

use axum::{
    Json,
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::Serialize;

/// One problem with one value, addressed by a path such as `values.title` or
/// `sections[2].values.steps[0]`.
#[derive(Clone, Debug, Serialize, PartialEq)]
pub struct FieldError {
    pub path: String,
    pub code: &'static str,
    pub message: String,
}

impl FieldError {
    pub fn new(path: impl Into<String>, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            code,
            message: message.into(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct Problem {
    #[serde(skip)]
    pub status: StatusCode,
    /// A stable, machine-readable code, e.g. `validation`, `transition_not_allowed`.
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub errors: Vec<FieldError>,
}

impl Problem {
    pub fn new(status: StatusCode, kind: &'static str, title: impl Into<String>) -> Self {
        Self {
            status,
            kind,
            title: title.into(),
            detail: None,
            errors: Vec::new(),
        }
    }
    pub fn detail(mut self, d: impl Into<String>) -> Self {
        self.detail = Some(d.into());
        self
    }
    pub fn not_found(what: &str) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            "not_found",
            format!("{what} not found"),
        )
    }
    pub fn bad_request(msg: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "bad_request", msg)
    }
    pub fn conflict(kind: &'static str, msg: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, kind, msg)
    }
    pub fn validation(errors: Vec<FieldError>) -> Self {
        let mut p = Self::new(
            StatusCode::UNPROCESSABLE_ENTITY,
            "validation",
            "Some values need fixing",
        );
        p.errors = errors;
        p
    }
    /// `Ok(())` when there are no errors, otherwise a validation problem.
    pub fn from_errors(errors: Vec<FieldError>) -> Result<(), Problem> {
        if errors.is_empty() {
            Ok(())
        } else {
            Err(Self::validation(errors))
        }
    }
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.title, self.kind)
    }
}

impl std::error::Error for Problem {}

impl From<sqlx::Error> for Problem {
    fn from(e: sqlx::Error) -> Self {
        if let sqlx::Error::Database(db) = &e
            && db.code().as_deref() == Some("23505")
        {
            return Problem::conflict("conflict", "That already exists").detail(db.message());
        }
        // The public edition: every connection in use for as long as a request waits.
        #[cfg(not(feature = "manage"))]
        if crate::public::busy(&e) {
            tracing::warn!("content: every database connection is in use");
            return Problem::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "busy",
                "The site is busy. Wait a little and try again.",
            );
        }
        tracing::error!(error = %e, "content: database error");
        Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Something went wrong on our side",
        )
    }
}

impl From<serde_json::Error> for Problem {
    fn from(e: serde_json::Error) -> Self {
        tracing::error!(error = %e, "content: stored JSON did not match the schema");
        Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Stored data could not be read",
        )
    }
}

impl IntoResponse for Problem {
    fn into_response(self) -> Response {
        let status = self.status;
        let mut res = (status, Json(self)).into_response();
        res.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/problem+json"),
        );
        res
    }
}

pub type Result<T, E = Problem> = std::result::Result<T, E>;
