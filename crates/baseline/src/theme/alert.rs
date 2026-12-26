//! The alert bar: one site-wide notice at the top of every public page ("Snow emergency: no
//! parking on Front Street until 6 pm"). Editors with `content.publish` set it on Structure ›
//! Alert bar, through the JSON API or with the `alert.*` tools.
//!
//! - **What it holds.** The words, an optional link (address and its words), a severity
//!   (`info` or `urgent`) and when it shows: from `starts_at` to `ends_at`, either open. Times
//!   are instants; screens show and take them on the site's clock.
//! - **Drawing.** The default theme draws it as plain HTML before the header: a labelled
//!   region ("Notice" or "Urgent notice") holding one paragraph, urgent words in `<strong>`.
//!   No `role="alert"`: the page is static, so the notice is simply the first thing on it.
//! - **When it was posted.** A bar with a start time says it, and so does one set today
//!   (`super::posted`): "Posted 9:40 a.m.", and on a later day which day it was. A stored page
//!   can't say "9:40 a.m." for longer than its day, so a page that says when also carries
//!   [`crate::listings::DAY_KEY`]: it is drawn again at the site's midnight. Nothing runs at
//!   midnight in the public edition, so pages drawn for it always name the day.
//! - **Invalidation.** Every stored page carries the key [`KEY`]. Setting, changing or taking
//!   down the bar drops them all; so does [`EDGE_JOB`], queued for the start and the end, so the
//!   bar appears and goes on time without anyone saving anything.
//!
//! | Method and path | Operation |
//! |---|---|
//! | `GET /api/v1/alert` | `alert.get`: the bar, and whether it shows now |
//! | `PUT /api/v1/alert` | `alert.set`: set or replace it |
//! | `DELETE /api/v1/alert` | `alert.clear`: take it down |

use crate::AppState;
use crate::content::error::{FieldError, Problem, Result};
use crate::content::render::{self, Purge};
use crate::content::{Actor, audit};
#[cfg(feature = "manage")]
use crate::jobs::{self, Job};
use crate::manifest::{Method, Route, Routes};
#[cfg(feature = "manage")]
use crate::mcp::registry::{Effect, Op, obj, one_of, string};
use crate::permissions::CONTENT_PUBLISH as PERMISSION;
#[cfg(feature = "manage")]
use crate::taxonomy::api::{API, write};
use crate::timing;
use axum::Json;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, put};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

/// The dependency key every stored page carries: the bar may change any of them.
pub const KEY: &str = "alert";
/// Drops the stored pages when the bar starts or ends ([`KEY`]).
pub const EDGE_JOB: &str = "alert.edge";

pub const MESSAGE_MAX: usize = 300;
pub const LINK_TEXT_MAX: usize = 80;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    #[default]
    Info,
    Urgent,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Info => "info",
            Severity::Urgent => "urgent",
        }
    }
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "info" => Some(Severity::Info),
            "urgent" => Some(Severity::Urgent),
            _ => None,
        }
    }
}

/// The bar as stored.
#[derive(Clone, Debug, Serialize)]
pub struct Alert {
    pub message: String,
    pub link_url: String,
    pub link_text: String,
    pub severity: Severity,
    pub starts_at: Option<DateTime<Utc>>,
    pub ends_at: Option<DateTime<Utc>>,
    pub updated_at: DateTime<Utc>,
}

impl Alert {
    /// Whether visitors see it at `now`.
    pub fn showing(&self, now: DateTime<Utc>) -> bool {
        self.starts_at.is_none_or(|s| s <= now) && self.ends_at.is_none_or(|e| e > now)
    }
}

/// What a caller sends to set the bar.
#[derive(Clone, Debug, Default, Deserialize)]
pub struct AlertInput {
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub link_url: String,
    #[serde(default)]
    pub link_text: String,
    #[serde(default)]
    pub severity: Severity,
    #[serde(default)]
    pub starts_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub ends_at: Option<DateTime<Utc>>,
}

/// What the theme draws.
#[derive(Clone, Debug)]
pub struct AlertView {
    pub urgent: bool,
    pub message: String,
    pub link_url: String,
    pub link_text: String,
    /// "Posted 9:40 a.m.", in the page's language; empty for a bar set on an earlier day
    /// without a start time.
    pub posted: String,
}

