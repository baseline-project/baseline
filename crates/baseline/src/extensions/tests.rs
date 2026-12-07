//! Extensions against a real database, with the prebuilt sample packages
//! (crates/baseline-ext/tests/fixtures: hello.bext from examples/ext-hello, lab.bext from
//! examples/ext-lab). Two sites throughout, so every test also checks nothing leaks.
use crate::sites::scope;
use crate::sites::tests::{Two, two};
use axum::http::StatusCode;
use base64::Engine;
use serde_json::{Value, json};
use std::path::PathBuf;
use uuid::Uuid;

const A: &str = "portalder.gov";
const B: &str = "parks.portalder.gov";

fn v(body: &str) -> Value {
    serde_json::from_str(body).unwrap_or(Value::Null)
}

/// Found at run time: corgi's cache rejects build-time paths.
pub(crate) fn fixture(name: &str) -> Vec<u8> {
    let mut dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap());
    loop {
        for cand in [
            dir.join("crates/baseline-ext/tests/fixtures").join(name),
            dir.join("../baseline-ext/tests/fixtures").join(name),
        ] {
            if cand.is_file() {
                return std::fs::read(cand).unwrap();
            }
        }
        assert!(dir.pop(), "can't find the fixture {name}");
    }
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

async fn install(t: &Two, host: &str, pkg: &[u8]) -> (StatusCode, Value) {
    let (s, body) = t
        .send(
            "POST",
            host,
            "/api/v1/extensions",
            Some(json!({"package": b64(pkg)})),
        )
        .await;
    (s, v(&body))
}

