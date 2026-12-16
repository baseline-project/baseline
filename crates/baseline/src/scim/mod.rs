//! SCIM 2.0 provisioning (RFC 7643, RFC 7644) at `/scim/v2`: an identity provider (Entra ID,
//! Okta, Google) creates, updates, turns off and groups people.
//!
//! - **Who may call.** A bearer token (`bl_scim_…`) made on T12 for one single sign-on provider
//!   and one site. Only its SHA-256 is stored. Used at another site's address it is refused like
//!   a token that does not exist, and everything it lists or changes is its own site's
//!   (`scim_user`, `scim_group` rows keyed by provider and site).
//! - **Users** (`users`) are people. `userName` and `emails` give the email, `name` the name,
//!   `active=false` and DELETE turn the person off and end their sessions; nobody is ever
//!   deleted. A person who also works on another site (a role there), an install administrator,
//!   or the last person with emergency access keeps their account: provisioning takes away what
//!   it gave on this site and ends their sessions, nothing more.
//! - **Groups** (`groups`) become roles through the provider's role mapping (P12) on this site,
//!   by display name. A group no rule names is kept and gives nothing.
//! - **Audit.** Every change is logged as the provider's own agent ("Town staff accounts
//!   provisioning"), made with the first token; T12 shows the last sync and recent errors.
//! - **Discovery** (`discovery`): ServiceProviderConfig, ResourceTypes and Schemas, without a
//!   token.
//!
//! It is a protocol endpoint, like `/mcp` and `/oauth/`: no MCP tools
//! (`mcp::registry::PROTOCOLS`).
pub mod admin;
pub mod dev;
pub mod discovery;
pub mod filter;
pub mod groups;
pub mod patch;
pub mod users;

#[cfg(test)]
mod fixtures;
#[cfg(test)]
mod tests;

use crate::AppState;
use crate::auth::crypto;
use crate::manifest::{Auth, Body, Kind, Route, Routes};
use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use serde_json::{Value, json};
use uuid::Uuid;

pub const BASE: &str = "/scim/v2";
pub const TOKEN_PREFIX: &str = "bl_scim_";
pub const CONTENT_TYPE: &str = "application/scim+json";
pub const ERROR_SCHEMA: &str = "urn:ietf:params:scim:api:messages:2.0:Error";
pub const LIST_SCHEMA: &str = "urn:ietf:params:scim:api:messages:2.0:ListResponse";
/// Most resources one list page returns.
pub const MAX_COUNT: i64 = 200;
/// Recent errors kept per provider and site.
const KEEP_ERRORS: i64 = 20;

// ---- Errors ---------------------------------------------------------------------------------

/// An error in the SCIM error schema (RFC 7644 §3.12).
#[derive(Debug)]
pub struct ScimError {
    pub status: StatusCode,
    pub scim_type: Option<&'static str>,
    pub detail: String,
}

impl ScimError {
    pub fn new(
        status: StatusCode,
        scim_type: Option<&'static str>,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            status,
            scim_type,
            detail: detail.into(),
        }
    }
    pub fn bad(scim_type: &'static str, detail: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, Some(scim_type), detail)
    }
    pub fn not_found(what: &str) -> Self {
        Self::new(
            StatusCode::NOT_FOUND,
            None,
            format!("No {what} with that id here."),
        )
    }
    pub fn conflict(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::CONFLICT, Some("uniqueness"), detail)
    }
    pub fn unauthorized(detail: impl Into<String>) -> Self {
        Self::new(StatusCode::UNAUTHORIZED, None, detail)
    }
    pub fn internal(err: impl std::fmt::Display) -> Self {
        tracing::error!(error = %err, "scim: internal error");
        Self::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            None,
            "Something went wrong in Baseline. Try again.",
        )
    }
}

impl From<sqlx::Error> for ScimError {
    fn from(e: sqlx::Error) -> Self {
        if let sqlx::Error::Database(d) = &e
            && d.code().as_deref() == Some("23505")
        {
            return ScimError::conflict("Another resource here already has that value.");
        }
        ScimError::internal(e)
    }
}

impl From<crate::auth::ApiError> for ScimError {
    fn from(e: crate::auth::ApiError) -> Self {
        let scim_type = match e.status.as_u16() {
            409 => Some("uniqueness"),
            400 => Some("invalidValue"),
            _ => None,
        };
        ScimError::new(e.status, scim_type, e.message)
    }
}

