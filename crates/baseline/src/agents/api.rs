//! The agents JSON API (P07 Agents, P08 Connect an agent, P09 Agent, P10 Waiting for
//! approval, R07 Agent activity), and its operations for the registry.
//!
//! | Method and path | What |
//! |---|---|
//! | `GET, POST /api/v1/agents` | the agents table (P07); connect an agent and get its token (P08) |
//! | `GET /api/v1/agents/tools` | every tool, as `/mcp` lists them, and the MCP address |
//! | `GET /api/v1/agents/me` | the calling agent: role, policy, limits, what it may do |
//! | `GET, PATCH /api/v1/agents/{id}` | one agent (P09); change it, pause or resume it |
//! | `GET /api/v1/agents/{id}/activity` | everything it has done (P09) |
//! | `GET, POST /api/v1/agents/{id}/tokens` | its tokens; renew (a new token, shown once) |
//! | `DELETE /api/v1/agents/{id}/tokens/{token_id}` | revoke one token |
//! | `POST /api/v1/agents/{id}/revoke` | revoke every token |
//! | `GET /api/v1/agents/calls`, `.../calls/summary` | agent activity (R07) |
//! | `GET /api/v1/agents/approvals`, `.../{id}` | waiting for approval (P10) |
//! | `POST /api/v1/agents/approvals/{id}/approve`, `.../decline` | decide (people only) |
use super::{PERM_REVIEW, Policy, approvals, tokens};
use crate::AppState;
use crate::auth::{
    ApiError, ApiJson, ApiResult, CurrentPrincipal, PrincipalKind, audit,
    permissions::{AGENTS_CONNECT, PEOPLE_VIEW},
};
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::mcp::dispatch::Dispatch;
use crate::mcp::registry::{
    Effect, Op, array, boolean, integer, obj, one_of, registry, string, uuid,
};
use axum::{
    Extension, Json,
    extract::{Path, Query, State},
    http::StatusCode,
    routing::{delete, get, patch, post},
};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

/// Tokens made on the agent's page last this long unless the request says otherwise.
pub const DEFAULT_TOKEN_DAYS: i64 = 90;
pub const MAX_TOKEN_DAYS: i64 = 365;

// --- Routes ---------------------------------------------------------------------------------

const JSON: &str = "application/json";
const NO_SUCH_ID: &str = "01938a00-0000-7000-8000-0000000000ff";
const AGENT: &[(&str, &str)] = &[("id", super::dev::LOADTEST_AGENT_ID_STR)];
const ADMIN_GET: Route = Route {
    auth: Auth::Admin,
    kind: Kind::Json,
    ..Route::GET
};
const fn write(method: Method, path: &'static str, data: &'static str, status: u16) -> Route {
    Route {
        method,
        path,
        body: Some(Body {
            content_type: JSON,
            data,
        }),
        expect_status: status,
        load_test: false, // writes
        ..ADMIN_GET
    }
}

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/api/v1/agents",
            ..ADMIN_GET
        },
        get(list),
    )
    .add(
        write(
            Method::Post,
            "/api/v1/agents",
            r#"{"name":"Sample agent","role_id":"01938a00-0000-7000-8000-00000000a361","policy":"read_only"}"#,
            201,
        ),
        post(create),
    )
    .add(
        Route {
            path: "/api/v1/agents/tools",
            ..ADMIN_GET
        },
        get(tools),
    )
    .add(
        Route {
            path: "/api/v1/agents/me",
            expect_status: 400, // the load-test administrator is a person
            ..ADMIN_GET
        },
        get(me),
    )
    .add(
        Route {
            path: "/api/v1/agents/calls",
            ..ADMIN_GET
        },
        get(calls_list),
    )
    .add(
        Route {
            path: "/api/v1/agents/calls/summary",
            ..ADMIN_GET
        },
        get(calls_summary),
    )
    .add(
        Route {
            path: "/api/v1/agents/approvals",
            ..ADMIN_GET
        },
        get(approvals_list),
    )
    .add(
        Route {
            path: "/api/v1/agents/approvals/{id}",
            params: &[("id", NO_SUCH_ID)],
            expect_status: 404,
            ..ADMIN_GET
        },
        get(approval_get),
    )
    .add(
        Route {
            params: &[("id", NO_SUCH_ID)],
            ..write(Method::Post, "/api/v1/agents/approvals/{id}/approve", "{}", 404)
        },
        post(approve),
    )
    .add(
        Route {
            params: &[("id", NO_SUCH_ID)],
            ..write(
                Method::Post,
                "/api/v1/agents/approvals/{id}/decline",
                r#"{"reason":"Not now"}"#,
                404,
            )
        },
        post(decline),
    )
    .add(
        Route {
            path: "/api/v1/agents/{id}",
            params: AGENT,
            ..ADMIN_GET
        },
        get(detail),
    )
    .add(
        Route {
            params: AGENT,
            ..write(Method::Patch, "/api/v1/agents/{id}", "{}", 200)
        },
        patch(update),
    )
    .add(
        Route {
            path: "/api/v1/agents/{id}/activity",
            params: AGENT,
            ..ADMIN_GET
        },
        get(activity),
    )
    .add(
        Route {
            path: "/api/v1/agents/{id}/tokens",
            params: AGENT,
            ..ADMIN_GET
        },
        get(tokens_list),
    )
    .add(
        Route {
            params: AGENT,
            ..write(Method::Post, "/api/v1/agents/{id}/tokens", "{}", 201)
        },
        post(token_create),
    )
    .add(
        Route {
            params: &[
                ("id", super::dev::LOADTEST_AGENT_ID_STR),
                ("token_id", NO_SUCH_ID),
            ],
            body: None,
            ..write(Method::Delete, "/api/v1/agents/{id}/tokens/{token_id}", "", 404)
        },
        delete(token_revoke),
    )
    .add(
        Route {
            params: &[("id", NO_SUCH_ID)],
            body: None,
            ..write(Method::Post, "/api/v1/agents/{id}/revoke", "", 404)
        },
        post(revoke_all),
    )
}

