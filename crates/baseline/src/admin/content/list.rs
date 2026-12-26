//! C01 content list, C02 saved views and the phone filter sheet, C03 bulk actions and their X04
//! confirm.
//!
//! Saved views (C02, `content::views`) show as chips after the status chips; one is current
//! while the list shows exactly its filters (`view=<id>` plus those filters). "Save view" opens
//! a panel (a `<details>`, so no script) posting to `/admin/content/views`; on a phone the
//! filter sheet posts to `/admin/content/filters`, which applies the filters, opens a view
//! chosen in its picker, or saves the filters as a view.
//!
//! The list is one GET form: ticking rows shows the bulk bar (CSS `:has`), and a bar button
//! submits the form back here with `confirm=<op>`, which draws the X04 dialog over the list.
//! The dialog posts to `/admin/content/bulk`, which runs the op one item at a time through the
//! transitions API and redirects back with what happened.

use super::form::{Posted, pairs};
use super::{AdminResult, Editor, Site, fmt, page_with, see_other, shell, site};
use crate::AppState;
use crate::content::items::{self, ListQuery, TransitionInput};
use crate::content::workflow::Action;
use crate::content::{Problem, types, views};
use askama::Template;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::Response;
use baseline_ui::{Chip, Choice, PageLink, Section, Shell};
use chrono::{Duration, Utc};
use serde_json::Value;
use std::collections::HashMap;
use uuid::Uuid;

const PAGE_SIZE: i64 = 25;
/// A notice names this many of the pages that stayed, and counts more.
const NAMED: usize = 3;

/// The list's own query: filters, position, and an open confirm.
#[derive(Default, Clone)]
struct Params {
    status: String,
    type_name: String,
    /// `me` or empty.
    author: String,
    /// `day`, `week`, `month` or empty.
    updated: String,
    /// `YYYY-MM-DD`: pages the Drupal import made or last changed (Content › Import links here).
    imported: String,
    cursor: String,
    /// Going back: the page before this cursor.
    before: String,
    page: u32,
    confirm: String,
    ids: Vec<Uuid>,
    /// Move: the address typed, and what was wrong with it.
    parent: String,
    parent_error: String,
    /// Move: what was searched for in the page picker.
    under_q: String,
    done: String,
    ok: u32,
    failed: u32,
    /// Move and delete: pages that stayed because they are live or scheduled and this person
    /// may not publish (counted apart from `failed`, with their own words).
    live: u32,
    /// Those pages, when there are at most [`NAMED`]: the notice names them.
    stayed: Vec<Uuid>,
    /// The saved view opened (C02); it is current while the filters are still its own.
    view: Option<Uuid>,
    /// `confirm_view=delete`: the X04 to delete the current view.
    confirm_view: bool,
    /// After a view change: `saved`, `changed` or `deleted`, and the view's name.
    vdone: String,
    vname: String,
}

impl Params {
    fn parse(q: &str) -> Self {
        let mut p = Params {
            page: 1,
            ..Default::default()
        };
        for (k, v) in pairs(q) {
            match k.as_str() {
                "status" if STATUSES.iter().any(|(s, _)| *s == v) => p.status = v,
                "type" if crate::content::schema::valid_type_name(&v) => p.type_name = v,
                "author" if v == "me" => p.author = v,
                "updated" if UPDATED.iter().any(|(s, _, _)| *s == v) => p.updated = v,
                "imported" if chrono::NaiveDate::parse_from_str(&v, "%Y-%m-%d").is_ok() => {
                    p.imported = v
                }
                "cursor" => p.cursor = v,
                "before" => p.before = v,
                "page" => p.page = v.parse().unwrap_or(1).clamp(1, 100_000),
                "confirm" if OPS.contains(&v.as_str()) => p.confirm = v,
                "ids" => p.ids.extend(Uuid::parse_str(&v).ok()),
                "parent" => p.parent = v,
                "parent_error" => p.parent_error = v,
                "under_q" => p.under_q = v,
                "done" if OPS.contains(&v.as_str()) => p.done = v,
                "ok" => p.ok = v.parse().unwrap_or(0),
                "failed" => p.failed = v.parse().unwrap_or(0),
                "live" => p.live = v.parse().unwrap_or(0),
                "stayed" if p.stayed.len() < NAMED => p.stayed.extend(Uuid::parse_str(&v).ok()),
                "view" => p.view = Uuid::parse_str(&v).ok(),
                "confirm_view" if v == "delete" => p.confirm_view = true,
                "vdone" if ["saved", "changed", "deleted"].contains(&v.as_str()) => p.vdone = v,
                "vname" => p.vname = v.chars().take(views::NAME_MAX).collect(),
                _ => {}
            }
        }
        if !p.cursor.is_empty() {
            p.before.clear();
        }
        if p.cursor.is_empty() && p.before.is_empty() {
            p.page = 1;
        }
        p
    }

    /// The filters as a query string (no position), with one filter replaced.
    fn filters_with(&self, key: &str, value: &str) -> String {
        let mut out = Vec::new();
        for (k, v) in [
            ("status", &self.status),
            ("type", &self.type_name),
            ("author", &self.author),
            ("updated", &self.updated),
            ("imported", &self.imported),
        ] {
            let v = if k == key { value } else { v.as_str() };
            if !v.is_empty() {
                out.push(format!("{k}={}", fmt::q(v)));
            }
        }
        out.join("&")
    }

    fn filters(&self) -> String {
        self.filters_with("", "")
    }

    /// The filters a view keeps (all but the import filter).
    fn view_filters(&self) -> views::Filters {
        views::Filters {
            status: self.status.clone(),
            type_name: self.type_name.clone(),
            author: self.author.clone(),
            updated: self.updated.clone(),
        }
    }

    /// The list a view opens: its filters and `view=<id>`.
    fn view_href(v: &views::View) -> String {
        let p = Params {
            status: v.filters.status.clone(),
            type_name: v.filters.type_name.clone(),
            author: v.filters.author.clone(),
            updated: v.filters.updated.clone(),
            ..Default::default()
        };
        let f = p.filters();
        href(&format!(
            "{f}{}view={}",
            if f.is_empty() { "" } else { "&" },
            v.id
        ))
    }

    /// Filters plus position: where "back" goes after a confirm.
    fn here(&self) -> String {
        let mut s = self.filters();
        for (k, v) in [("cursor", &self.cursor), ("before", &self.before)] {
            if !v.is_empty() {
                if !s.is_empty() {
                    s.push('&');
                }
                s.push_str(&format!("{k}={}&page={}", fmt::q(v), self.page));
            }
        }
        s
    }

    fn in_use(&self) -> usize {
        [
            &self.status,
            &self.type_name,
            &self.author,
            &self.updated,
            &self.imported,
        ]
        .iter()
        .filter(|v| !v.is_empty())
        .count()
    }
}

/// A role named for its people, one of them: "Editor" (from "Editor" or "Editors").
fn role_one(name: &str) -> String {
    let n = name.trim();
    match n.strip_suffix('s') {
        Some(one) if !one.ends_with('s') && !one.is_empty() => one.to_owned(),
        _ => n.to_owned(),
    }
}

/// All of them: "Editors".
fn role_many(name: &str) -> String {
    let n = name.trim();
    if n.ends_with('s') {
        n.to_owned()
    } else {
        format!("{n}s")
    }
}

