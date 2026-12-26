//! The parts a town's pages are made of, against a real Postgres through the router, as an
//! editor or an agent makes them and a visitor gets them.

use crate::sites::tests::{Two, two};
use crate::theme::stylesheet::tests::{A, visit};
use axum::http::StatusCode;
use serde_json::{Value, json};

/// Sends JSON to the API as the administrator; the answer, whatever its status.
async fn call(t: &Two, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    let (s, b) = t.send(method, A, uri, Some(body)).await;
    (s, serde_json::from_str(&b).unwrap_or(Value::String(b)))
}

async fn ok(t: &Two, method: &str, uri: &str, body: Value) -> Value {
    let (s, v) = call(t, method, uri, body).await;
    assert!(s.is_success(), "{method} {uri}: {s} {v:#}");
    v
}

/// A draft page with these sections: its id and what the API answered.
async fn draft(t: &Two, path: &str, sections: Value) -> (String, Value) {
    let v = ok(
        t,
        "POST",
        "/api/v1/content",
        json!({"type": "page", "path": path, "values": {"title": "A page"}, "sections": sections}),
    )
    .await;
    (v["id"].as_str().unwrap().to_owned(), v)
}

async fn publish(t: &Two, id: &str) -> (StatusCode, Value) {
    call(
        t,
        "POST",
        &format!("/api/v1/content/{id}/transitions"),
        json!({"action": "publish"}),
    )
    .await
}

/// A live page with these sections, as a visitor gets it.
async fn page(t: &Two, path: &str, sections: Value) -> String {
    let (id, _) = draft(t, path, sections).await;
    let (s, v) = publish(t, &id).await;
    assert_eq!(s, StatusCode::OK, "{v:#}");
    let got = visit(t, A, path).await;
    assert_eq!(got.status, StatusCode::OK);
    got.text()
}

/// What the accessibility check says of some sections.
fn problems(html: &str) -> usize {
    crate::admin::content::checks::check_sections(html)
        .problems()
        .count()
}

/// The id a section's heading has: the end of the section's own.
fn heading_id(v: &Value, i: usize) -> String {
    let id = v["latest_revision"]["sections"][i]["id"].as_str().unwrap();
    format!("s-{}", &id.replace('-', "")[20..])
}

#[tokio::test]
async fn a_table_pasted_from_a_spreadsheet() {
    let t = two().await;
    let (id, v) = draft(
        &t,
        "/moorings",
        json!([{"type": "table", "values": {
            "heading": "Fees & dates", "intro": "Due when a mooring is assigned.",
            "rows": ["Item\tAmount", "Annual permit\t$75", "Harbor Office\t207-555-0146"],
            "note": "<p><a href=\"/fees\">Every fee</a></p>"}}]),
    )
    .await;
    // Kept one way, with the default an editor would get.
    let values = &v["latest_revision"]["sections"][0]["values"];
    assert_eq!(
        values["rows"],
        json!([
            "Item | Amount",
            "Annual permit | $75",
            "Harbor Office | 207-555-0146"
        ])
    );
    assert_eq!(values["row_headers"], json!(true));
    let hid = heading_id(&v, 0);
    assert_eq!(publish(&t, &id).await.0, StatusCode::OK);
    let html = visit(&t, A, "/moorings").await.text();
    let want = format!(
        "<section class=\"table-section\" aria-labelledby=\"{hid}\">\n\
         <h2 id=\"{hid}\">Fees &amp; dates</h2>\n\
         <p class=\"table-intro\">Due when a mooring is assigned.</p>\n\
         <div class=\"table-wrap\"><table role=\"table\">\n\
         <thead role=\"rowgroup\"><tr role=\"row\"><th scope=\"col\" role=\"columnheader\">Item</th>\
         <th scope=\"col\" role=\"columnheader\">Amount</th></tr></thead>\n\
         <tbody role=\"rowgroup\"><tr role=\"row\"><th scope=\"row\" role=\"rowheader\" data-label=\"Item\">Annual permit</th>\
         <td role=\"cell\" data-label=\"Amount\">$75</td></tr>\n\
         <tr role=\"row\"><th scope=\"row\" role=\"rowheader\" data-label=\"Item\">Harbor Office</th>\
         <td role=\"cell\" data-label=\"Amount\"><a href=\"tel:2075550146\">207-555-0146</a></td></tr></tbody>\n\
         </table></div>\n\
         <div class=\"table-note\"><p class=\"link-alone\"><a href=\"/fees\">Every fee</a></p></div>\n\
         </section>\n"
    );
    assert!(html.contains(&want), "{html}");
    assert_eq!(problems(&want), 0);

    // With nothing but its rows, and a first column that names nothing.
    let html = page(
        &t,
        "/tides",
        json!([{"type": "table", "values": {"rows": "High | Low\n6:10 | 12:20", "row_headers": false}}]),
    )
    .await;
    assert!(
        html.contains("<section class=\"table-section\">\n<div class=\"table-wrap\">"),
        "{html}"
    );
    assert!(
        html.contains("<tr role=\"row\"><td role=\"cell\" data-label=\"High\">6:10</td>"),
        "{html}"
    );
}