tokio::task_local! {
    /// Set while pages are drawn to be kept where nothing drops them at midnight: a snapshot
    /// import, whichever build runs it.
    pub static NO_MIDNIGHT: ();
}

/// When the bar was posted, as it says on a page drawn at `now`: its start time, or, without
/// one, when it was last saved, if that was today. `zone` is the site's clock. `named` makes it
/// name the day, whichever it is.
fn posted(
    a: &Alert,
    now: DateTime<Utc>,
    zone: &jiff::tz::TimeZone,
    named: bool,
    lang: &str,
) -> String {
    let at = crate::fmt::local(a.starts_at.unwrap_or(a.updated_at), zone);
    let today = at.date() == crate::fmt::local(now, zone).date();
    if a.starts_at.is_none() && !today {
        return String::new();
    }
    super::posted::words(at, named || !today, lang)
}

type Row = (
    String,
    String,
    String,
    String,
    Option<DateTime<Utc>>,
    Option<DateTime<Utc>>,
    DateTime<Utc>,
);

/// The site's bar, if one is set (showing or not).
pub async fn get(conn: &mut PgConnection, site: Uuid) -> Result<Option<Alert>> {
    let row: Option<Row> = timing::db(
        sqlx::query_as(
            "SELECT message, link_url, link_text, severity, starts_at, ends_at, updated_at
               FROM site_alert WHERE site_id = $1",
        )
        .bind(site)
        .fetch_optional(conn),
    )
    .await?;
    Ok(row.map(
        |(message, link_url, link_text, severity, starts_at, ends_at, updated_at)| Alert {
            message,
            link_url,
            link_text,
            severity: Severity::parse(&severity).unwrap_or_default(),
            starts_at,
            ends_at,
            updated_at,
        },
    ))
}

/// For a page being drawn: the bar if it shows now. Records [`KEY`] either way, so a page
/// drawn before the bar exists is dropped when it is set.
pub async fn for_page(
    conn: &mut PgConnection,
    site: Uuid,
    deps: &mut BTreeSet<String>,
) -> Result<Option<AlertView>> {
    deps.insert(KEY.to_owned());
    let now = Utc::now();
    let Some(a) = get(conn, site).await?.filter(|a| a.showing(now)) else {
        return Ok(None);
    };
    // The site's own row, not the running server's memory: a snapshot import draws pages too.
    let zone: String = timing::db(
        sqlx::query_scalar("SELECT time_zone FROM site WHERE id = $1")
            .bind(site)
            .fetch_one(conn),
    )
    .await?;
    let named = cfg!(not(feature = "manage")) || NO_MIDNIGHT.try_with(|()| ()).is_ok();
    let (w, _) = super::words::current();
    let posted = posted(&a, now, &crate::fmt::tz(&zone), named, w.lang);
    // A start time with its day named reads the same on every day.
    if !posted.is_empty() && !(named && a.starts_at.is_some()) {
        deps.insert(crate::listings::DAY_KEY.to_owned());
    }
    Ok(Some(AlertView {
        urgent: a.severity == Severity::Urgent,
        message: a.message,
        link_url: a.link_url,
        link_text: a.link_text,
        posted,
    }))
}

/// A link the bar may carry: an address on this site (`/winter-parking`) or a full `http(s)`
/// address.
fn link_ok(url: &str) -> bool {
    if url.chars().any(char::is_whitespace) || url.len() > 500 {
        return false;
    }
    if let Some(rest) = url.strip_prefix('/') {
        return !rest.starts_with('/');
    }
    url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host())
}

