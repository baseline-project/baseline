//! A listing narrowed by a field of its type, against a real Postgres.
use super::calendar_tests::{App, same_words, town};
use axum::http::StatusCode;
use serde_json::{Value, json};

/// The titles in the page's first list, in order.
fn titles(html: &str) -> Vec<String> {
    html.split("<p class=\"listing-title\"><a href=\"")
        .skip(1)
        .filter_map(|l| Some(l.split_once('>')?.1.split_once('<')?.0.to_owned()))
        .collect()
}

fn nav(html: &str) -> &str {
    html.split("<nav class=\"listing-filter\"")
        .nth(1)
        .and_then(|n| n.split("</nav>").next())
        .unwrap_or("")
}

/// Notices of three kinds, two of them used on live pages.
async fn notices() -> App {
    let a = town().await;
    a.ok(
        "POST",
        "/api/v1/content-types",
        json!({
        "machine_name": "notice", "label": "Notice", "url_pattern": "/notices/{title}",
        "fields": [
            {"name": "title", "label": "Title", "kind": "text", "required": true},
            {"name": "posted", "label": "Posted", "kind": "date"},
            {"name": "notice_type", "label": "Notice type", "kind": "list", "options": [
                {"value": "hearing", "label": "Public hearing"},
                {"value": "bid", "label": "Bids & proposals"},
                {"value": "closure", "label": "Closure"}]}]}),
    )
    .await;
    a.ok(
        "POST",
        "/api/v1/listings",
        json!({"label": "Notices", "content_type": "notice", "sort": "f:posted:desc",
        "per_page": 2, "fields": ["title", "f:posted"]}),
    )
    .await;
    for (n, kind) in [
        (1, "hearing"),
        (2, "closure"),
        (3, "hearing"),
        (4, "closure"),
        (5, "hearing"),
    ] {
        a.publish("notice", &format!("/notices/{n}"),
            json!({"title": format!("Notice {n}"), "posted": format!("2027-01-0{n}"), "notice_type": kind}), json!([])).await;
    }
    a
}

fn section(values: Value) -> Value {
    json!([{"type": "listing", "values": values}])
}

