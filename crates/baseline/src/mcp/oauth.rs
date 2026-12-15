//! OAuth 2.1 for MCP clients, per the MCP authorization spec (2025-06-18): this server is both
//! the protected resource (`/mcp`) and its authorization server.
//!
//! - `GET /.well-known/oauth-protected-resource` (RFC 9728), also at `…/mcp`: where to get a
//!   token. `/mcp` points here from its 401 `WWW-Authenticate`.
//! - `GET /.well-known/oauth-authorization-server` (RFC 8414).
//! - `POST /oauth/register` (RFC 7591): dynamic client registration. Public clients only
//!   (`token_endpoint_auth_method: none`); redirect addresses must be https, loopback http
//!   (any port, RFC 8252) or a private-use scheme.
//! - `GET /oauth/authorize`: authorization code with PKCE (S256 only). Checks the client and
//!   redirect address, stores the request, and sends the browser to the admin page
//!   `/admin/agents/authorize?request=<id>`, where a person with `agents.connect` sees which
//!   client is asking and picks the agent it acts as: an existing one, or a new one with a role
//!   and a policy (like P08). The page calls `POST /api/v1/oauth/requests/{id}/approve` (or
//!   `/deny`) and follows the `redirect_to` it answers (`crate::admin::agents::authorize`).
//! - `POST /oauth/token`: `authorization_code` (with `code_verifier`) and `refresh_token`.
//!   Access tokens are ordinary agent tokens (`bl_agt_…`, one hour), so the agent's role,
//!   policy, limits and audit apply unchanged. Refresh tokens (`bl_agr_…`, 30 days) rotate on
//!   every use; reusing a spent one revokes everything from that grant. A code works once;
//!   using it twice revokes what the first use issued.
//! - `POST /oauth/revoke` (RFC 7009).
//! - `resource` (RFC 8707), when sent, must be this server's `/mcp` address or its origin.
use crate::AppState;
use crate::agents::{
    Policy,
    api::{AgentInput, insert_agent},
    tokens,
};
use crate::auth::{
    ApiError, ApiResult, CurrentPrincipal, PrincipalKind, audit, crypto,
    permissions::AGENTS_CONNECT, session::ClientInfo, throttle::Window,
};
use crate::manifest::{Auth, Body, Kind, Method, Route, Routes};
use crate::mcp::registry::{Effect, Op, obj, one_of, string, uuid};
use axum::{
    Json,
    body::Bytes,
    extract::{Path, Query, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Duration, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::LazyLock;
use std::time::Duration as StdDuration;
use uuid::Uuid;

pub const ACCESS_TTL: Duration = Duration::hours(1);
pub const REFRESH_TTL: Duration = Duration::days(30);
const REQUEST_TTL: Duration = Duration::minutes(10);
/// Where the browser goes to approve a request (the admin page; see the module docs).
pub const AUTHORIZE_PAGE: &str = "/admin/agents/authorize";

const PUB_JSON: Route = Route {
    kind: Kind::Json,
    ..Route::GET
};
const NO_SUCH_ID: &str = "01938a00-0000-7000-8000-0000000000ff";

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/.well-known/oauth-protected-resource",
            ..PUB_JSON
        },
        get(protected_resource),
    )
    .add(
        Route {
            path: "/.well-known/oauth-protected-resource/mcp",
            ..PUB_JSON
        },
        get(protected_resource),
    )
    .add(
        Route {
            path: "/.well-known/oauth-authorization-server",
            ..PUB_JSON
        },
        get(authorization_server),
    )
    .add(
        Route {
            method: Method::Post,
            path: "/oauth/register",
            body: Some(Body {
                content_type: "application/json",
                data: r#"{"client_name":"Sample client","redirect_uris":["http://127.0.0.1:33418/callback"]}"#,
            }),
            expect_status: 201,
            load_test: false, // registers a client
            ..PUB_JSON
        },
        post(register),
    )
    .add(
        Route {
            path: "/oauth/authorize",
            query: "response_type=code&client_id=nobody",
            expect_status: 400,
            ..PUB_JSON
        },
        get(authorize),
    )
    .add(
        Route {
            method: Method::Post,
            path: "/oauth/token",
            body: Some(Body {
                content_type: "application/x-www-form-urlencoded",
                data: "grant_type=authorization_code&code=nothing&code_verifier=nothing",
            }),
            expect_status: 400,
            ..PUB_JSON
        },
        post(token),
    )
    .add(
        Route {
            method: Method::Post,
            path: "/oauth/revoke",
            body: Some(Body {
                content_type: "application/x-www-form-urlencoded",
                data: "token=nothing",
            }),
            ..PUB_JSON
        },
        post(revoke),
    )
    .add(
        Route {
            path: "/api/v1/oauth/clients",
            auth: Auth::Admin,
            ..PUB_JSON
        },
        get(clients),
    )
    .add(
        Route {
            path: "/api/v1/oauth/requests/{id}",
            params: &[("id", NO_SUCH_ID)],
            auth: Auth::Admin,
            expect_status: 404,
            ..PUB_JSON
        },
        get(request_get),
    )
    .add(
        Route {
            method: Method::Post,
            path: "/api/v1/oauth/requests/{id}/approve",
            params: &[("id", NO_SUCH_ID)],
            auth: Auth::Admin,
            body: Some(Body {
                content_type: "application/json",
                data: "{}",
            }),
            expect_status: 404,
            load_test: false, // writes
            ..PUB_JSON
        },
        post(request_approve),
    )
    .add(
        Route {
            method: Method::Post,
            path: "/api/v1/oauth/requests/{id}/deny",
            params: &[("id", NO_SUCH_ID)],
            auth: Auth::Admin,
            expect_status: 404,
            load_test: false, // writes
            ..PUB_JSON
        },
        post(request_deny),
    )
}

