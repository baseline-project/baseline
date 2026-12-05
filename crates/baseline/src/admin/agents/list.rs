//! P07 People › Agents: what agents are, the MCP address with Copy, how many tools the
//! registry has, the requests waiting for approval (one "Review" each, opening P10), and the
//! agents table.
use super::{BASE, access_mark, roles_label, s, time};
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::admin::people::fmt::{self, Clock};
use crate::agents::{api, approvals};
use crate::auth::permissions;
use crate::manifest::{Auth, Route, Routes};
use askama::Template;
use axum::{extract::State, response::Response, routing::get};
use baseline_ui::{Crumb, Section, Shell};
use serde_json::Value;

const T: &[&str] = &["crates/baseline/templates/admin/agents/list.html"];

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: BASE,
            auth: Auth::Admin,
            templates: T,
            ..Route::GET
        },
        get(page),
    )
}

pub struct Waiting {
    pub agent: String,
    pub verb: String,
    pub target: String,
    pub target_href: String,
    pub summary: String,
    pub review_href: String,
}

pub struct AgentLine {
    pub href: String,
    pub name: String,
    pub connects_as: String,
    pub role: String,
    pub alone: String,
    pub last: String,
    pub mark: &'static str,
    pub access: &'static str,
    pub when: String,
}

#[derive(Template)]
#[template(path = "admin/agents/list.html")]
struct AgentsPage {
    shell: Shell,
    mcp_url: String,
    tools: String,
    waiting: Vec<Waiting>,
    waiting_total: i64,
    can_review: bool,
    can_connect: bool,
    agents: Vec<AgentLine>,
}

/// "wants to publish" from an approval's verb.
pub(crate) fn wants(verb: &str) -> String {
    match verb {
        "change" => "wants to change".into(),
        "create" => "wants to create".into(),
        "delete" => "wants to delete".into(),
        "publish" => "wants to publish".into(),
        v => format!("wants to {}", v.replace('_', " ")),
    }
}

pub(crate) fn target_href(target: &Value) -> String {
    match (target["type"].as_str(), target["id"].as_str()) {
        (Some("content_item"), Some(id)) if !id.is_empty() => format!("/admin/content/{id}"),
        _ => String::new(),
    }
}

pub(crate) fn waiting_line(a: &Value) -> Waiting {
    let label = s(&a["target"]["label"]);
    Waiting {
        agent: s(&a["agent"]["name"]),
        verb: wants(a["verb"].as_str().unwrap_or("change")),
        target: if label.is_empty() {
            s(&a["operation"])
        } else {
            label
        },
        target_href: target_href(&a["target"]),
        summary: s(&a["summary"]),
        review_href: format!(
            "{}?show={}#req-{}",
            super::approvals::BASE,
            s(&a["id"]),
            s(&a["id"])
        ),
    }
}

async fn page(State(state): State<AppState>, SignedIn(me): SignedIn) -> Response {
    if let Err(r) = gate::require(&state, &me, permissions::PEOPLE_VIEW, "Agents").await {
        return r;
    }
    let can_review = me.can(permissions::AGENTS_REVIEW);
    let waiting = async {
        if can_review {
            approvals::list(&state.db, "pending", None, None, 5)
                .await
                .ok()
        } else {
            None
        }
    };
    let (list, waiting, clock) = tokio::join!(
        api::list(State(state.clone()), me.clone()),
        waiting,
        Clock::load(&state.db)
    );
    let list = match list {
        Ok(axum::Json(v)) => v,
        Err(e) => return gate::api_problem(e),
    };
    let clock = match clock {
        Ok(c) => c,
        Err(e) => return gate::internal(e),
    };
    let waiting = waiting.unwrap_or(Value::Null);
    let agents = list["items"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|g| {
                    let status = g["status"].as_str().unwrap_or("active");
                    let (mark, access) = access_mark(status);
                    let policy = s(&g["policy_label"]);
                    let last = &g["last_action"];
                    let at = time(&last["at"]);
                    AgentLine {
                        href: format!("{BASE}/{}", s(&g["id"])),
                        name: s(&g["name"]),
                        connects_as: s(&g["connects_as"]),
                        role: roles_label(&g["roles"]),
                        alone: match (status, time(&g["token_expires_at"])) {
                            ("expired", Some(t)) => format!("{policy}, expired {}", clock.day(t)),
                            _ => policy,
                        },
                        last: if last.is_null() {
                            "Nothing yet".into()
                        } else {
                            super::did(
                                last["tool"].as_str().unwrap_or(""),
                                last["result"].as_str().unwrap_or(""),
                                last["target_label"].as_str().unwrap_or(""),
                            )
                        },
                        mark,
                        access,
                        when: at.map(|t| clock.ago(t)).unwrap_or_default(),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let page = AgentsPage {
        shell: gate::shell(&state, &me)
            .await
            .at(Section::People, "Agents")
            .crumbs(vec![
                Crumb::link("People", "/admin/people"),
                Crumb::here("Agents"),
            ]),
        mcp_url: s(&list["mcp_url"]),
        tools: format!(
            "{}. Every screen in this admin has a matching tool.",
            fmt::count(list["tools"].as_i64().unwrap_or(0), "tool", "tools")
        ),
        waiting: waiting["items"]
            .as_array()
            .map(|a| a.iter().map(waiting_line).collect())
            .unwrap_or_default(),
        waiting_total: waiting["counts"]["all"].as_i64().unwrap_or(0),
        can_review,
        can_connect: me.can(permissions::AGENTS_CONNECT),
        agents,
    };
    gate::render(&page)
}
