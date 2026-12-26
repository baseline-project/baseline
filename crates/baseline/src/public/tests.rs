//! The public edition's proofs that run in-process (`cargo test -p baseline
//! --no-default-features`). The binary-level ones are scripts/public-edition-binary.sh (no
//! admin or write code in the binary) and crates/baseline-public/tests/live.rs (the running
//! binary against a seeded database).
use super::*;
use crate::manifest::{Auth, Method};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use tower::ServiceExt;

/// Paths the public edition must never answer: the admin, sign-in, provisioning, agents and
/// every other way in or way to change something in the manage build.
const FORBIDDEN: &[&str] = &[
    "/admin",
    "/api",
    "/mcp",
    "/scim",
    "/sign-in",
    "/sign-out",
    "/invite",
    "/reset",
    "/install",
    "/x/",
    "/oauth",
    "/.well-known",
    "/sso",
    "/beacon",
    "/forms",
    "/static/admin",
    "/_kit",
    "/offline",
];

/// The one route that may take a body: MCP's JSON-RPC.
const THE_ONE_POST: (Method, &str) = (Method::Post, "/mcp");

/// Read tools only, by name. A tool not listed here fails [`mcp_lists_only_read_tools`].
const READ_TOOLS: &[&str] = &["search", "get_page", "list_sections", "list_media"];

fn under(path: &str, prefix: &str) -> bool {
    path == prefix
        || path.starts_with(&format!("{}/", prefix.trim_end_matches('/')))
        || (prefix.ends_with('/') && path.starts_with(prefix))
}

/// The route-table proof: GET and HEAD only (one POST, MCP's), nothing under a manage path
/// but the public API and MCP, and nothing that needs anyone signed in.
#[test]
fn the_route_table_is_read_only_and_public() {
    let routes = manifest();
    assert!(!routes.is_empty());
    let mut posts = Vec::new();
    for r in &routes {
        match r.method {
            Method::Get => {}
            Method::Post if (r.method, r.path) == THE_ONE_POST => posts.push(r.path),
            m => panic!(
                "{m:?} {}: the public edition answers GET and HEAD only",
                r.path
            ),
        }
        assert_eq!(r.auth, Auth::Public, "{} needs {:?}", r.path, r.auth);
        let allowed = (r.method, r.path) == THE_ONE_POST || under(r.path, api::PREFIX);
        if !allowed {
            for p in FORBIDDEN {
                assert!(
                    !under(r.path, p),
                    "{:?} {} is under {p}, which the public edition must not answer",
                    r.method,
                    r.path
                );
            }
        }
    }
    assert_eq!(posts, ["/mcp"], "exactly one POST: MCP's");
    // What it must answer.
    for want in [
        "/",
        "/{*path}",
        "/search",
        "/healthz",
        "/media/{*key}",
        "/site-theme/{hash}/{*file}",
        "/sitemap.xml",
        "/rss.xml",
    ] {
        assert!(routes.iter().any(|r| r.path == want), "{want} is missing");
    }
}

/// The route-table check itself catches what it should.
#[test]
fn the_route_table_check_catches_manage_paths() {
    assert!(under("/admin/content", "/admin"));
    assert!(under("/admin", "/admin"));
    assert!(!under("/administrators-guide", "/admin"));
    assert!(under("/x/hello/page", "/x/"));
    assert!(under("/api/v1/content", "/api"));
    assert!(under("/api/public/v1/pages", api::PREFIX));
    assert!(!under("/api/v1/content", api::PREFIX));
}

#[test]
fn mcp_lists_only_read_tools() {
    let list = mcp::tool_list();
    let tools = list["tools"].as_array().unwrap();
    assert_eq!(tools.len(), READ_TOOLS.len());
    for t in tools {
        let name = t["name"].as_str().unwrap();
        assert!(READ_TOOLS.contains(&name), "{name} is not a read tool");
        assert_eq!(t["annotations"]["readOnlyHint"], true, "{name}");
        assert_eq!(t["annotations"]["destructiveHint"], false, "{name}");
        assert_eq!(t["inputSchema"]["type"], "object", "{name}");
    }
}

#[test]
fn the_schema_version_is_the_newest_migration() {
    let newest = sqlx::migrate!("./migrations")
        .iter()
        .map(|m| m.version)
        .max()
        .unwrap();
    assert_eq!(SCHEMA_VERSION, newest);
}

// ---- Against a database --------------------------------------------------------------------

/// The public box's own address in these tests; the seeded site's is https://portalder.gov.
const ORIGIN: &str = "https://www.public.example";

fn config(url: &str) -> Config {
    Config {
        bind: "127.0.0.1:0".into(),
        database_url: url.into(),
        origin: ORIGIN.into(),
        allow_unsigned_extensions: false,
    }
}

/// A fresh migrated database with one site and some published pages, the admin pool on it,
/// and its URL.
async fn seeded() -> (PgPool, String) {
    let db = crate::db::test_database().await;
    let name: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(&db)
        .await
        .unwrap();
    let base = std::env::var("DATABASE_URL").unwrap();
    let url = match base.rsplit_once('/') {
        Some((head, _)) => format!("{head}/{name}"),
        None => unreachable!(),
    };
    crate::content::seed::seed_items(&db, 240, &[uuid::Uuid::nil()], "pub")
        .await
        .unwrap();
    (db, url)
}

async fn public_app(url: &str, limits: limits::Limits) -> Router {
    let db = connect(url).await.unwrap();
    crate::settings::runtime::refresh(&db).await;
    crate::sites::set_public_origin(ORIGIN);
    router(
        AppState {
            db,
            config: Arc::new(config(url)),
        },
        limits,
    )
}

async fn send(app: &Router, req: Request<Body>) -> axum::response::Response {
    app.clone().oneshot(req).await.unwrap()
}

fn get(uri: &str) -> Request<Body> {
    Request::get(uri).body(Body::empty()).unwrap()
}

fn mcp_post(body: &str) -> Request<Body> {
    Request::post("/mcp")
        .header("content-type", "application/json")
        .header("host", "www.public.example")
        .header("accept", "application/json, text/event-stream")
        .body(Body::from(body.to_owned()))
        .unwrap()
}

async fn json_of(res: axum::response::Response) -> serde_json::Value {
    let bytes = axum::body::to_bytes(res.into_body(), 4 << 20)
        .await
        .unwrap();
    serde_json::from_slice(&bytes).unwrap()
}

#[tokio::test]
async fn its_connections_refuse_writes_even_for_a_role_that_could() {
    let (_admin, url) = seeded().await;
    // DATABASE_URL's role may write; the pool's connections may not.
    let db = connect(&url).await.unwrap();
    let ro: String = sqlx::query_scalar("SHOW default_transaction_read_only")
        .fetch_one(&db)
        .await
        .unwrap();
    assert_eq!(ro, "on");
    let err = sqlx::query(
        "INSERT INTO site (id, name, origin) VALUES (gen_random_uuid(), 'x', 'https://x.example')",
    )
    .execute(&db)
    .await
    .unwrap_err();
    assert!(err.to_string().contains("read-only"), "{err}");
    let err = sqlx::query("UPDATE redirect SET hits = hits + 1")
        .execute(&db)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("read-only"), "{err}");
    let err = sqlx::query("CREATE TEMPORARY TABLE t (x int)")
        .execute(&db)
        .await
        .unwrap_err();
    assert!(err.to_string().contains("read-only"), "{err}");
}

#[tokio::test]
async fn it_starts_only_on_its_own_schema_version() {
    let (admin, url) = seeded().await;
    let db = connect(&url).await.unwrap();
    check_schema(&db).await.unwrap();
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
         VALUES ($1, 'from a later release', true, '\\x00', 0)",
    )
    .bind(SCHEMA_VERSION + 1)
    .execute(&admin)
    .await
    .unwrap();
    let err = check_schema(&db).await.unwrap_err();
    assert_eq!(
        err.downcast_ref::<SchemaError>(),
        Some(&SchemaError::Mismatch {
            database: SCHEMA_VERSION + 1,
            build: SCHEMA_VERSION
        })
    );
    // And it said so without writing anything.
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = $1")
        .bind(SCHEMA_VERSION + 1)
        .execute(&admin)
        .await
        .unwrap();
}

