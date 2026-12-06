//! Agents: principals that act through the API or MCP, like people, with a role and a policy.
//!
//! "Agents can do anything a person can do here, and nothing more. Each agent gets a role,
//! like a person. You choose whether it can act alone, or whether a person approves first.
//! Everything it does is in the audit log." (P07)
//!
//! - `tokens`: bearer tokens (`bl_agt_…`), hashed at rest, with expiry, revocation and
//!   last-used. `CurrentPrincipal` resolves them, so every API works for an agent with its role.
//! - `gate`: the one place agent calls are checked, for HTTP and MCP alike: token, permission
//!   (naming the roles that have it when it's missing), limits, then the policy. A write the
//!   policy doesn't allow becomes an approval request, or suggestions for "suggest only".
//! - `approvals`: requests waiting for a person (P10); approving replays the exact request as
//!   the agent, credited to both.
//! - `calls`: the call log (`agent_call`, R07): tool, argument summary, result and duration.
//! - `api`: the JSON API for P07–P10 and R07, and its operations.
//! - `dev`: the load-test agent.
//!
//! # Policies
//!
//! | Policy | Reads | Suggestions | Drafts | Publish, delete, structure, people |
//! |---|---|---|---|---|
//! | `act_alone` | yes | yes | yes | yes |
//! | `draft` | yes | yes | yes | approval request |
//! | `suggest` | yes | yes | section edits become suggestions; other drafts wait | approval request |
//! | `read_only` | yes | refused | refused | refused |
//!
//! The role still decides what is possible at all: a policy never adds a permission.

pub mod api;
pub mod approvals;
pub mod calls;
pub mod dev;
pub mod gate;
pub mod tokens;

#[cfg(test)]
pub(crate) mod site_tests;

use crate::mcp::registry::Effect;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// See agent requests (P10) and agent activity (R07), and decide on requests.
pub const PERM_REVIEW: &str = crate::auth::permissions::AGENTS_REVIEW;

/// How much an agent may do alone (P08 step 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Policy {
    ActAlone,
    Draft,
    Suggest,
    ReadOnly,
}

/// What the gate does with one call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Decision {
    Allow,
    /// Store it and wait for a person.
    Approve,
    /// Turn it into suggestions if it is only section edits, else wait for a person.
    SuggestOrApprove,
    Deny,
}

impl Policy {
    pub const ALL: [Policy; 4] = [
        Policy::ActAlone,
        Policy::Draft,
        Policy::Suggest,
        Policy::ReadOnly,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Policy::ActAlone => "act_alone",
            Policy::Draft => "draft",
            Policy::Suggest => "suggest",
            Policy::ReadOnly => "read_only",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.as_str() == s)
    }

    /// As P07 and P08 put it.
    pub fn label(self) -> &'static str {
        match self {
            Policy::ActAlone => "Act alone within its role",
            Policy::Draft => "Draft, people publish",
            Policy::Suggest => "Suggest only",
            Policy::ReadOnly => "Read only",
        }
    }

    pub fn decide(self, effect: Effect) -> Decision {
        use Decision::*;
        match (self, effect) {
            (_, Effect::Read) => Allow,
            (Policy::ReadOnly, _) => Deny,
            (Policy::ActAlone, _) => Allow,
            (_, Effect::Suggest) => Allow,
            (Policy::Draft, Effect::Draft) => Allow,
            (Policy::Suggest, Effect::Draft) => SuggestOrApprove,
            (Policy::Draft | Policy::Suggest, _) => Approve,
        }
    }
}

/// The calling agent, as the gate resolved it. In request extensions next to
/// `CurrentPrincipal`.
#[derive(Clone, Debug)]
pub struct AgentCtx {
    pub id: Uuid,
    pub name: String,
    pub policy: Policy,
    /// The token it called with; `None` when a person's approval replays a request.
    pub token_id: Option<Uuid>,
    pub content_types: Vec<String>,
    pub departments: Vec<String>,
    pub actions_per_hour: i32,
    pub roles: Vec<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    Http,
    Mcp,
    Approval,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Via::Http => "http",
            Via::Mcp => "mcp",
            Via::Approval => "approval",
        }
    }
}

/// How a request reached the gate. Absent means plain HTTP.
#[derive(Clone, Copy, Debug)]
pub struct CallOrigin {
    pub via: Via,
    /// `(approval id, person)` when a person approved this exact request.
    pub approved: Option<(Uuid, Uuid)>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_table() {
        use Decision::*;
        use Effect::*;
        let row = |p: Policy| [Read, Suggest, Draft, Publish, Delete, Admin].map(|e| p.decide(e));
        assert_eq!(row(Policy::ActAlone), [Allow; 6]);
        assert_eq!(
            row(Policy::Draft),
            [Allow, Allow, Allow, Approve, Approve, Approve]
        );
        assert_eq!(
            row(Policy::Suggest),
            [Allow, Allow, SuggestOrApprove, Approve, Approve, Approve]
        );
        assert_eq!(row(Policy::ReadOnly), [Allow, Deny, Deny, Deny, Deny, Deny]);
        for p in Policy::ALL {
            assert_eq!(Policy::parse(p.as_str()), Some(p));
        }
    }
}
