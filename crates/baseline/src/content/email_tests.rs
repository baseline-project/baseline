//! Where an email address is drawn on a page, against a real Postgres: it may break before its
//! `@` there, and is in one piece in what is stored, searched and sent.
use crate::listings::calendar_tests::{App, town};
use serde_json::{Value, json};

/// An address as it is drawn.
const LINK: &str = "<a href=\"mailto:town.clerk@town.example\">town.clerk<wbr>@town.example</a>";
const PLAIN: &str = "town.clerk@town.example";

/// A town with offices, one of them the clerk's, and a page about them: a listing, a table, a
/// contact and a section of the site's own.
async fn offices() -> (App, String) {
    let a = town().await;
    a.ok(
        "POST",
        "/api/v1/content-types",
        json!({"machine_name": "office", "label": "Office", "url_pattern": "/offices/{title}",
            "fields": [
                {"name": "title", "label": "Title", "kind": "text", "required": true, "max_length": 80},
                {"name": "summary", "label": "Summary", "kind": "formatted_text"},
                {"name": "email", "label": "Email", "kind": "email"},
                {"name": "desk", "label": "Front desk", "kind": "text"}]}),
    )
    .await;
    a.ok(
        "POST",
        "/api/v1/listings",
        json!({"label": "Offices", "content_type": "office",
               "fields": ["title", "summary", "f:email", "f:desk"]}),
    )
    .await;
    a.ok(
        "POST",
        "/api/v1/section-types",
        json!({"machine_name": "help_line", "label": "Help line",
            "allowed_everywhere": true, "fields": [
            {"name": "who", "label": "Who", "kind": "email"},
            {"name": "write", "label": "Write to", "kind": "link"}]}),
    )
    .await;
    a.publish(
        "office",
        "/offices/clerk",
        json!({"title": "Town clerk", "email": PLAIN, "desk": PLAIN,
               "summary": format!("<p>Write to <a href=\"mailto:{PLAIN}\">{PLAIN}</a>.</p>")}),
        json!([]),
    )
    .await;
    let page = a
        .publish(
            "page",
            "/offices",
            json!({"title": "Offices"}),
            json!([
                {"type": "listing", "values": {"listing": "offices"}},
                {"type": "table", "values": {"rows": format!("Office | Email\nClerk | {PLAIN}\nWho | ask {PLAIN}")}},
                {"type": "contact", "values": {"name": "Clerk", "email": PLAIN, "hours": "9 to 5"}},
                {"type": "help_line", "values": {"who": PLAIN,
                    "write": {"url": format!("mailto:{PLAIN}?subject=Dogs"), "title": PLAIN}}}]),
        )
        .await;
    (a, page)
}

/// What stands between `from` and the next `to`.
fn between<'a>(html: &'a str, from: &str, to: &str) -> &'a str {
    let i = html
        .find(from)
        .unwrap_or_else(|| panic!("no {from} in {html}"));
    let rest = &html[i + from.len()..];
    &rest[..rest.find(to).unwrap_or(rest.len())]
}

#[tokio::test]
async fn an_address_may_break_before_its_at_wherever_it_is_drawn() {
    let (a, _) = offices().await;
    let page = a.page("/offices").await.body;

    let list = between(&page, "<ul class=\"listing-items\">", "</ul>");
    assert!(list.contains(&format!("<p>Write to {LINK}.</p>")), "{list}");
    assert_eq!(
        list.matches(&format!("<dd>{LINK}</dd>")).count(),
        2,
        "{list}"
    );
    let table = between(&page, "<tbody", "</tbody>");
    assert!(table.contains(&format!(">{LINK}</td>")), "{table}");
    // Not an address and nothing else: as written.
    assert!(table.contains(&format!(">ask {PLAIN}</td>")), "{table}");
    assert!(
        page.contains(&format!(
            "<li><span class=\"contact-label\">Email:</span> {LINK}</li>"
        )),
        "{page}"
    );
    assert!(
        page.contains("<li><span class=\"contact-label\">Hours:</span> 9 to 5</li>"),
        "{page}"
    );
    let own = &page[page.find("</tbody>").unwrap()..];
    assert_eq!(
        own.matches(LINK).count(),
        2,
        "the contact and the site's section: {own}"
    );
    assert!(
        own.contains(&LINK.replace("\">", "?subject=Dogs\">")),
        "{own}"
    );

    // The office's own page: its details.
    let office = a.page("/offices/clerk").await.body;
    let details = between(&office, "<dl", "</dl>");
    assert_eq!(
        details.matches(&format!("<dd>{LINK}</dd>")).count(),
        2,
        "{details}"
    );
}

