//! The agent gate: middleware on every route, the one place agent calls are checked.
//!
//! For a request with an agent token (or one `/mcp` or an approval dispatched with the agent
//! already resolved), in order:
//!
//! 1. the token: unknown, expired, revoked or a paused agent answers 401/403; another site's
//!    agent's token is unknown here (`tokens::resolve`);
//! 2. the operation for the route (`mcp::registry`); a write to a route without one is refused;
//! 3. people-only operations are refused;
//! 4. the permission, from the agent's roles; when it's missing the answer names the
//!    permission and the roles that have it;
//! 5. for writes: actions per hour, allowed content types, then the policy. A write the policy
//!    doesn't allow is stored as an approval request (202), or for "suggest only" turned into
//!    suggestions (202) when it is only section edits;
//! 6. the handler runs as the agent, and the call is logged (`agent_call`) with its result
//!    and duration.
//!
//! People's requests pass straight through: one header check.
use super::{AgentCtx, CallOrigin, Decision, Via, approvals, calls, tokens};
use crate::AppState;
use crate::auth::CurrentPrincipal;
use crate::mcp::registry::{self, Class, Op};
use axum::{
    Json,
    body::Body,
    extract::{MatchedPath, Request, State},
    http::StatusCode,
    middleware::Next,
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};
use std::time::Instant;

/// Request bodies agents may send, in bytes.
const MAX_BODY: usize = 4 << 20;

pub async fn gate(State(app): State<AppState>, mut req: Request, next: Next) -> Response {
    let agent = match req.extensions().get::<AgentCtx>() {
        Some(a) => a.clone(),
        None => match tokens::bearer(req.headers()) {
            None => return next.run(req).await,
            Some(t) => match tokens::resolve(&app.db, t).await {
                Ok((p, a)) => {
                    // Settings › MCP and API: agents on or off, requests a minute.
                    if let Err(why) = crate::settings::runtime::agent_request(a.id) {
                        return error(StatusCode::TOO_MANY_REQUESTS, "agents_limited", why);
                    }
                    req.extensions_mut().insert(p);
                    req.extensions_mut().insert(a.clone());
                    a
                }
                Err(r) => return r.response(&app.auth.config.base()),
            },
        },
    };
    let Some(matched) = req
        .extensions()
        .get::<MatchedPath>()
        .map(|m| m.as_str().to_owned())
    else {
        return next.run(req).await;
    };
    let Some(method) = registry::parse_method(req.method()) else {
        return next.run(req).await;
    };
    match registry::registry().by_route(method, &matched) {
        Some(op) => run(app, agent, op, req, next).await,
        // Protocol endpoints (MCP, OAuth, SCIM) and pages: reading is fine; changes go through
        // operations.
        None if method == crate::manifest::Method::Get || registry::is_protocol(&matched) => {
            next.run(req).await
        }
        None => error(
            StatusCode::FORBIDDEN,
            "no_operation",
            "Agents change things through the API's operations, and this address has none. \
             tools/list on /mcp lists them.",
        ),
    }
}

fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message.into()}})),
    )
        .into_response()
}

/// What an operation's `{id}` (or, for a create, the new id) points at, for the log.
fn target_type(path: &str) -> Option<&'static str> {
    Some(match path {
        p if p.starts_with("/api/v1/content/") || p == "/api/v1/content" => "content_item",
        p if p.starts_with("/api/v1/content-types") => "content_type",
        p if p.starts_with("/api/v1/section-types") => "section_type",
        p if p.starts_with("/api/v1/suggestions/") => "content_suggestion",
        p if p.starts_with("/api/v1/translation-suggestions/") => "translation_suggestion",
        p if p.starts_with("/api/v1/languages") => "site_language",
        p if p.starts_with("/api/v1/redirects") => "redirect",
        p if p.starts_with("/api/v1/people/roles") => "role",
        p if p.starts_with("/api/v1/people/agents") => "agent",
        p if p.starts_with("/api/v1/people/") => "person",
        p if p.starts_with("/api/v1/auth/providers") => "oidc_provider",
        p if p.starts_with("/api/v1/agents/approvals/") => "agent_approval",
        p if p.starts_with("/api/v1/agents/") || p == "/api/v1/agents" => "agent",
        p if p.starts_with("/api/v1/oauth/requests/") => "oauth_grant",
        _ => return None,
    })
}