#[tokio::test]
async fn a_table_with_one_column_or_one_row_is_not_published() {
    let t = two().await;
    let one = |rows: Value| json!([{"type": "table", "values": {"heading": "Fees", "rows": rows}}]);
    // A draft may be on its way to being one.
    let (id, _) = draft(&t, "/fees", one(json!(["Item", "Annual permit"]))).await;
    let (s, v) = publish(&t, &id).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{v:#}");
    let e = &v["errors"][0];
    assert_eq!(e["path"], "sections[0].values.rows");
    assert!(
        e["message"]
            .as_str()
            .unwrap()
            .contains("This is one column"),
        "{e}"
    );
    let (id, _) = draft(&t, "/fees-2", one(json!(["Item | Amount"]))).await;
    let (s, v) = publish(&t, &id).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        v["errors"][0]["message"]
            .as_str()
            .unwrap()
            .contains("This is one row"),
        "{v:#}"
    );
    // No rows at all is the field's own message.
    let (id, _) = draft(&t, "/fees-3", one(json!([]))).await;
    let (_, v) = publish(&t, &id).await;
    assert_eq!(v["errors"][0]["message"], "Rows is required.");
    // Too much of one is refused as it is saved.
    let rows: Vec<String> = (0..300).map(|i| format!("{i} | x")).collect();
    let (s, v) = call(
        &t,
        "POST",
        "/api/v1/content",
        json!({"type": "page", "path": "/big", "values": {"title": "Big"}, "sections": one(json!(rows))}),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(
        v["errors"][0]["message"]
            .as_str()
            .unwrap()
            .starts_with("The table has 300 rows; the most is 200."),
        "{v:#}"
    );
}

#[tokio::test]
async fn a_table_in_the_admin_form() {
    let t = two().await;
    let (id, v) = draft(
        &t,
        "/fees",
        json!([{"type": "table", "values": {"rows": ["Item | Amount", "Permit | $75"]}}]),
    )
    .await;
    let sid = v["latest_revision"]["sections"][0]["id"].as_str().unwrap();
    let base = v["latest_revision"]["id"].as_str().unwrap();
    // The form says how, and what the rows come to; the section's own screen draws them.
    let (s, html) = t.get(A, &format!("/admin/content/{id}")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("paste them here"), "{html}");
    assert!(html.contains("Now: 1 row, 2 columns."), "{html}");
    assert!(html.contains(">Item | Amount\nPermit | $75</textarea>"));
    assert!(!html.contains("One per line."), "{html}");
    let screen = format!("/admin/content/{id}/sections/{sid}");
    let (s, html) = t.get(A, &screen).await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("<table role=\"table\">"), "{html}");
    // Pasted with an empty corner cell, which its line starts with a tab for.
    let (s, b) = t
        .send_form(
            A,
            &screen,
            &format!(
                "base={base}&op=save&f.heading=Launch+fees&f.row_headers=on\
                 &f.rows=%09Resident%09Visitor%0D%0ADaily%09%3C%245%09%2410%0D%0A"
            ),
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER, "{b}");
    let now = ok(&t, "GET", &format!("/api/v1/content/{id}"), json!({})).await;
    assert_eq!(
        now["latest_revision"]["sections"][0]["values"],
        json!({"heading": "Launch fees", "row_headers": true,
               "rows": ["| Resident | Visitor", "Daily | <$5 | $10"]})
    );
}

