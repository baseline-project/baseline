//! Two sites on one install, one in English and one in Spanish: each one's search page is in
//! its own language, frame and all, whichever site was asked for something last and however many
//! are asked at once.
use crate::sites::tests::{Two, two};
use crate::theme::words::{Words, for_lang};
use axum::http::StatusCode;
use serde_json::{Value, json};
use std::sync::Arc;

const EN: &str = "portalder.gov";
const ES: &str = "parks.portalder.gov";

async fn ok(t: &Two, method: &str, host: &str, uri: &str, body: Value) -> Value {
    let (s, b) = t.send(method, host, uri, Some(body)).await;
    assert!(s.is_success(), "{method} {host}{uri}: {s} {b}");
    serde_json::from_str(&b).unwrap_or(Value::Null)
}

/// Each site has a page and some news about the ferry, a `popular` menu, a search box in its header and an
/// alert that says when it was posted.
async fn sites() -> Two {
    let t = two().await;
    t.admin_of(t.b).await;
    ok(
        &t,
        "POST",
        ES,
        "/api/v1/languages",
        json!({"code": "es", "live": true}),
    )
    .await;
    ok(
        &t,
        "PATCH",
        ES,
        "/api/v1/languages/es",
        json!({"make_default": true}),
    )
    .await;
    for (host, site) in [(EN, t.a), (ES, t.b)] {
        for ty in ["page", "news"] {
            let item = ok(
                &t,
                "POST",
                host,
                "/api/v1/content",
                json!({"type": ty, "path": format!("/ferry-{ty}"), "values": {"title": "Ferry", "summary": "<p>Boats.</p>"},
                       "sections": []}),
            )
            .await;
            let id = item["id"].as_str().unwrap();
            ok(
                &t,
                "POST",
                host,
                &format!("/api/v1/content/{id}/transitions"),
                json!({"action": "publish"}),
            )
            .await;
        }
        for sql in [
            "INSERT INTO menu (id, site_id, machine_name, label) VALUES (gen_random_uuid(), $1, 'popular', 'Popular')",
            "INSERT INTO menu_link (id, menu_id, label, url)
             SELECT gen_random_uuid(), id, 'Ferry', '/ferry-page' FROM menu
              WHERE site_id = $1 AND machine_name = 'popular'",
            "INSERT INTO frame_block (id, frame_id, region, weight, kind, heading)
             SELECT gen_random_uuid(), id, 'header', 5, 'search', '' FROM page_frame
              WHERE is_default AND site_id = $1",
            "INSERT INTO site_alert (site_id, message, severity, starts_at)
             VALUES ($1, 'Ferry', 'info', '2020-01-04T14:40:00Z')",
        ] {
            sqlx::query(sql).bind(site).execute(&t.db).await.unwrap();
        }
        crate::sites::scope(site, super::sync(&t.db)).await.unwrap();
    }
    t
}

/// Something is asked of `host` that reads its languages: an address with nothing at it.
async fn touch(t: &Two, host: &str) {
    let (s, _) = t.get(host, "/nothing-here").await;
    assert_eq!(s, StatusCode::NOT_FOUND);
}

/// The first word of the alert's line in these words: "Posted".
fn posted(w: &Words) -> String {
    let at = chrono::NaiveDate::from_ymd_opt(2020, 1, 4)
        .and_then(|d| d.and_hms_opt(9, 40, 0))
        .unwrap();
    let line = crate::theme::posted::words(at, true, w.lang);
    line.split(' ').next().unwrap().to_owned()
}

/// What is wrong with a search page that is to be in `mine` and in no part in `other`.
fn wrong(html: &str, uri: &str, mine: &Words, other: &Words) -> Vec<String> {
    let said = |w: &Words| -> Vec<(&str, String)> {
        let mut all = vec![
            ("language", format!("<html lang=\"{}\"", w.lang)),
            ("heading", format!("<h1>{}</h1>", w.search_heading)),
            ("label", format!(">{}</label>", w.search_this_site)),
            ("breadcrumb", format!("<a href=\"/\">{}</a>", w.home)),
            ("skip link", format!(">{}</a>", w.skip)),
            ("alert", format!("<span class=\"alert-time\">{}", posted(w))),
        ];
        if uri.contains("q=ferry") {
            all.push(("filter", format!(">{} <span class=\"n\">", w.all)));
        }
        if uri.contains("zzqxy") {
            all.push(("tips", w.search_tips.to_owned()));
        }
        all
    };
    let mut out: Vec<String> = said(mine)
        .into_iter()
        .filter(|(_, s)| !html.contains(s.as_str()))
        .map(|(what, s)| format!("{uri} in {}: no {what} {s}", mine.lang))
        .collect();
    out.extend(
        said(other)
            .into_iter()
            .filter(|(_, s)| html.contains(s.as_str()))
            .map(|(what, s)| format!("{uri} in {}: has {what} {s}", mine.lang)),
    );
    if uri.contains("zzqxy") && !html.contains("class=\"related-links popular\"") {
        out.push(format!("{uri} in {}: no popular links", mine.lang));
    }
    out
}

const ASKED: [&str; 3] = ["/search?q=ferry", "/search?q=zzqxy", "/search"];

#[tokio::test]
async fn each_sites_search_is_in_its_own_language_in_turns() {
    let t = sites().await;
    let (en, es) = (for_lang("en"), for_lang("es"));
    let mut bad = Vec::new();
    for uri in ASKED {
        // The other site was asked last, then this one was.
        for (host, mine, other, last) in [
            (EN, en, es, ES),
            (ES, es, en, EN),
            (EN, en, es, EN),
            (ES, es, en, ES),
        ] {
            touch(&t, last).await;
            let (s, html) = t.get(host, uri).await;
            assert_eq!(s, StatusCode::OK, "{html}");
            bad.extend(wrong(&html, uri, mine, other));
        }
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn each_sites_search_is_in_its_own_language_at_the_same_time() {
    let t = Arc::new(sites().await);
    let mut all = tokio::task::JoinSet::new();
    for n in 0..160 {
        let t = t.clone();
        all.spawn(async move {
            let (en, es) = (for_lang("en"), for_lang("es"));
            let (host, mine, other) = if n % 2 == 0 {
                (EN, en, es)
            } else {
                (ES, es, en)
            };
            if n % 5 == 0 {
                touch(&t, host).await;
            }
            let uri = ASKED[n % 3];
            let (s, html) = t.get(host, uri).await;
            assert_eq!(s, StatusCode::OK, "{html}");
            wrong(&html, uri, mine, other)
        });
    }
    let bad: Vec<String> = all.join_all().await.into_iter().flatten().collect();
    assert!(
        bad.is_empty(),
        "{} wrong: {:#?}",
        bad.len(),
        &bad[..bad.len().min(8)]
    );
}
