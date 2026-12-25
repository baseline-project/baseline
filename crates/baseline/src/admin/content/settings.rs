//! C10 page settings: the address (and the old addresses that redirect here), publishing and
//! scheduling with "Unpublish on", and search and sharing: the title for search, the
//! description and the sharing image (chosen with the media picker, M06). The page's own
//! settings go through `content::page`, as the API's do.
//!
//! On a live or scheduled page the address, the title for search and the sharing image need
//! `content.publish` (visitors see them at once; `content::items::ItemRow::publisher_only`).
//! Without it they are shown read-only with a line saying why, and are not part of the form;
//! the service refuses them anyway, and that refusal is drawn beside the field.
//!
//! The Menu panel ("Show in menu") puts a link to the page in a menu (S10's menus), under a
//! top-level link or at the top, with the words visitors read; unticking takes it out. It goes
//! through `menus::place_page`, as `PUT /api/v1/content/{id}/menu-link` does, and needs
//! `structure.change`; without it the panel only says where the page is. A draft page's link
//! waits: pages showing the menu are rebuilt when the page goes live (`menus::item_changed`).
//!
//! Removing one of the addresses that redirect here needs `structure.change` too, as on the
//! Structure screen (`content::redirects`); without it they are listed with no Remove.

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

/// A parent choice, grouped by menu.
pub struct ParentGroup {
    pub label: String,
    pub choices: Vec<Choice>,
}

pub struct OldAddress {
    pub path: String,
    pub since: String,
    /// Where Remove posts; the button is drawn only with `old_can`.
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
    /// They may remove redirects (`structure.change`).
    old_can: bool,
    actions: Vec<Choice>,
    /// What taking the live page off the site does to the newer version over it; empty when
    /// there is none, or they may not.
    status_help: String,
    status_error: String,
    publish_on: String,
    times: Vec<Choice>,
    schedule_error: String,
    scheduled_note: String,
    unpublish_on: String,
    unpublish_times: Vec<Choice>,
    unpublish_error: String,
    search_title: String,
    search_title_help: String,
    search_title_error: String,
    /// The chosen sharing image's id ("" for the site's default), its thumbnail and name.
    share_image: String,
    share_thumb: String,
    share_name: String,
    share_note: String,
    share_error: String,
    pick_href: String,
    has_summary: bool,
    summary: String,
    summary_help: String,
    summary_error: String,
    notice: String,
    errors: baseline_ui::FormErrors,
    /// Why the address, title for search and sharing image cannot be changed here ("Only
    /// people who can publish …"); empty when this person may change them.
    live_lock: &'static str,
    /// The Menu panel: there are menus, and whether this person may change them.
    has_menus: bool,
    menu_can: bool,
    menu_on: bool,
    menu_help: String,
    menu_choices: Vec<Choice>,
    /// Only one menu: no menu picker, its name goes in a hidden field.
    menu_single: String,
    parents: Vec<ParentGroup>,
    menu_label: String,
    menu_error: String,
    /// Without `structure.change`: where the page is, in words.
    menu_words: String,
    /// "Also in the Footer menu: change it on Structure › Menus."
    menu_other: String,
    /// With a refusal about links under this one: the menu to move them on (S10).
    menu_fix_href: String,
    menu_fix_label: String,
}

/// Half-hours on the site's clock ("8:00 am"), after "No time", which stands until a day is
/// chosen so an empty day never looks set.
pub(crate) fn time_choices(current: &str) -> Vec<Choice> {
    let mut out = vec![Choice::new("", "No time", "", current.is_empty())];
    out.extend((0..48).map(|h| {
        let t = NaiveTime::from_hms_opt(h / 2, (h % 2) * 30, 0).unwrap_or_default();
        let v = t.format("%H:%M").to_string();
        let label = t.format("%-I:%M %p").to_string().to_lowercase();
        Choice::new(&v, &label, "", v == current)
    }));
    out
}

const NEED_TIME: &str = "Choose a time as well as the day.";