impl IntoResponse for ScimError {
    fn into_response(self) -> Response {
        let mut body = json!({
            "schemas": [ERROR_SCHEMA],
            "status": self.status.as_u16().to_string(),
            "detail": self.detail,
        });
        if let Some(t) = self.scim_type {
            body["scimType"] = json!(t);
        }
        let mut res = scim_json(self.status, &body);
        if self.status == StatusCode::UNAUTHORIZED {
            res.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Bearer realm=\"scim\""),
            );
        }
        res
    }
}

/// A SCIM JSON answer.
pub fn scim_json(status: StatusCode, body: &Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, HeaderValue::from_static(CONTENT_TYPE))],
        body.to_string(),
    )
        .into_response()
}

/// Entra sends booleans as `"True"` and `"False"`.
pub fn truthy(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) if s.eq_ignore_ascii_case("true") => Some(true),
        Value::String(s) if s.eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    }
}

/// A request body as JSON, whatever content type it came with (`application/scim+json`,
/// `application/json`, or none).
pub fn body_json(bytes: &[u8]) -> Result<Value, ScimError> {
    serde_json::from_slice(bytes).map_err(|e| {
        ScimError::bad(
            "invalidSyntax",
            format!("The body is not JSON Baseline can read: {e}."),
        )
    })
}

// ---- Who is calling -------------------------------------------------------------------------

/// The provider and site behind a token.
#[derive(Clone, Debug)]
pub struct Client {
    pub provider_id: Uuid,
    pub provider_name: String,
    pub site_id: Uuid,
    /// The provider's actor on this site: its changes are logged as this agent.
    pub agent_id: Uuid,
    /// Where resources live, for `meta.location`: `https://portalder.gov/scim/v2`.
    pub base: String,
}

impl Client {
    pub fn location(&self, kind: &str, id: Uuid) -> String {
        format!("{}/{kind}/{id}", self.base)
    }
}

/// The token in `Authorization: Bearer`, if it is a SCIM token.
pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    let v = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = v.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("bearer") {
        return None;
    }
    Some(token.trim()).filter(|t| t.starts_with(TOKEN_PREFIX))
}

#[derive(sqlx::FromRow)]
struct TokenRow {
    token_id: Uuid,
    provider_id: Uuid,
    provider_name: String,
    site_id: Uuid,
    agent_id: Uuid,
    agent_status: String,
    stale: bool,
}

/// The client behind the request's token: one query, plus a "last sync" write at most once a
/// minute.
pub async fn authenticate(state: &AppState, headers: &HeaderMap) -> Result<Client, ScimError> {
    let Some(token) = bearer(headers) else {
        return Err(ScimError::unauthorized(
            "Send the provisioning token from Settings › Single sign-on: Authorization: Bearer bl_scim_…",
        ));
    };
    let row = crate::timing::db(
        sqlx::query_as::<_, TokenRow>(
            "SELECT t.id AS token_id, t.provider_id, p.name AS provider_name, t.site_id,
                    c.agent_id, a.status AS agent_status,
                    (t.last_used_at IS NULL OR t.last_used_at < now() - interval '60 seconds') AS stale
               FROM scim_token t
               JOIN scim_client c ON c.provider_id = t.provider_id AND c.site_id = t.site_id
               JOIN oidc_provider p ON p.id = t.provider_id
               JOIN agent a ON a.id = c.agent_id
              WHERE t.token_hash = $1 AND t.revoked_at IS NULL
                AND t.site_id = COALESCE($2::uuid, site_only())",
        )
        .bind(crypto::hash_token(token))
        .bind(crate::sites::current())
        .fetch_optional(&state.db),
    )
    .await?
    .ok_or_else(|| {
        ScimError::unauthorized(
            "That provisioning token is not valid here. Make a new one on Settings › Single sign-on.",
        )
    })?;
    if row.agent_status != "active" {
        return Err(ScimError::new(
            StatusCode::FORBIDDEN,
            None,
            format!(
                "Provisioning from {} is paused. A person can resume it on its agent's page.",
                row.provider_name
            ),
        ));
    }
    if row.stale {
        let _ = crate::timing::db(
            // By one request: the others that found it stale skip both rows rather than queue
            // on their locks.
            sqlx::query(
                "WITH t AS (UPDATE scim_token SET last_used_at = now()
                             WHERE id = (SELECT id FROM scim_token WHERE id = $1
                                            AND (last_used_at IS NULL
                                                 OR last_used_at < now() - interval '60 seconds')
                                            FOR UPDATE SKIP LOCKED)
                             RETURNING 1)
                 UPDATE scim_client SET last_sync_at = now()
                  WHERE provider_id = $2 AND site_id = $3 AND EXISTS (SELECT 1 FROM t)",
            )
            .bind(row.token_id)
            .bind(row.provider_id)
            .bind(row.site_id)
            .execute(&state.db),
        )
        .await;
    }
    Ok(Client {
        provider_id: row.provider_id,
        provider_name: row.provider_name,
        site_id: row.site_id,
        agent_id: row.agent_id,
        base: endpoint(state).await,
    })
}

