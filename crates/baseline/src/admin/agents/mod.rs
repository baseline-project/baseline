//! The agent screens: P07 Agents, P08 Connect an agent, P09 Agent, P10 Waiting for approval,
//! R07 Agent activity, and the OAuth consent page `/admin/agents/authorize` (no frame: built
//! from the kit's bare layout).
//!
//! They sit on the agents JSON API (`crate::agents::api`) and call its handlers directly, so a
//! screen and its MCP tool check the same permissions and show the same data.
use crate::admin::people::fmt::{self, Clock};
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

/// How much an agent may do alone, least to most (P08 and the consent page agree).
pub(crate) const POLICIES: &[(&str, &str)] = &[
    (
        "read_only",
        "It can read what its role allows, and change nothing.",
    ),
    (
        "suggest",
        "It proposes changes. A person approves each one.",
    ),
    ("draft", "It can write drafts. A person publishes them."),
    (
        "act_alone",
        "It can publish and change content in its role without asking.",
    ),
];

/// The default role for a new agent: the least role that can still edit content (so "Suggest
/// only" means something), else the role with the fewest permissions.
pub(crate) fn least_role<'a>(
    roles: &[&'a (uuid::Uuid, String, Vec<String>)],
) -> Option<&'a (uuid::Uuid, String, Vec<String>)> {
    let broad =
        |r: &&&(uuid::Uuid, String, Vec<String>)| r.2.iter().any(|p| p == "*" || p.ends_with(".*"));
    roles
        .iter()
        .filter(|r| !broad(r))
        .filter(|r| crate::admin::people::roles::grants(&r.2, "content.edit"))
        .min_by_key(|r| (r.2.len(), r.1.to_lowercase()))
        .or_else(|| {
            roles
                .iter()
                .filter(|r| !r.2.is_empty() && !broad(r))
                .min_by_key(|r| r.2.len())
        })
        .or(roles.first())
        .copied()
}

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

/// What a call did, in the audit log's words: "Suggested a change to", "Edited", "Read".
/// A call that waits for a person "Asked to …".
pub(crate) fn call_words(tool: &str, result: &str) -> String {
    let done = match tool {
        "content.list" | "content.counts" => "Listed content",
        "content.get" => "Read",
        "content.revisions.list" | "content.revisions.get" => "Read the revisions of",
        "content.compare" => "Compared revisions of",
        "content.create" => "Created",
        "content.draft.save" => "Edited",
        "content.transition" => "Moved through the workflow",
        "content.path.set" => "Changed the address of",
        "content.trash" => "Moved to the trash",
        "content.untrash" => "Took out of the trash",
        "content.delete" => "Deleted for good",
        "content.revisions.restore" => "Restored an earlier revision of",
        "content.suggestions.list" => "Read the suggestions on",
        "content.suggestions.create" => "Suggested a change to",
        "agents.me" | "agents.tools" => "Checked what it may do",
        t if t.ends_with(".list") || t.ends_with(".get") => "Read",
        _ => "",
    };
    let done = if done.is_empty() {
        crate::admin::people::audit::words(tool, None)
    } else {
        done.to_owned()
    };
    match result {
        "waiting" => {
            let mut c = done.chars();
            match c.next() {
                Some(f) => format!("Asked to {}{}", f.to_lowercase(), c.as_str())
                    .replace("Asked to edited", "Asked to edit")
                    .replace("Asked to created", "Asked to create")
                    .replace("Asked to moved", "Asked to move")
                    .replace("Asked to deleted", "Asked to delete")
                    .replace("Asked to changed", "Asked to change"),
                None => "Asked".into(),
            }
        }
        _ => done,
    }
}

/// "Suggested a change to Transfer station hours" (P07's last action).
pub(crate) fn did(tool: &str, result: &str, target: &str) -> String {
    let words = call_words(tool, result);
    if target.is_empty() {
        words
    } else {
        format!("{words} {target}")
    }
}

/// One call from `calls_page` as a line on P09 or R07.
pub struct CallLine {
    pub when: String,
    pub agent: String,
    pub agent_href: String,
    pub tool: String,
    pub title: String,
    /// The audit log's words for it: "Suggested a change to".
    pub words: String,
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
                        words: call_words(&tool, c["result"].as_str().unwrap_or("")),
                        // A list or a check has no item: a dash, not "a deleted item".
                        item: match (label.is_empty(), c["target"]["id"].as_str()) {
                            (false, _) => label,
                            (true, Some(id)) if !id.is_empty() => "A deleted item".into(),
                            _ => "—".into(),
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
        assert_eq!(
            call_words("content.suggestions.create", "done"),
            "Suggested a change to"
        );
        assert_eq!(call_words("content.draft.save", "waiting"), "Asked to edit");
        assert_eq!(did("content.list", "done", ""), "Listed content");
    }
}