pub const OPS: &[Op] = &[
    Op {
        name: "oauth.clients.list",
        title: "List MCP clients",
        description: "MCP clients that registered with this site, and how many live tokens each holds.",
        path: "/api/v1/oauth/clients",
        permission: Some(AGENTS_CONNECT),
        ..Op::GET
    },
    Op {
        name: "oauth.requests.get",
        title: "Get a connection request",
        description: "An MCP client asking to connect: which client, where it returns, whether it is still open.",
        path: "/api/v1/oauth/requests/{id}",
        permission: Some(AGENTS_CONNECT),
        input: || obj(json!({"id": uuid("The request's id")}), &["id"]),
        ..Op::GET
    },
    Op {
        name: "oauth.requests.approve",
        title: "Approve a connection",
        description: "Lets an MCP client act as an agent: an existing one (agent_id) or a new one with a role and policy.",
        path: "/api/v1/oauth/requests/{id}/approve",
        permission: Some(AGENTS_CONNECT),
        people_only: true,
        input: || {
            obj(
                json!({
                    "id": uuid("The request's id"),
                    "agent_id": uuid("Connect as this existing agent"),
                    "name": string("For a new agent: its name; default the client's name"),
                    "role_id": uuid("For a new agent: its role"),
                    "policy": one_of("For a new agent", &["act_alone", "draft", "suggest", "read_only"]),
                }),
                &["id"],
            )
        },
        ..Op::write(Effect::Admin, "approve")
    },
    Op {
        name: "oauth.requests.deny",
        title: "Deny a connection",
        description: "Refuses an MCP client's request to connect.",
        path: "/api/v1/oauth/requests/{id}/deny",
        permission: Some(AGENTS_CONNECT),
        people_only: true,
        input: || obj(json!({"id": uuid("The request's id")}), &["id"]),
        ..Op::write(Effect::Admin, "deny")
    },
];

// --- Metadata -------------------------------------------------------------------------------

fn resource(app: &AppState) -> String {
    format!("{}/mcp", app.auth.config.base())
}

async fn protected_resource(State(app): State<AppState>) -> Json<Value> {
    let base = app.auth.config.base();
    Json(json!({
        "resource": resource(&app),
        "authorization_servers": [base],
        "bearer_methods_supported": ["header"],
        "scopes_supported": ["mcp"],
        "resource_name": app.auth.config.site_name,
    }))
}

async fn authorization_server(State(app): State<AppState>) -> Json<Value> {
    let base = app.auth.config.base();
    Json(json!({
        "issuer": base,
        "authorization_endpoint": format!("{base}/oauth/authorize"),
        "token_endpoint": format!("{base}/oauth/token"),
        "registration_endpoint": format!("{base}/oauth/register"),
        "revocation_endpoint": format!("{base}/oauth/revoke"),
        "response_types_supported": ["code"],
        "grant_types_supported": ["authorization_code", "refresh_token"],
        "code_challenge_methods_supported": ["S256"],
        "token_endpoint_auth_methods_supported": ["none"],
        "revocation_endpoint_auth_methods_supported": ["none"],
        "scopes_supported": ["mcp"],
        "authorization_response_iss_parameter_supported": true,
    }))
}

// --- Errors ---------------------------------------------------------------------------------

/// An OAuth error body (RFC 6749 §5.2), never cached.
fn oauth_error(status: StatusCode, error: &str, description: impl Into<String>) -> Response {
    no_store(
        (
            status,
            Json(json!({"error": error, "error_description": description.into()})),
        )
            .into_response(),
    )
}

fn no_store(mut res: Response) -> Response {
    res.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    res.headers_mut()
        .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    res
}

fn internal(e: impl std::fmt::Display) -> Response {
    tracing::error!(error = %e, "oauth");
    oauth_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "server_error",
        "Something went wrong on our side.",
    )
}

// --- Registration ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct RegisterInput {
    #[serde(default)]
    client_name: Option<String>,
    #[serde(default)]
    client_uri: Option<String>,
    #[serde(default)]
    redirect_uris: Vec<String>,
}

