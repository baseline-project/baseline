use crate::AppState;
use crate::manifest::{Route, Routes};
use axum::{Router, middleware};

pub mod auth;
pub mod content;
pub mod health;
pub mod kit;

/// Every module's routes. Add yours here: `let r = my_module::routes(r);`.
/// See `crate::manifest` and docs/performance.md.
pub fn register(r: Routes) -> Routes {
    let r = health::routes(r);
    let r = kit::routes(r);
    let r = auth::routes(r);
    let r = crate::admin::routes(r);
    let r = crate::media::routes(r);
    let r = crate::theme::site_building_routes(r);
    let r = crate::forms::routes(r);
    let r = content::routes(r);
    let r = crate::content::views::routes(r);
    let r = crate::content::translate_api::routes(r);
    let r = crate::agents::api::routes(r);
    let r = crate::import::api::routes(r);
    let r = crate::checks::traffic::routes(r);
    let r = crate::sites::admin::routes(r);
    let r = crate::sites::api::routes(r);
    let r = crate::search::terms::routes(r);
    let r = crate::configsync::api::routes(r);
    let r = crate::backups::api::routes(r);
    let r = crate::scim::routes(r);
    let r = crate::scim::admin::routes(r);
    let r = crate::extensions::api::routes(r);
    let r = crate::extensions::tools::routes(r);
    let r = crate::extensions::settings::routes(r);
    let r = crate::extensions::admin::routes(r);
    let r = crate::extensions::admin_registry::routes(r);
    crate::mcp::routes(r)
}

/// The route manifest, as `baseline routes` prints it.
pub fn manifest() -> Vec<Route> {
    register(Routes::new()).into_list()
}

pub fn router(state: AppState) -> Router {
    // The agent gate on every route, and in-process dispatch for MCP (see crate::mcp).
    let routes = register(Routes::new())
        .into_router()
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::checks::traffic::record,
        ));
    // Outside everything but timing: the site for the request's host (see crate::sites).
    crate::mcp::wire(routes, state.clone())
        .layer(middleware::from_fn_with_state(
            state,
            crate::sites::middleware,
        ))
        .layer(middleware::from_fn(theme_scope))
        .layer(middleware::from_fn(crate::timing::server_timing))
}

