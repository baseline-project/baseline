//! C01 content list, C02 phone filter sheet, C03 bulk actions and their X04 confirm.
//!
//! The list is one GET form: ticking rows shows the bulk bar (CSS `:has`), and a bar button
//! submits the form back here with `confirm=<op>`, which draws the X04 dialog over the list.
//! The dialog posts to `/admin/content/bulk`, which runs the op one item at a time through the
//! transitions API and redirects back with what happened.

use super::form::{Posted, pairs};
use super::{AdminResult, Editor, Site, fmt, render_page, see_other, shell, site};
use crate::AppState;
use crate::content::items::{self, ListQuery, TransitionInput};
use crate::content::workflow::Action;
use crate::content::{Problem, types};
use askama::Template;
use axum::extract::{RawQuery, State};
use axum::response::Response;
use baseline_ui::{Chip, Choice, PageLink, Section, Shell};
use chrono::{Duration, Utc};
use serde_json::Value;
use std::collections::HashMap;
use uuid::Uuid;

const PAGE_SIZE: i64 = 25;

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
                "type" if crate::content::schema::valid_machine_name(&v) => p.type_name = v,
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
    pub status_label: &'static str,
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
}

pub struct Notice {
    pub kind: &'static str,
    pub text: String,
    pub link: String,
    pub link_label: &'static str,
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
}

pub async fn page(
    State(s): State<AppState>,
    me: Editor,
    RawQuery(q): RawQuery,
) -> AdminResult<Response> {
    me.need(crate::auth::permissions::CONTENT_VIEW)?;
    let p = Params::parse(q.as_deref().unwrap_or(""));
    let site = site(&s.db).await?;
    render(&s, &site, me, &p).await
}