/// Pages, search, the API and MCP all answer on a read-only connection, set no cookie and
/// carry the security headers; writes answer 404 or 405.
#[tokio::test]
async fn it_serves_reads_and_refuses_writes_without_cookies() {
    let (admin, url) = seeded().await;
    let path: String = sqlx::query_scalar(
        "SELECT path FROM content_item WHERE published_revision_id IS NOT NULL ORDER BY path LIMIT 1",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO redirect (id, site_id, from_path, to_path, status_code, created_by)
         SELECT gen_random_uuid(), id, '/old-address', $1, 301, gen_random_uuid() FROM site",
    )
    .bind(&path)
    .execute(&admin)
    .await
    .unwrap();
    let app = public_app(&url, limits::Limits::default()).await;
    // A redirect, on a read-only connection: followed, not counted.
    let res = send(&app, get("/old-address")).await;
    assert_eq!(res.status(), 301);
    assert_eq!(res.headers()["location"], path.as_str());
    let hits: i64 =
        sqlx::query_scalar("SELECT hits FROM redirect WHERE from_path = '/old-address'")
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(hits, 0);
    for uri in [
        "/sitemap.xml".to_owned(),
        "/rss.xml".to_owned(),
        path.clone(),
        "/no-such-page".to_owned(),
        "/search?q=seeded".to_owned(),
        "/healthz".to_owned(),
        "/api/public/v1/pages".to_owned(),
        format!("/api/public/v1/page?path={path}"),
        format!("/api/public/v1/sections?path={path}"),
        "/api/public/v1/media".to_owned(),
        "/api/public/v1/search?q=seeded".to_owned(),
    ] {
        let res = send(&app, get(&uri)).await;
        assert!(
            res.status() == StatusCode::OK || (uri == "/no-such-page" && res.status() == 404),
            "{uri}: {}",
            res.status()
        );
        assert!(!res.headers().contains_key("set-cookie"), "{uri}");
        assert!(
            res.headers().contains_key("content-security-policy"),
            "{uri}"
        );
        assert_eq!(res.headers()["x-content-type-options"], "nosniff", "{uri}");
        let head = send(
            &app,
            Request::head(uri.as_str()).body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(head.status(), res.status(), "HEAD {uri}");
    }
    // The feeds: drawn (nothing kept them yet), not stored, and 304 on a match.
    let res = send(&app, get("/sitemap.xml")).await;
    let etag = res.headers()["etag"].clone();
    let res = send(
        &app,
        Request::get("/sitemap.xml")
            .header("if-none-match", etag)
            .body(Body::empty())
            .unwrap(),
    )
    .await;
    assert_eq!(res.status(), 304);
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM feed_cache")
        .fetch_one(&admin)
        .await
        .unwrap();
    assert_eq!(kept, 0);
    // The page was a cache miss: it drew on a read-only connection and nothing was stored.
    let stored: i64 = sqlx::query_scalar("SELECT count(*) FROM rendered_page")
        .fetch_one(&admin)
        .await
        .unwrap();
    assert_eq!(stored, 0);
    for method in ["POST", "PUT", "PATCH", "DELETE"] {
        for uri in [
            path.as_str(),
            "/",
            "/search",
            "/api/public/v1/pages",
            "/admin",
        ] {
            let res = send(
                &app,
                Request::builder()
                    .method(method)
                    .uri(uri)
                    .body(Body::empty())
                    .unwrap(),
            )
            .await;
            assert!(
                matches!(res.status().as_u16(), 404 | 405),
                "{method} {uri}: {}",
                res.status()
            );
        }
    }
    // A manage path answers as an unknown page does.
    assert_eq!(send(&app, get("/admin")).await.status(), 404);
    assert_eq!(send(&app, get("/sign-in")).await.status(), 404);
    assert_eq!(send(&app, get("/api/v1/content")).await.status(), 404);
}

#[tokio::test]
async fn the_api_returns_what_readers_see_and_no_more() {
    let (admin, url) = seeded().await;
    let (path, id): (String, uuid::Uuid) = sqlx::query_as(
        "SELECT path, id FROM content_item WHERE published_revision_id IS NOT NULL ORDER BY path LIMIT 1",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    let draft: String = sqlx::query_scalar(
        "SELECT path FROM content_item WHERE published_revision_id IS NULL ORDER BY path LIMIT 1",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    let app = public_app(&url, limits::Limits::default()).await;
    let page = json_of(send(&app, get(&format!("/api/public/v1/page?path={path}"))).await).await;
    assert_eq!(page["path"], path.as_str());
    assert!(page["title"].as_str().unwrap().starts_with("Seeded item"));
    for hidden in [
        "id",
        "status",
        "created_by",
        "updated_by",
        "revision",
        "author",
        "email",
    ] {
        assert!(page.get(hidden).is_none(), "{hidden} in {page}");
    }
    assert!(
        !page.to_string().contains(&id.to_string()),
        "the item id leaked"
    );
    let res = send(&app, get(&format!("/api/public/v1/page?path={draft}"))).await;
    assert_eq!(res.status(), 404, "a draft is not there");
    // Result size: at most 50 a page, whatever is asked; then a cursor.
    let list = json_of(send(&app, get("/api/public/v1/pages?limit=500")).await).await;
    let items = list["items"].as_array().unwrap();
    assert_eq!(items.len(), 50, "240 seeded, 60 published: one page of 50");
    assert!(list["next"].is_string());
    let list = json_of(send(&app, get("/api/public/v1/pages?limit=7")).await).await;
    assert_eq!(list["items"].as_array().unwrap().len(), 7);
    let next = list["next"].as_str().unwrap();
    let more = json_of(
        send(
            &app,
            get(&format!(
                "/api/public/v1/pages?limit=7&cursor={}",
                crate::content::html::enc(next)
            )),
        )
        .await,
    )
    .await;
    assert!(more["items"][0]["path"].as_str().unwrap() > next);
    assert_eq!(read::clamp_limit(Some(500)), limits::MAX_LIMIT);
    assert_eq!(read::clamp_limit(Some(0)), 1);
}

#[tokio::test]
async fn mcp_is_stateless_and_reads() {
    let (admin, url) = seeded().await;
    let path: String = sqlx::query_scalar(
        "SELECT path FROM content_item WHERE published_revision_id IS NOT NULL ORDER BY path LIMIT 1",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    let app = public_app(&url, limits::Limits::default()).await;
    let res = send(
        &app,
        mcp_post(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#),
    )
    .await;
    assert_eq!(res.status(), 200);
    assert!(!res.headers().contains_key("mcp-session-id"));
    assert!(!res.headers().contains_key("set-cookie"));
    let init = json_of(res).await;
    assert_eq!(init["result"]["protocolVersion"], "2025-06-18");
    assert_eq!(
        init["result"]["capabilities"]["tools"]["listChanged"],
        false
    );
    // A notification: 202, nothing said.
    let res = send(
        &app,
        mcp_post(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#),
    )
    .await;
    assert_eq!(res.status(), 202);
    // The tools, as listed over the wire: read tools only.
    let list = json_of(send(&app, mcp_post(mcp::SAMPLE)).await).await;
    let names: Vec<&str> = list["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, READ_TOOLS);
    let call = |name: &str, args: serde_json::Value| {
        mcp_post(
            &serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":args}})
                .to_string(),
        )
    };
    let got = json_of(send(&app, call("get_page", serde_json::json!({"path": path}))).await).await;
    assert_eq!(got["result"]["isError"], false, "{got}");
    assert_eq!(got["result"]["structuredContent"]["path"], path.as_str());
    let got =
        json_of(send(&app, call("search", serde_json::json!({"query": "seeded"}))).await).await;
    assert_eq!(got["result"]["isError"], false, "{got}");
    let got = json_of(send(&app, call("list_media", serde_json::json!({}))).await).await;
    assert_eq!(got["result"]["isError"], false, "{got}");
    let got = json_of(
        send(
            &app,
            call("list_sections", serde_json::json!({"path": path})),
        )
        .await,
    )
    .await;
    assert_eq!(got["result"]["isError"], false, "{got}");
    // A write tool from the manage build is not there.
    for name in [
        "content.create",
        "content.save",
        "content.transition",
        "media.delete",
    ] {
        let got = json_of(send(&app, call(name, serde_json::json!({}))).await).await;
        assert_eq!(got["error"]["code"], -32602, "{name}: {got}");
    }
    // Nor are other methods.
    let got = json_of(
        send(
            &app,
            mcp_post(r#"{"jsonrpc":"2.0","id":3,"method":"prompts/list"}"#),
        )
        .await,
    )
    .await;
    assert_eq!(got["error"]["code"], -32601);
    // GET /mcp offers no stream.
    assert_ne!(send(&app, get("/mcp")).await.status(), 200);
}

#[tokio::test]
async fn limits_hold() {
    let (_admin, url) = seeded().await;
    // Rates: 2 a minute each, so the third is refused.
    let app = public_app(&url, limits::Limits::new(2, 2, 2, true)).await;
    let from = |mut req: Request<Body>, ip: &str| {
        req.headers_mut()
            .insert("x-forwarded-for", ip.parse().unwrap());
        req
    };
    for (what, make) in [
        (
            "search",
            &(|| get("/search?q=seeded")) as &dyn Fn() -> Request<Body>,
        ),
        ("api", &|| get("/api/public/v1/pages")),
        ("api search", &|| get("/api/public/v1/search?q=x")),
        ("mcp", &|| mcp_post(mcp::SAMPLE)),
    ] {
        let ip = format!("203.0.113.{}", what.len());
        assert_eq!(send(&app, from(make(), &ip)).await.status(), 200, "{what}");
        assert_eq!(send(&app, from(make(), &ip)).await.status(), 200, "{what}");
        let res = send(&app, from(make(), &ip)).await;
        assert_eq!(res.status(), 429, "{what}");
        assert!(res.headers().contains_key("retry-after"), "{what}");
        // Another address is not held back.
        assert_eq!(
            send(&app, from(make(), "198.51.100.77")).await.status(),
            200,
            "{what}"
        );
    }
    let app = public_app(&url, limits::Limits::default()).await;
    // Query length.
    let long = "a".repeat(limits::MAX_QUERY + 1);
    assert_eq!(
        send(&app, get(&format!("/search?q={long}"))).await.status(),
        400
    );
    assert_eq!(
        send(&app, get(&format!("/api/public/v1/search?q={long}")))
            .await
            .status(),
        400
    );
    let got = json_of(
        send(
            &app,
            mcp_post(
                &serde_json::json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"search","arguments":{"query": long}}})
                    .to_string(),
            ),
        )
        .await,
    )
    .await;
    assert_eq!(got["result"]["isError"], true, "{got}");
    // MCP body size.
    let big = format!(
        r#"{{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{{"pad":"{}"}}}}"#,
        "x".repeat(limits::MCP_BODY_MAX)
    );
    assert_eq!(send(&app, mcp_post(&big)).await.status(), 413);
    // Result size: MCP's media list asks for 1,000 and gets at most 50 (and the schema says so).
    assert_eq!(
        mcp::tool_list()["tools"][3]["inputSchema"]["properties"]["limit"]["maximum"],
        limits::MAX_LIMIT
    );
}

/// An MCP tool call, whole.
const LIST_MEDIA: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"list_media","arguments":{}}}"#;

/// The content API, MCP and the site search share half of the server's database connections.
/// While those are all in use, a request to any of them waits a little and then answers 503
/// with `Retry-After`; the pages, the files, the sitemap, the feed and health answer as ever.
#[tokio::test]
async fn the_api_mcp_and_search_share_connections_and_pages_have_the_rest() {
    let (admin, url) = seeded().await;
    assert_eq!(
        limits::Limits::default().shared.size(),
        limits::SHARED_CONNECTIONS
    );
    assert_eq!(limits::SHARED_CONNECTIONS * 2, POOL_CONNECTIONS as usize);
    let path: String = sqlx::query_scalar(
        "SELECT path FROM content_item WHERE published_revision_id IS NOT NULL ORDER BY path LIMIT 1",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    // One at a time here, and a short wait.
    let mut l = limits::Limits::new(0, 0, 0, false);
    l.shared = limits::Shared::new(1, std::time::Duration::from_millis(40));
    let shared = l.shared.clone();
    let app = public_app(&url, l).await;
    let sharing: Vec<Box<dyn Fn() -> Request<Body>>> = vec![
        Box::new(|| get("/api/public/v1/pages")),
        Box::new({
            let path = path.clone();
            move || get(&format!("/api/public/v1/page?path={path}"))
        }),
        Box::new({
            let path = path.clone();
            move || get(&format!("/api/public/v1/sections?path={path}"))
        }),
        Box::new(|| get("/api/public/v1/media")),
        Box::new(|| get("/api/public/v1/search?q=seeded")),
        Box::new(|| mcp_post(LIST_MEDIA)),
        Box::new(|| get("/search?q=seeded")),
    ];
    let own = [
        path.as_str(),
        "/sitemap.xml",
        "/rss.xml",
        "/media/placeholder/3x2.svg",
        "/healthz",
    ];
    for make in &sharing {
        let req = make();
        let what = req.uri().to_string();
        assert_eq!(send(&app, req).await.status(), 200, "{what}");
    }

    // The one turn is taken.
    let turn = shared.turn().await.expect("the turn is free");
    for make in &sharing {
        let req = make();
        let what = req.uri().to_string();
        let res = send(&app, req).await;
        assert_eq!(res.status(), 503, "{what}");
        assert_eq!(
            res.headers()["retry-after"],
            limits::RETRY_AFTER.to_string().as_str(),
            "{what}"
        );
        assert_eq!(res.headers()["cache-control"], "no-store", "{what}");
    }
    for p in own {
        assert_eq!(send(&app, get(p)).await.status(), 200, "{p}");
    }
    // So do the MCP requests that read nothing from the database.
    for body in [
        mcp::SAMPLE,
        r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
    ] {
        assert_eq!(send(&app, mcp_post(body)).await.status(), 200, "{body}");
    }
    assert_eq!(
        send(
            &app,
            mcp_post(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)
        )
        .await
        .status(),
        202
    );
    // Given back: they answer again.
    drop(turn);
    for make in &sharing {
        let req = make();
        let what = req.uri().to_string();
        assert_eq!(send(&app, req).await.status(), 200, "{what}");
    }

    // A request waits for a turn that comes free in time.
    let mut l = limits::Limits::new(0, 0, 0, false);
    l.shared = limits::Shared::new(1, std::time::Duration::from_secs(20));
    let shared = l.shared.clone();
    let app = public_app(&url, l).await;
    let turn = shared.turn().await.unwrap();
    let waiting = tokio::spawn({
        let app = app.clone();
        async move { send(&app, get("/api/public/v1/pages")).await.status() }
    });
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(!waiting.is_finished(), "it waits its turn");
    drop(turn);
    assert_eq!(waiting.await.unwrap(), 200);

    // Over its rate, a request is refused at once, turn or no turn.
    let mut l = limits::Limits::new(0, 1, 0, false);
    l.shared = limits::Shared::new(1, std::time::Duration::from_secs(20));
    let shared = l.shared.clone();
    let app = public_app(&url, l).await;
    assert_eq!(send(&app, get("/api/public/v1/pages")).await.status(), 200);
    let _turn = shared.turn().await.unwrap();
    assert_eq!(send(&app, get("/api/public/v1/pages")).await.status(), 429);
}

/// A request body that arrives as the test sends it: the sender, and the body to post.
fn body_in_parts() -> (tokio::sync::mpsc::Sender<&'static str>, Body) {
    let (tx, rx) = tokio::sync::mpsc::channel::<&'static str>(4);
    let parts = futures_util::stream::unfold(rx, |mut rx| async move {
        rx.recv()
            .await
            .map(|part| (Ok::<_, std::io::Error>(axum::body::Bytes::from(part)), rx))
    });
    (tx, Body::from_stream(parts))
}

fn mcp_post_body(body: Body) -> Request<Body> {
    Request::post("/mcp")
        .header("content-type", "application/json")
        .header("host", "www.public.example")
        .body(body)
        .unwrap()
}

/// MCP takes its shared connection once a request has been read. Requests to it that are
/// still arriving, more of them than there are shared connections, hold none: the site search,
/// the API and other MCP calls answer meanwhile, and each of those requests is answered when
/// the rest of it comes. One that has not arrived in the time it has answers 408.
#[tokio::test]
async fn mcp_takes_its_shared_connection_once_a_request_has_been_read() {
    let (_admin, url) = seeded().await;
    let mut l = limits::Limits::new(0, 0, 0, false);
    l.shared = limits::Shared::new(2, std::time::Duration::from_millis(40));
    l.mcp_body_wait = std::time::Duration::from_secs(30);
    let shared = l.shared.clone();
    let app = public_app(&url, l).await;

    // Five requests, each with the first half of a tool call sent and the rest to come.
    let (first, rest) = LIST_MEDIA.split_at(LIST_MEDIA.len() / 2);
    let mut arriving = Vec::new();
    for _ in 0..5 {
        let (tx, body) = body_in_parts();
        tx.send(first).await.unwrap();
        let answer = tokio::spawn({
            let app = app.clone();
            async move { send(&app, mcp_post_body(body)).await }
        });
        arriving.push((tx, answer));
    }
    tokio::time::sleep(std::time::Duration::from_millis(150)).await;
    assert!(
        arriving.iter().all(|(_, answer)| !answer.is_finished()),
        "each waits for the rest of its request"
    );
    // Both shared connections are free, and everything that shares them answers.
    for uri in [
        "/search?q=seeded",
        "/api/public/v1/pages",
        "/api/public/v1/media",
    ] {
        assert_eq!(send(&app, get(uri)).await.status(), 200, "{uri}");
    }
    assert_eq!(send(&app, mcp_post(LIST_MEDIA)).await.status(), 200);
    {
        let _one = shared.turn().await.expect("a shared connection is free");
        let _two = shared.turn().await.expect("and the other");
    }
    // The rest of each arrives: each is answered, as a tool call is.
    for (tx, answer) in arriving {
        tx.send(rest).await.unwrap();
        drop(tx);
        let res = answer.await.unwrap();
        assert_eq!(res.status(), 200);
        let got = json_of(res).await;
        assert_eq!(got["result"]["isError"], false, "{got}");
    }

    // A request that is read takes a shared connection for its tool call: with none free it
    // answers 503, and one that reads nothing still answers.
    let _one = shared.turn().await.unwrap();
    let _two = shared.turn().await.unwrap();
    let (tx, body) = body_in_parts();
    tx.send(LIST_MEDIA).await.unwrap();
    drop(tx);
    let res = send(&app, mcp_post_body(body)).await;
    assert_eq!(res.status(), 503);
    assert_eq!(
        res.headers()["retry-after"],
        limits::RETRY_AFTER.to_string().as_str()
    );
    assert_eq!(send(&app, mcp_post(mcp::SAMPLE)).await.status(), 200);

    // A body has a time to arrive in: past it the request answers 408, and one that is whole
    // in time is answered as ever. A body that says it is too long is refused unread.
    let mut l = limits::Limits::new(0, 0, 0, false);
    l.mcp_body_wait = std::time::Duration::from_millis(80);
    let app = public_app(&url, l).await;
    let (tx, body) = body_in_parts();
    tx.send(first).await.unwrap();
    let asked = std::time::Instant::now();
    let res = send(&app, mcp_post_body(body)).await;
    assert_eq!(res.status(), 408);
    assert!(asked.elapsed() < std::time::Duration::from_secs(5));
    drop(tx);
    let (tx, body) = body_in_parts();
    tx.send(first).await.unwrap();
    tx.send(rest).await.unwrap();
    drop(tx);
    assert_eq!(send(&app, mcp_post_body(body)).await.status(), 200);
    let (_tx, body) = body_in_parts();
    let mut req = mcp_post_body(body);
    req.headers_mut().insert(
        "content-length",
        (limits::MCP_BODY_MAX + 1).to_string().parse().unwrap(),
    );
    assert_eq!(send(&app, req).await.status(), 413);
    // A request not for this site is refused before any of its body is read.
    let (_tx, body) = body_in_parts();
    let mut req = mcp_post_body(body);
    req.headers_mut()
        .insert("host", "elsewhere.example".parse().unwrap());
    assert_eq!(send(&app, req).await.status(), 421);
}

/// A request that finds every database connection in use waits a little, then answers 503
/// with `Retry-After`: a page, the sitemap, the feed, the search, the API. When connections
/// are free again it is answered as ever.
#[tokio::test]
async fn a_page_that_finds_the_database_busy_answers_503() {
    let (admin, url) = seeded().await;
    let path: String = sqlx::query_scalar(
        "SELECT path FROM content_item WHERE published_revision_id IS NOT NULL ORDER BY path LIMIT 1",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    assert!(POOL_WAIT <= std::time::Duration::from_secs(2));
    // The server's pool, with a short wait here.
    let db = connect_waiting(&url, std::time::Duration::from_millis(150))
        .await
        .unwrap();
    crate::settings::runtime::refresh(&db).await;
    crate::sites::set_public_origin(ORIGIN);
    let app = router(
        AppState {
            db: db.clone(),
            config: Arc::new(config(&url)),
        },
        limits::Limits::new(0, 0, 0, false),
    );
    let asked = [
        path.clone(),
        "/sitemap.xml".to_owned(),
        "/rss.xml".to_owned(),
        "/search?q=seeded".to_owned(),
        "/api/public/v1/pages".to_owned(),
        format!("/api/public/v1/page?path={path}"),
    ];
    for uri in &asked {
        assert_eq!(send(&app, get(uri)).await.status(), 200, "{uri}");
    }

    // Every connection is taken.
    let mut held = Vec::new();
    for _ in 0..POOL_CONNECTIONS {
        held.push(db.acquire().await.unwrap());
    }
    for uri in &asked {
        let waited = std::time::Instant::now();
        let res = send(&app, get(uri)).await;
        assert_eq!(res.status(), 503, "{uri}");
        assert_eq!(
            res.headers()["retry-after"],
            limits::RETRY_AFTER.to_string().as_str(),
            "{uri}"
        );
        assert_eq!(res.headers()["cache-control"], "no-store", "{uri}");
        assert!(
            waited.elapsed() < std::time::Duration::from_secs(5),
            "{uri} waited {:?}",
            waited.elapsed()
        );
    }
    // What reads nothing answers as ever.
    assert_eq!(send(&app, get("/healthz")).await.status(), 200);

    // Free again.
    drop(held);
    for uri in &asked {
        assert_eq!(send(&app, get(uri)).await.status(), 200, "{uri}");
    }
}

/// Served over real connections (`crate::serve`), the limits per address count by the address
/// each connection came from, whatever the request says of itself; behind a proxy that is
/// trusted, by the address the proxy gives.
#[tokio::test]
async fn the_rate_limits_see_each_connections_address() {
    use crate::serve::ask;
    let (_admin, url) = seeded().await;
    let served = |limits: limits::Limits| {
        let url = url.clone();
        async move {
            let app = public_app(&url, limits).await;
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let addr = listener.local_addr().unwrap();
            let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
            let server = tokio::spawn(crate::serve::serve(listener, app, async move {
                let _ = stopped.await;
            }));
            (addr, stop, server)
        }
    };
    let pages = "GET /api/public/v1/pages HTTP/1.1\r\nHost: www.public.example";

    // Two a minute for the API. Every connection here comes from this machine's address.
    let (addr, stop, server) = served(limits::Limits::new(0, 2, 0, false)).await;
    assert_eq!(ask(addr, pages).await.0, 200);
    assert_eq!(ask(addr, pages).await.0, 200);
    assert_eq!(ask(addr, pages).await.0, 429);
    // Naming another address in a header changes nothing.
    let named = format!("{pages}\r\nX-Forwarded-For: 203.0.113.9");
    assert_eq!(ask(addr, &named).await.0, 429);
    // What is not the API's is not held to its rate.
    assert_eq!(ask(addr, "GET /healthz HTTP/1.1\r\nHost: x").await.0, 200);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();

    // Behind a trusted proxy: the address the proxy wrote, each with its own count.
    let (addr, stop, server) = served(limits::Limits::new(0, 2, 0, true)).await;
    let from = |ip: &str| format!("{pages}\r\nX-Forwarded-For: {ip}");
    assert_eq!(ask(addr, &from("203.0.113.9")).await.0, 200);
    assert_eq!(ask(addr, &from("203.0.113.9")).await.0, 200);
    assert_eq!(ask(addr, &from("203.0.113.9")).await.0, 429);
    assert_eq!(ask(addr, &from("203.0.113.10")).await.0, 200);
    stop.send(()).unwrap();
    server.await.unwrap().unwrap();
}

// ---- Red-team fixes: the live database, media, the role ------------------------------------

/// The server URL with no database in it: the server follows live.json.
fn server_url() -> String {
    let base = std::env::var("DATABASE_URL").unwrap();
    base.rsplit_once('/').unwrap().0.to_owned()
}

async fn named(db: &PgPool) -> String {
    sqlx::query_scalar("SELECT current_database()::text")
        .fetch_one(db)
        .await
        .unwrap()
}

fn write_live(dir: &std::path::Path, live: &str) {
    crate::snapshot::live::write(
        dir,
        &crate::snapshot::live::Live {
            live: live.to_owned(),
            previous: None,
            site: uuid::Uuid::nil(),
            sequence: 1,
            checksum: "0".repeat(64),
            changed_at: chrono::Utc::now(),
        },
    )
    .unwrap();
}

async fn where_to(app: &Router) -> String {
    let res = send(app, get("/where")).await;
    assert_eq!(res.status(), 301);
    res.headers()["location"].to_str().unwrap().to_owned()
}

/// RT-PUB-1: the server serves the database live.json names, moves to a new one on reload, and
/// closes the old one's connections once its requests are done.
#[tokio::test]
async fn it_follows_live_json_and_lets_go_of_the_old_database() {
    let (a, _) = seeded().await;
    let (b, _) = seeded().await;
    for (db, to) in [(&a, "/in-a"), (&b, "/in-b")] {
        sqlx::query(
            "INSERT INTO redirect (id, site_id, from_path, to_path, status_code, created_by)
             SELECT gen_random_uuid(), id, '/where', $1, 301, gen_random_uuid() FROM site",
        )
        .bind(to)
        .execute(db)
        .await
        .unwrap();
    }
    let (an, bn) = (named(&a).await, named(&b).await);
    let dir = std::env::temp_dir().join(format!("bl-live-{}", uuid::Uuid::now_v7().simple()));
    write_live(&dir, &an);

    // A DATABASE_URL that names another database than the live one is refused.
    let wrong = format!("{}/{bn}", server_url());
    assert!(
        Serving::open(config(&wrong), limits::Limits::default(), dir.clone())
            .await
            .is_err()
    );

    let serving = Serving::open(
        config(&server_url()),
        limits::Limits::default(),
        dir.clone(),
    )
    .await
    .unwrap();
    let app = serving.router();
    assert_eq!(serving.database(), an);
    assert_eq!(where_to(&app).await, "/in-a");
    let old = serving.db();
    // Nothing changed: nothing to do.
    assert!(!serving.reload().await.unwrap());

    write_live(&dir, &bn);
    assert!(serving.reload().await.unwrap());
    assert_eq!(serving.database(), bn);
    assert_eq!(where_to(&app).await, "/in-b");
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while !old.is_closed() {
        assert!(
            std::time::Instant::now() < deadline,
            "the old pool stays open"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // live.json naming a database that is not there: the current one stays.
    write_live(&dir, "bl_no_such_database");
    assert!(serving.reload().await.is_err());
    assert_eq!(where_to(&app).await, "/in-b");
}

/// RT-PUB-2: a file is served only while a media row refers to it.
#[tokio::test]
async fn media_is_served_only_while_the_live_database_uses_it() {
    let (admin, url) = seeded().await;
    let bytes = format!("public media {}", uuid::Uuid::now_v7()).into_bytes();
    let sha = crate::snapshot::tables::hex(&<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    let key = crate::media::keys::original(&sha, "pdf");
    crate::media::store()
        .put(&key, bytes.clone().into(), "application/pdf")
        .await
        .unwrap();
    let app = public_app(&url, limits::Limits::default()).await;
    // In the store, but nothing refers to it.
    assert_eq!(
        send(&app, get(&format!("/media/{key}"))).await.status(),
        404
    );
    let id = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, uploaded_by)
         SELECT $1, id, 'document', 'fees.pdf', 'application/pdf', 'pdf', $2, $3, $1 FROM site",
    )
    .bind(id)
    .bind(bytes.len() as i64)
    .bind(&sha)
    .execute(&admin)
    .await
    .unwrap();
    let res = send(&app, get(&format!("/media/{key}"))).await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["cache-control"], "public, max-age=3600");
    sqlx::query("DELETE FROM media WHERE id = $1")
        .bind(id)
        .execute(&admin)
        .await
        .unwrap();
    assert_eq!(
        send(&app, get(&format!("/media/{key}"))).await.status(),
        404
    );
}

/// A file in a file field (an agenda on a meeting): the public edition draws the link to it, by
/// the file's title with its type and size, and serves the file, because the live database
/// refers to it. A file with no title of its own is called by the name worked out from its
/// file name. A file that leaves the library takes its link and its address with it.
#[tokio::test]
async fn a_file_in_a_field_is_a_link_and_its_file_is_served() {
    let (admin, url) = seeded().await;
    let mut bytes = format!("%PDF-1.7\n% agenda {}\n", uuid::Uuid::now_v7()).into_bytes();
    bytes.resize(240_000, b' ');
    let sha = crate::snapshot::tables::hex(&<sha2::Sha256 as sha2::Digest>::digest(&bytes));
    let key = crate::media::keys::original(&sha, "pdf");
    crate::media::store()
        .put(&key, bytes.clone().into(), "application/pdf")
        .await
        .unwrap();
    let (agenda, minutes, item, rev) = (
        uuid::Uuid::now_v7(),
        uuid::Uuid::now_v7(),
        uuid::Uuid::now_v7(),
        uuid::Uuid::now_v7(),
    );
    // Two files of the library, a type with file fields, and a live page that uses them: as
    // the management side (or a snapshot of it) leaves them. The first has its title; the
    // second has none of its own.
    sqlx::query(
        "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, uploaded_by, title)
         SELECT m.id, s.id, 'document', m.filename, 'application/pdf', 'pdf', m.size, m.sha, m.id,
                m.title
           FROM site s, (VALUES ($1::uuid, 'sb-0304-final.pdf', $2::bigint, $3,
                                 'Select Board agenda, March 4'),
                                ($4::uuid, 'minutes-february.pdf', 96000, repeat('cd', 32), ''))
                        AS m(id, filename, size, sha, title)",
    )
    .bind(agenda)
    .bind(bytes.len() as i64)
    .bind(&sha)
    .bind(minutes)
    .execute(&admin)
    .await
    .unwrap();
    sqlx::query("UPDATE content_type SET fields = fields || $1::jsonb WHERE machine_name = 'news'")
        .bind(serde_json::json!([
        {"name": "agenda", "label": "Agenda", "kind": "media"},
        {"name": "documents", "label": "Documents", "kind": "media", "cardinality": 0}]))
        .execute(&admin)
        .await
        .unwrap();
    let mut tx = admin.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO content_item (id, site_id, type, status, title, path, latest_revision_id,
                                   published_revision_id, published_at, revision_count,
                                   created_by, updated_by)
         SELECT $1, id, 'news', 'published', 'Select Board', '/meetings/select-board', $2, $2,
                now(), 1, $1, $1 FROM site",
    )
    .bind(item)
    .bind(rev)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO content_revision (id, item_id, number, title, field_values, sections, author_id)
         VALUES ($1, $2, 1, 'Select Board', $3, '[]', $2)",
    )
    .bind(rev)
    .bind(item)
    .bind(serde_json::json!({"title": "Select Board", "summary": "<p>The board meets.</p>",
        "agenda": agenda, "documents": [agenda, minutes]}))
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let app = public_app(&url, limits::Limits::default()).await;
    let page = || async {
        let res = send(&app, get("/meetings/select-board")).await;
        assert_eq!(res.status(), 200);
        let body = axum::body::to_bytes(res.into_body(), 4 << 20)
            .await
            .unwrap();
        String::from_utf8(body.to_vec()).unwrap()
    };
    let html = page().await;
    let link = format!(
        "<a class=\"file\" href=\"/media/{key}\" data-media-id=\"{agenda}\">Select Board agenda, March 4 (PDF, 240\u{a0}KB)</a>"
    );
    assert!(
        html.contains(&format!("<dt>Agenda</dt><dd>{link}</dd>\n")),
        "{html}"
    );
    assert!(
        html.contains(&format!(
            "<dt>Documents</dt><dd><ul class=\"files\">\n<li>{link}</li>\n<li><a class=\"file\" href=\"/media/o/cd/{}.pdf\" data-media-id=\"{minutes}\">Minutes february (PDF, 96\u{a0}KB)</a></li>\n</ul></dd>\n",
            "cd".repeat(32)
        )),
        "{html}"
    );
    // Drawn for this visitor, on a read-only connection: nothing was kept.
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM rendered_page")
        .fetch_one(&admin)
        .await
        .unwrap();
    assert_eq!(kept, 0);
    // The link's address answers with the file itself.
    let res = send(&app, get(&format!("/media/{key}"))).await;
    assert_eq!(res.status(), 200);
    assert_eq!(res.headers()["content-type"], "application/pdf");
    assert!(!res.headers().contains_key("content-disposition"));
    let body = axum::body::to_bytes(res.into_body(), 4 << 20)
        .await
        .unwrap();
    assert_eq!(body.len(), bytes.len());
    // The public API lists them among the files shown on published pages, each with the
    // words its link reads, and never with its file's name.
    let list = json_of(send(&app, get("/api/public/v1/media")).await).await;
    let titles: Vec<(&str, &str)> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|m| (m["id"].as_str().unwrap(), m["title"].as_str().unwrap()))
        .collect();
    assert!(
        titles.contains(&(agenda.to_string().as_str(), "Select Board agenda, March 4"))
            && titles.contains(&(minutes.to_string().as_str(), "Minutes february")),
        "{list}"
    );
    assert!(!list.to_string().contains("filename"), "{list}");

    // Out of the library (deleted on the management side; the next snapshot drops the row).
    sqlx::query("DELETE FROM media WHERE id = $1")
        .bind(agenda)
        .execute(&admin)
        .await
        .unwrap();
    let html = page().await;
    assert!(!html.contains("<dt>Agenda</dt>"), "{html}");
    assert!(
        html.contains("<dt>Documents</dt><dd><a class=\"file\" href=\"/media/o/cd/")
            && !html.contains(&key),
        "{html}"
    );
    assert_eq!(
        send(&app, get(&format!("/media/{key}"))).await.status(),
        404
    );
}

/// The media list is the files on published pages, whole and in order, however it is paged:
/// a file a live page names in a field, in a list, inside a section or in the middle of other
/// text, and a page's sharing image. Not a file only a draft, a page in the trash or a page
/// that is not published names, one named in capitals, one that left the library, or one no
/// page names. The API and the MCP tool give the same list.
#[tokio::test]
async fn the_media_list_is_the_files_on_published_pages() {
    let (admin, url) = seeded().await;
    // 140 files. Pages 1 to 120 each name their own file, one way or another; file 121 is on
    // forty pages; 122 is a sharing image; the rest are on no live page.
    let ids: Vec<uuid::Uuid> = (0..140).map(|_| uuid::Uuid::now_v7()).collect();
    sqlx::query(
        "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, uploaded_by,
                            alt_text, title)
         SELECT f.id, s.id, CASE WHEN f.n % 3 = 0 THEN 'document' ELSE 'image' END,
                'file-' || f.n || CASE WHEN f.n % 3 = 0 THEN '.pdf' ELSE '.png' END,
                CASE WHEN f.n % 3 = 0 THEN 'application/pdf' ELSE 'image/png' END,
                CASE WHEN f.n % 3 = 0 THEN 'pdf' ELSE 'png' END, 1000 + f.n,
                encode(sha256(f.id::text::bytea), 'hex'), f.id,
                CASE WHEN f.n % 3 = 0 THEN '' ELSE 'Picture ' || f.n END,
                CASE WHEN f.n % 3 = 0 THEN 'Paper ' || f.n ELSE '' END
           FROM site s, unnest($1::uuid[]) WITH ORDINALITY AS f(id, n)",
    )
    .bind(&ids)
    .execute(&admin)
    .await
    .unwrap();
    let file = |n: usize| ids[n - 1];
    // A page as the management side (or a snapshot of it) leaves one.
    let page = |n: usize, fields: serde_json::Value, sections: serde_json::Value, state: &str| {
        let (admin, state) = (admin.clone(), state.to_owned());
        async move {
            let (item, rev) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
            let mut tx = admin.begin().await.unwrap();
            sqlx::query(
                "INSERT INTO content_item (id, site_id, type, status, title, path,
                        latest_revision_id, published_revision_id, published_at, trashed_at,
                        revision_count, created_by, updated_by)
                 SELECT $1, id, 'news', CASE WHEN $4 = 'draft' THEN 'draft' ELSE 'published' END,
                        'Files ' || $3, '/files/' || $3, $2,
                        CASE WHEN $4 = 'draft' THEN NULL ELSE $2 END,
                        CASE WHEN $4 = 'draft' THEN NULL ELSE now() END,
                        CASE WHEN $4 = 'trash' THEN now() END, 1, $1, $1 FROM site",
            )
            .bind(item)
            .bind(rev)
            .bind(n.to_string())
            .bind(&state)
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query(
                "INSERT INTO content_revision (id, item_id, number, title, field_values, sections,
                                               author_id)
                 VALUES ($1, $2, 1, 'Files', $3, $4, $2)",
            )
            .bind(rev)
            .bind(item)
            .bind(fields)
            .bind(sections)
            .execute(&mut *tx)
            .await
            .unwrap();
            tx.commit().await.unwrap();
            item
        }
    };
    use serde_json::json;
    for n in 1..=120 {
        let id = file(n);
        let (fields, sections) = match n % 5 {
            0 => (json!({"title": "t", "image": id}), json!([])),
            1 => (json!({"title": "t", "documents": [id]}), json!([])),
            2 => (
                json!({"title": "t"}),
                json!([{"type": "image", "id": "s1", "values": {"image": id}}]),
            ),
            3 => (
                json!({"title": "t", "body": format!("<p><a href=\"#f-{id}\">It</a>.</p>")}),
                json!([]),
            ),
            _ => (
                json!({"title": "t"}),
                json!([{"type": "text", "values": {"body": format!("<p>section-{id}x</p>")}}]),
            ),
        };
        page(n, fields, sections, "live").await;
    }
    for n in 200..240 {
        page(
            n,
            json!({"title": "t", "image": file(121)}),
            json!([]),
            "live",
        )
        .await;
    }
    let shares = page(300, json!({"title": "t"}), json!([]), "live").await;
    sqlx::query("UPDATE content_item SET share_image = $2 WHERE id = $1")
        .bind(shares)
        .bind(file(122))
        .execute(&admin)
        .await
        .unwrap();
    page(
        301,
        json!({"title": "t", "image": file(123)}),
        json!([]),
        "draft",
    )
    .await;
    page(
        302,
        json!({"title": "t", "image": file(124)}),
        json!([]),
        "trash",
    )
    .await;
    let draft = page(303, json!({"title": "t"}), json!([]), "draft").await;
    sqlx::query("UPDATE content_item SET share_image = $2 WHERE id = $1")
        .bind(draft)
        .bind(file(125))
        .execute(&admin)
        .await
        .unwrap();
    page(
        304,
        json!({"title": "t", "image": file(126).to_string().to_uppercase()}),
        json!([]),
        "live",
    )
    .await;
    page(
        305,
        json!({"title": "t", "image": file(127)}),
        json!([]),
        "live",
    )
    .await;
    sqlx::query("DELETE FROM media WHERE id = $1")
        .bind(file(127))
        .execute(&admin)
        .await
        .unwrap();

    let mut want: Vec<uuid::Uuid> = ids[..122].to_vec();
    want.sort();
    let (read, kept) = crate::media::on_published_pages(&admin).await;
    assert_eq!(read, want, "what the pages themselves say");
    assert_eq!(kept, want, "what is kept for the list");

    let app = public_app(&url, limits::Limits::new(0, 0, 0, false)).await;
    // Every way of paging gives the same list, in order, each file once.
    for limit in [1, 7, 20, 50] {
        let mut got: Vec<uuid::Uuid> = Vec::new();
        let mut cursor = String::new();
        loop {
            let list = json_of(
                send(
                    &app,
                    get(&format!(
                        "/api/public/v1/media?limit={limit}&cursor={cursor}"
                    )),
                )
                .await,
            )
            .await;
            let items = list["items"].as_array().unwrap();
            assert!(items.len() <= limit, "{limit}: {}", items.len());
            got.extend(
                items
                    .iter()
                    .map(|m| uuid::Uuid::parse_str(m["id"].as_str().unwrap()).unwrap()),
            );
            match list["next"].as_str() {
                Some(next) => {
                    assert_eq!(items.len(), limit, "a page with more after it is full");
                    assert_eq!(next, got.last().unwrap().to_string());
                    cursor = next.to_owned();
                }
                None => break,
            }
        }
        assert_eq!(got, want, "limit {limit}");
    }
    // The default is 20 a page; a cursor that is no file's id starts after where it would be.
    let first = json_of(send(&app, get("/api/public/v1/media")).await).await;
    assert_eq!(first["items"].as_array().unwrap().len(), 20);
    assert_eq!(first["next"], want[19].to_string());
    let between = uuid::Uuid::from_u128(want[4].as_u128() + 1);
    let list = json_of(
        send(
            &app,
            get(&format!("/api/public/v1/media?limit=2&cursor={between}")),
        )
        .await,
    )
    .await;
    assert_eq!(list["items"][0]["id"], want[5].to_string());
    let last = json_of(
        send(
            &app,
            get(&format!("/api/public/v1/media?cursor={}", want[121])),
        )
        .await,
    )
    .await;
    assert_eq!(last, json!({"items": []}), "after the last file");
    // What each file says is its own row's: a picture its alt text, a paper its title.
    let one = |id: uuid::Uuid| {
        let app = app.clone();
        async move {
            let just_before = uuid::Uuid::from_u128(id.as_u128() - 1);
            let list = json_of(
                send(
                    &app,
                    get(&format!(
                        "/api/public/v1/media?limit=1&cursor={just_before}"
                    )),
                )
                .await,
            )
            .await;
            list["items"][0].clone()
        }
    };
    let m = one(file(3)).await;
    assert_eq!(m["id"], file(3).to_string());
    assert_eq!(m["kind"], "document");
    assert_eq!(m["title"], "Paper 3");
    assert_eq!(
        m["url"],
        format!(
            "/media/{}",
            crate::media::keys::original(
                &crate::snapshot::tables::hex(&<sha2::Sha256 as sha2::Digest>::digest(
                    file(3).to_string().as_bytes()
                )),
                "pdf"
            )
        )
    );
    let m = one(file(1)).await;
    assert_eq!(m["id"], file(1).to_string());
    assert_eq!(m["kind"], "image");
    assert_eq!(m["alt_text"], "Picture 1");
    assert_eq!(m["title"], "");
    // The MCP tool reads the same list.
    let call = |args: serde_json::Value| {
        mcp_post(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                    "params": {"name": "list_media", "arguments": args}})
            .to_string(),
        )
    };
    for (query, args) in [
        ("limit=50".to_owned(), json!({"limit": 50})),
        (
            format!("limit=3&cursor={}", want[118]),
            json!({"limit": 3, "cursor": want[118].to_string()}),
        ),
    ] {
        let api = json_of(send(&app, get(&format!("/api/public/v1/media?{query}"))).await).await;
        let got = json_of(send(&app, call(args)).await).await;
        assert_eq!(got["result"]["isError"], false, "{got}");
        assert_eq!(got["result"]["structuredContent"], api, "{query}");
    }
    let last_three = json_of(
        send(
            &app,
            get(&format!(
                "/api/public/v1/media?limit=3&cursor={}",
                want[118]
            )),
        )
        .await,
    )
    .await;
    assert_eq!(last_three["items"].as_array().unwrap().len(), 3);
    assert!(last_three.get("next").is_none(), "{last_three}");
}

