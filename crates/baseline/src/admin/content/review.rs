//! C14 review queue: everything waiting on a decision, yours first.
//!
//! Three lists under one address, chosen with `?show=`: `you` (the first), `others` and
//! `decided`. What is in each, and who asked, comes from `content::review`.
//!
//! A row has one Actions menu (rule 6): "See changes" opens C12 comparing what visitors see with
//! the revision in review, then the moves the viewer may make from the item's state, by the
//! workflow's own names and in its order. A move is a post to
//! `/admin/content/review-queue/{id}/moves/{move}` and goes through `items::transition`, as the
//! editor's moves do. Left out of the menu: a move that needs a date (Schedule stays in the
//! editor). A move that takes the item off the site (Archive) asks first, with the X04 dialog
//! (`?confirm=<id>&move=<move>` draws it).

use super::form::pairs;
use super::{AdminResult, Editor, fmt, get_here, render_page, see_other, shell, site};
use crate::AppState;
use crate::content::items::{self, ItemView, TransitionInput};
use crate::content::review::{self, PAGE_SIZE, Queue, Show};
use crate::content::workflow::{Action, Status};
use crate::content::workflows::{Move, Mover};
use askama::Template;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::Response;
use baseline_ui::{ActionItem, Chip, PageLink, Section, Shell};
use chrono::Utc;
use uuid::Uuid;

const BASE: &str = "/admin/content/review-queue";

/// The queue's own query: which list and page, what a move just did, and an open confirm.
#[derive(Default)]
struct Params {
    show: Show,
    page: i64,
    /// After a move: the status the item went to.
    done: String,
    /// After a move that was not made: `gone`, `incomplete` or `problems`.
    failed: String,
    /// The item `done`, `failed` or `confirm` is about.
    item: Option<Uuid>,
    /// `failed=problems`: how many.
    n: u32,
    /// `confirm=<item>` with `move=<move>`: ask before this move.
    confirm: Option<Uuid>,
    mv: String,
}

impl Params {
    fn parse(q: &str) -> Self {
        let mut p = Params {
            page: 1,
            ..Default::default()
        };
        for (k, v) in pairs(q) {
            match k.as_str() {
                "show" => p.show = Show::parse(&v),
                "page" => p.page = v.parse().unwrap_or(1).clamp(1, 100_000),
                "done" if Status::parse(&v).is_some() => p.done = v,
                "failed" if ["gone", "incomplete", "problems"].contains(&v.as_str()) => {
                    p.failed = v
                }
                "item" => p.item = Uuid::parse_str(&v).ok(),
                "n" => p.n = v.parse().unwrap_or(0),
                "confirm" => p.confirm = Uuid::parse_str(&v).ok(),
                "move" => p.mv = v,
                _ => {}
            }
        }
        p
    }
}

/// `?show=others&page=2`: a list and a page of it.
fn href(show: Show, page: i64) -> String {
    if page > 1 {
        format!("{BASE}?show={}&page={page}", show.as_str())
    } else {
        format!("{BASE}?show={}", show.as_str())
    }
}

/// A move as the address names it: the workflow's move, or the v1 action for an item whose
/// workflow has no state of its shape.
fn key(m: &Move) -> String {
    match (m.id, m.action) {
        (Some(id), _) => id.to_string(),
        (None, Some(a)) => a.as_str().to_owned(),
        (None, None) => String::new(),
    }
}

/// Whether the queue offers the move: every one but those that need more than a click to make
/// (a schedule needs its date, which the editor asks for), and taking down the live page under
/// the revision in review, which decides nothing about the review (page settings offers it).
fn offered(m: &Move) -> bool {
    m.status != Status::Scheduled && m.action != Some(Action::Unpublish) && !key(m).is_empty()
}

/// A move that takes the item off the site, or out of the way: asked about first, and red.
fn asks_first(m: &Move) -> bool {
    m.status == Status::Archived
}

fn icon(m: &Move) -> &'static str {
    match m.status {
        Status::Published => "check",
        Status::Draft => "message-square-text",
        Status::Archived => "archive",
        Status::InReview | Status::Scheduled => "arrow-right",
    }
}

fn title_of(t: &str) -> String {
    if t.trim().is_empty() {
        "Untitled".to_owned()
    } else {
        t.to_owned()
    }
}

/// `fmt::ago` as it reads in a sentence: "Waiting since yesterday", "Waiting since Dec 1".
fn in_words(ago: &str) -> String {
    match ago {
        "Yesterday" => "yesterday".to_owned(),
        "Just now" => "just now".to_owned(),
        other => other.to_owned(),
    }
}

