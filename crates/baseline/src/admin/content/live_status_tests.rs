//! What the admin says of a page visitors can see: its status with something newer over it, in
//! the list, the editors and page settings, and what changed in its own settings since it was
//! last published, on the compare screen and in the review queue. (Search, home, people and
//! Site basics: `tests/ops.rs`.)

use crate::content::live_settings_tests::{App, PUBLISHER, app};
use axum::http::StatusCode;
use serde_json::{Value, json};
use uuid::Uuid;

async fn act(a: &App, id: &str, body: Value) {
    a.ok(
        "POST",
        &format!("/api/v1/content/{id}/transitions"),
        Some(body),
    )
    .await;
}

async fn save(a: &App, id: &str, title: &str) {
    a.ok(
        "PUT",
        &format!("/api/v1/content/{id}/draft"),
        Some(json!({"values": {"title": title}, "sections": []})),
    )
    .await;
}

/// The status a row of the list shows: the mark's classes and the words, with the day after
/// them if there is one.
fn shown(list: &str, id: &str) -> (String, String) {
    let row = list
        .split_once(&format!("id=\"sel-{id}\""))
        .unwrap_or_else(|| panic!("no row for {id}: {list}"))
        .1;
    let status = row.split_once("<span class=\"status\">").unwrap().1;
    let (mark, rest) = status
        .split_once("<span class=\"")
        .unwrap()
        .1
        .split_once("\" aria-hidden=\"true\"></span>")
        .unwrap();
    let (words, rest) = rest.split_once("</span>").unwrap();
    let day = rest
        .trim_start()
        .strip_prefix("<span class=\"status\">")
        .map(|r| format!(" {}", r.split_once("</span>").unwrap().0));
    (
        mark.to_owned(),
        format!("{words}{}", day.unwrap_or_default()),
    )
}

const GREEN: &str = "mark mark-circle mark-green";

