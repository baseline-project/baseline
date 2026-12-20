//! v1.1 operations through the real router, each test on its own throwaway database
//! (`baseline::db::test_database`): search terms (R06), configuration sync (T09), backups and
//! environments (T10). Restores run only on these test databases.
// The manage build only: the public edition has none of this (docs/public-edition.md).
#![cfg(feature = "manage")]
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use baseline::{AppState, Config, auth::AuthState, auth::dev, backups, configsync};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::{Arc, Once};
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:8090";

/// The config folder and backup folder for this test binary (tests share the process
/// environment, so each test that uses a folder uses its own sub-folder of these via the
/// library functions, and only one test uses the server's configured folder).
fn folders() -> std::path::PathBuf {
    static ONCE: Once = Once::new();
    let root = std::env::temp_dir().join(format!("bl-v11-ops-{}", std::process::id()));
    ONCE.call_once(|| {
        std::fs::create_dir_all(&root).unwrap();
        // SAFETY: set once, before any test reads them; nothing else in this binary sets
        // environment variables.
        unsafe {
            std::env::set_var("BASELINE_CONFIG_DIR", root.join("config"));
            std::env::set_var("BASELINE_BACKUP_DIR", root.join("backups"));
            std::env::set_var("BASELINE_MEDIA_DIR", root.join("media"));
        }
    });
    root
}

struct App {
    router: Router,
    cookie: String,
    db: PgPool,
}

struct Res {
    status: StatusCode,
    location: String,
    headers: axum::http::HeaderMap,
    body: String,
    bytes: Vec<u8>,
}

impl Res {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

fn state(db: PgPool) -> AppState {
    AppState {
        db,
        config: Arc::new(Config {
            bind: "127.0.0.1:0".into(),
            database_url: String::new(),
            origin: ORIGIN.into(),
            allow_unsigned_extensions: false,
        }),
        auth: AuthState::for_tests(ORIGIN),
    }
}

async fn app(db: PgPool) -> App {
    folders();
    baseline::content::seed::ensure_site(&db).await.unwrap();
    let cookie = dev::loadtest_cookie(&db, ORIGIN).await.unwrap();
    App {
        router: baseline::routes::router(state(db.clone())),
        cookie,
        db,
    }
}

impl App {
    async fn send(&self, method: &str, uri: &str, ctype: &str, body: String) -> Res {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header(header::COOKIE, &self.cookie);
        if !ctype.is_empty() {
            req = req.header(header::CONTENT_TYPE, ctype);
        }
        let res = self
            .router
            .clone()
            .oneshot(req.body(Body::from(body)).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let location = headers
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_string())
            .unwrap_or_default();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 26)
            .await
            .unwrap()
            .to_vec();
        Res {
            status,
            location,
            headers,
            body: String::from_utf8_lossy(&bytes).into_owned(),
            bytes,
        }
    }
    async fn get(&self, uri: &str) -> Res {
        self.send("GET", uri, "", String::new()).await
    }
    async fn form(&self, uri: &str, form: &[(&str, &str)]) -> Res {
        let body = url::form_urlencoded::Serializer::new(String::new())
            .extend_pairs(form)
            .finish();
        self.send("POST", uri, "application/x-www-form-urlencoded", body)
            .await
    }
    async fn api(&self, method: &str, uri: &str, body: Value) -> Res {
        self.send(method, uri, "application/json", body.to_string())
            .await
    }
    /// A published page, through the JSON API. Returns its id.
    async fn page(&self, title: &str, path: &str) -> String {
        let r = self
            .api(
                "POST",
                "/api/v1/content",
                json!({"type": "page", "path": path, "values": {"title": title},
                       "sections": [{"type": "text", "values": {"body": format!("<p>{title}</p>")}}]}),
            )
            .await;
        assert!(r.status.is_success(), "{} {}", r.status, r.body);
        let id = r.json()["id"].as_str().unwrap().to_string();
        let p = self
            .api(
                "POST",
                &format!("/api/v1/content/{id}/transitions"),
                json!({"action": "publish"}),
            )
            .await;
        assert!(p.status.is_success(), "{} {}", p.status, p.body);
        id
    }
}

// ---- R06 -------------------------------------------------------------------------------------

