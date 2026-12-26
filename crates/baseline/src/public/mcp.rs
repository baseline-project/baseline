//! The read-only MCP endpoint, `POST /mcp`: Streamable HTTP, stateless, published content only.
//!
//! - **Stateless.** Every request stands alone: no `Mcp-Session-Id` is given or read, nothing
//!   is kept between requests, and answers are plain JSON (no event stream). `GET /mcp` (a
//!   server-to-client stream) is not offered.
//! - **A fixed list of read tools** ([`TOOLS`]): `search`, `get_page`, `list_sections`,
//!   `list_media`, all marked `readOnlyHint`. No tool changes anything, there are no prompts or
//!   resources, and the list never changes (`listChanged: false`). They read through the same
//!   service as the content API (`public::read`); the manage build's MCP module and its write
//!   tools are not compiled into this edition at all.
//! - **Limits.** The MCP rate per address, a body of at most `limits::MCP_BODY_MAX` bytes that
//!   has `limits::MCP_BODY_WAIT` to arrive, the query length cap, and the API's page size.
//! - **A shared connection, once the request has been read.** A tool call takes one of the
//!   database connections MCP shares with the content API and the site search
//!   (`limits::Shared`) when its request is in and understood, and keeps it while the tool
//!   reads. `initialize`, `ping`, `tools/list` and notifications read nothing and take none.
//! - JSON-RPC 2.0, one message per request (no batches). A notification is answered `202`.
//! - **Only as JSON, only to this site** ([`refused`]): `Content-Type: application/json`, a
//!   `Host` that is `BASELINE_ORIGIN`'s, and no `Origin` but `BASELINE_ORIGIN`.
use super::limits::{self, Limits, MAX_QUERY};
use super::read;
use crate::AppState;
use crate::manifest::{Body, Kind, Route, Routes};
use axum::Extension;
use axum::extract::{Request, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::middleware::from_fn_with_state;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use serde_json::{Map, Value, json};
use std::sync::Arc;
use std::time::Duration;

/// The protocol versions answered, newest first (the manage build's MCP speaks the same).
pub const SUPPORTED: &[&str] = &["2025-06-18", "2025-03-26"];

/// What the route check sends: a tools/list.
pub const SAMPLE: &str = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;

/// The tools, fixed: name, title, description, input schema. Every one reads only.
pub const TOOLS: &[(&str, &str, &str)] = &[
    (
        "search",
        "Search the site",
        "Search the published pages of this site. Returns up to 20 results a page (path, title, summary, type, type_label, and date: the day in the page's date field, or null) and the total. type keeps one content type by its machine name; type document searches the titles of the files shown on published pages instead, and each result's path is the file's address.",
    ),
    (
        "get_page",
        "Read a page",
        "One published page by its address (path, e.g. /about): title, type, summary, publish date and its main content as HTML and as text.",
    ),
    (
        "list_sections",
        "List a page's sections",
        "The sections of one published page by its address, each with its type, heading and HTML as drawn.",
    ),
    (
        "list_media",
        "List media",
        "Files shown on published pages: id, kind, type, address, size in pixels, alt text, caption and credit; for a file that is not an image, title is the words pages show as the link to it. 20 a page by default, at most 50; pass next as cursor for more.",
    ),
];

fn schema(name: &str) -> Value {
    match name {
        "search" => json!({
            "type": "object",
            "properties": {
                "query": {"type": "string", "maxLength": MAX_QUERY, "description": "Words to search for"},
                "type": {"type": "string", "maxLength": 100, "description": "Only this type: a content type's machine name, like meeting, or document for files"},
                "page": {"type": "integer", "minimum": 1, "maximum": 50}
            },
            "required": ["query"],
            "additionalProperties": false
        }),
        "get_page" | "list_sections" => json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "The page's address, starting with /"}
            },
            "required": ["path"],
            "additionalProperties": false
        }),
        _ => json!({
            "type": "object",
            "properties": {
                "cursor": {"type": "string"},
                "limit": {"type": "integer", "minimum": 1, "maximum": limits::MAX_LIMIT}
            },
            "additionalProperties": false
        }),
    }
}

/// `tools/list`'s answer.
pub fn tool_list() -> Value {
    let tools: Vec<Value> = TOOLS
        .iter()
        .map(|(name, title, description)| {
            json!({
                "name": name,
                "title": title,
                "description": description,
                "inputSchema": schema(name),
                "annotations": {
                    "title": title,
                    "readOnlyHint": true,
                    "destructiveHint": false,
                    "idempotentHint": true,
                    "openWorldHint": false
                }
            })
        })
        .collect();
    json!({ "tools": tools })
}

