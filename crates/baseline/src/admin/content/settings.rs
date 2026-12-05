//! C10 page settings: the address (and the old addresses that redirect here), publishing and
//! scheduling, and the description used in search results.
//!
//! Not built yet, because nothing stores them: "Unpublish on", "Title for search", the sharing
//! image (needs Media) and "Show in menu" (needs Menus, S09).

use super::form::Posted;
use super::{AdminResult, Editor, fmt, page_with, see_other, site};
use crate::AppState;
use crate::content::items::{self, ItemView, SaveInput, TransitionInput};
use crate::content::workflow::Action;
use crate::content::{Problem, redirects, types};
use askama::Template;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::Response;
use baseline_ui::Choice;
use chrono::{DateTime, NaiveDate, NaiveTime, Utc};
use serde_json::{Map, Value};
use uuid::Uuid;

pub struct OldAddress {
    pub path: String,
    pub since: String,
    pub remove: String,
}

#[derive(Template)]
#[template(path = "admin/content/settings.html")]
struct SettingsPage {
    item_title: String,
    edit_href: String,
    action: String,
    base: String,
    host: String,
    status: &'static str,
    status_label: &'static str,
    path: String,
    path_error: String,
    old: Vec<OldAddress>,
    actions: Vec<Choice>,
    status_error: String,
    publish_on: String,
    times: Vec<Choice>,
    schedule_error: String,
    scheduled_note: String,
    has_summary: bool,
    summary: String,
    summary_help: String,
    summary_error: String,
    notice: String,
    errors: baseline_ui::FormErrors,
}

fn action_label(a: Action) -> Option<&'static str> {
    Some(match a {
        Action::Submit => "In review: send for review",
        Action::Return => "Draft: return to the author",
        Action::Publish => "Published: publish now",
        Action::Unpublish => "Draft: unpublish",
        Action::Archive => "Archived: take off the site",
        Action::Unarchive => "Draft: unarchive",
        Action::Unschedule => "Draft: cancel the schedule",
        Action::Schedule => return None,
    })
}

fn parse_action(s: &str) -> Option<Action> {
    serde_json::from_value(Value::String(s.into())).ok()
}

