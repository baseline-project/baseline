use crate::AppState;
use axum::{Router, middleware, routing::get};

pub fn router(state: AppState) -> Router {
    Router::new()
        .route("/healthz", get(|| async { "ok" }))
        .layer(middleware::from_fn(crate::timing::server_timing))
        .with_state(state)
}
