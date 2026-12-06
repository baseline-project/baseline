//! P08 Connect an agent: name and what it is for, a role, how much it can do alone (the
//! policy), limits, and then the MCP address and its token, shown once. The same form changes
//! an existing agent (`/admin/people/agents/{id}/edit`), without the token step.
use super::{BASE, s};
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::admin::people::{invite::split_list, roles::can_give};
use crate::agents::{Policy, api};
use crate::auth::{ApiJson, CurrentPrincipal, permissions};
use crate::manifest::{Auth, Body, Kind, Route, Routes};
use askama::Template;
use axum::{
    Form,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::Response,
    routing::{get, post},
};
use baseline_ui::{Choice, Crumb, Section, Shell};
use uuid::Uuid;

const T: &[&str] = &["crates/baseline/templates/admin/agents/connect.html"];
const AGENT: &[(&str, &str)] = &[("id", crate::agents::dev::LOADTEST_AGENT_ID_STR)];

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/admin/people/agents/new",
            auth: Auth::Admin,
            templates: T,
            ..Route::GET
        },
        get(new_page),
    )
    .add(
        Route {
            path: "/admin/people/agents/new",
            auth: Auth::Admin,
            body: Some(Body {
                content_type: super::FORM,
                data: "name=",
            }),
            kind: Kind::Html,
            expect_status: 400,
            load_test: false, // writes
            ..Route::POST
        },
        post(create),
    )
    .add(
        Route {
            path: "/admin/people/agents/{id}/edit",
            params: AGENT,
            auth: Auth::Admin,
            templates: T,
            ..Route::GET
        },
        get(edit_page),
    )
    .add(
        Route {
            path: "/admin/people/agents/{id}/edit",
            params: &[("id", "01938a00-0000-7000-8000-0000000000ff")],
            auth: Auth::Admin,
            body: Some(Body {
                content_type: super::FORM,
                data: "name=x",
            }),
            kind: Kind::Html,
            expect_status: 404,
            load_test: false, // writes
            ..Route::POST
        },
        post(save),
    )
}

pub struct PolicyCard {
    pub value: &'static str,
    pub label: &'static str,
    pub help: &'static str,
    pub checked: bool,
}

pub struct MayLine {
    pub allowed: bool,
    pub text: String,
}

pub struct TypeBox {
    pub value: String,
    pub label: String,
    pub checked: bool,
}

pub struct Created {
    pub token: String,
    pub expires: String,
    pub agent_href: String,
}

#[derive(Template)]
#[template(path = "admin/agents/connect.html")]
struct ConnectPage {
    shell: Shell,
    title: String,
    action: String,
    /// Editing an existing agent.
    editing: bool,
    name: String,
    description: String,
    roles: Vec<Choice>,
    policies: Vec<PolicyCard>,
    /// Departments to tick: those known on the site and those the agent has.
    departments: Vec<(String, bool)>,
    types: Vec<TypeBox>,
    per_hour: String,
    may: Vec<MayLine>,
    mcp_url: String,
    created: Option<Created>,
    error: String,
    error_name: String,
    error_role: String,
    error_hour: String,
    cancel: String,
}

#[derive(Default, Clone)]
pub struct Input {
    name: String,
    description: String,
    role: String,
    policy: String,
    departments: String,
    types: Vec<String>,
    per_hour: String,
}

impl Input {
    fn from_pairs(pairs: &[(String, String)]) -> Input {
        let one = |k: &str| {
            pairs
                .iter()
                .find(|(a, _)| a == k)
                .map(|(_, v)| v.trim().to_owned())
                .unwrap_or_default()
        };
        Input {
            name: one("name"),
            description: one("description"),
            role: one("role"),
            policy: one("policy"),
            // Ticked departments (`dep`) and one typed in (`dep_new`).
            departments: pairs
                .iter()
                .filter(|(k, _)| k == "dep" || k == "dep_new")
                .map(|(_, v)| v.trim().to_owned())
                .filter(|v| !v.is_empty())
                .collect::<Vec<_>>()
                .join(", "),
            types: pairs
                .iter()
                .filter(|(k, _)| k == "type")
                .map(|(_, v)| v.clone())
                .collect(),
            per_hour: one("per_hour"),
        }
    }
}

#[derive(Default)]
struct Errors {
    form: String,
    name: String,
    role: String,
    hour: String,
}

