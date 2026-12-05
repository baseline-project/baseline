//! R07 Reports › Agent activity: today's MCP and API calls by agent (calls, changes made,
//! waiting, declined, errors), then every recent call by agent, tool and result, filterable,
//! 25 to a page.
use super::{BASE as AGENTS, call_lines, s};
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::admin::people::fmt::Clock;
use crate::agents::api;
use crate::auth::permissions;
use crate::manifest::{Auth, Route, Routes};
use askama::Template;
use axum::{
    extract::{Query, State},
    response::Response,
    routing::get,
};
use baseline_ui::{Choice, Crumb, Section, Shell};
use serde::Deserialize;
use uuid::Uuid;

pub const BASE: &str = "/admin/reports/agent-activity";
const T: &[&str] = &["crates/baseline/templates/admin/agents/activity.html"];
const PER_PAGE: i64 = 25;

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

pub struct SummaryLine {
    pub name: String,
    pub href: String,
    pub calls: i64,
    pub changes: i64,
    pub waiting: i64,
    pub declined: i64,
    pub errors: i64,
}

#[derive(Template)]
#[template(path = "admin/agents/activity.html")]
struct ActivityPage {
    shell: Shell,
    summary: Vec<SummaryLine>,
    calls: Vec<super::CallLine>,
    agents: Vec<Choice>,
    results: Vec<Choice>,
    in_use: usize,
    filter_summary: String,
    next_href: String,
    first_href: String,
    first_label: &'static str,
    range: String,
    zone: String,
}

#[derive(Deserialize, Default)]
struct PageQuery {
    #[serde(default)]
    agent: Option<String>,
    #[serde(default)]
    result: Option<String>,
    #[serde(default)]
    before: Option<Uuid>,
    /// The page number, for the range ("26–50").
    #[serde(default)]
    p: Option<i64>,
}

const RESULTS: &[(&str, &str)] = &[
    ("", "All results"),
    ("done", "Done"),
    ("waiting", "Waiting for approval"),
    ("suggested", "Suggested"),
    ("declined", "Declined"),
    ("denied", "Refused"),
    ("error", "Error"),
];

async fn page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Query(q): Query<PageQuery>,
) -> Response {
    if let Err(r) = gate::require(&state, &me, permissions::AGENTS_REVIEW, "Agent activity").await {
        return r;
    }
    let agent: Option<Uuid> = q.agent.as_deref().and_then(|a| a.parse().ok());
    let page_n = if q.before.is_some() {
        q.p.unwrap_or(2).max(2)
    } else {
        1
    };
    let result = q
        .result
        .as_deref()
        .filter(|r| RESULTS.iter().any(|(k, _)| !k.is_empty() && k == r))
        .map(str::to_owned);
    let pq = api::PageQuery {
        before: q.before,
        limit: Some(PER_PAGE),
        agent,
        tool: None,
        result: result.clone(),
    };
    let (summary, calls, clock) = tokio::join!(
        api::calls_summary(State(state.clone()), me.clone()),
        api::calls_list(State(state.clone()), me.clone(), Query(pq)),
        Clock::load(&state.db)
    );
    let (summary, calls, clock) = match (summary, calls, clock) {
        (Ok(axum::Json(a)), Ok(axum::Json(b)), Ok(c)) => (a, b, c),
        (Err(e), _, _) | (_, Err(e), _) => return gate::api_problem(e),
        (_, _, Err(e)) => return gate::internal(e),
    };
    let summary: Vec<SummaryLine> = summary["items"]
        .as_array()
        .map(|a| {
            a.iter()
                .map(|r| SummaryLine {
                    name: s(&r["agent"]["name"]),
                    href: format!("{AGENTS}/{}", s(&r["agent"]["id"])),
                    calls: r["calls_today"].as_i64().unwrap_or(0),
                    changes: r["changes_made"].as_i64().unwrap_or(0),
                    waiting: r["waiting_for_approval"].as_i64().unwrap_or(0),
                    declined: r["declined"].as_i64().unwrap_or(0),
                    errors: r["errors"].as_i64().unwrap_or(0),
                })
                .collect()
        })
        .unwrap_or_default();
    let mut agents = vec![Choice::new("", "All agents", "", agent.is_none())];
    let names: Vec<(Uuid, String)> = summary
        .iter()
        .filter_map(|l| {
            l.href
                .rsplit('/')
                .next()
                .and_then(|i| i.parse().ok())
                .map(|i| (i, l.name.clone()))
        })
        .collect();
    let mut sorted = names.clone();
    sorted.sort_by_key(|(_, n)| n.to_lowercase());
    for (id, name) in &sorted {
        agents.push(Choice::new(&id.to_string(), name, "", agent == Some(*id)));
    }
    let res = result.as_deref().unwrap_or("");
    let results: Vec<Choice> = RESULTS
        .iter()
        .map(|(k, l)| Choice::new(k, l, "", res == *k))
        .collect();
    let mut keep = vec![];
    if let Some(a) = agent {
        keep.push(format!("agent={a}"));
    }
    if !res.is_empty() {
        keep.push(format!("result={res}"));
    }
    let keep_q = keep.join("&");
    let filter_summary = {
        let mut parts = vec![];
        if let Some(c) = agents.iter().find(|c| c.selected && !c.value.is_empty()) {
            parts.push(c.label.clone());
        }
        if let Some(c) = results.iter().find(|c| c.selected && !c.value.is_empty()) {
            parts.push(c.label.clone());
        }
        if parts.is_empty() {
            "Nothing filtered".to_owned()
        } else {
            parts.join(" · ")
        }
    };
    let page = ActivityPage {
        shell: gate::shell(&state, &me)
            .await
            .at(Section::Reports, "Agent activity")
            .crumbs(vec![
                Crumb::link("Reports", Section::Reports.href()),
                Crumb::here("Agent activity"),
            ]),
        summary,
        range: {
            let n = calls["items"].as_array().map_or(0, |a| a.len()) as i64;
            let start = (page_n - 1) * PER_PAGE + 1;
            if n == 0 {
                String::new()
            } else {
                format!("{}–{}", start, start + n - 1)
            }
        },
        first_label: if page_n > 2 { "Newest" } else { "Previous" },
        calls: call_lines(&calls["items"], &clock),
        in_use: keep.len(),
        agents,
        results,
        filter_summary,
        next_href: calls["next_before"]
            .as_str()
            .map(|b| {
                if keep_q.is_empty() {
                    format!("{BASE}?before={b}&p={}#calls-title", page_n + 1)
                } else {
                    format!("{BASE}?{keep_q}&before={b}&p={}#calls-title", page_n + 1)
                }
            })
            .unwrap_or_default(),
        first_href: if q.before.is_some() {
            if keep_q.is_empty() {
                format!("{BASE}#calls-title")
            } else {
                format!("{BASE}?{keep_q}#calls-title")
            }
        } else {
            String::new()
        },
        zone: clock.zone.clone(),
    };
    gate::render(&page)
}