pub fn routes(r: Routes, limits: &Limits) -> Routes {
    r.add(
        Route {
            path: "/mcp",
            kind: Kind::Json,
            body: Some(Body {
                content_type: "application/json",
                data: SAMPLE,
            }),
            expect_status: 200,
            ..Route::POST
        },
        post(endpoint)
            .layer(Extension(Gate {
                shared: limits.shared.clone(),
                body_wait: limits.mcp_body_wait,
            }))
            .layer(from_fn_with_state(limits.mcp.clone(), limits::rate)),
    )
}

/// What the endpoint holds a request to, besides its rate: how long the body has to arrive,
/// and the shared database connections a tool call takes one of.
#[derive(Clone)]
struct Gate {
    shared: Arc<limits::Shared>,
    body_wait: Duration,
}

fn json_response(status: StatusCode, v: &Value) -> Response {
    let mut r = (
        status,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        )],
        v.to_string(),
    )
        .into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn error(id: Value, code: i64, message: &str) -> Response {
    json_response(
        StatusCode::OK,
        &json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}}),
    )
}

/// Who may call: a JSON body (a page on another site cannot send one without asking first), to
/// this site's own host, from no page or this site's own (RT-PUB-8). `None` when allowed.
pub fn refused(headers: &HeaderMap, origin: &str) -> Option<(StatusCode, &'static str)> {
    let json = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(';').next())
        .is_some_and(|t| t.trim().eq_ignore_ascii_case("application/json"));
    if !json {
        return Some((
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Send JSON-RPC as application/json.",
        ));
    }
    let ours = url::Url::parse(origin).ok();
    let authority = ours.as_ref().and_then(authority_of);
    let host = headers
        .get(header::HOST)
        .and_then(|v| v.to_str().ok())
        .and_then(|h| {
            let scheme = ours.as_ref().map_or("http", |u| u.scheme());
            let u = url::Url::parse(&format!("{scheme}://{}/", h.trim())).ok()?;
            // A host and port only: nothing else may ride along in the header.
            let bare = u.username().is_empty()
                && u.password().is_none()
                && u.path() == "/"
                && u.query().is_none()
                && u.fragment().is_none();
            if bare { authority_of(&u) } else { None }
        });
    if authority.is_none() || host != authority {
        return Some((StatusCode::MISDIRECTED_REQUEST, "Not this site's address."));
    }
    if let Some(from) = headers.get(header::ORIGIN) {
        let mine = ours
            .map(|u| u.origin().ascii_serialization())
            .unwrap_or_default();
        if from.to_str().ok() != Some(mine.as_str()) {
            return Some((StatusCode::FORBIDDEN, "Not from this site."));
        }
    }
    None
}

/// `host[:port]`, lowercased, with no port when it is the scheme's default (the Host header is
/// read with the origin's scheme): a proxy may spell it out or leave it off (RT-PUB-17).
fn authority_of(u: &url::Url) -> Option<String> {
    let host = u.host_str()?.to_ascii_lowercase();
    Some(match u.port() {
        Some(p) => format!("{host}:{p}"),
        None => host,
    })
}

