//! The OAuth consent page, `/admin/agents/authorize?request=<id>`: an MCP client asks to
//! connect (see `mcp::oauth`). A person with `agents.connect` sees which client asks, where it
//! sends the browser back, what it asks for, and picks the agent it acts as: a new one with a
//! role and a policy (as on P08), or one that exists. Approve or Deny sends the browser back to
//! the client. No frame exists for it; it uses the kit's bare layout (no menu), like sign-in.
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::admin::people::roles::can_give;
use crate::agents::Policy;
use crate::auth::{CurrentPrincipal, PrincipalKind, permissions};
use crate::manifest::{Auth, Body, Kind, Route, Routes};
use crate::mcp::oauth;
use askama::Template;
use axum::{
    Form,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use baseline_ui::Choice;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub const PAGE: &str = oauth::AUTHORIZE_PAGE;
const T: &[&str] = &["crates/baseline/templates/admin/agents/authorize.html"];
/// The load-test seed's expired request: the page answers with "start again" (200).
pub const SAMPLE_REQUEST: &str = "01938a00-0000-7000-8000-00000000a370";

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: PAGE,
            auth: Auth::Admin,
            query: "request=01938a00-0000-7000-8000-00000000a370",
            templates: T,
            ..Route::GET
        },
        get(page),
    )
    .add(
        Route {
            path: PAGE,
            auth: Auth::Admin,
            body: Some(Body {
                content_type: super::FORM,
                data: "request=01938a00-0000-7000-8000-0000000000ff&decision=deny",
            }),
            kind: Kind::Html,
            expect_status: 404,
            load_test: false, // writes
            ..Route::POST
        },
        post(decide),
    )
}

pub struct PolicyCard {
    pub value: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub checked: bool,
}

#[derive(Template)]
#[template(path = "admin/agents/authorize.html")]
struct ConsentPage {
    request: String,
    client: String,
    return_host: String,
    /// "This app runs on this computer" for a loopback address; empty otherwise.
    return_words: String,
    access: String,
    access_note: String,
    site_name: String,
    site_host: String,
    /// The least role's name, for the Role help ("Reader is the least").
    least: String,
    /// One can/cannot list per role and choice; CSS (`:has`) shows the one picked, no script.
    may_sets: Vec<MaySet>,
    may_css: String,
    open: bool,
    closed: String,
    me: String,
    new_name: String,
    connect_new: bool,
    agents: Vec<Choice>,
    roles: Vec<Choice>,
    policies: Vec<PolicyCard>,
    error: String,
}

#[derive(Deserialize, Default)]
struct PageQuery {
    #[serde(default)]
    request: Option<Uuid>,
}

fn host(u: &str) -> String {
    url::Url::parse(u)
        .ok()
        .and_then(|x| {
            x.host_str()
                .map(|h| match x.port() {
                    Some(p) => format!("{h}:{p}"),
                    None => h.to_owned(),
                })
                .or_else(|| Some(format!("{}:", x.scheme())))
        })
        .unwrap_or_else(|| u.to_owned())
}

/// Whether a redirect address is this computer (a desktop app's loopback listener).
fn loopback(u: &str) -> bool {
    url::Url::parse(u).ok().is_some_and(|x| {
        matches!(
            x.host_str(),
            Some("127.0.0.1" | "localhost" | "[::1]" | "::1")
        )
    })
}

pub struct MayLine {
    pub allowed: bool,
    pub text: String,
}

pub struct MaySet {
    pub key: String,
    pub heading: String,
    pub lines: Vec<MayLine>,
}

#[derive(Default)]
struct Picked {
    connect_new: bool,
    agent: String,
    name: String,
    role: String,
    policy: String,
}