/// `status` is the item's own. Unpublishing a page with a newer version over it leaves that
/// one in its state, so it is named by what it does.
fn action_label(a: Action, status: &str) -> Option<String> {
    Some(
        match a {
            Action::Unpublish if status != "published" => {
                return Some("Take it off the site".into());
            }
            Action::Submit => "In review: send for review",
            Action::Return => "Draft: return to the author",
            Action::Publish => "Published: publish now",
            Action::Unpublish => "Draft: unpublish",
            Action::Archive => "Archived: take off the site",
            Action::Unarchive => "Draft: unarchive",
            Action::Unschedule => "Draft: cancel the schedule",
            Action::Schedule => return None,
        }
        .to_owned(),
    )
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
    unpublish_date: String,
    unpublish_time: String,
    search_title: Option<String>,
    /// The sharing image as posted (an id, or "" for the site's default); `None`: not posted.
    share_image: Option<String>,
    summary: Option<String>,
    /// "Show in menu" as posted: ticked, the menu, the parent link and the words.
    menu: Option<(bool, String, String, String)>,
    errors: Vec<(&'static str, String)>,
    form_error: String,
}

/// "Main menu" → "the Main menu menu" reads badly: "Adds a link to the Main menu."
fn menu_words(label: &str) -> String {
    let l = label.trim();
    let l = l.strip_suffix(" menu").unwrap_or(l);
    format!("the {l} menu")
}

/// Why this person cannot change the page's address, title for search or sharing image:
/// empty when they can (the page is not live or scheduled, or they may publish).
fn live_lock(me: &Editor, item: &ItemView) -> &'static str {
    use crate::content::items::Live;
    if me.can(crate::permissions::CONTENT_PUBLISH) {
        return "";
    }
    match item.live() {
        Some(Live::Published) => "Only people who can publish can change this on a live page.",
        Some(Live::Scheduled) => {
            "Only people who can publish can change this on a page that is scheduled to go live."
        }
        None => "",
    }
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
        &format!(
            "{}: keep as it is",
            fmt::live_label(
                &item.status,
                item.published_revision.is_some(),
                item.scheduled.as_ref().map(|sc| sc.publish_at),
                now,
            )
            .unwrap_or_else(|| fmt::status_label(&item.status).to_owned())
        ),
        "",
        p.action.is_empty(),
    )];
    let offered: Vec<Action> = item
        .allowed_actions
        .iter()
        .copied()
        .filter(|a| me.can(crate::content::actor::action_permission(*a)))
        .collect();
    actions.extend(offered.iter().filter_map(|a| {
        action_label(*a, &item.status)
            .map(|l| Choice::new(a.as_str(), &l, "", p.action == a.as_str()))
    }));
    let status_help = if offered.contains(&Action::Unpublish) && item.status != "published" {
        format!(
            "Visitors see the published version. Taking it off the site keeps {}.",
            if item.scheduled.is_some() {
                "the scheduled update"
            } else {
                "your draft"
            }
        )
    } else {
        String::new()
    };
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
        sched_time
    } else {
        p.time.clone()
    };
    let times = time_choices(&time);
    let (un_date, un_time) = item
        .unpublish_at
        .map(|at| {
            let l = fmt::local(at, &zone);
            (
                l.format("%Y-%m-%d").to_string(),
                l.format("%H:%M").to_string(),
            )
        })
        .unwrap_or_default();
    let un_date = if p.unpublish_date.is_empty() && p.errors.is_empty() {
        un_date
    } else {
        p.unpublish_date.clone()
    };
    let un_time = if !p.unpublish_time.is_empty() {
        p.unpublish_time.clone()
    } else {
        un_time
    };
    let unpublish_times = time_choices(&un_time);
    // A live page's own settings, for someone who may not publish: what is stored, whatever
    // was posted or picked.
    let live_lock = live_lock(me, item);
    let locked = !live_lock.is_empty();
    let search_title = p
        .search_title
        .clone()
        .filter(|_| !locked)
        .unwrap_or_else(|| item.search_title.clone());
    let share_image = p
        .share_image
        .clone()
        .filter(|_| !locked)
        .unwrap_or_else(|| item.share_image.map(|m| m.to_string()).unwrap_or_default());
    let (share_thumb, share_name) = match Uuid::parse_str(&share_image) {
        Ok(id) => {
            let m: Option<crate::media::Media> = crate::timing::db(
                sqlx::query_as(&format!(
                    "SELECT {} FROM media WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())",
                    crate::media::COLUMNS
                ))
                .bind(id)
                .bind(crate::sites::current())
                .fetch_optional(&s.db),
            )
            .await
            .map_err(Problem::from)?;
            m.map(|m| {
                (
                    crate::media::html::thumb(&m).map_or(m.url(), |d| d.url()),
                    m.filename.clone(),
                )
            })
            .unwrap_or_default()
        }
        Err(_) => (String::new(), String::new()),
    };
    let here = format!("/admin/content/{}/settings", item.id);

    // The Menu panel.
    let (tops, places) = {
        let mut c = s.db.acquire().await?;
        let site_id = crate::theme::site_id(&mut c).await?;
        let tops = crate::menus::tops(&mut c, site_id).await?;
        let places = crate::menus::page_places(&mut c, site_id, item.id).await?;
        (tops, places)
    };
    let place = places.first();
    let (menu_on, menu_pick, parent_pick, menu_label) = match &p.menu {
        Some((on, m, parent, label)) => (*on, m.clone(), parent.clone(), label.clone()),
        None => match place {
            Some(pl) => (
                true,
                pl.menu.clone(),
                pl.parent_id.map(|x| x.to_string()).unwrap_or_default(),
                pl.label.clone(),
            ),
            None => (
                false,
                tops.iter()
                    .find(|m| m.0 == "main")
                    .or(tops.first())
                    .map(|m| m.0.clone())
                    .unwrap_or_default(),
                String::new(),
                item.title.clone(),
            ),
        },
    };
    let picked_label = tops.iter().find(|m| m.0 == menu_pick).map(|m| m.1.clone());
    let menu_help = match (&picked_label, menu_on) {
        (Some(l), true) => format!("Adds a link to {}.", menu_words(l)),
        _ => "Adds a link to this page in a menu.".into(),
    };
    let own_link = place.map(|pl| pl.link_id);
    let mut parents = vec![ParentGroup {
        label: String::new(),
        choices: vec![Choice::new(
            "",
            "Top of the menu",
            "",
            parent_pick.is_empty(),
        )],
    }];
    parents.extend(tops.iter().map(|(_, label, links)| {
        ParentGroup {
            label: label.clone(),
            choices: links
                .iter()
                .filter(|(id, _, it)| Some(*id) != own_link && *it != Some(item.id))
                .map(|(id, l, _)| {
                    let v = id.to_string();
                    Choice::new(&v, l, "", v == parent_pick)
                })
                .collect(),
        }
    }));
    parents.retain(|g| !g.choices.is_empty());
    let menu_words_now = match place {
        Some(pl) => match &pl.parent_label {
            Some(parent) => format!(
                "Shown in {} under \u{201c}{parent}\u{201d}, as \u{201c}{}\u{201d}. Someone who can change menus can change this.",
                menu_words(&pl.menu_label),
                pl.label
            ),
            None => format!(
                "Shown in {}, as \u{201c}{}\u{201d}. Someone who can change menus can change this.",
                menu_words(&pl.menu_label),
                pl.label
            ),
        },
        None => "Not in a menu. Someone who can change menus can add it.".into(),
    };
    let menu_other = match places.len() {
        0 | 1 => String::new(),
        _ => format!(
            "Also in {}: change those on Structure \u{203a} Menus.",
            places[1..]
                .iter()
                .map(|pl| menu_words(&pl.menu_label))
                .collect::<Vec<_>>()
                .join(" and ")
        ),
    };
    let page = SettingsPage {
        has_menus: !tops.is_empty(),
        menu_can: me.can(crate::permissions::STRUCTURE_CHANGE),
        menu_on,
        menu_help,
        menu_single: if tops.len() == 1 {
            tops[0].0.clone()
        } else {
            String::new()
        },
        menu_choices: tops
            .iter()
            .map(|(name, label, _)| Choice::new(name, label, "", *name == menu_pick))
            .collect(),
        parents,
        menu_label,
        menu_error: err("menu"),
        menu_fix_href: match place {
            Some(pl) if err("menu").contains("under this one") => {
                format!("/admin/structure/menus/{}", pl.menu)
            }
            _ => String::new(),
        },
        menu_fix_label: place.map_or(String::new(), |pl| menu_words(&pl.menu_label)),
        menu_words: menu_words_now,
        menu_other,
        unpublish_on: un_date,
        unpublish_times,
        unpublish_error: err("unpublish_at"),
        search_title_help: if locked {
            format!("Shown as the link in search results. {live_lock}")
        } else {
            format!(
                "Shown as the link in search results. {} of {} characters. Leave empty to use the title and the site's name.",
                search_title.chars().count(),
                crate::content::page::SEARCH_TITLE_MAX
            )
        },
        search_title,
        search_title_error: err("search_title"),
        share_note: if locked {
            if share_image.is_empty() {
                format!("None chosen: the site's sharing image is used. {live_lock}")
            } else {
                live_lock.to_owned()
            }
        } else if p.share_image.as_deref() == Some("") && item.share_image.is_some() {
            "Removed. Save settings to use the site's sharing image.".into()
        } else if p.share_image.as_deref().is_some_and(|m| !m.is_empty()) && p.errors.is_empty() {
            "Chosen. Save settings to use it.".into()
        } else if share_image.is_empty() {
            "None chosen: the site's sharing image is used.".into()
        } else {
            String::new()
        },
        share_image,
        share_thumb,
        share_name,
        share_error: err("share_image"),
        pick_href: format!(
            "/admin/media/picker?field=share_image&kind=image&return_to={}",
            fmt::q(&format!("{here}#st-share"))
        ),
        item_title: item.title.clone(),
        edit_href: format!("/admin/content/{}", item.id),
        action: format!("/admin/content/{}/settings", item.id),
        base: item.latest_revision.id.to_string(),
        host: site.host.clone(),
        status: fmt::status_kind(&item.status),
        status_label: fmt::status_label(&item.status),
        path: p
            .path
            .clone()
            .filter(|_| !locked)
            .unwrap_or_else(|| item.path.clone()),
        path_error: err("path"),
        live_lock,
        old: old
            .items
            .iter()
            .map(|r| OldAddress {
                path: r.from_path.clone(),
                since: format!("Sends visitors here since {}", fmt::day(r.created_at, now)),
                remove: format!("/admin/content/{}/redirects/{}/remove", item.id, r.id),
            })
            .collect(),
        old_can: me.can(crate::permissions::STRUCTURE_CHANGE),
        actions,
        status_help,
        status_error: err("status"),
        publish_on: date,
        times,
        schedule_error: err("publish_at"),
        scheduled_note: item.scheduled.as_ref().map_or(
            format!(
                "Leave empty to publish by hand. Times are {zone_words}, the site's time zone."
            ),
            |sc| {
                let at = sc.publish_at;
                format!(
                    "Scheduled for {}, {} {zone_words}. Clear the date and save to cancel.",
                    fmt::day(at, now),
                    fmt::clock(at)
                )
            },
        ),
        has_summary: summary_def.is_some(),
        summary_help: format!(
            "Shown in search results and on listing pages. Search engines show about 160 characters. {} of {max} characters.",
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
                    ("unpublish_at", "Unpublish on", "st-undate"),
                    ("search_title", "Title for search", "st-search-title"),
                    ("summary", "Summary", "st-summary"),
                    ("share_image", "Sharing image", "st-share"),
                    ("menu", "Show in menu", "st-menu-on"),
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
    me.need(crate::permissions::CONTENT_VIEW)?;
    let mut c = s.db.acquire().await?;
    let item = super::get_here(&mut c, &me.actor, id).await?;
    drop(c);
    let notice = if q.as_deref().is_some_and(|q| q.contains("done=")) {
        "Settings saved.".to_string()
    } else {
        String::new()
    };
    // Back from the media picker (M06): the chosen image, not saved yet.
    let pairs = super::form::pairs(q.as_deref().unwrap_or(""));
    let got = |k: &str| pairs.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.clone());
    let posted = match (got("pick").as_deref(), got("media")) {
        (Some("share_image"), Some(m)) if Uuid::parse_str(&m).is_ok() || m == "none" => {
            Some(Posting {
                share_image: Some(if m == "none" { String::new() } else { m }),
                ..Default::default()
            })
        }
        _ => None,
    };
    draw(&s, &me, &item, posted, notice, StatusCode::OK).await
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
    me.need(crate::permissions::CONTENT_EDIT)?;
    let f = Posted::parse(&body);
    let mut c = s.db.acquire().await?;
    let mut item = super::get_here(&mut c, &me.actor, id).await?;
    drop(c);
    // "Unpublish on" as the form showed it: sent back unchanged, it asks for nothing, also
    // when the status change below clears it.
    let unpublish_was = item.unpublish_at;
    let mut p = Posting {
        // Typed in a wrapping box: line breaks and spaces are never part of an address.
        path: Some(f.str("path").split_whitespace().collect()),
        action: f.str("status").to_string(),
        date: f.str("publish_on").trim().to_string(),
        time: f.str("publish_time").to_string(),
        summary: f.get("summary").map(|v| v.trim().to_string()),
        unpublish_date: f.str("unpublish_on").trim().to_string(),
        unpublish_time: f.str("unpublish_time").to_string(),
        search_title: f.get("search_title").map(str::to_string),
        share_image: f.get("share_image").map(str::to_string),
        menu: f.has("menu_shown").then(|| {
            (
                f.str("in_menu") == "on",
                f.str("menu").to_string(),
                f.str("menu_parent").to_string(),
                f.str("menu_label").trim().to_string(),
            )
        }),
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
            Some(_) if p.time.is_empty() => p.errors.push(("publish_at", NEED_TIME.into())),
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
                publish_at,
                ..TransitionInput::action(action)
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

    // 4. The page's own settings: "Unpublish on", then the title for search and the sharing
    //    image. Two calls: each needs its own permission (the second one `content.publish`
    //    on a live page), and one being refused does not hold the other back.
    use crate::content::page::SettingsInput;
    let (mut timing, mut shown) = (SettingsInput::default(), SettingsInput::default());
    let wanted_un = if p.unpublish_date.is_empty() {
        Ok(None)
    } else if p.unpublish_time.is_empty() {
        Err(NEED_TIME)
    } else {
        NaiveDate::parse_from_str(&p.unpublish_date, "%Y-%m-%d")
            .ok()
            .and_then(|d| {
                NaiveTime::parse_from_str(&p.unpublish_time, "%H:%M")
                    .ok()
                    .and_then(|t| fmt::from_local(d.and_time(t), &zone))
            })
            .map(Some)
            .ok_or("Enter the date as year-month-day.")
    };
    match wanted_un {
        Ok(at) if at != unpublish_was => timing.unpublish_at = Some(at),
        Ok(_) => {}
        Err(m) => p.errors.push(("unpublish_at", m.into())),
    }
    if let Some(t) = &p.search_title
        && t.split_whitespace().collect::<Vec<_>>().join(" ") != item.search_title
    {
        shown.search_title = Some(t.clone());
    }
    if let Some(img) = &p.share_image {
        let wanted = Uuid::parse_str(img).ok();
        if wanted != item.share_image {
            shown.share_image = Some(wanted);
        }
    }
    for input in [timing, shown] {
        // The fields this call is about, for a refusal that names none.
        let sent: Vec<&'static str> = [
            input.unpublish_at.is_some().then_some("unpublish_at"),
            input.search_title.is_some().then_some("search_title"),
            input.share_image.is_some().then_some("share_image"),
        ]
        .into_iter()
        .flatten()
        .collect();
        if sent.is_empty() {
            continue;
        }
        match crate::content::page::update(&s.db, &me.actor, id, input).await {
            Ok((v, purge)) => {
                purge.send();
                item = v;
            }
            Err(e) if !e.errors.is_empty() => {
                for fe in &e.errors {
                    let key = match fe.path.as_str() {
                        "unpublish_at" => "unpublish_at",
                        "search_title" => "search_title",
                        _ => "share_image",
                    };
                    p.errors.push((key, fe.message.clone()));
                }
            }
            Err(e) if e.status == StatusCode::FORBIDDEN => {
                let why = first_error(&e);
                p.errors.extend(sent.into_iter().map(|k| (k, why.clone())));
            }
            Err(e) => p.errors.push((sent[sent.len() - 1], first_error(&e))),
        }
    }

    // 5. Show in menu: after publishing, so a page going live with its new link rebuilds the
    //    pages showing the menu once.
    if let Some((on, menu, parent, label)) = p.menu.clone()
        && me.can(crate::permissions::STRUCTURE_CHANGE)
    {
        let place = on.then(|| crate::menus::PlaceInput {
            menu,
            parent_id: Uuid::parse_str(&parent).ok(),
            label,
        });
        let mut tx = s.db.begin().await?;
        let site_id = crate::theme::site_id(&mut tx).await?;
        match crate::menus::place_page(&mut tx, site_id, &me.actor, id, place).await {
            Ok((_, purge)) => {
                tx.commit().await?;
                purge.send();
            }
            Err(e) => p.errors.push(("menu", first_error(&e))),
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
    me.need(crate::permissions::STRUCTURE_CHANGE)?;
    super::on_this_site(&s.db, id).await?;
    super::redirect_on_this_site(&s.db, rid).await?;
    redirects::delete(&s.db, &me.actor, rid).await?;
    Ok(see_other(&format!("/admin/content/{id}/settings?done=1")))
}