/// Checks an input; errors carry the input's field names. `now` is when it is checked.
pub fn check(input: &AlertInput, now: DateTime<Utc>) -> Result<AlertInput> {
    let mut errors = Vec::new();
    // One paragraph: line breaks become spaces.
    let message = input
        .message
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if message.is_empty() {
        errors.push(FieldError::new(
            "message",
            "required",
            "Write the notice visitors will see.",
        ));
    } else if message.chars().count() > MESSAGE_MAX {
        errors.push(FieldError::new(
            "message",
            "too_long",
            format!(
                "Keep the notice to {MESSAGE_MAX} characters or fewer; it has {}.",
                message.chars().count()
            ),
        ));
    }
    let link_url = input.link_url.trim().to_owned();
    let link_text = input
        .link_text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if !link_url.is_empty() {
        if !link_ok(&link_url) {
            errors.push(FieldError::new(
                "link_url",
                "invalid",
                "Use an address on this site, like /winter-parking, or a full address starting with https://.",
            ));
        }
        if link_text.is_empty() {
            errors.push(FieldError::new(
                "link_text",
                "required",
                "Say where the link goes, like \u{201c}Parking rules\u{201d}.",
            ));
        }
    } else if !link_text.is_empty() {
        errors.push(FieldError::new(
            "link_url",
            "required",
            "Add the address the link words go to, or clear the link words.",
        ));
    }
    if link_text.chars().count() > LINK_TEXT_MAX {
        errors.push(FieldError::new(
            "link_text",
            "too_long",
            format!("Keep the link words to {LINK_TEXT_MAX} characters or fewer."),
        ));
    }
    if let Some(end) = input.ends_at {
        if end <= now {
            errors.push(FieldError::new(
                "ends_at",
                "past",
                "That end time has passed. Choose a later one, or leave it empty.",
            ));
        } else if input.starts_at.is_some_and(|s| s >= end) {
            errors.push(FieldError::new("ends_at", "order", "End after it starts."));
        }
    }
    Problem::from_errors(errors)?;
    Ok(AlertInput {
        message,
        link_url,
        link_text: if input.link_url.trim().is_empty() {
            String::new()
        } else {
            link_text
        },
        ..input.clone()
    })
}

fn to_json(a: &Option<Alert>) -> serde_json::Value {
    a.as_ref()
        .map(|a| serde_json::to_value(a).unwrap_or_default())
        .unwrap_or(serde_json::Value::Null)
}

#[cfg(feature = "manage")]
/// Queues [`EDGE_JOB`] for each future start or end, so pages change on time.
async fn queue_edges(conn: &mut PgConnection, a: &AlertInput) -> Result<()> {
    let now = Utc::now();
    for at in [a.starts_at, a.ends_at].into_iter().flatten() {
        if at <= now {
            continue;
        }
        let delay = (at - now).to_std().unwrap_or_default();
        jobs::enqueue(
            &mut *conn,
            Job::new(EDGE_JOB, json!({"at": at}))
                .delay(delay)
                .dedupe(format!("{EDGE_JOB}:{}", at.timestamp())),
        )
        .await?;
    }
    Ok(())
}

#[cfg(feature = "manage")]
/// Sets (or replaces) the bar. Every stored page is dropped; they are drawn again with it.
pub async fn set(
    conn: &mut PgConnection,
    site: Uuid,
    actor: &Actor,
    input: &AlertInput,
) -> Result<(Alert, Purge)> {
    actor.require(PERMISSION)?;
    let a = check(input, Utc::now())?;
    let before = get(conn, site).await?;
    timing::db(
        sqlx::query(
            "INSERT INTO site_alert (site_id, message, link_url, link_text, severity, starts_at, ends_at, updated_by)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
             ON CONFLICT (site_id) DO UPDATE SET
                message = excluded.message, link_url = excluded.link_url,
                link_text = excluded.link_text, severity = excluded.severity,
                starts_at = excluded.starts_at, ends_at = excluded.ends_at,
                updated_by = excluded.updated_by, updated_at = now()",
        )
        .bind(site)
        .bind(&a.message)
        .bind(&a.link_url)
        .bind(&a.link_text)
        .bind(a.severity.as_str())
        .bind(a.starts_at)
        .bind(a.ends_at)
        .bind(actor.id)
        .execute(&mut *conn),
    )
    .await?;
    let after = get(conn, site)
        .await?
        .ok_or_else(|| Problem::not_found("Alert bar"))?;
    audit::record(
        conn,
        actor.id,
        if before.is_some() {
            "alert.update"
        } else {
            "alert.create"
        },
        "alert",
        site,
        Some(to_json(&before)).filter(|v| !v.is_null()),
        Some(to_json(&Some(after.clone()))),
    )
    .await?;
    queue_edges(conn, &a).await?;
    let purge = render::invalidate(conn, Some(site), &[KEY.to_owned()]).await?;
    Ok((after, purge))
}