// --- Operations -----------------------------------------------------------------------------

fn agent_id() -> Value {
    uuid("The agent's id")
}

fn agent_fields() -> Value {
    json!({
        "name": string("What people call it, e.g. Permit Desk agent"),
        "description": string("What it is for"),
        "connects_as": string("How it connects, e.g. Claude, over MCP"),
        "role_id": uuid("Its role, from people.roles.list. You can only give a role whose permissions you have."),
        "policy": one_of(
            "How much it can do alone: act_alone, draft (people publish), suggest (people approve each change), read_only",
            &["act_alone", "draft", "suggest", "read_only"],
        ),
        "departments": array("Limit it to these departments", json!({"type": "string"})),
        "content_types": array("Limit its changes to these content types (machine names)", json!({"type": "string"})),
        "actions_per_hour": integer("Changes per hour before it stops; 0 for no limit"),
    })
}

const VIEW: Op = Op {
    permission: Some(PEOPLE_VIEW),
    ..Op::GET
};
const REVIEW: Op = Op {
    permission: Some(PERM_REVIEW),
    ..Op::GET
};

pub const OPS: &[Op] = &[
    Op {
        name: "agents.list",
        title: "List agents",
        description: "Agents with role, policy, status and last action, plus the MCP address and how many requests wait for approval.",
        path: "/api/v1/agents",
        ..VIEW
    },
    Op {
        name: "agents.create",
        title: "Connect an agent",
        description: "Adds an agent with a role, a policy and limits, and returns its token (shown only once).",
        path: "/api/v1/agents",
        permission: Some(AGENTS_CONNECT),
        input: || {
            let mut p = agent_fields();
            p["token_days"] = integer("How long its token lasts, 1 to 365 days; default 90");
            obj(p, &["name", "role_id"])
        },
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "agents.tools",
        title: "List tools",
        description: "Every tool this server has, with the permission each needs. The same list as tools/list.",
        path: "/api/v1/agents/tools",
        ..Op::GET
    },
    Op {
        name: "agents.me",
        title: "About this agent",
        description: "The calling agent: its role, policy, limits and what it may do. Start here.",
        path: "/api/v1/agents/me",
        ..Op::GET
    },
    Op {
        name: "agents.get",
        title: "Get an agent",
        description: "One agent: role, policy, limits, token, what it may do, and its last action. Needs people.view, except for the calling agent itself.",
        path: "/api/v1/agents/{id}",
        input: || obj(json!({"id": agent_id()}), &["id"]),
        ..Op::GET
    },
    Op {
        name: "agents.update",
        title: "Change an agent",
        description: "Changes the fields given. `status: suspended` pauses it; `active` resumes it.",
        method: Method::Patch,
        path: "/api/v1/agents/{id}",
        permission: Some(AGENTS_CONNECT),
        input: || {
            let mut p = agent_fields();
            p["id"] = agent_id();
            p["status"] = one_of("Pause or resume", &["active", "suspended"]);
            obj(p, &["id"])
        },
        ..Op::write(Effect::Admin, "change")
    },
    Op {
        name: "agents.activity",
        title: "An agent's activity",
        description: "Everything an agent has done, newest first. Pass the last id as `before` for more. Needs people.view, except for the calling agent itself.",
        path: "/api/v1/agents/{id}/activity",
        input: || {
            obj(
                json!({"id": agent_id(), "before": uuid("Older than this call"), "limit": integer("1 to 200")}),
                &["id"],
            )
        },
        ..Op::GET
    },
    Op {
        name: "agents.tokens.list",
        title: "List an agent's tokens",
        description: "Its tokens: the last four characters, when each expires and was last used.",
        path: "/api/v1/agents/{id}/tokens",
        permission: Some(AGENTS_CONNECT),
        input: || obj(json!({"id": agent_id()}), &["id"]),
        ..Op::GET
    },
    Op {
        name: "agents.tokens.create",
        title: "Renew an agent's token",
        description: "Makes a new token (shown only once), and by default revokes the others.",
        path: "/api/v1/agents/{id}/tokens",
        permission: Some(AGENTS_CONNECT),
        input: || {
            obj(
                json!({
                    "id": agent_id(),
                    "days": integer("1 to 365; default 90"),
                    "keep_others": boolean("Keep its other tokens working"),
                }),
                &["id"],
            )
        },
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "agents.tokens.revoke",
        title: "Revoke a token",
        description: "Stops one of an agent's tokens working.",
        method: Method::Delete,
        path: "/api/v1/agents/{id}/tokens/{token_id}",
        permission: Some(AGENTS_CONNECT),
        input: || {
            obj(
                json!({"id": agent_id(), "token_id": uuid("The token's id")}),
                &["id", "token_id"],
            )
        },
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "agents.revoke",
        title: "Revoke all tokens",
        description: "Stops every token the agent has, including ones given to MCP clients.",
        path: "/api/v1/agents/{id}/revoke",
        permission: Some(AGENTS_CONNECT),
        input: || obj(json!({"id": agent_id()}), &["id"]),
        ..Op::write(Effect::Delete, "delete")
    },
    Op {
        name: "agents.calls.list",
        title: "Recent agent calls",
        description: "Agent calls, newest first, by agent, tool and result (R07).",
        path: "/api/v1/agents/calls",
        input: || {
            obj(
                json!({
                    "agent": agent_id(),
                    "tool": string("Tool name, e.g. content.list"),
                    "result": one_of("Only this result", &["done", "waiting", "suggested", "declined", "denied", "error"]),
                    "before": uuid("Older than this call"),
                    "limit": integer("1 to 200"),
                }),
                &[],
            )
        },
        ..REVIEW
    },
    Op {
        name: "agents.calls.summary",
        title: "Agent activity today",
        description: "Per agent, today: calls, changes made, requests waiting, declined, errors (R07).",
        path: "/api/v1/agents/calls/summary",
        ..REVIEW
    },
    Op {
        name: "agents.approvals.list",
        title: "List approval requests",
        description: "Agent requests waiting for a person (or decided), with counts per verb (P10).",
        path: "/api/v1/agents/approvals",
        input: || {
            obj(
                json!({
                    "status": one_of("Default pending", &["pending", "approved", "declined", "failed", "all"]),
                    "verb": string("publish, create, delete, change …"),
                    "agent": agent_id(),
                    "limit": integer("1 to 200"),
                }),
                &[],
            )
        },
        ..REVIEW
    },
    Op {
        name: "agents.approvals.get",
        title: "Get an approval request",
        description: "One request with the exact change and a preview of it (See changes), and the decision. Needs agents.review, except for the agent that asked.",
        path: "/api/v1/agents/approvals/{id}",
        input: || obj(json!({"id": uuid("The request's id")}), &["id"]),
        ..Op::GET
    },
    Op {
        name: "agents.approvals.approve",
        title: "Approve a request",
        description: "Makes the change as the agent, credited to the agent and the person who approved.",
        path: "/api/v1/agents/approvals/{id}/approve",
        permission: Some(PERM_REVIEW),
        people_only: true,
        input: || obj(json!({"id": uuid("The request's id")}), &["id"]),
        ..Op::write(Effect::Admin, "approve")
    },
    Op {
        name: "agents.approvals.decline",
        title: "Decline a request",
        description: "Turns a request down, with a reason the agent can read.",
        path: "/api/v1/agents/approvals/{id}/decline",
        permission: Some(PERM_REVIEW),
        people_only: true,
        input: || {
            obj(
                json!({"id": uuid("The request's id"), "reason": string("Why")}),
                &["id", "reason"],
            )
        },
        ..Op::write(Effect::Admin, "decline")
    },
];