fn is_loopback(u: &url::Url) -> bool {
    matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))
}

/// https, loopback http, or a private-use scheme (`com.example.app:/cb`).
pub fn redirect_allowed(s: &str) -> bool {
    let Ok(u) = url::Url::parse(s) else {
        return false;
    };
    if u.fragment().is_some() {
        return false;
    }
    match u.scheme() {
        "https" => true,
        "http" => is_loopback(&u),
        "javascript" | "data" | "file" | "blob" | "about" | "vbscript" | "ftp" | "ws" | "wss" => {
            false
        }
        _ => true,
    }
}

/// Exact match, except loopback addresses match on any port (RFC 8252 §7.3).
pub fn redirect_matches(registered: &str, given: &str) -> bool {
    if registered == given {
        return true;
    }
    match (url::Url::parse(registered), url::Url::parse(given)) {
        (Ok(mut a), Ok(mut b)) if a.scheme() == "http" && is_loopback(&a) && is_loopback(&b) => {
            let _ = a.set_port(None);
            let _ = b.set_port(None);
            a == b
        }
        _ => false,
    }
}

/// Anyone may register a client and start an authorization request, and each stores a row:
/// so many per address, and so many in all, in a while. Past it the answer is 429.
/// (Requests for a client that does not exist store nothing and are not counted.)
static REGISTRATIONS: LazyLock<Window> =
    LazyLock::new(|| Window::new(10, StdDuration::from_secs(3600)));
static ALL_REGISTRATIONS: LazyLock<Window> =
    LazyLock::new(|| Window::new(300, StdDuration::from_secs(3600)));
static REQUESTS: LazyLock<Window> = LazyLock::new(|| Window::new(30, StdDuration::from_secs(600)));
static ALL_REQUESTS: LazyLock<Window> =
    LazyLock::new(|| Window::new(1200, StdDuration::from_secs(600)));

/// The longest redirect address, `state`, `scope` or `resource` kept.
const MAX_URI: usize = 2000;
const MAX_STATE: usize = 1000;

fn too_many(wait: i64) -> Response {
    let mut res = oauth_error(
        StatusCode::TOO_MANY_REQUESTS,
        "temporarily_unavailable",
        "Too many requests from your network. Wait a while and try again.",
    );
    if let Ok(v) = HeaderValue::from_str(&wait.to_string()) {
        res.headers_mut().insert(header::RETRY_AFTER, v);
    }
    res
}

/// Counts one against the caller's address and against everyone; `Err(429)` when over.
fn counted(per_address: &Window, all: &Window, client: &ClientInfo) -> Result<(), Response> {
    per_address
        .count(client.ip.as_deref().unwrap_or("unknown"))
        .and_then(|()| all.count("*"))
        .map_err(too_many)
}

/// Housekeeping rides along with registration: clients that were registered and never used,
/// and requests nobody finished, go after a week and a day.
async fn forget_unused(app: &AppState) {
    let r = crate::timing::db(
        sqlx::query(
            "DELETE FROM oauth_grant
              WHERE status IN ('pending', 'denied') AND expires_at < now() - interval '1 day'",
        )
        .execute(&app.db),
    )
    .await;
    if let Err(e) = r {
        tracing::warn!(error = %e, "oauth: could not forget old requests");
    }
    let r = crate::timing::db(
        sqlx::query(
            "DELETE FROM oauth_client c
              WHERE c.created_at < now() - interval '7 days' AND c.last_used_at IS NULL
                AND NOT EXISTS (SELECT 1 FROM oauth_grant g WHERE g.client_id = c.id)
                AND NOT EXISTS (SELECT 1 FROM agent_token t WHERE t.oauth_client_id = c.id)",
        )
        .execute(&app.db),
    )
    .await;
    if let Err(e) = r {
        tracing::warn!(error = %e, "oauth: could not forget unused clients");
    }
}

async fn register(State(app): State<AppState>, client: ClientInfo, body: Bytes) -> Response {
    if let Err(res) = counted(&REGISTRATIONS, &ALL_REGISTRATIONS, &client) {
        return res;
    }
    let Ok(input) = serde_json::from_slice::<RegisterInput>(&body) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "Send JSON client metadata with redirect_uris.",
        );
    };
    if input.redirect_uris.is_empty() || input.redirect_uris.len() > 10 {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "Register 1 to 10 redirect_uris.",
        );
    }
    if input.redirect_uris.iter().any(|u| u.len() > MAX_URI) {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "A redirect address is too long.",
        );
    }
    if let Some(bad) = input.redirect_uris.iter().find(|u| !redirect_allowed(u)) {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            format!("{bad} is not allowed: use https, loopback http, or an app's own scheme."),
        );
    }
    let name: String = input
        .client_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("MCP client")
        .chars()
        .take(200)
        .collect();
    let client_uri: String = input
        .client_uri
        .unwrap_or_default()
        .chars()
        .take(500)
        .collect();
    forget_unused(&app).await;
    let id = format!("blc_{}", &tokens::generate("")[..24]);
    let r = crate::timing::db(
        sqlx::query(
            "INSERT INTO oauth_client (id, name, uri, redirect_uris) VALUES ($1, $2, $3, $4)",
        )
        .bind(&id)
        .bind(&name)
        .bind(&client_uri)
        .bind(&input.redirect_uris)
        .execute(&app.db),
    )
    .await;
    if let Err(e) = r {
        return internal(e);
    }
    no_store(
        (
            StatusCode::CREATED,
            Json(json!({
                "client_id": id,
                "client_id_issued_at": Utc::now().timestamp(),
                "client_name": name,
                "client_uri": client_uri,
                "redirect_uris": input.redirect_uris,
                "grant_types": ["authorization_code", "refresh_token"],
                "response_types": ["code"],
                "token_endpoint_auth_method": "none",
                "scope": "mcp",
            })),
        )
            .into_response(),
    )
}