#[tokio::test]
async fn a_listing_is_narrowed_to_one_value_and_never_stored_that_way() {
    let a = notices().await;
    // Of a draft, and of a draft over a live page: nobody's yet.
    a.draft(
        "notice",
        "/notices/draft",
        json!({"title": "Secret", "notice_type": "bid"}),
        json!([]),
    )
    .await;
    a.publish(
        "page",
        "/notices",
        json!({"title": "Notices"}),
        section(json!({"heading": "Latest", "listing": "notices", "filter": "notice_type"})),
    )
    .await;
    let whole = a.page("/notices").await;
    assert_eq!(titles(&whole.body), ["Notice 5", "Notice 4"]);
    let id = whole
        .body
        .split("aria-labelledby=\"s-")
        .nth(1)
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert!(whole.body.contains(&format!(
        "<h2 id=\"s-{id}\">Latest</h2>\n<nav class=\"listing-filter\" aria-labelledby=\"s-{id}-filter\"><p id=\"s-{id}-filter\">Notice type</p><ul>\
         <li><a href=\"/notices\" aria-current=\"true\">All</a></li>\
         <li><a href=\"/notices?type=public-hearing\">Public hearing</a></li>\
         <li><a href=\"/notices?type=closure\">Closure</a></li></ul></nav>\n<ul class=\"listing-items\">")), "{}", whole.body);
    assert!(a.stored("/notices").await);

    let some = a.page("/notices?type=public-hearing").await;
    assert_eq!(titles(&some.body), ["Notice 5", "Notice 3"]);
    assert!(nav(&some.body).contains(
        "<a href=\"/notices?type=public-hearing\" aria-current=\"true\">Public hearing</a>"
    ));
    assert!(nav(&some.body).contains("<a href=\"/notices\">All</a>"));
    // Its own address for search engines, and its pager keeps the choice.
    assert!(some.body.contains(
        "<link rel=\"canonical\" href=\"https://town.example/notices?type=public-hearing\">"
    ));
    assert!(some.body.contains("<p>Page 1 of 2</p>"));
    assert!(
        some.body
            .contains("href=\"?type=public-hearing&amp;page=2\" rel=\"next\""),
        "{}",
        some.body
    );
    let last = a.page("/notices?type=public-hearing&page=2").await;
    assert_eq!(titles(&last.body), ["Notice 1"]);
    assert!(
        last.body
            .contains("href=\"?type=public-hearing&amp;page=1\" rel=\"prev\"")
    );
    assert!(last.body.contains("<link rel=\"canonical\" href=\"https://town.example/notices?type=public-hearing&#38;page=2\">"), "{}", last.body);

    // What is stored is the whole list, whatever was asked for between.
    let stored: Vec<(String, String)> = sqlx::query_as("SELECT path, html FROM rendered_page WHERE path LIKE '/notices%' AND path NOT LIKE '/notices/%'")
        .fetch_all(&a.db).await.unwrap();
    assert_eq!(stored.len(), 1);
    // As sent, but for what the server adds to each answer.
    assert_eq!(stored[0].0, "/notices");
    assert_eq!(titles(&stored[0].1), titles(&whole.body));
    assert_eq!(nav(&stored[0].1), nav(&whole.body));
    sqlx::query("DELETE FROM rendered_page")
        .execute(&a.db)
        .await
        .unwrap();
    a.page("/notices?type=closure").await;
    assert!(!a.stored("/notices").await, "nothing is stored for it");
    let again = a.page("/notices").await.body;
    assert_eq!(
        (titles(&again), nav(&again)),
        (titles(&whole.body), nav(&whole.body))
    );

    // A value nobody has, one no live page has, or nonsense: the whole list, at its own address.
    for q in ["bids-proposals", "nonsense", "", "%22%3E%3Cb%3E"] {
        let r = a.page(&format!("/notices?type={q}")).await;
        assert_eq!(r.status, StatusCode::OK);
        assert_eq!(titles(&r.body), ["Notice 5", "Notice 4"], "{q}");
        assert!(
            r.body.contains("href=\"https://town.example/notices\">") && !r.body.contains("><b>")
        );
    }
    // The first live page of the third kind brings its link.
    a.publish(
        "notice",
        "/notices/6",
        json!({"title": "Notice 6", "notice_type": "bid"}),
        json!([]),
    )
    .await;
    assert!(
        nav(&a.page("/notices").await.body)
            .contains("<a href=\"/notices?type=bids-proposals\">Bids &amp; proposals</a>")
    );
    assert_eq!(
        same_words(&a.page("/notices").await.body),
        Vec::<String>::new()
    );
}

#[tokio::test]
async fn it_is_offered_only_where_there_is_something_to_choose() {
    let a = notices().await;
    let shown = async |path: &str, values: Value| {
        a.publish("page", path, json!({"title": "P"}), section(values))
            .await;
        a.page(path).await.body.contains("listing-filter")
    };
    assert!(shown("/a", json!({"listing": "notices", "filter": "notice_type"})).await);
    // Not on a calendar, nor under a list of the first items alone; not by a field whose values
    // are not a set, nor by one that is not there.
    assert!(
        !shown(
            "/b",
            json!({"listing": "notices", "filter": "notice_type", "display": "calendar"})
        )
        .await
    );
    assert!(
        !shown(
            "/c",
            json!({"listing": "notices", "filter": "notice_type", "first_only": true})
        )
        .await
    );
    for f in ["title", "posted", "gone"] {
        assert!(
            !shown(
                &format!("/d-{f}"),
                json!({"listing": "notices", "filter": f})
            )
            .await,
            "{f}"
        );
    }
    // The listing's own rules come first: with hearings alone, there is one value.
    a.ok(
        "PUT",
        "/api/v1/listings/notices",
        json!({"label": "Notices", "content_type": "notice", "fields": ["title"],
        "filters": {"rules": [{"kind": "published_before", "date": "2020-01-01"}]}}),
    )
    .await;
    assert!(!a.page("/a").await.body.contains("listing-filter"));
    // The editors offer the type's fields that have a set of values.
    let id: String = sqlx::query_scalar("SELECT id::text FROM content_item WHERE path = '/a'")
        .fetch_one(&a.db)
        .await
        .unwrap();
    let form = a.screen(&format!("/admin/content/{id}")).await;
    assert!(
        form.contains("<option value=\"notice_type\" selected>Notice type</option>")
            && !form.contains("<option value=\"posted\""),
        "{form}"
    );
    let inline = a.screen(&format!("/admin/content/{id}/edit")).await;
    assert!(
        inline.contains("\"filters\":[[\"notice_type\",\"Notice type\"]]"),
        "{inline}"
    );
}