/// A name the query string and the body both give, with different values. The policy is
/// decided on one set of arguments ([`args_of`]) and the handler reads its own (most read
/// the body), so a call that says two things is refused rather than judged on one and run
/// on the other.
fn conflicting_arg(uri: &axum::http::Uri, body: Option<&Value>) -> Option<String> {
    let Some(Value::Object(b)) = body else {
        return None;
    };
    let q = uri.query()?;
    url::form_urlencoded::parse(q.as_bytes())
        .find(|(k, v)| {
            b.get(k.as_ref()).is_some_and(|bv| match bv {
                Value::String(s) => s != v.as_ref(),
                other => {
                    // Compared as JSON text ("5", "true"): a query string has no types.
                    // (`Value != str` would call every number and boolean a conflict.)
                    let text = other.to_string();
                    text != v.as_ref()
                }
            })
        })
        .map(|(k, _)| k.into_owned())
}

/// The arguments of an HTTP call, as a tool would have sent them: path parameters, then the
/// query, then the body's fields.
fn args_of(op: &Op, uri: &axum::http::Uri, body: Option<&Value>) -> Map<String, Value> {
    let mut args = registry::path_args(op.path, uri.path());
    if let Some(q) = uri.query() {
        for (k, v) in url::form_urlencoded::parse(q.as_bytes()) {
            args.entry(k.into_owned())
                .or_insert(Value::String(v.into_owned()));
        }
    }
    if let Some(Value::Object(b)) = body {
        for (k, v) in b {
            args.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
    args
}

struct Log {
    app: AppState,
    agent: uuid::Uuid,
    origin: CallOrigin,
    tool: &'static str,
    write: bool,
    args: Value,
    target_type: Option<&'static str>,
    target_id: Option<String>,
    start: Instant,
}

impl Log {
    async fn done(self, result: &'static str, status: StatusCode, error: Option<String>) {
        let app = self.app.clone();
        calls::record(
            &app.db,
            calls::Call {
                agent_id: self.agent,
                via: self.origin.via,
                tool: self.tool,
                write: self.write,
                args: Some(self.args),
                target_type: self.target_type,
                target_id: self.target_id,
                result,
                status_code: status.as_u16(),
                error,
                duration: self.start.elapsed(),
                approval_id: self.origin.approved.map(|a| a.0),
                approved_by: self.origin.approved.map(|a| a.1),
            },
        )
        .await;
    }

    async fn refuse(self, status: StatusCode, code: &str, message: String) -> Response {
        let res = error(status, code, message.clone());
        self.done(calls::DENIED, status, Some(message)).await;
        res
    }
}

/// The plain-language reason from an error body (`{"error": {...}}` or problem+json).
fn error_message(body: &[u8]) -> Option<String> {
    let v: Value = serde_json::from_slice(body).ok()?;
    if let Some(m) = v["error"]["message"].as_str() {
        return Some(m.to_owned());
    }
    let title = v["title"].as_str()?;
    let mut s = title.to_owned();
    if let Some(d) = v["detail"].as_str() {
        s.push_str(": ");
        s.push_str(d);
    }
    if let Some(errs) = v["errors"].as_array() {
        for e in errs.iter().take(5) {
            s.push_str(&format!(
                "; {} {}",
                e["path"].as_str().unwrap_or(""),
                e["message"].as_str().unwrap_or("")
            ));
        }
    }
    Some(s)
}

/// 403 that names the permission, the agent's roles, and the roles that have it.
async fn missing_permission(app: &AppState, agent: &AgentCtx, permission: &str) -> (String, Value) {
    let area = permission
        .split_once('.')
        .map(|(a, _)| format!("{a}.*"))
        .unwrap_or_default();
    let with: Vec<String> = crate::timing::db(
        sqlx::query_scalar::<_, String>(
            "SELECT name FROM role WHERE $1 = ANY(permissions) OR $2 = ANY(permissions)
                OR '*' = ANY(permissions) ORDER BY name",
        )
        .bind(permission)
        .bind(&area)
        .fetch_all(&app.db),
    )
    .await
    .unwrap_or_default();
    let has = if agent.roles.is_empty() {
        format!("{} has no role", agent.name)
    } else {
        format!(
            "{}'s role ({}) does not include it",
            agent.name,
            agent.roles.join(", ")
        )
    };
    let who = if with.is_empty() {
        "No role has it yet.".to_owned()
    } else {
        format!("Roles that have it: {}.", with.join(", "))
    };
    (
        format!("This needs the {permission} permission, and {has}. {who}"),
        json!({"permission": permission, "agent_roles": agent.roles, "roles_with_permission": with}),
    )
}

/// The content type a call is about, when the agent is limited to some types.
async fn content_type_of(app: &AppState, op: &Op, args: &Map<String, Value>) -> Option<String> {
    if op.name == "content.create" {
        return args.get("type").and_then(Value::as_str).map(str::to_owned);
    }
    if !op.path.starts_with("/api/v1/content/{id}") {
        return None;
    }
    let id: uuid::Uuid = args.get("id")?.as_str()?.parse().ok()?;
    crate::timing::db(
        sqlx::query_scalar::<_, String>(
            "SELECT type FROM content_item WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())",
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(&app.db),
    )
    .await
    .ok()
    .flatten()
}

async fn run(
    app: AppState,
    agent: AgentCtx,
    op: &'static Op,
    req: Request,
    next: Next,
) -> Response {
    let origin = req
        .extensions()
        .get::<CallOrigin>()
        .copied()
        .unwrap_or(CallOrigin {
            via: Via::Http,
            approved: None,
        });
    let Some(principal) = req.extensions().get::<CurrentPrincipal>().cloned() else {
        return error(StatusCode::UNAUTHORIZED, "not_signed_in", "No agent.");
    };
    let start = Instant::now();
    let (parts, body) = req.into_parts();
    let Ok(bytes) = axum::body::to_bytes(body, MAX_BODY).await else {
        return error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            "The request body is over 4 MB.",
        );
    };
    let body_json: Option<Value> = if bytes.is_empty() {
        None
    } else {
        serde_json::from_slice(&bytes).ok()
    };
    if let Some(name) = conflicting_arg(&parts.uri, body_json.as_ref()) {
        return error(
            StatusCode::BAD_REQUEST,
            "conflicting_arguments",
            format!(
                "{name} is given in the address and in the body, with different values. Send it once."
            ),
        );
    }
    let args = args_of(op, &parts.uri, body_json.as_ref());
    let class: Class = op.class(&args);
    let target_type = target_type(op.path);
    let log = Log {
        app: app.clone(),
        agent: agent.id,
        origin,
        tool: op.name,
        write: class.effect.is_write(),
        args: calls::summarize(&args),
        target_type,
        target_id: op
            .path
            .contains("{id}")
            .then(|| args.get("id").and_then(Value::as_str).map(str::to_owned))
            .flatten(),
        start,
    };

    if op.people_only {
        return log
            .refuse(
                StatusCode::FORBIDDEN,
                "people_only",
                "Only a person can do this. Agents ask, and a person decides.".into(),
            )
            .await;
    }
    // The operation's permission, then the one the page it touches adds: a live page's
    // address, title for search and sharing image, and moving it to or from the trash, are
    // `content.publish`'s (`content::page`). A move of several pages is left to the service,
    // which moves the ones it may and reports the rest.
    let mut needed = class.permission.filter(|p| !principal.can(p));
    if needed.is_none()
        && matches!(
            op.name,
            "content.path.set" | "content.settings.set" | "content.trash" | "content.untrash"
        )
    {
        needed = crate::content::page::live_change_permission(&app.db, op.name, &args)
            .await
            .ok()
            .flatten()
            .filter(|p| !principal.can(p));
    }
    if let Some(p) = needed {
        let (message, detail) = missing_permission(&app, &agent, p).await;
        let res = (
            StatusCode::FORBIDDEN,
            Json(json!({"error": {"code": "missing_permission", "message": message.clone(), "detail": detail}})),
        )
            .into_response();
        log.done(calls::DENIED, StatusCode::FORBIDDEN, Some(message))
            .await;
        return res;
    }

    if class.effect.is_write() && origin.approved.is_none() {
        if agent.actions_per_hour > 0 {
            let used = calls::writes_last_hour(&app.db, agent.id)
                .await
                .unwrap_or(0);
            if used >= agent.actions_per_hour as i64 {
                return log
                    .refuse(
                        StatusCode::TOO_MANY_REQUESTS,
                        "action_limit",
                        format!(
                            "{} has made {used} changes in the last hour, its limit. A person can \
                             raise the limit on the agent's page.",
                            agent.name
                        ),
                    )
                    .await;
            }
        }
        if !agent.content_types.is_empty()
            && let Some(t) = content_type_of(&app, op, &args).await
            && !agent.content_types.contains(&t)
        {
            return log
                .refuse(
                    StatusCode::FORBIDDEN,
                    "content_type_not_allowed",
                    format!(
                        "{} may only change these content types: {}. This is a {t}.",
                        agent.name,
                        agent.content_types.join(", ")
                    ),
                )
                .await;
        }
        let decision = agent.policy.decide(class.effect);
        match decision {
            Decision::Allow => {}
            Decision::Deny => {
                return log
                    .refuse(
                        StatusCode::FORBIDDEN,
                        "read_only",
                        format!(
                            "{} is read only: it can look, not change anything.",
                            agent.name
                        ),
                    )
                    .await;
            }
            Decision::Approve | Decision::SuggestOrApprove => {
                if decision == Decision::SuggestOrApprove && op.name == "translations.save" {
                    match approvals::suggest_translation_instead(&app.db, &principal, &args).await {
                        Ok(Some(v)) => {
                            log.done(calls::SUGGESTED, StatusCode::ACCEPTED, None).await;
                            return (StatusCode::ACCEPTED, Json(v)).into_response();
                        }
                        Ok(None) => {}
                        Err(res) => {
                            let status = res.status();
                            log.done(calls::ERROR, status, Some("could not suggest".into()))
                                .await;
                            return res;
                        }
                    }
                }
                if decision == Decision::SuggestOrApprove && op.name == "content.draft.save" {
                    match approvals::suggest_instead(&app.db, &agent, &principal, &args).await {
                        Ok(Some(v)) => {
                            log.done(calls::SUGGESTED, StatusCode::ACCEPTED, None).await;
                            return (StatusCode::ACCEPTED, Json(v)).into_response();
                        }
                        Ok(None) => {}
                        Err(res) => {
                            let status = res.status();
                            log.done(calls::ERROR, status, Some("could not suggest".into()))
                                .await;
                            return res;
                        }
                    }
                }
                let request = approvals::Request {
                    method: registry::method_str(op.method),
                    uri: parts
                        .uri
                        .path_and_query()
                        .map(|p| p.as_str())
                        .unwrap_or("/")
                        .to_owned(),
                    body: body_json,
                    args: &args,
                };
                return match approvals::create(&app, &agent, op, class, request).await {
                    Ok(v) => {
                        log.done(calls::WAITING, StatusCode::ACCEPTED, None).await;
                        (StatusCode::ACCEPTED, Json(v)).into_response()
                    }
                    Err(e) => {
                        log.done(calls::ERROR, e.status, Some(e.message.clone()))
                            .await;
                        e.into_response()
                    }
                };
            }
        }
    }

    let res = next
        .run(Request::from_parts(parts, Body::from(bytes)))
        .await;
    let status = res.status();
    let mut log = log;
    if status.is_success() && !(status == StatusCode::CREATED && log.target_id.is_none()) {
        log.done(calls::DONE, status, None).await;
        return res;
    }
    // Errors, and creations (to log the new id): read the (small) body.
    let (head, body) = res.into_parts();
    let bytes = axum::body::to_bytes(body, 16 << 20)
        .await
        .unwrap_or_default();
    if status.is_success() {
        if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
            log.target_id = v["id"].as_str().map(str::to_owned);
        }
        log.done(calls::DONE, status, None).await;
    } else {
        log.done(calls::ERROR, status, error_message(&bytes)).await;
    }
    Response::from_parts(head, Body::from(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_messages_from_both_shapes() {
        assert_eq!(
            error_message(br#"{"error":{"code":"x","message":"Nope."}}"#).unwrap(),
            "Nope."
        );
        assert_eq!(
            error_message(br#"{"type":"validation","title":"Some values need fixing","errors":[{"path":"values.title","message":"Required"}]}"#).unwrap(),
            "Some values need fixing; values.title Required"
        );
        assert_eq!(
            target_type("/api/v1/content/{id}/draft"),
            Some("content_item")
        );
        assert_eq!(target_type("/api/v1/content"), Some("content_item"));
        assert_eq!(target_type("/api/v1/content-types"), Some("content_type"));
        assert_eq!(target_type("/api/v1/trash"), None);
    }
}
