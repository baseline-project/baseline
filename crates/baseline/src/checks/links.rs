//! The link checker (R03): every link on every published page, nightly and on demand.
//!
//! Links are read from each published revision's values (formatted text `<a href>`, and link
//! fields), remembering the section each is in so the report can say where. Each distinct
//! address is checked once per run:
//!
//! - addresses on this site (`/…`): a published page, a redirect, a media file, or an admin
//!   or system path; anything else is "Page not found";
//! - other sites: `HEAD` (then `GET` if `HEAD` is refused), following up to five redirects,
//!   10 seconds each, eight at a time. 404 and 410 are "Page not found" and "Page is gone"; no
//!   connection or a timeout is "Site did not answer"; 5xx is "Site had an error".
//!
//! A problem found again keeps its first-seen date; one not found again is marked fixed.
use crate::checks::activity::{self, Level};
use crate::jobs::Handlers;
use crate::notifications;
use serde_json::{Map, Value};
use sqlx::PgPool;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

pub const JOB_ALL: &str = "links.check_all";

pub fn handlers(h: Handlers) -> Handlers {
    h.on(JOB_ALL, |db, _| {
        Box::pin(async move {
            // Turned off in Extend › Extensions.
            if !crate::extensions::builtin::on(crate::extensions::builtin::LINK_CHECKER) {
                return Ok(());
            }
            check_all(&db).await?;
            Ok(())
        })
    })
}

/// One link on a page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Found {
    pub url: String,
    pub text: String,
    pub section_id: String,
    pub section_label: String,
}

/// `href`s and their text in an HTML fragment.
pub fn hrefs(html: &str, out: &mut Vec<(String, String)>) {
    let mut rest = html;
    while let Some(at) = rest.find("<a ") {
        rest = &rest[at + 3..];
        let Some(end) = rest.find('>') else { break };
        let attrs = &rest[..end];
        let href = attrs.find("href=\"").map(|i| {
            let v = &attrs[i + 6..];
            v[..v.find('"').unwrap_or(v.len())].to_string()
        });
        let body = &rest[end + 1..];
        let text_end = body.find("</a>").unwrap_or(body.len());
        let mut text = String::new();
        let mut in_tag = false;
        for c in body[..text_end].chars() {
            match c {
                '<' => in_tag = true,
                '>' => in_tag = false,
                _ if !in_tag => text.push(c),
                _ => {}
            }
        }
        if let Some(h) = href {
            out.push((
                h.replace("&amp;", "&"),
                text.replace("&amp;", "&").trim().to_string(),
            ));
        }
        rest = &body[text_end..];
    }
}

fn collect(v: &Value, out: &mut Vec<(String, String)>) {
    match v {
        Value::String(s) if s.contains("<a ") => hrefs(s, out),
        Value::Object(o) => {
            // A link field: {"url": "...", "text": "..."}.
            if let Some(u) = o.get("url").and_then(Value::as_str) {
                let t = o.get("text").and_then(Value::as_str).unwrap_or("");
                out.push((u.to_string(), t.to_string()));
            }
            o.values().for_each(|x| collect(x, out));
        }
        Value::Array(a) => a.iter().for_each(|x| collect(x, out)),
        _ => {}
    }
}

/// What people call a section: its heading if it has one, else its type.
fn section_label(values: &Map<String, Value>, type_label: &str) -> String {
    for k in ["heading", "title", "label", "name"] {
        if let Some(s) = values.get(k).and_then(Value::as_str) {
            let s = s.trim();
            if !s.is_empty() && !s.contains('<') {
                return format!("\"{}\" section", s.chars().take(60).collect::<String>());
            }
        }
    }
    format!("{type_label} section")
}