pub struct Row {
    pub title: String,
    /// The item, in the editor.
    pub href: String,
    pub kind: String,
    /// Who asked for the review, or who decided.
    pub who: String,
    pub agent: bool,
    /// "2 hr ago", and the same after "Waiting since" or "Decided".
    pub when: String,
    pub when_words: String,
    /// What changed, or what was decided.
    pub line: String,
    pub actions: Vec<ActionItem>,
}

pub struct Notice {
    pub kind: &'static str,
    pub text: String,
    pub link: String,
    pub link_label: &'static str,
}

/// X04, before a move that takes the item off the site.
pub struct Confirm {
    pub title: String,
    pub lead: String,
    pub button: String,
    pub action: String,
    pub cancel: String,
}

#[derive(Template)]
#[template(path = "admin/content/review_queue.html")]
struct QueuePage {
    shell: Shell,
    chips: Vec<Chip>,
    /// `you`, `others` or `decided`.
    show: &'static str,
    rows: Vec<Row>,
    /// What the table is, for people who cannot see it.
    caption: &'static str,
    /// The empty list's words.
    empty_title: &'static str,
    empty_help: String,
    summary: String,
    pages: Vec<PageLink>,
    next_href: String,
    prev_href: String,
    notice: Option<Notice>,
    confirm: Option<Confirm>,
}

/// The pager's page links: up to five around the page shown when the last page is known, else
/// the first and this one.
fn page_links(show: Show, page: i64, last: Option<i64>) -> Vec<PageLink> {
    let link = |n: i64| PageLink {
        number: n as u32,
        href: href(show, n),
        current: n == page,
        wide_only: (n - page).abs() > 1,
    };
    match last {
        Some(last) => {
            let lo = (page - 2).max(1);
            let hi = (lo + 4).min(last);
            (lo..=hi).map(link).collect()
        }
        None if page > 1 => vec![link(1), link(page)],
        None => vec![link(page)],
    }
}

fn notice(p: &Params, title: &str) -> Option<Notice> {
    let id = p.item?;
    let title = title_of(title);
    let open = format!("/admin/content/{id}");
    let said = |kind, text: String| Notice {
        kind,
        text,
        link: String::new(),
        link_label: "",
    };
    match (p.done.as_str(), p.failed.as_str()) {
        ("published", _) => Some(said(
            "saved",
            format!("Published \u{201c}{title}\u{201d}. Visitors see it now."),
        )),
        ("draft", _) => Some(said(
            "saved",
            format!("Sent \u{201c}{title}\u{201d} back. It is a draft again."),
        )),
        ("archived", _) => Some(said("saved", format!("Archived \u{201c}{title}\u{201d}."))),
        ("in_review", _) => Some(said(
            "saved",
            format!("Moved \u{201c}{title}\u{201d} on. It is still in review."),
        )),
        (_, "gone") => Some(said(
            "warning",
            format!(
                "\u{201c}{title}\u{201d} is not waiting where it was, so nothing was changed. Someone may have decided already."
            ),
        )),
        (_, "problems") => Some(Notice {
            kind: "failed",
            text: format!(
                "\u{201c}{title}\u{201d} was not published. It has {}: fix {} first.",
                fmt::count(
                    i64::from(p.n.max(1)),
                    "accessibility problem",
                    "accessibility problems"
                ),
                if p.n > 1 { "them" } else { "it" }
            ),
            link: format!("{open}#checks"),
            link_label: "Open the item",
        }),
        (_, "incomplete") => Some(Notice {
            kind: "failed",
            text: format!(
                "\u{201c}{title}\u{201d} was not published. Some required fields are empty: fill them in first."
            ),
            link: open,
            link_label: "Open the item",
        }),
        _ => None,
    }
}

/// The move `mv` names, if the item is still in review and the queue offers it.
fn find_move<'a>(item: &'a ItemView, mv: &str) -> Option<&'a Move> {
    if item.status != Status::InReview.as_str() || item.trashed_at.is_some() {
        return None;
    }
    item.moves.iter().find(|m| offered(m) && key(m) == mv)
}