/// The inline editor's autosave keeps the cells apart, whatever is in them, and draws the
/// table again.
#[tokio::test]
async fn a_table_in_the_inline_editor() {
    let t = two().await;
    let (id, v) = draft(&t, "/fees", json!([{"type": "table", "values": {}}])).await;
    let sid = v["latest_revision"]["sections"][0]["id"].clone();
    let saved = ok(
        &t,
        "PUT",
        &format!("/admin/content/{id}/edit/save"),
        json!({"session": uuid::Uuid::now_v7(), "base_revision_id": v["latest_revision"]["id"],
               "values": {"title": "Fees"}, "render": [sid],
               "sections": [{"id": sid, "type": "table", "values": {
                   "heading": "Fees", "rows": ["Length\tFee", "<20 ft\t$75", "<b>30</b> ft\t$90"]}}]}),
    )
    .await;
    let html = saved["html"][sid.as_str().unwrap()].as_str().unwrap();
    assert!(
        html.contains(
            "data-label=\"Length\">&lt;20 ft</th><td role=\"cell\" class=\"num\" data-label=\"Fee\">$75</td>"
        ),
        "{html}"
    );
    assert!(html.contains("&lt;b&gt;30&lt;/b&gt; ft</th>"), "{html}");
    let (s, editor) = t.get(A, &format!("/admin/content/{id}/edit")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(editor.contains("2 rows, 2 columns"), "the rail's note");
}

/// A site that made its own `table` type before Baseline had one keeps it.
#[tokio::test]
async fn a_sites_own_table_type_is_its_own() {
    let t = two().await;
    sqlx::query(
        "UPDATE section_type SET built_in = false, fields = '[{\"name\": \"heading\", \"label\": \"Heading\", \"kind\": \"text\"},
            {\"name\": \"seats\", \"label\": \"Seats\", \"kind\": \"text\"}]' WHERE machine_name = 'table'",
    )
    .execute(&t.db)
    .await
    .unwrap();
    let html = page(
        &t,
        "/cafe",
        json!([{"type": "table", "values": {"heading": "Window", "seats": "4 | 6"}}]),
    )
    .await;
    assert!(html.contains("<section class=\"section-table\""), "{html}");
    assert!(html.contains("<div class=\"field-seats\">4 | 6</div>"));
    assert!(!html.contains("<table"));
}

// ---- The search box ---------------------------------------------------------------------------

/// The header's search box, set through the API as an agent sets it.
async fn header(t: &Two, blocks: Value) -> (StatusCode, Value) {
    call(
        t,
        "PUT",
        "/api/v1/page-frames/default",
        json!({"regions": {"header": blocks}}),
    )
    .await
}

fn ids(html: &str) -> Vec<&str> {
    let mut all: Vec<&str> = html
        .split(" id=\"")
        .skip(1)
        .filter_map(|x| x.split('"').next())
        .collect();
    all.sort_unstable();
    all
}

#[tokio::test]
async fn a_search_box_on_a_page_and_in_the_header() {
    let t = two().await;
    let (id, v) = draft(
        &t,
        "/start",
        json!([
            {"type": "search_box", "values": {"heading": "Find it", "label": "Search services & information",
                                              "hint": "For example: mooring permit"}},
            {"type": "search_box", "values": {}}]),
    )
    .await;
    let q = heading_id(&v, 0).replace("s-", "q-");
    let hid = heading_id(&v, 0);
    assert_eq!(publish(&t, &id).await.0, StatusCode::OK);
    let html = visit(&t, A, "/start").await.text();
    let want = format!(
        "<section class=\"search-section\" aria-labelledby=\"{hid}\">\n\
         <h2 id=\"{hid}\">Find it</h2>\n\
         <form class=\"search-box\" role=\"search\" action=\"/search\" method=\"get\">\n\
         <label for=\"{q}\">Search services &amp; information</label>\n\
         <p class=\"hint\" id=\"{q}-hint\">For example: mooring permit</p>\n\
         <div class=\"search-row\"><input id=\"{q}\" name=\"q\" type=\"search\" aria-describedby=\"{q}-hint\" maxlength=\"200\">\
         <button type=\"submit\">Search</button></div>\n</form>\n</section>\n"
    );
    assert!(html.contains(&want), "{html}");
    assert_eq!(problems(&want), 0);
    // Without words of its own it has the theme's, and no hint to point at.
    assert!(
        html.contains("<section class=\"search-section\">\n<form class=\"search-box\""),
        "{html}"
    );
    assert!(html.contains(">Search this site</label>\n<div class=\"search-row\">"));

    // In the header, beside the menu, on every page and on the search page, whose own form
    // stays as it is. No two things on a page have one id.
    let (s, b) = header(
        &t,
        json!([{"kind": "menu", "menu": "main"},
               {"kind": "search", "heading": "Search the town", "body": "For example: <ferry>"}]),
    )
    .await;
    assert_eq!(s, StatusCode::OK, "{b:#}");
    assert_eq!(b["regions"]["header"][1]["kind"], "search");
    for path in ["/start", "/search?q=ferry", "/nothing-here"] {
        let html = visit(&t, A, path).await.text();
        assert!(
            html.contains(
                "<div class=\"head-search\">\n<form class=\"search-box\" role=\"search\""
            ),
            "{path}: {html}"
        );
        assert!(html.contains(">Search the town</label>"), "{path}");
        assert!(html.contains("-hint\">For example: &lt;ferry&gt;</p>"));
        // The header's box also has the label's words in it; the page's own box does not.
        assert_eq!(
            html.matches(" maxlength=\"200\" placeholder=\"Search the town\">")
                .count(),
            1,
            "{path}"
        );
        assert_eq!(html.matches("placeholder=").count(), 1, "{path}");
        let all = ids(&html);
        let mut once = all.clone();
        once.dedup();
        assert_eq!(all, once, "{path}: an id used twice");
    }
    let search = visit(&t, A, "/search?q=ferry").await.text();
    assert!(search.contains(
        "<form class=\"site-search\" method=\"get\" action=\"/search\" role=\"search\">\n\
         <label for=\"site-search-q\">Search this site</label>\n\
         <input id=\"site-search-q\" name=\"q\" type=\"search\" value=\"ferry\">"
    ));

    // Only in the header, and with a hint that is one short line.
    let (s, b) = call(
        &t,
        "PUT",
        "/api/v1/page-frames/default",
        json!({"regions": {"footer": [{"kind": "search"}]}}),
    )
    .await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{b:#}");
    assert_eq!(
        b["errors"][0]["message"],
        "A search box goes in the header."
    );
    for body in ["x".repeat(201), "two\nlines".to_owned()] {
        let (s, _) = header(&t, json!([{"kind": "search", "body": body}])).await;
        assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    }
}

#[tokio::test]
async fn the_header_search_box_in_the_admin() {
    let t = two().await;
    let base = "/admin/structure/page-frame";
    // Offered for the header, where it can go.
    let (_, html) = t.get(A, &format!("{base}?region=header")).await;
    assert!(html.contains("add=search"), "{html}");
    let (_, html) = t.get(A, &format!("{base}?region=footer")).await;
    assert!(!html.contains("add=search"));
    let (s, html) = t.get(A, &format!("{base}?region=header&add=search")).await;
    assert_eq!(s, StatusCode::OK);
    assert!(html.contains("New search box in the header"), "{html}");
    assert!(html.contains(">Label") && html.contains(">Hint"));
    let (s, b) = t
        .send_form(
            A,
            &format!("{base}/default/blocks"),
            "region=header&kind=search&heading=&body=For+example%3A+**ferry**",
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER, "{b}");
    let (_, html) = t.get(A, &format!("{base}?region=header")).await;
    assert!(
        html.contains("Search this site · For example: **ferry**"),
        "{html}"
    );
    // The hint is plain text: what is typed is what shows.
    let page = visit(&t, A, "/none").await.text();
    assert!(
        page.contains("-hint\">For example: **ferry**</p>"),
        "{page}"
    );
    let id: uuid::Uuid = sqlx::query_scalar("SELECT id FROM frame_block WHERE kind = 'search'")
        .fetch_one(&t.db)
        .await
        .unwrap();
    let (_, html) = t.get(A, &format!("{base}?region=header&edit={id}")).await;
    assert!(html.contains("value=\"For example: **ferry**\""), "{html}");
    let (s, _) = t
        .send_form(
            A,
            &format!("{base}/blocks/{id}"),
            "heading=Search+the+town&body=&position=1",
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER);
    let page = visit(&t, A, "/none").await.text();
    let (box_at, menu_at) = (page.find("head-search"), page.find("head-nav"));
    assert!(
        box_at.is_some() && (menu_at.is_none() || box_at < menu_at),
        "moved first"
    );
    assert!(page.contains(">Search the town</label>\n<div class=\"search-row\">"));
}

#[tokio::test]
async fn a_search_box_speaks_the_pages_language() {
    let t = two().await;
    for body in [
        json!({"code": "es", "live": true}),
        json!({"code": "vi", "name": "Vietnamese", "native_name": "Tiếng Việt", "live": true}),
    ] {
        ok(&t, "POST", "/api/v1/languages", body).await;
    }
    header(
        &t,
        json!([{"kind": "search", "heading": "Search the town", "body": "Try ferry"}]),
    )
    .await;
    let es = visit(&t, A, "/es/nada").await.text();
    // The label and hint are the site's own, in its default language; the button is the theme's.
    assert!(es.contains(" lang=\"en\">Search the town</label>"), "{es}");
    assert!(es.contains("-hint\" lang=\"en\">Try ferry</p>"));
    assert!(es.contains("<button type=\"submit\">Buscar</button>"));
    header(&t, json!([{"kind": "search"}])).await;
    let es = visit(&t, A, "/es/nada").await.text();
    assert!(es.contains("\">Buscar en este sitio</label>"), "{es}");
    let vi = visit(&t, A, "/vi/khong").await.text();
    assert!(vi.contains(" lang=\"en\">Search this site</label>"), "{vi}");
    assert!(vi.contains("<button type=\"submit\" lang=\"en\">Search</button>"));
}

/// With Search turned off there is nowhere to send a visitor: the boxes go, and come back.
#[tokio::test]
async fn no_search_no_search_box() {
    let t = two().await;
    header(&t, json!([{"kind": "search"}])).await;
    let html = page(&t, "/start", json!([{"type": "search_box", "values": {}}])).await;
    assert_eq!(html.matches("class=\"search-box\"").count(), 2);
    ok(&t, "POST", "/api/v1/extensions/search/disable", json!({})).await;
    for path in ["/start", "/nothing-here"] {
        let html = visit(&t, A, path).await.text();
        assert!(!html.contains("search"), "{path}: {html}");
    }
    ok(&t, "POST", "/api/v1/extensions/search/enable", json!({})).await;
    let html = visit(&t, A, "/start").await.text();
    assert_eq!(html.matches("class=\"search-box\"").count(), 2);
}

/// The example under a search box is not what its page is about.
#[tokio::test]
async fn an_example_search_does_not_find_the_page_it_is_on() {
    let t = two().await;
    page(
        &t,
        "/start",
        json!([{"type": "text", "values": {"body": "<p>Welcome aboard.</p>"}},
               {"type": "search_box", "values": {"hint": "For example: mooring permit"}}]),
    )
    .await;
    crate::sites::scope(t.a, crate::search::sync(&t.db))
        .await
        .unwrap();
    assert!(
        visit(&t, A, "/search?q=aboard")
            .await
            .text()
            .contains("1 result for")
    );
    let none = visit(&t, A, "/search?q=mooring").await.text();
    assert!(none.contains("Nothing found"), "{none}");
}

// ---- The fold-out, steps with titles, contact, links on a line of their own -------------------

#[tokio::test]
async fn a_fold_out() {
    let t = two().await;
    let html = page(
        &t,
        "/trash",
        json!([
            {"type": "disclosure", "values": {"heading": "Batteries, paint & electronics",
                                              "body": "<p>Keep these out of both bins.</p>"}},
            {"type": "disclosure", "values": {"heading": "Closings", "body": "<p>None.</p>", "open": true}}]),
    )
    .await;
    let want = "<details class=\"disclosure\"><summary>Batteries, paint &amp; electronics</summary>\
                <div class=\"text\"><p>Keep these out of both bins.</p></div></details>\n";
    assert!(html.contains(want), "{html}");
    assert!(html.contains("<details class=\"disclosure\" open><summary>Closings</summary>"));
    assert_eq!(problems(want), 0);
    // Its line and its text are both needed to publish.
    let (id, _) = draft(&t, "/x", json!([{"type": "disclosure", "values": {}}])).await;
    let (s, v) = publish(&t, &id).await;
    assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY);
    let said: Vec<&str> = v["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["message"].as_str().unwrap())
        .collect();
    assert_eq!(said, ["Heading is required.", "Text is required."]);
}

#[tokio::test]
async fn a_step_with_a_line_break_has_a_title() {
    let t = two().await;
    let (id, v) = draft(
        &t,
        "/permit",
        json!([{"type": "steps", "values": {"heading": "How to apply", "steps": [
            "Find the form & print it.",
            "Prepare your application\nUse the checklist to gather your details.",
            "Pay"]}}]),
    )
    .await;
    assert_eq!(publish(&t, &id).await.0, StatusCode::OK);
    let html = visit(&t, A, "/permit").await.text();
    assert!(
        html.contains(
            "<ol>\n<li>Find the form &amp; print it.</li>\n\
             <li><strong class=\"step-title\">Prepare your application</strong> Use the checklist to gather your details.</li>\n\
             <li>Pay</li>\n</ol>"
        ),
        "{html}"
    );
    // The admin form shows it in one box and takes it back whole.
    let (_, form) = t.get(A, &format!("/admin/content/{id}")).await;
    assert!(
        form.contains(
            ">Find the form &#38; print it.\nPrepare your application\n  Use the checklist to gather your details.\nPay</textarea>"
        ),
        "{form}"
    );
    let sid = v["latest_revision"]["sections"][0]["id"].as_str().unwrap();
    let base = v["latest_revision"]["id"].as_str().unwrap();
    let (s, b) = t
        .send_form(
            A,
            &format!("/admin/content/{id}/sections/{sid}"),
            &format!("base={base}&op=save&f.steps=One%0D%0ATwo%0D%0A++its+text%0D%0AThree"),
        )
        .await;
    assert_eq!(s, StatusCode::SEE_OTHER, "{b}");
    let now = ok(&t, "GET", &format!("/api/v1/content/{id}"), json!({})).await;
    assert_eq!(
        now["latest_revision"]["sections"][0]["values"]["steps"],
        json!(["One", "Two\nits text", "Three"])
    );
    // A translator gets a box for a step with a title, and its line break is kept.
    ok(
        &t,
        "POST",
        "/api/v1/languages",
        json!({"code": "es", "live": true}),
    )
    .await;
    let (_, tr) = t.get(A, &format!("/admin/content/{id}/translate/es")).await;
    assert_eq!(tr.matches("<textarea class=\"tr-line\"").count(), 1, "{tr}");
    let saved = ok(
        &t,
        "PUT",
        &format!("/api/v1/content/{id}/translations/es"),
        json!({"sections": {sid: {"steps": ["Uno", "Dos\nsu texto", "Tres"]}}}),
    )
    .await;
    assert!(saved.to_string().contains("Dos\\nsu texto"), "{saved:#}");
}

#[tokio::test]
async fn a_contact_with_a_heading_and_an_address() {
    let t = two().await;
    let html = page(
        &t,
        "/harbor",
        json!([
            {"type": "contact", "values": {"name": "Harbormaster", "heading": "Harbor Office",
                "address": "2 Wharf Lane\nCabot Cove, Maine", "phone": "207-555-0146"}},
            {"type": "contact", "values": {"name": "Town Clerk", "phone": "207-555-0120"}}]),
    )
    .await;
    assert!(
        html.contains(
            ">Harbor Office</h2>\n<p><strong>Harbormaster</strong></p>\n<ul>\n\
        <li class=\"contact-address\"><span class=\"contact-label\">Address:</span> 2 Wharf Lane<br>Cabot Cove, Maine</li>\n\
        <li><span class=\"contact-label\">Phone:</span> <a href=\"tel:2075550146\">207-555-0146</a></li>\n</ul>\n"
        ),
        "{html}"
    );
    // Without them, as it was.
    assert!(
        html.contains(
            ">Contact</h2>\n<p><strong>Town Clerk</strong></p>\n<ul>\n\
        <li><span class=\"contact-label\">Phone:</span> <a href=\"tel:2075550120\">207-555-0120</a></li>\n</ul>\n"
        ),
        "{html}"
    );
    // The fields sit where an editor looks for them.
    let st = ok(&t, "GET", "/api/v1/section-types/contact", json!({})).await;
    let names: Vec<&str> = st["fields"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| f["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["heading", "name", "address", "email", "phone", "hours"]
    );
}

#[tokio::test]
async fn a_link_on_a_line_of_its_own_and_a_phone_field() {
    let t = two().await;
    ok(
        &t,
        "POST",
        "/api/v1/content-types",
        json!({"machine_name": "office", "label": "Office", "url_pattern": "/offices/{title}",
               "default_sections": [{"type": "page_head"}],
               "fields": [{"name": "title", "label": "Title", "kind": "text", "required": true},
                          {"name": "phone", "label": "Phone", "kind": "text"},
                          {"name": "parcel", "label": "Parcel", "kind": "text"}]}),
    )
    .await;
    let v = ok(
        &t,
        "POST",
        "/api/v1/content",
        json!({"type": "office", "values": {"title": "Harbor", "phone": "207-555-0146", "parcel": "012-055-0146"},
               "sections": [{"type": "page_head"},
                            {"type": "text", "values": {"body": "<p>Read this.</p><p><strong><a href=\"/apply\">Apply</a></strong></p>"}}]}),
    )
    .await;
    let id = v["id"].as_str().unwrap();
    assert_eq!(publish(&t, id).await.0, StatusCode::OK);
    let html = visit(&t, A, "/offices/harbor").await.text();
    assert!(
        html.contains("<p class=\"link-alone\"><strong><a href=\"/apply\">Apply</a></strong></p>"),
        "{html}"
    );
    assert!(
        html.contains("<dt>Phone</dt><dd><a href=\"tel:2075550146\">207-555-0146</a></dd>"),
        "{html}"
    );
    assert!(html.contains("<dt>Parcel</dt><dd>012-055-0146</dd>"));
    // What is stored has no class, and the number is the number.
    let now = ok(&t, "GET", &format!("/api/v1/content/{id}"), json!({})).await;
    assert!(!now.to_string().contains("link-alone") && !now.to_string().contains("tel:"));
    // In a listing's fields too.
    ok(
        &t,
        "POST",
        "/api/v1/listings",
        json!({"machine_name": "offices", "label": "Offices", "content_type": "office",
               "fields": ["title", "f:phone", "f:parcel"]}),
    )
    .await;
    let html = page(
        &t,
        "/all",
        json!([{"type": "listing", "values": {"listing": "offices"}}]),
    )
    .await;
    assert!(
        html.contains("<dl class=\"listing-fields\"><dt>Phone</dt><dd><a href=\"tel:2075550146\">207-555-0146</a></dd>\
                       <dt>Parcel</dt><dd>012-055-0146</dd></dl>"),
        "{html}"
    );
    // A text block of the page frame draws its links the same way.
    ok(
        &t,
        "PUT",
        "/api/v1/page-frames/default",
        json!({"regions": {"footer": [
        {"kind": "text", "body": "<p><a href=\"/jobs\">Jobs</a></p>"}]}}),
    )
    .await;
    assert!(
        visit(&t, A, "/all")
            .await
            .text()
            .contains("<p class=\"link-alone\"><a href=\"/jobs\">Jobs</a></p>")
    );
}

// ---- Breadcrumbs of a page that is not in the menu --------------------------------------------

/// The trail, and the header menu's links with their marks.
fn trail(html: &str) -> (String, Vec<String>) {
    let part = |from: &str, to: &str| {
        html.split_once(from)
            .and_then(|(_, r)| r.split_once(to))
            .map_or(String::new(), |(x, _)| x.to_owned())
    };
    let crumbs = part("<nav class=\"crumbs\"", "</nav>");
    let mut words = Vec::new();
    for li in crumbs.split("<li>").skip(1) {
        let li = li.split("</li>").next().unwrap();
        let href = li
            .split_once("href=\"")
            .map_or("", |(_, r)| r.split('"').next().unwrap());
        let label = li.rsplit_once("</").unwrap().0.rsplit_once('>').unwrap().1;
        words.push(if href.is_empty() {
            label.to_owned()
        } else {
            format!("{label} ({href})")
        });
    }
    let nav = part("<nav class=\"head-nav\"", "</nav>");
    let marked = nav
        .split("<a ")
        .skip(1)
        .filter(|a| a.contains("aria-current"))
        .map(|a| {
            let mark = a
                .split_once("aria-current=\"")
                .unwrap()
                .1
                .split('"')
                .next()
                .unwrap();
            let label = a.split_once('>').unwrap().1.split("</a>").next().unwrap();
            format!("{label}: {mark}")
        })
        .collect();
    (words.join(" / "), marked)
}

async fn plain_page(t: &Two, title: &str, path: &str) -> String {
    let v = ok(
        t,
        "POST",
        "/api/v1/content",
        json!({"type": "page", "path": path, "values": {"title": title},
               "sections": [{"type": "text", "values": {"body": "<p>Words.</p>"}}]}),
    )
    .await;
    let id = v["id"].as_str().unwrap().to_owned();
    assert_eq!(publish(t, &id).await.0, StatusCode::OK);
    id
}

async fn link(t: &Two, body: Value) -> String {
    ok(t, "POST", "/api/v1/menus/main/links", body).await["id"]
        .as_str()
        .unwrap()
        .to_owned()
}

#[tokio::test]
async fn the_trail_of_a_page_that_is_not_in_the_menu() {
    let t = two().await;
    plain_page(&t, "Welcome", "/").await;
    let meetings = plain_page(&t, "Meetings", "/meetings").await;
    let boards = plain_page(&t, "Boards", "/meetings/boards").await;
    plain_page(&t, "Select Board", "/meetings/boards/select").await;
    plain_page(&t, "January", "/meetings/january").await;
    plain_page(&t, "Archive", "/meetings-archive").await;
    plain_page(&t, "Alone", "/alone/page").await;
    link(&t, json!({"label": "Home", "url": "/"})).await;
    let top = link(&t, json!({"label": "Meetings", "item_id": meetings})).await;
    // Links that are not places above a page of this site.
    link(
        &t,
        json!({"label": "State", "url": "https://maine.gov/meetings"}),
    )
    .await;
    link(
        &t,
        json!({"label": "Agendas", "url": "/meetings/january#agenda"}),
    )
    .await;
    link(&t, json!({"label": "Search", "url": "/alone?q=x"})).await;
    let at = async |path: &str| trail(&visit(&t, A, path).await.text());
    let marks = |m: &[&str]| m.iter().map(|x| x.to_string()).collect::<Vec<_>>();

    // Under a link by its address.
    assert_eq!(
        at("/meetings/january").await,
        (
            "Home (/) / Meetings (/meetings) / January".into(),
            marks(&["Meetings: true"])
        )
    );
    assert_eq!(
        at("/meetings/boards/select").await,
        (
            "Home (/) / Meetings (/meetings) / Select Board".into(),
            marks(&["Meetings: true"])
        )
    );
    // In the menu, unchanged; and nothing above it: the home page heads the trail already.
    assert_eq!(
        at("/meetings").await,
        ("Home (/) / Meetings".into(), marks(&["Meetings: page"]))
    );
    assert_eq!(at("/").await, (String::new(), marks(&["Home: page"])));
    for path in ["/meetings-archive", "/alone/page"] {
        let (words, marked) = at(path).await;
        assert!(
            words.starts_with("Home (/) / A") && !words.contains("Meetings"),
            "{words}"
        );
        assert_eq!(marked, marks(&[]), "{path}");
    }
    // The section menu is for pages the menu holds, as before.
    assert!(
        !visit(&t, A, "/meetings/january")
            .await
            .text()
            .contains("section-nav")
    );

    // A nearer page joins the menu, under the first: the nearest wins, and the trail goes
    // through both. Stored pages follow.
    let under = link(
        &t,
        json!({"label": "Our boards", "item_id": boards, "parent_id": top}),
    )
    .await;
    assert_eq!(
        at("/meetings/boards/select").await,
        (
            "Home (/) / Meetings (/meetings) / Our boards (/meetings/boards) / Select Board".into(),
            marks(&["Meetings: true"])
        )
    );
    assert_eq!(
        at("/meetings/january").await.0,
        "Home (/) / Meetings (/meetings) / January",
        "not under the boards"
    );
    assert_eq!(
        at("/meetings/boards").await,
        (
            "Home (/) / Meetings (/meetings) / Boards".into(),
            marks(&["Meetings: true"])
        ),
        "in the menu: as before"
    );
    assert!(
        !visit(&t, A, "/meetings/boards/select")
            .await
            .text()
            .contains("section-nav")
    );

    // The address above changes: the trail does too.
    ok(
        &t,
        "PUT",
        &format!("/api/v1/content/{boards}/path"),
        json!({"path": "/committees"}),
    )
    .await;
    assert_eq!(
        at("/meetings/boards/select").await.0,
        "Home (/) / Meetings (/meetings) / Select Board"
    );
    ok(
        &t,
        "PUT",
        &format!("/api/v1/content/{boards}/path"),
        json!({"path": "/meetings/boards"}),
    )
    .await;
    assert!(at("/meetings/boards/select").await.0.contains("Our boards"));
    // Taken off the site, or out of the menu.
    ok(
        &t,
        "POST",
        &format!("/api/v1/content/{boards}/transitions"),
        json!({"action": "unpublish"}),
    )
    .await;
    assert!(!at("/meetings/boards/select").await.0.contains("Our boards"));
    ok(
        &t,
        "POST",
        &format!("/api/v1/content/{boards}/transitions"),
        json!({"action": "publish"}),
    )
    .await;
    assert!(at("/meetings/boards/select").await.0.contains("Our boards"));
    let (s, b) = t
        .send("DELETE", A, &format!("/api/v1/menu-links/{under}"), None)
        .await;
    assert!(s.is_success(), "{s} {b}");
    assert!(!at("/meetings/boards/select").await.0.contains("Our boards"));
}

#[tokio::test]
async fn the_trail_of_a_translated_page() {
    let t = two().await;
    ok(
        &t,
        "POST",
        "/api/v1/languages",
        json!({"code": "es", "live": true}),
    )
    .await;
    let meetings = plain_page(&t, "Meetings", "/meetings").await;
    let january = plain_page(&t, "January", "/meetings/january").await;
    link(
        &t,
        json!({"label": "Meetings", "item_id": meetings, "translations": {"es": "Reuniones"}}),
    )
    .await;
    for (id, title) in [(&meetings, "Reuniones del pueblo"), (&january, "Enero")] {
        let base = format!("/api/v1/content/{id}/translations/es");
        ok(&t, "PUT", &base, json!({"values": {"title": title}})).await;
        ok(
            &t,
            "POST",
            &format!("{base}/transitions"),
            json!({"action": "publish"}),
        )
        .await;
    }
    let (words, marked) = trail(&visit(&t, A, "/es/meetings/january").await.text());
    assert_eq!(words, "Inicio (/es) / Reuniones (/es/meetings) / Enero");
    assert_eq!(marked, ["Reuniones: true"]);
}

// ---- When an alert was posted -----------------------------------------------------------------

/// The time an alert bar gives, with its no-break spaces as plain ones.
async fn alert_time(t: &Two, path: &str) -> Option<String> {
    let html = visit(t, A, path).await.text();
    let (_, rest) = html.split_once("<span class=\"alert-time\"")?;
    let words = rest
        .split_once('>')
        .unwrap()
        .1
        .split("</span>")
        .next()
        .unwrap();
    Some(words.replace('\u{a0}', " "))
}

/// The time is on the site's clock and in the page's language, and a stored page never says it
/// for longer than its day.
#[tokio::test]
async fn an_alert_says_when_it_was_posted() {
    let t = two().await;
    let db = &t.db;
    plain_page(&t, "About", "/about").await;
    // A clock on which it is now noon, to stay clear of midnight.
    let hour = chrono::Timelike::hour(&chrono::Utc::now()) as i32;
    let ahead = 12 - hour;
    let zone = if ahead == 0 {
        "UTC".to_owned()
    } else {
        // The sign in these names is the other way round.
        format!(
            "Etc/GMT{}{}",
            if ahead > 0 { "-" } else { "+" },
            ahead.abs()
        )
    };
    sqlx::query("UPDATE site SET time_zone = $1")
        .bind(&zone)
        .execute(db)
        .await
        .unwrap();
    let set = async |body: Value| ok(&t, "PUT", "/api/v1/alert", body).await;
    let new_day = async || crate::listings::new_day(db).await.unwrap();
    let stored = async || -> i64 {
        sqlx::query_scalar("SELECT count(*) FROM rendered_page WHERE path = '/about'")
            .fetch_one(db)
            .await
            .unwrap()
    };

    // Set now, with no start time: "Posted 12:… p.m.", at the end of the bar's paragraph.
    set(
        json!({"message": "Harbor Street is closed.", "link_url": "/about", "link_text": "Detour"}),
    )
    .await;
    let words = alert_time(&t, "/about").await.expect("a time");
    assert!(
        words.starts_with("Posted 12") && words.ends_with(" p.m."),
        "{words}"
    );
    assert!(!words.contains(','), "no day while it is today: {words}");
    let html = visit(&t, A, "/about").await.text();
    assert!(
        html.contains("Harbor Street is closed. <a href=\"/about\">Detour</a> <span class=\"alert-time\">Posted 12"),
        "{html}"
    );
    // Midnight: the stored page goes, and the next says nothing of a bar set the day before.
    sqlx::query("UPDATE site_alert SET updated_at = updated_at - interval '1 day'")
        .execute(db)
        .await
        .unwrap();
    assert_eq!(stored().await, 1);
    new_day().await;
    assert_eq!(stored().await, 0);
    assert_eq!(alert_time(&t, "/about").await, None);
    // Without a time there is nothing for the next midnight to change.
    new_day().await;
    assert_eq!(stored().await, 1);

    // With a start time: the time while it is that day, then the day too.
    let start = chrono::Utc::now() - chrono::Duration::minutes(30);
    set(json!({"message": "Harbor Street is closed.", "starts_at": start})).await;
    let words = alert_time(&t, "/about").await.unwrap();
    assert!(
        words.starts_with("Posted 11:") || words.starts_with("Posted 12"),
        "{words}"
    );
    assert!(!words.contains(','));
    sqlx::query("UPDATE site_alert SET starts_at = starts_at - interval '1 day'")
        .execute(db)
        .await
        .unwrap();
    new_day().await;
    let words = alert_time(&t, "/about").await.unwrap();
    let day = crate::fmt::local(start - chrono::Duration::days(1), &crate::fmt::tz(&zone));
    let named = format!(" {}, ", chrono::Datelike::day(&day));
    assert!(
        words.starts_with("Posted ") && words.contains(&named),
        "{words}"
    );
    // The not-found page has it as well.
    assert_eq!(alert_time(&t, "/nothing-here").await, Some(words));

    // In the page's language, and marked where Baseline has none of its words.
    for body in [
        json!({"code": "es", "live": true}),
        json!({"code": "vi", "name": "Vietnamese", "native_name": "Tiếng Việt", "live": true}),
    ] {
        ok(&t, "POST", "/api/v1/languages", body).await;
    }
    let es = alert_time(&t, "/es/nada").await.unwrap();
    assert!(
        es.starts_with("Publicado el ") && es.contains(" a las "),
        "{es}"
    );
    let vi = visit(&t, A, "/vi/khong").await.text();
    assert!(
        vi.contains("<span class=\"alert-time\" lang=\"en\">Posted "),
        "{vi}"
    );
}

// ---- An item's details where the editor wants them --------------------------------------------

/// A meeting type with fields of its own.
async fn meetings(t: &Two) {
    ok(
        t,
        "POST",
        "/api/v1/content-types",
        json!({"machine_name": "meeting", "label": "Meeting", "url_pattern": "/meetings/{title}",
               "default_sections": [{"type": "page_head"}],
               "fields": [{"name": "title", "label": "Title", "kind": "text", "required": true},
                          {"name": "summary", "label": "Summary", "kind": "formatted_text"},
                          {"name": "when", "label": "Date", "kind": "date"},
                          {"name": "place", "label": "Place", "kind": "text"}]}),
    )
    .await;
}

/// A live meeting: its id, address and what the API answered.
async fn meeting(t: &Two, mut values: Value, sections: Value) -> (String, String, Value) {
    let title = format!("Board {}", uuid::Uuid::now_v7().simple());
    values["title"] = json!(title);
    let v = ok(
        t,
        "POST",
        "/api/v1/content",
        json!({"type": "meeting", "values": values, "sections": sections}),
    )
    .await;
    let id = v["id"].as_str().unwrap().to_owned();
    assert_eq!(publish(t, &id).await.0, StatusCode::OK);
    (id, v["path"].as_str().unwrap().to_owned(), v)
}

const FIELDS: &str = "<dt>Date</dt><dd><time datetime=\"2027-01-11\">Jan 11, 2027</time></dd>\n\
                      <dt>Place</dt><dd>Town Hall</dd>\n";

fn text(words: &str) -> Value {
    json!({"type": "text", "values": {"body": format!("<p>{words}</p>")}})
}

#[tokio::test]
async fn an_items_details_are_drawn_once_where_the_section_is() {
    let t = two().await;
    meetings(&t).await;
    let values = json!({"when": "2027-01-11", "place": "Town Hall"});
    // Without the section, at the end, as they always were.
    let (_, path, _) = meeting(&t, values.clone(), json!([text("Before."), text("After.")])).await;
    let html = visit(&t, A, &path).await.text();
    let end = format!(
        "<div class=\"text\"><p>After.</p></div>\n\
         <section class=\"details\" aria-label=\"Details\">\n<dl>\n{FIELDS}</dl>\n</section>\n\n</article>"
    );
    assert!(html.contains(&end), "{html}");

    // With it, there, under its heading; a second one and the end of the page draw nothing.
    let sections = json!([
        text("Before."),
        {"type": "details", "values": {"heading": "Attend the meeting"}},
        text("After."),
        {"type": "details", "values": {"heading": "Again"}}]);
    let (id, path, v) = meeting(&t, values.clone(), sections).await;
    let hid = heading_id(&v, 1);
    let html = visit(&t, A, &path).await.text();
    let here = format!(
        "<div class=\"text\"><p>Before.</p></div>\n\
         <section class=\"details\" aria-labelledby=\"{hid}\">\n<h2 id=\"{hid}\">Attend the meeting</h2>\n\
         <dl>\n{FIELDS}</dl>\n</section>\n<div class=\"text\"><p>After.</p></div>\n"
    );
    assert!(html.contains(&here), "{html}");
    assert_eq!(html.matches("class=\"details\"").count(), 1);
    assert!(!html.contains("Again"));

    // The inline editor, the preview and the form's own check draw it the same way.
    for screen in ["edit", "preview"] {
        let (s, page) = t.get(A, &format!("/admin/content/{id}/{screen}")).await;
        assert_eq!(s, StatusCode::OK);
        let page = page
            .replace("&#60;", "<")
            .replace("&#62;", ">")
            .replace("&#34;", "\"")
            .replace("&lt;", "<")
            .replace("&gt;", ">")
            .replace("&quot;", "\"");
        let list = format!("Attend the meeting</h2>\n<dl>\n{FIELDS}</dl>");
        assert_eq!(page.matches(&list).count(), 1, "{screen}");
    }
    // The editor's saves too, with the values it holds.
    let secs = &v["latest_revision"]["sections"];
    let now = ok(&t, "GET", &format!("/api/v1/content/{id}"), json!({})).await;
    let saved = ok(
        &t,
        "PUT",
        &format!("/admin/content/{id}/edit/save"),
        json!({"session": uuid::Uuid::now_v7(), "base_revision_id": now["latest_revision"]["id"],
               "values": {"title": "Board", "place": "Library"}, "sections": secs,
               "render": [secs[1]["id"], secs[3]["id"]]}),
    )
    .await;
    let drawn = |i: usize| {
        saved["html"][secs[i]["id"].as_str().unwrap()]
            .as_str()
            .unwrap()
    };
    assert!(
        drawn(1).contains("<dt>Place</dt><dd>Library</dd>"),
        "{saved:#}"
    );
    assert_eq!(drawn(3), "");
    // No heading: named by the theme's word, as at the end.
    let (_, path, _) = meeting(&t, values, json!([{"type": "details"}, text("After.")])).await;
    let html = visit(&t, A, &path).await.text();
    assert!(
        html.contains(&format!(
            "<section class=\"details\" aria-label=\"Details\">\n<dl>\n{FIELDS}</dl>\n</section>\n<div class=\"text\">"
        )),
        "{html}"
    );
    // Nothing filled in: nothing, not an empty box.
    let (_, path, _) = meeting(
        &t,
        json!({}),
        json!([{"type": "details", "values": {"heading": "Attend"}}, text("After.")]),
    )
    .await;
    let html = visit(&t, A, &path).await.text();
    assert!(
        !html.contains("Attend") && !html.contains("details"),
        "{html}"
    );

    // Offered for a type with fields of its own, and not for a plain page.
    let page_id = plain_page(&t, "Plain", "/plain").await;
    let (_, form) = t.get(A, &format!("/admin/content/{id}")).await;
    assert!(form.contains("value=\"add:details\""), "{form}");
    let (_, form) = t.get(A, &format!("/admin/content/{page_id}")).await;
    assert!(form.contains("value=\"add:table\"") && !form.contains("value=\"add:details\""));
}

#[tokio::test]
async fn the_details_of_a_translated_page() {
    let t = two().await;
    meetings(&t).await;
    ok(
        &t,
        "POST",
        "/api/v1/languages",
        json!({"code": "es", "live": true}),
    )
    .await;
    let (id, path, v) = meeting(
        &t,
        json!({"when": "2027-01-11", "place": "Town Hall"}),
        json!([{"type": "details", "values": {"heading": "Attend the meeting"}}, text("After.")]),
    )
    .await;
    let sid = v["latest_revision"]["sections"][0]["id"].as_str().unwrap();
    let hid = heading_id(&v, 0);
    let base = format!("/api/v1/content/{id}/translations/es");
    let live = async |body: Value| {
        ok(&t, "PUT", &base, body).await;
        ok(
            &t,
            "POST",
            &format!("{base}/transitions"),
            json!({"action": "publish"}),
        )
        .await;
        visit(&t, A, &format!("/es{path}")).await.text()
    };
    // The heading is not translated yet: it says it is in English, and so do the field names.
    // The list itself belongs to the page.
    let html = live(json!({"values": {"title": "Junta"}})).await;
    let list = |heading: &str| {
        format!(
            "<section class=\"details\" aria-labelledby=\"{hid}\">\n{heading}\n<dl lang=\"en\">\n"
        )
    };
    assert!(
        html.contains(&list(&format!(
            "<h2 id=\"{hid}\" lang=\"en\">Attend the meeting</h2>"
        ))),
        "{html}"
    );
    assert_eq!(html.matches("class=\"details\"").count(), 1);
    // Translated.
    let html = live(json!({"sections": {sid: {"heading": "Asista a la junta"}}})).await;
    assert!(
        html.contains(&list(&format!("<h2 id=\"{hid}\">Asista a la junta</h2>"))),
        "{html}"
    );
    assert!(html.contains("<dt>Place</dt><dd>Town Hall</dd>"));
}