// --- Helpers --------------------------------------------------------------------------------

/// A JSON body that may be left out (empty means the defaults).
pub fn optional_json<T: serde::de::DeserializeOwned + Default>(b: &[u8]) -> ApiResult<T> {
    if b.iter().all(u8::is_ascii_whitespace) {
        return Ok(T::default());
    }
    serde_json::from_slice(b).map_err(|e| ApiError::bad_request("invalid_body", e.to_string()))
}

pub fn mcp_url(app: &AppState) -> String {
    format!("{}/mcp", app.auth.config.base())
}

#[derive(Deserialize, Default)]
pub struct AgentInput {
    pub name: Option<String>,
    pub description: Option<String>,
    pub connects_as: Option<String>,
    pub role_id: Option<Uuid>,
    pub policy: Option<String>,
    pub departments: Option<Vec<String>>,
    pub content_types: Option<Vec<String>>,
    pub actions_per_hour: Option<i32>,
    pub status: Option<String>,
    pub token_days: Option<i64>,
}

fn clean(list: Option<Vec<String>>) -> Option<Vec<String>> {
    list.map(|l| {
        let mut out: Vec<String> = l
            .into_iter()
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        out.sort();
        out.dedup();
        out
    })
}

fn policy_of(s: Option<&str>) -> ApiResult<Option<Policy>> {
    s.map(|p| {
        Policy::parse(p).ok_or_else(|| {
            ApiError::bad_request(
                "invalid_policy",
                "Policy is one of act_alone, draft, suggest, read_only.",
            )
        })
    })
    .transpose()
}

fn days(d: Option<i64>) -> ApiResult<chrono::Duration> {
    let d = d.unwrap_or(DEFAULT_TOKEN_DAYS);
    if !(1..=MAX_TOKEN_DAYS).contains(&d) {
        return Err(ApiError::bad_request(
            "invalid_days",
            format!("A token lasts 1 to {MAX_TOKEN_DAYS} days."),
        ));
    }
    Ok(chrono::Duration::days(d))
}