#[cfg(feature = "manage")]
/// Takes the bar down. Every stored page is dropped.
pub async fn clear(conn: &mut PgConnection, site: Uuid, actor: &Actor) -> Result<Purge> {
    actor.require(PERMISSION)?;
    let before = get(conn, site).await?;
    if before.is_none() {
        return Ok(Purge::default());
    }
    timing::db(
        sqlx::query("DELETE FROM site_alert WHERE site_id = $1")
            .bind(site)
            .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        actor.id,
        "alert.delete",
        "alert",
        site,
        Some(to_json(&before)),
        None,
    )
    .await?;
    render::invalidate(conn, Some(site), &[KEY.to_owned()]).await
}

/// [`EDGE_JOB`]: the bar has just started or ended; drop every stored page. Returns how many.
pub async fn edge(db: &sqlx::PgPool) -> anyhow::Result<usize> {
    let mut c = db.acquire().await?;
    let purge = render::invalidate(&mut c, None, &[KEY.to_owned()]).await?;
    let n = purge.0.len();
    purge.send();
    Ok(n)
}

#[cfg(feature = "manage")]
pub fn handlers(h: jobs::Handlers) -> jobs::Handlers {
    h.on(EDGE_JOB, |db, _| {
        Box::pin(async move {
            edge(&db).await?;
            Ok(())
        })
    })
}

// ---------------------------------------------------------------------------------------------
// JSON API

#[cfg(feature = "manage")]
pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/api/v1/alert",
            ..API
        },
        axum::routing::get(api_get),
    )
    .add(
        Route {
            expect_status: 422,
            ..write(Method::Put, "/api/v1/alert", r#"{"message":""}"#)
        },
        put(api_set),
    )
    .add(
        Route {
            expect_status: 204,
            ..write(Method::Delete, "/api/v1/alert", "")
        },
        delete(api_clear),
    )
}

#[cfg(feature = "manage")]
async fn api_get(State(s): State<AppState>, a: Actor) -> std::result::Result<Response, Problem> {
    a.require(PERMISSION)?;
    let mut c = s.db.acquire().await?;
    let site = super::site_id(&mut c).await?;
    let alert = get(&mut c, site).await?;
    let showing = alert.as_ref().is_some_and(|x| x.showing(Utc::now()));
    Ok(Json(json!({"alert": alert, "showing": showing})).into_response())
}

#[cfg(feature = "manage")]
async fn api_set(
    State(s): State<AppState>,
    a: Actor,
    Json(input): Json<AlertInput>,
) -> std::result::Result<Response, Problem> {
    let mut tx = s.db.begin().await?;
    let site = super::site_id(&mut tx).await?;
    let (alert, purge) = set(&mut tx, site, &a, &input).await?;
    tx.commit().await?;
    purge.send();
    let showing = alert.showing(Utc::now());
    Ok(Json(json!({"alert": alert, "showing": showing})).into_response())
}