pub async fn page(
    State(s): State<AppState>,
    me: Editor,
    RawQuery(q): RawQuery,
) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_VIEW)?;
    let p = Params::parse(q.as_deref().unwrap_or(""));
    let (site, queue) = tokio::try_join!(async { site(&s.db).await }, async {
        Ok(review::queue(&s.db, &me.actor, p.show, p.page).await?)
    },)?;
    let Queue {
        you,
        others,
        page,
        waiting,
        decided,
        more,
    } = queue;

    let now = Utc::now();
    let here = href(p.show, page);

    let mut rows: Vec<Row> = waiting
        .iter()
        .map(|w| {
            let title = title_of(&w.title);
            let mut actions = vec![ActionItem::link(
                "See changes",
                "eye",
                &format!("/admin/content/{}/revisions", w.id),
            )];
            actions.extend(w.moves.iter().filter(|m| offered(m)).map(|m| {
                if asks_first(m) {
                    ActionItem::link(
                        &m.name,
                        icon(m),
                        &format!("{here}&confirm={}&move={}", w.id, fmt::q(&key(m))),
                    )
                    .danger()
                } else {
                    ActionItem::post(
                        &m.name,
                        icon(m),
                        &format!(
                            "{BASE}/{}/moves/{}?show={}&page={page}",
                            w.id,
                            fmt::q(&key(m)),
                            p.show.as_str()
                        ),
                    )
                }
            }));
            let when = fmt::ago(w.asked_at, now);
            Row {
                href: format!("/admin/content/{}/edit", w.id),
                title,
                kind: w.type_label.clone(),
                who: fmt::name_or_removed(&w.asked_by.name),
                agent: w.asked_by.agent,
                when_words: in_words(&when),
                when,
                line: w.changed.clone(),
                actions,
            }
        })
        .collect();
    rows.extend(decided.iter().map(|d| {
        let when = fmt::ago(d.at, now);
        Row {
            href: format!("/admin/content/{}/edit", d.item_id),
            title: title_of(&d.title),
            kind: d.type_label.clone(),
            who: fmt::name_or_removed(&d.by.name),
            agent: d.by.agent,
            when_words: in_words(&when),
            when,
            line: d.decision.clone(),
            actions: Vec::new(),
        }
    }));

    let chips = vec![
        Chip::new(
            "Waiting on you",
            &fmt::num(you),
            &href(Show::You, 1),
            p.show == Show::You,
        ),
        Chip::new(
            "Waiting on others",
            &fmt::num(others),
            &href(Show::Others, 1),
            p.show == Show::Others,
        ),
        Chip::new(
            "Recently decided",
            "",
            &href(Show::Decided, 1),
            p.show == Show::Decided,
        ),
    ];

    // "26–50 of 962" for a list whose length is known; a page of decisions says its own rows.
    let total = match p.show {
        Show::You => Some(you),
        Show::Others => Some(others),
        Show::Decided => None,
    };
    let start = (page - 1) * PAGE_SIZE + 1;
    let end = start + rows.len() as i64 - 1;
    let one_page = page == 1 && !more;
    let summary = match total {
        _ if rows.is_empty() || one_page => String::new(),
        Some(t) => format!("{}–{} of {}", fmt::num(start), fmt::num(end), fmt::num(t)),
        None => format!("{}–{}", fmt::num(start), fmt::num(end)),
    };
    let pages = if one_page {
        Vec::new()
    } else {
        page_links(p.show, page, total.map(review::pages_of))
    };

    let (caption, empty_title, empty_help) = match p.show {
        Show::You => (
            "Items waiting on you, most recently sent for review first",
            "Nothing is waiting on you.",
            match others {
                0 => {
                    "Items sent for review that you can approve or send back show here.".to_owned()
                }
                1 => "1 item is waiting on others. Items you can approve or send back show here."
                    .to_owned(),
                n => format!(
                    "{} items are waiting on others. Items you can approve or send back show here.",
                    fmt::num(n)
                ),
            },
        ),
        Show::Others => (
            "Items waiting on others, most recently sent for review first",
            "Nothing is waiting on others.",
            "Items you sent for review, and items only someone else can decide on, show here."
                .to_owned(),
        ),
        Show::Decided => (
            "Decisions in the last 30 days, newest first",
            "Nothing was decided in the last 30 days.",
            "Items approved, sent back or moved on from review show here for 30 days.".to_owned(),
        ),
    };

    // An X04 before a move that takes the item off the site.
    let about = match p.confirm {
        Some(id) => {
            let mut c = s.db.acquire().await?;
            get_here(&mut c, &me.actor, id).await.ok()
        }
        None => None,
    };
    let confirm = about.as_ref().and_then(|item| {
        let m = find_move(item, &p.mv).filter(|m| asks_first(m))?;
        let title = title_of(&item.title);
        Some(Confirm {
            title: format!("{} \u{201c}{title}\u{201d}?", m.name),
            lead: if item.published_revision.is_some() {
                format!(
                    "It leaves {} now and moves to {}. Every revision is kept.",
                    site.host, m.to_name
                )
            } else {
                format!(
                    "It leaves the review queue and moves to {}. Every revision is kept.",
                    m.to_name
                )
            },
            button: m.name.clone(),
            action: format!(
                "{BASE}/{}/moves/{}?show={}&page={page}",
                item.id,
                fmt::q(&key(m)),
                p.show.as_str()
            ),
            cancel: here.clone(),
        })
    });
    let notice = match p.item {
        Some(id) if !p.done.is_empty() || !p.failed.is_empty() => {
            match review::title(&s.db, &me.actor, id).await {
                Ok(title) => notice(&p, &title),
                Err(e) if e.status == StatusCode::NOT_FOUND => None,
                Err(e) => return Err(e.into()),
            }
        }
        _ => None,
    };

    render_page(&QueuePage {
        shell: shell(&site, &me, Section::Content, "Review queue"),
        chips,
        show: p.show.as_str(),
        rows,
        caption,
        empty_title,
        empty_help,
        summary,
        next_href: if more {
            href(p.show, page + 1)
        } else {
            String::new()
        },
        prev_href: if page > 1 {
            href(p.show, page - 1)
        } else {
            String::new()
        },
        pages,
        notice,
        confirm,
    })
}

