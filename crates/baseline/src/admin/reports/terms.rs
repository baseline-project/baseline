//! R06 Search terms: what visitors searched for on the site, and what found nothing, with the
//! fix for each term (a synonym or a pinned result on T05, or a new page). Plus its JSON API.
//!
//! | Route | Operation |
//! |---|---|
//! | `GET /admin/reports/search-terms?days=` | R06 |
//! | `GET /api/v1/reports/search-terms?days=` | `reports.search_terms`: most searched and found nothing |
//! | `POST /api/v1/search/synonyms` | `search.synonyms.add`: a term also finds other words |
//! | `POST /api/v1/search/pins` | `search.pins.add`: a page comes first for a term |
use super::shell;
use crate::AppState;
use crate::admin::content::fmt;
use crate::admin::gate::{self, SignedIn};
use crate::auth::{ApiError, CurrentPrincipal, permissions};
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::mcp::registry::{Effect, Op, integer, obj, string};
use crate::search::terms::{self, PERIODS, Term};
use askama::Template;
use axum::{
    Json,
    extract::{Query, State},
    response::Response,
    routing::{get, post},
};
use baseline_ui::{Chip, Shell};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

/// Terms in each list.
const SHOWN: i64 = 20;

pub fn routes(r: Routes) -> Routes {
    let json_post = |path: &'static str| Route {
        method: Method::Post,
        path,
        auth: Auth::Admin,
        kind: Kind::Json,
        body: Some(Body {
            content_type: "application/json",
            data: "{\"term\":\"\"}",
        }),
        load_test: false, // changes search
        expect_status: 400,
        ..Route::GET
    };
    r.add(
        Route {
            path: "/admin/reports/search-terms",
            auth: Auth::Editor,
            templates: &["crates/baseline/templates/admin/reports/search_terms.html"],
            ..Route::GET
        },
        get(page),
    )
    .add(
        Route {
            path: "/api/v1/reports/search-terms",
            auth: Auth::Editor,
            kind: Kind::Json,
            ..Route::GET
        },
        get(api_terms),
    )
    .add(json_post("/api/v1/search/synonyms"), post(api_synonym))
    .add(json_post("/api/v1/search/pins"), post(api_pin))
}