/// RT-PUB-3, RT-PUB-4: the role file makes a role that can only read, and the audit `check`
/// runs finds anything more, from the catalogs.
#[tokio::test]
async fn the_role_can_only_read_and_the_audit_says_so() {
    let (admin, _) = seeded().await;
    let me: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&admin)
        .await
        .unwrap();
    // The test server's own role is a superuser that owns the database.
    let problems = crate::snapshot::roles::audit(&admin, &me, None)
        .await
        .unwrap();
    assert!(
        problems.iter().any(|p| p.contains("superuser")),
        "{problems:?}"
    );
    assert!(
        problems.iter().any(|p| p.contains("owns the database")),
        "{problems:?}"
    );

    // Before the role file: lo_* and the rest are everyone's.
    crate::snapshot::roles::run_role_script(&admin, &named(&admin).await, &me).await;
    let problems = crate::snapshot::roles::audit(&admin, "baseline_public", None)
        .await
        .unwrap();
    assert!(problems.is_empty(), "{problems:?}");

    // Each way to write is found.
    for (grant, undo, found) in [
        (
            "GRANT INSERT ON redirect TO baseline_public",
            "REVOKE INSERT ON redirect FROM baseline_public",
            "may write 1 table",
        ),
        (
            "GRANT EXECUTE ON FUNCTION lo_create(oid) TO baseline_public",
            "REVOKE EXECUTE ON FUNCTION lo_create(oid) FROM baseline_public",
            "lo_create",
        ),
        (
            "GRANT TEMPORARY ON DATABASE \"DB\" TO baseline_public",
            "REVOKE TEMPORARY ON DATABASE \"DB\" FROM baseline_public",
            "temporary tables",
        ),
    ] {
        let db = named(&admin).await;
        sqlx::raw_sql(&grant.replace("DB", &db))
            .execute(&admin)
            .await
            .unwrap();
        let problems = crate::snapshot::roles::audit(&admin, "baseline_public", None)
            .await
            .unwrap();
        assert!(
            problems.iter().any(|p| p.contains(found)),
            "{grant}: {problems:?}"
        );
        sqlx::raw_sql(&undo.replace("DB", &db))
            .execute(&admin)
            .await
            .unwrap();
    }
}

