//! The MCP server at `/mcp`: Streamable HTTP, JSON-RPC 2.0, protocol versions 2025-06-18 and
//! 2025-03-26.
//!
//! - `POST /mcp` takes one JSON-RPC message (or, for 2025-03-26 clients, a batch) and answers
//!   `application/json`. Notifications and responses get 202 with no body. There is no
//!   server-to-client stream, so `GET /mcp` answers 405, as the transport allows.
//! - Methods: `initialize` (echoes the client's protocol version if supported, else the
//!   latest), `ping`, `tools/list`, `tools/call`.
//! - Auth: an agent token (`Authorization: Bearer bl_agt_…`), made on the agent's page or
//!   issued to an MCP client by OAuth (`oauth`). Without one: 401 with `WWW-Authenticate`
//!   pointing at `/.well-known/oauth-protected-resource`. A person's session works too, with
//!   their own permissions and no policy.
//! - Requests with an `Origin` other than the site's are refused (DNS rebinding).
//!
//! Tools come from the operation registry (`registry`): one per JSON API operation, so every
//! screen has a matching tool. A call is sent through the router as the HTTP request it
//! describes (`dispatch`); the agent gate applies permissions and policy and logs it. Results
//! are compact JSON text plus `structuredContent`; failures are `isError` results whose text
//! says what was wrong, including the missing permission and the roles that have it.
//!
//! Modules: `registry` (operations), `ops_content`, `ops_auth` (their descriptions),
//! `dispatch` (in-process calls), `oauth` (OAuth 2.1 for MCP clients).

pub mod dispatch;
pub mod oauth;
pub mod ops_auth;
pub mod ops_content;
pub mod ops_structure;
pub mod registry;

pub use dispatch::wire;

use crate::AppState;
use crate::agents::{AgentCtx, CallOrigin, Via, calls, tokens};
use crate::auth::CurrentPrincipal;
use crate::manifest::{Auth, Body, Kind, Route, Routes};
use axum::{
    Extension,
    body::Bytes,
    extract::State,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use dispatch::{Dispatch, Reply};
use registry::{method_str, registry};
use serde_json::{Map, Value, json};
use std::time::Instant;

/// Newest first. `initialize` echoes the client's version when it is here.
pub const SUPPORTED: &[&str] = &["2025-06-18", "2025-03-26"];
pub const LATEST: &str = SUPPORTED[0];

/// What the load test sends: a typical read, as a client would.
pub const SAMPLE_CALL: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"content.list","arguments":{"limit":20}}}"#;

pub fn routes(r: Routes) -> Routes {
    let r = r.add(
        Route {
            path: "/mcp",
            auth: Auth::Agent,
            kind: Kind::Json,
            body: Some(Body {
                content_type: "application/json",
                data: SAMPLE_CALL,
            }),
            expect_status: 200,
            ..Route::POST
        },
        post(handle),
    );
    oauth::routes(r)
}

pub fn negotiate(requested: Option<&str>) -> &'static str {
    requested
        .and_then(|v| SUPPORTED.iter().find(|s| **s == v))
        .copied()
        .unwrap_or(LATEST)
}

fn json_response(status: StatusCode, body: String) -> Response {
    (
        status,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        body,
    )
        .into_response()
}

fn rpc_error(id: &Value, code: i64, message: impl Into<String>) -> String {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message.into()}})
        .to_string()
}

fn rpc_result(id: &Value, result: Value) -> String {
    json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string()
}

struct Caller {
    principal: CurrentPrincipal,
    agent: Option<AgentCtx>,
}

async fn handle(
    State(app): State<AppState>,
    Extension(dispatch): Extension<Dispatch>,
    agent: Option<Extension<AgentCtx>>,
    principal: Option<CurrentPrincipal>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let base = app.auth.config.base();
    if let Some(origin) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok())
        && origin.trim_end_matches('/') != base
    {
        return json_response(
            StatusCode::FORBIDDEN,
            json!({"error": {"code": "bad_origin", "message": "Requests from other sites are refused."}}).to_string(),
        );
    }
    let Some(principal) = principal else {
        return tokens::Rejected::Missing.response(&base);
    };
    if let Some(v) = headers
        .get("mcp-protocol-version")
        .and_then(|v| v.to_str().ok())
        && !SUPPORTED.contains(&v)
    {
        return json_response(
            StatusCode::BAD_REQUEST,
            rpc_error(
                &Value::Null,
                -32600,
                format!(
                    "Unsupported MCP-Protocol-Version {v}. Supported: {}.",
                    SUPPORTED.join(", ")
                ),
            ),
        );
    }
    let caller = Caller {
        principal,
        agent: agent.map(|a| a.0),
    };
    let msg: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            return json_response(
                StatusCode::BAD_REQUEST,
                rpc_error(&Value::Null, -32700, format!("Parse error: {e}")),
            );
        }
    };
    match msg {
        Value::Array(batch) if !batch.is_empty() => {
            let mut out = Vec::new();
            for m in &batch {
                if let Some(r) = one(&app, &dispatch, &caller, m).await {
                    out.push(r);
                }
            }
            if out.is_empty() {
                StatusCode::ACCEPTED.into_response()
            } else {
                json_response(StatusCode::OK, format!("[{}]", out.join(",")))
            }
        }
        Value::Array(_) => json_response(
            StatusCode::BAD_REQUEST,
            rpc_error(&Value::Null, -32600, "Empty batch."),
        ),
        m => match one(&app, &dispatch, &caller, &m).await {
            Some(r) => json_response(StatusCode::OK, r),
            None => StatusCode::ACCEPTED.into_response(),
        },
    }
}