/// A role can only be given by someone who has every permission in it.
async fn check_role(app: &AppState, me: &CurrentPrincipal, role_id: Uuid) -> ApiResult<String> {
    let row: Option<(String, Vec<String>)> = crate::timing::db(
        sqlx::query_as("SELECT name, permissions FROM role WHERE id = $1")
            .bind(role_id)
            .fetch_optional(&app.db),
    )
    .await?;
    let (name, perms) =
        row.ok_or_else(|| ApiError::bad_request("unknown_role", "There is no such role."))?;
    let all = me.permissions.iter().any(|x| x == "*");
    let lacking: Vec<&String> = perms
        .iter()
        .filter(|p| {
            !(all
                || (p.as_str() != "*" && !p.ends_with(".*") && me.can(p))
                || me.permissions.contains(p))
        })
        .collect();
    if !lacking.is_empty() {
        return Err(ApiError::forbidden(
            "role_too_broad",
            format!(
                "You can't give the role {name}: it has permissions you don't ({}).",
                lacking
                    .iter()
                    .map(|s| s.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
        ));
    }
    Ok(name)
}

async fn set_role(conn: &mut sqlx::PgConnection, agent: Uuid, role_id: Uuid) -> ApiResult<()> {
    crate::timing::db(
        // Only its roles on its own site.
        sqlx::query(
            "DELETE FROM principal_role
              WHERE principal_id = $1
                AND site_id IS NOT DISTINCT FROM (SELECT site_id FROM agent WHERE id = $1)",
        )
        .bind(agent)
        .execute(&mut *conn),
    )
    .await?;
    crate::timing::db(
        // On the agent's own site.
        sqlx::query(
            "INSERT INTO principal_role (principal_id, role_id, site_id)
             SELECT $1, $2, site_id FROM agent WHERE id = $1",
        )
        .bind(agent)
        .bind(role_id)
        .execute(&mut *conn),
    )
    .await?;
    Ok(())
}

/// Creates an agent with one role. Used by `agents.create` and by OAuth when a person
/// connects a new MCP client.
pub async fn insert_agent(
    conn: &mut sqlx::PgConnection,
    by: Uuid,
    input: &AgentInput,
    role_id: Uuid,
    policy: Policy,
) -> ApiResult<Uuid> {
    let name = input.name.as_deref().map(str::trim).unwrap_or("");
    if name.is_empty() {
        return Err(ApiError::bad_request(
            "name_required",
            "Give the agent a name.",
        ));
    }
    let id = Uuid::now_v7();
    let site = crate::sites::id(&mut *conn).await?;
    crate::timing::db(
        sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'agent')")
            .bind(id)
            .execute(&mut *conn),
    )
    .await?;
    crate::timing::db(
        sqlx::query(
            "INSERT INTO agent (id, name, description, connects_as, policy, departments,
                                content_types, actions_per_hour, created_by, site_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(id)
        .bind(name)
        .bind(input.description.as_deref().unwrap_or("").trim())
        .bind(input.connects_as.as_deref().unwrap_or("").trim())
        .bind(policy.as_str())
        .bind(clean(input.departments.clone()).unwrap_or_default())
        .bind(clean(input.content_types.clone()).unwrap_or_default())
        .bind(input.actions_per_hour.unwrap_or(0).max(0))
        .bind(by)
        .bind(site)
        .execute(&mut *conn),
    )
    .await?;
    set_role(conn, id, role_id).await?;
    audit::record(
        &mut *conn,
        by,
        "agent.create",
        "agent",
        id,
        Some(json!({"name": name, "role_id": role_id, "policy": policy.as_str()})),
    )
    .await?;
    Ok(id)
}

#[derive(sqlx::FromRow)]
struct AgentRow {
    id: Uuid,
    name: String,
    description: String,
    connects_as: String,
    status: String,
    policy: String,
    departments: Vec<String>,
    content_types: Vec<String>,
    actions_per_hour: i32,
    created_at: DateTime<Utc>,
    roles: Value,
    permissions: Vec<String>,
    live_tokens: i64,
    any_tokens: i64,
    token_hint: Option<String>,
    token_expires_at: Option<DateTime<Utc>>,
    token_last_used_at: Option<DateTime<Utc>>,
    last_tool: Option<String>,
    last_result: Option<String>,
    last_at: Option<DateTime<Utc>>,
    last_target: Option<String>,
    pending: i64,
}

const AGENT_SELECT: &str = "SELECT a.id, a.name, a.description, a.connects_as, a.status, a.policy,
       a.departments, a.content_types, a.actions_per_hour, a.created_at,
       COALESCE((SELECT jsonb_agg(jsonb_build_object('id', r.id, 'name', r.name,
                                  'departments', pr.departments) ORDER BY r.name)
                   FROM principal_role pr JOIN role r ON r.id = pr.role_id
                  WHERE pr.principal_id = a.id AND pr.site_id IS NOT DISTINCT FROM a.site_id), '[]') AS roles,
       COALESCE((SELECT array_agg(DISTINCT perm) FROM principal_role pr
                   JOIN role r ON r.id = pr.role_id CROSS JOIN LATERAL unnest(r.permissions) perm
                  WHERE pr.principal_id = a.id AND pr.site_id IS NOT DISTINCT FROM a.site_id), '{}') AS permissions,
       (SELECT count(*) FROM agent_token t WHERE t.agent_id = a.id AND t.revoked_at IS NULL
           AND t.expires_at > now()) AS live_tokens,
       (SELECT count(*) FROM agent_token t WHERE t.agent_id = a.id) AS any_tokens,
       lt.hint AS token_hint, lt.expires_at AS token_expires_at, lt.last_used_at AS token_last_used_at,
       lc.tool AS last_tool, lc.result AS last_result, lc.at AS last_at,
       CASE WHEN lc.target_type = 'content_item' AND lc.target_id ~* '^[0-9a-f-]{36}$'
            THEN (SELECT ci.title FROM content_item ci WHERE ci.id = lc.target_id::uuid)
       END AS last_target,
       (SELECT count(*) FROM agent_approval ap WHERE ap.agent_id = a.id
           AND ap.status = 'pending') AS pending
  FROM agent a
  LEFT JOIN LATERAL (SELECT hint, expires_at, last_used_at FROM agent_token t
                      WHERE t.agent_id = a.id AND t.revoked_at IS NULL
                      ORDER BY t.expires_at DESC LIMIT 1) lt ON true
  LEFT JOIN LATERAL (SELECT tool, result, at, target_type, target_id FROM agent_call c
                      WHERE c.agent_id >= a.id AND c.agent_id <= a.id
                      ORDER BY c.agent_id, c.id DESC LIMIT 1) lc ON true";

/// This site's agents; `$1` is the request's site. Another site's agent is not there at all.
const HERE: &str = "a.site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())";

/// Whether agent `id` is one of this site's.
async fn exists(app: &AppState, id: Uuid) -> ApiResult<()> {
    let found: bool = crate::timing::db(
        sqlx::query_scalar(&format!(
            "SELECT EXISTS (SELECT 1 FROM agent a WHERE {HERE} AND a.id = $2)"
        ))
        .bind(crate::sites::current())
        .bind(id)
        .fetch_one(&app.db),
    )
    .await?;
    if found {
        Ok(())
    } else {
        Err(ApiError::not_found("That agent"))
    }
}

/// "What it may do" (P08, P09), from its permissions and policy.
pub(crate) fn may_do(perms: &[String], policy: Policy) -> Vec<Value> {
    let p = CurrentPrincipal {
        id: Uuid::nil(),
        kind: PrincipalKind::Agent,
        name: String::new(),
        email: None,
        session_id: Uuid::nil(),
        permissions: perms.to_vec(),
    };
    let alone = policy == Policy::ActAlone;
    let mut out = Vec::new();
    let mut line = |ok: bool, text: &str| out.push(json!({"allowed": ok, "text": text}));
    line(p.can("content.view"), "Read content");
    if p.can("content.edit") {
        match policy {
            Policy::ActAlone | Policy::Draft => line(true, "Write drafts"),
            Policy::Suggest => line(true, "Suggest edits; a person accepts each one"),
            Policy::ReadOnly => line(false, "Change content"),
        }
    } else {
        line(false, "Change content");
    }
    line(
        p.can("content.publish") && alone,
        if p.can("content.publish") && !alone && policy != Policy::ReadOnly {
            "Publish without a person (it asks first)"
        } else {
            "Publish without a person"
        },
    );
    let admin = ["structure.change", "people.manage", "settings.change"]
        .iter()
        .any(|x| p.can(x));
    line(admin && alone, "Change structure, people or settings");
    out
}

impl AgentRow {
    fn policy(&self) -> Policy {
        Policy::parse(&self.policy).unwrap_or(Policy::Suggest)
    }
    fn status(&self) -> &'static str {
        if self.status != "active" {
            "paused"
        } else if self.any_tokens > 0 && self.live_tokens == 0 {
            "expired"
        } else {
            "active"
        }
    }
    fn last_action(&self) -> Value {
        match (&self.last_tool, self.last_at) {
            (Some(tool), Some(at)) => {
                let title = registry().get(tool).map(|o| o.title).unwrap_or(tool);
                json!({"tool": tool, "title": title, "result": self.last_result,
                       "target_label": self.last_target, "at": at})
            }
            _ => Value::Null,
        }
    }
    fn brief(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "connects_as": self.connects_as,
            "roles": self.roles,
            "policy": self.policy,
            "policy_label": self.policy().label(),
            "status": self.status(),
            "token_expires_at": self.token_expires_at,
            "last_action": self.last_action(),
            "pending_approvals": self.pending,
        })
    }
    fn full(&self) -> Value {
        let mut v = self.brief();
        v["description"] = json!(self.description);
        v["limits"] = json!({
            "departments": self.departments,
            "content_types": self.content_types,
            "actions_per_hour": self.actions_per_hour,
        });
        v["permissions"] = json!(self.permissions);
        v["may"] = json!(may_do(&self.permissions, self.policy()));
        v["token"] = json!({
            "hint": self.token_hint,
            "expires_at": self.token_expires_at,
            "last_used_at": self.token_last_used_at,
            "live": self.live_tokens,
        });
        v["created_at"] = json!(self.created_at);
        v
    }
}