// --- Authorization --------------------------------------------------------------------------

#[derive(Deserialize)]
struct AuthorizeQuery {
    response_type: Option<String>,
    client_id: Option<String>,
    redirect_uri: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
    state: Option<String>,
    scope: Option<String>,
    resource: Option<String>,
}

fn with_query(base: &str, pairs: &[(&str, &str)]) -> String {
    let mut u = url::Url::parse(base).expect("redirect addresses are checked at registration");
    {
        let mut q = u.query_pairs_mut();
        for (k, v) in pairs {
            q.append_pair(k, v);
        }
    }
    u.to_string()
}

fn see_other(to: &str) -> Response {
    (StatusCode::SEE_OTHER, [(header::LOCATION, to.to_owned())]).into_response()
}

fn resource_ok(app: &AppState, r: &str) -> bool {
    let r = r.trim_end_matches('/');
    r == resource(app) || r == app.auth.config.base()
}

async fn authorize(
    State(app): State<AppState>,
    caller: ClientInfo,
    Query(q): Query<AuthorizeQuery>,
) -> Response {
    let bad = |d: &str| oauth_error(StatusCode::BAD_REQUEST, "invalid_request", d.to_owned());
    let Some(client_id) = q.client_id.as_deref() else {
        return bad("client_id is required.");
    };
    let client: Option<(String, Vec<String>)> = match crate::timing::db(
        sqlx::query_as("SELECT name, redirect_uris FROM oauth_client WHERE id = $1")
            .bind(client_id)
            .fetch_optional(&app.db),
    )
    .await
    {
        Ok(c) => c,
        Err(e) => return internal(e),
    };
    let Some((_, uris)) = client else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_client",
            "Unknown client_id. Register first.",
        );
    };
    let redirect = match q.redirect_uri.as_deref() {
        Some(r) if uris.iter().any(|u| redirect_matches(u, r)) => r.to_owned(),
        None if uris.len() == 1 => uris[0].clone(),
        _ => return bad("redirect_uri does not match a registered one."),
    };
    // From here, errors go back to the client.
    let state = q.state.clone().unwrap_or_default();
    let back = |error: &str, d: &str| {
        let mut pairs = vec![("error", error), ("error_description", d)];
        if !state.is_empty() {
            pairs.push(("state", &state));
        }
        see_other(&with_query(&redirect, &pairs))
    };
    if q.response_type.as_deref() != Some("code") {
        return back("unsupported_response_type", "Only response_type=code.");
    }
    let Some(challenge) = q
        .code_challenge
        .as_deref()
        .filter(|c| (43..=128).contains(&c.len()))
    else {
        return back("invalid_request", "PKCE is required: send code_challenge.");
    };
    if q.code_challenge_method.as_deref() != Some("S256") {
        return back("invalid_request", "code_challenge_method must be S256.");
    }
    if let Some(r) = q.resource.as_deref()
        && !resource_ok(&app, r)
    {
        return back(
            "invalid_target",
            "This server's resource is its /mcp address.",
        );
    }
    if state.len() > MAX_STATE || q.scope.as_deref().is_some_and(|s| s.len() > MAX_STATE) {
        return back("invalid_request", "state or scope is too long.");
    }
    // A request is about to be stored: count it.
    if let Err(res) = counted(&REQUESTS, &ALL_REQUESTS, &caller) {
        return res;
    }
    let id = Uuid::now_v7();
    let r = crate::timing::db(
        sqlx::query(
            "INSERT INTO oauth_grant (id, client_id, redirect_uri, code_challenge, state, scope,
                                      resource, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(id)
        .bind(client_id)
        .bind(&redirect)
        .bind(challenge)
        .bind(&q.state)
        .bind(q.scope.as_deref().unwrap_or("mcp"))
        .bind(&q.resource)
        .bind(Utc::now() + REQUEST_TTL)
        .execute(&app.db),
    )
    .await;
    if let Err(e) = r {
        return internal(e);
    }
    see_other(&format!("{AUTHORIZE_PAGE}?request={id}"))
}