/// One message. `None` for notifications and responses (nothing to answer).
async fn one(app: &AppState, dispatch: &Dispatch, caller: &Caller, m: &Value) -> Option<String> {
    let Some(obj) = m.as_object() else {
        return Some(rpc_error(&Value::Null, -32600, "Invalid request."));
    };
    let id = obj.get("id").cloned();
    let Some(method) = obj.get("method").and_then(Value::as_str) else {
        // A response to something we sent (we send nothing), or junk.
        return id.map(|id| rpc_error(&id, -32600, "Invalid request: no method."));
    };
    let id = id?; // notifications (`notifications/initialized` …) get no answer
    if obj.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Some(rpc_error(
            &id,
            -32600,
            "Invalid request: jsonrpc must be \"2.0\".",
        ));
    }
    let params = obj.get("params").cloned().unwrap_or(Value::Null);
    Some(match method {
        "initialize" => rpc_result(&id, initialize(app, caller, &params)),
        "ping" => rpc_result(&id, json!({})),
        "tools/list" => format!(
            r#"{{"jsonrpc":"2.0","id":{},"result":{{"tools":{}}}}}"#,
            id,
            with_extension_tools(registry().tools_json())
        ),
        "tools/call" => match call(app, dispatch, caller, &params).await {
            Ok(result) => rpc_result(&id, result),
            Err((code, message)) => rpc_error(&id, code, message),
        },
        other => rpc_error(&id, -32601, format!("Method not found: {other}")),
    })
}

/// Baseline's tools, then this site's extensions' (`crate::extensions::tools`).
fn with_extension_tools(json: &str) -> std::borrow::Cow<'_, str> {
    let more = crate::extensions::tools::mcp_tools();
    if more.is_empty() {
        return json.into();
    }
    let extra = serde_json::to_string(&more).unwrap_or_else(|_| "[]".into());
    let base = json.trim_end().trim_end_matches(']');
    let sep = if base.trim_end().ends_with('[') {
        ""
    } else {
        ","
    };
    format!("{base}{sep}{}", &extra[1..]).into()
}

fn initialize(app: &AppState, caller: &Caller, params: &Value) -> Value {
    let version = negotiate(params["protocolVersion"].as_str());
    let site = &app.auth.config.site_name;
    let who = match &caller.agent {
        Some(a) => format!(
            "You are the agent \"{}\" (role: {}; policy: {}). ",
            a.name,
            if a.roles.is_empty() {
                "none".to_owned()
            } else {
                a.roles.join(", ")
            },
            a.policy.label()
        ),
        None => format!("You are acting as {}. ", caller.principal.name),
    };
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {
            "name": "baseline",
            "title": format!("{site} (Baseline)"),
            "version": crate::routes::health::VERSION,
        },
        "instructions": format!(
            "{who}Baseline is a content management system. Every screen in its admin has a \
             matching tool; agents.me says what you may do. Writes your policy does not allow \
             alone are not errors: they come back with status waiting_for_approval (a person \
             approves or declines) or suggested (a person accepts or dismisses). Everything you \
             do is in the audit log."
        ),
    })
}