/// Room for the signed-in person's Theme choice, which the kit draws as `data-theme` on `<html>`
/// (see `baseline_ui::theme`). Set where the session is looked up.
async fn theme_scope(
    req: axum::extract::Request,
    next: middleware::Next,
) -> axum::response::Response {
    baseline_ui::theme::scope(next.run(req)).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::manifest::{Auth, Method};
    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use tower::ServiceExt;

    /// With `DATABASE_URL`, a fresh migrated database of this test's own (`db::test_database`);
    /// without, a pool that never connects.
    async fn state() -> AppState {
        let url = std::env::var("DATABASE_URL")
            .unwrap_or_else(|_| "postgres://nobody@127.0.0.1:1/none".into());
        let db = if std::env::var("DATABASE_URL").is_ok() {
            crate::db::test_database().await
        } else {
            sqlx::postgres::PgPoolOptions::new()
                .acquire_timeout(std::time::Duration::from_secs(2))
                .connect_lazy(&url)
                .unwrap()
        };
        AppState {
            db,
            config: std::sync::Arc::new(crate::Config {
                bind: "127.0.0.1:0".into(),
                database_url: url,
                origin: "http://localhost".into(),
                allow_unsigned_extensions: false,
            }),
            auth: crate::auth::AuthState::for_tests("http://localhost"),
        }
    }

    fn crate_src_dir() -> std::path::PathBuf {
        let mut dir = std::env::var_os("CARGO_MANIFEST_DIR")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| std::env::current_dir().unwrap());
        loop {
            for cand in [dir.join("src"), dir.join("crates/baseline/src")] {
                if cand.join("manifest.rs").is_file() {
                    return cand;
                }
            }
            assert!(dir.pop(), "can't find crates/baseline/src");
        }
    }

    /// Routes may only be mounted through `manifest::Routes::add`, so the load
    /// test, axe and Lighthouse see every one. Escape hatch for a genuine
    /// exception: put `manifest: exempt` and the reason on the same line.
    #[test]
    fn every_route_is_registered() {
        // Resolved at run time: corgi's cache rejects build-time paths.
        let src = crate_src_dir();
        let mut bad = Vec::new();
        let mut stack = vec![src.clone()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    stack.push(path);
                    continue;
                }
                if path.extension().is_none_or(|e| e != "rs") || path.ends_with("manifest.rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&path).unwrap();
                for (i, line) in text.lines().enumerate() {
                    if line.trim() == "#[cfg(test)]" {
                        break; // test routers are fine
                    }
                    let code = line.split("//").next().unwrap_or("");
                    // Written without the leading dot so this file doesn't match itself.
                    let mounts = [
                        "route(",
                        "route_service(",
                        "nest(",
                        "nest_service(",
                        "merge(",
                        "fallback_service(",
                    ];
                    let mounts_here = mounts.iter().any(|m| code.contains(&format!(".{m}")));
                    if mounts_here && !line.contains("manifest: exempt") {
                        bad.push(format!(
                            "{}:{}: {}",
                            path.strip_prefix(&src).unwrap().display(),
                            i + 1,
                            line.trim()
                        ));
                    }
                }
            }
        }
        assert!(
            bad.is_empty(),
            "mount routes with manifest::Routes::add so they are registered (see docs/performance.md):\n{}",
            bad.join("\n")
        );
    }

    /// Every registered route answers its sample request (not 404/405), and
    /// public ones answer with their expected status when the DB is up.
    #[tokio::test]
    async fn every_registered_route_answers() {
        let have_db = std::env::var("DATABASE_URL").is_ok();
        let st = state().await;
        // The public site's pages (`/`, `/{*path}`) exist only once the reference site is
        // seeded; before that a 404 from them is the right answer, not a missing mount.
        let seeded = have_db
            && sqlx::query_scalar::<_, bool>("SELECT EXISTS (SELECT 1 FROM site)")
                .fetch_one(&st.db)
                .await
                .unwrap_or(false);
        // Sample requests to sign-in and reset count as failures; without this, repeated
        // runs against the same database hit the throttle (429) instead of the route.
        if have_db {
            let _ = sqlx::query("DELETE FROM auth_throttle")
                .execute(&st.db)
                .await;
        }
        let app = router(st);
        for route in manifest() {
            let needs_seed = route.path == "/" || route.path.contains("{*");
            if needs_seed && !seeded {
                continue;
            }
            let method = match route.method {
                Method::Get => "GET",
                Method::Post => "POST",
                Method::Put => "PUT",
                Method::Patch => "PATCH",
                Method::Delete => "DELETE",
            };
            let mut req = Request::builder().method(method).uri(route.sample_path());
            if let Some(b) = route.body {
                req = req.header("content-type", b.content_type);
            }
            let body = route.body.map(|b| Body::from(b.data)).unwrap_or_default();
            let res = app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
            assert!(
                res.status() != StatusCode::NOT_FOUND
                    && res.status() != StatusCode::METHOD_NOT_ALLOWED,
                "{method} {} answered {}: registered but not mounted with that method",
                route.path,
                res.status()
            );
            assert!(res.headers().contains_key("server-timing"));
            if have_db && route.auth == Auth::Public {
                assert_eq!(
                    res.status().as_u16(),
                    route.expect_status,
                    "{method} {}",
                    route.path
                );
            }
        }
    }

    #[tokio::test]
    async fn not_found_carries_server_timing() {
        let res = router(state().await)
            .oneshot(Request::get("/no-such-page").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
        assert!(res.headers().contains_key("server-timing"));
    }

    #[test]
    fn manifest_serializes() {
        let json = serde_json::to_value(manifest()).unwrap();
        let first = &json[0];
        assert_eq!(first["path"], "/healthz");
        assert_eq!(first["sample_path"], "/healthz");
        assert_eq!(first["method"], "GET");
    }
}