#[derive(sqlx::FromRow)]
struct Grant {
    id: Uuid,
    client_id: String,
    client_name: String,
    client_uri: String,
    redirect_uri: String,
    state: Option<String>,
    scope: String,
    status: String,
    agent_id: Option<Uuid>,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
}

async fn load_grant(app: &AppState, id: Uuid) -> ApiResult<Grant> {
    crate::timing::db(
        sqlx::query_as::<_, Grant>(
            "SELECT g.id, g.client_id, c.name AS client_name, c.uri AS client_uri, g.redirect_uri,
                    g.state, g.scope, g.status, g.agent_id, g.created_at, g.expires_at
               FROM oauth_grant g JOIN oauth_client c ON c.id = g.client_id
               LEFT JOIN agent a ON a.id = g.agent_id
              WHERE g.id = $1
                AND (g.agent_id IS NULL OR a.site_id IS NULL
                     OR a.site_id = COALESCE($2::uuid, site_only()))",
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(&app.db),
    )
    .await?
    .ok_or_else(|| ApiError::not_found("That connection request"))
}

fn grant_view(g: &Grant) -> Value {
    json!({
        "id": g.id,
        "client": {"id": g.client_id, "name": g.client_name, "uri": g.client_uri},
        "redirect_uri": g.redirect_uri,
        "scope": g.scope,
        "status": g.status,
        "agent_id": g.agent_id,
        "created_at": g.created_at,
        "expires_at": g.expires_at,
        "expired": g.expires_at <= Utc::now(),
    })
}

fn connector(me: &CurrentPrincipal) -> ApiResult<()> {
    if me.kind == PrincipalKind::Agent {
        return Err(tokens::people_only());
    }
    me.require(AGENTS_CONNECT)
}

pub(crate) async fn request_get(
    State(app): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    me.require(AGENTS_CONNECT)?;
    Ok(Json(grant_view(&load_grant(&app, id).await?)))
}

#[derive(Deserialize, Default)]
struct ApproveInput {
    agent_id: Option<Uuid>,
    #[serde(flatten)]
    agent: AgentInput,
}

fn open(g: &Grant) -> ApiResult<()> {
    if g.status != "pending" {
        return Err(ApiError::conflict(
            "already_decided",
            format!("This request was already {}.", g.status),
        ));
    }
    if g.expires_at <= Utc::now() {
        return Err(ApiError::conflict(
            "expired",
            "This request expired. Start connecting again from the client.",
        ));
    }
    Ok(())
}

pub(crate) async fn request_approve(
    State(app): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    body: Bytes,
) -> ApiResult<Json<Value>> {
    connector(&me)?;
    let g = load_grant(&app, id).await?;
    open(&g)?;
    let input: ApproveInput = crate::agents::api::optional_json(&body)?;
    let mut tx = crate::timing::db(app.db.begin()).await?;
    let agent_id = match input.agent_id {
        Some(a) => {
            let exists: bool = crate::timing::db(
                // This site's agents only.
                sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM agent WHERE id = $1
                         AND site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only()))",
                )
                .bind(a)
                .bind(crate::sites::current())
                .fetch_one(&mut *tx),
            )
            .await?;
            if !exists {
                return Err(ApiError::not_found("That agent"));
            }
            // Connecting a client to an agent hands it that agent's reach.
            crate::auth::people::may_act_for(&mut tx, &me, a).await?;
            a
        }
        None => {
            let role_id = input.agent.role_id.ok_or_else(|| {
                ApiError::bad_request(
                    "role_required",
                    "Pick an existing agent, or give the new one a role.",
                )
            })?;
            let policy = match input.agent.policy.as_deref() {
                None => Policy::Suggest,
                Some(p) => Policy::parse(p).ok_or_else(|| {
                    ApiError::bad_request(
                        "invalid_policy",
                        "Policy is act_alone, draft, suggest or read_only.",
                    )
                })?,
            };
            let mut a = input.agent;
            if a.name.as_deref().is_none_or(|n| n.trim().is_empty()) {
                a.name = Some(g.client_name.clone());
            }
            if a.connects_as.is_none() {
                a.connects_as = Some(format!("{}, over MCP", g.client_name));
            }
            // Only roles the approver could give.
            let perms: Vec<String> = crate::timing::db(
                sqlx::query_scalar("SELECT unnest(permissions) FROM role WHERE id = $1")
                    .bind(role_id)
                    .fetch_all(&mut *tx),
            )
            .await?;
            let all = me.permissions.iter().any(|x| x == "*");
            if !all
                && perms
                    .iter()
                    .any(|p| p == "*" || p.ends_with(".*") || !me.can(p))
            {
                return Err(ApiError::forbidden(
                    "role_too_broad",
                    "You can't give a role with permissions you don't have.",
                ));
            }
            insert_agent(&mut tx, me.id, &a, role_id, policy).await?
        }
    };
    let code = crypto::random_token();
    let n = crate::timing::db(
        sqlx::query(
            "UPDATE oauth_grant SET status = 'approved', agent_id = $2, decided_by = $3,
                    decided_at = now(), code_hash = $4, expires_at = now() + interval '10 minutes'
              WHERE id = $1 AND status = 'pending'",
        )
        .bind(id)
        .bind(agent_id)
        .bind(me.id)
        .bind(crypto::hash_token(&code))
        .execute(&mut *tx),
    )
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::conflict(
            "already_decided",
            "Someone decided this request already.",
        ));
    }
    audit::record(
        &mut *tx,
        me.id,
        "agent.oauth.approve",
        "oauth_grant",
        id,
        Some(json!({"client_id": g.client_id, "agent_id": agent_id})),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    let base = app.auth.config.base();
    let mut pairs = vec![("code", code.as_str()), ("iss", base.as_str())];
    if let Some(s) = g.state.as_deref() {
        pairs.push(("state", s));
    }
    Ok(Json(json!({
        "agent_id": agent_id,
        "redirect_to": with_query(&g.redirect_uri, &pairs),
    })))
}

