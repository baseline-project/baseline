//! Structure › Alert bar: the site-wide notice at the top of every public page
//! (`crate::theme::alert`). Needs `content.publish`. One form; times on the site's clock.

use super::{html, see_other};
use crate::AppState;
use crate::admin::content::{Editor, fmt};
use crate::admin::structure::{Form, PageResult};
use crate::auth::permissions::CONTENT_PUBLISH;
use crate::content::Problem;
use crate::manifest::{Auth, Body, Route, Routes};
use crate::theme::alert::{self as svc, AlertInput, Severity};
use askama::Template;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use baseline_ui::{Choice, Crumb, FormErrors, Shell};
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};

pub const HREF: &str = "/admin/structure/alert-bar";
const T: &[&str] = &["crates/baseline/templates/admin/sitebuild/alert.html"];

pub fn routes(r: Routes) -> Routes {
    const POST: Route = Route {
        auth: Auth::Editor,
        body: Some(Body {
            content_type: "application/x-www-form-urlencoded",
            data: "message=",
        }),
        load_test: false, // changes every public page
        expect_status: 422,
        templates: T,
        ..Route::POST
    };
    r.add(
        Route {
            path: HREF,
            auth: Auth::Editor,
            templates: T,
            ..Route::GET
        },
        get(page),
    )
    .add(Route { path: HREF, ..POST }, post(save))
    .add(
        Route {
            path: "/admin/structure/alert-bar/clear",
            body: Some(Body {
                content_type: "application/x-www-form-urlencoded",
                data: "",
            }),
            expect_status: 303,
            ..POST
        },
        post(clear),
    )
}

#[derive(Template)]
#[template(path = "admin/sitebuild/alert.html")]
struct AlertPage {
    shell: Shell,
    /// "Showing on every page now." and the like; empty when none is set.
    state_words: String,
    /// The status mark: passed (showing), scheduled, draft (ended or none).
    state_kind: &'static str,
    is_set: bool,
    message: String,
    urgent: bool,
    link_url: String,
    link_text: String,
    starts_on: String,
    starts_times: Vec<Choice>,
    ends_on: String,
    ends_times: Vec<Choice>,
    /// "Times are Toronto time (America/Toronto), the site's time zone."
    zone_line: String,
    notice: String,
    errors: FormErrors,
}

impl AlertPage {
    fn err(&self, id: &str) -> String {
        self.errors.get(id).to_owned()
    }
}

/// Half-hours as choices, `current` (`HH:MM`) chosen.
fn times(current: &str) -> Vec<Choice> {
    (0..48)
        .map(|h| {
            let t = NaiveTime::from_hms_opt(h / 2, (h % 2) * 30, 0).unwrap_or_default();
            let v = t.format("%H:%M").to_string();
            let (pm, h12) = {
                use chrono::Timelike;
                t.hour12()
            };
            let label = format!(
                "{h12}:{:02} {}",
                chrono::Timelike::minute(&t),
                if pm { "pm" } else { "am" }
            );
            Choice::new(&v, &label, "", v == current)
        })
        .collect()
}

#[derive(Default, Clone)]
struct Typed {
    message: String,
    urgent: bool,
    link_url: String,
    link_text: String,
    starts_on: String,
    starts_at: String,
    ends_on: String,
    ends_at: String,
}

fn typed_of(a: &svc::Alert, zone: &jiff::tz::TimeZone) -> Typed {
    let split = |t: Option<DateTime<Utc>>| {
        t.map(|t| {
            let l = fmt::local(t, zone);
            (
                l.format("%Y-%m-%d").to_string(),
                l.format("%H:%M").to_string(),
            )
        })
        .unwrap_or_default()
    };
    let (starts_on, starts_at) = split(a.starts_at);
    let (ends_on, ends_at) = split(a.ends_at);
    Typed {
        message: a.message.clone(),
        urgent: a.severity == Severity::Urgent,
        link_url: a.link_url.clone(),
        link_text: a.link_text.clone(),
        starts_on,
        starts_at,
        ends_on,
        ends_at,
    }
}

async fn draw(
    s: &AppState,
    me: &Editor,
    typed: Option<Typed>,
    notice: String,
    errors: FormErrors,
    status: StatusCode,
) -> PageResult {
    let mut c = s.db.acquire().await?;
    let (shell, site) = crate::admin::structure::shell(
        &mut c,
        &me.name,
        "Alert bar",
        vec![Crumb::here("Alert bar")],
    )
    .await?;
    let current = svc::get(&mut c, site).await?;
    let zone_name = fmt::site_zone_name();
    let zone = fmt::tz(&zone_name);
    let now = Utc::now();
    let (state_words, state_kind) = match &current {
        None => ("No alert bar. Visitors see none.".to_owned(), "draft"),
        Some(a) if a.showing(now) => (
            match a.ends_at {
                Some(e) => format!(
                    "Showing on every page until {}, {}.",
                    fmt::day(e, now),
                    fmt::clock(e)
                ),
                None => "Showing on every page until you take it down.".to_owned(),
            },
            "published",
        ),
        Some(a) => match a.starts_at {
            Some(st) if st > now => (
                format!("Starts showing {}, {}.", fmt::day(st, now), fmt::clock(st)),
                "scheduled",
            ),
            _ => ("Ended. Visitors no longer see it.".to_owned(), "archived"),
        },
    };
    let t = typed.unwrap_or_else(|| {
        current
            .as_ref()
            .map(|a| typed_of(a, &zone))
            .unwrap_or_default()
    });
    let page = AlertPage {
        shell,
        state_words,
        state_kind,
        is_set: current.is_some(),
        message: t.message,
        urgent: t.urgent,
        link_url: t.link_url,
        link_text: t.link_text,
        starts_times: times(if t.starts_at.is_empty() {
            "08:00"
        } else {
            &t.starts_at
        }),
        starts_on: t.starts_on,
        ends_times: times(if t.ends_at.is_empty() {
            "17:00"
        } else {
            &t.ends_at
        }),
        ends_on: t.ends_on,
        zone_line: format!(
            "Times are {}, the site's time zone.",
            fmt::tz_words(&zone_name)
        ),
        notice,
        errors,
    };
    html(status, crate::timing::render(&page))
}