#[tokio::test]
async fn a_live_page_is_published_whatever_is_over_it() {
    let a = app().await;
    let newer = a.published("Winter parking", "/winter").await;
    save(&a, &newer, "Winter parking 2027").await;
    let review = a.published("Permit fees", "/fees").await;
    save(&a, &review, "Permit fees 2027").await;
    act(&a, &review, json!({"action": "submit"})).await;
    let update = a.published("Budget hearing", "/budget").await;
    save(&a, &update, "Budget hearing 2027").await;
    let at = json!({"action": "schedule", "publish_at": "2099-01-12T15:00:00Z"});
    act(&a, &update, at.clone()).await;
    let plain = a.published("Dog licenses", "/dogs").await;
    let draft = a.draft("Holiday hours", "/hours").await;
    let waiting = a.draft("Leaf pickup", "/leaves").await;
    act(&a, &waiting, at).await;

    let list = a.get("*", "/admin/content").await.body;
    for (id, words) in [
        (&newer, "Published, newer draft"),
        (&review, "Published, draft in review"),
        (&update, "Published, update scheduled Jan 12, 2099"),
        (&plain, "Published"),
    ] {
        assert_eq!(shown(&list, id), (GREEN.into(), words.into()));
    }
    assert_eq!(shown(&list, &draft).1, "Draft");
    assert_eq!(shown(&list, &waiting).1, "Scheduled");

    // A page visitors can see is under its own state and under Published.
    let has = |list: &str, ids: &[&String]| {
        for id in [&newer, &review, &update, &plain, &draft, &waiting] {
            let there = list.contains(&format!("id=\"sel-{id}\""));
            assert_eq!(there, ids.contains(&id), "{id}: {list}");
        }
    };
    let filtered = async |f: &str| a.get("*", &format!("/admin/content?status={f}")).await.body;
    has(&filtered("draft").await, &[&newer, &draft]);
    has(&filtered("in_review").await, &[&review]);
    has(&filtered("scheduled").await, &[&update, &waiting]);
    let published = filtered("published").await;
    has(&published, &[&newer, &review, &update, &plain]);
    // The counts say the same, on the chips, in the sheet and under the list; they add up to
    // more than All.
    let chip = |list: &str, label: &str| {
        let (_, rest) = list
            .split_once(&format!("<span class=\"chip-label\">{label}</span>"))
            .unwrap_or_else(|| panic!("no chip {label}: {list}"));
        let (_, n) = rest.split_once("<span class=\"chip-count\">").unwrap();
        n.split_once("</span>").unwrap().0.to_owned()
    };
    for (label, n) in [
        ("All", "6"),
        ("Drafts", "2"),
        ("In review", "1"),
        ("Scheduled", "2"),
        ("Published", "4"),
    ] {
        assert_eq!(chip(&published, label), n, "{label}");
    }
    assert!(
        published.contains("value=\"published\" checked data-count=\"4\""),
        "{published}"
    );
    assert!(published.contains("1–4 of 4"), "{published}");
    // In the trash it is not on the site: gone from the filter and its count.
    a.ok("POST", &format!("/api/v1/content/{plain}/trash"), None)
        .await;
    let published = filtered("published").await;
    has(&published, &[&newer, &review, &update]);
    assert_eq!(chip(&published, "Published"), "3");
    a.ok("POST", &format!("/api/v1/content/{plain}/untrash"), None)
        .await;
    // A saved view keeps the filter, so it opens the same list.
    let view = a
        .ok(
            "POST",
            "/api/v1/content/views",
            Some(json!({"name": "On the site", "filters": {"status": "published"}})),
        )
        .await;
    let open = format!(
        "/admin/content?status=published&view={}",
        view["id"].as_str().unwrap()
    );
    let page = a.get("*", &open).await.body;
    has(&page, &[&newer, &review, &update, &plain]);

    // The API goes by the item's own state, as before.
    let counts = a.ok("GET", "/api/v1/content/counts", None).await;
    assert_eq!(
        (&counts["draft"], &counts["published"]),
        (&json!(2), &json!(1))
    );
    let v = a.ok("GET", "/api/v1/content?status=published", None).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 1, "{v}");
    assert_eq!(v["items"][0]["id"], plain.as_str());
    let v = a.ok("GET", &format!("/api/v1/content/{newer}"), None).await;
    assert_eq!(v["status"], "draft");
    let v = a.ok("GET", "/api/v1/content?status=draft", None).await;
    assert_eq!(v["items"].as_array().unwrap().len(), 2, "{v}");

    // The band of the inline editor and of page settings (without the day; a word or two on a
    // phone, with the full words for screen readers), and the panel of each editor (with it).
    for (id, words, short, day) in [
        (&newer, "Published, newer draft", "Newer draft", ""),
        (&review, "Published, draft in review", "In review", ""),
        (
            &update,
            "Published, update scheduled",
            "Update scheduled",
            "<span class=\"status\">Jan 12, 2099</span>",
        ),
    ] {
        let band = format!(
            "<span class=\"mark band-mark band-published\" aria-hidden=\"true\"></span><span class=\"ie-state-text\"><span class=\"ie-state-long\">{words}</span><span class=\"ie-state-short\" aria-hidden=\"true\">{short}</span></span></span>"
        );
        let settings = a
            .get("*", &format!("/admin/content/{id}/settings"))
            .await
            .body;
        assert!(settings.contains(&band), "{band}: {settings}");
        let editor = a.get("*", &format!("/admin/content/{id}/edit")).await.body;
        assert!(editor.contains(&band), "{band}: {editor}");
        // Send is there for the draft only, and then the way back is an arrow on a phone.
        assert_eq!(
            editor.contains("<span class=\"band-m-long\">Back</span>"),
            id == &newer,
            "{editor}"
        );
        assert!(
            editor.contains(&format!("\"status_short\":\"{short}\"")),
            "{editor}"
        );
        let form = a.get("*", &format!("/admin/content/{id}")).await.body;
        let panel = format!("<span class=\"{GREEN}\" aria-hidden=\"true\"></span>{words}</span>");
        for page in [&editor, &form] {
            let (_, rest) = page
                .split_once(&panel)
                .unwrap_or_else(|| panic!("{panel}: {page}"));
            // The day, or the end of the line.
            let next = if day.is_empty() { "</p>" } else { day };
            assert!(rest.trim_start().starts_with(next), "{next}: {rest}");
        }
    }
}