pub(crate) async fn request_deny(
    State(app): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    connector(&me)?;
    let g = load_grant(&app, id).await?;
    open(&g)?;
    crate::timing::db(
        sqlx::query(
            "UPDATE oauth_grant SET status = 'denied', decided_by = $2, decided_at = now()
              WHERE id = $1 AND status = 'pending'",
        )
        .bind(id)
        .bind(me.id)
        .execute(&app.db),
    )
    .await?;
    audit::record(
        &app.db,
        me.id,
        "agent.oauth.deny",
        "oauth_grant",
        id,
        Some(json!({"client_id": g.client_id})),
    )
    .await?;
    let mut pairs = vec![
        ("error", "access_denied"),
        ("error_description", "A person declined the connection."),
    ];
    if let Some(s) = g.state.as_deref() {
        pairs.push(("state", s));
    }
    Ok(Json(
        json!({"redirect_to": with_query(&g.redirect_uri, &pairs)}),
    ))
}

async fn clients(State(app): State<AppState>, me: CurrentPrincipal) -> ApiResult<Json<Value>> {
    me.require(AGENTS_CONNECT)?;
    #[derive(sqlx::FromRow)]
    struct Row {
        id: String,
        name: String,
        uri: String,
        redirect_uris: Vec<String>,
        created_at: DateTime<Utc>,
        last_used_at: Option<DateTime<Utc>>,
        live_tokens: i64,
    }
    let rows = crate::timing::db(
        sqlx::query_as::<_, Row>(
            "SELECT c.id, c.name, c.uri, c.redirect_uris, c.created_at, c.last_used_at,
                    (SELECT count(*) FROM agent_token t JOIN agent a ON a.id = t.agent_id
                      WHERE t.oauth_client_id = c.id AND t.revoked_at IS NULL
                        AND t.expires_at > now()
                        AND a.site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())) AS live_tokens
               FROM oauth_client c
              WHERE EXISTS (SELECT 1 FROM oauth_grant g JOIN agent a ON a.id = g.agent_id
                             WHERE g.client_id = c.id
                               AND a.site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only()))
                 OR NOT EXISTS (SELECT 1 FROM oauth_grant g
                                 WHERE g.client_id = c.id AND g.agent_id IS NOT NULL)
              ORDER BY c.created_at DESC LIMIT 200",
        )
        .bind(crate::sites::current())
        .fetch_all(&app.db),
    )
    .await?;
    let items: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({"id": r.id, "name": r.name, "uri": r.uri, "redirect_uris": r.redirect_uris,
                   "created_at": r.created_at, "last_used_at": r.last_used_at,
                   "live_tokens": r.live_tokens})
        })
        .collect();
    Ok(Json(json!({"items": items})))
}

// --- Tokens ---------------------------------------------------------------------------------

fn form(body: &[u8]) -> HashMap<String, String> {
    url::form_urlencoded::parse(body).into_owned().collect()
}

pub fn pkce_ok(verifier: &str, challenge: &str) -> bool {
    (43..=128).contains(&verifier.len())
        && crypto::constant_time_eq(
            URL_SAFE_NO_PAD
                .encode(Sha256::digest(verifier.as_bytes()))
                .as_bytes(),
            challenge.as_bytes(),
        )
}

/// Revokes every access and refresh token issued from a grant.
async fn revoke_grant(conn: &mut sqlx::PgConnection, grant: Uuid) -> sqlx::Result<()> {
    crate::timing::db(
        sqlx::query(
            "UPDATE agent_token SET revoked_at = now() WHERE oauth_grant_id = $1 AND revoked_at IS NULL",
        )
        .bind(grant)
        .execute(&mut *conn),
    )
    .await?;
    crate::timing::db(
        sqlx::query(
            "UPDATE oauth_refresh SET revoked_at = now() WHERE grant_id = $1 AND revoked_at IS NULL",
        )
        .bind(grant)
        .execute(&mut *conn),
    )
    .await?;
    Ok(())
}