/// Every link in a revision, with the section it sits in.
pub fn links_in(fields: &Value, sections: &Value, types: &HashMap<String, String>) -> Vec<Found> {
    let mut out = Vec::new();
    let mut raw = Vec::new();
    collect(fields, &mut raw);
    out.extend(raw.drain(..).map(|(url, text)| Found {
        url,
        text,
        section_id: String::new(),
        section_label: String::new(),
    }));
    for s in sections.as_array().map(Vec::as_slice).unwrap_or(&[]) {
        let values = s.get("values").cloned().unwrap_or(Value::Null);
        collect(&values, &mut raw);
        let kind = s.get("type").and_then(Value::as_str).unwrap_or("");
        let label = section_label(
            values.as_object().unwrap_or(&Map::new()),
            types.get(kind).map(String::as_str).unwrap_or("A"),
        );
        let id = s
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        out.extend(raw.drain(..).map(|(url, text)| Found {
            url,
            text,
            section_id: id.clone(),
            section_label: label.clone(),
        }));
    }
    out.retain(|f| {
        let u = f.url.trim();
        !(u.is_empty() || u.starts_with('#') || u.starts_with("mailto:") || u.starts_with("tel:"))
    });
    out
}

/// A check's verdict: `None` when the link works, else (problem, detail).
type Verdict = Option<(&'static str, String)>;

/// The words R03 uses for a problem.
pub fn problem_words(p: &str) -> &'static str {
    match p {
        "not_found" => "Page not found",
        "gone" => "Page is gone",
        "no_answer" => "Site did not answer",
        "server_error" => "Site had an error",
        "refused" => "Site refused the check",
        _ => "Link does not work",
    }
}

fn classify(status: u16) -> Verdict {
    match status {
        200..=399 => None,
        404 => Some(("not_found", "404".into())),
        410 => Some(("gone", "410".into())),
        401 | 403 | 429 => None, // the page exists; we may not read it
        500..=599 => Some(("server_error", status.to_string())),
        _ => Some(("refused", status.to_string())),
    }
}

/// Why a site did not answer, in a few plain words (never the error's own text, which can
/// name addresses and ports).
fn no_answer_words(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "timed out".into()
    } else if e.is_redirect() {
        "redirects too many times, or to an address that is not public".into()
    } else if e.is_connect() {
        "could not connect".into()
    } else {
        "no answer".into()
    }
}

async fn check_external(http: &reqwest::Client, url: &str) -> Verdict {
    match http.head(url).send().await {
        Ok(r) if r.status().as_u16() == 405 || r.status().as_u16() == 501 => {
            match http.get(url).send().await {
                Ok(r) => classify(r.status().as_u16()),
                Err(e) => Some(("no_answer", no_answer_words(&e))),
            }
        }
        Ok(r) => classify(r.status().as_u16()),
        Err(e) => Some(("no_answer", no_answer_words(&e))),
    }
}

/// Paths on this site that always answer.
fn system_path(p: &str) -> bool {
    p == "/"
        || [
            "/admin", "/sign-in", "/media/", "/assets/", "/static/", "/api/", "/beacon",
        ]
        .iter()
        .any(|s| p.starts_with(s))
}

async fn check_internal(db: &PgPool, site: Uuid, path: &str) -> sqlx::Result<Verdict> {
    let path = path.split(['?', '#']).next().unwrap_or("/");
    if system_path(path) {
        return Ok(None);
    }
    let trimmed = if path.len() > 1 {
        path.trim_end_matches('/')
    } else {
        path
    };
    let ok: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM content_item WHERE site_id = $2 AND path = $1
                           AND published_revision_id IS NOT NULL AND trashed_at IS NULL)
             OR EXISTS (SELECT 1 FROM redirect WHERE site_id = $2 AND from_path = $1)",
    )
    .bind(trimmed)
    .bind(site)
    .fetch_one(db)
    .await?;
    Ok((!ok).then(|| ("not_found", "404".to_string())))
}

type PageRow = (Uuid, String, Value, Value);