#[derive(Default)]
struct Posting {
    path: Option<String>,
    action: String,
    date: String,
    time: String,
    summary: Option<String>,
    errors: Vec<(&'static str, String)>,
    form_error: String,
}

async fn draw(
    s: &AppState,
    me: &Editor,
    item: &ItemView,
    posted: Option<Posting>,
    notice: String,
    status: StatusCode,
) -> AdminResult<Response> {
    let site = site(&s.db).await?;
    let old_q = redirects::ListQuery {
        after: None,
        to: Some(item.path.clone()),
        limit: Some(50),
    };
    let (old, ct) = tokio::try_join!(redirects::list(&s.db, &me.actor, &old_q), async {
        let mut c = s.db.acquire().await.map_err(Problem::from)?;
        types::content_type(&mut c, &item.type_name).await
    })?;
    let now = Utc::now();
    let p = posted.unwrap_or_default();
    let err = |k: &str| {
        p.errors
            .iter()
            .find(|(kk, _)| *kk == k)
            .map_or(String::new(), |(_, v)| v.clone())
    };
    let summary_def = ct
        .as_ref()
        .and_then(|c| c.fields.iter().find(|f| f.name == "summary"));
    let summary = p.summary.clone().unwrap_or_else(|| {
        let v: Map<String, Value> =
            serde_json::from_value(item.latest_revision.values.clone()).unwrap_or_default();
        let raw = v.get("summary").and_then(Value::as_str).unwrap_or("");
        crate::content::html::check(raw)
            .map(|c| c.text.trim().to_string())
            .unwrap_or_else(|_| raw.to_string())
    });
    let max = summary_def
        .and_then(|f| match f.kind {
            crate::content::schema::FieldKind::FormattedText { max_length } => max_length,
            _ => None,
        })
        .unwrap_or(160);
    let mut actions = vec![Choice::new(
        "",
        &format!("{}: keep as it is", fmt::status_label(&item.status)),
        "",
        p.action.is_empty(),
    )];
    actions.extend(item.allowed_actions.iter().filter_map(|a| {
        action_label(*a).map(|l| Choice::new(a.as_str(), l, "", p.action == a.as_str()))
    }));
    // Dates are typed and shown in the site's time zone.
    let zone = fmt::tz(&site.time_zone);
    let zone_words = fmt::tz_words(&site.time_zone);
    let (sched_date, sched_time) = item
        .scheduled
        .as_ref()
        .map(|sc| {
            let at = fmt::local(sc.publish_at, &zone);
            (
                at.format("%Y-%m-%d").to_string(),
                at.format("%H:%M").to_string(),
            )
        })
        .unwrap_or_default();
    let date = if p.date.is_empty() {
        sched_date
    } else {
        p.date.clone()
    };
    let time = if p.time.is_empty() {
        if sched_time.is_empty() {
            "08:00".to_string()
        } else {
            sched_time
        }
    } else {
        p.time.clone()
    };
    let times = (0..48)
        .map(|h| {
            let t = NaiveTime::from_hms_opt(h / 2, (h % 2) * 30, 0).unwrap();
            let v = t.format("%H:%M").to_string();
            let label = t.format("%-I:%M %p").to_string();
            Choice::new(&v, &label, "", v == time)
        })
        .collect();
    let page = SettingsPage {
        item_title: item.title.clone(),
        edit_href: format!("/admin/content/{}", item.id),
        action: format!("/admin/content/{}/settings", item.id),
        base: item.latest_revision.id.to_string(),
        host: site.host.clone(),
        status: fmt::status_kind(&item.status),
        status_label: fmt::status_label(&item.status),
        path: p.path.clone().unwrap_or_else(|| item.path.clone()),
        path_error: err("path"),
        old: old
            .items
            .iter()
            .map(|r| OldAddress {
                path: r.from_path.clone(),
                since: format!("Sends visitors here since {}", fmt::day(r.created_at, now)),
                remove: format!("/admin/content/{}/redirects/{}/remove", item.id, r.id),
            })
            .collect(),
        actions,
        status_error: err("status"),
        publish_on: date,
        times,
        schedule_error: err("publish_at"),
        scheduled_note: item.scheduled.as_ref().map_or(
            format!(
                "Leave empty to publish by hand. Times are {zone_words}, the site's time zone."
            ),
            |sc| {
                let at = fmt::local(sc.publish_at, &zone).and_utc();
                format!(
                    "Scheduled for {}, {} {zone_words}. Clear the date and save to cancel.",
                    fmt::day(at, now),
                    fmt::clock(at)
                )
            },
        ),
        has_summary: summary_def.is_some(),
        summary_help: format!(
            "Shown in search results and on listing pages. {} of {max} characters.",
            summary.chars().count()
        ),
        summary,
        summary_error: err("summary"),
        notice,
        errors: {
            let mut e = baseline_ui::FormErrors::new();
            if !p.form_error.is_empty() {
                for (key, label, id) in [
                    ("path", "Address", "st-path"),
                    ("status", "Status", "st-status"),
                    ("publish_at", "Publish on", "st-date"),
                    ("summary", "Summary", "st-summary"),
                ] {
                    let m = err(key);
                    if !m.is_empty() {
                        e.add(id, format!("{label}: {m}"));
                    }
                }
                if !e.any() {
                    e.add("", p.form_error.clone());
                }
            }
            baseline_ui::FormErrors {
                title: if e.any() {
                    "Some settings were not saved. Fix these:".into()
                } else {
                    String::new()
                },
                ..e
            }
        },
    };
    page_with(status, &page)
}

pub async fn page(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
    RawQuery(q): RawQuery,
) -> AdminResult<Response> {
    me.need(crate::auth::permissions::CONTENT_VIEW)?;
    let mut c = s.db.acquire().await?;
    let item = items::get(&mut c, &me.actor, id).await?;
    drop(c);
    let notice = if q.as_deref().is_some_and(|q| q.contains("done=")) {
        "Settings saved.".to_string()
    } else {
        String::new()
    };
    draw(&s, &me, &item, None, notice, StatusCode::OK).await
}

fn first_error(p: &Problem) -> String {
    if p.status == StatusCode::FORBIDDEN {
        return format!("{}. {}", p.title, p.detail.clone().unwrap_or_default());
    }
    p.errors
        .first()
        .map(|e| e.message.clone())
        .or_else(|| p.detail.clone())
        .unwrap_or_else(|| p.title.clone())
}

pub async fn save(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
    body: String,
) -> AdminResult<Response> {
    me.need(crate::auth::permissions::CONTENT_EDIT)?;
    let f = Posted::parse(&body);
    let mut c = s.db.acquire().await?;
    let mut item = items::get(&mut c, &me.actor, id).await?;
    drop(c);
    let mut p = Posting {
        // Typed in a wrapping box: line breaks and spaces are never part of an address.
        path: Some(f.str("path").split_whitespace().collect()),
        action: f.str("status").to_string(),
        date: f.str("publish_on").trim().to_string(),
        time: f.str("publish_time").to_string(),
        summary: f.get("summary").map(|v| v.trim().to_string()),
        ..Default::default()
    };

    // 1. The address.
    let new_path = p.path.clone().unwrap_or_default();
    if !new_path.is_empty() && new_path != item.path {
        match items::set_path(&s.db, &me.actor, id, &new_path).await {
            Ok((v, purge)) => {
                purge.send();
                item = v;
            }
            Err(e) => p.errors.push(("path", first_error(&e))),
        }
    }

    // 2. The description, as the item's summary (a new revision).
    if let Some(summary) = &p.summary {
        let mut values: Map<String, Value> =
            serde_json::from_value(item.latest_revision.values.clone())?;
        let old = values.get("summary").and_then(Value::as_str).unwrap_or("");
        let old_text = crate::content::html::check(old)
            .map(|c| c.text.trim().to_string())
            .unwrap_or_default();
        if *summary != old_text {
            if summary.is_empty() {
                values.remove("summary");
            } else {
                values.insert(
                    "summary".into(),
                    Value::String(format!("<p>{}</p>", crate::content::html::escape(summary))),
                );
            }
            let sections = serde_json::from_value(item.latest_revision.sections.clone())?;
            let sections: Vec<crate::content::validate::Section> = sections;
            match items::save_draft(
                &s.db,
                &me.actor,
                id,
                SaveInput {
                    values,
                    sections: sections
                        .into_iter()
                        .map(|x| crate::content::validate::SectionInput {
                            id: Some(x.id),
                            section_type: x.section_type,
                            values: x.values,
                        })
                        .collect(),
                    message: "Changed the description".into(),
                    base_revision_id: Uuid::parse_str(f.str("base")).ok(),
                },
            )
            .await
            {
                Ok(v) => item = v,
                Err(e) => p.errors.push(("summary", first_error(&e))),
            }
        }
    }

    // 3. Publishing: a date schedules; otherwise the chosen status change.
    let zone = fmt::tz(&site(&s.db).await?.time_zone);
    let scheduled_at = item.scheduled.as_ref().map(|sc| {
        fmt::local(sc.publish_at, &zone)
            .format("%Y-%m-%d %H:%M")
            .to_string()
    });
    let wanted = (!p.date.is_empty()).then(|| format!("{} {}", p.date, p.time));
    let mut transition: Option<(Action, Option<DateTime<Utc>>)> = None;
    if wanted != scheduled_at {
        match &wanted {
            Some(_) => {
                let at = NaiveDate::parse_from_str(&p.date, "%Y-%m-%d")
                    .ok()
                    .and_then(|d| {
                        NaiveTime::parse_from_str(&p.time, "%H:%M")
                            .ok()
                            .and_then(|t| fmt::from_local(d.and_time(t), &zone))
                    });
                match at {
                    Some(at) => transition = Some((Action::Schedule, Some(at))),
                    None => p
                        .errors
                        .push(("publish_at", "Enter the date as year-month-day.".into())),
                }
            }
            None => transition = Some((Action::Unschedule, None)),
        }
    }
    if transition.is_none()
        && let Some(a) = parse_action(&p.action)
    {
        transition = Some((a, None));
    }
    if let Some((action, publish_at)) = transition {
        match items::transition(
            &s.db,
            &me.actor,
            id,
            TransitionInput {
                action,
                publish_at,
                message: String::new(),
            },
        )
        .await
        {
            Ok((v, purge)) => {
                purge.send();
                item = v;
            }
            Err(e) => {
                let key = if publish_at.is_some() || e.errors.iter().any(|x| x.path == "publish_at")
                {
                    "publish_at"
                } else {
                    "status"
                };
                let mut msg = first_error(&e);
                if e.status == StatusCode::UNPROCESSABLE_ENTITY && key == "status" {
                    msg = format!("{msg} Fill in the required fields in the editor first.");
                }
                p.errors.push((key, msg));
            }
        }
    }

    if p.errors.is_empty() {
        return Ok(see_other(&format!("/admin/content/{id}/settings?done=1")));
    }
    p.form_error = "Some settings were not saved. They are marked below.".into();
    p.action.clear();
    draw(
        &s,
        &me,
        &item,
        Some(p),
        String::new(),
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await
}

pub async fn remove_redirect(
    State(s): State<AppState>,
    me: Editor,
    Path((id, rid)): Path<(Uuid, Uuid)>,
) -> AdminResult<Response> {
    me.need(crate::auth::permissions::CONTENT_EDIT)?;
    redirects::delete(&s.db, &me.actor, rid).await?;
    Ok(see_other(&format!("/admin/content/{id}/settings?done=1")))
}