/// By terms: several to an item, in the order of their names; and in another language, at that
/// language's address.
#[tokio::test]
async fn terms_narrow_a_listing_too() {
    let a = town().await;
    let r = a
        .call(
            "POST",
            "/api/v1/languages",
            json!({"code": "es", "live": true}),
        )
        .await;
    assert!(r.status.is_success(), "{}", r.body);
    a.ok(
        "POST",
        "/api/v1/vocabularies",
        json!({"label": "Topics", "machine_name": "topics"}),
    )
    .await;
    let mut ids = Vec::new();
    for t in ["Water", "Boats"] {
        let v = a
            .ok(
                "POST",
                "/api/v1/vocabularies/topics/terms",
                json!({"name": t}),
            )
            .await;
        ids.push(v["id"].as_str().unwrap().to_owned());
    }
    a.ok("POST", "/api/v1/content-types", json!({
        "machine_name": "story", "label": "Story", "url_pattern": "/stories/{title}",
        "fields": [{"name": "title", "label": "Title", "kind": "text", "required": true},
                   {"name": "topics", "label": "Topic", "kind": "reference", "target": "term", "cardinality": 0}]})).await;
    a.ok(
        "POST",
        "/api/v1/listings",
        json!({"label": "Stories", "content_type": "story", "sort": "title", "fields": ["title"]}),
    )
    .await;
    for (t, topics) in [
        ("Alewives", vec![0, 1]),
        ("Bilges", vec![1]),
        ("Culverts", vec![0]),
    ] {
        let topics: Vec<&String> = topics.into_iter().map(|i: usize| &ids[i]).collect();
        a.publish(
            "story",
            &format!("/stories/{}", t.to_lowercase()),
            json!({"title": t, "topics": topics}),
            json!([]),
        )
        .await;
    }
    a.publish(
        "page",
        "/stories",
        json!({"title": "Stories"}),
        section(json!({"listing": "stories", "filter": "topics"})),
    )
    .await;
    let html = a.page("/stories?type=water").await.body;
    assert_eq!(titles(&html), ["Alewives", "Culverts"]);
    assert!(nav(&html).contains("<li><a href=\"/stories?type=boats\">Boats</a></li><li><a href=\"/stories?type=water\" aria-current=\"true\">Water</a></li>"), "{html}");
    let html = a.page("/es/stories?type=boats").await.body;
    assert_eq!(titles(&html), ["Alewives", "Bilges"]);
    assert!(
        nav(&html).contains("<a href=\"/es/stories?type=water\""),
        "{html}"
    );
}

/// `listings::filter::field` and `content_choice_fields` (migration 1227) mean the same fields.
#[tokio::test]
async fn the_database_keeps_the_values_of_the_fields_a_list_is_narrowed_by() {
    let a = notices().await;
    let fields = json!([
        {"name": "title", "label": "Title", "kind": "text"},
        {"name": "kind", "label": "Kind", "kind": "list", "options": [{"value": "a", "label": "A"}]},
        {"name": "kinds", "label": "Kinds", "kind": "list", "cardinality": 0,
         "options": [{"value": "a", "label": "A"}]},
        {"name": "topics", "label": "Topics", "kind": "reference", "target": "term",
         "vocabularies": ["topics"], "cardinality": 3},
        {"name": "office", "label": "Office", "kind": "reference", "target": "content"},
        {"name": "posted", "label": "Posted", "kind": "date"}]);
    let kept: Vec<String> = sqlx::query_scalar("SELECT unnest(content_choice_fields($1))")
        .bind(&fields)
        .fetch_all(&a.db)
        .await
        .unwrap();
    let defs: Vec<crate::content::schema::FieldDef> = serde_json::from_value(fields).unwrap();
    let ours: Vec<&str> = defs
        .iter()
        .filter(|f| super::filter::field(&defs, &f.name).is_some())
        .map(|f| f.name.as_str())
        .collect();
    assert_eq!(ours, ["kind", "kinds", "topics"]);
    assert_eq!(kept, ours);
    // One value, several, one twice, none and nothing that is a value.
    let of = async |values: Value| -> Option<Vec<String>> {
        sqlx::query_scalar("SELECT content_choices(ARRAY['kind', 'kinds'], $1)")
            .bind(values)
            .fetch_one(&a.db)
            .await
            .unwrap()
    };
    assert_eq!(
        of(json!({"kind": "a", "kinds": ["b", "a", "b"], "title": "x"})).await,
        Some(vec!["kind=a".into(), "kinds=a".into(), "kinds=b".into()])
    );
    for none in [
        json!({}),
        json!({"kind": "", "kinds": []}),
        json!({"kind": null, "kinds": {"a": 1}}),
    ] {
        assert_eq!(of(none.clone()).await, None, "{none}");
    }
}