/// The SCIM endpoint address for the request's site: the install's address on a one-site
/// install, else the site's own.
pub async fn endpoint(state: &AppState) -> String {
    let base = state.auth.config.base();
    if !crate::sites::several(&state.db).await.unwrap_or(false) {
        return format!("{base}{BASE}");
    }
    let origin: Option<String> = crate::timing::db(
        sqlx::query_scalar("SELECT origin FROM site WHERE id = $1")
            .bind(crate::sites::current())
            .fetch_optional(&state.db),
    )
    .await
    .ok()
    .flatten();
    format!(
        "{}{BASE}",
        origin
            .filter(|o| !o.is_empty())
            .unwrap_or(base)
            .trim_end_matches('/')
    )
}

/// Runs a token-checked SCIM operation. A refusal is answered in the SCIM error schema and,
/// when the token was good, kept for T12's "Recent errors".
pub async fn run<F, Fut>(
    state: &AppState,
    headers: &HeaderMap,
    method: &str,
    uri: &axum::http::Uri,
    f: F,
) -> Response
where
    F: FnOnce(Client) -> Fut,
    Fut: std::future::Future<Output = Result<Response, ScimError>>,
{
    let client = match authenticate(state, headers).await {
        Ok(c) => c,
        Err(e) => return e.into_response(),
    };
    let (provider, site) = (client.provider_id, client.site_id);
    match f(client).await {
        Ok(r) => r,
        Err(e) => {
            record_error(state, provider, site, method, uri, &e).await;
            e.into_response()
        }
    }
}

async fn record_error(
    state: &AppState,
    provider: Uuid,
    site: Uuid,
    method: &str,
    uri: &axum::http::Uri,
    e: &ScimError,
) {
    let path: String = uri.path().chars().take(300).collect();
    let r = crate::timing::db(
        sqlx::query(
            // The insert isn't visible to the delete, so keeping the newest KEEP_ERRORS - 1
            // already there keeps KEEP_ERRORS. Only the rows past them are locked (skipping any
            // another request is deleting): locking the kept rows too made every error cost
            // thousands of reads, and a retrying provider sends many.
            "WITH new AS (
                INSERT INTO scim_error (id, provider_id, site_id, method, path, status, scim_type, detail)
                VALUES ($1, $2, $3, $4, $5, $6, $7, $8))
             DELETE FROM scim_error WHERE id IN (
                SELECT id FROM scim_error WHERE provider_id = $2 AND site_id = $3
                   AND id <= (SELECT id FROM scim_error WHERE provider_id = $2 AND site_id = $3
                               ORDER BY id DESC OFFSET $9 LIMIT 1)
                   FOR UPDATE SKIP LOCKED)",
        )
        .bind(Uuid::now_v7())
        .bind(provider)
        .bind(site)
        .bind(method)
        .bind(path)
        .bind(i32::from(e.status.as_u16()))
        .bind(e.scim_type)
        .bind(&e.detail)
        .bind(KEEP_ERRORS - 1)
        .execute(&state.db),
    )
    .await;
    if let Err(err) = r {
        tracing::warn!(error = %err, "scim: could not keep an error");
    }
}