/// "Lena Torres" → "Lena T."; one word stays as it is.
fn short_name(name: &str) -> String {
    let words: Vec<&str> = name.split_whitespace().collect();
    match words.as_slice() {
        [first, .., last] => format!(
            "{first} {}.",
            last.chars().next().map(String::from).unwrap_or_default()
        ),
        _ => name.to_owned(),
    }
}

fn href(query: &str) -> String {
    if query.is_empty() {
        "/admin/content".into()
    } else {
        format!("/admin/content?{query}")
    }
}

/// Status chips, as the frames draw them (no Published chip).
const STATUSES: &[(&str, &str)] = &[
    ("draft", "Drafts"),
    ("in_review", "In review"),
    ("scheduled", "Scheduled"),
    ("published", "Published"),
    ("archived", "Archived"),
];
const CHIP_STATUSES: &[&str] = &["draft", "in_review", "scheduled", "archived"];
const UPDATED: &[(&str, &str, i64)] = &[
    ("day", "Last 24 hours", 1),
    ("week", "Last 7 days", 7),
    ("month", "Last 30 days", 30),
];
const OPS: &[&str] = &["publish", "archive", "assign", "move", "trash"];

pub struct Row {
    pub id: String,
    /// The checkbox's id.
    pub sel: String,
    pub href: String,
    pub title: String,
    pub kind: String,
    pub status: &'static str,
    pub status_label: String,
    /// The day of a live page's update, after the words (`fmt::status_day`).
    pub status_day: String,
    pub author: String,
    /// The author is an agent: drawn with the bot mark.
    pub author_agent: bool,
    pub updated: String,
    pub checked: bool,
}

/// A desktop filter dropdown: "Type ▾" opening links.
pub struct Filter {
    pub label: &'static str,
    /// The choice in use, or empty for "any".
    pub current: String,
    pub options: Vec<FilterOption>,
}

pub struct FilterOption {
    pub label: String,
    pub href: String,
    pub current: bool,
}

pub struct Confirm {
    pub op: String,
    pub title: String,
    pub lead: String,
    pub titles: Vec<String>,
    pub after: String,
    pub button: String,
    pub danger: bool,
    /// Delete: the pages this person may not delete (`content.publish`), each with how it is
    /// live ("Winter parking 2027 (live, with a newer draft)"), under why they stay. They are
    /// left out of `titles`. Empty when none, and for the other ops (Move says it in `mv`).
    /// With nothing to delete `button` is empty, and the dialog's one button is OK.
    pub stay_lead: String,
    pub stay: Vec<String>,
    pub ids: Vec<String>,
    pub back: String,
    pub cancel: String,
    /// Move: the page picker and the new addresses.
    pub mv: Option<MoveView>,
}

/// C03 Move's dialog: before a place is chosen, the picker (search for a page, or Top level,
/// or type an address); after, the place, "Change", and the new address.
pub struct MoveView {
    /// The chosen parent address, normalised; empty until one is chosen.
    pub parent: String,
    /// The chosen place's title ("Services", "Top level", or the address typed).
    pub parent_title: String,
    pub change_href: String,
    /// The GET form's hidden inputs (filters, confirm, ids).
    pub hidden: Vec<(String, String)>,
    pub q: String,
    /// Search results: (title, path, choose href).
    pub results: Vec<(String, String, String)>,
    /// "7 pages match" (the first eight are listed); empty before a search.
    pub count_line: String,
    pub top_href: String,
    /// The typed address and what was wrong with it.
    pub typed: String,
    pub typed_error: String,
    /// (title, new address, old address), first five.
    pub moves: Vec<(String, String, String)>,
    pub more: i64,
    /// Why the pages this person may not move (`content.publish`) stay: a sentence with its
    /// title for one, or the words above `stays` for several. They are left out of `moves`.
    /// Empty when none.
    pub stay: String,
    /// Several that stay, each with how it is live, first five.
    pub stays: Vec<String>,
    pub stays_more: i64,
    /// "it", or "them" for several pages.
    pub it: &'static str,
}

pub struct Notice {
    pub kind: &'static str,
    pub text: String,
    pub link: String,
    pub link_label: &'static str,
}

/// A saved view's chip.
pub struct ViewChip {
    pub label: String,
    pub href: String,
    pub current: bool,
}

/// A filter in use, as a chip that removes it ("Status: Draft ×").
pub struct ActiveChip {
    pub label: &'static str,
    pub value: String,
    pub href: String,
}

/// The current saved view.
pub struct CurrentView {
    /// "Shared with Editors by Lena T.", for someone who can't change it.
    pub shared_by: String,
    pub name: String,
    /// The one looking saved it (or may tidy it up): rename, share and delete are theirs.
    pub mine: bool,
    /// "Shared with Editors" or "Only you see this view".
    pub shared: String,
    pub delete_href: String,
}

/// C02's panel: "Save this view", or "Change this view" for the current one.
#[derive(Default)]
pub struct ViewForm {
    pub open: bool,
    pub name: String,
    /// The role's id, or empty for "Only me".
    pub role: String,
    pub name_error: String,
    pub role_error: String,
    /// The sheet's "Save as a view" box.
    pub save_ticked: bool,
}

/// The X04 to delete the current view.
pub struct ViewConfirm {
    pub title: String,
    pub lead: String,
    pub action: String,
    pub back: String,
    pub cancel: String,
}

#[derive(Template)]
#[template(path = "admin/content/list.html")]
struct ListPage {
    shell: Shell,
    chips: Vec<Chip>,
    /// "Imported Dec 5" while the import filter is on; empty otherwise.
    imported_label: String,
    imported_clear: String,
    filters: Vec<Filter>,
    rows: Vec<Row>,
    /// Hidden inputs that keep the filters and position in the bulk form.
    keep: Vec<(&'static str, String)>,
    summary: String,
    pages: Vec<PageLink>,
    next_href: String,
    prev_href: String,
    in_use: usize,
    summary_m: String,
    status_choices: Vec<Choice>,
    type_choices: Vec<Choice>,
    author_choices: Vec<Choice>,
    updated_choices: Vec<Choice>,
    notice: Option<Notice>,
    confirm: Option<Confirm>,
    filtered: bool,
    clear_href: String,
    can_edit: bool,
    can_publish: bool,
    views: Vec<ViewChip>,
    active: Vec<ActiveChip>,
    /// The current view is the viewer's own (Change view), else a copy is saved.
    view_mine: bool,
    view_cur: Option<CurrentView>,
    /// The save (or change) panel: where it posts, its hidden filters and its fields.
    form: ViewForm,
    form_action: String,
    form_hidden: Vec<(&'static str, String)>,
    role_choices: Vec<Choice>,
    /// The sheet's saved-view picker, and the view the page was drawn with.
    view_choices: Vec<Choice>,
    was_view: String,
    /// Drawn open in place after a problem in the sheet (no script can reopen the popover).
    sheet_open: bool,
    /// The sheet's button: "Show 9 items" when the count is known.
    sheet_result: String,
    /// "Save view", or "Change view" when the current view is the viewer's.
    show_save: bool,
    here_href: String,
    view_confirm: Option<ViewConfirm>,
}

pub async fn page(
    State(s): State<AppState>,
    me: Editor,
    RawQuery(q): RawQuery,
) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_VIEW)?;
    let p = Params::parse(q.as_deref().unwrap_or(""));
    let site = site(&s.db).await?;
    render(&s, &site, me, &p, ViewForm::default(), StatusCode::OK).await
}