async fn render(
    state: &AppState,
    me: &CurrentPrincipal,
    agent: Option<Uuid>,
    f: Input,
    created: Option<Created>,
    e: Errors,
    status: StatusCode,
) -> Response {
    let roles: Vec<(Uuid, String, Vec<String>)> = match crate::timing::db(
        sqlx::query_as("SELECT id, name, permissions FROM role ORDER BY name").fetch_all(&state.db),
    )
    .await
    {
        Ok(r) => r,
        Err(e) => return gate::internal(e),
    };
    let types: Vec<(String, String)> = crate::timing::db(
        sqlx::query_as("SELECT machine_name, label FROM content_type WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only()) ORDER BY label")
            .bind(crate::sites::current())
            .fetch_all(&state.db),
    )
    .await
    .unwrap_or_default();
    let givable: Vec<&(Uuid, String, Vec<String>)> =
        roles.iter().filter(|r| can_give(me, &r.2)).collect();
    let selected = givable
        .iter()
        .find(|r| r.0.to_string() == f.role)
        .copied()
        .or_else(|| super::least_role(&givable));
    let policy = Policy::parse(&f.policy).unwrap_or(Policy::Suggest);
    let may = selected
        .map(|r| api::may_do(&r.2, policy))
        .unwrap_or_default()
        .into_iter()
        .map(|v| MayLine {
            allowed: v["allowed"].as_bool().unwrap_or(false),
            text: s(&v["text"]),
        })
        .collect();
    let title = match agent {
        Some(_) => format!("Change {}", f.name),
        None => "Connect an agent".to_owned(),
    };
    let mut crumbs = vec![
        Crumb::link("People", "/admin/people"),
        Crumb::link("Agents", BASE),
    ];
    if let Some(id) = agent {
        crumbs.push(Crumb::link(f.name.clone(), format!("{BASE}/{id}")));
        crumbs.push(Crumb::here("Change"));
    } else {
        crumbs.push(Crumb::here("Connect an agent"));
    }
    let page = ConnectPage {
        shell: gate::shell(state, me)
            .await
            .at(Section::People, "Agents")
            .crumbs(crumbs),
        title,
        action: match agent {
            Some(id) => format!("{BASE}/{id}/edit"),
            None => format!("{BASE}/new"),
        },
        editing: agent.is_some(),
        roles: givable
            .iter()
            .map(|r| {
                Choice::new(
                    &r.0.to_string(),
                    &r.1,
                    "",
                    selected.is_some_and(|s| s.0 == r.0),
                )
            })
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
        departments: {
            let chosen = split_list(&f.departments);
            let mut known = crate::admin::people::invite::known_departments(state).await;
            for d in &chosen {
                if !known.iter().any(|k| k.eq_ignore_ascii_case(d)) {
                    known.push(d.clone());
                }
            }
            known.sort_by_key(|k| k.to_lowercase());
            known
                .into_iter()
                .map(|k| {
                    let on = chosen.iter().any(|d| d.eq_ignore_ascii_case(&k));
                    (k, on)
                })
                .collect()
        },
        types: types
            .into_iter()
            .map(|(v, l)| TypeBox {
                checked: f.types.contains(&v),
                value: v,
                label: l,
            })
            .collect(),
        per_hour: f.per_hour.clone(),
        may,
        mcp_url: api::mcp_url(state),
        created,
        error: e.form,
        error_name: e.name,
        error_role: e.role,
        error_hour: e.hour,
        cancel: match agent {
            Some(id) => format!("{BASE}/{id}"),
            None => BASE.to_owned(),
        },
        name: f.name,
        description: f.description,
    };
    gate::render_status(status, &page)
}

async fn new_page(State(state): State<AppState>, SignedIn(me): SignedIn) -> Response {
    if let Err(r) = gate::require(&state, &me, permissions::AGENTS_CONNECT, "Agents").await {
        return r;
    }
    render(
        &state,
        &me,
        None,
        Input::default(),
        None,
        Errors::default(),
        StatusCode::OK,
    )
    .await
}

fn agent_input(f: &Input) -> Result<api::AgentInput, Errors> {
    let per_hour = if f.per_hour.is_empty() {
        0
    } else {
        match f.per_hour.parse::<i32>() {
            Ok(n) if (0..=100_000).contains(&n) => n,
            _ => {
                return Err(Errors {
                    hour: "Enter a whole number, or leave it empty for no limit.".into(),
                    ..Errors::default()
                });
            }
        }
    };
    Ok(api::AgentInput {
        name: Some(f.name.clone()),
        description: Some(f.description.clone()),
        connects_as: None,
        role_id: f.role.parse().ok(),
        policy: Some(
            Policy::parse(&f.policy)
                .unwrap_or(Policy::Suggest)
                .as_str()
                .to_owned(),
        ),
        departments: Some(split_list(&f.departments)),
        content_types: Some(f.types.clone()),
        actions_per_hour: Some(per_hour),
        status: None,
        token_days: None,
    })
}