/// A `tools/call`. JSON-RPC errors only for a bad request (unknown tool, arguments that are
/// not an object); anything the tool itself refuses is an `isError` result.
async fn call(
    app: &AppState,
    dispatch: &Dispatch,
    caller: &Caller,
    params: &Value,
) -> Result<Value, (i64, String)> {
    let name = params["name"]
        .as_str()
        .ok_or((-32602, "tools/call needs a tool name.".to_owned()))?;
    let Some(op) = registry().get(name) else {
        // One of this site's extensions' tools: its route, with the arguments as the body.
        let Some(uri) = crate::extensions::tools::mcp_target(name) else {
            return Err((
                -32602,
                format!("Unknown tool: {name}. tools/list lists them."),
            ));
        };
        let args = match &params["arguments"] {
            Value::Null => Value::Object(Map::new()),
            Value::Object(m) => Value::Object(m.clone()),
            _ => return Err((-32602, "Tool arguments must be an object.".to_owned())),
        };
        let reply = dispatch
            .send(
                "POST",
                &uri,
                Some(&args),
                caller.principal.clone(),
                caller.agent.clone(),
                CallOrigin {
                    via: Via::Mcp,
                    approved: None,
                },
            )
            .await;
        return Ok(tool_result(reply));
    };
    let args: Map<String, Value> = match &params["arguments"] {
        Value::Null => Map::new(),
        Value::Object(m) => m.clone(),
        _ => return Err((-32602, "Tool arguments must be an object.".to_owned())),
    };
    let start = Instant::now();
    let (uri, body) = match op.request_parts(&args) {
        Ok(p) => p,
        Err(msg) => {
            if let Some(a) = &caller.agent {
                calls::record(
                    &app.db,
                    calls::Call {
                        agent_id: a.id,
                        via: Via::Mcp,
                        tool: op.name,
                        write: op.effect.is_write(),
                        args: Some(calls::summarize(&args)),
                        target_type: None,
                        target_id: None,
                        result: calls::ERROR,
                        status_code: 400,
                        error: Some(msg.clone()),
                        duration: start.elapsed(),
                        approval_id: None,
                        approved_by: None,
                    },
                )
                .await;
            }
            return Ok(tool_error(
                StatusCode::BAD_REQUEST,
                "invalid_arguments",
                &msg,
                None,
            ));
        }
    };
    let reply = dispatch
        .send(
            method_str(op.method),
            &uri,
            body.as_ref(),
            caller.principal.clone(),
            caller.agent.clone(),
            CallOrigin {
                via: Via::Mcp,
                approved: None,
            },
        )
        .await;
    Ok(tool_result(reply))
}

fn tool_error(status: StatusCode, code: &str, message: &str, detail: Option<Value>) -> Value {
    let mut err = json!({"status": status.as_u16(), "code": code, "message": message});
    if let Some(d) = detail {
        err["detail"] = d;
    }
    json!({
        "content": [{"type": "text", "text": format!("Error ({}): {message}", status.as_u16())}],
        "structuredContent": {"error": err},
        "isError": true,
    })
}

fn tool_result(reply: Reply) -> Value {
    let v = reply.json();
    if !reply.status.is_success() {
        let v = v.unwrap_or(Value::Null);
        // `{"error": {code, message, detail?}}` or problem+json.
        let (code, mut message) = match (&v["error"]["code"], &v["error"]["message"]) {
            (Value::String(c), Value::String(m)) => (c.clone(), m.clone()),
            _ => (
                v["type"].as_str().unwrap_or("error").to_owned(),
                v["title"]
                    .as_str()
                    .unwrap_or_else(|| reply.status.canonical_reason().unwrap_or("Error"))
                    .to_owned(),
            ),
        };
        if let Some(d) = v["detail"].as_str() {
            message.push_str(": ");
            message.push_str(d);
        }
        if let Some(errs) = v["errors"].as_array() {
            for e in errs {
                message.push_str(&format!(
                    "\n- {}: {}",
                    e["path"].as_str().unwrap_or(""),
                    e["message"].as_str().unwrap_or("")
                ));
            }
        }
        let detail = match &v["error"]["detail"] {
            Value::Null => v.get("errors").map(|e| json!({"errors": e})),
            d => Some(d.clone()),
        };
        return tool_error(reply.status, &code, &message, detail);
    }
    let structured = match v {
        Some(Value::Object(m)) => Value::Object(m),
        Some(Value::Null) | None => json!({"ok": true}),
        Some(other) => json!({"result": other}),
    };
    json!({
        "content": [{"type": "text", "text": structured.to_string()}],
        "structuredContent": structured,
        "isError": false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_negotiation() {
        assert_eq!(negotiate(Some("2025-03-26")), "2025-03-26");
        assert_eq!(negotiate(Some("2025-06-18")), "2025-06-18");
        assert_eq!(negotiate(Some("2024-11-05")), LATEST);
        assert_eq!(negotiate(Some("2099-01-01")), LATEST);
        assert_eq!(negotiate(None), LATEST);
    }

    #[test]
    fn errors_become_is_error_results() {
        let r = tool_result(Reply {
            status: StatusCode::FORBIDDEN,
            bytes: Bytes::from(
                r#"{"error":{"code":"missing_permission","message":"This needs content.publish.","detail":{"roles_with_permission":["Editor"]}}}"#,
            ),
        });
        assert_eq!(r["isError"], true);
        assert_eq!(
            r["structuredContent"]["error"]["code"],
            "missing_permission"
        );
        assert!(
            r["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("content.publish")
        );
        let r = tool_result(Reply {
            status: StatusCode::NO_CONTENT,
            bytes: Bytes::new(),
        });
        assert_eq!(r["structuredContent"], json!({"ok": true}));
    }
}