async fn render(
    s: &AppState,
    site: &Site,
    me: Editor,
    p: &Params,
    mut form: ViewForm,
    status: StatusCode,
) -> AdminResult<Response> {
    let now = Utc::now();
    let query = ListQuery {
        // Published: every page visitors can see. The rest go by the item's own state.
        status: (!p.status.is_empty() && p.status != "published").then(|| p.status.clone()),
        on_site: p.status == "published",
        type_name: (!p.type_name.is_empty()).then(|| p.type_name.clone()),
        author: (p.author == "me").then_some(me.id),
        updated_by: (!p.imported.is_empty()).then_some(crate::import::AGENT_ID),
        updated_since: UPDATED
            .iter()
            .find(|(k, _, _)| *k == p.updated)
            .map(|(_, _, days)| now - Duration::days(*days)),
        cursor: (!p.cursor.is_empty()).then(|| p.cursor.clone()),
        before: (!p.before.is_empty()).then(|| p.before.clone()),
        limit: Some(PAGE_SIZE),
    };
    let (list, counts, ctypes, (saved, roles)) = tokio::try_join!(
        items::list(&s.db, &me.actor, &query),
        items::counts_shown(&s.db, &me.actor),
        async {
            let mut c = s.db.acquire().await.map_err(Problem::from)?;
            types::content_types(&mut c).await
        },
        async {
            let mut c = s.db.acquire().await.map_err(Problem::from)?;
            let saved = views::list(&mut c, &me.actor).await?;
            let roles = views::roles(&mut c).await?;
            Ok::<_, Problem>((saved, roles))
        }
    )?;
    // The current view: the one opened, while the filters are still its own.
    let current = p
        .view
        .and_then(|id| saved.iter().find(|v| v.id == id))
        .filter(|v| v.filters == p.view_filters());
    let mut ids: Vec<Uuid> = list.items.iter().map(|r| r.created_by).collect();
    ids.extend(current.map(|v| v.owner_id));
    ids.sort();
    ids.dedup();
    let names = fmt::Names::load(&s.db, &ids).await?;
    let labels: HashMap<&str, &str> = ctypes
        .iter()
        .map(|t| (t.ty.machine_name.as_str(), t.ty.label.as_str()))
        .collect();
    let n = |k: &str| counts.get(k).and_then(Value::as_i64).unwrap_or(0);

    let selected: Vec<Uuid> = p.ids.clone();
    let rows: Vec<Row> = list
        .items
        .iter()
        .map(|r| {
            let live = r.published_revision_id.is_some();
            let (status, status_label) = fmt::item_status(&r.status, live, None, now);
            Row {
                id: r.id.to_string(),
                sel: format!("sel-{}", r.id),
                href: format!("/admin/content/{}/edit", r.id),
                title: if r.title.trim().is_empty() {
                    "Untitled".into()
                } else {
                    r.title.clone()
                },
                kind: labels
                    .get(r.type_name.as_str())
                    .map_or(r.type_name.clone(), |l| (*l).to_string()),
                status,
                status_label,
                status_day: fmt::status_day(&r.status, live, r.publish_at, now),
                author: names.name(r.created_by),
                author_agent: names.agent(r.created_by),
                updated: fmt::ago(r.updated_at, now),
                checked: selected.contains(&r.id),
            }
        })
        .collect();

    // Chips: All plus the frames' statuses, counts from the maintained counters.
    // The counters are site-wide, so they are left off while an import filter narrows the list.
    let chip_n = |k: &str| {
        if p.imported.is_empty() {
            fmt::num(n(k))
        } else {
            String::new()
        }
    };
    let mut chips = vec![Chip::new(
        "All",
        &chip_n("all"),
        &href(&p.filters_with("status", "")),
        p.status.is_empty() && current.is_none(),
    )];
    for st in CHIP_STATUSES.iter().chain(
        // Published only shows as a chip while it is the filter in use.
        (p.status == "published").then_some(&"published"),
    ) {
        let label = STATUSES.iter().find(|(k, _)| k == st).unwrap().1;
        chips.push(Chip::new(
            label,
            &chip_n(st),
            &href(&p.filters_with("status", st)),
            p.status == *st && current.is_none(),
        ));
    }

    // Pages from a Drupal import: a removable chip, at every width.
    let imported_label = chrono::NaiveDate::parse_from_str(&p.imported, "%Y-%m-%d")
        .map(|day| format!("Imported {}", day.format("%b %-d")))
        .unwrap_or_default();
    let imported_clear = href(&p.filters_with("imported", ""));
    let mut type_opts = vec![FilterOption {
        label: "Any type".into(),
        href: href(&p.filters_with("type", "")),
        current: p.type_name.is_empty(),
    }];
    type_opts.extend(ctypes.iter().map(|t| FilterOption {
        label: t.ty.label.clone(),
        href: href(&p.filters_with("type", &t.ty.machine_name)),
        current: p.type_name == t.ty.machine_name,
    }));
    let author_opts = vec![
        FilterOption {
            label: "Anyone".into(),
            href: href(&p.filters_with("author", "")),
            current: p.author.is_empty(),
        },
        FilterOption {
            label: "Me".into(),
            href: href(&p.filters_with("author", "me")),
            current: p.author == "me",
        },
    ];
    let mut updated_opts = vec![FilterOption {
        label: "Any time".into(),
        href: href(&p.filters_with("updated", "")),
        current: p.updated.is_empty(),
    }];
    updated_opts.extend(UPDATED.iter().map(|(k, l, _)| FilterOption {
        label: (*l).into(),
        href: href(&p.filters_with("updated", k)),
        current: p.updated == *k,
    }));
    let picked = |opts: &[FilterOption]| {
        opts.iter()
            .skip(1)
            .find(|o| o.current)
            .map_or(String::new(), |o| o.label.clone())
    };
    let filters = vec![
        Filter {
            label: "Type",
            current: picked(&type_opts),
            options: type_opts,
        },
        Filter {
            label: "Author",
            current: picked(&author_opts),
            options: author_opts,
        },
        Filter {
            label: "Updated",
            current: picked(&updated_opts),
            options: updated_opts,
        },
    ];

    // The total is known from the counters when only the status filters the list.
    let total = (p.type_name.is_empty()
        && p.author.is_empty()
        && p.updated.is_empty()
        && p.imported.is_empty())
    .then(|| {
        n(if p.status.is_empty() {
            "all"
        } else {
            &p.status
        })
    });
    let start = (i64::from(p.page) - 1) * PAGE_SIZE + 1;
    let end = start + rows.len() as i64 - 1;
    let summary = match (rows.is_empty(), total) {
        (true, _) => String::new(),
        (false, Some(t)) => format!("{}–{} of {}", fmt::num(start), fmt::num(end), fmt::num(t)),
        (false, None) => format!("{}–{}", fmt::num(start), fmt::num(end)),
    };
    let mut pages = Vec::new();
    if p.page > 1 {
        pages.push(PageLink {
            number: 1,
            href: href(&p.filters()),
            current: false,
            wide_only: false,
        });
    }
    pages.push(PageLink {
        number: p.page,
        href: href(&p.here()),
        current: true,
        wide_only: false,
    });
    let next_href = list.next_cursor.as_ref().map_or(String::new(), |c| {
        let f = p.filters();
        href(&format!(
            "{f}{}cursor={}&page={}",
            if f.is_empty() { "" } else { "&" },
            fmt::q(c),
            p.page + 1
        ))
    });

    // Previous: the first page is the filters alone; later ones read back from this page's
    // first item.
    let prev_href = match (&list.first_cursor, p.page) {
        (_, 1) => String::new(),
        (_, 2) | (None, _) => href(&p.filters()),
        (Some(c), n) => {
            let f = p.filters();
            href(&format!(
                "{f}{}before={}&page={}",
                if f.is_empty() { "" } else { "&" },
                fmt::q(c),
                n - 1
            ))
        }
    };

    let what = if p.status.is_empty() {
        "All content".to_string()
    } else {
        STATUSES
            .iter()
            .find(|(k, _)| *k == p.status)
            .map_or("All content".into(), |(_, l)| (*l).to_string())
    };
    let what = current.map_or(what, |v| v.name.clone());
    let summary_m = match total {
        Some(t) => format!("{what}, {}", fmt::count(t, "item", "items")),
        None => format!(
            "{what}, {} in use",
            fmt::count(p.in_use() as i64, "filter", "filters")
        ),
    };

    let mut status_choices = vec![Choice::new(
        "",
        "All",
        &fmt::num(n("all")),
        p.status.is_empty(),
    )];
    status_choices.extend(STATUSES.iter().map(|(k, l)| {
        let label = if *k == "draft" { "Draft" } else { l };
        Choice::new(k, label, &fmt::num(n(k)), p.status == *k)
    }));
    let mut type_choices = vec![Choice::new("", "Any type", "", p.type_name.is_empty())];
    type_choices.extend(ctypes.iter().map(|t| {
        Choice::new(
            &t.ty.machine_name,
            &t.ty.label,
            "",
            p.type_name == t.ty.machine_name,
        )
    }));
    let author_choices = vec![
        Choice::new("", "Anyone", "", p.author.is_empty()),
        Choice::new("me", "Me", "", p.author == "me"),
    ];
    let mut updated_choices = vec![Choice::new("", "Any time", "", p.updated.is_empty())];
    updated_choices.extend(
        UPDATED
            .iter()
            .map(|(k, l, _)| Choice::new(k, l, "", p.updated == *k)),
    );

    let mut keep = Vec::new();
    for (k, v) in [
        ("status", &p.status),
        ("type", &p.type_name),
        ("author", &p.author),
        ("updated", &p.updated),
        ("cursor", &p.cursor),
        ("before", &p.before),
    ] {
        if !v.is_empty() {
            keep.push((k, v.clone()));
        }
    }
    if !p.cursor.is_empty() || !p.before.is_empty() {
        keep.push(("page", p.page.to_string()));
    }

    let mut confirm = (!p.confirm.is_empty() && !p.ids.is_empty())
        .then(|| confirm(site, p, &rows))
        .flatten();
    if let Some(c) = confirm.as_mut() {
        let can_publish = me.can(crate::permissions::CONTENT_PUBLISH);
        if c.op == "move" {
            move_view(s, p, c, can_publish).await?;
        } else if c.op == "trash" {
            trash_view(s, site, p, c, can_publish).await?;
        }
    }
    let notice = notice(p, &stayed(s, p).await?);

    // C02: the views' chips, the filters in use, and the save or change panel.
    let view_chips: Vec<ViewChip> = saved
        .iter()
        .map(|v| ViewChip {
            label: v.name.clone(),
            href: Params::view_href(v),
            current: current.is_some_and(|c| c.id == v.id),
        })
        .collect();
    let label_of = |opts: &[Choice], v: &str| {
        opts.iter()
            .find(|c| c.value == v)
            .map_or(v.to_string(), |c| c.label.clone())
    };
    let mut active = Vec::new();
    for (key, label, value, shown) in [
        (
            "status",
            "Status",
            &p.status,
            label_of(&status_choices, &p.status),
        ),
        (
            "type",
            "Type",
            &p.type_name,
            label_of(&type_choices, &p.type_name),
        ),
        ("author", "Author", &p.author, "me".to_string()),
        (
            "updated",
            "Updated",
            &p.updated,
            label_of(&updated_choices, &p.updated).to_lowercase(),
        ),
    ] {
        if !value.is_empty() {
            active.push(ActiveChip {
                label,
                value: shown,
                href: href(&p.filters_with(key, "")),
            });
        }
    }
    let here_href = match current {
        Some(v) => Params::view_href(v),
        None => href(&p.filters()),
    };
    let view_cur = current.map(|v| CurrentView {
        name: v.name.clone(),
        mine: v.mine || me.can(crate::permissions::PEOPLE_MANAGE),
        shared: v.role_name.as_ref().map_or_else(
            || "Only you see this view.".to_string(),
            |r| format!("Every {} sees this view in their list.", role_one(r)),
        ),
        shared_by: match (&v.role_name, v.mine) {
            (Some(r), false) => format!(
                "Shared with {} by {}",
                role_many(r),
                short_name(&names.name(v.owner_id))
            ),
            _ => String::new(),
        },
        delete_href: format!("{here_href}&confirm_view=delete"),
    });
    // Someone else's shared view: they can't change it, but can save their own copy.
    let copy = view_cur.as_ref().is_some_and(|v| !v.mine);
    let (form_action, form_hidden) = match current {
        Some(v) if !copy => (format!("/admin/content/views/{}", v.id), Vec::new()),
        _ => {
            let mut h: Vec<(&'static str, String)> = Vec::new();
            for (k, v) in [
                ("status", &p.status),
                ("type", &p.type_name),
                ("author", &p.author),
                ("updated", &p.updated),
            ] {
                if !v.is_empty() {
                    h.push((k, v.clone()));
                }
            }
            ("/admin/content/views".to_string(), h)
        }
    };
    if !form.open
        && let Some(v) = current
    {
        if copy {
            form.name = format!("{} (my copy)", v.name);
        } else {
            form.name = v.name.clone();
            form.role = v.role_id.map(|r| r.to_string()).unwrap_or_default();
        }
    }
    let mut role_choices = vec![Choice::new("", "Only me", "", form.role.is_empty())];
    role_choices.extend(roles.iter().map(|(id, name)| {
        let id = id.to_string();
        Choice::new(&id, &role_many(name), "", form.role == id)
    }));
    let mut view_choices = vec![Choice::new("", "None", "", current.is_none())];
    view_choices.extend(saved.iter().map(|v| {
        Choice::new(
            &v.id.to_string(),
            &v.name,
            "",
            current.is_some_and(|c| c.id == v.id),
        )
    }));
    let view_confirm = current.filter(|_| p.confirm_view).map(|v| ViewConfirm {
        title: format!("Delete the view \u{201c}{}\u{201d}?", v.name),
        lead: match &v.role_name {
            Some(r) => format!(
                "Every {} loses it too. The content stays as it is; only the view goes.",
                role_one(r)
            ),
            None => "The content stays as it is; only the view goes.".into(),
        },
        action: format!("/admin/content/views/{}/delete", v.id),
        back: p.filters(),
        cancel: here_href.clone(),
    });
    let notice = notice.or_else(|| view_notice(p));
    // "Save view" once there is something to keep; "Change view" on the viewer's own view.
    let show_save = match &view_cur {
        Some(_) => true,
        None => p.in_use() > 0 || form.open,
    };
    // A name to start from; never over a box the person emptied.
    if !form.open && form.name.is_empty() && current.is_none() {
        form.name = suggest_name(p, &labels);
    }
    let sheet_open = form.open && form.save_ticked;

    page_with(
        status,
        &ListPage {
            shell: shell(site, &me, Section::Content, "All content"),
            chips,
            imported_label,
            imported_clear,
            filters,
            rows,
            keep,
            summary,
            pages,
            next_href,
            prev_href,
            in_use: p.in_use(),
            summary_m,
            status_choices,
            type_choices,
            author_choices,
            updated_choices,
            notice,
            confirm,
            filtered: p.in_use() > 0,
            clear_href: "/admin/content".into(),
            can_edit: me.can(crate::permissions::CONTENT_EDIT),
            can_publish: me.can(crate::permissions::CONTENT_PUBLISH),
            views: view_chips,
            active,
            view_mine: view_cur.as_ref().is_some_and(|v| v.mine),
            view_cur,
            form,
            form_action,
            form_hidden,
            role_choices,
            view_choices,
            was_view: current.map(|v| v.id.to_string()).unwrap_or_default(),
            sheet_open,
            sheet_result: total.map_or_else(
                || "Show items".to_string(),
                |t| format!("Show {}", fmt::count(t, "item", "items")),
            ),
            show_save,
            here_href,
            view_confirm,
        },
    )
}

/// A name for the filters in use, to start from: "My draft news, last 30 days".
fn suggest_name(p: &Params, types: &HashMap<&str, &str>) -> String {
    let plural = |l: &str| {
        let l = l.trim();
        if l.ends_with('s') {
            l.to_string()
        } else {
            format!("{l}s")
        }
    };
    let status = match p.status.as_str() {
        "draft" => "Draft",
        "in_review" => "In review",
        "scheduled" => "Scheduled",
        "published" => "Published",
        "archived" => "Archived",
        _ => "",
    };
    let kind = types.get(p.type_name.as_str()).map(|l| plural(l));
    let mut name = match (status, kind) {
        ("", None) if p.author.is_empty() && p.updated.is_empty() => return String::new(),
        ("", None) => "Content".to_string(),
        ("", Some(k)) => k,
        (s, None) => format!("{s} content"),
        (s, Some(k)) => format!("{s} {}", k.to_lowercase()),
    };
    if p.author == "me" {
        let mut c = name.chars();
        let first = c
            .next()
            .map(|f| f.to_lowercase().to_string())
            .unwrap_or_default();
        name = format!("My {first}{}", c.as_str());
    }
    if let Some((_, l, _)) = UPDATED.iter().find(|(k, _, _)| *k == p.updated) {
        name = format!("{name}, {}", l.to_lowercase());
    }
    name.chars().take(views::NAME_MAX).collect()
}

fn view_notice(p: &Params) -> Option<Notice> {
    let name = &p.vname;
    let text = match p.vdone.as_str() {
        "saved" => format!("Saved the view \u{201c}{name}\u{201d}."),
        "changed" => format!("Changed the view \u{201c}{name}\u{201d}."),
        "deleted" => format!("Deleted the view \u{201c}{name}\u{201d}."),
        _ => return None,
    };
    Some(Notice {
        kind: "saved",
        text,
        link: String::new(),
        link_label: "",
    })
}

/// The view's problem, by field.
fn view_errors(e: &Problem, form: &mut ViewForm) {
    for fe in &e.errors {
        if fe.path == "role_id" {
            form.role_error = fe.message.clone();
        } else if form.name_error.is_empty() {
            form.name_error = fe.message.clone();
        }
    }
    if e.errors.is_empty() {
        form.name_error = e.detail.clone().unwrap_or_else(|| e.title.clone());
    }
}

fn with_done(base: &str, done: &str, name: &str) -> String {
    let sep = if base.contains('?') { '&' } else { '?' };
    format!("{base}{sep}vdone={done}&vname={}", fmt::q(name))
}

/// C02 at 1440: "Save view" posts the filters in use and a name.
pub async fn save_view(
    State(s): State<AppState>,
    me: Editor,
    body: String,
) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_VIEW)?;
    let f = Posted::parse(&body);
    let p = Params::parse(&body);
    create_view(&s, me, &p, &f, false).await
}

