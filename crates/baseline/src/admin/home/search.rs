//! H02 Search and commands. Without script, the band's search box submits here and this is a
//! results page. With script, `search.js` opens the ⌘K overlay and loads
//! `?fragment=1` (just the grouped results, as listbox options) as you type.
use crate::AppState;
use crate::admin::content::fmt;
use crate::admin::gate::{self, SignedIn};
use crate::auth::permissions;
use crate::search::{self, ContentQuery, Hit};
use askama::Template;
use axum::{
    extract::{Query, State},
    http::{HeaderValue, header},
    response::{Html, IntoResponse, Response},
};
use baseline_ui::{Crumb, PageLink, Shell};
use serde::Deserialize;

#[derive(Deserialize, Default)]
pub struct Params {
    #[serde(default)]
    q: String,
    /// `content`: every content result, paged.
    #[serde(default, rename = "in")]
    within: String,
    #[serde(default)]
    page: Option<u32>,
    #[serde(default)]
    fragment: Option<String>,
}

pub struct Group {
    pub label: &'static str,
    pub id: &'static str,
    pub hits: Vec<Hit>,
}

/// The grouped results, as the page and the overlay both draw them.
#[derive(Template)]
#[template(path = "admin/home/results.html")]
pub struct Results {
    pub q: String,
    pub groups: Vec<Group>,
    /// Overlay: options in a listbox, not links.
    pub listbox: bool,
    /// No content, people or settings match (actions may still be offered).
    pub nothing: bool,
}

#[derive(Template)]
#[template(path = "admin/home/search.html")]
struct SearchPage {
    shell: Shell,
    q: String,
    results: Results,
    empty: bool,
    /// `in=content`: every content match.
    all_content: bool,
    content_total: String,
    pages: Vec<PageLink>,
    next_href: String,
    range: String,
}

const PER_PAGE: i64 = 25;

pub async fn page(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Query(p): Query<Params>,
) -> Response {
    let q = search::clean(&p.q);
    let listbox = p.fragment.is_some();
    if p.within == "content" && !listbox {
        return all_content(&s, &me, q, p.page.unwrap_or(1)).await;
    }
    let r = match search::everything(&s.db, &q, &me).await {
        Ok(r) => r,
        Err(e) => return gate::internal(e),
    };
    let empty = r.content.is_empty() && r.people.is_empty() && r.settings.is_empty();
    let groups: Vec<Group> = [
        ("Content", "content", r.content),
        ("People", "people", r.people),
        ("Settings", "settings", r.settings),
        ("Actions", "actions", r.actions),
    ]
    .into_iter()
    .filter(|(_, _, h)| !h.is_empty())
    .map(|(label, id, hits)| Group { label, id, hits })
    .collect();
    let results = Results {
        q: q.clone(),
        groups,
        listbox,
        nothing: empty && !q.is_empty(),
    };
    if listbox {
        return match crate::timing::render(&results) {
            Ok(html) => {
                let mut res = Html(html).into_response();
                res.headers_mut()
                    .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
                res
            }
            Err(e) => gate::internal(e),
        };
    }
    let page = SearchPage {
        shell: gate::shell(&s, &me)
            .await
            .crumbs(vec![Crumb::link("Home", "/admin"), Crumb::here("Search")]),
        q,
        results,
        empty,
        all_content: false,
        content_total: String::new(),
        pages: Vec::new(),
        next_href: String::new(),
        range: String::new(),
    };
    gate::render(&page)
}

async fn all_content(
    s: &AppState,
    me: &crate::auth::CurrentPrincipal,
    q: String,
    page: u32,
) -> Response {
    if let Err(r) = gate::require(s, me, permissions::CONTENT_VIEW, "Content").await {
        return r;
    }
    let page = page.clamp(1, 400);
    let (hits, total) = match search::content(
        &s.db,
        &ContentQuery {
            q: &q,
            published_only: false,
            limit: PER_PAGE,
            offset: (page as i64 - 1) * PER_PAGE,
        },
    )
    .await
    {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let last = ((total + PER_PAGE - 1) / PER_PAGE).max(1) as u32;
    let qe = gate::enc(&q);
    let href = |n: u32| format!("/admin/search?in=content&q={qe}&page={n}");
    let first_shown = (page - 1) as i64 * PER_PAGE + 1;
    let hits: Vec<Hit> = hits
        .into_iter()
        .map(|h| Hit {
            kind: search::Kind::Content,
            meta: format!("{}, {}", h.type_label, fmt::status_label(&h.status)),
            href: format!("/admin/content/{}", h.id),
            title: if h.title.trim().is_empty() {
                "Untitled".into()
            } else {
                h.title
            },
            icon: "file-text",
            post: false,
            fields: Vec::new(),
        })
        .collect();
    let empty = hits.is_empty();
    let lo = page.saturating_sub(2).max(1);
    let hi = (lo + 4).min(last);
    let page_view = SearchPage {
        shell: gate::shell(s, me).await.crumbs(vec![
            Crumb::link("Home", "/admin"),
            Crumb::link("Search", format!("/admin/search?q={}", gate::enc(&q))),
            Crumb::here("All content"),
        ]),
        results: Results {
            q: q.clone(),
            groups: vec![Group {
                label: "Content",
                id: "content",
                hits,
            }],
            listbox: false,
            nothing: false,
        },
        q,
        empty,
        all_content: true,
        content_total: if total >= 200 {
            "More than 200 pages match; the best are first for".into()
        } else {
            format!("{} for", fmt::count(total, "page matches", "pages match"))
        },
        range: if total == 0 {
            String::new()
        } else {
            format!(
                "{}–{} of {}",
                fmt::num(first_shown),
                fmt::num((first_shown + PER_PAGE - 1).min(total)),
                fmt::num(total)
            )
        },
        pages: (lo..=hi)
            .map(|n| PageLink {
                number: n,
                href: href(n),
                current: n == page,
                wide_only: n.abs_diff(page) > 1,
            })
            .collect(),
        next_href: if page < last {
            href(page + 1)
        } else {
            String::new()
        },
    };
    gate::render(&page_view)
}