/// Access and refresh token for an agent, from a grant.
async fn issue(
    conn: &mut sqlx::PgConnection,
    agent: Uuid,
    client: &str,
    grant: Uuid,
) -> ApiResult<Value> {
    let active: Option<String> = crate::timing::db(
        sqlx::query_scalar(
            "SELECT status FROM agent WHERE id = $1
                AND (site_id IS NULL OR site_id = COALESCE($2::uuid, site_only()))",
        )
        .bind(agent)
        .bind(crate::sites::current())
        .fetch_optional(&mut *conn),
    )
    .await?;
    // Another site's agent: as if the grant were unknown here.
    let Some(active) = active else {
        return Err(ApiError::bad_request(
            "invalid_grant",
            "That grant is not valid.",
        ));
    };
    if active != "active" {
        return Err(ApiError::forbidden("agent_paused", "The agent is paused."));
    }
    let (_, access, _) = tokens::mint(
        &mut *conn,
        agent,
        None,
        ACCESS_TTL,
        "oauth",
        Some(client),
        Some(grant),
    )
    .await?;
    let refresh = tokens::generate(tokens::REFRESH_PREFIX);
    crate::timing::db(
        sqlx::query(
            "INSERT INTO oauth_refresh (token_hash, id, grant_id, agent_id, client_id, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(crypto::hash_token(&refresh))
        .bind(Uuid::now_v7())
        .bind(grant)
        .bind(agent)
        .bind(client)
        .bind(Utc::now() + REFRESH_TTL)
        .execute(&mut *conn),
    )
    .await?;
    crate::timing::db(
        sqlx::query("UPDATE oauth_client SET last_used_at = now() WHERE id = $1")
            .bind(client)
            .execute(&mut *conn),
    )
    .await?;
    Ok(json!({
        "access_token": access,
        "token_type": "Bearer",
        "expires_in": ACCESS_TTL.num_seconds(),
        "refresh_token": refresh,
        "scope": "mcp",
    }))
}

async fn token(State(app): State<AppState>, body: Bytes) -> Response {
    let f = form(&body);
    let r = match f.get("grant_type").map(String::as_str) {
        Some("authorization_code") => code_grant(&app, &f).await,
        Some("refresh_token") => refresh_grant(&app, &f).await,
        Some(_) => Err(oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "grant_type is authorization_code or refresh_token.",
        )),
        None => Err(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "grant_type is required.",
        )),
    };
    match r {
        Ok(v) => no_store(Json(v).into_response()),
        Err(res) => res,
    }
}

fn invalid_grant(d: &str) -> Response {
    oauth_error(StatusCode::BAD_REQUEST, "invalid_grant", d.to_owned())
}

fn api_err(e: ApiError) -> Response {
    if e.status.is_server_error() {
        internal(e.message)
    } else {
        invalid_grant(&e.message)
    }
}

async fn code_grant(app: &AppState, f: &HashMap<String, String>) -> Result<Value, Response> {
    let (Some(code), Some(verifier)) = (f.get("code"), f.get("code_verifier")) else {
        return Err(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "code and code_verifier are required.",
        ));
    };
    let mut tx = crate::timing::db(app.db.begin()).await.map_err(internal)?;
    #[derive(sqlx::FromRow)]
    struct Row {
        id: Uuid,
        client_id: String,
        redirect_uri: String,
        code_challenge: String,
        status: String,
        agent_id: Option<Uuid>,
        expires_at: DateTime<Utc>,
    }
    let g = crate::timing::db(
        sqlx::query_as::<_, Row>(
            "SELECT id, client_id, redirect_uri, code_challenge, status, agent_id, expires_at
               FROM oauth_grant WHERE code_hash = $1 FOR UPDATE",
        )
        .bind(crypto::hash_token(code))
        .fetch_optional(&mut *tx),
    )
    .await
    .map_err(internal)?
    .ok_or_else(|| invalid_grant("That code is not valid."))?;
    if g.status == "used" {
        // A second use: someone else may hold the code. Stop what the first use issued.
        revoke_grant(&mut tx, g.id).await.map_err(internal)?;
        crate::timing::db(tx.commit()).await.map_err(internal)?;
        return Err(invalid_grant("That code was already used."));
    }
    if g.status != "approved" || g.expires_at <= Utc::now() {
        return Err(invalid_grant("That code expired."));
    }
    if f.get("client_id").is_some_and(|c| *c != g.client_id) {
        return Err(invalid_grant("The code was issued to another client."));
    }
    if f.get("redirect_uri").is_some_and(|r| *r != g.redirect_uri) {
        return Err(invalid_grant(
            "redirect_uri does not match the authorization request.",
        ));
    }
    if !pkce_ok(verifier, &g.code_challenge) {
        return Err(invalid_grant(
            "code_verifier does not match the code_challenge.",
        ));
    }
    crate::timing::db(
        sqlx::query("UPDATE oauth_grant SET status = 'used' WHERE id = $1")
            .bind(g.id)
            .execute(&mut *tx),
    )
    .await
    .map_err(internal)?;
    let agent = g.agent_id.ok_or_else(|| invalid_grant("No agent."))?;
    let v = issue(&mut tx, agent, &g.client_id, g.id)
        .await
        .map_err(api_err)?;
    crate::timing::db(tx.commit()).await.map_err(internal)?;
    Ok(v)
}