async fn create_view(
    s: &AppState,
    me: Editor,
    p: &Params,
    f: &Posted,
    from_sheet: bool,
) -> AdminResult<Response> {
    let mut form = ViewForm {
        open: true,
        name: f.str("name").trim().to_string(),
        role: f.str("role").to_string(),
        save_ticked: from_sheet,
        ..Default::default()
    };
    let input = views::ViewInput {
        name: form.name.clone(),
        filters: p.view_filters(),
        role_id: Uuid::parse_str(&form.role).ok(),
    };
    let mut tx = s.db.begin().await?;
    match views::create(&mut tx, &me.actor, input).await {
        Ok(v) => {
            tx.commit().await?;
            Ok(see_other(&with_done(
                &Params::view_href(&v),
                "saved",
                &v.name,
            )))
        }
        Err(e) if e.status == StatusCode::UNPROCESSABLE_ENTITY => {
            drop(tx);
            view_errors(&e, &mut form);
            let site = site(&s.db).await?;
            let mut p = p.clone();
            p.view = None;
            render(s, &site, me, &p, form, StatusCode::UNPROCESSABLE_ENTITY).await
        }
        Err(e) => Err(e.into()),
    }
}

/// C02 at 375: the sheet. Opens a view chosen in its picker, saves the filters as a view when
/// "Save as a view" is ticked, or shows the list with the filters chosen.
pub async fn apply_sheet(
    State(s): State<AppState>,
    me: Editor,
    body: String,
) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_VIEW)?;
    let f = Posted::parse(&body);
    let mut p = Params::parse(&body);
    // A view picked in the sheet wins over the filter fields, which still show the old view's.
    let picked = f.str("view");
    if picked != f.str("was_view") {
        match Uuid::parse_str(picked) {
            Ok(id) => {
                let mut c = s.db.acquire().await?;
                let v = views::get(&mut c, &me.actor, id).await?;
                return Ok(see_other(&Params::view_href(&v)));
            }
            // "None": the filters as they are, without the view.
            Err(_) => p.view = None,
        }
    }
    if f.str("save") == "on" {
        return create_view(&s, me, &p, &f, true).await;
    }
    // Still the view's filters: keep it current.
    let mut c = s.db.acquire().await?;
    if let Ok(id) = Uuid::parse_str(picked)
        && let Ok(v) = views::get(&mut c, &me.actor, id).await
        && v.filters == p.view_filters()
    {
        return Ok(see_other(&Params::view_href(&v)));
    }
    Ok(see_other(&href(&p.filters())))
}