/// Makes a move from the queue: the one named, if the item is still where the queue showed it.
/// The move itself is `items::transition`, as everywhere: its permission and the workflow's
/// roles are checked there, and it writes the audit entry notifications are made from.
pub async fn decide(
    State(s): State<AppState>,
    me: Editor,
    Path((id, mv)): Path<(Uuid, String)>,
    RawQuery(q): RawQuery,
) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_VIEW)?;
    let p = Params::parse(q.as_deref().unwrap_or(""));
    let back = |what: &str| see_other(&format!("{}&{what}&item={id}", href(p.show, p.page)));
    let item = {
        let mut c = s.db.acquire().await?;
        get_here(&mut c, &me.actor, id).await?
    };
    // Decided already, or moved on: say so rather than make some other move from where it is now.
    let Some(m) = find_move(&item, &mv).cloned() else {
        return Ok(back("failed=gone"));
    };
    // Who may make it is `items::transition`'s to say, and it will. Asked here as well, with
    // its own check, so nobody is told about a page's problems in place of "you may not".
    {
        let mut c = s.db.acquire().await?;
        Mover::default().check(&mut c, &me.actor, &m).await?;
    }
    // What goes live is checked first, as the editor's Publish does (C16).
    if m.status == Status::Published {
        let n = super::edit::problems(&s, &me, id).await?;
        if n > 0 {
            return Ok(back(&format!("failed=problems&n={n}")));
        }
    }
    let input = TransitionInput {
        action: m.action,
        to: m.to,
        ..TransitionInput::default()
    };
    match items::transition(&s.db, &me.actor, id, input).await {
        Ok((v, purge)) => {
            purge.send();
            Ok(back(&format!("done={}", v.status)))
        }
        Err(e) if e.status == StatusCode::UNPROCESSABLE_ENTITY => Ok(back("failed=incomplete")),
        Err(e) if e.status == StatusCode::CONFLICT => Ok(back("failed=gone")),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_and_words() {
        assert_eq!(href(Show::You, 1), "/admin/content/review-queue?show=you");
        assert_eq!(
            href(Show::Decided, 3),
            "/admin/content/review-queue?show=decided&page=3"
        );
        let p = Params::parse("show=others&page=2&done=published&item=nope&failed=other");
        assert_eq!((p.show, p.page), (Show::Others, 2));
        assert_eq!(p.done, "published");
        assert!(p.item.is_none() && p.failed.is_empty());
        assert_eq!(Params::parse("page=0&done=x").page, 1);
        assert_eq!(in_words("Yesterday"), "yesterday");
        assert_eq!(in_words("Dec 1"), "Dec 1");
        assert_eq!(in_words("2 hr ago"), "2 hr ago");
        // Five page links around the page shown; without a total, the first and this one.
        let n = |v: Vec<PageLink>| v.iter().map(|l| l.number).collect::<Vec<_>>();
        assert_eq!(n(page_links(Show::You, 1, Some(39))), [1, 2, 3, 4, 5]);
        assert_eq!(n(page_links(Show::You, 39, Some(39))), [37, 38, 39]);
        assert_eq!(n(page_links(Show::Decided, 4, None)), [1, 4]);
        assert_eq!(n(page_links(Show::Decided, 1, None)), [1]);
    }
}