async fn load(app: &AppState, id: Uuid) -> ApiResult<AgentRow> {
    crate::timing::db(
        sqlx::query_as::<_, AgentRow>(&format!("{AGENT_SELECT} WHERE {HERE} AND a.id = $2"))
            .bind(crate::sites::current())
            .bind(id)
            .fetch_optional(&app.db),
    )
    .await?
    .ok_or_else(|| ApiError::not_found("That agent"))
}

// --- Handlers -------------------------------------------------------------------------------

pub(crate) async fn list(
    State(app): State<AppState>,
    me: CurrentPrincipal,
) -> ApiResult<Json<Value>> {
    me.require(PEOPLE_VIEW)?;
    let rows = crate::timing::db(
        sqlx::query_as::<_, AgentRow>(&format!(
            "{AGENT_SELECT} WHERE {HERE} ORDER BY lower(a.name)"
        ))
        .bind(crate::sites::current())
        .fetch_all(&app.db),
    )
    .await?;
    let pending: i64 = rows.iter().map(|r| r.pending).sum();
    Ok(Json(json!({
        "mcp_url": mcp_url(&app),
        "tools": registry().len(),
        "pending_approvals": pending,
        "items": rows.iter().map(AgentRow::brief).collect::<Vec<_>>(),
    })))
}

pub(crate) async fn create(
    State(app): State<AppState>,
    me: CurrentPrincipal,
    ApiJson(input): ApiJson<AgentInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    me.require(AGENTS_CONNECT)?;
    let role_id = input.role_id.ok_or_else(|| {
        ApiError::bad_request("role_required", "Agents get a role, like a person.")
    })?;
    check_role(&app, &me, role_id).await?;
    // Settings › MCP and API: "Default for new agents".
    let policy = policy_of(input.policy.as_deref())?
        .unwrap_or_else(crate::admin::settings::runtime::default_agent_policy);
    let ttl = days(input.token_days)?;
    let mut tx = crate::timing::db(app.db.begin()).await?;
    let id = insert_agent(&mut tx, me.id, &input, role_id, policy).await?;
    let (_, token, expires) =
        tokens::mint(&mut *tx, id, Some(me.id), ttl, "api", None, None).await?;
    crate::timing::db(tx.commit()).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "agent": load(&app, id).await?.full(),
            "token": token,
            "token_expires_at": expires,
            "mcp_url": mcp_url(&app),
            "notice": "This token is shown only now. Copy it before you leave this page.",
        })),
    ))
}