/// Renames the current view or changes who it is shared with.
pub async fn change_view(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
    body: String,
) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_VIEW)?;
    let f = Posted::parse(&body);
    let mut form = ViewForm {
        open: true,
        name: f.str("name").trim().to_string(),
        role: f.str("role").to_string(),
        ..Default::default()
    };
    let change = views::ViewChange {
        name: Some(form.name.clone()),
        filters: None,
        role_id: Some(Uuid::parse_str(&form.role).ok()),
    };
    let mut tx = s.db.begin().await?;
    match views::update(&mut tx, &me.actor, id, change).await {
        Ok(v) => {
            tx.commit().await?;
            Ok(see_other(&with_done(
                &Params::view_href(&v),
                "changed",
                &v.name,
            )))
        }
        Err(e) if e.status == StatusCode::UNPROCESSABLE_ENTITY => {
            let v = views::get(&mut tx, &me.actor, id).await?;
            drop(tx);
            view_errors(&e, &mut form);
            let site = site(&s.db).await?;
            let p = Params {
                status: v.filters.status.clone(),
                type_name: v.filters.type_name.clone(),
                author: v.filters.author.clone(),
                updated: v.filters.updated.clone(),
                view: Some(v.id),
                page: 1,
                ..Default::default()
            };
            render(&s, &site, me, &p, form, StatusCode::UNPROCESSABLE_ENTITY).await
        }
        Err(e) => Err(e.into()),
    }
}