fn api_errors(e: crate::auth::ApiError) -> Errors {
    match e.code {
        "name_required" => Errors {
            name: e.message,
            ..Errors::default()
        },
        "role_required" | "unknown_role" | "role_too_broad" => Errors {
            role: e.message,
            ..Errors::default()
        },
        _ => Errors {
            form: e.message,
            ..Errors::default()
        },
    }
}

async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = gate::require(&state, &me, permissions::AGENTS_CONNECT, "Agents").await {
        return r;
    }
    let f = Input::from_pairs(&pairs);
    let mut input = match agent_input(&f) {
        Ok(i) => i,
        Err(e) => return render(&state, &me, None, f, None, e, StatusCode::BAD_REQUEST).await,
    };
    input.connects_as = Some("API token".into());
    match api::create(State(state.clone()), me.clone(), ApiJson(input)).await {
        Ok((_, axum::Json(v))) => {
            let clock = crate::admin::people::fmt::Clock::load(&state.db).await;
            let expires = super::time(&v["token_expires_at"])
                .zip(clock.ok())
                .map(|(t, c)| c.date(t))
                .unwrap_or_default();
            let created = Created {
                token: s(&v["token"]),
                expires,
                agent_href: format!("{BASE}/{}", s(&v["agent"]["id"])),
            };
            render(
                &state,
                &me,
                None,
                f,
                Some(created),
                Errors::default(),
                StatusCode::CREATED,
            )
            .await
        }
        Err(e) if e.status.is_server_error() => gate::api_problem(e),
        Err(e) => {
            let status = e.status;
            render(&state, &me, None, f, None, api_errors(e), status).await
        }
    }
}

async fn edit_page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
) -> Response {
    if let Err(r) = gate::require(&state, &me, permissions::AGENTS_CONNECT, "Agents").await {
        return r;
    }
    let v = match api::detail(State(state.clone()), me.clone(), Path(id)).await {
        Ok(axum::Json(v)) => v,
        Err(e) => return gate::api_problem(e),
    };
    let list = |v: &serde_json::Value| -> Vec<String> {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let n = v["limits"]["actions_per_hour"].as_i64().unwrap_or(0);
    let f = Input {
        name: s(&v["name"]),
        description: s(&v["description"]),
        role: s(&v["roles"][0]["id"]),
        policy: s(&v["policy"]),
        departments: list(&v["limits"]["departments"]).join(", "),
        types: list(&v["limits"]["content_types"]),
        per_hour: if n > 0 { n.to_string() } else { String::new() },
    };
    render(
        &state,
        &me,
        Some(id),
        f,
        None,
        Errors::default(),
        StatusCode::OK,
    )
    .await
}

async fn save(
    State(state): State<AppState>,
    headers: HeaderMap,
    SignedIn(me): SignedIn,
    Path(id): Path<Uuid>,
    Form(pairs): Form<Vec<(String, String)>>,
) -> Response {
    if let Err(r) = gate::same_origin(&headers, &state) {
        return r;
    }
    if let Err(r) = gate::require(&state, &me, permissions::AGENTS_CONNECT, "Agents").await {
        return r;
    }
    let f = Input::from_pairs(&pairs);
    let input = match agent_input(&f) {
        Ok(i) => i,
        Err(e) => return render(&state, &me, Some(id), f, None, e, StatusCode::BAD_REQUEST).await,
    };
    match api::update(State(state.clone()), me.clone(), Path(id), ApiJson(input)).await {
        Ok(_) => gate::see_other(&format!("{BASE}/{id}?done=saved")),
        Err(e) if e.status == StatusCode::NOT_FOUND || e.status.is_server_error() => {
            gate::api_problem(e)
        }
        Err(e) => {
            let status = e.status;
            render(&state, &me, Some(id), f, None, api_errors(e), status).await
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn per_hour_must_be_a_number() {
        let f = Input {
            name: "A".into(),
            per_hour: "lots".into(),
            ..Input::default()
        };
        assert!(agent_input(&f).is_err());
        let f = Input {
            name: "A".into(),
            per_hour: "30".into(),
            departments: "Clerk's office, Planning".into(),
            ..Input::default()
        };
        let i = agent_input(&f).ok().unwrap();
        assert_eq!(i.actions_per_hour, Some(30));
        assert_eq!(i.departments.unwrap().len(), 2);
    }
}