/// RT-PUB-14: the role file leaves the role no database but those it was given by name, and the
/// audit `check` runs names any other it can reach. (The test server is shared, so other tests'
/// databases come and go: this looks only at its own and the server's own.)
#[tokio::test]
async fn the_role_connects_only_to_the_served_databases() {
    use crate::snapshot::roles::{ROLE_SCRIPT, audit, other_databases, run_role_script_held};
    let (admin, _) = seeded().await;
    let _held = ROLE_SCRIPT.lock().await;
    let me: String = sqlx::query_scalar("SELECT current_user::text")
        .fetch_one(&admin)
        .await
        .unwrap();
    let here = named(&admin).await;
    let stamp = format!(
        "bl_test_{}_{}",
        chrono::Utc::now().timestamp(),
        uuid::Uuid::now_v7().simple()
    );
    let (other, served) = (format!("{stamp}_other"), format!("{stamp}_served"));
    for d in [&other, &served] {
        sqlx::query(&format!("CREATE DATABASE \"{d}\""))
            .execute(&admin)
            .await
            .unwrap();
    }
    run_role_script_held(&admin, &here, &me).await;
    // Made after the role file ran: everyone may connect, so the role may.
    let late = format!("{stamp}_late");
    sqlx::query(&format!("CREATE DATABASE \"{late}\""))
        .execute(&admin)
        .await
        .unwrap();
    // The other of blue and green is given by name (the role file, run there, does this).
    sqlx::query(&format!(
        "GRANT CONNECT ON DATABASE \"{served}\" TO baseline_public"
    ))
    .execute(&admin)
    .await
    .unwrap();
    let reach = other_databases(&admin, "baseline_public", &[])
        .await
        .unwrap();
    for gone in ["postgres", "template1", other.as_str()] {
        assert!(!reach.iter().any(|d| d == gone), "{gone}: {reach:?}");
    }
    assert!(reach.contains(&late), "{reach:?}");
    assert!(reach.contains(&served), "{reach:?}");
    let reach = other_databases(&admin, "baseline_public", std::slice::from_ref(&served))
        .await
        .unwrap();
    assert!(!reach.contains(&served), "{reach:?}");
    let problems = audit(&admin, "baseline_public", Some(&[])).await.unwrap();
    assert!(
        problems.iter().any(|p| p.contains("may connect to")),
        "{problems:?}"
    );

    // Run again: the late one is taken away, the one given by name kept.
    run_role_script_held(&admin, &here, &me).await;
    let reach = other_databases(&admin, "baseline_public", &[])
        .await
        .unwrap();
    assert!(!reach.contains(&late), "{reach:?}");
    assert!(reach.contains(&served), "{reach:?}");
    // The role really cannot get in.
    let mut url = url::Url::parse(&std::env::var("DATABASE_URL").unwrap()).unwrap();
    url.set_username("baseline_public").unwrap();
    url.set_password(Some("role-test-only")).unwrap();
    for (db, ok) in [(&late, false), (&served, true)] {
        url.set_path(&format!("/{db}"));
        let got = sqlx::PgPool::connect(url.as_str()).await;
        assert_eq!(got.is_ok(), ok, "{db}: {:?}", got.err());
        if let Ok(p) = got {
            p.close().await;
        }
    }
    for d in [&other, &served, &late] {
        let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS \"{d}\" WITH (FORCE)"))
            .execute(&admin)
            .await;
    }
}