#[tokio::test]
async fn an_items_values_are_the_published_ones_whatever_changes() {
    let a = notices().await;
    let kept = async |path: &str| -> Option<Vec<String>> {
        sqlx::query_scalar("SELECT live_choices FROM content_item WHERE path = $1")
            .bind(path)
            .fetch_one(&a.db)
            .await
            .unwrap()
    };
    let hearing = Some(vec!["notice_type=hearing".to_owned()]);
    assert_eq!(kept("/notices/1").await, hearing);
    // A draft: not until it is published. A live page's new draft changes nothing.
    let id = a
        .draft(
            "notice",
            "/notices/new",
            json!({"title": "New", "notice_type": "hearing"}),
            json!([]),
        )
        .await;
    assert_eq!(kept("/notices/new").await, None);
    a.act(&id, "publish").await;
    assert_eq!(kept("/notices/new").await, hearing);
    a.save(&id, json!({"title": "New", "notice_type": "bid"}))
        .await;
    assert_eq!(kept("/notices/new").await, hearing);
    a.act(&id, "publish").await;
    assert_eq!(
        kept("/notices/new").await,
        Some(vec!["notice_type=bid".to_owned()])
    );
    a.act(&id, "unpublish").await;
    assert_eq!(kept("/notices/new").await, None);

    // The type loses the field, and gets it back.
    let set = async |fields: &str| {
        sqlx::query(&format!(
            "UPDATE content_type SET fields = {fields} WHERE machine_name = 'notice'"
        ))
        .execute(&a.db)
        .await
        .unwrap();
    };
    set("fields - 2 || jsonb_build_array(jsonb_set(fields -> 2, '{kind}', '\"text\"'))").await;
    assert_eq!(kept("/notices/1").await, None);
    set("fields - 2 || jsonb_build_array(jsonb_set(fields -> 2, '{kind}', '\"list\"'))").await;
    assert_eq!(kept("/notices/1").await, hearing);
}