async fn render(
    state: &AppState,
    me: &CurrentPrincipal,
    id: Uuid,
    picked: Option<Picked>,
    error: String,
    status: StatusCode,
) -> Response {
    let g = match oauth::request_get(State(state.clone()), me.clone(), Path(id)).await {
        Ok(axum::Json(v)) => v,
        Err(e) => return gate::api_problem(e),
    };
    let client = g["client"]["name"]
        .as_str()
        .unwrap_or("An MCP client")
        .to_owned();
    let st = g["status"].as_str().unwrap_or("pending");
    let closed = if st != "pending" {
        format!("This request was already {st}. To connect, start again from {client}.")
    } else if g["expired"].as_bool().unwrap_or(false) {
        format!(
            "This request expired: they last 10 minutes. To connect, start again from {client}."
        )
    } else {
        String::new()
    };
    let (agents, roles) = tokio::join!(
        crate::timing::db(
            sqlx::query_as::<_, (Uuid, String)>(
                "SELECT id, name FROM agent WHERE status = 'active'
                    AND site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())
                  ORDER BY lower(name)"
            )
            .bind(crate::sites::current())
            .fetch_all(&state.db)
        ),
        crate::timing::db(
            sqlx::query_as::<_, (Uuid, String, Vec<String>)>(
                "SELECT id, name, permissions FROM role ORDER BY name"
            )
            .fetch_all(&state.db)
        )
    );
    let (agents, roles) = match (agents, roles) {
        (Ok(a), Ok(r)) => (a, r),
        (Err(e), _) | (_, Err(e)) => return gate::internal(e),
    };
    let p = picked.unwrap_or(Picked {
        connect_new: true,
        ..Picked::default()
    });
    let givable: Vec<&(Uuid, String, Vec<String>)> =
        roles.iter().filter(|r| can_give(me, &r.2)).collect();
    let role_sel = givable
        .iter()
        .find(|r| r.0.to_string() == p.role)
        .copied()
        .or_else(|| super::least_role(&givable));
    let policy = Policy::parse(&p.policy).unwrap_or(Policy::Suggest);
    let site = gate::site(state).await;
    let redirect = g["redirect_uri"].as_str().unwrap_or("").to_owned();
    let least = super::least_role(&givable)
        .map(|r| r.1.clone())
        .unwrap_or_default();
    let mut may_sets = Vec::new();
    let mut may_css = String::new();
    for r in &givable {
        for (pv, _) in super::POLICIES {
            let pol = Policy::parse(pv).unwrap_or(Policy::Suggest);
            let key = format!("{}-{pv}", r.0);
            // Ids are UUIDs and policy names: safe in a selector.
            may_css.push_str(&format!(
                ".pp-consent:has(#role option[value=\"{}\"]:checked):has(#policy-{pv}:checked) .pp-may-set[data-k=\"{key}\"] {{ display: flex; }}\n",
                r.0
            ));
            may_sets.push(MaySet {
                heading: format!("With {} and {}, it could", r.1, pol.label()),
                lines: crate::agents::api::may_do(&r.2, pol)
                    .into_iter()
                    .map(|v| MayLine {
                        allowed: v["allowed"].as_bool().unwrap_or(false),
                        text: v["text"].as_str().unwrap_or("").to_owned(),
                    })
                    .collect(),
                key,
            });
        }
    }
    let role_sel = role_sel.map(|r| r.0);
    let page = ConsentPage {
        request: id.to_string(),
        return_host: host(&redirect),
        return_words: if loopback(&redirect) {
            "On this computer".into()
        } else {
            String::new()
        },
        access: "Until you revoke it".into(),
        access_note: format!(
            "It must ask again after {} days without connecting.",
            oauth::REFRESH_TTL.num_days()
        ),
        site_name: site.name,
        site_host: site.host,
        least,
        may_sets,
        may_css,
        open: closed.is_empty(),
        closed,
        me: me.name.clone(),
        new_name: if p.name.is_empty() {
            client.clone()
        } else {
            p.name
        },
        connect_new: p.connect_new || agents.is_empty(),
        agents: agents
            .iter()
            .map(|(aid, name)| Choice::new(&aid.to_string(), name, "", aid.to_string() == p.agent))
            .collect(),
        roles: givable
            .iter()
            .map(|r| Choice::new(&r.0.to_string(), &r.1, "", Some(r.0) == role_sel))
            .collect(),
        policies: super::POLICIES
            .iter()
            .map(|(v, help)| PolicyCard {
                value: v,
                label: Policy::parse(v).map(Policy::label).unwrap_or(v),
                help,
                checked: policy.as_str() == *v,
            })
            .collect(),
        client,
        error,
    };
    gate::render_status(status, &page)
}

async fn allowed(state: &AppState, me: &CurrentPrincipal) -> Result<(), Response> {
    if me.kind == PrincipalKind::Agent {
        return Err(gate::forbidden(state, me, "connecting agents").await);
    }
    gate::require(state, me, permissions::AGENTS_CONNECT, "connecting agents").await
}

async fn page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Query(q): Query<PageQuery>,
) -> Response {
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let Some(id) = q.request else {
        return gate::not_found();
    };
    render(&state, &me, id, None, String::new(), StatusCode::OK).await
}

#[derive(Deserialize, Default)]
struct DecideForm {
    #[serde(default)]
    request: String,
    #[serde(default)]
    decision: String,
    #[serde(default)]
    connect: String,
    #[serde(default)]
    agent: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    role: String,
    #[serde(default)]
    policy: String,
}

async fn decide(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Form(f): Form<DecideForm>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = allowed(&state, &me).await {
        return r;
    }
    let Ok(id) = f.request.parse::<Uuid>() else {
        return gate::not_found();
    };
    let result = if f.decision == "approve" {
        let body: Value = if f.connect == "existing" {
            json!({"agent_id": f.agent})
        } else {
            json!({
                "name": f.name.trim(),
                "role_id": f.role,
                "policy": Policy::parse(&f.policy).unwrap_or(Policy::Suggest).as_str(),
            })
        };
        oauth::request_approve(
            State(state.clone()),
            me.clone(),
            Path(id),
            Bytes::from(body.to_string()),
        )
        .await
    } else {
        oauth::request_deny(State(state.clone()), me.clone(), Path(id)).await
    };
    match result {
        Ok(axum::Json(v)) => match v["redirect_to"].as_str() {
            Some(to) => gate::see_other(to),
            None => gate::internal("no redirect_to"),
        },
        Err(e) if e.status == StatusCode::NOT_FOUND || e.status.is_server_error() => {
            gate::api_problem(e)
        }
        Err(e) => {
            let status = e.status;
            let msg = match e.code {
                "invalid_body" => "Pick an agent, or give the new one a role.".to_owned(),
                _ => e.message,
            };
            render(
                &state,
                &me,
                id,
                Some(Picked {
                    connect_new: f.connect != "existing",
                    agent: f.agent,
                    name: f.name,
                    role: f.role,
                    policy: f.policy,
                }),
                msg,
                status,
            )
            .await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts() {
        assert_eq!(host("http://127.0.0.1:33418/callback"), "127.0.0.1:33418");
        assert_eq!(host("https://claude.ai/api/mcp/auth_callback"), "claude.ai");
        assert_eq!(
            host("cursor://anysphere.cursor-retrieval/oauth"),
            "anysphere.cursor-retrieval"
        );
    }
}