/// Deletes the current view (after its X04) and shows the same filters without it.
pub async fn delete_view(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
    body: String,
) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_VIEW)?;
    let f = Posted::parse(&body);
    let mut tx = s.db.begin().await?;
    let v = views::get(&mut tx, &me.actor, id).await?;
    views::delete(&mut tx, &me.actor, id).await?;
    tx.commit().await?;
    let back = Params::parse(f.str("back"));
    Ok(see_other(&with_done(
        &href(&back.filters()),
        "deleted",
        &v.name,
    )))
}

fn these(n: i64) -> String {
    if n == 1 {
        "This item".to_string()
    } else {
        format!("These {n} items")
    }
}

/// Above the titles of what Delete takes away: "These 3 items leave portalder.gov now:" when
/// one of them is on the site (`live`), "These 3 items go to the trash:" when none is.
fn leaving(n: i64, live: bool, site: &Site) -> String {
    let these = these(n);
    match (live, n) {
        (true, 1) => format!("{these} leaves {} now:", site.host),
        (true, _) => format!("{these} leave {} now:", site.host),
        (false, 1) => format!("{these} goes to the trash:"),
        (false, _) => format!("{these} go to the trash:"),
    }
}

/// An item in a Move or Delete dialog, with how it is live (`content::items::ItemRow::live`;
/// `fmt::live_words`, empty when it is not).
struct Chosen {
    title: String,
    path: String,
    live: &'static str,
    /// Visitors can see it now.
    on_site: bool,
    status: String,
}

impl Chosen {
    /// "Budget hearing 2027 (scheduled)", "Hours (draft)"
    fn named(&self) -> String {
        if self.live.is_empty() {
            let status = fmt::status_label(&self.status).to_lowercase();
            format!("{} ({status})", self.title)
        } else {
            format!("{} ({})", self.title, self.live)
        }
    }

    /// It stays: moving or deleting it is for someone who can publish.
    fn stays(&self, can_publish: bool) -> bool {
        !can_publish && !self.live.is_empty()
    }
}

async fn chosen(s: &AppState, ids: &[Uuid], order: &str) -> AdminResult<Vec<Chosen>> {
    let rows: Vec<(String, String, String, bool, bool)> = crate::timing::db(
        sqlx::query_as(&format!(
            "SELECT title, path, status, published_revision_id IS NOT NULL,
                    scheduled_revision_id IS NOT NULL
               FROM content_item
              WHERE id = ANY($1) AND site_id = COALESCE($2::uuid, site_only()) ORDER BY {order}"
        ))
        .bind(ids)
        .bind(crate::sites::current())
        .fetch_all(&s.db),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|(title, path, status, live, scheduled)| Chosen {
            title: untitled(title),
            path,
            live: fmt::live_words(&status, live, scheduled),
            on_site: live,
            status,
        })
        .collect())
}

fn untitled(title: String) -> String {
    if title.trim().is_empty() {
        "Untitled".into()
    } else {
        title
    }
}

/// "it" or "them", for `n` of something.
fn it(n: usize) -> &'static str {
    if n == 1 { "it" } else { "them" }
}

/// "A", "A and B", "A, B and C".
fn and(names: &[String]) -> String {
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] => format!("{} and {last}", first.join(", ")),
    }
}

/// The titles of the pages that stayed, for the notice; empty when there were too many to name.
async fn stayed(s: &AppState, p: &Params) -> AdminResult<Vec<String>> {
    if p.stayed.is_empty() {
        return Ok(Vec::new());
    }
    let found = chosen(s, &p.stayed, "title, id").await?;
    Ok(found.into_iter().map(|c| c.title).collect())
}

fn confirm(site: &Site, p: &Params, rows: &[Row]) -> Option<Confirm> {
    let n = p.ids.len() as i64;
    let items = fmt::count(n, "item", "items");
    let these = these(n);
    let titles: Vec<String> = rows
        .iter()
        .filter(|r| r.checked)
        .map(|r| r.title.clone())
        .collect();
    let (title, lead, after, button, danger) = match p.confirm.as_str() {
        "trash" => (
            format!("Delete {items}?"),
            // Which it is, once they are read ([`trash_view`]).
            leaving(n, false, site),
            "You can restore them from Trash for 30 days. After that they are deleted for good, \
             with all their revisions."
                .to_string(),
            format!("Delete {items}"),
            true,
        ),
        "archive" => (
            format!("Archive {items}?"),
            format!("{these} leave {} now and move to Archived:", site.host),
            "Archived items keep every revision. Unarchive one to edit or publish it again."
                .to_string(),
            format!("Archive {items}"),
            true,
        ),
        "publish" => (
            format!("Publish {items}?"),
            format!("{these} go live on {} now:", site.host),
            "Visitors see the latest revision of each. Archived items, and items already \
             published, are left as they are."
                .to_string(),
            format!("Publish {items}"),
            false,
        ),
        "move" => (
            format!("Move {items}?"),
            format!(
                "{these} {} under a new address:",
                if n == 1 { "goes" } else { "go" }
            ),
            "Each keeps the last part of its address: /news/permit-fees under /services becomes \
             /services/permit-fees. The old addresses send visitors on."
                .to_string(),
            format!("Move {items}"),
            false,
        ),
        "assign" => (
            format!("Send {items} for review?"),
            format!("{these} go to the review queue:"),
            "Anyone who reviews content can pick them up there. Only drafts can be sent."
                .to_string(),
            format!("Send {items}"),
            false,
        ),
        _ => return None,
    };
    let mut cancel = p.here();
    for id in &p.ids {
        if !cancel.is_empty() {
            cancel.push('&');
        }
        cancel.push_str(&format!("ids={id}"));
    }
    Some(Confirm {
        op: p.confirm.clone(),
        title,
        lead,
        titles,
        after,
        button,
        danger,
        stay_lead: String::new(),
        stay: Vec::new(),
        ids: p.ids.iter().map(Uuid::to_string).collect(),
        back: p.here(),
        cancel: href(&cancel),
        mv: None,
    })
}