#[tokio::test]
async fn mcp_takes_json_to_this_site_only() {
    let (_admin, url) = seeded().await;
    let app = public_app(&url, limits::Limits::default()).await;
    let with = |name: &str, value: &str| {
        let mut r = mcp_post(mcp::SAMPLE);
        r.headers_mut().insert(
            axum::http::HeaderName::from_bytes(name.as_bytes()).unwrap(),
            value.parse().unwrap(),
        );
        r
    };
    assert_eq!(send(&app, mcp_post(mcp::SAMPLE)).await.status(), 200);
    assert_eq!(
        send(&app, with("content-type", "text/plain"))
            .await
            .status(),
        415
    );
    assert_eq!(
        send(
            &app,
            with("content-type", "application/x-www-form-urlencoded")
        )
        .await
        .status(),
        415
    );
    assert_eq!(
        send(
            &app,
            with("content-type", "application/json; charset=utf-8")
        )
        .await
        .status(),
        200
    );
    assert_eq!(
        send(&app, with("host", "intranet.internal")).await.status(),
        421
    );
    assert_eq!(
        send(&app, with("origin", "https://evil.example"))
            .await
            .status(),
        403
    );
    assert_eq!(send(&app, with("origin", ORIGIN)).await.status(), 200);
    // The origin's default port may be spelled out (RT-PUB-17); another port, or more than a
    // host, not.
    for (host, status) in [
        ("www.public.example:443", 200),
        ("WWW.public.example:80", 421),
        ("www.public.example:8443", 421),
        ("evil@www.public.example", 421),
        ("www.public.example/x", 421),
        ("www.public.example.evil", 421),
    ] {
        assert_eq!(
            send(&app, with("host", host)).await.status(),
            status,
            "{host}"
        );
    }
    let mut no_host = mcp_post(mcp::SAMPLE);
    no_host.headers_mut().remove("host");
    assert_eq!(send(&app, no_host).await.status(), 421);
}

