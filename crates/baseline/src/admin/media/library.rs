//! M01 the library: a grid or a list, filtered by kind, use and collection, searched by file
//! name and alt text. Phones get one "Filters" button and the full-screen sheet (C02's pattern).
//! X02 when the library is empty.
//!
//! The list view has checkboxes and C03's selection bar: "Add to a collection" and, when the list
//! is one collection's, "Take out of <collection>". Each submits the list back here with
//! `confirm=add|remove`, which draws its dialog over the list; the dialog posts to
//! `/admin/media/collections/items` (`super::collections::items`).

use super::{Me, PageResult, count, enc, html, kind_words, shell, thousands, tile};
use crate::AppState;
use crate::media::{self, Kind, ListQuery, Usage};
use askama::Template;
use axum::extract::{RawQuery, State};
use axum::http::StatusCode;
use baseline_ui::{Chip, Choice, PageLink, Shell};
use uuid::Uuid;

#[derive(Default)]
pub struct Params {
    kind: String,
    usage: String,
    q: String,
    view: String,
    page: u32,
    done: String,
    n: String,
    name: String,
    collection: String,
    /// `add` or `remove`: the selection bar's dialog.
    confirm: String,
    ids: Vec<Uuid>,
    /// A refused change, shown in the dialog.
    error: String,
}

impl Params {
    fn parse(raw: Option<&str>) -> Self {
        let mut p = Params::default();
        for (k, v) in url::form_urlencoded::parse(raw.unwrap_or("").as_bytes()) {
            let v = v.into_owned();
            match k.as_ref() {
                "kind" => p.kind = v,
                "use" => p.usage = v,
                "q" => p.q = v,
                "view" => p.view = v,
                "page" => p.page = v.parse().unwrap_or(0),
                "done" => p.done = v,
                "n" => p.n = v,
                "name" => p.name = v,
                "collection" => p.collection = v,
                "confirm" if v == "add" || v == "remove" => p.confirm = v,
                "ids" => p.ids.extend(Uuid::parse_str(&v).ok()),
                "error" => p.error = v,
                _ => {}
            }
        }
        p
    }
}

/// The selection bar's dialog: add the chosen files to a collection, or take them out of the
/// one the list shows.
pub struct Confirm {
    pub add: bool,
    pub title: String,
    pub lead: String,
    pub ids: Vec<String>,
    /// For "add": the collections this person can add to.
    pub targets: Vec<Choice>,
    /// For "remove": the collection.
    pub collection: String,
    pub back: String,
    pub cancel: String,
    pub error: String,
}

pub struct Notice {
    pub kind: &'static str,
    pub text: String,
}

#[derive(Template)]
#[template(path = "admin/media/library.html")]
struct LibraryPage {
    shell: Shell,
    can_upload: bool,
    notice: Option<Notice>,
    chips: Vec<Chip>,
    q: String,
    kind: String,
    usage: String,
    list_view: bool,
    grid_href: String,
    list_href: String,
    use_options: Vec<Choice>,
    tiles: Vec<super::Tile>,
    summary: String,
    pages: Vec<PageLink>,
    next_href: String,
    empty_library: bool,
    clear_href: String,
    summary_m: String,
    active: usize,
    kind_choices: Vec<Choice>,
    use_choices: Vec<Choice>,
    accepted: String,
    limit: String,
    collection: String,
    collection_name: String,
    coll_options: Vec<Choice>,
    coll_choices: Vec<Choice>,
    /// The list view's checkboxes and selection bar.
    can_bulk: bool,
    confirm: Option<Confirm>,
}

/// `/admin/media?…` from the parts that are set.
fn href(coll: &str, kind: &str, usage: &str, q: &str, view: &str, page: u32) -> String {
    let mut parts = Vec::new();
    if !coll.is_empty() {
        parts.push(format!("collection={}", enc(coll)));
    }
    if !kind.is_empty() {
        parts.push(format!("kind={}", enc(kind)));
    }
    if !usage.is_empty() {
        parts.push(format!("use={}", enc(usage)));
    }
    if !q.is_empty() {
        parts.push(format!("q={}", enc(q)));
    }
    if view == "list" {
        parts.push("view=list".into());
    }
    if page > 1 {
        parts.push(format!("page={page}"));
    }
    if parts.is_empty() {
        "/admin/media".into()
    } else {
        format!("/admin/media?{}", parts.join("&"))
    }
}

/// For other screens: the library with these filters.
pub fn library_href(coll: &str, kind: &str, usage: &str, q: &str, view: &str, page: u32) -> String {
    href(coll, kind, usage, q, view, page)
}