/// Notes the last change for T12's "Last sync".
pub async fn changed<'e>(
    db: impl sqlx::PgExecutor<'e>,
    c: &Client,
    words: &str,
) -> Result<(), ScimError> {
    crate::timing::db(
        sqlx::query(
            "UPDATE scim_client SET last_sync_at = now(), last_change = $3, last_change_at = now()
              WHERE provider_id = $1 AND site_id = $2",
        )
        .bind(c.provider_id)
        .bind(c.site_id)
        .bind(words)
        .execute(db),
    )
    .await?;
    Ok(())
}

/// Audits a change as the provider's agent.
pub async fn audit<'e>(
    db: impl sqlx::PgExecutor<'e>,
    c: &Client,
    action: &str,
    target_type: &str,
    target_id: impl ToString,
    after: Value,
) -> Result<(), ScimError> {
    crate::auth::audit::record(db, c.agent_id, action, target_type, target_id, Some(after))
        .await
        .map_err(ScimError::from)
}

/// `startIndex` and `count` (RFC 7644 §3.4.2.4): 1-based, at most [`MAX_COUNT`].
pub fn paging(start: Option<i64>, count: Option<i64>) -> (i64, i64) {
    let start = start.unwrap_or(1).max(1);
    let count = count.unwrap_or(100).clamp(0, MAX_COUNT);
    (start, count)
}

/// A ListResponse.
pub fn list_response(total: i64, start: i64, resources: Vec<Value>) -> Response {
    scim_json(
        StatusCode::OK,
        &json!({
            "schemas": [LIST_SCHEMA],
            "totalResults": total,
            "startIndex": start,
            "itemsPerPage": resources.len(),
            "Resources": resources,
        }),
    )
}

/// RFC 3339 with milliseconds, as SCIM's dateTime.
pub fn stamp(t: chrono::DateTime<chrono::Utc>) -> String {
    t.to_rfc3339_opts(chrono::SecondsFormat::Millis, true)
}

// ---- The provider's actor and tokens --------------------------------------------------------

/// Makes the provider's provisioning on this site, with its agent, if it isn't there yet.
/// Returns the agent's id.
pub async fn ensure_client(
    conn: &mut sqlx::PgConnection,
    provider_id: Uuid,
    provider_name: &str,
    site_id: Uuid,
) -> sqlx::Result<Uuid> {
    if let Some(agent) = crate::timing::db(
        sqlx::query_scalar::<_, Uuid>(
            "SELECT agent_id FROM scim_client WHERE provider_id = $1 AND site_id = $2",
        )
        .bind(provider_id)
        .bind(site_id)
        .fetch_optional(&mut *conn),
    )
    .await?
    {
        return Ok(agent);
    }
    let agent = Uuid::now_v7();
    crate::timing::db(
        sqlx::query("INSERT INTO principal (id, kind) VALUES ($1, 'agent')")
            .bind(agent)
            .execute(&mut *conn),
    )
    .await?;
    crate::timing::db(
        sqlx::query(
            "INSERT INTO agent (id, name, connects_as, description, policy, site_id)
             VALUES ($1, $2, 'SCIM, provisioning token', $3, 'read_only', $4)",
        )
        .bind(agent)
        .bind(format!("{provider_name} provisioning"))
        .bind(format!(
            "Creates, updates and turns off people from {provider_name}, and keeps their groups (SCIM). Its token is made on Settings › Single sign-on."
        ))
        .bind(site_id)
        .execute(&mut *conn),
    )
    .await?;
    crate::timing::db(
        sqlx::query(
            "INSERT INTO scim_client (provider_id, site_id, agent_id) VALUES ($1, $2, $3)
             ON CONFLICT DO NOTHING",
        )
        .bind(provider_id)
        .bind(site_id)
        .bind(agent)
        .execute(&mut *conn),
    )
    .await?;
    Ok(agent)
}

