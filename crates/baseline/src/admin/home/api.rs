//! JSON API for search and notifications, with their operations (`OPS`) for agents.
//!
//! | Route | Operation |
//! |---|---|
//! | `GET /api/v1/search?q=` | `search.everything`: content, people, settings and actions |
//! | `GET /api/v1/search/content?q=&page=` | `search.content`: content only, ranked, paged |
//! | `GET /api/v1/notifications` | `notifications.list` |
//! | `POST /api/v1/notifications/read` | `notifications.read`: one (`{"id"}`) or all |
use crate::AppState;
use crate::auth::{ApiError, CurrentPrincipal, permissions};
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::mcp::registry::{Effect, Op, integer, obj, string, uuid};
use crate::search::{self, ContentQuery, Hit};
use axum::{
    Json,
    extract::{Query, State},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::{Value, json};

fn read(path: &'static str, query: &'static str) -> Route {
    Route {
        path,
        query,
        auth: Auth::Editor,
        kind: Kind::Json,
        ..Route::GET
    }
}

pub fn routes(r: Routes) -> Routes {
    r.add(read("/api/v1/search", "q=permit"), get(everything))
        .add(read("/api/v1/search/content", "q=permit"), get(content))
        .add(read("/api/v1/notifications", ""), get(list))
        .add(
            Route {
                method: Method::Post,
                path: "/api/v1/notifications/read",
                auth: Auth::Editor,
                kind: Kind::Json,
                body: Some(Body {
                    content_type: "application/json",
                    data: "{}",
                }),
                expect_status: 200,
                ..Route::GET
            },
            post(read_notifications),
        )
}

pub const OPS: &[Op] = &[
    Op {
        name: "search.everything",
        title: "Search everything",
        description: "What the admin's search box finds for some words: content (titles, typos forgiven, and full text), people and agents, settings pages, and actions such as creating a page with that title. A few of each.",
        path: "/api/v1/search",
        permission: None,
        input: || obj(json!({"q": string("The words to look for")}), &["q"]),
        ..Op::GET
    },
    Op {
        name: "search.content",
        title: "Search content",
        description: "Content matching some words, best first: full-text over every page's words (with the site's synonyms and pinned results) and titles by similarity. Each result says its type (type is the label, type_name the machine name) and, where the type has a date field, its date (YYYY-MM-DD, the site's clock). Drafts included unless published_only, which searches and shows each live page's published revision alone.",
        path: "/api/v1/search/content",
        permission: Some(permissions::CONTENT_VIEW),
        input: || {
            obj(
                json!({
                    "q": string("The words to look for"),
                    "page": integer("Page, from 1 (25 a page)"),
                    "type": string("Only this content type, by machine name (e.g. meeting)"),
                    "published_only": {"type": "boolean", "description": "Only what visitors can see: live pages, by their published words, title and status"},
                }),
                &["q"],
            )
        },
        ..Op::GET
    },
    Op {
        name: "notifications.list",
        title: "List my notifications",
        description: "The caller's newest notifications (reviews, mentions, agent requests, failed checks), with read or unread, and the unread count.",
        path: "/api/v1/notifications",
        permission: None,
        ..Op::GET
    },
    Op {
        name: "notifications.read",
        title: "Mark notifications read",
        description: "Marks one of the caller's notifications read (give its id), or all of them (no id).",
        path: "/api/v1/notifications/read",
        permission: None,
        input: || {
            obj(
                json!({"id": uuid("The notification; leave out for all")}),
                &[],
            )
        },
        ..Op::write(Effect::Draft, "change")
    },
];

#[derive(Deserialize)]
pub struct Q {
    #[serde(default)]
    q: String,
    #[serde(default)]
    page: Option<i64>,
    #[serde(default)]
    published_only: Option<bool>,
    #[serde(default, rename = "type")]
    type_name: Option<String>,
}

fn hit(h: &Hit) -> Value {
    json!({"title": h.title, "meta": h.meta, "href": h.href,
           "kind": format!("{:?}", h.kind).to_lowercase(),
           "method": if h.post { "POST" } else { "GET" },
           "fields": h.fields.iter().map(|(k, v)| json!({"name": k, "value": v})).collect::<Vec<_>>()})
}

async fn everything(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Query(q): Query<Q>,
) -> Result<Json<Value>, ApiError> {
    let r = search::everything(&s.db, &q.q, &me).await?;
    let list = |v: &[Hit]| v.iter().map(hit).collect::<Vec<_>>();
    Ok(Json(json!({
        "q": search::clean(&q.q),
        "content": list(&r.content),
        "people": list(&r.people),
        "settings": list(&r.settings),
        "actions": list(&r.actions),
    })))
}

async fn content(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    Query(q): Query<Q>,
) -> Result<Json<Value>, ApiError> {
    me.require(permissions::CONTENT_VIEW)?;
    let page = q.page.unwrap_or(1).clamp(1, 400);
    let published_only = q.published_only.unwrap_or(false);
    let (hits, total) = search::content(
        &s.db,
        &ContentQuery {
            q: &q.q,
            type_name: q
                .type_name
                .as_deref()
                .map(str::trim)
                .filter(|t| !t.is_empty()),
            published_only,
            limit: 25,
            offset: (page - 1) * 25,
        },
    )
    .await?;
    let ids: Vec<uuid::Uuid> = hits.iter().map(|h| h.id).collect();
    let mut conn = s.db.acquire().await?;
    let days = search::days(&mut conn, &ids, published_only).await?;
    Ok(Json(json!({
        "total": total,
        "page": page,
        "items": hits.iter().map(|h| json!({
            "id": h.id, "title": h.title, "type": h.type_label, "type_name": h.type_name,
            "date": days.get(&h.id), "status": h.status, "path": h.path, "pinned": h.pinned, "score": h.score,
        })).collect::<Vec<_>>(),
    })))
}

async fn list(State(s): State<AppState>, me: CurrentPrincipal) -> Result<Json<Value>, ApiError> {
    let (items, unread) = tokio::try_join!(
        crate::notifications::list(&s.db, me.id, 50),
        crate::notifications::unread(&s.db, me.id)
    )?;
    Ok(Json(json!({"unread": unread, "notifications": items})))
}

#[derive(Deserialize, Default)]
pub struct ReadBody {
    #[serde(default)]
    id: Option<uuid::Uuid>,
}

async fn read_notifications(
    State(s): State<AppState>,
    me: CurrentPrincipal,
    body: Option<Json<ReadBody>>,
) -> Result<Json<Value>, ApiError> {
    let id = body.and_then(|b| b.0.id);
    let n = crate::notifications::mark_read(&s.db, me.id, id).await?;
    Ok(Json(json!({"marked": n})))
}