/// A page with `sections`, published; returns its id.
async fn page(t: &Two, host: &str, path: &str, sections: Value) -> String {
    let (s, body) = t
        .send(
            "POST",
            host,
            "/api/v1/content",
            Some(
                json!({"type": "page", "values": {"title": path.trim_start_matches('/')},
                        "path": path, "sections": sections}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::CREATED, "{body}");
    let id = v(&body)["id"].as_str().unwrap().to_owned();
    let (s, body) = t
        .send(
            "POST",
            host,
            &format!("/api/v1/content/{id}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    id
}

async fn count(t: &Two, sql: &str) -> i64 {
    sqlx::query_scalar(sql).fetch_one(&t.db).await.unwrap()
}

async fn stored(t: &Two, site: Uuid, path: &str) -> Option<String> {
    sqlx::query_scalar("SELECT html FROM rendered_page WHERE site_id = $1 AND path = $2")
        .bind(site)
        .bind(path)
        .fetch_optional(&t.db)
        .await
        .unwrap()
}

#[tokio::test]
async fn an_installed_section_is_drawn_at_publish_and_served_from_the_store() {
    let t = two().await;
    let (s, ext) = install(&t, A, &fixture("hello.bext")).await;
    assert_eq!(s, StatusCode::OK, "{ext}");
    assert_eq!(ext["name"], "hello");
    assert_eq!(ext["unsigned"], true);
    assert_eq!(ext["enabled"], true);
    assert_eq!(ext["adds"][1]["name"], "hello.greeting");
    assert_eq!(ext["access"][0]["words"], "Reads Pages and Events");

    // Its section types are on the site, with their fields.
    let (_, types) = t.get(A, "/api/v1/section-types").await;
    assert!(
        types.contains("hello.greeting") && types.contains("hello.newest"),
        "{types}"
    );

    page(
        &t,
        A,
        "/welcome",
        json!([{"type": "hello.greeting", "values": {"heading": "Hello <world>", "message": "Pay a bill"}}]),
    )
    .await;
    let html = stored(&t, t.a, "/welcome")
        .await
        .expect("stored at publish");
    assert!(
        html.contains("<div class=\"section-hello-greeting\">"),
        "{html}"
    );
    assert!(html.contains("Hello &lt;world&gt;"), "{html}");
    // Ids are the section's own: two greetings on a page never clash.
    assert!(html.contains("<h2 id=\"s-"), "{html}");
    assert!(!html.contains("id=\"heading\""), "{html}");
    assert_eq!(
        count(&t, "SELECT count(*) FROM extension_fragment").await,
        1
    );
    let deps: Vec<String> =
        sqlx::query_scalar("SELECT dependencies FROM rendered_page WHERE path = '/welcome'")
            .fetch_one(&t.db)
            .await
            .unwrap();
    assert!(deps.contains(&"ext:hello".to_owned()), "{deps:?}");

    let (s, public) = t.get(A, "/welcome").await;
    assert_eq!(s, StatusCode::OK);
    assert!(public.contains("Pay a bill"));
}

#[tokio::test]
async fn extension_code_never_runs_while_a_visitor_waits() {
    let t = two().await;
    install(&t, A, &fixture("hello.bext")).await;
    let id = page(
        &t,
        A,
        "/welcome",
        json!([{"type": "hello.greeting", "values": {"heading": "Drawn at publish"}}]),
    )
    .await;
    // The store and the fragments are gone (say the theme changed and the fragment table was
    // emptied): a visitor gets the page without the section, nothing is stored, and the job
    // that draws it is queued.
    sqlx::query("DELETE FROM rendered_page")
        .execute(&t.db)
        .await
        .unwrap();
    sqlx::query("DELETE FROM extension_fragment")
        .execute(&t.db)
        .await
        .unwrap();
    let (s, html) = t.get(A, "/welcome").await;
    assert_eq!(s, StatusCode::OK);
    assert!(!html.contains("Drawn at publish"), "{html}");
    assert!(stored(&t, t.a, "/welcome").await.is_none());
    assert_eq!(
        count(&t, "SELECT count(*) FROM extension_fragment").await,
        0
    );
    let job: Value = sqlx::query_scalar("SELECT payload FROM job WHERE kind = 'extensions.render'")
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(job["pages"][0][0], id);

    // The job draws it; then visitors get it from the store.
    let item: Uuid = id.parse().unwrap();
    scope(t.a, async {
        let mut tx = t.db.begin().await.unwrap();
        crate::content::render::render_item(&mut tx, item)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    })
    .await;
    let (_, html) = t.get(A, "/welcome").await;
    assert!(html.contains("Drawn at publish"));
    // A rebuild of the page (the fragment is kept) needs no extension code either.
    sqlx::query("DELETE FROM rendered_page")
        .execute(&t.db)
        .await
        .unwrap();
    let (_, html) = t.get(A, "/welcome").await;
    assert!(html.contains("Drawn at publish"));
    assert!(stored(&t, t.a, "/welcome").await.is_some());
}

#[tokio::test]
async fn what_a_section_reads_becomes_a_dependency() {
    let t = two().await;
    install(&t, A, &fixture("hello.bext")).await;
    page(&t, A, "/first", json!([])).await;
    page(
        &t,
        A,
        "/news",
        json!([{"type": "hello.newest", "values": {"heading": "New here", "count": 5}}]),
    )
    .await;
    let html = stored(&t, t.a, "/news").await.unwrap();
    assert!(html.contains("href=\"/first\""), "{html}");
    let deps: Vec<String> = sqlx::query_scalar("SELECT dependencies FROM extension_fragment")
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(deps, vec!["listing:page"]);

    // Publishing another page drops the page and its fragment, and it is drawn again.
    page(&t, A, "/second", json!([])).await;
    assert!(stored(&t, t.a, "/news").await.is_none());
    assert_eq!(
        count(&t, "SELECT count(*) FROM extension_fragment").await,
        0
    );
    let news: Uuid = sqlx::query_scalar("SELECT id FROM content_item WHERE path = '/news'")
        .fetch_one(&t.db)
        .await
        .unwrap();
    scope(t.a, async {
        let mut tx = t.db.begin().await.unwrap();
        crate::content::render::render_item(&mut tx, news)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    })
    .await;
    let html = stored(&t, t.a, "/news").await.unwrap();
    assert!(html.contains("href=\"/second\""), "{html}");
}

#[tokio::test]
async fn unsigned_packages_need_the_server_to_allow_them() {
    let t = two().await;
    let site = t.a;
    let err = scope(
        site,
        super::install(
            &t.db,
            false,
            crate::auth::dev::LOADTEST_ADMIN_ID,
            &fixture("hello.bext"),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(err.status, StatusCode::FORBIDDEN);
    assert_eq!(err.code, "unsigned_off");
    assert_eq!(count(&t, "SELECT count(*) FROM extension").await, 0);
}

#[tokio::test]
async fn bad_packages_are_refused_with_the_reason() {
    let t = two().await;
    let lab = baseline_ext::Package::read(&fixture("lab.bext")).unwrap();
    let make = |manifest: &str, sample: Option<&str>| {
        let mut files: Vec<(&str, &[u8])> = vec![
            ("extension.toml", manifest.as_bytes()),
            ("component.wasm", &lab.wasm),
        ];
        if let Some(s) = sample {
            files.push(("sample.json", s.as_bytes()));
        }
        baseline_ext::package::tar(&files)
    };
    // It reads content but its manifest does not ask to: refused when linking.
    let no_read = lab.manifest_text.replace("read = [\"page\"]", "");
    let (s, body) = install(&t, A, &make(&no_read, None)).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "invalid_component", "{body}");
    assert!(
        body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("read = [...]"),
        "{body}"
    );

    // A sample that blocks some visitors is refused.
    let (s, body) = install(&t, A, &make(&lab.manifest_text, Some(r#"{"nasty": {}}"#))).await;
    assert_eq!(s, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "inaccessible", "{body}");

    // A name that is a part of Baseline.
    let forms = lab
        .manifest_text
        .replace("name = \"lab\"", "name = \"forms\"");
    let (s, body) = install(&t, A, &make(&forms, None)).await;
    assert_eq!(
        (s, body["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("reserved_name"))
    );

    // Not a package at all.
    let (s, body) = install(&t, A, b"hello").await;
    assert_eq!(
        (s, body["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("invalid_package"))
    );

    // Twice.
    assert_eq!(
        install(&t, A, &fixture("hello.bext")).await.0,
        StatusCode::OK
    );
    assert_eq!(
        install(&t, A, &fixture("hello.bext")).await.0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn output_is_sanitised_and_checked_like_any_section() {
    let t = two().await;
    let (s, body) = install(&t, A, &fixture("lab.bext")).await;
    assert_eq!(s, StatusCode::OK, "{body}");
    page(
        &t,
        A,
        "/nasty",
        json!([{"type": "lab.nasty", "values": {}}]),
    )
    .await;
    let html = stored(&t, t.a, "/nasty").await.unwrap();
    assert!(html.contains("<p>Hello</p>"), "{html}");
    for bad in ["<script", "onclick", "style=\"color", "<iframe", "evil"] {
        assert!(!html.contains(bad), "{bad} in {html}");
    }
    // The editor's accessibility check (C16) sees the image with no description.
    let item: Uuid = sqlx::query_scalar("SELECT id FROM content_item WHERE path = '/nasty'")
        .fetch_one(&t.db)
        .await
        .unwrap();
    let report = scope(t.a, async {
        let mut c = t.db.acquire().await.unwrap();
        let sts = crate::content::types::section_types(&mut c).await.unwrap();
        let sections: Vec<crate::content::validate::Section> = serde_json::from_value(
            sqlx::query_scalar::<_, Value>(
                "SELECT r.sections FROM content_item i JOIN content_revision r ON r.id = i.published_revision_id WHERE i.id = $1",
            )
            .bind(item)
            .fetch_one(&t.db)
            .await
            .unwrap(),
        )
        .unwrap();
        let (html, _) = crate::admin::content::checks::render_sections(
            &mut c,
            t.a,
            "Nasty",
            &serde_json::Map::new(),
            &sections,
            &sts,
        )
        .await
        .unwrap();
        crate::admin::content::checks::check_sections(&html)
    })
    .await;
    assert!(
        report.problems().any(|i| i.check == "images"),
        "{:?}",
        report.issues
    );
}

#[tokio::test]
async fn three_crashes_in_a_row_turn_an_extension_off() {
    let t = two().await;
    install(&t, A, &fixture("lab.bext")).await;
    let id: Uuid = page(&t, A, "/spin", json!([{"type": "lab.spin", "values": {}}]))
        .await
        .parse()
        .unwrap();
    // Published: the section crashed once and drew nothing; the page is there.
    let (s, html) = t.get(A, "/spin").await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("<h1>spin</h1>"), "{html}");
    for _ in 0..2 {
        scope(t.a, async {
            let mut tx = t.db.begin().await.unwrap();
            crate::content::render::render_item(&mut tx, id)
                .await
                .unwrap();
            tx.commit().await.unwrap();
        })
        .await;
    }
    let (_, ext) = t.get(A, "/api/v1/extensions/lab").await;
    let ext = v(&ext);
    assert_eq!(ext["enabled"], false, "{ext}");
    assert!(
        ext["off_reason"]
            .as_str()
            .unwrap()
            .contains("took too long"),
        "{ext}"
    );
    // Turned on again by a person, it starts counting afresh.
    let (s, _) = t
        .send("POST", A, "/api/v1/extensions/lab/enable", Some(json!({})))
        .await;
    assert_eq!(s, StatusCode::OK);
    let traps: i32 = sqlx::query_scalar("SELECT traps FROM extension")
        .fetch_one(&t.db)
        .await
        .unwrap();
    assert_eq!(traps, 0);
}

#[tokio::test]
async fn off_and_removed_extensions_keep_their_sections_in_pages() {
    let t = two().await;
    install(&t, A, &fixture("hello.bext")).await;
    let id = page(
        &t,
        A,
        "/welcome",
        json!([{"type": "hello.greeting", "values": {"heading": "Hi there"}}]),
    )
    .await;
    jobs_clear(&t).await;

    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/extensions/hello/disable",
            Some(json!({})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(v(&body)["enabled"], false);
    // The page is dropped and queued to be drawn again, without the section.
    assert!(stored(&t, t.a, "/welcome").await.is_none());
    assert_eq!(
        count(
            &t,
            "SELECT count(*) FROM job WHERE kind = 'extensions.render'"
        )
        .await,
        1
    );
    let (_, types) = t.get(A, "/api/v1/section-types").await;
    assert!(!types.contains("hello.greeting"));
    // An editor can still save the page: the section stays, drawing nothing.
    let (s, body) = t.get(A, &format!("/api/v1/content/{id}")).await;
    assert_eq!(s, StatusCode::OK);
    let sections = v(&body)["latest_revision"]["sections"].clone();
    let (s, body) = t
        .send(
            "PUT",
            A,
            &format!("/api/v1/content/{id}/draft"),
            Some(json!({"values": {"title": "Welcome again"}, "sections": sections})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(
        v(&body)["latest_revision"]["sections"][0]["type"],
        "hello.greeting"
    );

    // Removed: gone from the list; the section is still in the page.
    let (s, _) = t.send("DELETE", A, "/api/v1/extensions/hello", None).await;
    assert_eq!(s, StatusCode::OK);
    let (s, _) = t.get(A, "/api/v1/extensions/hello").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, types) = t.get(A, "/api/v1/section-types").await;
    assert!(!types.contains("hello.greeting"));
    // Installed again, the section shows again.
    install(&t, A, &fixture("hello.bext")).await;
    let item: Uuid = id.parse().unwrap();
    scope(t.a, async {
        let mut tx = t.db.begin().await.unwrap();
        crate::content::render::render_item(&mut tx, item)
            .await
            .unwrap();
        tx.commit().await.unwrap();
    })
    .await;
    assert!(
        stored(&t, t.a, "/welcome")
            .await
            .unwrap()
            .contains("Hi there")
    );

    // Baseline's own modules can't be removed.
    let (s, body) = t.send("DELETE", A, "/api/v1/extensions/forms", None).await;
    assert_eq!(
        (s, v(&body)["error"]["code"].as_str()),
        (StatusCode::BAD_REQUEST, Some("built_in"))
    );
}

async fn jobs_clear(t: &Two) {
    sqlx::query("DELETE FROM job").execute(&t.db).await.unwrap();
}

/// Extensions are per site: nothing installed on one shows, runs or can be changed on another.
#[tokio::test]
async fn extensions_do_not_leak_between_sites() {
    let t = two().await;
    t.admin_of(t.b).await;
    install(&t, A, &fixture("hello.bext")).await;
    page(
        &t,
        A,
        "/welcome",
        json!([{"type": "hello.greeting", "values": {"heading": "On A"}}]),
    )
    .await;

    let (_, list_b) = t.get(B, "/api/v1/extensions").await;
    let names: Vec<String> = v(&list_b)["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["name"].as_str().unwrap().to_owned())
        .collect();
    assert!(!names.contains(&"hello".to_owned()), "{names:?}");
    assert!(names.contains(&"forms".to_owned()));
    let (_, list_a) = t.get(A, "/api/v1/extensions").await;
    assert!(list_a.contains("\"hello\""));

    for (method, uri) in [
        ("GET", "/api/v1/extensions/hello"),
        ("POST", "/api/v1/extensions/hello/enable"),
        ("POST", "/api/v1/extensions/hello/disable"),
        ("DELETE", "/api/v1/extensions/hello"),
    ] {
        let body = (method == "POST").then(|| json!({}));
        let (s, _) = t.send(method, B, uri, body).await;
        assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri} on B");
    }
    let (s, _) = t.get(B, "/admin/extend/hello").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (_, e01_b) = t.get(B, "/admin/extend").await;
    assert!(!e01_b.contains("Hello"), "{e01_b}");

    // Its section types don't exist on B.
    let (_, types) = t.get(B, "/api/v1/section-types").await;
    assert!(!types.contains("hello."), "{types}");
    let (s, body) = t
        .send(
            "POST",
            B,
            "/api/v1/content",
            Some(
                json!({"type": "page", "values": {"title": "Sneaky"}, "path": "/sneaky",
                        "sections": [{"type": "hello.greeting", "values": {"heading": "x"}}]}),
            ),
        )
        .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
    assert!(body.contains("unknown_section_type"), "{body}");

    // B can install its own copy; turning A's off leaves B's on.
    let (s, _) = install(&t, B, &fixture("hello.bext")).await;
    assert_eq!(s, StatusCode::OK);
    t.send(
        "POST",
        A,
        "/api/v1/extensions/hello/disable",
        Some(json!({})),
    )
    .await;
    let (_, b) = t.get(B, "/api/v1/extensions/hello").await;
    assert_eq!(v(&b)["enabled"], true);
    // Fragments and pages stay with their site.
    let sites: Vec<Uuid> = sqlx::query_scalar("SELECT DISTINCT site_id FROM extension_fragment")
        .fetch_all(&t.db)
        .await
        .unwrap();
    assert!(sites.iter().all(|s| *s == t.a));
    // First-party modules are per site too.
    t.send(
        "POST",
        B,
        "/api/v1/extensions/search/disable",
        Some(json!({})),
    )
    .await;
    let (s, _) = t.get(B, "/search?q=x").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t.get(A, "/search?q=x").await;
    assert_eq!(s, StatusCode::OK);
}

#[tokio::test]
async fn first_party_modules_turn_off_and_on() {
    let t = two().await;
    let (s, body) = t
        .send(
            "POST",
            A,
            "/api/v1/extensions/search/disable",
            Some(json!({})),
        )
        .await;
    assert_eq!(s, StatusCode::OK, "{body}");
    assert_eq!(v(&body)["built_in"], true);
    assert_eq!(v(&body)["enabled"], false);
    let (s, _) = t.get(A, "/search?q=permit").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    let (s, _) = t.get(A, "/admin/content/import").await;
    assert_eq!(s, StatusCode::OK);
    t.send(
        "POST",
        A,
        "/api/v1/extensions/import/disable",
        Some(json!({})),
    )
    .await;
    let (s, _) = t.get(A, "/admin/content/import").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    t.send(
        "POST",
        A,
        "/api/v1/extensions/search/enable",
        Some(json!({})),
    )
    .await;
    let (s, _) = t.get(A, "/search?q=permit").await;
    assert_eq!(s, StatusCode::OK);
    let (_, list) = t.get(A, "/api/v1/extensions").await;
    let list = v(&list);
    let import = list["extensions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["name"] == "import")
        .unwrap();
    assert_eq!(import["enabled"], false);
}

#[tokio::test]
async fn the_screens_work_without_javascript() {
    let t = two().await;
    install(&t, A, &fixture("hello.bext")).await;
    let (s, e01) = t.get(A, "/admin/extend").await;
    assert_eq!(s, StatusCode::OK);
    assert!(e01.contains("Hello") && e01.contains("Unsigned") && e01.contains("Forms"));
    assert!(
        e01.contains("role=\"switch\" aria-checked=\"true\" aria-label=\"Hello\""),
        "{e01}"
    );
    let (s, e02) = t.get(A, "/admin/extend/hello").await;
    assert_eq!(s, StatusCode::OK);
    for want in [
        "Three sections: <strong>Greeting</strong>, <strong>Newest pages</strong> and <strong>Public holidays</strong>",
        "Reads Pages",
        "Sends the country code in its settings to date.nager.at.",
        "Not verified",
        "from a file, by",
        "Nobody has checked who made this extension",
    ] {
        assert!(e02.contains(want), "{want} missing");
    }
    // The switch is a form post.
    let (s, _) = t
        .send_form(A, "/admin/extend/hello/toggle", "on=0&back=list")
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (_, e02) = t.get(A, "/admin/extend/hello").await;
    assert!(e02.contains("Turn on"));
    // Remove asks first, then removes.
    let (s, dlg) = t.get(A, "/admin/extend/hello/remove").await;
    assert_eq!(s, StatusCode::OK);
    assert!(dlg.contains("Remove Hello?") && dlg.contains("role=\"dialog\""));
    let (s, _) = t.send_form(A, "/admin/extend/hello/remove", "").await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (s, _) = t.get(A, "/admin/extend/hello").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
    // A built-in one has no Remove.
    let (_, forms) = t.get(A, "/admin/extend/forms").await;
    assert!(forms.contains("With Baseline") && !forms.contains("/admin/extend/forms/remove"));
}

#[tokio::test]
async fn turning_off_what_is_in_use_asks_first() {
    let t = two().await;
    install(&t, A, &fixture("hello.bext")).await;
    page(
        &t,
        A,
        "/welcome",
        json!([{"type": "hello.greeting", "values": {"heading": "Hi"}}]),
    )
    .await;
    // From E01: the switch asks first, because a page uses its section.
    let res = t
        .send_form(A, "/admin/extend/hello/toggle", "on=0&back=list")
        .await;
    assert_eq!(res.0, StatusCode::SEE_OTHER);
    let (_, ext) = t.get(A, "/api/v1/extensions/hello").await;
    assert_eq!(v(&ext)["enabled"], true, "nothing changed yet");
    let (s, dlg) = t.get(A, "/admin/extend/hello/off?back=list").await;
    assert_eq!(s, StatusCode::OK);
    assert!(dlg.contains("Turn Hello off?"), "{dlg}");
    assert!(
        dlg.contains("Hello: the Greeting section stops showing on 1 page."),
        "{dlg}"
    );
    assert!(dlg.contains("name=\"confirm\" value=\"1\""));
    let (s, _) = t
        .send_form(A, "/admin/extend/hello/toggle", "on=0&back=list&confirm=1")
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (_, ext) = t.get(A, "/api/v1/extensions/hello").await;
    assert_eq!(v(&ext)["enabled"], false);
    // Turning on never asks.
    let (s, _) = t
        .send_form(A, "/admin/extend/hello/toggle", "on=1&back=list")
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let (_, ext) = t.get(A, "/api/v1/extensions/hello").await;
    assert_eq!(v(&ext)["enabled"], true);
    // A built-in page says why it has no Remove, and links what it adds while on.
    let (_, forms) = t.get(A, "/admin/extend/forms").await;
    assert!(forms.contains("Comes with Baseline. It can be turned off, not removed."));
    assert!(forms.contains("ex-add-link\" href=\"/admin/structure/forms\""));
    t.send(
        "POST",
        A,
        "/api/v1/extensions/import/disable",
        Some(json!({})),
    )
    .await;
    let (_, import) = t.get(A, "/admin/extend/import").await;
    assert!(!import.contains("ex-add-link\" href=\"/admin/content/import\""));
    // E01: the three tabs with their counts; the names link to E02.
    let (_, e01) = t.get(A, "/admin/extend").await;
    assert!(
        e01.contains("Installed</span><span class=\"chip-count\">6</span>"),
        "{e01}"
    );
    assert!(e01.contains("href=\"/admin/extend/updates\""));
    assert!(e01.contains("href=\"/admin/extend/hello\""));
}