#[tokio::test]
async fn search_counts_are_written_shortly_after_without_waiting_on_the_search() {
    let db = baseline::db::test_database().await;
    let a = app(db).await;
    a.page("Building permits", "/building-permits").await;
    baseline::search::sync(&a.db).await.unwrap();
    for _ in 0..5 {
        a.get("/search?q=building+permit").await;
    }
    let count = || async {
        sqlx::query_scalar::<_, i64>(
            "SELECT COALESCE(sum(searches), 0)::bigint FROM search_term_day",
        )
        .fetch_one(&a.db)
        .await
        .unwrap()
    };
    // Not on the request: five searches, at most one write, a moment later.
    assert_eq!(count().await, 0);
    tokio::time::sleep(baseline::search::terms::FLUSH_AFTER + std::time::Duration::from_secs(1))
        .await;
    assert_eq!(count().await, 5);
}

#[tokio::test]
async fn search_terms_are_counted_without_personal_data_and_reported() {
    let db = baseline::db::test_database().await;
    let a = app(db).await;
    let r = a
        .api(
            "POST",
            "/api/v1/content",
            json!({"type": "page", "path": "/building-permits",
                   "values": {"title": "Building permits", "summary": "<p>Apply before you build.</p>"},
                   "sections": []}),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.body);
    let id = r.json()["id"].as_str().unwrap().to_string();
    let p = a
        .api(
            "POST",
            &format!("/api/v1/content/{id}/transitions"),
            json!({"action": "publish"}),
        )
        .await;
    assert!(p.status.is_success(), "{}", p.body);
    baseline::search::sync(&a.db).await.unwrap();

    // The public search page: published pages, in the site's frame.
    let r = a.get("/search?q=building+permit").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("Building permits"), "{}", r.body);
    // Each result shows the page's summary under its link.
    assert!(
        r.body.contains("<p>Apply before you build.</p>"),
        "{}",
        r.body
    );
    // A search that finds nothing says so and points to the contact details.
    let none = a.get("/search?q=xyzzyplugh").await;
    assert!(none.body.contains("Nothing found for"), "{}", none.body);
    assert!(none.body.contains("contact details"), "{}", none.body);
    assert_eq!(r.headers["cache-control"], "no-store");
    for q in [
        "building permit",
        "Building  PERMIT",
        "bulk waste",
        "bulk waste",
        "permt",
    ] {
        a.get(&format!(
            "/search?q={}",
            url::form_urlencoded::byte_serialize(q.as_bytes()).collect::<String>()
        ))
        .await;
    }
    // Email addresses and long numbers are never kept; the second page is not a new search.
    a.get("/search?q=someone%40example.org").await;
    a.get("/search?q=555+123+4567").await;
    a.get("/search?q=building+permit&page=2").await;

    baseline::search::terms::flush(&a.db).await.unwrap();
    let kept: Vec<(String, i64, i64)> =
        sqlx::query_as("SELECT term, searches, empty FROM search_term_day ORDER BY term")
            .fetch_all(&a.db)
            .await
            .unwrap();
    let terms: Vec<&str> = kept.iter().map(|k| k.0.as_str()).collect();
    assert_eq!(
        terms,
        ["building permit", "bulk waste", "permt", "xyzzyplugh"]
    );
    assert_eq!(kept[0].1, 3, "case and spaces don't make a new term");
    assert_eq!(
        (kept[1].1, kept[1].2),
        (2, 2),
        "bulk waste found nothing twice"
    );
    let cols: Vec<String> = sqlx::query_scalar(
        "SELECT column_name::text FROM information_schema.columns WHERE table_name = 'search_term_day'",
    )
    .fetch_all(&a.db)
    .await
    .unwrap();
    assert!(
        cols.iter().all(
            |c| ["site_id", "day", "term", "searches", "empty", "results"].contains(&c.as_str())
        ),
        "nothing about the visitor: {cols:?}"
    );

    // R06.
    let r = a.get("/admin/reports/search-terms").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("Most searched") && r.body.contains("Searched, found nothing"));
    assert!(r.body.contains("building permit") && r.body.contains("Last 30 days"));
    assert!(
        r.body.contains("Create a page") && r.body.contains(">No results<"),
        "no title is close to bulk waste: {}",
        r.body
    );
    let r = a.get("/admin/reports/search-terms?days=7").await;
    assert!(r.body.contains("Last 7 days"));

    // The API, and acting on a term: a synonym clears it from "found nothing".
    let r = a.get("/api/v1/reports/search-terms?days=30").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let v = r.json();
    assert_eq!(v["most_searched"][0]["term"], "building permit");
    assert_eq!(v["found_nothing"][0]["term"], "bulk waste");
    assert_eq!(v["found_nothing"][0]["suggested_fix"], "page");
    let r = a
        .api(
            "POST",
            "/api/v1/search/synonyms",
            json!({"term": "Bulk waste", "also": "building permits"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    a.get("/search?q=bulk+waste").await;
    let v = a.get("/api/v1/reports/search-terms").await.json();
    assert!(
        v["found_nothing"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t["term"] != "bulk waste"),
        "{v}"
    );
    let r = a
        .api(
            "POST",
            "/api/v1/search/pins",
            json!({"term": "permt", "page": "/building-permits"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = a
        .api(
            "POST",
            "/api/v1/search/pins",
            json!({"term": "x", "page": "/nowhere"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // "Add a synonym" opens T05 with the term filled in.
    let r = a.get("/admin/settings/search?term=Snow+plow+map").await;
    assert!(r.body.contains("value=\"snow plow map\""), "{}", r.body);

    // Kept only as long as activity logs.
    sqlx::query("UPDATE search_term_day SET day = day - 400")
        .execute(&a.db)
        .await
        .unwrap();
    baseline::checks::retention::enforce(&a.db).await.unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM search_term_day")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(left, 0);
}

// ---- T09 -------------------------------------------------------------------------------------

#[tokio::test]
async fn config_sync_compares_exports_and_imports() {
    let db = baseline::db::test_database().await;
    let a = app(db).await;
    let site: uuid::Uuid = sqlx::query_scalar("SELECT id FROM site")
        .fetch_one(&a.db)
        .await
        .unwrap();
    let dir = {
        let mut c = a.db.acquire().await.unwrap();
        configsync::site_dir(&mut c, site).await.unwrap()
    };
    let _ = std::fs::remove_dir_all(&dir);

    let r = a.get("/admin/settings/configuration-sync").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("There are no files yet"));

    // A secret in a settings page never reaches the files.
    sqlx::query(
        "INSERT INTO site_setting (site_id, key, value) VALUES ($1, 'search', '{\"files\": false, \"api_token\": \"hunter2\"}')
         ON CONFLICT (site_id, key) WHERE site_id IS NOT NULL DO UPDATE SET value = excluded.value",
    )
    .bind(site)
    .execute(&a.db)
    .await
    .unwrap();

    let r = a
        .api("PATCH", "/api/v1/settings/cache", json!({"ttl_secs": 900}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = a
        .form("/admin/settings/configuration-sync/export", &[])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let r = a.get(&r.location).await;
    assert!(r.body.contains("Exported"), "{}", r.body);
    assert!(
        r.body.contains("This site and the files match."),
        "{}",
        r.body
    );
    for f in [
        "settings/search.toml",
        "settings/site.toml",
        "content_types/page.toml",
        "text_formats/basic_html.toml",
        "languages/en.toml",
        "workflows/standard.toml",
    ] {
        assert!(dir.join(f).is_file(), "{f}");
    }
    let mut all = String::new();
    for e in walk(&dir) {
        all.push_str(&std::fs::read_to_string(e).unwrap());
    }
    assert!(!all.contains("hunter2") && !all.contains("api_token"));
    // Only this site's configuration: nothing the install shares.
    assert!(!dir.join("roles").exists() && !dir.join("image_sizes").exists());

    // Deterministic: the same configuration, the same archive.
    let t1 = a
        .get("/admin/settings/configuration-sync/config.tar.gz")
        .await;
    let t2 = a
        .get("/admin/settings/configuration-sync/config.tar.gz")
        .await;
    assert_eq!(t1.status, StatusCode::OK);
    assert_eq!(t1.headers["content-type"], "application/gzip");
    assert_eq!(t1.bytes, t2.bytes);
    let back = configsync::unarchive(&t1.bytes).unwrap();
    assert_eq!(back, configsync::read_dir(&dir).unwrap().unwrap());

    // A change here, and a change in the files.
    let r = a
        .api("PATCH", "/api/v1/settings/cache", json!({"ttl_secs": 3600}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let fmt = dir.join("text_formats/basic_html.toml");
    let text = std::fs::read_to_string(&fmt).unwrap();
    std::fs::write(&fmt, text.replace("bold = true", "bold = false")).unwrap();
    let r = a.get("/admin/settings/configuration-sync").await;
    assert!(
        r.body
            .contains("1 change here not yet in files, 1 change in files not yet here."),
        "{}",
        r.body
    );
    assert!(r.body.contains("Speed and cache: page cache time"));
    assert!(r.body.contains("Here, not in files") && r.body.contains("In files, not here"));
    assert!(r.body.contains("cache.ttl_secs") && r.body.contains("basic_html.bold"));
    let d = a.get("/api/v1/config/diff").await.json();
    assert_eq!(
        (d["changes_here"].as_i64(), d["changes_in_files"].as_i64()),
        (Some(1), Some(1))
    );

    // Import brings only the file's change; the change made here stays.
    let r = a
        .form("/admin/settings/configuration-sync/import", &[])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert!(r.location.contains("done=imported&n=1"), "{}", r.location);
    let bold = a.get("/api/v1/settings").await.json()["formats"]["bold"].clone();
    assert_eq!(bold, false);
    let ttl = a.get("/api/v1/settings").await.json()["cache"]["ttl_secs"].clone();
    assert_eq!(ttl, 3600);
    let r = a.get("/admin/settings/configuration-sync").await;
    assert!(
        r.body
            .contains("1 change here not yet in files, 0 changes in files not yet here."),
        "{}",
        r.body
    );
    // The site's own secret survived the import of its settings page.
    let search: Value =
        sqlx::query_scalar("SELECT value FROM site_setting WHERE key = 'search' AND site_id = $1")
            .bind(site)
            .fetch_one(&a.db)
            .await
            .unwrap();
    assert_eq!(search["api_token"], "hunter2");

    // Through the API: export, a dry run, an import that changes and adds things.
    let files = a.get("/api/v1/config").await.json()["files"].clone();
    let mut files: serde_json::Map<String, Value> = files.as_object().unwrap().clone();
    files.insert(
        "taxonomies/topics.toml".into(),
        json!("label = \"Topics\"\n"),
    );
    files.insert(
        "taxonomies/archive.toml".into(),
        json!("label = \"Archive\"\n"),
    );
    let r = a
        .api(
            "POST",
            "/api/v1/config/import",
            json!({"files": files, "dry_run": true}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.json()["changes"].as_array().unwrap().len(),
        2,
        "{}",
        r.body
    );
    let r = a
        .api("POST", "/api/v1/config/import", json!({"files": files}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.json()["added"].as_array().unwrap().len(), 2, "{}", r.body);
    let label: String = sqlx::query_scalar(
        "SELECT label FROM vocabulary WHERE machine_name = 'topics' AND site_id = $1",
    )
    .bind(site)
    .fetch_one(&a.db)
    .await
    .unwrap();
    assert_eq!(label, "Topics");

    // Removing a content type that has content refuses the whole import: nothing changes.
    a.page("About", "/about").await;
    files.remove("content_types/page.toml");
    files.insert(
        "taxonomies/archive.toml".into(),
        json!("label = \"Changed\"\n"),
    );
    let r = a
        .api("POST", "/api/v1/config/import", json!({"files": files}))
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.json()["error"]["code"], "import_refused", "{}", r.body);
    let label: String = sqlx::query_scalar(
        "SELECT label FROM vocabulary WHERE machine_name = 'archive' AND site_id = $1",
    )
    .bind(site)
    .fetch_one(&a.db)
    .await
    .unwrap();
    assert_eq!(
        label, "Archive",
        "one transaction: the earlier change was rolled back"
    );

    // Files that are not configuration are refused.
    let r = a
        .api(
            "POST",
            "/api/v1/config/import",
            json!({"files": {"../../etc/passwd.toml": ""}}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);

    // The MCP tools exist.
    for t in [
        "config.export",
        "config.diff",
        "config.write",
        "config.import",
    ] {
        assert!(baseline::mcp::registry::registry().get(t).is_some(), "{t}");
    }
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(walk(&p));
        } else {
            out.push(p);
        }
    }
    out
}

// ---- T10 -------------------------------------------------------------------------------------

#[tokio::test]
async fn backups_run_download_and_restore_on_a_test_database() {
    let db = baseline::db::test_database().await;
    let a = app(db).await;
    let site: String = sqlx::query_scalar("SELECT name FROM site LIMIT 1")
        .fetch_one(&a.db)
        .await
        .unwrap();

    let r = a.get("/admin/settings/backups-and-environments").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(r.body.contains("No backups yet") && r.body.contains("Every day at 2:00 am"));

    // The schedule.
    let r = a
        .form(
            "/admin/settings/backups-and-environments",
            &[("schedule", "hourly"), ("keep_days", "30")],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    let r = a
        .form(
            "/admin/settings/backups-and-environments",
            &[("schedule", "weekly"), ("keep_days", "90")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let v = a.get("/api/v1/backups").await.json();
    assert_eq!(
        (v["schedule"].as_str(), v["keep_days"].as_i64()),
        (Some("weekly"), Some(90))
    );

    // A backup, as the job runs it.
    let r = a.api("POST", "/api/v1/backups", json!({})).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let id: uuid::Uuid = r.json()["id"].as_str().unwrap().parse().unwrap();
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM job WHERE kind = 'backups.run'")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(queued, 1);
    backups::run(&a.db, id).await.unwrap();
    let (status, bytes): (String, i64) =
        sqlx::query_as("SELECT status, bytes FROM backup WHERE id = $1")
            .bind(id)
            .fetch_one(&a.db)
            .await
            .unwrap();
    assert_eq!(status, "complete");
    assert!(bytes > 0);

    let r = a.get("/admin/settings/backups-and-environments").await;
    assert!(
        r.body.contains("Complete")
            && r.body.contains(">Restore<")
            && r.body.contains(">Download<"),
        "{}",
        r.body
    );

    // The download: a .tar.gz with the manifest and a pg_dump-style data section.
    let r = a
        .get(&format!(
            "/admin/settings/backups-and-environments/{id}/download"
        ))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let mut t = configsync::tar::Reader::new(&r.bytes[..]);
    let mut names = Vec::new();
    let mut data = String::new();
    while let Some((name, _)) = t.next_entry().unwrap() {
        if name == "data.sql" {
            data = String::from_utf8(t.read_all().unwrap()).unwrap();
        }
        names.push(name);
    }
    assert!(
        names.contains(&"manifest.json".to_string()) && names.contains(&"data.sql".to_string())
    );
    assert!(data.contains("COPY public.\"content_item\" (") && data.contains("\\.\n"));
    assert!(
        !data.contains("COPY public.\"person\""),
        "people are the install's"
    );
    assert!(
        !data.contains("COPY public.\"job\""),
        "the job queue is not backed up"
    );
    let ty = data.find("COPY public.\"content_type\"").unwrap();
    let item = data.find("COPY public.\"content_item\"").unwrap();
    assert!(ty < item, "parents before children");

    // Things change after the backup.
    a.page("Made after the backup", "/made-after").await;
    sqlx::query("UPDATE content_type SET label = 'Renamed' WHERE machine_name = 'page'")
        .execute(&a.db)
        .await
        .unwrap();

    // Restore needs the site's name typed exactly.
    let r = a
        .form(
            &format!("/admin/settings/backups-and-environments/{id}/restore"),
            &[("confirm", "not the name")],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("exactly to restore"), "{}", r.body);
    let r = a
        .get(&format!(
            "/admin/settings/backups-and-environments?restore={id}"
        ))
        .await;
    assert!(
        r.body.contains("Type the site’s name to confirm"),
        "{}",
        r.body
    );
    let r = a
        .api(
            "POST",
            &format!("/api/v1/backups/{id}/restore"),
            json!({"confirm": "nope"}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = a
        .form(
            &format!("/admin/settings/backups-and-environments/{id}/restore"),
            &[("confirm", site.as_str())],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM job WHERE kind = 'backups.restore'")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(queued, 1, "restore runs as a job");

    // The job, on this test's own database.
    let me: uuid::Uuid = uuid::Uuid::nil();
    backups::restore(&a.db, id, me).await.unwrap();
    let name: String =
        sqlx::query_scalar("SELECT label FROM content_type WHERE machine_name = 'page'")
            .fetch_one(&a.db)
            .await
            .unwrap();
    assert_eq!(name, "Page");
    let after: i64 =
        sqlx::query_scalar("SELECT count(*) FROM content_item WHERE path = '/made-after'")
            .fetch_one(&a.db)
            .await
            .unwrap();
    assert_eq!(after, 0);
    let still: i64 = sqlx::query_scalar("SELECT count(*) FROM backup WHERE id = $1")
        .bind(id)
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(still, 1, "the list of backups survives a restore");
    // Sequences moved past the restored ids: new rows still go in.
    baseline::checks::activity::log(
        &a.db,
        baseline::checks::activity::Level::Info,
        "Test",
        "after restore",
    )
    .await;

    // Retention removes old backups but keeps the newest complete one.
    sqlx::query("UPDATE backup SET started_at = now() - interval '400 days'")
        .execute(&a.db)
        .await
        .unwrap();
    backups::tick(&a.db).await.unwrap();
    let left: i64 = sqlx::query_scalar("SELECT count(*) FROM backup")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert!(left >= 1);
}

#[tokio::test]
async fn copy_to_staging_pushes_configuration_and_content_through_the_api() {
    // Production and staging: two sites, staging served on a real port.
    let prod = app(baseline::db::test_database().await).await;
    let staging_db = baseline::db::test_database().await;
    let staging = app(staging_db.clone()).await;
    let token = staging.cookie.split_once('=').unwrap().1.to_string();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let router = staging.router.clone();
    tokio::spawn(async move {
        axum::serve(
            listener,
            router.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .unwrap();
    });

    // Something only production has.
    prod.api(
        "POST",
        "/api/v1/search/synonyms",
        json!({"term": "dump", "also": "transfer station"}),
    )
    .await;
    sqlx::query(
        "INSERT INTO vocabulary (id, site_id, machine_name, label) SELECT gen_random_uuid(), id, 'trails', 'Trails' FROM site",
    )
    .execute(&prod.db)
        .await
        .unwrap();
    let page = prod.page("Transfer station", "/transfer-station").await;

    // The environment: address and token (kept encrypted).
    let r = prod
        .api(
            "PUT",
            "/api/v1/environments/staging",
            json!({"url": format!("http://127.0.0.1:{port}"), "token": token}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let enc: Vec<u8> =
        sqlx::query_scalar("SELECT token_enc FROM environment WHERE name = 'staging'")
            .fetch_one(&prod.db)
            .await
            .unwrap();
    assert!(!String::from_utf8_lossy(&enc).contains(&token));
    let r = prod.get("/admin/settings/backups-and-environments").await;
    assert!(r.body.contains("Copy production to staging"), "{}", r.body);
    assert!(r.body.contains(&format!("127.0.0.1:{port}")));

    let r = prod
        .form("/admin/settings/backups-and-environments/copy", &[])
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    backups::copy(&prod.db, Some([7u8; 32]), "staging", true)
        .await
        .unwrap();
    let (status, err): (String, String) =
        sqlx::query_as("SELECT last_status, last_error FROM environment WHERE name = 'staging'")
            .fetch_one(&prod.db)
            .await
            .unwrap();
    assert_eq!((status.as_str(), err.as_str()), ("complete", ""));

    let trails: Option<String> =
        sqlx::query_scalar("SELECT label FROM vocabulary WHERE machine_name = 'trails'")
            .fetch_optional(&staging_db)
            .await
            .unwrap();
    assert_eq!(trails.as_deref(), Some("Trails"), "configuration arrived");
    let (path, status): (String, String) =
        sqlx::query_as("SELECT path, status FROM content_item WHERE id = $1::uuid")
            .bind(&page)
            .fetch_one(&staging_db)
            .await
            .unwrap();
    assert_eq!(
        (path.as_str(), status.as_str()),
        ("/transfer-station", "published")
    );

    // Copying again changes nothing that is the same.
    backups::copy(&prod.db, Some([7u8; 32]), "staging", true)
        .await
        .unwrap();
    let revs: i64 =
        sqlx::query_scalar("SELECT count(*) FROM content_revision WHERE item_id = $1::uuid")
            .bind(&page)
            .fetch_one(&staging_db)
            .await
            .unwrap();
    assert_eq!(revs, 1);
    let r = prod.get("/admin/settings/backups-and-environments").await;
    assert!(r.body.contains("Last copied"), "{}", r.body);
}
