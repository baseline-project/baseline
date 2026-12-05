//! P09 People › Agents › an agent: how it connects, its role, policy, status and token expiry;
//! everything it has done (the call log, 20 to a page); what it may do; its limits; its token
//! with Renew (a new token, shown once) and Revoke; Pause and Resume.
use super::{BASE, access_mark, call_lines, roles_label, s, time};
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::admin::people::fmt::{self, Clock};
use crate::agents::api;
use crate::auth::{ApiJson, CurrentPrincipal, permissions};
use crate::manifest::{Auth, Body, Kind, Route, Routes};
use askama::Template;
use axum::{
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use baseline_ui::{Crumb, Section, Shell};
use serde::Deserialize;
use serde_json::Value;
use uuid::Uuid;

const T: &[&str] = &["crates/baseline/templates/admin/agents/agent.html"];
const AGENT: &[(&str, &str)] = &[("id", crate::agents::dev::LOADTEST_AGENT_ID_STR)];
const NONE: &[(&str, &str)] = &[("id", "01938a00-0000-7000-8000-0000000000ff")];
const PER_PAGE: i64 = 20;

fn write(path: &'static str) -> Route {
    Route {
        path,
        params: NONE,
        auth: Auth::Admin,
        body: Some(Body {
            content_type: super::FORM,
            data: "",
        }),
        kind: Kind::Html,
        expect_status: 404,
        load_test: false, // writes
        ..Route::POST
    }
}

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/admin/people/agents/{id}",
            params: AGENT,
            auth: Auth::Admin,
            templates: T,
            ..Route::GET
        },
        get(page),
    )
    .add(write("/admin/people/agents/{id}/status"), post(set_status))
    .add(write("/admin/people/agents/{id}/renew"), post(renew))
    .add(write("/admin/people/agents/{id}/revoke"), post(revoke))
}

pub struct Fact {
    pub label: &'static str,
    pub value: String,
    pub mark: &'static str,
}

pub struct MayLine {
    pub allowed: bool,
    pub text: String,
}