#[cfg(feature = "manage")]
async fn api_clear(State(s): State<AppState>, a: Actor) -> std::result::Result<Response, Problem> {
    let mut tx = s.db.begin().await?;
    let site = super::site_id(&mut tx).await?;
    let purge = clear(&mut tx, site, &a).await?;
    tx.commit().await?;
    purge.send();
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[cfg(feature = "manage")]
pub const OPS: &[Op] = &[
    Op {
        name: "alert.get",
        title: "Read the alert bar",
        description: "The site-wide notice at the top of every public page, if one is set, and whether visitors see it now.",
        path: "/api/v1/alert",
        permission: Some(PERMISSION),
        ..Op::GET
    },
    Op {
        name: "alert.set",
        title: "Set the alert bar",
        description: "Sets or replaces the site-wide notice shown at the top of every public page. It shows from starts_at to ends_at (either may be left out); every page changes at once and again when it starts and ends.",
        method: Method::Put,
        path: "/api/v1/alert",
        permission: Some(PERMISSION),
        input: || {
            obj(
                json!({
                    "message": string("The notice, one paragraph of plain text, at most 300 characters"),
                    "link_url": string("Optional: an address on this site (/winter-parking) or a full https:// address"),
                    "link_text": string("The link's words; needed with link_url, e.g. Parking rules"),
                    "severity": one_of("info, or urgent for an emergency", &["info", "urgent"]),
                    "starts_at": string("Optional: when it starts showing, RFC 3339; left out means now"),
                    "ends_at": string("Optional: when it stops showing, RFC 3339; left out means until taken down"),
                }),
                &["message"],
            )
        },
        ..Op::write(Effect::Publish, "change")
    },
    Op {
        name: "alert.clear",
        title: "Take down the alert bar",
        description: "Removes the site-wide notice from every public page.",
        method: Method::Delete,
        path: "/api/v1/alert",
        permission: Some(PERMISSION),
        ..Op::write(Effect::Publish, "delete")
    },
];

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }

    #[test]
    fn shows_between_start_and_end() {
        let a = Alert {
            message: "m".into(),
            link_url: String::new(),
            link_text: String::new(),
            severity: Severity::Info,
            starts_at: Some(at("2026-12-09T08:00:00Z")),
            ends_at: Some(at("2026-12-09T18:00:00Z")),
            updated_at: Utc::now(),
        };
        assert!(!a.showing(at("2026-12-09T07:59:59Z")));
        assert!(a.showing(at("2026-12-09T08:00:00Z")));
        assert!(!a.showing(at("2026-12-09T18:00:00Z")));
        let open = Alert {
            starts_at: None,
            ends_at: None,
            ..a
        };
        assert!(open.showing(at("2030-01-01T00:00:00Z")));
    }

    #[test]
    fn it_says_when_it_was_posted() {
        let zone = crate::fmt::tz("America/New_York");
        let bar = |starts: Option<&str>, saved: &str| Alert {
            message: "m".into(),
            link_url: String::new(),
            link_text: String::new(),
            severity: Severity::Urgent,
            starts_at: starts.map(at),
            ends_at: None,
            updated_at: at(saved),
        };
        let say = |a: &Alert, now: &str, named: bool| {
            posted(a, at(now), &zone, named, "en").replace('\u{a0}', " ")
        };
        // Set without a start time: only while it is the same day on the site's clock, which
        // here runs five hours behind.
        let a = bar(None, "2027-01-04T14:40:00Z");
        assert_eq!(say(&a, "2027-01-04T15:00:00Z", false), "Posted 9:40 a.m.");
        assert_eq!(say(&a, "2027-01-05T04:59:00Z", false), "Posted 9:40 a.m.");
        assert_eq!(say(&a, "2027-01-05T05:00:00Z", false), "");
        // With one, on any day; the day is named once it is another.
        let a = bar(Some("2027-01-04T14:40:00Z"), "2027-01-02T09:00:00Z");
        assert_eq!(say(&a, "2027-01-05T04:59:00Z", false), "Posted 9:40 a.m.");
        assert_eq!(
            say(&a, "2027-01-05T05:00:00Z", false),
            "Posted January 4, 9:40 a.m."
        );
        // Where nothing draws the page again at midnight, always.
        assert_eq!(
            say(&a, "2027-01-04T15:00:00Z", true),
            "Posted January 4, 9:40 a.m."
        );
    }

    #[test]
    fn checks_words_links_and_times() {
        let now = at("2026-12-09T12:00:00Z");
        let ok = check(
            &AlertInput {
                message: "  Snow   emergency:\nno parking ".into(),
                link_url: "/winter-parking".into(),
                link_text: "Parking rules".into(),
                ..Default::default()
            },
            now,
        )
        .unwrap();
        assert_eq!(ok.message, "Snow emergency: no parking");
        let paths = |i: AlertInput| -> Vec<String> {
            check(&i, now)
                .unwrap_err()
                .errors
                .iter()
                .map(|e| e.path.clone())
                .collect()
        };
        assert_eq!(paths(AlertInput::default()), ["message"]);
        assert_eq!(
            paths(AlertInput {
                message: "m".into(),
                link_url: "javascript:alert(1)".into(),
                ..Default::default()
            }),
            ["link_url", "link_text"]
        );
        assert_eq!(
            paths(AlertInput {
                message: "m".into(),
                link_url: "//evil.example".into(),
                link_text: "x".into(),
                ..Default::default()
            }),
            ["link_url"]
        );
        assert_eq!(
            paths(AlertInput {
                message: "m".into(),
                ends_at: Some(at("2026-12-09T11:00:00Z")),
                ..Default::default()
            }),
            ["ends_at"]
        );
        assert_eq!(
            paths(AlertInput {
                message: "m".into(),
                starts_at: Some(at("2026-12-10T11:00:00Z")),
                ends_at: Some(at("2026-12-10T10:00:00Z")),
                ..Default::default()
            }),
            ["ends_at"]
        );
        assert!(link_ok("https://weather.gov/alerts"));
        assert!(!link_ok("ftp://x.example/a"));
    }
}
