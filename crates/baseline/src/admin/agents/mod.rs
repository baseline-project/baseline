//! The agent screens: P07 Agents, P08 Connect an agent, P09 Agent, P10 Waiting for approval,
//! R07 Agent activity, and the OAuth consent page `/admin/agents/authorize` (no frame: built
//! from the kit's bare layout).
//!
//! They sit on the agents JSON API (`crate::agents::api`) and call its handlers directly, so a
//! screen and its MCP tool check the same permissions and show the same data.
use crate::admin::people::fmt::{self, Clock};
use crate::mcp::registry::registry;
use chrono::{DateTime, Utc};
use serde_json::Value;

pub mod activity;
pub mod agent;
pub mod approvals;
pub mod authorize;
pub mod connect;
pub mod list;

pub const BASE: &str = "/admin/people/agents";

pub fn routes(r: crate::manifest::Routes) -> crate::manifest::Routes {
    let r = list::routes(r);
    let r = connect::routes(r);
    let r = approvals::routes(r);
    let r = activity::routes(r);
    let r = authorize::routes(r);
    agent::routes(r)
}

pub(crate) const FORM: &str = "application/x-www-form-urlencoded";

pub(crate) fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

pub(crate) fn time(v: &Value) -> Option<DateTime<Utc>> {
    v.as_str().and_then(|t| t.parse().ok())
}

/// "Editor: Services" from the API's `roles`.
pub(crate) fn roles_label(roles: &Value) -> String {
    let list: Vec<String> = roles
        .as_array()
        .map(|a| {
            a.iter()
                .map(|r| {
                    let deps: Vec<String> = r["departments"]
                        .as_array()
                        .map(|d| {
                            d.iter()
                                .filter_map(|x| x.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default();
                    fmt::role_label(r["name"].as_str().unwrap_or("A role"), &deps)
                })
                .collect()
        })
        .unwrap_or_default();
    if list.is_empty() {
        "No role".into()
    } else {
        list.join(", ")
    }
}

/// A call's result as R07 and P09 show it: (mark kind, words).
pub(crate) fn result_mark(result: &str, approved_by: Option<&str>) -> (&'static str, String) {
    match result {
        "done" => match approved_by {
            Some(n) if !n.is_empty() => (
                "active",
                format!("Accepted by {}", n.split_whitespace().next().unwrap_or(n)),
            ),
            _ => ("active", "Done".into()),
        },
        "waiting" => ("in-review", "Waiting for approval".into()),
        "suggested" => ("in-review", "Suggested".into()),
        "declined" => ("archived", "Declined".into()),
        "denied" => ("warning", "Refused".into()),
        _ => ("error", "Error".into()),
    }
}

/// Access, as P07 shows it: (mark kind, words).
pub(crate) fn access_mark(status: &str) -> (&'static str, &'static str) {
    match status {
        "active" => ("active", "Active"),
        "expired" => ("expired", "Expired"),
        _ => ("off", "Paused"),
    }
}

/// "Saved a draft of Transfer station hours".
pub(crate) fn did(tool: &str, target: &str) -> String {
    let title = registry().get(tool).map(|o| o.title).unwrap_or(tool);
    if target.is_empty() {
        title.to_owned()
    } else {
        format!("{title}: {target}")
    }
}

/// One call from `calls_page` as a line on P09 or R07.
pub struct CallLine {
    pub when: String,
    pub agent: String,
    pub agent_href: String,
    pub tool: String,
    pub title: String,
    pub item: String,
    pub mark: &'static str,
    pub result: String,
}

pub(crate) fn call_lines(items: &Value, clock: &Clock) -> Vec<CallLine> {
    items
        .as_array()
        .map(|a| {
            a.iter()
                .map(|c| {
                    let (mark, result) = result_mark(
                        c["result"].as_str().unwrap_or(""),
                        c["approved_by"]["name"].as_str(),
                    );
                    let at = time(&c["at"]).unwrap_or(clock.now);
                    let tool = s(&c["tool"]);
                    let label = s(&c["target"]["label"]);
                    CallLine {
                        when: clock.call_time(at.with_timezone(&clock.offset).naive_local()),
                        agent: s(&c["agent"]["name"]),
                        agent_href: format!("{BASE}/{}", s(&c["agent"]["id"])),
                        title: s(&c["title"]),
                        item: if label.is_empty() {
                            match c["target"]["type"].as_str() {
                                Some("content_item") => "A deleted item".into(),
                                _ => String::from("—"),
                            }
                        } else {
                            label
                        },
                        tool,
                        mark,
                        result,
                    }
                })
                .collect()
        })
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn words() {
        assert_eq!(
            roles_label(&json!([{"name": "Editor", "departments": ["Services"]}])),
            "Editor: Services"
        );
        assert_eq!(
            result_mark("done", Some("Dana Okafor")).1,
            "Accepted by Dana"
        );
        assert_eq!(result_mark("declined", None).0, "archived");
    }
}