/// The pager's numbers come with the values, in one pass: they are what counting the list says,
/// for an item with several values and for one with none.
#[tokio::test]
async fn the_values_come_with_how_many_items_have_them() {
    let a = town().await;
    a.ok(
        "POST",
        "/api/v1/content-types",
        json!({"machine_name": "job", "label": "Job", "url_pattern": "/jobs/{title}", "fields": [
            {"name": "title", "label": "Title", "kind": "text", "required": true},
            {"name": "kinds", "label": "Kind", "kind": "list", "cardinality": 0, "options": [
                {"value": "full", "label": "Full time"},
                {"value": "summer", "label": "Summer"},
                {"value": "night", "label": "Nights"}]},
            {"name": "kinds2", "label": "Other", "kind": "list", "options": [
                {"value": "full", "label": "Full"}]}]}),
    )
    .await;
    a.ok(
        "POST",
        "/api/v1/listings",
        json!({"label": "Jobs", "content_type": "job", "sort": "title", "per_page": 1, "fields": ["title"]}),
    )
    .await;
    for (n, kinds) in [
        json!(["full"]),
        json!(["full", "summer"]),
        json!(["summer", "full", "night"]),
        json!([]),
    ]
    .into_iter()
    .enumerate()
    {
        a.publish(
            "job",
            &format!("/jobs/{n}"),
            json!({"title": format!("Job {n}"), "kinds": kinds, "kinds2": "full"}),
            json!([]),
        )
        .await;
    }
    let mut c = a.db.acquire().await.unwrap();
    let site: uuid::Uuid = sqlx::query_scalar("SELECT id FROM site")
        .fetch_one(&mut *c)
        .await
        .unwrap();
    let l = super::find(&mut c, site, "jobs").await.unwrap().unwrap();
    let fields: Value =
        sqlx::query_scalar("SELECT fields FROM content_type WHERE machine_name = 'job'")
            .fetch_one(&mut *c)
            .await
            .unwrap();
    let fields: Vec<crate::content::schema::FieldDef> = serde_json::from_value(fields).unwrap();
    let field = super::filter::field(&fields, "kinds").unwrap();
    let mut said = Vec::new();
    for asked in [
        None,
        Some("full-time"),
        Some("summer"),
        Some("nights"),
        Some("x"),
    ] {
        let f = super::filter::load(&mut c, site, &l, field, asked)
            .await
            .unwrap()
            .unwrap();
        let mut narrowed = l.clone();
        narrowed.filters.rules.extend(f.rule("kinds"));
        let counted = super::count(&mut c, site, &narrowed, super::Status::Published)
            .await
            .unwrap();
        assert_eq!(f.total(), counted, "{asked:?}");
        said.push(counted);
    }
    assert_eq!(said, [4, 3, 2, 1, 4]);
    // On the page: as many pages as items.
    a.publish(
        "page",
        "/jobs",
        json!({"title": "Jobs"}),
        section(json!({"listing": "jobs", "filter": "kinds"})),
    )
    .await;
    for (path, pages) in [
        ("/jobs", "Page 1 of 4"),
        ("/jobs?page=4", "Page 4 of 4"),
        ("/jobs?type=summer", "Page 1 of 2"),
        ("/jobs?type=full-time&page=3", "Page 3 of 3"),
    ] {
        let html = a.page(path).await.body;
        assert!(html.contains(pages), "{path}: {html}");
    }
}

/// An address with nothing to draw at it leads where it leads without `?page=`, `?month=` or
/// `?type=`: an old address, one with a slash at its end, one of a page not translated.
#[tokio::test]
async fn a_view_of_an_address_with_no_page_goes_where_the_address_goes() {
    let a = notices().await;
    a.publish(
        "page",
        "/notices",
        json!({"title": "Notices"}),
        section(json!({"listing": "notices", "filter": "notice_type"})),
    )
    .await;
    a.ok(
        "POST",
        "/api/v1/languages",
        json!({"code": "es", "live": true}),
    )
    .await;
    a.ok(
        "POST",
        "/api/v1/redirects",
        json!({"from_path": "/legal-notices", "to_path": "/notices", "status_code": 301}),
    )
    .await;
    let mut wrong = Vec::new();
    // A page that is not translated is shown in the default language, is not there, or leads to
    // the home page, as the site chose.
    for missing in ["notice", "not_found", "home"] {
        // What was drawn under the last choice.
        sqlx::query("DELETE FROM rendered_page")
            .execute(&a.db)
            .await
            .unwrap();
        let mut c = a.db.acquire().await.unwrap();
        let set: crate::content::languages::Settings =
            serde_json::from_value(json!({"missing": missing})).unwrap();
        crate::settings::store::put(&mut *c, &set, uuid::Uuid::nil())
            .await
            .unwrap();
        for path in [
            "/legal-notices",
            "/notices/",
            "/es/legal-notices",
            "/es/notices/",
            "/es/notices",
            "/nowhere",
            "/es/nowhere",
        ] {
            let plain = a.page(path).await;
            for view in ["page=2", "month=2027-01", "type=public-hearing"] {
                let asked = a.page(&format!("{path}?{view}")).await;
                let at =
                    |r: &super::calendar_tests::Res| (r.status, r.headers.get("location").cloned());
                if at(&asked) != at(&plain) {
                    wrong.push(format!(
                        "{missing}: {path}?{view}: {:?}, not {:?}",
                        at(&asked),
                        at(&plain)
                    ));
                }
            }
        }
    }
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(
        a.page("/legal-notices?type=closure").await.headers["location"],
        "/notices"
    );
}