/// Makes a token for the provider on this site, revoking the one before. Returns the token,
/// shown once.
pub async fn mint(
    conn: &mut sqlx::PgConnection,
    provider_id: Uuid,
    provider_name: &str,
    site_id: Uuid,
    by: Option<Uuid>,
) -> sqlx::Result<String> {
    ensure_client(&mut *conn, provider_id, provider_name, site_id).await?;
    crate::timing::db(
        sqlx::query(
            "UPDATE scim_token SET revoked_at = now()
              WHERE provider_id = $1 AND site_id = $2 AND revoked_at IS NULL",
        )
        .bind(provider_id)
        .bind(site_id)
        .execute(&mut *conn),
    )
    .await?;
    let token = crate::agents::tokens::generate(TOKEN_PREFIX);
    crate::timing::db(
        sqlx::query(
            "INSERT INTO scim_token (id, provider_id, site_id, token_hash, hint, created_by)
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(Uuid::now_v7())
        .bind(provider_id)
        .bind(site_id)
        .bind(crypto::hash_token(&token))
        .bind(&token[token.len() - 4..])
        .bind(by)
        .execute(&mut *conn),
    )
    .await?;
    Ok(token)
}

// ---- Routes ---------------------------------------------------------------------------------

const SCIM_JSON: &str = CONTENT_TYPE;
const fn body(data: &'static str) -> Option<Body> {
    Some(Body {
        content_type: SCIM_JSON,
        data,
    })
}

const USER: &[(&str, &str)] = &[("id", dev::LOADTEST_USER_ID_STR)];
const GROUP: &[(&str, &str)] = &[("id", dev::LOADTEST_GROUP_ID_STR)];

/// A token-checked SCIM route.
const SCIM_GET: Route = Route {
    auth: Auth::Scim,
    kind: Kind::Json,
    ..Route::GET
};
const SCIM_WRITE: Route = Route {
    method: crate::manifest::Method::Post,
    expect_status: 200,
    ..SCIM_GET
};
/// Discovery, without a token.
const OPEN_GET: Route = Route {
    kind: Kind::Json,
    ..Route::GET
};

pub fn routes(r: Routes) -> Routes {
    use crate::manifest::Method::{Delete, Patch, Put};
    use axum::routing::{delete, patch, post, put};
    r.add(
        Route {
            path: "/scim/v2/ServiceProviderConfig",
            ..OPEN_GET
        },
        get(discovery::service_provider_config),
    )
    .add(
        Route {
            path: "/scim/v2/ResourceTypes",
            ..OPEN_GET
        },
        get(discovery::resource_types),
    )
    .add(
        Route {
            path: "/scim/v2/ResourceTypes/{id}",
            params: &[("id", "User")],
            ..OPEN_GET
        },
        get(discovery::resource_type),
    )
    .add(
        Route {
            path: "/scim/v2/Schemas",
            ..OPEN_GET
        },
        get(discovery::schemas),
    )
    .add(
        Route {
            path: "/scim/v2/Schemas/{id}",
            params: &[("id", filter::CORE_USER)],
            ..OPEN_GET
        },
        get(discovery::schema),
    )
    // Users
    .add(
        Route {
            path: "/scim/v2/Users",
            query: "filter=userName+eq+%22loadtest-scim%40baseline.invalid%22",
            ..SCIM_GET
        },
        get(users::list),
    )
    .add(
        Route {
            path: "/scim/v2/Users",
            // The sample user again: the conflict answer, so the load test adds nobody.
            body: body(
                r#"{"schemas":["urn:ietf:params:scim:schemas:core:2.0:User"],"userName":"loadtest-scim@baseline.invalid","active":true}"#,
            ),
            expect_status: 409,
            ..SCIM_WRITE
        },
        post(users::create),
    )
    .add(
        Route {
            path: "/scim/v2/Users/{id}",
            params: USER,
            ..SCIM_GET
        },
        get(users::get_one),
    )
    .add(
        Route {
            method: Put,
            path: "/scim/v2/Users/{id}",
            params: USER,
            body: body(
                r#"{"schemas":["urn:ietf:params:scim:schemas:core:2.0:User"],"userName":"loadtest-scim@baseline.invalid","name":{"givenName":"Load","familyName":"Test"},"active":true}"#,
            ),
            ..SCIM_WRITE
        },
        put(users::replace),
    )
    .add(
        Route {
            method: Patch,
            path: "/scim/v2/Users/{id}",
            params: USER,
            body: body(
                r#"{"schemas":["urn:ietf:params:scim:api:messages:2.0:PatchOp"],"Operations":[{"op":"Replace","path":"displayName","value":"Load Test"}]}"#,
            ),
            ..SCIM_WRITE
        },
        patch(users::patch),
    )
    .add(
        Route {
            method: Delete,
            path: "/scim/v2/Users/{id}",
            params: USER,
            expect_status: 204,
            load_test: false, // turns off the sample user the other samples use
            ..SCIM_WRITE
        },
        delete(users::remove),
    )
    // Groups
    .add(
        Route {
            path: "/scim/v2/Groups",
            query: "filter=displayName+eq+%22Load+test+group%22&excludedAttributes=members",
            ..SCIM_GET
        },
        get(groups::list),
    )
    .add(
        Route {
            path: "/scim/v2/Groups",
            body: body(
                r#"{"schemas":["urn:ietf:params:scim:schemas:core:2.0:Group"],"displayName":"Load test group"}"#,
            ),
            expect_status: 409,
            ..SCIM_WRITE
        },
        post(groups::create),
    )
    .add(
        Route {
            path: "/scim/v2/Groups/{id}",
            params: GROUP,
            ..SCIM_GET
        },
        get(groups::get_one),
    )
    .add(
        Route {
            method: Put,
            path: "/scim/v2/Groups/{id}",
            params: GROUP,
            body: body(
                r#"{"schemas":["urn:ietf:params:scim:schemas:core:2.0:Group"],"displayName":"Load test group","members":[{"value":"01938a00-0000-7000-8000-00000000a921"}]}"#,
            ),
            ..SCIM_WRITE
        },
        put(groups::replace),
    )
    .add(
        Route {
            method: Patch,
            path: "/scim/v2/Groups/{id}",
            params: GROUP,
            body: body(
                r#"{"schemas":["urn:ietf:params:scim:api:messages:2.0:PatchOp"],"Operations":[{"op":"Add","path":"members","value":[{"value":"01938a00-0000-7000-8000-00000000a921"}]}]}"#,
            ),
            expect_status: 204,
            ..SCIM_WRITE
        },
        patch(groups::patch),
    )
    .add(
        Route {
            method: Delete,
            path: "/scim/v2/Groups/{id}",
            params: GROUP,
            expect_status: 204,
            load_test: false, // removes the sample group the other samples use
            ..SCIM_WRITE
        },
        delete(groups::remove),
    )
}

/// A list's query (RFC 7644 §3.4.2). Numbers arrive as text so a bad one answers in SCIM.
#[derive(serde::Deserialize, Default, Debug)]
pub struct ListQuery {
    #[serde(default)]
    pub filter: Option<String>,
    #[serde(default, rename = "startIndex")]
    pub start_index: Option<String>,
    #[serde(default)]
    pub count: Option<String>,
    #[serde(default, rename = "excludedAttributes")]
    pub excluded_attributes: Option<String>,
    #[serde(default)]
    pub attributes: Option<String>,
}

impl ListQuery {
    pub fn paging(&self) -> Result<(i64, i64), ScimError> {
        let num = |s: &Option<String>, what: &str| -> Result<Option<i64>, ScimError> {
            match s.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
                None => Ok(None),
                Some(t) => t.parse::<i64>().map(Some).map_err(|_| {
                    ScimError::bad("invalidValue", format!("{what} is a whole number."))
                }),
            }
        };
        Ok(paging(
            num(&self.start_index, "startIndex")?,
            num(&self.count, "count")?,
        ))
    }

    pub fn filter(&self) -> Result<Option<filter::Eq>, ScimError> {
        match self
            .filter
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            None => Ok(None),
            Some(f) => filter::parse_filter(f).map(Some),
        }
    }

    /// Whether the answer leaves out `attr` (`excludedAttributes=members`, or `attributes`
    /// that don't name it).
    pub fn leaves_out(&self, attr: &str) -> bool {
        let names = |s: &Option<String>| -> Vec<String> {
            s.as_deref()
                .unwrap_or("")
                .split(',')
                .map(|a| {
                    a.trim()
                        .rsplit(':')
                        .next()
                        .unwrap_or("")
                        .to_ascii_lowercase()
                })
                .filter(|a| !a.is_empty())
                .collect()
        };
        let attr = attr.to_ascii_lowercase();
        let excluded = names(&self.excluded_attributes);
        let only = names(&self.attributes);
        excluded.contains(&attr) || (!only.is_empty() && !only.contains(&attr))
    }
}

/// A resource id from the path; anything but a UUID is simply not here.
pub fn parse_id(s: &str, what: &str) -> Result<Uuid, ScimError> {
    s.parse::<Uuid>().map_err(|_| ScimError::not_found(what))
}