#[tokio::test]
async fn addresses_are_this_boxs_own() {
    let (admin, url) = seeded().await;
    let path: String = sqlx::query_scalar(
        "SELECT path FROM content_item WHERE published_revision_id IS NOT NULL ORDER BY path LIMIT 1",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    let stored: String = sqlx::query_scalar("SELECT origin FROM site")
        .fetch_one(&admin)
        .await
        .unwrap();
    let app = public_app(&url, limits::Limits::default()).await;
    for uri in [
        path.as_str(),
        "/sitemap.xml",
        "/rss.xml",
        "/search?q=seeded",
        "/no-such-page",
    ] {
        let res = send(&app, get(uri)).await;
        assert!(!res.headers().contains_key("server-timing"), "{uri}");
        let body = axum::body::to_bytes(res.into_body(), 8 << 20)
            .await
            .unwrap();
        let body = String::from_utf8_lossy(&body);
        assert!(!body.contains(&stored), "{uri} names {stored}");
        if uri != "/no-such-page" {
            assert!(body.contains(ORIGIN), "{uri} does not name {ORIGIN}");
        }
    }
}

#[tokio::test]
async fn pages_have_a_rate_too() {
    let (_admin, url) = seeded().await;
    let mut limits = limits::Limits::new(0, 0, 0, true);
    limits.pages = limits::Limiter::new("pages", 2, true);
    let app = public_app(&url, limits).await;
    let from = |ip: &str| {
        let mut r = get("/no-such-page");
        r.headers_mut()
            .insert("x-forwarded-for", ip.parse().unwrap());
        r
    };
    assert_eq!(send(&app, from("2001:db8::1")).await.status(), 404);
    assert_eq!(send(&app, from("2001:db8::2")).await.status(), 404);
    assert_eq!(
        send(&app, from("2001:db8::3")).await.status(),
        429,
        "same /64"
    );
}

/// An upgrade of the public box: the header is as it was for a stylesheet from before the menu
/// button, and has one for a stylesheet with a rule for it.
#[tokio::test]
async fn the_header_follows_the_stylesheet() {
    use crate::theme::phone_menu_tests::{
        NEWER, OLDER, before, header_of, put_stylesheet, seed_header, with_button,
    };
    let (admin, url) = seeded().await;
    let site: uuid::Uuid = sqlx::query_scalar("SELECT id FROM site")
        .fetch_one(&admin)
        .await
        .unwrap();
    let name = seed_header(&admin, site).await;
    let app = public_app(&url, limits::Limits::default()).await;
    let header = async |path: &str| {
        let res = send(&app, get(path)).await;
        let bytes = axum::body::to_bytes(res.into_body(), 4 << 20)
            .await
            .unwrap();
        header_of(std::str::from_utf8(&bytes).unwrap()).to_owned()
    };
    let path: String = sqlx::query_scalar(
        "SELECT path FROM content_item WHERE published_revision_id IS NOT NULL ORDER BY path LIMIT 1",
    )
    .fetch_one(&admin)
    .await
    .unwrap();
    for path in [path.as_str(), "/nothing-here", "/search?q=x"] {
        assert_eq!(header(path).await, before(&name), "{path}");
    }
    for (sheet, read, want) in [
        (OLDER, false, before(&name)),
        (OLDER, true, before(&name)),
        (NEWER, true, with_button(&name)),
        (OLDER, true, before(&name)),
    ] {
        put_stylesheet(&admin, site, sheet, read).await;
        for path in [path.as_str(), "/nothing-here", "/search?q=x"] {
            assert_eq!(header(path).await, want, "{path}");
        }
    }
}

/// Puts a live item where a snapshot import would.
async fn put_live(
    admin: &PgPool,
    ty: &str,
    path: &str,
    values: serde_json::Value,
    sections: serde_json::Value,
) -> uuid::Uuid {
    let (item, rev) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
    let title = values["title"].as_str().unwrap().to_owned();
    let mut tx = admin.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO content_item (id, site_id, type, status, title, path, latest_revision_id,
                                   published_revision_id, published_at, revision_count,
                                   created_by, updated_by)
         SELECT $1, id, $3, 'published', $4, $5, $2, $2, now(), 1, $1, $1 FROM site",
    )
    .bind(item)
    .bind(rev)
    .bind(ty)
    .bind(&title)
    .bind(path)
    .execute(&mut *tx)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO content_revision (id, item_id, number, title, field_values, sections, author_id)
         VALUES ($1, $2, 1, $3, $4, $5, $2)",
    )
    .bind(rev)
    .bind(item)
    .bind(&title)
    .bind(values)
    .bind(sections)
    .execute(&mut *tx)
    .await
    .unwrap();
    tx.commit().await.unwrap();
    item
}

/// A `meeting` type with a date, a time and a place, in New York.
async fn with_meetings(admin: &PgPool) {
    sqlx::query("UPDATE site SET time_zone = 'America/New_York'")
        .execute(admin)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO content_type (site_id, machine_name, label, fields)
         SELECT id, 'meeting', 'Meeting', $1 FROM site",
    )
    .bind(serde_json::json!([
        {"name": "title", "label": "Title", "kind": "text", "required": true},
        {"name": "summary", "label": "Summary", "kind": "formatted_text"},
        {"name": "meeting_date", "label": "Meeting date", "kind": "date"},
        {"name": "time", "label": "Time", "kind": "text"},
        {"name": "place", "label": "Place", "kind": "text"}]))
    .execute(admin)
    .await
    .unwrap();
}

async fn text_at(app: &Router, now: &str, uri: &str) -> String {
    let now: chrono::DateTime<chrono::Utc> = now.parse().unwrap();
    let res = crate::listings::calendar::NOW
        .scope(now, send(app, get(uri)))
        .await;
    assert_eq!(res.status(), 200, "{uri}");
    let body = axum::body::to_bytes(res.into_body(), 4 << 20)
        .await
        .unwrap();
    String::from_utf8(body.to_vec()).unwrap()
}

/// A calendar turns over by itself where nothing can redraw it: the page the import stored is
/// served until the site's midnight, and drawn for each visitor after that. Nothing is written.
#[tokio::test]
async fn a_calendar_turns_over_with_no_job_and_no_write() {
    let (admin, url) = seeded().await;
    with_meetings(&admin).await;
    put_live(
        &admin,
        "meeting",
        "/meetings/select-board",
        serde_json::json!({"title": "Select Board", "meeting_date": "2027-02-01", "time": "6 p.m."}),
        serde_json::json!([]),
    )
    .await;
    let page = put_live(
        &admin,
        "page",
        "/calendar",
        serde_json::json!({"title": "Calendar"}),
        serde_json::json!([{"id": uuid::Uuid::now_v7(), "type": "listing",
            "values": {"content_type": "meeting", "display": "calendar"}}]),
    )
    .await;
    // As the import stores it, on the last evening of January.
    let evening = "2027-02-01T03:00:00Z";
    let mut c = admin.acquire().await.unwrap();
    crate::listings::calendar::NOW
        .scope(evening.parse().unwrap(), async {
            crate::content::render::render_item(&mut c, page)
                .await
                .unwrap();
        })
        .await;
    sqlx::query(
        "UPDATE rendered_page SET html = html || '<!-- stored -->' WHERE path = '/calendar'",
    )
    .execute(&admin)
    .await
    .unwrap();
    let app = public_app(&url, limits::Limits::default()).await;
    let html = text_at(&app, evening, "/calendar").await;
    assert!(html.contains("January 2027</h2>") && html.contains("<!-- stored -->"));
    let html = text_at(&app, "2027-02-01T05:00:00Z", "/calendar").await;
    assert!(
        html.contains("February 2027</h2>") && !html.contains("<!-- stored -->"),
        "{html}"
    );
    assert!(html.contains("<td class=\"cal-today\" aria-current=\"date\"><time datetime=\"2027-02-01\">1</time><ul><li><a href=\"/meetings/select-board\">"));
    assert!(
        text_at(&app, evening, "/calendar?month=2027-03")
            .await
            .contains("March 2027</h2>")
    );
    let kept: Vec<String> = sqlx::query_scalar(
        "SELECT path FROM rendered_page WHERE html LIKE '%<!-- stored -->' OR path LIKE '%calendar%'",
    )
    .fetch_all(&admin)
    .await
    .unwrap();
    assert_eq!(kept, ["/calendar"], "nothing was written");
    // Its addresses are this box's own.
    assert!(
        html.contains(&format!("href=\"{ORIGIN}/calendar/calendar.ics\"")),
        "{html}"
    );
}