#[tokio::test]
async fn an_address_is_in_one_piece_wherever_it_is_not_drawn() {
    let (a, page) = offices().await;
    // Stored, and given to an editor or an agent.
    let item = a
        .ok("GET", &format!("/api/v1/content/{page}"), Value::Null)
        .await
        .to_string();
    assert!(item.contains(PLAIN) && !item.contains("<wbr>"), "{item}");
    let rows = a
        .ok("GET", "/api/v1/listings/offices/results", Value::Null)
        .await
        .to_string();
    assert!(rows.contains(PLAIN) && !rows.contains("<wbr>"), "{rows}");

    // In the words around what a search found, and in the index.
    crate::search::sync(&a.db).await.unwrap();
    let found = a.page("/search?q=write").await.body;
    assert!(
        found.contains("href=\"/offices/clerk\"") && found.contains(PLAIN),
        "{found}"
    );
    assert!(!found.contains("<wbr>"), "{found}");
    let index: Vec<String> = sqlx::query_scalar("SELECT body FROM search_published")
        .fetch_all(&a.db)
        .await
        .unwrap();
    assert!(index.iter().any(|b| b.contains(PLAIN)) && !index.iter().any(|b| b.contains("wbr")));

    // A calendar file, whose description is a summary with a link.
    a.publish(
        "meeting",
        "/meetings/board",
        json!({"title": "Select Board", "meeting_date": "2027-01-11", "time": "6 p.m.",
               "summary": format!("<p>Questions: <a href=\"mailto:{PLAIN}\">{PLAIN}</a></p>")}),
        json!([]),
    )
    .await;
    let file = a
        .page("/meetings/board.ics")
        .await
        .body
        .replace("\r\n ", "");
    assert!(
        file.contains(&format!("DESCRIPTION:Questions: {PLAIN}\r\n")),
        "{file}"
    );
    // The page's description for search engines comes from the same summary.
    let meeting = a.page("/meetings/board").await.body;
    assert!(
        meeting.contains(&format!(
            "<meta name=\"description\" content=\"Questions: {PLAIN}\">"
        )),
        "{meeting}"
    );
}

/// A contact's labels are in an element of their own, in the page's language, or marked as
/// English on a page in a language the theme has no words for.
#[tokio::test]
async fn a_contacts_labels_can_be_styled_in_any_language() {
    let a = town().await;
    let mut c = a.db.acquire().await.unwrap();
    let site: uuid::Uuid = sqlx::query_scalar("SELECT id FROM site")
        .fetch_one(&mut *c)
        .await
        .unwrap();
    let section: crate::content::validate::Section = serde_json::from_value(json!({
        "id": uuid::Uuid::now_v7(), "type": "contact",
        "values": {"name": "Clerk", "address": "2 Wharf Lane\nCabot Cove", "email": PLAIN,
                   "phone": "207-555-0146", "hours": "9 to 5"}}))
    .unwrap();
    for (lang, labels) in [
        (
            "es",
            ["Dirección", "Correo electrónico", "Teléfono", "Horario"],
        ),
        (
            "is",
            [
                "<span lang=\"en\">Address</span>",
                "<span lang=\"en\">Email</span>",
                "<span lang=\"en\">Phone</span>",
                "<span lang=\"en\">Hours</span>",
            ],
        ),
    ] {
        let page = std::sync::Arc::new(crate::theme::PageLangCtx {
            lang: lang.into(),
            chain: vec![lang.into()],
            default: "en".into(),
            prefix: None,
        });
        let html = crate::theme::PAGE_LANG
            .scope(
                page,
                crate::content::render::render_section(
                    &mut c,
                    site,
                    &section,
                    &[],
                    &mut Default::default(),
                ),
            )
            .await
            .unwrap();
        let of = |n: usize| format!("<span class=\"contact-label\">{}:</span> ", labels[n]);
        for line in [
            format!(
                "<li class=\"contact-address\">{}2 Wharf Lane<br>Cabot Cove</li>",
                of(0)
            ),
            format!("<li>{}{LINK}</li>", of(1)),
            format!(
                "<li>{}<a href=\"tel:2075550146\">207-555-0146</a></li>",
                of(2)
            ),
            format!("<li>{}9 to 5</li>", of(3)),
        ] {
            assert!(html.contains(&line), "{line}\n{html}");
        }
    }
}