pub const OPS: &[Op] = &[
    Op {
        name: "reports.search_terms",
        title: "Search terms",
        description: "What visitors searched for on the public site over the last N days (7, 30, 90 or 365): the most searched terms with their counts, and the terms that found nothing, each with a suggested fix (synonym when a page title is close, else page). Only words and counts are kept, nothing about the visitor.",
        path: "/api/v1/reports/search-terms",
        permission: Some(permissions::REPORTS_VIEW),
        input: || obj(json!({"days": integer("7, 30 (default), 90 or 365")}), &[]),
        ..Op::GET
    },
    Op {
        name: "search.synonyms.add",
        title: "Add a search synonym",
        description: "Makes a search term also find other words: searching `term` also finds `also` (and the other way round). Use it for terms that found nothing when the site uses different words.",
        method: Method::Post,
        path: "/api/v1/search/synonyms",
        permission: Some(permissions::SETTINGS_CHANGE),
        input: || {
            obj(
                json!({"term": string("What people type, e.g. dump"), "also": string("What it should also find, e.g. transfer station")}),
                &["term", "also"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "search.pins.add",
        title: "Pin a search result",
        description: "Puts a page first in the results for a search term. The page is its address (/services/bulk-pickup) or exact title.",
        method: Method::Post,
        path: "/api/v1/search/pins",
        permission: Some(permissions::SETTINGS_CHANGE),
        input: || {
            obj(
                json!({"term": string("The search term"), "page": string("The page's address or exact title")}),
                &["term", "page"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
];

/// One line of a list.
pub struct Line {
    pub term: String,
    pub count: String,
    /// Bar length, percent of the list's top count.
    pub bar: i64,
    /// The fix: (words, address). Empty words for none.
    pub act: (String, String),
    /// Under Most searched: its latest search found nothing ("No results").
    pub no_results: bool,
}

#[derive(Template)]
#[template(path = "admin/reports/search_terms.html")]
struct Page {
    shell: Shell,
    chips: Vec<Chip>,
    most: Vec<Line>,
    nothing: Vec<Line>,
}

fn lines(terms: Vec<Term>, fixes: bool) -> Vec<Line> {
    let top = terms.iter().map(|t| t.count).max().unwrap_or(1).max(1);
    terms
        .into_iter()
        .map(|t| {
            let act = if !fixes {
                (String::new(), String::new())
            } else if t.near {
                (
                    "Add a synonym".to_string(),
                    format!("/admin/settings/search?term={}#ts-syn", gate::enc(&t.term)),
                )
            } else {
                (
                    "Create a page".to_string(),
                    format!("/admin/content/new?title={}", gate::enc(&t.term)),
                )
            };
            Line {
                no_results: !fixes && t.nothing,
                bar: ((t.count * 100) / top).clamp(2, 100),
                count: fmt::num(t.count),
                term: t.term,
                act,
            }
        })
        .collect()
}

#[derive(Deserialize, Default)]
pub struct DaysQ {
    #[serde(default)]
    days: Option<i64>,
}

pub async fn page(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    Query(q): Query<DaysQ>,
) -> Response {
    let shell = match shell(&s, &me, "Search terms").await {
        Ok(sh) => sh,
        Err(r) => return r,
    };
    let (days, _) = terms::period(q.days.unwrap_or(30));
    let site = match crate::sites::id(&s.db).await {
        Ok(site) => site,
        Err(e) => return gate::internal(e),
    };
    let got = tokio::try_join!(
        terms::most_searched(&s.db, site, days, SHOWN),
        terms::found_nothing(&s.db, site, days, SHOWN),
    );
    let (most, nothing) = match got {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    gate::render(&Page {
        shell,
        chips: PERIODS
            .iter()
            .map(|(d, label)| {
                Chip::new(
                    label,
                    "",
                    &format!("/admin/reports/search-terms?days={d}"),
                    *d == days,
                )
            })
            .collect(),
        most: lines(most, false),
        nothing: lines(nothing, true),
    })
}

async fn api_terms(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Query(q): Query<DaysQ>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::REPORTS_VIEW)?;
    let (days, _) = terms::period(q.days.unwrap_or(30));
    let site = crate::sites::id(&s.db).await?;
    let (most, nothing) = tokio::try_join!(
        terms::most_searched(&s.db, site, days, 100),
        terms::found_nothing(&s.db, site, days, 100),
    )?;
    Ok(Json(json!({
        "days": days,
        "most_searched": most.iter().map(|t| json!({"term": t.term, "searches": t.count})).collect::<Vec<_>>(),
        "found_nothing": nothing.iter().map(|t| json!({
            "term": t.term, "searches": t.count,
            "suggested_fix": if t.near { "synonym" } else { "page" },
        })).collect::<Vec<_>>(),
    })))
}

#[derive(Deserialize)]
pub struct SynonymBody {
    #[serde(default)]
    term: String,
    #[serde(default)]
    also: String,
}

fn term_field(term: &str) -> Result<String, ApiError> {
    let t = term.trim().to_lowercase();
    if t.is_empty() || t.chars().count() > 100 {
        return Err(ApiError::bad_request(
            "invalid_term",
            "term is the words people search for, 1 to 100 characters.",
        ));
    }
    Ok(t)
}

async fn api_synonym(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Json(b): Json<SynonymBody>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let term = term_field(&b.term)?;
    let also = b.also.trim().to_string();
    if also.is_empty() || also.chars().count() > 200 {
        return Err(ApiError::bad_request(
            "invalid_also",
            "also is what the term should also find, 1 to 200 characters.",
        ));
    }
    crate::timing::db(
        sqlx::query(
            "INSERT INTO search_synonym (id, term, also, site_id) VALUES ($1, $2, $3, $4)
             ON CONFLICT (site_id, term, also) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(&term)
        .bind(&also)
        .bind(crate::sites::id(&s.db).await?)
        .execute(&s.db),
    )
    .await?;
    Ok(Json(json!({"term": term, "also": also})))
}

#[derive(Deserialize)]
pub struct PinBody {
    #[serde(default)]
    term: String,
    #[serde(default)]
    page: String,
}

async fn api_pin(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Json(b): Json<PinBody>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let term = term_field(&b.term)?;
    let page = b.page.trim();
    let item: Option<(Uuid, String)> = if page.is_empty() {
        None
    } else {
        crate::timing::db(
            sqlx::query_as(
                "SELECT id, title FROM content_item WHERE trashed_at IS NULL AND (path = $1 OR lower(title) = lower($1))
                    AND site_id = $2
                  ORDER BY (path = $1) DESC, updated_at DESC LIMIT 1",
            )
            .bind(page)
            .bind(crate::sites::id(&s.db).await?)
            .fetch_optional(&s.db),
        )
        .await?
    };
    let Some((item, title)) = item else {
        return Err(ApiError::bad_request(
            "no_such_page",
            "No page has that address or title.",
        ));
    };
    crate::timing::db(
        sqlx::query(
            "INSERT INTO search_pin (id, term, item_id) VALUES ($1, $2, $3)
             ON CONFLICT (term, item_id) DO NOTHING",
        )
        .bind(Uuid::now_v7())
        .bind(&term)
        .bind(item)
        .execute(&s.db),
    )
    .await?;
    Ok(Json(json!({"term": term, "item_id": item, "title": title})))
}