/// The search page, the API and MCP say each result's type and date, find the files on
/// published pages when asked for documents, and leave today's answers as they were. Each works
/// on one connection, as the share they have of the server's allows for.
#[tokio::test]
async fn search_says_types_and_dates_on_one_connection() {
    let (admin, url) = seeded().await;
    with_meetings(&admin).await;
    sqlx::query(
        "UPDATE content_type SET fields = fields || $1::jsonb WHERE machine_name = 'meeting'",
    )
    .bind(serde_json::json!([{"name": "agenda", "label": "Agenda", "kind": "media"}]))
    .execute(&admin)
    .await
    .unwrap();
    let agenda = uuid::Uuid::now_v7();
    sqlx::query(
        "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, uploaded_by, title)
         SELECT $1, id, 'document', $1::text || '.pdf', 'application/pdf', 'pdf', 240000,
                repeat('ab', 32), $1, 'Quillwort agenda' FROM site",
    )
    .bind(agenda)
    .execute(&admin)
    .await
    .unwrap();
    put_live(
        &admin,
        "meeting",
        "/meetings/quillwort",
        serde_json::json!({"title": "Quillwort committee", "summary": "<p>On the marsh.</p>",
            "meeting_date": "2027-01-07", "agenda": agenda}),
        serde_json::json!([]),
    )
    .await;
    // As an import leaves the index.
    let site: uuid::Uuid = sqlx::query_scalar("SELECT id FROM site")
        .fetch_one(&admin)
        .await
        .unwrap();
    crate::sites::scope(site, crate::search::index::sync(&admin))
        .await
        .unwrap();

    // One connection and no more: a query that waits for a second would never get it.
    let db = PgPoolOptions::new()
        .max_connections(1)
        .acquire_timeout(Duration::from_secs(2))
        .connect(&url)
        .await
        .unwrap();
    crate::sites::set_public_origin(ORIGIN);
    let app = router(
        AppState {
            db,
            config: Arc::new(config(&url)),
        },
        limits::Limits::default(),
    );
    let html = text_at(&app, "2027-01-04T17:00:00Z", "/search?q=quillwort").await;
    assert!(
        html.contains("<p class=\"result-type\">Meeting</p>\n<a href=\"/meetings/quillwort\">"),
        "{html}"
    );
    assert!(html.contains("<time datetime=\"2027-01-07\">January 7, 2027</time>"));
    assert!(html.contains("<p class=\"result-type\">Document · PDF, 240\u{a0}KB</p>"));
    assert!(
        html.contains(">Quillwort agenda<span class=\"sr-only\"> (PDF, 240\u{a0}KB)</span></a>")
    );
    assert!(html.contains("Documents <span class=\"n\">1</span>"));
    let html = text_at(
        &app,
        "2027-01-04T17:00:00Z",
        "/search?q=quilwort&type=meeting",
    )
    .await;
    assert!(
        html.contains("Quillwort committee") && !html.contains("Quillwort agenda"),
        "a typo too"
    );
    assert!(
        text_at(&app, "2027-01-04T17:00:00Z", "/search?q=zzqxyw")
            .await
            .contains("search-help")
    );

    let api = async |query: &str| {
        let v = json_of(send(&app, get(&format!("/api/public/v1/search?{query}"))).await).await;
        assert!(v["items"].is_array(), "{v}");
        v
    };
    let v = api("q=quillwort").await;
    assert_eq!(
        v["total"], 1,
        "pages alone, unless files are asked for: {v}"
    );
    assert_eq!(
        v["items"][0],
        serde_json::json!({"path": "/meetings/quillwort", "title": "Quillwort committee",
            "summary": "On the marsh.\n", "type": "meeting", "type_label": "Meeting", "date": "2027-01-07"})
    );
    assert_eq!(api("q=quillwort&type=meeting").await["total"], 1);
    assert_eq!(api("q=quillwort&type=page").await["total"], 0);
    let v = api("q=quillwort&type=document").await;
    assert_eq!(
        v["items"][0],
        serde_json::json!({"path": format!("/media/o/ab/{}.pdf", "ab".repeat(32)), "title": "Quillwort agenda",
            "summary": "", "type": "document", "type_label": "Document", "date": null})
    );
    let v = api("q=pub").await;
    assert!(
        v["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["date"].is_null() && i["type"].is_string()),
        "{v}"
    );

    let mcp = async |args: serde_json::Value| {
        let call = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "search", "arguments": args}});
        json_of(send(&app, mcp_post(&call.to_string())).await).await["result"]["structuredContent"]
            .clone()
    };
    let v = mcp(serde_json::json!({"query": "quillwort"})).await;
    assert_eq!(
        (&v["total"], &v["items"][0]["date"]),
        (&1.into(), &"2027-01-07".into())
    );
    let v = mcp(serde_json::json!({"query": "quillwort", "type": "document"})).await;
    assert_eq!(v["items"][0]["title"], "Quillwort agenda", "{v}");
}

/// The parts a town's pages are made of, drawn on a read-only connection as the management side
/// draws them, on the page and section by section in the API.
#[tokio::test]
async fn the_parts_of_a_page_are_drawn_here_too() {
    let (admin, url) = seeded().await;
    let (item, rev) = (uuid::Uuid::now_v7(), uuid::Uuid::now_v7());
    let sec = |n: u128, kind: &str, values: serde_json::Value| serde_json::json!({"id": uuid::Uuid::from_u128(n), "type": kind, "values": values});
    let sections = serde_json::json!([
        sec(1, "details", serde_json::json!({"heading": "Attend"})),
        sec(
            2,
            "table",
            serde_json::json!({"rows": ["Item | Fee", "Permit | $75"]})
        ),
        sec(
            3,
            "disclosure",
            serde_json::json!({"heading": "Batteries", "body": "<p>Call first.</p>"})
        ),
        sec(
            4,
            "steps",
            serde_json::json!({"steps": ["Prepare\nUse the checklist."]})
        ),
        sec(
            5,
            "contact",
            serde_json::json!({"name": "Clerk", "heading": "Town Hall", "address": "12 Harbor Street"})
        ),
        sec(
            6,
            "search_box",
            serde_json::json!({"hint": "For example: ferry"})
        ),
        sec(7, "details", serde_json::json!({}))
    ]);
    sqlx::query("UPDATE content_type SET fields = fields || $1::jsonb WHERE machine_name = 'news'")
        .bind(serde_json::json!([{"name": "phone", "label": "Phone", "kind": "text"}]))
        .execute(&admin)
        .await
        .unwrap();
    let mut tx = admin.begin().await.unwrap();
    for sql in [
        "INSERT INTO content_item (id, site_id, type, status, title, path, latest_revision_id,
                                   published_revision_id, published_at, revision_count,
                                   created_by, updated_by)
         SELECT $1, id, 'news', 'published', 'Hearing', '/news/hearing', $2, $2, now(), 1, $1, $1
           FROM site WHERE $3::jsonb IS NOT NULL",
        "INSERT INTO content_revision (id, item_id, number, title, field_values, sections, author_id)
         VALUES ($2, $1, 1, 'Hearing', '{\"title\": \"Hearing\", \"phone\": \"207-555-0146\"}', $3, $1)",
        "INSERT INTO menu (id, site_id, machine_name, label)
         SELECT $1, id, 'popular', 'Popular' FROM site WHERE $2::uuid IS NOT NULL AND $3::jsonb IS NOT NULL",
        "INSERT INTO menu_link (id, menu_id, label, url)
         SELECT gen_random_uuid(), CASE WHEN $2::uuid IS NOT NULL THEN $1 END, 'Pay a bill', '/bills'
          WHERE $3::jsonb IS NOT NULL",
        "INSERT INTO frame_block (id, frame_id, region, weight, kind, heading)
         SELECT $1, id, 'header', 5, 'search', 'Search the town' FROM page_frame
          WHERE is_default AND $2::uuid IS NOT NULL AND $3::jsonb IS NOT NULL",
        "INSERT INTO site_alert (site_id, message, severity, starts_at)
         SELECT id, 'Harbor Street is closed.', 'info', '2020-01-04T14:40:00Z' FROM site
          WHERE $1::uuid IS NOT NULL AND $2::uuid IS NOT NULL AND $3::jsonb IS NOT NULL",
    ] {
        sqlx::query(sql)
            .bind(item)
            .bind(rev)
            .bind(&sections)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    let app = public_app(&url, limits::Limits::default()).await;
    let page = async |path: &str| {
        let res = send(&app, get(path)).await;
        let bytes = axum::body::to_bytes(res.into_body(), 4 << 20)
            .await
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    };
    let html = page("/news/hearing").await;
    let details = "Attend</h2>\n<dl>\n<dt>Phone</dt><dd><a href=\"tel:2075550146\">207-555-0146</a></dd>\n</dl>";
    for part in [
        details,
        "<table role=\"table\">",
        "class=\"num\" data-label=\"Fee\">$75</td>",
        "<details class=\"disclosure\"><summary>Batteries</summary>",
        "<strong class=\"step-title\">Prepare</strong> Use the checklist.",
        "<li class=\"contact-address\"><span class=\"contact-label\">Address:</span> 12 Harbor Street</li>",
        "<section class=\"search-section\">\n<form class=\"search-box\"",
        "<div class=\"head-search\">\n<form class=\"search-box\"",
        "<span class=\"alert-time\">Posted January\u{a0}4, 2:40\u{a0}p.m.</span></p>",
    ] {
        assert!(html.contains(part), "{part}: {html}");
    }
    assert_eq!(html.matches("class=\"details\"").count(), 1);
    let gone = page("/nothing-here").await;
    assert!(
        gone.contains("<nav class=\"related-links popular\""),
        "{gone}"
    );
    assert!(gone.contains("<a href=\"/bills\">Pay a bill</a>") && gone.contains("q-not-found"));

    let res = send(&app, get("/api/public/v1/sections?path=/news/hearing")).await;
    assert_eq!(res.status(), 200);
    let api = json_of(res)
        .await
        .to_string()
        .replace("\\\"", "\"")
        .replace("\\n", "\n");
    assert_eq!(api.matches(details).count(), 1, "{api}");
}

/// Calendar files here too, drawn for each request and never kept; and only of what is live.
#[tokio::test]
async fn calendar_files_are_drawn_and_not_kept() {
    let (admin, url) = seeded().await;
    with_meetings(&admin).await;
    for (path, title, day) in [
        ("/meetings/board", "Select Board", "2027-01-11"),
        ("/meetings/undated", "Undated", ""),
    ] {
        let mut values = serde_json::json!({"title": title, "time": "6 p.m."});
        if !day.is_empty() {
            values["meeting_date"] = day.into();
        }
        put_live(&admin, "meeting", path, values, serde_json::json!([])).await;
    }
    put_live(
        &admin,
        "page",
        "/calendar",
        serde_json::json!({"title": "Calendar"}),
        serde_json::json!([{"id": uuid::Uuid::now_v7(), "type": "listing",
            "values": {"content_type": "meeting", "display": "calendar"}}]),
    )
    .await;
    let app = public_app(&url, limits::Limits::default()).await;
    let now = "2027-01-04T17:00:00Z";
    for path in ["/meetings/board.ics", "/calendar/calendar.ics"] {
        let body = text_at(&app, now, path).await;
        assert!(
            body.contains("DTSTART:20270111T230000Z\r\nSUMMARY:Select Board\r\n"),
            "{body}"
        );
        // At this box's address, not the management side's.
        assert!(
            body.contains(&format!("URL:{ORIGIN}/meetings/board\r\n")),
            "{body}"
        );
        assert_eq!(body.matches("BEGIN:VEVENT").count(), 1);
    }
    let res = send(&app, get("/meetings/board.ics")).await;
    assert_eq!(
        res.headers()["content-type"],
        "text/calendar; charset=utf-8"
    );
    let etag = res.headers()["etag"].clone();
    let again = Request::get("/meetings/board.ics")
        .header("if-none-match", etag)
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, again).await.status(), 304);
    for path in [
        "/meetings/undated.ics",
        "/about.ics",
        "/meetings/calendar.ics",
    ] {
        assert_eq!(send(&app, get(path)).await.status(), 404, "{path}");
    }
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM calendar_file")
        .fetch_one(&admin)
        .await
        .unwrap();
    assert_eq!(kept, 0);
}