async fn endpoint(
    State(s): State<AppState>,
    Extension(gate): Extension<Gate>,
    req: Request,
) -> Response {
    let invalid = |status: StatusCode, why: &str| {
        json_response(
            status,
            &json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32600, "message": why}}),
        )
    };
    let (parts, body) = req.into_parts();
    if let Some((status, why)) = refused(&parts.headers, &s.config.origin) {
        return invalid(status, why);
    }
    // The body: at most `MCP_BODY_MAX` bytes, all of it here within `body_wait`.
    let declared = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<usize>().ok());
    if declared.is_some_and(|n| n > limits::MCP_BODY_MAX) {
        return invalid(StatusCode::PAYLOAD_TOO_LARGE, "The request is too large.");
    }
    let read = axum::body::to_bytes(body, limits::MCP_BODY_MAX);
    let body = match tokio::time::timeout(gate.body_wait, read).await {
        Ok(Ok(body)) => body,
        // Longer than it said, or than it may be.
        Ok(Err(_)) => return invalid(StatusCode::PAYLOAD_TOO_LARGE, "The request is too large."),
        Err(_) => {
            return invalid(
                StatusCode::REQUEST_TIMEOUT,
                "The request did not arrive in time.",
            );
        }
    };
    let Ok(msg) = serde_json::from_slice::<Value>(&body) else {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32700, "message": "Parse error"}}),
        );
    };
    let Some(obj) = msg.as_object() else {
        return json_response(
            StatusCode::BAD_REQUEST,
            &json!({"jsonrpc": "2.0", "id": null, "error": {"code": -32600, "message": "One JSON-RPC message per request"}}),
        );
    };
    let method = obj.get("method").and_then(Value::as_str).unwrap_or("");
    let Some(id) = obj.get("id").cloned() else {
        // A notification (initialized, cancelled): nothing to say back.
        return StatusCode::ACCEPTED.into_response();
    };
    let params = obj
        .get("params")
        .cloned()
        .unwrap_or_else(|| Value::Object(Map::new()));
    let result = match method {
        "initialize" => {
            let asked = params["protocolVersion"].as_str();
            let version = asked
                .and_then(|v| SUPPORTED.iter().find(|s| **s == v))
                .copied()
                .unwrap_or(SUPPORTED[0]);
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {"listChanged": false}},
                "serverInfo": {
                    "name": "baseline-public",
                    "title": "Baseline (public, read-only)",
                    "version": crate::routes::health::VERSION,
                },
                "instructions": "This is the public, read-only copy of a website built with Baseline. \
                    You can search its published pages, read a page, list a page's sections and list \
                    the files shown on its pages. Nothing here can change the site.",
            })
        }
        "ping" => json!({}),
        "tools/list" => tool_list(),
        "tools/call" => {
            // The request is read and is a tool call: now one of the shared connections, kept
            // while the tool reads.
            let Some(_turn) = gate.shared.turn().await else {
                return limits::busy();
            };
            match call(&s, &params).await {
                Ok(v) => v,
                Err((code, message)) => return error(id, code, &message),
            }
        }
        _ => return error(id, -32601, "Method not found"),
    };
    json_response(
        StatusCode::OK,
        &json!({"jsonrpc": "2.0", "id": id, "result": result}),
    )
}

/// A tool's answer: its JSON as text and as structured content.
fn answer(v: Value) -> Value {
    json!({
        "content": [{"type": "text", "text": v.to_string()}],
        "structuredContent": v,
        "isError": false
    })
}

/// A refusal the model can read (a missing page, a bad argument): not a protocol error.
fn refusal(message: &str) -> Value {
    json!({"content": [{"type": "text", "text": message}], "isError": true})
}

async fn call(s: &AppState, params: &Value) -> Result<Value, (i64, String)> {
    let name = params["name"].as_str().unwrap_or("");
    if !TOOLS.iter().any(|(n, _, _)| *n == name) {
        return Err((-32602, format!("Unknown tool: {name}")));
    }
    let empty = Map::new();
    let args = match params.get("arguments") {
        None | Some(Value::Null) => &empty,
        Some(Value::Object(m)) => m,
        Some(_) => return Err((-32602, "arguments must be an object".into())),
    };
    let failed = |e: &dyn std::fmt::Display| {
        tracing::warn!(error = %e, tool = name, "public: MCP tool failed");
        refusal("That could not be read just now. Try again.")
    };
    let path = || {
        read::arg(args, "path")
            .map(str::trim)
            .filter(|p| p.starts_with('/') && p.len() <= 2048)
    };
    Ok(match name {
        "search" => {
            let q = read::arg(args, "query").unwrap_or("");
            if q.chars().count() > MAX_QUERY {
                return Ok(refusal("That search is too long. Use fewer words."));
            }
            let page = args.get("page").and_then(Value::as_i64).unwrap_or(1);
            let type_name = read::arg(args, "type");
            match read::search(&s.db, q, type_name, page).await {
                Ok((items, total)) => answer(json!({"items": items, "total": total})),
                Err(e) => failed(&e),
            }
        }
        "get_page" => match path() {
            None => refusal("Give the page's address as path, starting with /."),
            Some(p) => match read::page(&s.db, p).await {
                Ok(Some(page)) => answer(json!(page)),
                Ok(None) => refusal("There is no published page at that address."),
                Err(e) => failed(&e),
            },
        },
        "list_sections" => match path() {
            None => refusal("Give the page's address as path, starting with /."),
            Some(p) => match read::sections(&s.db, p).await {
                Ok(Some(list)) => answer(json!({"items": list})),
                Ok(None) => refusal("There is no published page at that address."),
                Err(e) => failed(&e),
            },
        },
        _ => {
            let cursor = match read::arg(args, "cursor").filter(|c| !c.is_empty()) {
                None => None,
                Some(c) => match uuid::Uuid::parse_str(c) {
                    Ok(id) => Some(id),
                    Err(_) => return Ok(refusal("cursor is not one this gave.")),
                },
            };
            let limit = args.get("limit").and_then(Value::as_i64);
            match read::media(&s.db, cursor, limit).await {
                Ok(list) => answer(json!(list)),
                Err(e) => failed(&e),
            }
        }
    })
}