async fn refresh_grant(app: &AppState, f: &HashMap<String, String>) -> Result<Value, Response> {
    let Some(rt) = f.get("refresh_token") else {
        return Err(oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "refresh_token is required.",
        ));
    };
    let mut tx = crate::timing::db(app.db.begin()).await.map_err(internal)?;
    #[derive(sqlx::FromRow)]
    struct Row {
        id: Uuid,
        grant_id: Uuid,
        agent_id: Uuid,
        client_id: String,
        expires_at: DateTime<Utc>,
        used: bool,
        revoked: bool,
    }
    let r = crate::timing::db(
        sqlx::query_as::<_, Row>(
            "SELECT id, grant_id, agent_id, client_id, expires_at, (used_at IS NOT NULL) AS used,
                    (revoked_at IS NOT NULL) AS revoked
               FROM oauth_refresh WHERE token_hash = $1 FOR UPDATE",
        )
        .bind(crypto::hash_token(rt))
        .fetch_optional(&mut *tx),
    )
    .await
    .map_err(internal)?
    .ok_or_else(|| invalid_grant("That refresh token is not valid."))?;
    if r.used && !r.revoked {
        revoke_grant(&mut tx, r.grant_id).await.map_err(internal)?;
        crate::timing::db(tx.commit()).await.map_err(internal)?;
        return Err(invalid_grant(
            "That refresh token was already used, so its tokens were revoked. Connect again.",
        ));
    }
    if r.revoked || r.used {
        return Err(invalid_grant("That refresh token was revoked."));
    }
    if r.expires_at <= Utc::now() {
        return Err(invalid_grant("That refresh token expired. Connect again."));
    }
    if f.get("client_id").is_some_and(|c| *c != r.client_id) {
        return Err(invalid_grant(
            "The refresh token was issued to another client.",
        ));
    }
    crate::timing::db(
        sqlx::query("UPDATE oauth_refresh SET used_at = now() WHERE id = $1")
            .bind(r.id)
            .execute(&mut *tx),
    )
    .await
    .map_err(internal)?;
    let v = issue(&mut tx, r.agent_id, &r.client_id, r.grant_id)
        .await
        .map_err(api_err)?;
    crate::timing::db(tx.commit()).await.map_err(internal)?;
    Ok(v)
}

/// RFC 7009: always 200, whether or not the token was known.
async fn revoke(State(app): State<AppState>, body: Bytes) -> Response {
    let f = form(&body);
    if let Some(t) = f.get("token") {
        let h = crypto::hash_token(t);
        let r = if t.starts_with(tokens::REFRESH_PREFIX) {
            crate::timing::db(
                sqlx::query("UPDATE oauth_refresh SET revoked_at = now() WHERE token_hash = $1 AND revoked_at IS NULL")
                    .bind(h)
                    .execute(&app.db),
            )
            .await
        } else {
            crate::timing::db(
                sqlx::query("UPDATE agent_token SET revoked_at = now() WHERE token_hash = $1 AND revoked_at IS NULL")
                    .bind(h)
                    .execute(&app.db),
            )
            .await
        };
        if let Err(e) = r {
            return internal(e);
        }
    }
    no_store(StatusCode::OK.into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirects() {
        assert!(redirect_allowed("https://claude.ai/api/mcp/auth_callback"));
        assert!(redirect_allowed("http://localhost:33418/callback"));
        assert!(redirect_allowed("http://127.0.0.1/cb"));
        assert!(redirect_allowed("com.example.app:/oauth"));
        assert!(!redirect_allowed("http://evil.example/cb"));
        assert!(!redirect_allowed("javascript:alert(1)"));
        assert!(!redirect_allowed("https://x.example/cb#frag"));
        assert!(redirect_matches(
            "http://127.0.0.1:1/cb",
            "http://127.0.0.1:5555/cb"
        ));
        assert!(!redirect_matches(
            "http://127.0.0.1:1/cb",
            "http://127.0.0.1:5555/other"
        ));
        assert!(!redirect_matches(
            "https://a.example/cb",
            "https://a.example/cb2"
        ));
    }

    #[test]
    fn pkce() {
        // RFC 7636 appendix B.
        assert!(pkce_ok(
            "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk",
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        ));
        assert!(!pkce_ok(
            "short",
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        ));
    }
}