/// The Delete dialog: whether the items leave the site or only go to the trash, each with its
/// state when they are not alike. For someone who may not publish the live and scheduled pages
/// stay (`content::items::trash`), so it lists and counts the rest, and names the ones that stay.
async fn trash_view(
    s: &AppState,
    site: &Site,
    p: &Params,
    c: &mut Confirm,
    can_publish: bool,
) -> AdminResult<()> {
    const WHO: &str = "needs someone who can publish";
    let (stay, go): (Vec<Chosen>, Vec<Chosen>) = chosen(s, &p.ids, "updated_at DESC, id DESC")
        .await?
        .into_iter()
        .partition(|x| x.stays(can_publish));
    let n = stay.len();
    let them = it(n);
    if go.is_empty() {
        if n == 0 {
            return Ok(());
        }
        // Nothing to confirm: it says why, and closes.
        c.titles.clear();
        c.button.clear();
        c.after.clear();
        if let [one] = stay.as_slice() {
            c.title = format!("{} can't be deleted by you", one.title);
            c.lead = format!("It's {}. Deleting it {WHO}.", one.live);
            return Ok(());
        }
        c.title = format!("These {n} items can't be deleted by you");
        c.lead.clear();
        c.stay_lead = format!("Deleting them {WHO}:");
    } else {
        let live = go.iter().filter(|x| x.on_site).count();
        let mixed = live > 0 && live < go.len();
        let going = go.len() as i64;
        let count = fmt::count(going, "item", "items");
        c.title = format!("Delete {count}?");
        c.lead = leaving(going, live > 0, site);
        c.button = format!("Delete {count}");
        c.titles = go
            .into_iter()
            .map(|x| if mixed { x.named() } else { x.title })
            .collect();
        if n > 0 {
            c.stay_lead = if n == 1 {
                format!("This one stays, because deleting {them} {WHO}:")
            } else {
                format!("These {n} stay, because deleting {them} {WHO}:")
            };
        }
    }
    c.stay = stay.iter().map(Chosen::named).collect();
    Ok(())
}

/// The Move dialog's title and button for the pages that will move, by title. Returns "it" or
/// "them".
fn move_words(c: &mut Confirm, going: &[&str]) -> &'static str {
    if let [one] = going {
        c.title = format!("Move \u{201c}{one}\u{201d}?");
        c.button = "Move page".into();
    } else {
        c.title = format!("Move {} pages?", going.len());
        c.button = format!("Move {} pages", going.len());
    }
    it(going.len())
}

/// Fills in C03 Move's dialog: the items' titles and addresses, the place chosen (or the
/// picker's results), and the new addresses.
async fn move_view(
    s: &AppState,
    p: &Params,
    c: &mut Confirm,
    can_publish: bool,
) -> AdminResult<()> {
    let items = chosen(s, &p.ids, "title").await?;
    // Until a place is chosen: all but the ones that stay.
    let going: Vec<&str> = items
        .iter()
        .filter(|x| !x.stays(can_publish))
        .map(|x| x.title.as_str())
        .collect();
    let all: Vec<&str> = items.iter().map(|x| x.title.as_str()).collect();
    let mut them = move_words(c, if going.is_empty() { &all } else { &going });
    c.titles.clear();
    let mut base = p.here();
    if !base.is_empty() {
        base.push('&');
    }
    base.push_str("confirm=move");
    for id in &p.ids {
        base.push_str(&format!("&ids={id}"));
    }
    let mut hidden: Vec<(String, String)> = pairs(&base).into_iter().collect();
    hidden.retain(|(k, _)| k != "parent" && k != "under_q");
    let with = |extra: &str| href(&format!("{base}&{extra}"));
    let mut mv = MoveView {
        parent: String::new(),
        parent_title: String::new(),
        change_href: href(&base),
        hidden,
        q: p.under_q.clone(),
        results: Vec::new(),
        count_line: String::new(),
        top_href: with("parent=%2F"),
        typed: String::new(),
        typed_error: p.parent_error.clone(),
        moves: Vec::new(),
        more: 0,
        stay: String::new(),
        stays: Vec::new(),
        stays_more: 0,
        it: them,
    };
    if !p.parent.is_empty() && p.parent_error.is_empty() {
        match crate::content::path::normalise(&p.parent) {
            Ok(parent) => {
                let title: Option<String> = crate::timing::db(
                    sqlx::query_scalar(
                        "SELECT title FROM content_item
                          WHERE site_id = COALESCE($2::uuid, site_only()) AND path = $1
                            AND trashed_at IS NULL LIMIT 1",
                    )
                    .bind(&parent)
                    .bind(crate::sites::current())
                    .fetch_optional(&s.db),
                )
                .await?;
                mv.parent_title = if parent == "/" {
                    "Top level".into()
                } else {
                    title.unwrap_or_else(|| "An address of its own".into())
                };
                let mut stay: Vec<&Chosen> = Vec::new();
                for x in &items {
                    if let Some(to) = crate::content::page::moved_path(&x.path, &parent) {
                        if x.stays(can_publish) && to != x.path {
                            stay.push(x);
                        } else {
                            mv.moves.push((x.title.clone(), to, x.path.clone()));
                        }
                    }
                }
                match stay.as_slice() {
                    [] => {}
                    [one] => {
                        let is = if one.live == "scheduled" {
                            "scheduled"
                        } else {
                            "live"
                        };
                        mv.stay = format!(
                            "{} is {is} and stays where it is: moving it needs someone who can publish.",
                            one.title
                        );
                    }
                    several => {
                        mv.stay = format!(
                            "These {} stay where they are, because moving them needs someone who can publish:",
                            several.len()
                        );
                        mv.stays = several.iter().take(5).map(|x| x.named()).collect();
                        mv.stays_more = (several.len() as i64 - 5).max(0);
                    }
                }
                // What moves is known now: not a page that is there already, or the home page.
                let going: Vec<&str> = mv
                    .moves
                    .iter()
                    .filter(|(_, to, from)| to != from)
                    .map(|(title, ..)| title.as_str())
                    .collect();
                if !going.is_empty() {
                    them = move_words(c, &going);
                }
                mv.it = them;
                mv.more = (mv.moves.len() as i64 - 5).max(0);
                mv.moves.truncate(5);
                mv.parent = parent;
            }
            Err(e) => {
                mv.typed = p.parent.clone();
                mv.typed_error = e;
            }
        }
    } else if !p.parent_error.is_empty() {
        mv.typed = p.parent.clone();
    }
    let q = p.under_q.trim();
    if mv.parent.is_empty() && !q.is_empty() {
        let pattern = format!(
            "%{}%",
            q.replace('\\', "\\\\")
                .replace('%', "\\%")
                .replace('_', "\\_")
        );
        let found: Vec<(String, String)> = crate::timing::db(
            sqlx::query_as(
                "SELECT title, path FROM content_item
                  WHERE site_id = COALESCE($3::uuid, site_only())
                    AND trashed_at IS NULL AND title ILIKE $1 AND NOT (id = ANY($2))
                  ORDER BY (published_revision_id IS NULL), length(path), title LIMIT 8",
            )
            .bind(&pattern)
            .bind(&p.ids)
            .bind(crate::sites::current())
            .fetch_all(&s.db),
        )
        .await?;
        let total: i64 = crate::timing::db(
            sqlx::query_scalar(
                "SELECT count(*) FROM (SELECT 1 FROM content_item
                  WHERE site_id = COALESCE($3::uuid, site_only())
                    AND trashed_at IS NULL AND title ILIKE $1 AND NOT (id = ANY($2)) LIMIT 1000) m",
            )
            .bind(&pattern)
            .bind(&p.ids)
            .bind(crate::sites::current())
            .fetch_one(&s.db),
        )
        .await?;
        mv.count_line = match total {
            0 => String::new(),
            1 => "1 page matches.".into(),
            n if n <= found.len() as i64 => format!("{n} pages match."),
            n => format!(
                "{}{} pages match; the first {} are listed. Add words to narrow them.",
                fmt::num(n),
                if n >= 1000 { "+" } else { "" },
                found.len()
            ),
        };
        mv.results = found
            .into_iter()
            .map(|(t, path)| {
                let h = with(&format!("parent={}", fmt::q(&path)));
                (t, path, h)
            })
            .collect();
    }
    c.mv = Some(mv);
    Ok(())
}