async fn tools(State(app): State<AppState>, _me: CurrentPrincipal) -> ApiResult<Json<Value>> {
    let tools: Value = serde_json::from_str(registry().tools_json()).unwrap_or(Value::Null);
    Ok(Json(
        json!({"mcp_url": mcp_url(&app), "count": registry().len(), "tools": tools}),
    ))
}

async fn me(State(app): State<AppState>, me: CurrentPrincipal) -> ApiResult<Json<Value>> {
    if me.kind != PrincipalKind::Agent {
        return Err(ApiError::bad_request(
            "not_an_agent",
            "You are a person. auth.me says who you are.",
        ));
    }
    Ok(Json(load(&app, me.id).await?.full()))
}

pub(crate) async fn detail(
    State(app): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    if me.id != id {
        me.require(PEOPLE_VIEW)?;
    }
    Ok(Json(load(&app, id).await?.full()))
}

pub(crate) async fn update(
    State(app): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    ApiJson(input): ApiJson<AgentInput>,
) -> ApiResult<Json<Value>> {
    me.require(AGENTS_CONNECT)?;
    if me.id == id {
        return Err(ApiError::forbidden(
            "not_yourself",
            "An agent can't change its own role, policy or limits.",
        ));
    }
    load(&app, id).await?;
    if let Some(r) = input.role_id {
        check_role(&app, &me, r).await?;
    }
    let policy = policy_of(input.policy.as_deref())?;
    if let Some(s) = &input.status
        && s != "active"
        && s != "suspended"
    {
        return Err(ApiError::bad_request(
            "invalid_status",
            "Status is active or suspended.",
        ));
    }
    if input.name.as_deref().is_some_and(|n| n.trim().is_empty()) {
        return Err(ApiError::bad_request(
            "name_required",
            "Give the agent a name.",
        ));
    }
    let mut tx = crate::timing::db(app.db.begin()).await?;
    crate::timing::db(
        sqlx::query(
            "UPDATE agent SET name = COALESCE($2, name), description = COALESCE($3, description),
                    connects_as = COALESCE($4, connects_as), policy = COALESCE($5, policy),
                    departments = COALESCE($6, departments), content_types = COALESCE($7, content_types),
                    actions_per_hour = COALESCE($8, actions_per_hour), status = COALESCE($9, status),
                    updated_at = now()
              WHERE id = $1 AND site_id IS NOT DISTINCT FROM COALESCE($10::uuid, site_only())",
        )
        .bind(id)
        .bind(input.name.as_deref().map(str::trim))
        .bind(input.description.as_deref().map(str::trim))
        .bind(input.connects_as.as_deref().map(str::trim))
        .bind(policy.map(Policy::as_str))
        .bind(clean(input.departments.clone()))
        .bind(clean(input.content_types.clone()))
        .bind(input.actions_per_hour.map(|n| n.max(0)))
        .bind(&input.status)
        .bind(crate::sites::current())
        .execute(&mut *tx),
    )
    .await?;
    if let Some(r) = input.role_id {
        set_role(&mut tx, id, r).await?;
    }
    audit::record(
        &mut *tx,
        me.id,
        "agent.update",
        "agent",
        id,
        Some(
            json!({"name": input.name, "role_id": input.role_id, "policy": input.policy,
                    "status": input.status, "actions_per_hour": input.actions_per_hour,
                    "content_types": input.content_types, "departments": input.departments}),
        ),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    Ok(Json(load(&app, id).await?.full()))
}

#[derive(Deserialize)]
pub(crate) struct PageQuery {
    pub(crate) before: Option<Uuid>,
    pub(crate) limit: Option<i64>,
    pub(crate) agent: Option<Uuid>,
    pub(crate) tool: Option<String>,
    pub(crate) result: Option<String>,
}

#[derive(sqlx::FromRow)]
struct CallRow {
    id: Uuid,
    at: DateTime<Utc>,
    agent_id: Uuid,
    agent_name: Option<String>,
    via: String,
    tool: String,
    write: bool,
    args: Option<Value>,
    target_type: Option<String>,
    target_id: Option<String>,
    target_label: Option<String>,
    result: String,
    status_code: i32,
    error: Option<String>,
    duration_us: i32,
    approval_id: Option<Uuid>,
    approved_by: Option<Uuid>,
    approved_by_name: Option<String>,
}

impl CallRow {
    fn view(&self) -> Value {
        let op = registry().get(&self.tool);
        json!({
            "id": self.id,
            "at": self.at,
            "agent": {"id": self.agent_id, "name": self.agent_name},
            "via": self.via,
            "tool": self.tool,
            "title": op.map(|o| o.title).unwrap_or(&self.tool),
            "write": self.write,
            "args": self.args,
            "target": {"type": self.target_type, "id": self.target_id, "label": self.target_label},
            "result": self.result,
            "status_code": self.status_code,
            "error": self.error,
            "duration_ms": self.duration_us as f64 / 1000.0,
            "approval_id": self.approval_id,
            "approved_by": self.approved_by.map(|id| json!({"id": id, "name": self.approved_by_name})),
        })
    }
}

async fn calls_page(app: &AppState, q: &PageQuery) -> ApiResult<Value> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    // Only the filters in use, so each list is one index scan on (filter, id).
    // This site's calls.
    let mut filters = vec!["c.site_id = COALESCE($1::uuid, site_only())".to_owned()];
    let mut n = 2;
    // A range, not `=`, so the planner keeps the (column, id) order and walks that index;
    // with `=` it may walk the whole table by id looking for a rare value (a generic plan).
    let mut add = |f: &str, on: bool| {
        if on {
            filters.push(format!("c.{f} >= ${n} AND c.{f} <= ${n}"));
            n += 1;
        }
    };
    add("agent_id", q.agent.is_some());
    add("tool", q.tool.is_some());
    add("result", q.result.is_some());
    if q.before.is_some() {
        filters.push(format!("c.id < ${n}"));
        n += 1;
    }
    let sql = format!(
        "SELECT c.id, c.at, c.agent_id, a.name AS agent_name, c.via, c.tool, c.write, c.args,
                c.target_type, c.target_id,
                CASE WHEN c.target_type = 'content_item' AND c.target_id ~* '^[0-9a-f-]{{36}}$'
                     THEN (SELECT ci.title FROM content_item ci WHERE ci.id = c.target_id::uuid)
                END AS target_label,
                c.result, c.status_code, c.error, c.duration_us, c.approval_id, c.approved_by,
                pe.name AS approved_by_name
           FROM agent_call c
           LEFT JOIN agent a ON a.id = c.agent_id
           LEFT JOIN person pe ON pe.id = c.approved_by
          WHERE {} ORDER BY {}c.id DESC LIMIT ${n}",
        filters.join(" AND "),
        // With one filter, order by its index's columns (see `add` above).
        match (q.agent.is_some(), q.tool.is_some(), q.result.is_some()) {
            (true, false, false) => "c.agent_id, ",
            (false, true, false) => "c.tool, ",
            (false, false, true) => "c.result, ",
            _ => "",
        }
    );
    let mut query = sqlx::query_as::<_, CallRow>(&sql).bind(crate::sites::current());
    if let Some(a) = q.agent {
        query = query.bind(a);
    }
    if let Some(t) = &q.tool {
        query = query.bind(t);
    }
    if let Some(r) = &q.result {
        query = query.bind(r);
    }
    if let Some(b) = q.before {
        query = query.bind(b);
    }
    let rows = crate::timing::db(query.bind(limit + 1).fetch_all(&app.db)).await?;
    let more = rows.len() as i64 > limit;
    let items: Vec<Value> = rows
        .iter()
        .take(limit as usize)
        .map(CallRow::view)
        .collect();
    let next = more
        .then(|| rows.get(limit as usize - 1).map(|r| r.id))
        .flatten();
    Ok(json!({"items": items, "next_before": next}))
}