fn use_label(u: Option<Usage>) -> &'static str {
    match u {
        None => "Any use",
        Some(Usage::Used) => "In use",
        Some(Usage::Unused) => "Not used anywhere",
        Some(Usage::NoAlt) => "Missing alt text",
    }
}

pub async fn page(State(s): State<AppState>, me: Me, RawQuery(raw): RawQuery) -> PageResult {
    let p = Params::parse(raw.as_deref());
    let kind = Kind::parse(&p.kind);
    let usage = Usage::parse(&p.usage);
    let q = p.q.trim().to_string();
    let view = if p.view == "list" { "list" } else { "grid" };
    let kind_s = kind.map_or("", Kind::as_str);
    let use_s = usage.map_or("", Usage::as_str);
    let collections = media::collections::list(&s.db, &me.actor).await?;
    let current = Uuid::parse_str(&p.collection)
        .ok()
        .and_then(|id| collections.iter().find(|c| c.id == id));
    let coll_s = current.map_or(String::new(), |c| c.id.to_string());
    let coll_s = coll_s.as_str();
    let lq = ListQuery {
        kind,
        usage,
        q: q.clone(),
        collection: current.map(|c| c.id),
        page: p.page.max(1),
        per_page: 18,
    };
    let (shell, page) = tokio::join!(
        shell(&s, &me, Vec::new()),
        media::list(&s.db, &me.actor, &lq)
    );
    let page = page?;
    let href = |kind: &str, usage: &str, q: &str, view: &str, page: u32| {
        href(coll_s, kind, usage, q, view, page)
    };
    let c = &page.counts;

    let mut chips = vec![Chip::new(
        "All",
        &thousands(c.all),
        &href("", "", &q, view, 1),
        kind.is_none() && usage.is_none(),
    )];
    for k in Kind::ALL {
        if k == Kind::Audio && c.audio == 0 && kind != Some(Kind::Audio) {
            continue;
        }
        chips.push(Chip::new(
            k.plural(),
            &thousands(c.of(k)),
            &href(k.as_str(), "", &q, view, 1),
            kind == Some(k) && usage.is_none(),
        ));
    }
    for (u, n) in [(Usage::Unused, c.unused), (Usage::NoAlt, c.no_alt)] {
        chips.push(Chip::new(
            use_label(Some(u)),
            &thousands(n),
            &href("", u.as_str(), &q, view, 1),
            usage == Some(u) && kind.is_none(),
        ));
    }
    let use_options: Vec<Choice> = [
        None,
        Some(Usage::Used),
        Some(Usage::Unused),
        Some(Usage::NoAlt),
    ]
    .into_iter()
    .map(|u| Choice::new(u.map_or("", Usage::as_str), use_label(u), "", u == usage))
    .collect();
    let mut kind_choices = vec![Choice::new(
        "",
        "All media",
        &thousands(c.all),
        kind.is_none(),
    )];
    kind_choices.extend(
        Kind::ALL
            .into_iter()
            .map(|k| Choice::new(k.as_str(), k.plural(), &thousands(c.of(k)), kind == Some(k))),
    );
    let use_choices: Vec<Choice> = [
        (None, String::new()),
        (Some(Usage::Used), thousands(c.all - c.unused)),
        (Some(Usage::Unused), thousands(c.unused)),
        (Some(Usage::NoAlt), thousands(c.no_alt)),
    ]
    .into_iter()
    .map(|(u, n)| Choice::new(u.map_or("", Usage::as_str), use_label(u), &n, u == usage))
    .collect();

    let per = i64::from(page.per_page);
    let last = ((page.total + per - 1) / per).max(1) as u32;
    let cur = page.page.min(last);
    let from = i64::from(cur - 1) * per + 1;
    let to = (from + per - 1).min(page.total);
    let summary = if page.total == 0 {
        "No files".to_string()
    } else {
        format!(
            "{}–{} of {}",
            thousands(from),
            thousands(to),
            thousands(page.total)
        )
    };
    let lo = cur.saturating_sub(2).max(1);
    let hi = (cur + 2).min(last);
    let pages: Vec<PageLink> = if last > 1 {
        (lo..=hi)
            .map(|n| PageLink {
                number: n,
                href: href(kind_s, use_s, &q, view, n),
                current: n == cur,
                wide_only: n.abs_diff(cur) == 2,
            })
            .collect()
    } else {
        Vec::new()
    };
    let next_href = if cur < last {
        href(kind_s, use_s, &q, view, cur + 1)
    } else {
        String::new()
    };
    let active =
        usize::from(kind.is_some()) + usize::from(usage.is_some()) + usize::from(current.is_some());
    let mut summary_m = match (kind, usage) {
        (None, None) => "All media".to_string(),
        (k, None) => kind_words(k).to_string(),
        (None, u) => use_label(u).to_string(),
        (k, u) => format!("{}, {}", kind_words(k), use_label(u).to_lowercase()),
    };
    if let Some(c) = current {
        summary_m.push_str(&format!(" in {}", c.name));
    }
    summary_m.push_str(&format!(", {}", count(page.total, "file", "files")));

    let notice = match p.done.as_str() {
        "upload" => {
            let n: i64 = p.n.parse().unwrap_or(0);
            Some(Notice {
                kind: "saved",
                text: format!("Added {}.", count(n, "file", "files")),
            })
        }
        "added" | "removed" => {
            let n: i64 = p.n.parse().unwrap_or(0);
            Some(Notice {
                kind: "saved",
                text: if p.done == "added" {
                    format!("Added {} to {}.", count(n, "file", "files"), p.name)
                } else {
                    format!("Took {} out of {}.", count(n, "file", "files"), p.name)
                },
            })
        }
        "delete" => Some(Notice {
            kind: "saved",
            text: if p.name.is_empty() {
                "Deleted.".into()
            } else {
                format!("Deleted {}.", p.name)
            },
        }),
        _ => None,
    };

    let tiles: Vec<super::Tile> = page
        .items
        .iter()
        .map(|m| {
            let mut t = tile(m, format!("/admin/media/{}", m.id));
            t.selected = p.ids.contains(&m.id);
            t
        })
        .collect();
    let mut coll_options = vec![Choice::new("", "All collections", "", current.is_none())];
    coll_options.extend(collections.iter().map(|c| {
        Choice::new(
            &c.id.to_string(),
            &c.name,
            "",
            current.is_some_and(|x| x.id == c.id),
        )
    }));
    let mut coll_choices = vec![Choice::new("", "All collections", "", current.is_none())];
    coll_choices.extend(collections.iter().map(|c| {
        Choice::new(
            &c.id.to_string(),
            &c.name,
            &thousands(c.item_count),
            current.is_some_and(|x| x.id == c.id),
        )
    }));
    let can_bulk =
        me.can(media::MEDIA_EDIT) && collections.iter().any(|c| c.you_can_add) && view == "list";
    let here = href(kind_s, use_s, &q, view, cur);
    let confirm = (can_bulk && !p.confirm.is_empty() && !p.ids.is_empty())
        .then(|| {
            let n = p.ids.len() as i64;
            let files = count(n, "file", "files");
            let ids = p.ids.iter().map(Uuid::to_string).collect::<Vec<_>>();
            let cancel = format!(
                "{here}{}{}",
                if here.contains('?') { "&" } else { "?" },
                ids.iter()
                    .map(|i| format!("ids={i}"))
                    .collect::<Vec<_>>()
                    .join("&")
            );
            if p.confirm == "add" {
                let targets: Vec<Choice> = collections
                    .iter()
                    .filter(|c| c.you_can_add && Some(c.id) != current.map(|x| x.id))
                    .enumerate()
                    .map(|(i, c)| {
                        Choice::new(&c.id.to_string(), &c.name, &thousands(c.item_count), i == 0)
                    })
                    .collect();
                Some(Confirm {
                    add: true,
                    title: format!("Add {files} to a collection"),
                    lead: "Choose the collection. Files already in it stay as they are.".into(),
                    ids,
                    targets,
                    collection: String::new(),
                    back: here.clone(),
                    cancel,
                    error: p.error.clone(),
                })
            } else {
                let c = current?;
                c.you_can_add.then(|| Confirm {
                    add: false,
                    title: format!("Take {files} out of {}?", c.name),
                    lead: "They stay in the library and on every page that uses them.".into(),
                    ids,
                    targets: Vec::new(),
                    collection: c.id.to_string(),
                    back: here.clone(),
                    cancel,
                    error: p.error.clone(),
                })
            }
        })
        .flatten();
    let body = LibraryPage {
        shell,
        can_upload: me.can(media::MEDIA_UPLOAD),
        notice,
        chips,
        q: q.clone(),
        kind: kind_s.into(),
        usage: use_s.into(),
        list_view: view == "list",
        grid_href: href(kind_s, use_s, &q, "grid", cur),
        list_href: href(kind_s, use_s, &q, "list", cur),
        use_options,
        tiles,
        summary,
        pages,
        next_href,
        empty_library: c.all == 0,
        clear_href: library_href("", "", "", "", view, 1),
        summary_m,
        active,
        kind_choices,
        use_choices,
        accepted: media::accepted_words(),
        limit: media::human_size(media::max_bytes()),
        collection: coll_s.into(),
        collection_name: current.map_or(String::new(), |c| c.name.clone()),
        coll_options,
        coll_choices,
        can_bulk,
        confirm,
    };
    html(StatusCode::OK, crate::timing::render(&body))
}