async fn render(s: &AppState, site: &Site, me: Editor, p: &Params) -> AdminResult<Response> {
    let now = Utc::now();
    let query = ListQuery {
        status: (!p.status.is_empty()).then(|| p.status.clone()),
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
    let (list, counts, ctypes) = tokio::try_join!(
        items::list(&s.db, &me.actor, &query),
        items::counts(&s.db, &me.actor),
        async {
            let mut c = s.db.acquire().await.map_err(Problem::from)?;
            types::content_types(&mut c).await
        }
    )?;
    let mut ids: Vec<Uuid> = list.items.iter().map(|r| r.created_by).collect();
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
        .map(|r| Row {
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
            status: fmt::status_kind(&r.status),
            status_label: fmt::status_label(&r.status),
            author: names.name(r.created_by),
            author_agent: names.agent(r.created_by),
            updated: fmt::ago(r.updated_at, now),
            checked: selected.contains(&r.id),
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
        p.status.is_empty(),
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
            p.status == *st,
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
    let current = |opts: &[FilterOption]| {
        opts.iter()
            .skip(1)
            .find(|o| o.current)
            .map_or(String::new(), |o| o.label.clone())
    };
    let filters = vec![
        Filter {
            label: "Type",
            current: current(&type_opts),
            options: type_opts,
        },
        Filter {
            label: "Author",
            current: current(&author_opts),
            options: author_opts,
        },
        Filter {
            label: "Updated",
            current: current(&updated_opts),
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
    if let Some(c) = confirm.as_mut()
        && c.op == "move"
    {
        move_view(s, p, c).await?;
    }
    let notice = notice(p);

    render_page(&ListPage {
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
        can_edit: me.can(crate::auth::permissions::CONTENT_EDIT),
        can_publish: me.can(crate::auth::permissions::CONTENT_PUBLISH),
    })
}

fn confirm(site: &Site, p: &Params, rows: &[Row]) -> Option<Confirm> {
    let n = p.ids.len() as i64;
    let items = fmt::count(n, "item", "items");
    let these = if n == 1 {
        "This item".to_string()
    } else {
        format!("These {n} items")
    };
    let titles: Vec<String> = rows
        .iter()
        .filter(|r| r.checked)
        .map(|r| r.title.clone())
        .collect();
    let (title, lead, after, button, danger) = match p.confirm.as_str() {
        "trash" => (
            format!("Delete {items}?"),
            format!("{these} leave {} now:", site.host),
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
        ids: p.ids.iter().map(Uuid::to_string).collect(),
        back: p.here(),
        cancel: href(&cancel),
        mv: None,
    })
}

/// Fills in C03 Move's dialog: the items' titles and addresses, the place chosen (or the
/// picker's results), and the new addresses.
async fn move_view(s: &AppState, p: &Params, c: &mut Confirm) -> AdminResult<()> {
    let items: Vec<(Uuid, String, String)> = crate::timing::db(
        sqlx::query_as(
            "SELECT id, title, path FROM content_item WHERE id = ANY($1) ORDER BY title",
        )
        .bind(&p.ids)
        .fetch_all(&s.db),
    )
    .await?;
    if let [(_, title, _)] = items.as_slice() {
        c.title = format!("Move \u{201c}{title}\u{201d}?");
        c.button = "Move page".into();
    } else {
        c.title = format!("Move {} pages?", items.len());
        c.button = format!("Move {} pages", items.len());
    }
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
    };
    if !p.parent.is_empty() && p.parent_error.is_empty() {
        match crate::content::path::normalise(&p.parent) {
            Ok(parent) => {
                let title: Option<String> = crate::timing::db(
                    sqlx::query_scalar(
                        "SELECT title FROM content_item WHERE path = $1 AND trashed_at IS NULL LIMIT 1",
                    )
                    .bind(&parent)
                    .fetch_optional(&s.db),
                )
                .await?;
                mv.parent_title = if parent == "/" {
                    "Top level".into()
                } else {
                    title.unwrap_or_else(|| "An address of its own".into())
                };
                for (_, title, path) in &items {
                    if let Some(to) = crate::content::page::moved_path(path, &parent) {
                        mv.moves.push((title.clone(), to, path.clone()));
                    }
                }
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
                  WHERE trashed_at IS NULL AND title ILIKE $1 AND NOT (id = ANY($2))
                  ORDER BY (published_revision_id IS NULL), length(path), title LIMIT 8",
            )
            .bind(&pattern)
            .bind(&p.ids)
            .fetch_all(&s.db),
        )
        .await?;
        let total: i64 = crate::timing::db(
            sqlx::query_scalar(
                "SELECT count(*) FROM (SELECT 1 FROM content_item
                  WHERE trashed_at IS NULL AND title ILIKE $1 AND NOT (id = ANY($2)) LIMIT 1000) m",
            )
            .bind(&pattern)
            .bind(&p.ids)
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

fn notice(p: &Params) -> Option<Notice> {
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
    let (link, link_label) = if p.done == "trash" && p.ok > 0 {
        ("/admin/content/trash".to_string(), "Open Trash")
    } else {
        (String::new(), "")
    };
    Some(Notice {
        kind: if p.failed > 0 { "warning" } else { "saved" },
        text,
        link,
        link_label,
    })
}

/// Runs a confirmed bulk op, one item at a time, then goes back to the list.
pub async fn bulk(State(s): State<AppState>, me: Editor, body: String) -> AdminResult<Response> {
    me.need(crate::auth::permissions::CONTENT_EDIT)?;
    let f = Posted::parse(&body);
    let op = f.str("op");
    let ids: Vec<Uuid> = f
        .all("ids")
        .filter_map(|v| Uuid::parse_str(v).ok())
        .take(500)
        .collect();
    let back = Params::parse(f.str("back"));
    if !OPS.contains(&op) || ids.is_empty() {
        return Ok(see_other(&href(&back.here())));
    }
    let (mut ok, mut failed) = (0u32, 0u32);
    if op == "move" {
        let parent = f.str("parent").trim().to_string();
        match crate::content::page::move_items(&s.db, &me.actor, &ids, &parent).await {
            Ok(moved) => {
                for m in moved {
                    if m.error.is_empty() {
                        ok += 1;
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
            "{here}{sep}done=move&ok={ok}&failed={failed}"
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
                items::transition(
                    &s.db,
                    &me.actor,
                    id,
                    TransitionInput {
                        action,
                        publish_at: None,
                        message: String::new(),
                    },
                )
                .await
                .map(|(_, purge)| purge)
            }
        };
        match done {
            Ok(purge) => {
                purge.send();
                ok += 1;
            }
            Err(_) => failed += 1,
        }
    }
    let here = back.here();
    let sep = if here.is_empty() { "" } else { "&" };
    Ok(see_other(&href(&format!(
        "{here}{sep}done={op}&ok={ok}&failed={failed}"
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
