//! The manage build's router (`router`, `register`). The public edition has its own
//! (`crate::public::router`), built from the public routes only.
#[cfg(feature = "manage")]
use crate::AppState;
#[cfg(feature = "manage")]
use crate::manifest::{Route, Routes};
#[cfg(feature = "manage")]
use axum::{Router, middleware};

#[cfg(feature = "manage")]
pub mod auth;
#[cfg(feature = "manage")]
pub mod content;
pub mod feeds;
pub mod guard;
pub mod health;
#[cfg(feature = "manage")]
pub mod kit;

#[cfg(feature = "manage")]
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
    let r = feeds::routes(r);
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
    let r = crate::extensions::pages::routes(r);
    crate::mcp::routes(r)
}

#[cfg(feature = "manage")]
/// The route manifest, as `baseline routes` prints it.
pub fn manifest() -> Vec<Route> {
    register(Routes::new()).into_list()
}

#[cfg(feature = "manage")]
pub fn router(state: AppState) -> Router {
    // The agent gate on every route, and in-process dispatch for MCP (see crate::mcp).
    let routes = register(Routes::new())
        .into_router()
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::checks::traffic::record,
        ));
    // Outside everything but timing: the site for the request's host (see crate::sites).
    // The security layer sits outside the site lookup: a refused request costs no query, and
    // every answer, whoever made it, carries the security headers (see `guard`).
    crate::mcp::wire(routes, state.clone())
        .layer(middleware::from_fn_with_state(
            state.clone(),
            crate::sites::middleware,
        ))
        .layer(middleware::from_fn_with_state(state, guard::guard))
        .layer(middleware::from_fn(theme_scope))
        .layer(middleware::from_fn(crate::timing::server_timing))
}

#[cfg(feature = "manage")]
/// Room for the signed-in person's Theme choice, which the kit draws as `data-theme` on `<html>`
/// (see `baseline_ui::theme`). Set where the session is looked up.
async fn theme_scope(
    req: axum::extract::Request,
    next: middleware::Next,
) -> axum::response::Response {
    baseline_ui::theme::scope(next.run(req)).await
}

#[cfg(all(test, feature = "manage"))]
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
                    if line.trim() == "#[cfg(test)]" || line.trim().starts_with("#[cfg(all(test") {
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
        // The public site's pages (`/`, `/{*path}`) and its feeds exist only once the reference
        // site is seeded; before that a 404 from them is the right answer, not a missing mount.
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
            let needs_seed = route.path == "/"
                || route.path.contains("{*")
                || matches!(route.path, "/sitemap.xml" | "/rss.xml");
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

    /// Every answer carries the security headers, whoever made it (here, the 404).
    #[tokio::test]
    async fn every_answer_carries_the_security_headers() {
        let res = router(state().await)
            .oneshot(Request::get("/no-such-page").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let h = res.headers();
        let csp = h["content-security-policy"].to_str().unwrap();
        assert!(csp.contains("script-src 'self' 'sha256-"), "{csp}");
        assert!(!csp.contains("script-src 'self' 'unsafe-inline'"));
        assert!(csp.contains("frame-ancestors 'self'"));
        assert_eq!(h["x-content-type-options"], "nosniff");
        assert_eq!(h["x-frame-options"], "SAMEORIGIN");
        assert_eq!(h["referrer-policy"], "strict-origin-when-cross-origin");
        assert!(h.contains_key("permissions-policy"));
        // http://localhost: no HSTS. An https origin sends it (`guard::Headers::new`).
        assert!(!h.contains_key("strict-transport-security"));
    }

    /// A change that carries the session cookie from another site's page is refused before
    /// any handler runs, whatever the route and body: JSON, a form, or a multipart upload.
    #[tokio::test]
    async fn cross_site_changes_with_a_session_are_refused() {
        let app = router(state().await);
        for (path, content_type) in [
            ("/api/v1/content", "application/json"),
            ("/api/v1/content", "text/plain"),
            ("/admin/media/upload", "multipart/form-data; boundary=x"),
            ("/admin/content/bulk", "application/x-www-form-urlencoded"),
            ("/api/v1/auth/sign-out", "text/plain"),
        ] {
            for (name, value) in [
                ("origin", "https://evil.example"),
                ("sec-fetch-site", "cross-site"),
                ("origin", "null"),
            ] {
                let res = app
                    .clone()
                    .oneshot(
                        Request::post(path)
                            .header("cookie", "baseline_session=anything")
                            .header("content-type", content_type)
                            .header(name, value)
                            .body(Body::empty())
                            .unwrap(),
                    )
                    .await
                    .unwrap();
                assert_eq!(
                    res.status(),
                    StatusCode::FORBIDDEN,
                    "{path} {name}: {value}"
                );
                assert!(res.headers().contains_key("content-security-policy"));
            }
        }
        // Our own pages get through to the handler (which here has no session to find).
        let res = app
            .oneshot(
                Request::post("/api/v1/auth/sign-out")
                    .header("cookie", "baseline_session=anything")
                    .header("origin", "http://localhost")
                    .header("sec-fetch-site", "same-origin")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_ne!(res.status(), StatusCode::FORBIDDEN);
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