/// What a bulk op did. `stayed`: the titles of the pages that stayed, when it names them.
fn notice(p: &Params, stayed: &[String]) -> Option<Notice> {
    if p.done.is_empty() {
        return None;
    }
    let ok = fmt::count(i64::from(p.ok), "item", "items");
    let mut text = match p.done.as_str() {
        "trash" => format!("Moved {ok} to the trash."),
        "archive" => format!("Archived {ok}."),
        "publish" => format!("Published {ok}."),
        "move" => format!("Moved {ok}."),
        _ => format!("Sent {ok} for review."),
    };
    if p.failed > 0 {
        let verb = match p.done.as_str() {
            "trash" => "moved to the trash",
            "archive" => "archived",
            "publish" => "published",
            "move" => "moved",
            _ => "sent for review",
        };
        let why = if p.done == "move" {
            ": the new address is taken, or it is the home page"
        } else {
            " from where they are in the workflow"
        };
        text.push_str(&format!(
            " {} could not be {verb}{why}.",
            fmt::count(i64::from(p.failed), "item", "items")
        ));
    }
    let doing = match p.done.as_str() {
        "move" => "moving",
        "trash" => "deleting",
        _ => "",
    };
    let some_stayed = p.live > 0 && !doing.is_empty();
    if some_stayed {
        let n = p.live as usize;
        let who = if stayed.len() == n {
            and(stayed)
        } else {
            fmt::count(i64::from(p.live), "item", "items")
        };
        let place = match (p.done.as_str(), n) {
            ("move", 1) => " where it is",
            ("move", _) => " where they are",
            _ => "",
        };
        let words = format!(
            "{who} stayed{place}: {doing} {} needs someone who can publish.",
            it(n)
        );
        text = if p.ok == 0 && p.failed == 0 {
            words
        } else {
            format!("{text} {words}")
        };
    }
    let (link, link_label) = if p.done == "trash" && p.ok > 0 {
        ("/admin/content/trash".to_string(), "Open Trash")
    } else {
        (String::new(), "")
    };
    Some(Notice {
        kind: if p.failed > 0 || some_stayed {
            "warning"
        } else {
            "saved"
        },
        text,
        link,
        link_label,
    })
}

/// Runs a confirmed bulk op, one item at a time, then goes back to the list.
pub async fn bulk(State(s): State<AppState>, me: Editor, body: String) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_EDIT)?;
    let f = Posted::parse(&body);
    let op = f.str("op");
    let ids: Vec<Uuid> = f
        .all("ids")
        .filter_map(|v| Uuid::parse_str(v).ok())
        .take(500)
        .collect();
    let back = Params::parse(f.str("back"));
    // Another site's items are not here to change.
    let ids = if ids.is_empty() {
        ids
    } else {
        super::only_here(&s.db, &ids).await?
    };
    if !OPS.contains(&op) || ids.is_empty() {
        return Ok(see_other(&href(&back.here())));
    }
    // `live`: refused because the page is live or scheduled and they may not publish.
    let (mut ok, mut failed) = (0u32, 0u32);
    let mut live: Vec<Uuid> = Vec::new();
    // Their ids, not their titles: the notice says only what is in the database.
    let live_part = |live: &[Uuid]| {
        let mut q = String::new();
        if !live.is_empty() {
            q.push_str(&format!("&live={}", live.len()));
        }
        if live.len() <= NAMED {
            for id in live {
                q.push_str(&format!("&stayed={id}"));
            }
        }
        q
    };
    if op == "move" {
        let parent = f.str("parent").trim().to_string();
        match crate::content::page::move_items(&s.db, &me.actor, &ids, &parent).await {
            Ok(moved) => {
                for m in moved {
                    if m.error.is_empty() {
                        ok += 1;
                    } else if m.needs_publish {
                        live.push(m.id);
                    } else {
                        failed += 1;
                    }
                }
            }
            Err(e) if e.status == axum::http::StatusCode::UNPROCESSABLE_ENTITY => {
                // A bad address: the dialog again, with the problem.
                let mut q = back.here();
                if !q.is_empty() {
                    q.push('&');
                }
                q.push_str("confirm=move");
                for id in &ids {
                    q.push_str(&format!("&ids={id}"));
                }
                q.push_str(&format!(
                    "&parent={}&parent_error={}",
                    fmt::q(&parent),
                    fmt::q(
                        &e.errors
                            .first()
                            .map(|x| x.message.clone())
                            .unwrap_or(e.title)
                    )
                ));
                return Ok(see_other(&href(&q)));
            }
            Err(e) => return Err(e.into()),
        }
        let here = back.here();
        let sep = if here.is_empty() { "" } else { "&" };
        return Ok(see_other(&href(&format!(
            "{here}{sep}done=move&ok={ok}&failed={failed}{}",
            live_part(&live)
        ))));
    }
    for id in ids {
        let done = match op {
            "trash" => items::trash(&s.db, &me.actor, id)
                .await
                .map(|(_, purge)| purge),
            _ => {
                let action = match op {
                    "publish" => Action::Publish,
                    "archive" => Action::Archive,
                    _ => Action::Submit,
                };
                items::transition(&s.db, &me.actor, id, TransitionInput::action(action))
                    .await
                    .map(|(_, purge)| purge)
            }
        };
        match done {
            Ok(purge) => {
                purge.send();
                ok += 1;
            }
            // They may edit (asked above), so what is missing is the right to publish.
            Err(e) if op == "trash" && e.status == StatusCode::FORBIDDEN => live.push(id),
            Err(_) => failed += 1,
        }
    }
    let here = back.here();
    let sep = if here.is_empty() { "" } else { "&" };
    Ok(see_other(&href(&format!(
        "{here}{sep}done={op}&ok={ok}&failed={failed}{}",
        live_part(&live)
    ))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn params_round_trip() {
        let p = Params::parse("status=draft&type=news&author=me&updated=week&cursor=1_ab&page=3");
        assert_eq!(p.filters(), "status=draft&type=news&author=me&updated=week");
        assert_eq!(
            p.here(),
            "status=draft&type=news&author=me&updated=week&cursor=1_ab&page=3"
        );
        assert_eq!(
            p.filters_with("status", ""),
            "type=news&author=me&updated=week"
        );
        assert_eq!(p.in_use(), 4);
        let bad = Params::parse("status=nope&type=Bad%20Type&author=x&page=9");
        assert_eq!(bad.filters(), "");
        assert_eq!(bad.page, 1, "no cursor means the first page");
    }
}