#[derive(Template)]
#[template(path = "admin/agents/agent.html")]
struct AgentPage {
    shell: Shell,
    id: Uuid,
    name: String,
    description: String,
    paused: bool,
    facts: Vec<Fact>,
    calls: Vec<super::CallLine>,
    next_href: String,
    first_href: String,
    first_label: &'static str,
    range: String,
    may: Vec<MayLine>,
    limits: Vec<(&'static str, String)>,
    token_hint: String,
    token_expires: String,
    new_token: String,
    mcp_url: String,
    can_connect: bool,
    audit_href: String,
    edit_href: String,
    notice: String,
    error: String,
}

#[derive(Deserialize, Default)]
struct PageQuery {
    #[serde(default)]
    before: Option<Uuid>,
    /// The page number, for the range ("21–40").
    #[serde(default)]
    p: Option<i64>,
    #[serde(default)]
    done: Option<String>,
}

fn list(v: &Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

struct Extra {
    notice: String,
    error: String,
    new_token: String,
    before: Option<Uuid>,
    page: i64,
}

async fn render(
    state: &AppState,
    me: &CurrentPrincipal,
    id: Uuid,
    x: Extra,
    status: StatusCode,
) -> Response {
    let q = api::PageQuery {
        before: x.before,
        limit: Some(PER_PAGE),
        agent: None,
        tool: None,
        result: None,
    };
    let (detail, calls, clock) = tokio::join!(
        api::detail(State(state.clone()), me.clone(), Path(id)),
        api::activity(State(state.clone()), me.clone(), Path(id), Query(q)),
        Clock::load(&state.db)
    );
    let (v, calls, clock) = match (detail, calls, clock) {
        (Ok(axum::Json(v)), Ok(axum::Json(c)), Ok(k)) => (v, c, k),
        (Err(e), _, _) | (_, Err(e), _) => return gate::api_problem(e),
        (_, _, Err(e)) => return gate::internal(e),
    };
    let st = v["status"].as_str().unwrap_or("active");
    let (mark, access) = access_mark(st);
    let expires = time(&v["token"]["expires_at"]);
    let name = s(&v["name"]);
    let limits = {
        let deps = list(&v["limits"]["departments"]);
        let types = list(&v["limits"]["content_types"]);
        let n = v["limits"]["actions_per_hour"].as_i64().unwrap_or(0);
        vec![
            (
                "Departments",
                if deps.is_empty() {
                    "All its role allows".into()
                } else {
                    deps.join(", ")
                },
            ),
            (
                "Content types",
                if types.is_empty() {
                    "All its role allows".into()
                } else {
                    types.join(", ")
                },
            ),
            (
                "Actions per hour",
                if n > 0 {
                    fmt::num(n)
                } else {
                    "No limit".into()
                },
            ),
        ]
    };
    let page = AgentPage {
        shell: gate::shell(state, me)
            .await
            .at(Section::People, "Agents")
            .crumbs(vec![
                Crumb::link("People", "/admin/people"),
                Crumb::link("Agents", BASE),
                Crumb::here(name.clone()),
            ]),
        id,
        description: s(&v["description"]),
        paused: st == "paused",
        facts: vec![
            Fact {
                label: "Connects as",
                value: {
                    let c = s(&v["connects_as"]);
                    if c.is_empty() { "API token".into() } else { c }
                },
                mark: "",
            },
            Fact {
                label: "Role",
                value: roles_label(&v["roles"]),
                mark: "",
            },
            Fact {
                label: "Acts alone",
                value: s(&v["policy_label"]),
                mark: "",
            },
            Fact {
                label: "Status",
                value: access.into(),
                mark,
            },
            Fact {
                label: "Token expires",
                value: expires
                    .map(|t| clock.date(t))
                    .unwrap_or_else(|| "No live token".into()),
                mark: "",
            },
        ],
        range: {
            let n = calls["items"].as_array().map_or(0, |a| a.len()) as i64;
            let start = (x.page - 1) * PER_PAGE + 1;
            if n == 0 {
                String::new()
            } else {
                format!("{}–{}", fmt::num(start), fmt::num(start + n - 1))
            }
        },
        calls: call_lines(&calls["items"], &clock),
        next_href: calls["next_before"]
            .as_str()
            .map(|b| format!("{BASE}/{id}?before={b}&p={}#done-title", x.page + 1))
            .unwrap_or_default(),
        first_href: if x.before.is_some() {
            format!("{BASE}/{id}#done-title")
        } else {
            String::new()
        },
        // Pages go back by id, so the way back is to the newest page.
        first_label: if x.page > 2 { "Newest" } else { "Previous" },
        may: v["may"]
            .as_array()
            .map(|a| {
                a.iter()
                    .map(|m| MayLine {
                        allowed: m["allowed"].as_bool().unwrap_or(false),
                        text: s(&m["text"]),
                    })
                    .collect()
            })
            .unwrap_or_default(),
        limits,
        token_hint: v["token"]["hint"]
            .as_str()
            .map(|h| format!("…{h}"))
            .unwrap_or_else(|| "No live token".into()),
        token_expires: expires.map(|t| clock.date(t)).unwrap_or_default(),
        new_token: x.new_token,
        mcp_url: api::mcp_url(state),
        can_connect: me.can(permissions::AGENTS_CONNECT),
        audit_href: format!("{}?who={id}", crate::admin::people::audit::BASE),
        edit_href: format!("{BASE}/{id}/edit"),
        name,
        notice: x.notice,
        error: x.error,
    };
    gate::render_status(status, &page)
}

async fn page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    Query(q): Query<PageQuery>,
) -> Response {
    if let Err(r) = gate::require(&state, &me, permissions::PEOPLE_VIEW, "Agents").await {
        return r;
    }
    let notice = match q.done.as_deref() {
        Some("saved") => "Saved. The agent's next call uses these settings.",
        Some("paused") => "Paused. Its calls are refused until you resume it.",
        Some("resumed") => "Resumed. It can call again with its token.",
        Some("revoked") => "Every token is revoked. Renew to give it a new one.",
        _ => "",
    };
    render(
        &state,
        &me,
        id,
        Extra {
            notice: notice.into(),
            error: String::new(),
            new_token: String::new(),
            before: q.before,
            page: if q.before.is_some() {
                q.p.unwrap_or(2).max(2)
            } else {
                1
            },
        },
        StatusCode::OK,
    )
    .await
}

async fn check(
    state: &AppState,
    me: &CurrentPrincipal,
    headers: &HeaderMap,
) -> Result<(), Response> {
    gate::same_origin(headers, state)?;
    gate::require(state, me, permissions::AGENTS_CONNECT, "Agents").await
}

async fn failed(
    state: AppState,
    me: CurrentPrincipal,
    id: Uuid,
    e: crate::auth::ApiError,
) -> Response {
    if e.status == StatusCode::NOT_FOUND || e.status.is_server_error() {
        return gate::api_problem(e);
    }
    let status = e.status;
    render(
        &state,
        &me,
        id,
        Extra {
            notice: String::new(),
            error: e.message,
            new_token: String::new(),
            before: None,
            page: 1,
        },
        status,
    )
    .await
}

#[derive(Deserialize, Default)]
struct StatusForm {
    #[serde(default)]
    status: String,
}

async fn set_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    axum::Form(f): axum::Form<StatusForm>,
) -> Response {
    if let Err(r) = check(&state, &me, &headers).await {
        return r;
    }
    let status = if f.status == "active" {
        "active"
    } else {
        "suspended"
    };
    let input = api::AgentInput {
        status: Some(status.into()),
        ..api::AgentInput::default()
    };
    match api::update(State(state.clone()), me.clone(), Path(id), ApiJson(input)).await {
        Ok(_) => gate::see_other(&format!(
            "{BASE}/{id}?done={}",
            if status == "active" {
                "resumed"
            } else {
                "paused"
            }
        )),
        Err(e) => failed(state, me, id, e).await,
    }
}

/// A new token (the old ones are revoked), shown once on the page this answers with.
async fn renew(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(r) = check(&state, &me, &headers).await {
        return r;
    }
    match api::token_create(
        State(state.clone()),
        me.clone(),
        Path(id),
        axum::body::Bytes::new(),
    )
    .await
    {
        Ok((_, axum::Json(v))) => {
            render(
                &state,
                &me,
                id,
                Extra {
                    notice: "New token made. The old one no longer works.".into(),
                    error: String::new(),
                    new_token: s(&v["token"]),
                    before: None,
                    page: 1,
                },
                StatusCode::CREATED,
            )
            .await
        }
        Err(e) => failed(state, me, id, e).await,
    }
}

async fn revoke(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(r) = check(&state, &me, &headers).await {
        return r;
    }
    match api::revoke_all(State(state.clone()), me.clone(), Path(id)).await {
        Ok(_) => gate::see_other(&format!("{BASE}/{id}?done=revoked")),
        Err(e) => failed(state, me, id, e).await,
    }
}
