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
         <div class=\"table-note\"><p><a href=\"/fees\">Every fee</a></p></div>\n\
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
            "data-label=\"Length\">&lt;20 ft</th><td role=\"cell\" data-label=\"Fee\">$75</td>"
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