/// Checks every link on every published page of this site (`crate::sites`). Returns (links
/// checked, problems found).
pub async fn check_all(db: &PgPool) -> anyhow::Result<(usize, usize)> {
    let site = crate::sites::id(db).await?;
    let origin: Option<String> = sqlx::query_scalar("SELECT origin FROM site WHERE id = $1")
        .bind(site)
        .fetch_optional(db)
        .await?;
    let origin = origin.unwrap_or_default();
    let types: HashMap<String, String> =
        sqlx::query_as::<_, (String, String)>("SELECT machine_name, label FROM section_type")
            .fetch_all(db)
            .await?
            .into_iter()
            .collect();
    // Every published page's links, in pages of 500.
    let mut found: Vec<(Uuid, Found)> = Vec::new();
    let mut checked_items: Vec<Uuid> = Vec::new();
    let mut after = Uuid::nil();
    loop {
        let rows: Vec<PageRow> = sqlx::query_as(
            "SELECT i.id, i.title, r.field_values, r.sections FROM content_item i
               JOIN content_revision r ON r.id = i.published_revision_id
              WHERE i.site_id = $2 AND i.trashed_at IS NULL AND i.id > $1 ORDER BY i.id LIMIT 500",
        )
        .bind(after)
        .bind(site)
        .fetch_all(db)
        .await?;
        let Some(last) = rows.last() else { break };
        after = last.0;
        for (id, _, fields, sections) in rows {
            checked_items.push(id);
            for f in links_in(&fields, &sections, &types) {
                found.push((id, f));
            }
        }
    }
    // Each distinct address once.
    let mut urls: Vec<String> = found
        .iter()
        .map(|(_, f)| f.url.clone())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    urls.sort();
    // Links are whatever an author wrote: public addresses only, names resolved and checked
    // here, redirects checked hop by hop (`crate::net`). Otherwise the report would say which
    // hosts and ports answer on this server's own network.
    let guard = crate::net::Guard::public_only();
    let http = guard.client(
        reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent("Baseline link checker"),
        5,
    )?;
    let sem = Arc::new(tokio::sync::Semaphore::new(8));
    let mut set = tokio::task::JoinSet::new();
    let mut verdicts: HashMap<String, Verdict> = HashMap::new();
    for url in &urls {
        let local = url
            .strip_prefix(&origin)
            .filter(|_| !origin.is_empty())
            .map(|p| if p.is_empty() { "/" } else { p }.to_string())
            .or_else(|| url.starts_with('/').then(|| url.clone()));
        if let Some(path) = local {
            verdicts.insert(url.clone(), check_internal(db, site, &path).await?);
            continue;
        }
        if !(url.starts_with("http://") || url.starts_with("https://")) {
            verdicts.insert(url.clone(), Some(("refused", "not a web address".into())));
            continue;
        }
        if guard.check_str(url).is_err() {
            // An address on a private or local network: visitors cannot follow it either.
            verdicts.insert(
                url.clone(),
                Some(("refused", "not a public web address".into())),
            );
            continue;
        }
        let (http, sem, url) = (http.clone(), sem.clone(), url.clone());
        set.spawn(async move {
            let _permit = sem.acquire_owned().await;
            let v = check_external(&http, &url).await;
            (url, v)
        });
    }
    while let Some(r) = set.join_next().await {
        if let Ok((url, v)) = r {
            verdicts.insert(url, v);
        }
    }
    // Write: problems found (keeping first_seen), and mark the rest fixed.
    let mut tx = db.begin().await?;
    let mut problems = 0usize;
    let mut new_on: Vec<Uuid> = Vec::new();
    let mut seen: HashSet<(Uuid, String)> = HashSet::new();
    for (item, f) in &found {
        let Some(Some((problem, detail))) = verdicts.get(&f.url) else {
            continue;
        };
        if !seen.insert((*item, f.url.clone())) {
            continue;
        }
        problems += 1;
        let inserted: bool = sqlx::query_scalar(
            "INSERT INTO link_problem (id, item_id, url, link_text, section_id, section_label, problem, detail)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (item_id, url) DO UPDATE SET link_text = excluded.link_text,
                section_id = excluded.section_id, section_label = excluded.section_label,
                problem = excluded.problem, detail = excluded.detail, last_seen = now(),
                first_seen = CASE WHEN link_problem.fixed_at IS NULL THEN link_problem.first_seen ELSE now() END,
                fixed_at = NULL
             RETURNING (xmax = 0)",
        )
        .bind(Uuid::now_v7())
        .bind(item)
        .bind(&f.url)
        .bind(f.text.chars().take(200).collect::<String>())
        .bind(&f.section_id)
        .bind(&f.section_label)
        .bind(problem)
        .bind(detail.chars().take(300).collect::<String>())
        .fetch_one(&mut *tx)
        .await?;
        if inserted && !new_on.contains(item) {
            new_on.push(*item);
        }
    }
    let still: Vec<Uuid> = seen.iter().map(|(i, _)| *i).collect();
    let still_urls: Vec<String> = seen.iter().map(|(_, u)| u.clone()).collect();
    sqlx::query(
        "UPDATE link_problem SET fixed_at = now()
          WHERE fixed_at IS NULL
            AND (item_id, url) NOT IN (SELECT * FROM unnest($1::uuid[], $2::text[]))
            AND (item_id = ANY($3) OR NOT EXISTS (
                 SELECT 1 FROM content_item i WHERE i.id = item_id AND i.published_revision_id IS NOT NULL
                    AND i.trashed_at IS NULL))",
    )
    .bind(&still)
    .bind(&still_urls)
    .bind(&checked_items)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let level = if problems > 0 {
        Level::Warning
    } else {
        Level::Info
    };
    activity::log(
        db,
        level,
        "Link checker",
        &if problems > 0 {
            format!(
                "Link checker found {}.",
                crate::admin::content::fmt::count(problems as i64, "broken link", "broken links")
            )
        } else {
            format!(
                "Link checker checked {} and found none broken.",
                crate::admin::content::fmt::count(urls.len() as i64, "link", "links")
            )
        },
    )
    .await;
    if !new_on.is_empty() {
        let titles: Vec<String> = sqlx::query_scalar(
            "SELECT title FROM content_item WHERE id = ANY($1) ORDER BY title LIMIT 3",
        )
        .bind(&new_on)
        .fetch_all(db)
        .await?;
        let body = match titles.as_slice() {
            [a] => format!("On {a}."),
            [a, b] => format!("On {a} and {b}."),
            [a, b, ..] => format!("On {a}, {b} and more."),
            [] => String::new(),
        };
        notifications::notify_permission(
            db,
            crate::auth::permissions::CONTENT_EDIT,
            &notifications::New {
                kind: "check",
                title: format!(
                    "Check failed: Link checker found {}",
                    crate::admin::content::fmt::count(
                        problems as i64,
                        "broken link",
                        "broken links"
                    )
                ),
                body,
                href: "/admin/reports/broken-links".into(),
                action: "See links",
                actor: None,
                source_key: format!("links:{}", chrono::Utc::now().format("%Y-%m-%d")),
            },
        )
        .await?;
    }
    Ok((urls.len(), problems))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn finds_links_and_their_sections() {
        let types = HashMap::from([("text".to_string(), "Text".to_string())]);
        let fields =
            json!({"summary": "<p>See <a href=\"/fees\">the <strong>fees</strong></a>.</p>"});
        let sections = json!([
            {"id": "s1", "type": "text", "values": {"heading": "Fees",
              "body": "<p><a href=\"https://x.example/a?b=1&amp;c=2\">Form</a> <a href=\"#top\">Top</a> <a href=\"mailto:a@b.c\">Mail</a></p>"}},
            {"id": "s2", "type": "text", "values": {"body": "<p><a href=\"/x\">X</a></p>"}}
        ]);
        let got = links_in(&fields, &sections, &types);
        assert_eq!(got.len(), 3, "{got:?}");
        assert_eq!(got[0].url, "/fees");
        assert_eq!(got[0].text, "the fees");
        assert_eq!(got[1].url, "https://x.example/a?b=1&c=2");
        assert_eq!(got[1].section_label, "\"Fees\" section");
        assert_eq!(got[2].section_label, "Text section");
    }

    #[test]
    fn statuses() {
        assert_eq!(classify(200), None);
        assert_eq!(classify(404).map(|v| v.0), Some("not_found"));
        assert_eq!(classify(503).map(|v| v.0), Some("server_error"));
        assert_eq!(classify(403), None);
    }
}