pub(crate) async fn activity(
    State(app): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    Query(mut q): Query<PageQuery>,
) -> ApiResult<Json<Value>> {
    if me.id != id {
        me.require(PEOPLE_VIEW)?;
    }
    exists(&app, id).await?;
    q.agent = Some(id);
    Ok(Json(calls_page(&app, &q).await?))
}

pub(crate) async fn calls_list(
    State(app): State<AppState>,
    me: CurrentPrincipal,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<Value>> {
    me.require(PERM_REVIEW)?;
    Ok(Json(calls_page(&app, &q).await?))
}

pub(crate) async fn calls_summary(
    State(app): State<AppState>,
    me: CurrentPrincipal,
) -> ApiResult<Json<Value>> {
    me.require(PERM_REVIEW)?;
    #[derive(sqlx::FromRow)]
    struct Row {
        id: Uuid,
        name: String,
        calls_today: i64,
        changes_made: i64,
        errors: i64,
        waiting: i64,
        declined: i64,
    }
    let rows = crate::timing::db(
        sqlx::query_as::<_, Row>(
            "SELECT a.id, a.name,
                    COALESCE(c.calls, 0) AS calls_today, COALESCE(c.changes, 0) AS changes_made,
                    COALESCE(c.errors, 0) AS errors,
                    (SELECT count(*) FROM agent_approval ap WHERE ap.agent_id = a.id
                        AND ap.status = 'pending') AS waiting,
                    (SELECT count(*) FROM agent_approval ap WHERE ap.agent_id = a.id
                        AND ap.status = 'declined' AND ap.decided_at >= date_trunc('day', now())) AS declined
               FROM agent a
               LEFT JOIN (SELECT agent_id, count(*) FILTER (WHERE via <> 'approval' OR result = 'done') AS calls,
                                 count(*) FILTER (WHERE write AND result = 'done') AS changes,
                                 count(*) FILTER (WHERE result = 'error') AS errors
                            FROM agent_call WHERE at >= date_trunc('day', now())
                             AND site_id = COALESCE($1::uuid, site_only())
                           GROUP BY agent_id) c ON c.agent_id = a.id
              WHERE a.site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())
              ORDER BY COALESCE(c.calls, 0) DESC, lower(a.name)",
        )
        .bind(crate::sites::current())
        .fetch_all(&app.db),
    )
    .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({"agent": {"id": r.id, "name": r.name}, "calls_today": r.calls_today,
                   "changes_made": r.changes_made, "waiting_for_approval": r.waiting,
                   "declined": r.declined, "errors": r.errors})
        })
        .collect();
    Ok(Json(
        json!({"day": Utc::now().date_naive(), "items": items}),
    ))
}

#[derive(Deserialize)]
struct ApprovalQuery {
    status: Option<String>,
    verb: Option<String>,
    agent: Option<Uuid>,
    limit: Option<i64>,
}

