//! Home, search, notifications, settings and reports through the real router, against a
//! throwaway database per test (`baseline::db::test_database`), signed in as the load-test administrator.
// The manage build only: the public edition has none of this (docs/public-edition.md).
#![cfg(feature = "manage")]
use axum::{
    Router,
    body::Body,
    http::{Request, StatusCode, header},
};
use baseline::{
    AppState, Config,
    auth::{AuthState, dev},
    checks, notifications, search,
};
use serde_json::{Value, json};
use sqlx::PgPool;
use std::sync::Arc;
use tower::ServiceExt;

const ORIGIN: &str = "http://localhost:8090";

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
}

impl Res {
    fn json(&self) -> Value {
        serde_json::from_str(&self.body).unwrap_or(Value::Null)
    }
}

async fn app(db: PgPool) -> App {
    baseline::content::seed::ensure_site(&db).await.unwrap();
    let state = AppState {
        db: db.clone(),
        config: Arc::new(Config {
            bind: "127.0.0.1:0".into(),
            database_url: String::new(),
            origin: ORIGIN.into(),
            allow_unsigned_extensions: false,
        }),
        auth: AuthState::for_tests(ORIGIN),
    };
    let cookie = dev::loadtest_cookie(&db, ORIGIN).await.unwrap();
    App {
        router: baseline::routes::router(state),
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
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
            .await
            .unwrap();
        Res {
            status,
            location,
            headers,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }
    async fn get(&self, uri: &str) -> Res {
        self.send("GET", uri, "", String::new()).await
    }
    /// A visitor's request: no session.
    async fn visitor(&self, uri: &str) -> Res {
        let res = self
            .router
            .clone()
            .oneshot(Request::get(uri).body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = res.status();
        let headers = res.headers().clone();
        let bytes = axum::body::to_bytes(res.into_body(), 1 << 24)
            .await
            .unwrap();
        Res {
            status,
            location: String::new(),
            headers,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        }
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
    /// A published page with this title and text, through the JSON API. Returns its id.
    async fn page(&self, title: &str, html: &str, path: &str) -> String {
        let r = self
            .api(
                "POST",
                "/api/v1/content",
                json!({"type": "page", "path": path, "values": {"title": title},
                       "sections": [{"type": "text", "values": {"body": html}}]}),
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

#[tokio::test]
async fn every_screen_renders() {
    let db = baseline::db::test_database().await;
    let a = app(db).await;
    for path in [
        "/admin",
        "/admin/search?q=port",
        "/admin/search?q=port&fragment=1",
        "/admin/search?in=content&q=port",
        "/admin/notifications",
        "/admin/reports",
        "/admin/reports/activity-log?level=failed&when=7",
        "/admin/reports/broken-links",
        "/admin/reports/broken-links?show=fixed",
        "/admin/reports/not-found",
        "/admin/reports/inaccessible-pdfs?show=cannot_read",
        "/admin/reports/pages-with-accessibility-issues?show=blocks",
        "/admin/settings",
        "/admin/settings/text-formats",
        "/admin/settings/image-sizes?edit=crop:card",
        "/admin/settings/image-sizes?edit=new",
        "/admin/settings/search",
        "/admin/settings/speed-and-cache",
        "/admin/settings/email?template=invitation",
        "/admin/settings/mcp-and-api?tools=content",
        "/admin/settings/privacy-and-retention",
    ] {
        let r = a.get(path).await;
        assert_eq!(r.status, StatusCode::OK, "{path}: {}", r.body);
        assert!(r.headers.contains_key("server-timing"), "{path}");
    }
}

#[tokio::test]
async fn search_finds_by_prefix_typo_synonym_and_pin() {
    let db = baseline::db::test_database().await;
    let a = app(db).await;
    let permit = a
        .page(
            "Apply for a building permit",
            "<p>Fees and forms.</p>",
            "/permits",
        )
        .await;
    let transfer = a
        .page(
            "Transfer station hours",
            "<p>Open on Saturdays.</p>",
            "/transfer",
        )
        .await;
    a.page("Dog licenses", "<p>Every dog needs one.</p>", "/dogs")
        .await;
    search::sync(&a.db).await.unwrap();

    let hits = |q: &'static str| {
        let db = a.db.clone();
        async move {
            search::content(
                &db,
                &search::ContentQuery {
                    q,
                    type_name: None,
                    published_only: false,
                    limit: 5,
                    offset: 0,
                },
            )
            .await
            .unwrap()
            .0
            .into_iter()
            .map(|h| h.title)
            .collect::<Vec<_>>()
        }
    };
    assert_eq!(
        hits("perm").await.first().map(String::as_str),
        Some("Apply for a building permit")
    );
    assert_eq!(
        hits("permt").await.first().map(String::as_str),
        Some("Apply for a building permit"),
        "typo"
    );
    assert_eq!(
        hits("saturdays").await,
        vec!["Transfer station hours"],
        "body words"
    );
    assert!(hits("dump").await.is_empty());

    // T05: a synonym and a pin, through the settings forms.
    let r = a
        .form(
            "/admin/settings/search/synonyms",
            &[("term", "Dump"), ("also", "transfer station")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(hits("dump").await, vec!["Transfer station hours"]);
    let r = a
        .form(
            "/admin/settings/search/pins",
            &[("term", "dogs"), ("page", "/permits")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(
        hits("dogs").await.first().map(String::as_str),
        Some("Apply for a building permit")
    );
    let r = a
        .form(
            "/admin/settings/search/pins",
            &[("term", "x"), ("page", "/nowhere")],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(r.body.contains("No page has that address"), "{}", r.body);

    // The page, the overlay fragment and the API agree.
    let page = a.get("/admin/search?q=perm").await;
    assert!(page.body.contains("Apply for a building permit"));
    assert!(page.body.contains(&format!("/admin/content/{permit}")));
    let frag = a.get("/admin/search?q=perm&fragment=1").await;
    assert!(frag.body.contains("role=\"option\"") && !frag.body.contains("<html"));
    let api = a.get("/api/v1/search?q=transfer").await.json();
    assert_eq!(
        api["content"][0]["href"],
        format!("/admin/content/{transfer}")
    );
    assert!(
        api["actions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|x| x["method"] == "POST")
    );
    let settings = a.get("/admin/search?q=smtp").await;
    assert!(
        settings.body.contains("/admin/settings/email"),
        "places by their words"
    );
}

// ---- Visitors search the published revision (2026-12-25-baseline-search-indexes-draft-revision)

const FERRY_PUBLISHED: (&str, &str, &str) = (
    "Harbor ferry timetable",
    "<p>Boats leave at noon.</p>",
    "<p>Tickets at the quillwort kiosk.</p>",
);
const FERRY_DRAFT: (&str, &str, &str) = (
    "Zebrafinch closure notice",
    "<p>The pier shuts in March.</p>",
    "<p>Refunds at the xylophone desk.</p>",
);

impl App {
    /// A page with a title, summary and text, published. Returns its id.
    async fn publish(&self, path: &str, (title, summary, text): (&str, &str, &str)) -> String {
        let r = self
            .api(
                "POST",
                "/api/v1/content",
                json!({"type": "page", "path": path,
                       "values": {"title": title, "summary": summary},
                       "sections": [{"type": "text", "values": {"body": text}}]}),
            )
            .await;
        assert!(r.status.is_success(), "{} {}", r.status, r.body);
        let id = r.json()["id"].as_str().unwrap().to_string();
        self.act(&id, "publish").await;
        id
    }
    /// A new draft revision of an item; what visitors see does not change.
    async fn draft(&self, id: &str, (title, summary, text): (&str, &str, &str)) {
        let r = self
            .api(
                "PUT",
                &format!("/api/v1/content/{id}/draft"),
                json!({"values": {"title": title, "summary": summary},
                       "sections": [{"type": "text", "values": {"body": text}}]}),
            )
            .await;
        assert!(r.status.is_success(), "{} {}", r.status, r.body);
    }
    async fn act(&self, id: &str, action: &str) {
        let r = self
            .api(
                "POST",
                &format!("/api/v1/content/{id}/transitions"),
                json!({"action": action}),
            )
            .await;
        assert!(r.status.is_success(), "{action}: {} {}", r.status, r.body);
    }
    /// What a signed-out search for `q` finds: each result's title and summary, through the
    /// library (what the public API and MCP tools call).
    async fn found(&self, q: &str) -> Vec<(String, String)> {
        search::content(
            &self.db,
            &search::ContentQuery {
                q,
                type_name: None,
                published_only: true,
                limit: 20,
                offset: 0,
            },
        )
        .await
        .unwrap()
        .0
        .into_iter()
        .map(|h| (h.title, h.summary.unwrap_or_default()))
        .collect()
    }
    /// The site's search page for `q`, as a signed-out visitor gets it.
    async fn search_page(&self, q: &str) -> String {
        let r = self.visitor(&format!("/search?q={q}")).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body
    }
    /// The titles a signed-in editor's search for `q` finds (`GET /api/v1/search/content`).
    async fn editor_finds(&self, q: &str) -> Vec<String> {
        let r = self.get(&format!("/api/v1/search/content?q={q}")).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.json()["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["title"].as_str().unwrap().to_owned())
            .collect()
    }
    /// How many runs of the index job are waiting.
    async fn index_jobs(&self) -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM job WHERE kind = $1 AND locked_at IS NULL")
            .bind(search::SYNC_JOB)
            .fetch_one(&self.db)
            .await
            .unwrap()
    }
    /// The job worker's turn: runs the index jobs that are waiting. Returns how many.
    async fn run_index_jobs(&self) -> usize {
        baseline::jobs::drain(&self.db, &search::handlers(baseline::jobs::Handlers::new()))
            .await
            .unwrap()
    }
    /// Whether `word` is in the typo list, and if so whether visitors may be offered it.
    async fn word(&self, word: &str) -> Option<bool> {
        sqlx::query_scalar("SELECT published FROM search_word WHERE word = $1")
            .bind(word)
            .fetch_optional(&self.db)
            .await
            .unwrap()
    }
}

#[tokio::test]
async fn visitors_search_the_published_revision_and_editors_the_latest() {
    let db = baseline::db::test_database().await;
    let a = app(db).await;
    let (title, summary, _) = FERRY_PUBLISHED;
    let (draft_title, draft_summary, _) = FERRY_DRAFT;
    let live = vec![(title.to_owned(), summary.to_owned())];
    let id = a.publish("/ferry", FERRY_PUBLISHED).await;
    a.publish(
        "/dogs",
        (
            "Dog licenses",
            "<p>Every dog needs one.</p>",
            "<p>Renew yearly.</p>",
        ),
    )
    .await;
    search::sync(&a.db).await.unwrap();
    assert_eq!(a.found("quillwort").await, live);

    // A draft that adds a word, removes one, and changes the title and the summary.
    a.draft(&id, FERRY_DRAFT).await;
    assert_eq!(search::sync(&a.db).await.unwrap(), 1);

    // Signed out: nothing of the draft. Not its text, its title or its summary.
    for only_in_draft in ["xylophone", "zebrafinch", "closure", "refunds", "pier"] {
        assert!(a.found(only_in_draft).await.is_empty(), "{only_in_draft}");
        let page = a.search_page(only_in_draft).await;
        assert!(
            page.contains("Nothing found for"),
            "{only_in_draft}: {page}"
        );
    }
    // The word the draft removed is still on the public page, and still finds it; so do the
    // published title's words. The result is the published title and summary.
    for still_public in ["quillwort", "timetable", "harbor ferry", "boats"] {
        assert_eq!(a.found(still_public).await, live, "{still_public}");
    }
    let page = a.search_page("quillwort").await;
    assert!(
        page.contains("<a href=\"/ferry\">Harbor ferry timetable</a>"),
        "{page}"
    );
    assert!(page.contains("<p>Boats leave at noon.</p>"), "{page}");
    for draft_words in ["Zebrafinch", "closure", "pier shuts", "xylophone"] {
        assert!(!page.contains(draft_words), "{draft_words}: {page}");
    }
    // Typos: a visitor's is corrected to a word of a published title, never to one that is
    // only in the draft's.
    assert_eq!(a.found("timetabel").await, live);
    assert!(a.found("zebrafinsh").await.is_empty());
    assert!(
        a.search_page("zebrafinsh")
            .await
            .contains("Nothing found for")
    );
    assert_eq!(a.word("timetable").await, Some(true));
    assert_eq!(a.word("zebrafinch").await, Some(false));
    // A pinned result shows the published title too.
    let r = a
        .form(
            "/admin/settings/search/pins",
            &[("term", "sailings"), ("page", "/ferry")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    assert_eq!(a.found("sailings").await, live);
    let page = a.search_page("sailings").await;
    assert!(page.contains(">Harbor ferry timetable</a>") && !page.contains("Zebrafinch"));
    // Equal scores are ordered by the published titles, shortest first ("Dog licenses", then
    // "Harbor ferry timetable"), whatever a draft is called: a draft title shorter than both
    // does not move its page up.
    for path in ["/dogs", "/ferry"] {
        let r = a
            .form(
                "/admin/settings/search/pins",
                &[("term", "both"), ("page", path)],
            )
            .await;
        assert_eq!(r.status, StatusCode::SEE_OTHER, "{}", r.body);
    }
    a.draft(&id, ("Aardvarks", draft_summary, FERRY_DRAFT.2))
        .await;
    search::sync(&a.db).await.unwrap();
    let both: Vec<String> = a.found("both").await.into_iter().map(|h| h.0).collect();
    assert_eq!(both, ["Dog licenses", title]);
    a.draft(&id, FERRY_DRAFT).await;
    search::sync(&a.db).await.unwrap();
    // The same for a signed-in caller that asks for what visitors see.
    let api = a
        .get("/api/v1/search/content?q=quillwort&published_only=true")
        .await
        .json();
    assert_eq!(api["items"][0]["title"], title, "{api}");
    assert_eq!(api["items"][0]["status"], "published", "{api}");
    let api = a
        .get("/api/v1/search/content?q=xylophone&published_only=true")
        .await
        .json();
    assert_eq!(api["total"], 0, "{api}");

    // Signed in: the latest revision, as before.
    assert_eq!(a.editor_finds("xylophone").await, [draft_title]);
    assert_eq!(a.editor_finds("zebrafinsh").await, [draft_title], "typo");
    assert!(a.editor_finds("quillwort").await.is_empty());
    let page = a.get("/admin/search?in=content&q=xylophone").await;
    assert!(page.body.contains(draft_title), "{}", page.body);

    // Published. The index job has not run yet: the words the new revision removed find
    // nothing from this moment, and its new words nothing yet. Where a pin shows the page, it
    // has its new title and summary.
    a.run_index_jobs().await;
    a.act(&id, "publish").await;
    let now_live = vec![(draft_title.to_owned(), draft_summary.to_owned())];
    for q in [
        "quillwort",
        "timetable",
        "timetabel",
        "harbor",
        "boats",
        "xylophone",
        "zebrafinch",
    ] {
        assert!(a.found(q).await.is_empty(), "{q}");
        let page = a.search_page(q).await;
        assert!(page.contains("Nothing found for"), "{q}: {page}");
    }
    assert_eq!(a.found("sailings").await, now_live);
    let page = a.search_page("sailings").await;
    assert!(page.contains(">Zebrafinch closure notice</a>"), "{page}");
    assert!(page.contains("<p>The pier shuts in March.</p>"), "{page}");
    assert!(
        !page.contains("Harbor ferry") && !page.contains("Boats leave"),
        "{page}"
    );
    let both: Vec<String> = a.found("both").await.into_iter().map(|h| h.0).collect();
    assert_eq!(both, ["Dog licenses", draft_title]);
    // The publish queued the index job. Once the worker has run it, the new words find the
    // page, and the old ones still do not.
    assert_eq!(a.index_jobs().await, 1);
    assert_eq!(a.run_index_jobs().await, 1);
    for q in ["xylophone", "zebrafinch", "zebrafinsh", "sailings"] {
        assert_eq!(a.found(q).await, now_live, "{q}");
    }
    for q in ["quillwort", "timetable", "timetabel", "boats"] {
        assert!(a.found(q).await.is_empty(), "{q}");
    }
    let page = a.search_page("xylophone").await;
    assert!(page.contains(">Zebrafinch closure notice</a>"), "{page}");
    assert!(page.contains("<p>The pier shuts in March.</p>"), "{page}");
    // A word no title uses any more is no longer offered to anyone.
    assert_eq!(a.word("zebrafinch").await, Some(true));
    assert_eq!(a.word("timetable").await, None);

    // Unpublished: gone from visitors' search at once, before the index job runs; then its
    // document and its words go. Editors still find it.
    a.act(&id, "unpublish").await;
    for q in ["xylophone", "zebrafinch", "sailings"] {
        assert!(a.found(q).await.is_empty(), "{q}");
        assert!(a.search_page(q).await.contains("Nothing found for"), "{q}");
    }
    assert_eq!(
        a.index_jobs().await,
        1,
        "an unpublish queues the index job too"
    );
    assert_eq!(a.run_index_jobs().await, 1);
    let kept: i64 = sqlx::query_scalar("SELECT count(*) FROM search_published WHERE item_id = $1")
        .bind(uuid::Uuid::parse_str(&id).unwrap())
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(kept, 0);
    assert_eq!(a.word("zebrafinch").await, Some(false));
    assert!(a.found("zebrafinsh").await.is_empty());
    assert_eq!(a.editor_finds("xylophone").await, [draft_title]);
    // The other page is untouched throughout.
    assert_eq!(a.found("dog").await.len(), 1);
}

/// A database that has not had these updates yet. It has every other one, so the server can
/// make and publish pages on it.
async fn database_without(versions: &[i64]) -> PgPool {
    let db = baseline::db::test_database().await;
    sqlx::raw_sql("DROP SCHEMA public CASCADE; CREATE SCHEMA public;")
        .execute(&db)
        .await
        .unwrap();
    let mut earlier = sqlx::migrate!("./migrations");
    earlier.migrations = earlier
        .migrations
        .iter()
        .filter(|m| !versions.contains(&m.version))
        .cloned()
        .collect::<Vec<_>>()
        .into();
    earlier.run(&db).await.unwrap();
    db
}

#[tokio::test]
async fn an_upgraded_index_is_corrected_by_the_update_and_one_sync() {
    // A site before the update: a page as published, and one with a newer draft.
    // Updates 1221 and 1228 change the table that 1060 makes, so they wait too.
    let db = database_without(&[1060, 1221, 1228]).await;
    let a = app(db).await;
    let (title, summary, _) = FERRY_PUBLISHED;
    let live = vec![(title.to_owned(), summary.to_owned())];
    let ferry = a.publish("/ferry", FERRY_PUBLISHED).await;
    a.draft(&ferry, FERRY_DRAFT).await;
    a.publish(
        "/dogs",
        (
            "Dog licenses",
            "<p>Every dog needs one.</p>",
            "<p>Renew yearly.</p>",
        ),
    )
    .await;
    // Its index, as that release's job built it: the latest revision of each item, and every
    // title word it ever saw ("marmoset" was in a draft title since changed).
    sqlx::raw_sql(
        "INSERT INTO search_doc (item_id, site_id, type, revision_id, title, body, published)
         SELECT i.id, i.site_id, i.type, i.latest_revision_id, r.title,
                regexp_replace(r.field_values::text || ' ' || r.sections::text, '<[^>]+>', ' ', 'g'),
                i.published_revision_id IS NOT NULL
           FROM content_item i JOIN content_revision r ON r.id = i.latest_revision_id;
         INSERT INTO search_word (site_id, word)
         SELECT DISTINCT i.site_id, w
           FROM content_item i, regexp_split_to_table(lower(i.title), '[^[:alnum:]]+') AS w
          WHERE length(w) BETWEEN 3 AND 40;
         INSERT INTO search_word (site_id, word) SELECT id, 'marmoset' FROM site;",
    )
    .execute(&a.db)
    .await
    .unwrap();

    // The update alone, before any index job has run.
    baseline::db::migrate(&a.db).await.unwrap();
    // The page with no draft is found at once, by the words it was indexed with.
    assert_eq!(a.found("licenses").await.len(), 1);
    assert_eq!(a.found("licences").await.len(), 1, "typo");
    // The page with a draft: nothing of the draft, and words that came from draft titles are
    // not offered. (Its published words follow with the first index job.)
    for q in [
        "xylophone",
        "zebrafinch",
        "zebrafinsh",
        "closure",
        "marmoset",
        "marmosett",
    ] {
        assert!(a.found(q).await.is_empty(), "{q}");
    }
    assert_eq!(a.word("marmoset").await, None);
    assert_eq!(a.word("zebrafinch").await, Some(false));
    assert_eq!(a.word("licenses").await, Some(true));

    // One run of the index job reads the published revision of what is left.
    assert_eq!(search::sync(&a.db).await.unwrap(), 1);
    for q in ["quillwort", "timetable", "timetabel", "boats"] {
        assert_eq!(a.found(q).await, live, "{q}");
    }
    for q in ["xylophone", "zebrafinch", "zebrafinsh", "closure"] {
        assert!(a.found(q).await.is_empty(), "{q}");
    }
    assert_eq!(a.word("timetable").await, Some(true));
    assert_eq!(a.word("zebrafinch").await, Some(false));
    assert_eq!(a.editor_finds("xylophone").await, [FERRY_DRAFT.0]);
    // And there is nothing left to do.
    assert_eq!(search::sync(&a.db).await.unwrap(), 0);
}

#[tokio::test]
async fn notifications_come_from_events() {
    let db = baseline::db::test_database().await;
    let a = app(db).await;
    // A second person who can review, and a submit by the administrator naming them.
    let reviewer = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'person')")
        .bind(reviewer)
        .execute(&a.db)
        .await
        .unwrap();
    sqlx::query("INSERT INTO person (id, name, email, status) VALUES ($1, 'Priya Raman', 'priya@example.test', 'active')")
        .bind(reviewer).execute(&a.db).await.unwrap();
    sqlx::query("INSERT INTO principal_role (principal_id, role_id) SELECT $1, id FROM role WHERE slug = 'editor'")
        .bind(reviewer).execute(&a.db).await.unwrap();
    notifications::sweep(&a.db).await.unwrap(); // sets the cursor
    let r = a
        .api(
            "POST",
            "/api/v1/content",
            json!({"type": "page", "values": {"title": "Dog licenses"},
              "sections": [{"type": "text", "values": {"body": "<p>x</p>"}}]}),
        )
        .await;
    let id = r.json()["id"].as_str().unwrap().to_string();
    let r = a
        .api(
            "POST",
            &format!("/api/v1/content/{id}/transitions"),
            json!({"action": "submit", "message": "@Priya can you check the fee?"}),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.body);
    let n = notifications::sweep(&a.db).await.unwrap();
    assert_eq!(n, 2, "a review request and a mention");
    assert_eq!(notifications::sweep(&a.db).await.unwrap(), 0, "idempotent");
    let mine = notifications::list(&a.db, reviewer, 10).await.unwrap();
    let kinds: Vec<&str> = mine.iter().map(|n| n.kind.as_str()).collect();
    assert!(
        kinds.contains(&"review") && kinds.contains(&"mention"),
        "{kinds:?}"
    );
    assert!(
        mine.iter()
            .any(|n| n.title.contains("asked you to review Dog licenses"))
    );

    // The administrator's own inbox: a check notification, opened from H03.
    checks::activity::log(&a.db, checks::activity::Level::Info, "Jobs", "x").await;
    notifications::notify_permission(
        &a.db,
        "content.edit",
        &notifications::New {
            kind: "check",
            title: "Check failed: Link checker found 2 broken links".into(),
            body: "On Dog licenses.".into(),
            href: "/admin/reports/broken-links".into(),
            action: "See links",
            actor: None,
            source_key: "links:test".into(),
        },
    )
    .await
    .unwrap();
    let page = a.get("/admin/notifications").await;
    assert!(
        page.body
            .contains("Check failed: Link checker found 2 broken links")
    );
    assert!(page.body.contains("Unread"));
    let nid: uuid::Uuid = sqlx::query_scalar("SELECT id FROM notification WHERE principal_id = $1")
        .bind(dev::LOADTEST_ADMIN_ID)
        .fetch_one(&a.db)
        .await
        .unwrap();
    let r = a
        .form(&format!("/admin/notifications/{nid}/open"), &[])
        .await;
    assert_eq!(
        (r.status, r.location.as_str()),
        (StatusCode::SEE_OTHER, "/admin/reports/broken-links")
    );
    assert_eq!(
        notifications::unread(&a.db, dev::LOADTEST_ADMIN_ID)
            .await
            .unwrap(),
        0
    );
    let r = a.form("/admin/notifications/read", &[]).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
}

#[tokio::test]
async fn live_timing_beacon_and_not_found() {
    let db = baseline::db::test_database().await;
    let a = app(db).await;
    a.page(
        "Snow emergency routes",
        "<p>Park off the street.</p>",
        "/snow",
    )
    .await;
    // A public page carries the beacon; the beacon is accepted without cookies.
    let public = a.send("GET", "/snow", "", String::new()).await;
    assert_eq!(public.status, StatusCode::OK);
    assert!(public.body.contains("fetch(\"/beacon\""), "beacon added");
    assert!(public.body.contains("credentials:\"omit\""));
    let b = a
        .send(
            "POST",
            "/beacon",
            "text/plain",
            r#"{"p":"/snow","t":23.5}"#.into(),
        )
        .await;
    assert_eq!(b.status, StatusCode::NO_CONTENT);
    assert!(!b.headers.contains_key(header::SET_COOKIE));
    // Junk is ignored, still 204.
    let b = a
        .send("POST", "/beacon", "text/plain", "nonsense".into())
        .await;
    assert_eq!(b.status, StatusCode::NO_CONTENT);
    // A 404 on the public site counts; an admin one does not.
    let miss = a.send("GET", "/parking-permits", "", String::new()).await;
    assert_eq!(miss.status, StatusCode::NOT_FOUND);
    a.get("/admin/no-such-thing").await;
    checks::traffic::flush(&a.db).await.unwrap();
    checks::traffic::rollup(&a.db).await.unwrap();
    let ttfb: (i64, i64) = sqlx::query_as(
        "SELECT n, total_us FROM traffic_hour WHERE kind = 'ttfb' AND key = '/snow'",
    )
    .fetch_one(&a.db)
    .await
    .unwrap();
    assert!(ttfb.0 >= 1 && ttfb.1 >= 23_000, "{ttfb:?}");
    let server: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM traffic_hour WHERE kind = 'server' AND key = 'GET /{*path}'",
    )
    .fetch_one(&a.db)
    .await
    .unwrap();
    assert_eq!(server, 1, "per route template, not per path");
    let nf: Vec<String> = sqlx::query_scalar("SELECT path FROM not_found_30d")
        .fetch_all(&a.db)
        .await
        .unwrap();
    assert!(nf.contains(&"/parking-permits".to_string()), "{nf:?}");
    assert!(!nf.iter().any(|p| p.starts_with("/admin")), "{nf:?}");
    let visits: i64 = sqlx::query_scalar("SELECT visits_30d FROM page_visits WHERE path = '/snow'")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert!(visits >= 1);
    let status = a.get("/admin/reports").await;
    assert!(
        status.body.contains("Speed for visitors"),
        "{}",
        status.body
    );
    assert!(status.body.contains("GET /admin/{*rest}") || status.body.contains("Slowest routes"));

    // R05: someone who may not change redirects reads the list and is offered none.
    let id = uuid::Uuid::now_v7();
    sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'person')")
        .bind(id)
        .execute(&a.db)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO person (id, name, email, status) VALUES ($1, 'Rae', 'rae@example.org', 'active')",
    )
    .bind(id)
    .execute(&a.db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO principal_role (principal_id, role_id, site_id)
         SELECT $1, id, site_only() FROM role WHERE slug = 'editor'",
    )
    .bind(id)
    .execute(&a.db)
    .await
    .unwrap();
    let editor = App {
        router: a.router.clone(),
        db: a.db.clone(),
        cookie: dev::mint_session_cookie(
            &a.db,
            &baseline::auth::AuthConfig::new(ORIGIN).unwrap(),
            id,
        )
        .await
        .unwrap(),
    };
    let page = editor
        .get("/admin/reports/not-found?redirect=%2Fparking-permits")
        .await;
    assert_eq!(page.status, StatusCode::OK);
    assert!(
        page.body.contains("nf-path\">/parking-permits<"),
        "{}",
        page.body
    );
    assert!(!page.body.contains("Make a redirect"), "{}", page.body);
    assert!(
        page.body
            .contains("Someone who can change redirects can send them to a page."),
        "{}",
        page.body
    );
    let r = editor
        .form(
            "/admin/reports/not-found/redirect",
            &[("from", "/parking-permits"), ("to", "/snow")],
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);

    // Make a redirect, first with a mistake.
    let page = a
        .get("/admin/reports/not-found?redirect=%2Fparking-permits")
        .await;
    assert!(page.body.contains("Make a redirect from"));
    let bad = a
        .form(
            "/admin/reports/not-found/redirect",
            &[("from", "/parking-permits"), ("to", "")],
        )
        .await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(bad.body.contains("aria-invalid=\"true\""));
    let ok = a
        .form(
            "/admin/reports/not-found/redirect",
            &[("from", "/parking-permits"), ("to", "/snow")],
        )
        .await;
    assert_eq!(ok.status, StatusCode::SEE_OTHER, "{}", ok.body);
    let after = a.get("/admin/reports/not-found").await;
    assert!(
        !after
            .body
            .contains("<span class=\"mono nf-path\">/parking-permits</span>"),
        "redirected addresses leave the list"
    );
}

#[tokio::test]
async fn link_checker_finds_and_clears_broken_links() {
    let db = baseline::db::test_database().await;
    let a = app(db).await;
    let id = a
        .page(
            "Harbormaster",
            "<p>See <a href=\"/no-such-page\">the old fees</a> and <a href=\"/harbor\">us</a>.</p>",
            "/harbor",
        )
        .await;
    let (checked, problems) = checks::links::check_all(&a.db).await.unwrap();
    assert_eq!((checked, problems), (2, 1));
    let page = a.get("/admin/reports/broken-links").await;
    assert!(
        page.body.contains("the old fees") && page.body.contains("Page not found"),
        "{}",
        page.body
    );
    assert!(page.body.contains("Fix in place"));
    assert!(page.body.contains(&format!("/admin/content/{id}/edit")));
    // Fixing the page clears it at the next check.
    let rev = a
        .api(
            "PUT",
            &format!("/api/v1/content/{id}/draft"),
            json!({"values": {"title": "Harbormaster"},
        "sections": [{"type": "text", "values": {"body": "<p>No links now.</p>"}}]}),
        )
        .await;
    assert!(rev.status.is_success(), "{}", rev.body);
    a.api(
        "POST",
        &format!("/api/v1/content/{id}/transitions"),
        json!({"action": "publish"}),
    )
    .await;
    checks::links::check_all(&a.db).await.unwrap();
    let open: i64 = sqlx::query_scalar("SELECT count(*) FROM link_problem WHERE fixed_at IS NULL")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(open, 0);
    assert!(
        a.get("/admin/reports/broken-links?show=fixed")
            .await
            .body
            .contains("the old fees")
    );
}

#[tokio::test]
async fn settings_take_effect() {
    let db = baseline::db::test_database().await;
    let a = app(db).await;
    // T01: errors beside the fields, then a save.
    let bad = a
        .form(
            "/admin/settings",
            &[
                ("name", ""),
                ("origin", "portalder"),
                ("time_zone", "Mars/Base"),
                ("language", "en"),
            ],
        )
        .await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(bad.body.contains("Enter the full address") && bad.body.contains("Choose a time zone"));
    let ok = a
        .form(
            "/admin/settings",
            &[
                ("name", "Port Alder"),
                ("origin", "https://portalder.gov"),
                ("time_zone", "America/Los_Angeles"),
                ("language", "en"),
                ("visibility", "open"),
            ],
        )
        .await;
    assert_eq!(ok.status, StatusCode::SEE_OTHER, "{}", ok.body);
    let site: (String, String) = sqlx::query_as("SELECT name, time_zone FROM site")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(site, ("Port Alder".into(), "America/Los_Angeles".into()));

    // T06: the cache rule reaches public pages.
    a.page("Library hours", "<p>Open daily.</p>", "/library")
        .await;
    let r = a
        .form(
            "/admin/settings/speed-and-cache",
            &[("enabled", "on"), ("ttl", "3600")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let page = a.send("GET", "/library", "", String::new()).await;
    assert_eq!(
        page.headers[header::CACHE_CONTROL],
        "public, max-age=0, s-maxage=3600, must-revalidate"
    );
    let r = a.form("/admin/settings/speed-and-cache/clear", &[]).await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    let saved: i64 = sqlx::query_scalar("SELECT count(*) FROM rendered_page")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(saved, 0);

    // T04: a new crop is made for every image.
    let bad = a
        .form(
            "/admin/settings/image-sizes",
            &[
                ("label", "Hero"),
                ("width", "9"),
                ("height", "500"),
                ("shape", "crop"),
            ],
        )
        .await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);
    let ok = a
        .form(
            "/admin/settings/image-sizes",
            &[
                ("label", "Hero"),
                ("width", "1600"),
                ("height", "500"),
                ("shape", "crop"),
            ],
        )
        .await;
    assert_eq!(ok.status, StatusCode::SEE_OTHER, "{}", ok.body);
    let crop: (i32, i32, String) = sqlx::query_as(
        "SELECT width, height, ratio_label FROM media_crop_style WHERE name = 'hero'",
    )
    .fetch_one(&a.db)
    .await
    .unwrap();
    assert_eq!(crop, (1600, 500, "16:5".into()));

    // T07: a bad address, then a test that goes through the mailer.
    let bad = a
        .form("/admin/settings/email/test", &[("to", "dana")])
        .await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(bad.body.contains("Enter an email address"));
    let ok = a
        .form(
            "/admin/settings/email/test",
            &[("to", "dana@portalder.gov")],
        )
        .await;
    assert_eq!(ok.status, StatusCode::SEE_OTHER);
    assert!(
        a.get("/admin/settings/email")
            .await
            .body
            .contains("Test email sent to dana@portalder.gov")
    );

    // T08: agents off refuses agent tokens at the gate; on again.
    let r = a
        .form(
            "/admin/settings/mcp-and-api",
            &[("policy", "draft"), ("rate", "60")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    // Settings are the site's own (`baseline::sites`): read them as a request for it would.
    let site = baseline::content::seed::ensure_site(&a.db).await.unwrap();
    let agents_on = || {
        baseline::sites::scope(site, async {
            baseline::admin::settings::runtime::agents_on()
        })
    };
    assert!(!agents_on().await);
    let r = a
        .form(
            "/admin/settings/mcp-and-api",
            &[("enabled", "on"), ("policy", "suggest"), ("rate", "0")],
        )
        .await;
    assert_eq!(r.status, StatusCode::SEE_OTHER);
    assert!(agents_on().await);

    // T11: the audit log cannot go under a year; retention removes old log lines.
    let bad = a
        .form(
            "/admin/settings/privacy-and-retention",
            &[
                ("activity_days", "30"),
                ("audit_days", "30"),
                ("submissions_days", "365"),
                ("revisions_keep", "50"),
                ("trash_days", "30"),
            ],
        )
        .await;
    assert_eq!(bad.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(bad.body.contains("cannot be kept for less than a year"));
    let ok = a
        .form(
            "/admin/settings/privacy-and-retention",
            &[
                ("activity_days", "30"),
                ("audit_days", "365"),
                ("submissions_days", "365"),
                ("revisions_keep", "50"),
                ("trash_days", "30"),
            ],
        )
        .await;
    assert_eq!(ok.status, StatusCode::SEE_OTHER);
    sqlx::query("INSERT INTO activity_log (at, level, source, message) VALUES (now() - interval '40 days', 'info', 'Jobs', 'old')")
        .execute(&a.db).await.unwrap();
    let removed = checks::retention::enforce(&a.db).await.unwrap();
    assert!(removed.activity >= 1);
    let export = a
        .form(
            "/admin/settings/privacy-and-retention/person",
            &[("email", dev::LOADTEST_ADMIN_EMAIL), ("do", "export")],
        )
        .await;
    assert_eq!(export.status, StatusCode::OK);
    assert_eq!(export.json()["person"]["email"], dev::LOADTEST_ADMIN_EMAIL);
    let none = a
        .form(
            "/admin/settings/privacy-and-retention/person",
            &[("email", "nobody@example.test"), ("do", "export")],
        )
        .await;
    assert_eq!(none.status, StatusCode::UNPROCESSABLE_ENTITY);

    // The settings API: read, change, refuse what the page would refuse.
    let all = a.get("/api/v1/settings").await.json();
    assert_eq!(all["cache"]["ttl_secs"], 3600);
    let r = a
        .api(
            "PATCH",
            "/api/v1/settings/privacy",
            json!({"audit_days": 30}),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = a
        .api("PATCH", "/api/v1/settings/cache", json!({"ttl_secs": 900}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}

#[tokio::test]
async fn reports_and_their_api() {
    let db = baseline::db::test_database().await;
    let a = app(db).await;
    checks::activity::log(
        &a.db,
        checks::activity::Level::Failed,
        "Email",
        "Email could not be sent: mailbox is full.",
    )
    .await;
    checks::activity::log(
        &a.db,
        checks::activity::Level::Info,
        "Search",
        "Search index rebuilt.",
    )
    .await;
    let log = a.get("/admin/reports/activity-log?level=failed").await;
    assert!(log.body.contains("mailbox is full") && !log.body.contains("Search index rebuilt"));
    let log = a.get("/admin/reports/activity-log?q=rebuilt").await;
    assert!(log.body.contains("Search index rebuilt") && !log.body.contains("mailbox is full"));
    let api = a.get("/api/v1/reports/activity?level=failed").await.json();
    assert_eq!(api["items"][0]["source"], "Email");
    let status = a.get("/api/v1/reports/status").await.json();
    assert!(
        status["checks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|c| c["name"] == "Broken links")
    );
    let r = a
        .api("POST", "/api/v1/reports/run", json!({"check": "links"}))
        .await;
    assert_eq!(r.status, StatusCode::OK);
    let queued: i64 = sqlx::query_scalar("SELECT count(*) FROM job WHERE kind = 'links.check_all'")
        .fetch_one(&a.db)
        .await
        .unwrap();
    assert_eq!(queued, 1);
    let csv = a.get("/admin/reports/inaccessible-pdfs.csv").await;
    assert!(csv.body.starts_with("File,Pages,Result"));
    assert_eq!(csv.headers[header::CONTENT_TYPE], "text/csv; charset=utf-8");
}

#[tokio::test]
async fn the_scheduler_enqueues_due_work_once() {
    let db = baseline::db::test_database().await;
    let first = checks::tick(&db).await.unwrap();
    assert!(first.contains(&baseline::search::SYNC_JOB), "{first:?}");
    assert!(
        !first.contains(&checks::links::JOB_ALL),
        "nightly work waits for the night"
    );
    let again = checks::tick(&db).await.unwrap();
    assert!(again.is_empty(), "{again:?}");
}

/// A live page with a newer draft over it is published wherever the admin names its status:
/// search and its full results, home, its author's page and Site basics' home page. (The list
/// and the editors: `admin::content::live_status_tests`.)
#[tokio::test]
async fn a_live_page_with_a_newer_draft_reads_the_same_everywhere() {
    let db = baseline::db::test_database().await;
    let a = app(db).await;
    let id = a.page("Winter parking", "<p>Move your car.</p>", "/").await;
    let r = a
        .api(
            "PUT",
            &format!("/api/v1/content/{id}/draft"),
            json!({"values": {"title": "Winter parking 2027"}, "sections": []}),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    search::sync(&a.db).await.unwrap();
    let me = dev::LOADTEST_ADMIN_ID;
    for uri in [
        "/admin".to_owned(),
        "/admin/search?q=parking".to_owned(),
        "/admin/search?in=content&q=parking".to_owned(),
        format!("/admin/people/{me}"),
        "/admin/settings".to_owned(),
    ] {
        let page = a.get(&uri).await;
        assert_eq!(page.status, StatusCode::OK, "{uri}");
        assert!(
            page.body.contains("Published, newer draft"),
            "{uri}: {}",
            page.body
        );
    }
    // The API's own field is the item's state, as before.
    let found = a.get("/api/v1/search/content?q=parking").await.json();
    assert_eq!(found["items"][0]["status"], "draft", "{found}");
}

/// `search.content`: each result's type and date, and one type at a time. A `published_only`
/// search gives the published revision's date; an editor's gives the latest one's.
#[tokio::test]
async fn the_content_search_says_the_type_and_the_date() {
    let db = baseline::db::test_database().await;
    let a = app(db).await;
    let r = a
        .api(
            "POST",
            "/api/v1/content-types",
            json!({"machine_name": "notice", "label": "Notice", "url_pattern": "/notices/{title}",
                   "fields": [{"name": "title", "label": "Title", "kind": "text", "required": true},
                              {"name": "posted", "label": "Posted", "kind": "date"}]}),
        )
        .await;
    assert!(r.status.is_success(), "{} {}", r.status, r.body);
    let r = a
        .api(
            "POST",
            "/api/v1/content",
            json!({"type": "notice", "path": "/notices/a",
                   "values": {"title": "Mooring season", "posted": "2027-01-02"}, "sections": []}),
        )
        .await;
    let id = r.json()["id"].as_str().unwrap().to_owned();
    a.act(&id, "publish").await;
    let r = a
        .api(
            "PUT",
            &format!("/api/v1/content/{id}/draft"),
            json!({"values": {"title": "Mooring xylophone", "posted": "2027-06-06"}, "sections": []}),
        )
        .await;
    assert!(r.status.is_success(), "{} {}", r.status, r.body);
    a.publish("/moorings", ("Mooring permits", "", "<p>Apply.</p>"))
        .await;
    search::sync(&a.db).await.unwrap();
    let find = async |query: &str| -> Vec<serde_json::Value> {
        let r = a.get(&format!("/api/v1/search/content?{query}")).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.json()["items"].as_array().unwrap().clone()
    };
    assert_eq!(find("q=mooring").await.len(), 2);
    let live = find("q=mooring&type=notice&published_only=true").await;
    assert_eq!(live.len(), 1);
    assert_eq!(live[0]["title"], "Mooring season");
    assert_eq!(live[0]["date"], "2027-01-02");
    // The label is where it was; the machine name is new.
    assert_eq!(live[0]["type"], "Notice");
    assert_eq!(live[0]["type_name"], "notice");
    let latest = find("q=mooring&type=notice").await;
    assert_eq!(latest[0]["title"], "Mooring xylophone");
    assert_eq!(latest[0]["date"], "2027-06-06");
    let pages = find("q=mooring&type=page").await;
    assert_eq!(pages.len(), 1);
    assert!(pages[0]["date"].is_null() && pages[0]["type_name"] == "page");
    assert!(find("q=mooring&type=news").await.is_empty());
    assert!(find("q=xylophone&published_only=true").await.is_empty());
}