async fn page(State(s): State<AppState>, me: Editor, RawQuery(q): RawQuery) -> Response {
    if let Err(e) = me.need(CONTENT_PUBLISH) {
        return e.into_response();
    }
    let notice = match q.as_deref() {
        Some(q) if q.contains("done=saved") => "Saved. Every page shows the change now.",
        Some(q) if q.contains("done=cleared") => "Taken down. No page shows it now.",
        _ => "",
    }
    .to_owned();
    draw(&s, &me, None, notice, FormErrors::new(), StatusCode::OK)
        .await
        .into_response()
}

/// A typed day and time on the site's clock as an instant; `Err` when the day cannot be read.
fn instant(day: &str, time: &str, zone: &jiff::tz::TimeZone) -> Result<Option<DateTime<Utc>>, ()> {
    if day.trim().is_empty() {
        return Ok(None);
    }
    let d = NaiveDate::parse_from_str(day.trim(), "%Y-%m-%d").map_err(|_| ())?;
    let t = NaiveTime::parse_from_str(time, "%H:%M").unwrap_or_default();
    fmt::from_local(d.and_time(t), zone).map(Some).ok_or(())
}

async fn save(
    State(s): State<AppState>,
    me: Editor,
    headers: axum::http::HeaderMap,
    f: Form,
) -> Response {
    if let Err(r) = crate::admin::gate::same_origin(&headers, &s) {
        return r;
    }
    if let Err(e) = me.need(CONTENT_PUBLISH) {
        return e.into_response();
    }
    let zone = fmt::tz(&fmt::site_zone_name());
    let typed = Typed {
        message: f.get("message").to_owned(),
        urgent: f.get("severity") == "urgent",
        link_url: f.get("link_url").to_owned(),
        link_text: f.get("link_text").to_owned(),
        starts_on: f.get("starts_on").to_owned(),
        starts_at: f.get("starts_at").to_owned(),
        ends_on: f.get("ends_on").to_owned(),
        ends_at: f.get("ends_at").to_owned(),
    };
    let mut errors = FormErrors::new();
    let starts = instant(&typed.starts_on, &typed.starts_at, &zone).unwrap_or_else(|_| {
        errors.add(
            "starts_on",
            "Starts: enter the day as year-month-day, like 2026-12-09.",
        );
        None
    });
    let ends = instant(&typed.ends_on, &typed.ends_at, &zone).unwrap_or_else(|_| {
        errors.add(
            "ends_on",
            "Ends: enter the day as year-month-day, like 2026-12-09.",
        );
        None
    });
    let input = AlertInput {
        message: typed.message.clone(),
        link_url: typed.link_url.clone(),
        link_text: typed.link_text.clone(),
        severity: if typed.urgent {
            Severity::Urgent
        } else {
            Severity::Info
        },
        starts_at: starts,
        ends_at: ends,
    };
    if !errors.any() {
        let r: Result<_, Problem> = async {
            let mut tx = s.db.begin().await?;
            let site = crate::theme::site_id(&mut tx).await?;
            let (_, purge) = svc::set(&mut tx, site, &me.actor, &input).await?;
            tx.commit().await?;
            purge.send();
            Ok(())
        }
        .await;
        match r {
            Ok(()) => return see_other(&format!("{HREF}?done=saved")),
            Err(p) if p.status == StatusCode::UNPROCESSABLE_ENTITY => {
                for e in &p.errors {
                    let (id, label) = match e.path.as_str() {
                        "message" => ("message", "Notice"),
                        "link_url" => ("link_url", "Link address"),
                        "link_text" => ("link_text", "Link words"),
                        "ends_at" => ("ends_on", "Ends"),
                        _ => ("starts_on", "Starts"),
                    };
                    errors.add(id, format!("{label}: {}", e.message));
                }
            }
            Err(p) => return crate::admin::structure::PageError(p).into_response(),
        }
    }
    errors.title = "The alert bar was not saved. Fix these:".into();
    draw(
        &s,
        &me,
        Some(typed),
        String::new(),
        errors,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await
    .into_response()
}

async fn clear(State(s): State<AppState>, me: Editor, headers: axum::http::HeaderMap) -> Response {
    if let Err(r) = crate::admin::gate::same_origin(&headers, &s) {
        return r;
    }
    if let Err(e) = me.need(CONTENT_PUBLISH) {
        return e.into_response();
    }
    let r: Result<_, Problem> = async {
        let mut tx = s.db.begin().await?;
        let site = crate::theme::site_id(&mut tx).await?;
        let purge = svc::clear(&mut tx, site, &me.actor).await?;
        tx.commit().await?;
        purge.send();
        Ok(())
    }
    .await;
    match r {
        Ok(()) => see_other(&format!("{HREF}?done=cleared")),
        Err(p) => crate::admin::structure::PageError(p).into_response(),
    }
}