/// A list narrowed by a field of its type: drawn for the request, with the stored page as it was.
#[tokio::test]
async fn a_narrowed_list_is_drawn_and_not_kept() {
    let (admin, url) = seeded().await;
    with_meetings(&admin).await;
    sqlx::query("UPDATE content_type SET fields = fields || $1::jsonb WHERE machine_name = 'meeting'")
        .bind(serde_json::json!([{"name": "board", "label": "Board", "kind": "list", "options": [
            {"value": "sb", "label": "Select Board"}, {"value": "pb", "label": "Planning Board"}]}]))
        .execute(&admin)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO listing (id, site_id, machine_name, label, content_type, fields)
         SELECT gen_random_uuid(), id, 'meetings', 'Meetings', 'meeting', '[\"title\"]' FROM site",
    )
    .execute(&admin)
    .await
    .unwrap();
    for (n, board) in ["sb", "pb", "sb"].iter().enumerate() {
        put_live(
            &admin,
            "meeting",
            &format!("/meetings/{n}"),
            serde_json::json!({"title": format!("Meeting {n}"), "board": board}),
            serde_json::json!([]),
        )
        .await;
    }
    let page = put_live(
        &admin,
        "page",
        "/meetings",
        serde_json::json!({"title": "Meetings"}),
        serde_json::json!([{"id": uuid::Uuid::now_v7(), "type": "listing",
            "values": {"listing": "meetings", "filter": "board"}}]),
    )
    .await;
    let mut c = admin.acquire().await.unwrap();
    crate::content::render::render_item(&mut c, page)
        .await
        .unwrap();
    let app = public_app(&url, limits::Limits::default()).await;
    let now = "2027-01-04T17:00:00Z";
    let some = text_at(&app, now, "/meetings?type=select-board").await;
    assert!(
        some.contains(">Meeting 0</a>")
            && some.contains(">Meeting 2</a>")
            && !some.contains(">Meeting 1</a>"),
        "{some}"
    );
    let whole = text_at(&app, now, "/meetings").await;
    assert!(
        (0..3).all(|n| whole.contains(&format!(">Meeting {n}</a>"))),
        "{whole}"
    );
    assert!(whole.contains("<a href=\"/meetings?type=planning-board\">Planning Board</a>"));
    let kept: i64 =
        sqlx::query_scalar("SELECT count(*) FROM rendered_page WHERE path LIKE '%meetings%'")
            .fetch_one(&admin)
            .await
            .unwrap();
    assert_eq!(kept, 1);
}

/// An email address may break before its `@` on a page; who reads the page as data gets it whole.
#[tokio::test]
async fn the_api_and_mcp_give_an_email_address_in_one_piece() {
    let (admin, url) = seeded().await;
    let page = put_live(
        &admin,
        "page",
        "/clerk",
        serde_json::json!({"title": "Clerk"}),
        serde_json::json!([
            {"id": uuid::Uuid::now_v7(), "type": "contact",
             "values": {"name": "Clerk", "email": "town.clerk@town.example"}},
            {"id": uuid::Uuid::now_v7(), "type": "text",
             "values": {"body": "<p><a href=\"mailto:town.clerk@town.example\">town.clerk@town.example</a></p>"}}]),
    )
    .await;
    let mut c = admin.acquire().await.unwrap();
    crate::content::render::render_item(&mut c, page)
        .await
        .unwrap();
    let app = public_app(&url, limits::Limits::default()).await;
    let now = "2027-01-04T17:00:00Z";
    let drawn = text_at(&app, now, "/clerk").await;
    assert_eq!(
        drawn.matches(">town.clerk<wbr>@town.example</a>").count(),
        2,
        "{drawn}"
    );
    for uri in ["page", "sections"] {
        let got = text_at(&app, now, &format!("{}/{uri}?path=/clerk", api::PREFIX)).await;
        assert_eq!(
            got.matches(">town.clerk@town.example</a>").count(),
            2,
            "{got}"
        );
        assert!(!got.contains("wbr"), "{got}");
    }
    let call = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "get_page", "arguments": {"path": "/clerk"}}});
    let res = send(&app, mcp_post(&call.to_string())).await;
    let body = axum::body::to_bytes(res.into_body(), 4 << 20)
        .await
        .unwrap();
    let got = String::from_utf8(body.to_vec()).unwrap();
    assert!(
        got.contains("town.clerk@town.example") && !got.contains("wbr"),
        "{got}"
    );
}

/// The bar's line names the day here, so a bar with a start time reads the same tomorrow, and
/// its page is kept. One without says when it was posted only on that day.
#[tokio::test]
async fn a_bar_with_a_start_time_does_not_end_a_page_at_midnight() {
    let (admin, url) = seeded().await;
    let page = put_live(
        &admin,
        "page",
        "/parking",
        serde_json::json!({"title": "Parking"}),
        serde_json::json!([]),
    )
    .await;
    let app = public_app(&url, limits::Limits::default()).await;
    let mut got = Vec::new();
    for starts in [
        "now() - interval '3 days'",
        "now() - interval '1 minute'",
        "NULL",
    ] {
        sqlx::raw_sql(&format!(
            "DELETE FROM site_alert;
             INSERT INTO site_alert (site_id, message, severity, starts_at)
             SELECT id, 'Winter parking ban', 'info', {starts} FROM site"
        ))
        .execute(&admin)
        .await
        .unwrap();
        let mut c = admin.acquire().await.unwrap();
        crate::content::render::render_item(&mut c, page)
            .await
            .unwrap();
        got.push(
            sqlx::query_scalar::<_, bool>(
                "SELECT fresh_until IS NOT NULL FROM rendered_page WHERE path = '/parking'",
            )
            .fetch_one(&admin)
            .await
            .unwrap(),
        );
        let res = send(&app, get("/parking")).await;
        assert_eq!(res.status(), 200);
    }
    assert_eq!(got, [false, false, true]);
}

/// A NUL character in what is asked is left out, and an address with one is not there.
#[tokio::test]
async fn a_nul_in_an_address_is_not_an_error() {
    let (admin, url) = seeded().await;
    put_live(
        &admin,
        "page",
        "/about",
        serde_json::json!({"title": "About"}),
        serde_json::json!([]),
    )
    .await;
    let app = public_app(&url, limits::Limits::default()).await;
    let api = api::PREFIX;
    for (uri, status) in [
        ("/search?q=%00".to_owned(), 200),
        ("/search?q=x&type=%00".into(), 200),
        ("/search?q=x&type=pa%00ge&sort=newest".into(), 200),
        (format!("{api}/search?q=%00"), 200),
        (format!("{api}/search?q=x&type=%00"), 200),
        (format!("{api}/page?path=/%00"), 404),
        (format!("{api}/sections?path=/%00"), 404),
        (format!("{api}/pages?cursor=/%00"), 200),
        ("/about?month=%00".into(), 200),
        ("/about?type=%00".into(), 200),
        ("/%00.ics".into(), 404),
        ("/about/calendar-%00.ics".into(), 404),
    ] {
        assert_eq!(send(&app, get(&uri)).await.status(), status, "{uri}");
    }
    for args in [
        serde_json::json!({"name": "search", "arguments": {"query": "x\u{0}", "type": "\u{0}"}}),
        serde_json::json!({"name": "get_page", "arguments": {"path": "/\u{0}"}}),
    ] {
        let call =
            serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": args});
        let res = send(&app, mcp_post(&call.to_string())).await;
        assert_eq!(res.status(), 200, "{call}");
    }
}

/// The API's words are in the language of the site it answers for, whatever languages this
/// server read last.
#[tokio::test]
async fn the_api_is_in_its_sites_language() {
    let mut sites = Vec::new();
    for lang in ["en", "es"] {
        let (admin, url) = seeded().await;
        if lang == "es" {
            sqlx::raw_sql(
                "DELETE FROM site_language;
                 INSERT INTO site_language (site_id, code, name, native_name, is_default, live)
                 SELECT id, 'es', 'Spanish', 'Español', true, true FROM site;",
            )
            .execute(&admin)
            .await
            .unwrap();
        }
        put_live(
            &admin,
            "page",
            "/clerk",
            serde_json::json!({"title": "Clerk"}),
            serde_json::json!([{"id": uuid::Uuid::now_v7(), "type": "contact",
                "values": {"name": "Clerk", "phone": "207-555-0146"}}]),
        )
        .await;
        sqlx::raw_sql(
            "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, uploaded_by, title)
             SELECT gen_random_uuid(), id, 'document', 'ferry.pdf', 'application/pdf', 'pdf', 9,
                    repeat('ab', 32), gen_random_uuid(), 'Ferry timetable' FROM site;
             INSERT INTO published_media (site_id, media_id, item_id)
             SELECT m.site_id, m.id, i.id FROM media m, content_item i WHERE i.path = '/clerk';
             INSERT INTO search_published (item_id, site_id, revision_id, title, body, type)
             SELECT id, site_id, published_revision_id, title, 'Clerk', type
               FROM content_item WHERE path = '/clerk'
             ON CONFLICT DO NOTHING;",
        )
        .execute(&admin)
        .await
        .unwrap();
        sites.push((lang, admin, url));
    }
    for (mine, other) in [(0, 1), (1, 0)] {
        let (lang, _, url) = &sites[mine];
        let app = public_app(url, limits::Limits::default()).await;
        // The other site's languages are read last.
        let mut c = sites[other].1.acquire().await.unwrap();
        let site: uuid::Uuid = sqlx::query_scalar("SELECT id FROM site")
            .fetch_one(&mut *c)
            .await
            .unwrap();
        let w = crate::theme::words::for_lang(lang);
        for (uri, part) in [
            (
                "search?q=ferry&type=document",
                format!("\"type_label\":\"{}\"", w.document),
            ),
            (
                "sections?path=/clerk",
                format!("<span class=\\\"contact-label\\\">{}:</span>", w.phone),
            ),
            ("sections?path=/clerk", format!(">{}</h2>", w.contact)),
        ] {
            crate::content::languages::load(&mut c, site).await.unwrap();
            let got = text_at(
                &app,
                "2027-01-04T17:00:00Z",
                &format!("{}/{uri}", api::PREFIX),
            )
            .await;
            assert!(got.contains(&part), "{lang} {uri}: {part}\n{got}");
        }
        // The search page of this edition, too.
        crate::content::languages::load(&mut c, site).await.unwrap();
        let html = text_at(&app, "2027-01-04T17:00:00Z", "/search?q=ferry").await;
        assert!(
            html.contains(&format!("<h1>{}</h1>", w.search_heading)),
            "{lang}: {html}"
        );
    }
}