async fn approvals_list(
    State(app): State<AppState>,
    me: CurrentPrincipal,
    Query(q): Query<ApprovalQuery>,
) -> ApiResult<Json<Value>> {
    me.require(PERM_REVIEW)?;
    let status = q.status.as_deref().unwrap_or("pending");
    if !["pending", "approved", "declined", "failed", "all"].contains(&status) {
        return Err(ApiError::bad_request(
            "invalid_status",
            "Status is pending, approved, declined, failed or all.",
        ));
    }
    Ok(Json(
        approvals::list(
            &app.db,
            status,
            q.verb.as_deref(),
            q.agent,
            q.limit.unwrap_or(50),
        )
        .await?,
    ))
}

async fn approval_get(
    State(app): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    let row = approvals::get(&app.db, id).await?;
    if me.id != row.agent_id {
        me.require(PERM_REVIEW)?;
    }
    Ok(Json(row.full()))
}

async fn approve(
    State(app): State<AppState>,
    Extension(dispatch): Extension<Dispatch>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    Ok(Json(approvals::approve(&app, &dispatch, &me, id).await?))
}

#[derive(Deserialize)]
struct DeclineInput {
    #[serde(default)]
    reason: String,
}

async fn decline(
    State(app): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    ApiJson(input): ApiJson<DeclineInput>,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        approvals::decline(&app, &me, id, &input.reason).await?,
    ))
}

pub(crate) async fn tokens_list(
    State(app): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    me.require(AGENTS_CONNECT)?;
    load(&app, id).await?;
    #[derive(sqlx::FromRow)]
    struct Row {
        id: Uuid,
        kind: String,
        hint: String,
        oauth_client: Option<String>,
        created_at: DateTime<Utc>,
        expires_at: DateTime<Utc>,
        last_used_at: Option<DateTime<Utc>>,
        revoked_at: Option<DateTime<Utc>>,
    }
    let rows = crate::timing::db(
        sqlx::query_as::<_, Row>(
            "SELECT t.id, t.kind, t.hint, oc.name AS oauth_client, t.created_at, t.expires_at,
                    t.last_used_at, t.revoked_at
               FROM agent_token t LEFT JOIN oauth_client oc ON oc.id = t.oauth_client_id
              WHERE t.agent_id = $1 ORDER BY t.created_at DESC LIMIT 100",
        )
        .bind(id)
        .fetch_all(&app.db),
    )
    .await?;
    let now = Utc::now();
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            let state = if r.revoked_at.is_some() {
                "revoked"
            } else if r.expires_at <= now {
                "expired"
            } else {
                "active"
            };
            json!({"id": r.id, "kind": r.kind, "hint": r.hint, "client": r.oauth_client,
                   "created_at": r.created_at, "expires_at": r.expires_at,
                   "last_used_at": r.last_used_at, "revoked_at": r.revoked_at, "state": state})
        })
        .collect();
    Ok(Json(json!({"items": items})))
}

#[derive(Deserialize, Default)]
pub(crate) struct RenewInput {
    pub(crate) days: Option<i64>,
    #[serde(default)]
    pub(crate) keep_others: bool,
}

pub(crate) async fn token_create(
    State(app): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    body: axum::body::Bytes,
) -> ApiResult<(StatusCode, Json<Value>)> {
    me.require(AGENTS_CONNECT)?;
    if me.id == id {
        return Err(ApiError::forbidden(
            "not_yourself",
            "An agent can't make tokens for itself.",
        ));
    }
    load(&app, id).await?;
    let input: RenewInput = optional_json(&body)?;
    let ttl = days(input.days)?;
    let mut tx = crate::timing::db(app.db.begin()).await?;
    // A token is the agent's whole reach: only for someone who holds all of it already.
    crate::auth::people::may_act_for(&mut tx, &me, id).await?;
    if !input.keep_others {
        tokens::revoke_all(&mut tx, id, Some(me.id)).await?;
    }
    let (token_id, token, expires) =
        tokens::mint(&mut *tx, id, Some(me.id), ttl, "api", None, None).await?;
    audit::record(
        &mut *tx,
        me.id,
        "agent.token.create",
        "agent",
        id,
        Some(
            json!({"token_id": token_id, "expires_at": expires, "kept_others": input.keep_others}),
        ),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": token_id,
            "token": token,
            "expires_at": expires,
            "mcp_url": mcp_url(&app),
            "notice": "This token is shown only now. Copy it before you leave this page.",
        })),
    ))
}

pub(crate) async fn token_revoke(
    State(app): State<AppState>,
    me: CurrentPrincipal,
    Path((id, token_id)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    me.require(AGENTS_CONNECT)?;
    let mut tx = crate::timing::db(app.db.begin()).await?;
    let n = crate::timing::db(
        sqlx::query(
            "UPDATE agent_token t SET revoked_at = now(), revoked_by = $3
               FROM agent a
              WHERE t.id = $1 AND t.agent_id = $2 AND t.revoked_at IS NULL
                AND a.id = t.agent_id AND a.site_id IS NOT DISTINCT FROM COALESCE($4::uuid, site_only())",
        )
        .bind(token_id)
        .bind(id)
        .bind(me.id)
        .bind(crate::sites::current())
        .execute(&mut *tx),
    )
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::not_found("That token"));
    }
    audit::record(
        &mut *tx,
        me.id,
        "agent.token.revoke",
        "agent",
        id,
        Some(json!({"token_id": token_id})),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    Ok(StatusCode::NO_CONTENT)
}

pub(crate) async fn revoke_all(
    State(app): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    me.require(AGENTS_CONNECT)?;
    load(&app, id).await?;
    let mut tx = crate::timing::db(app.db.begin()).await?;
    let n = tokens::revoke_all(&mut tx, id, Some(me.id)).await?;
    audit::record(
        &mut *tx,
        me.id,
        "agent.token.revoke_all",
        "agent",
        id,
        Some(json!({"revoked": n})),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    Ok(Json(json!({"revoked": n})))
}
