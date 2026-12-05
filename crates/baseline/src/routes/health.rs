//! `/healthz` (liveness, plain text) and `/healthz.json` (readiness: version,
//! git sha and a database round trip).
use crate::AppState;
use crate::manifest::{Kind, Route, Routes};
use axum::{Json, extract::State, http::StatusCode, routing::get};
use serde_json::{Value, json};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Set by build.rs from `BASELINE_GIT_SHA`, `CI_COMMIT_SHA` or `git rev-parse`.
const BUILD_GIT_SHA: &str = env!("BASELINE_GIT_SHA");

/// The build's git sha; if the build couldn't see one (e.g. a sandboxed
/// build), `BASELINE_GIT_SHA` at run time.
pub fn git_sha() -> &'static str {
    static SHA: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    SHA.get_or_init(|| match BUILD_GIT_SHA {
        "unknown" => std::env::var("BASELINE_GIT_SHA").unwrap_or_else(|_| "unknown".into()),
        sha => sha.to_owned(),
    })
}

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/healthz",
            kind: Kind::Text,
            ..Route::GET
        },
        get(|| async { "ok" }),
    )
    .add(
        Route {
            path: "/healthz.json",
            kind: Kind::Json,
            ..Route::GET
        },
        get(healthz_json),
    )
}

async fn healthz_json(State(state): State<AppState>) -> (StatusCode, Json<Value>) {
    let db = crate::timing::db(sqlx::query_scalar::<_, i32>("SELECT 1").fetch_one(&state.db)).await;
    let (status, db) = match db {
        Ok(_) => (StatusCode::OK, "ok"),
        Err(_) => (StatusCode::SERVICE_UNAVAILABLE, "unavailable"),
    };
    (
        status,
        Json(json!({
            "status": if status.is_success() { "ok" } else { "degraded" },
            "version": VERSION,
            "git_sha": git_sha(),
            "db": db,
        })),
    )
}
