//! Agent bearer tokens.
//!
//! A token is `bl_agt_` plus 32 base62 characters (about 190 random bits). Only its SHA-256 is
//! stored, with the last four characters as a hint ("Ends in …Fe6J"). Tokens expire, can be
//! revoked one at a time or all at once, and record when they were last used (written at most
//! once a minute). OAuth access tokens (`mcp::oauth`) are the same kind of token, issued to an
//! MCP client.
use super::{AgentCtx, Policy};
use crate::auth::{ApiError, ApiResult, CurrentPrincipal, PrincipalKind, crypto};
use axum::{
    Json,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use rand::Rng;
use serde_json::json;
use sqlx::PgPool;
use uuid::Uuid;

pub const PREFIX: &str = "bl_agt_";
/// OAuth refresh tokens. Never accepted as a bearer token.
pub const REFRESH_PREFIX: &str = "bl_agr_";

const BASE62: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// `prefix` plus 32 random base62 characters.
pub fn generate(prefix: &str) -> String {
    let mut rng = rand::rng();
    let mut s = String::with_capacity(prefix.len() + 32);
    s.push_str(prefix);
    for _ in 0..32 {
        s.push(BASE62[rng.random_range(0..BASE62.len())] as char);
    }
    s
}

/// The agent token in `Authorization: Bearer`, if there is one.
pub fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
        .map(str::trim)
        .filter(|t| t.starts_with(PREFIX))
}

/// Stores a new token for `agent_id`; returns its id, the token (shown once) and its expiry.
/// A token is for one site, its claim (`agent_token.site_id`): the request's site, else the
/// agent's. Used on another site's address it is refused like an unknown token.
#[allow(clippy::too_many_arguments)]
pub async fn mint<'e, E: sqlx::PgExecutor<'e>>(
    db: E,
    agent_id: Uuid,
    created_by: Option<Uuid>,
    ttl: chrono::Duration,
    kind: &str,
    oauth_client_id: Option<&str>,
    oauth_grant_id: Option<Uuid>,
) -> ApiResult<(Uuid, String, DateTime<Utc>)> {
    let token = generate(PREFIX);
    let id = Uuid::now_v7();
    let expires = Utc::now() + ttl;
    crate::timing::db(
        sqlx::query(
            // The token's site claim: the request's site, else the agent's own.
            "INSERT INTO agent_token (id, agent_id, token_hash, hint, kind, oauth_client_id,
                                      oauth_grant_id, created_by, expires_at, site_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9,
                     COALESCE($10::uuid, (SELECT site_id FROM agent WHERE id = $2), site_only()))",
        )
        .bind(id)
        .bind(agent_id)
        .bind(crypto::hash_token(&token))
        .bind(&token[token.len() - 4..])
        .bind(kind)
        .bind(oauth_client_id)
        .bind(oauth_grant_id)
        .bind(created_by)
        .bind(expires)
        .bind(crate::sites::current())
        .execute(db),
    )
    .await?;
    Ok((id, token, expires))
}

/// Why a bearer token was not accepted. Each answers 401 (403 for a paused agent) with a
/// `WWW-Authenticate` header that points MCP clients at the OAuth metadata.
#[derive(Debug, PartialEq, Eq)]
pub enum Rejected {
    Missing,
    Unknown,
    Expired(DateTime<Utc>),
    Revoked,
    Paused(String),
}

impl Rejected {
    pub fn response(&self, base: &str) -> Response {
        let (status, code, message) = match self {
            Rejected::Missing => (
                StatusCode::UNAUTHORIZED,
                "not_signed_in",
                "Send an agent token: Authorization: Bearer bl_agt_…".to_string(),
            ),
            Rejected::Unknown => (
                StatusCode::UNAUTHORIZED,
                "invalid_token",
                "That agent token is not valid.".to_string(),
            ),
            Rejected::Expired(at) => (
                StatusCode::UNAUTHORIZED,
                "token_expired",
                format!(
                    "This agent token expired on {}. Renew it on the agent's page.",
                    at.format("%Y-%m-%d")
                ),
            ),
            Rejected::Revoked => (
                StatusCode::UNAUTHORIZED,
                "token_revoked",
                "This agent token was revoked.".to_string(),
            ),
            Rejected::Paused(name) => (
                StatusCode::FORBIDDEN,
                "agent_paused",
                format!("{name} is paused. A person can resume it on the agent's page."),
            ),
        };
        let mut challenge =
            format!(r#"Bearer resource_metadata="{base}/.well-known/oauth-protected-resource""#);
        if *self != Rejected::Missing {
            challenge.push_str(&format!(
                r#", error="invalid_token", error_description="{}""#,
                message.replace('"', "'")
            ));
        }
        let mut res = (
            status,
            Json(json!({"error": {"code": code, "message": message}})),
        )
            .into_response();
        if let Ok(v) = HeaderValue::from_str(&challenge) {
            res.headers_mut().insert(header::WWW_AUTHENTICATE, v);
        }
        res
    }
}

#[derive(sqlx::FromRow)]
struct AgentRow {
    id: Uuid,
    name: String,
    status: String,
    policy: String,
    content_types: Vec<String>,
    departments: Vec<String>,
    actions_per_hour: i32,
    permissions: Vec<String>,
    roles: Vec<String>,
}

/// The agent's columns and its roles on its own site. A system agent (no site: the importer,
/// the load-test agent) holds the roles it has on the request's site. `$2` is the request's site.
const AGENT_COLUMNS: &str = "a.id, a.name, a.status, a.policy, a.content_types, a.departments,
    a.actions_per_hour,
    COALESCE((SELECT array_agg(DISTINCT perm) FROM principal_role pr
              JOIN role r ON r.id = pr.role_id CROSS JOIN LATERAL unnest(r.permissions) AS perm
              WHERE pr.principal_id = a.id
                AND pr.site_id IS NOT DISTINCT FROM COALESCE(a.site_id, $2::uuid, site_only())), '{}') AS permissions,
    COALESCE((SELECT array_agg(r.name ORDER BY r.name) FROM principal_role pr
              JOIN role r ON r.id = pr.role_id
              WHERE pr.principal_id = a.id
                AND pr.site_id IS NOT DISTINCT FROM COALESCE(a.site_id, $2::uuid, site_only())), '{}') AS roles";

/// Agents that may act on the request's site (`$2`): its own, and the install's system agents.
/// Another site's agent is not there at all: its token is refused like an unknown one.
const ON_THIS_SITE: &str = "(a.site_id IS NULL OR a.site_id = COALESCE($2::uuid, site_only()))";

fn build(r: AgentRow, token_id: Option<Uuid>) -> (CurrentPrincipal, AgentCtx) {
    let p = CurrentPrincipal {
        id: r.id,
        kind: PrincipalKind::Agent,
        name: r.name.clone(),
        email: None,
        session_id: token_id.unwrap_or(Uuid::nil()),
        permissions: r.permissions,
    };
    let a = AgentCtx {
        id: r.id,
        name: r.name,
        policy: Policy::parse(&r.policy).unwrap_or(Policy::Suggest),
        token_id,
        content_types: r.content_types,
        departments: r.departments,
        actions_per_hour: r.actions_per_hour,
        roles: r.roles,
    };
    (p, a)
}

#[derive(sqlx::FromRow)]
struct TokenRow {
    token_id: Uuid,
    expires_at: DateTime<Utc>,
    revoked: bool,
    stale: bool,
    #[sqlx(flatten)]
    agent: AgentRow,
}

/// The agent behind a bearer token: one query, plus a `last_used_at` write at most once a
/// minute.
pub async fn resolve(db: &PgPool, token: &str) -> Result<(CurrentPrincipal, AgentCtx), Rejected> {
    let sql = format!(
        "SELECT t.id AS token_id, t.expires_at, (t.revoked_at IS NOT NULL) AS revoked,
                (t.last_used_at IS NULL OR t.last_used_at < now() - interval '60 seconds') AS stale,
                {AGENT_COLUMNS}
           FROM agent_token t JOIN agent a ON a.id = t.agent_id
          WHERE t.token_hash = $1 AND {ON_THIS_SITE}
            AND t.site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())"
    );
    let row = crate::timing::db(
        sqlx::query_as::<_, TokenRow>(&sql)
            .bind(crypto::hash_token(token))
            .bind(crate::sites::current())
            .fetch_optional(db),
    )
    .await
    .map_err(|e| {
        tracing::error!(error = %e, "agent token lookup failed");
        Rejected::Unknown
    })?
    .ok_or(Rejected::Unknown)?;
    if row.revoked {
        return Err(Rejected::Revoked);
    }
    if row.expires_at <= Utc::now() {
        return Err(Rejected::Expired(row.expires_at));
    }
    if row.agent.status != "active" {
        return Err(Rejected::Paused(row.agent.name));
    }
    if row.stale {
        // By one request: the others that found it stale skip it rather than queue on the lock.
        let _ = crate::timing::db(
            sqlx::query(
                "UPDATE agent_token SET last_used_at = now()
                  WHERE id = (SELECT id FROM agent_token WHERE id = $1
                                 AND (last_used_at IS NULL OR last_used_at < now() - interval '60 seconds')
                                 FOR UPDATE SKIP LOCKED)",
            )
            .bind(row.token_id)
            .execute(db),
        )
        .await;
    }
    Ok(build(row.agent, Some(row.token_id)))
}

/// An agent of this site (or a system agent) by id, with its current roles; for replaying an
/// approved request.
pub async fn load_agent(
    db: &PgPool,
    id: Uuid,
) -> ApiResult<Option<(CurrentPrincipal, AgentCtx, bool)>> {
    #[derive(sqlx::FromRow)]
    struct Row {
        #[sqlx(flatten)]
        agent: AgentRow,
    }
    let sql = format!("SELECT {AGENT_COLUMNS} FROM agent a WHERE a.id = $1 AND {ON_THIS_SITE}");
    let row = crate::timing::db(
        sqlx::query_as::<_, Row>(&sql)
            .bind(id)
            .bind(crate::sites::current())
            .fetch_optional(db),
    )
    .await?;
    Ok(row.map(|r| {
        let active = r.agent.status == "active";
        let (p, a) = build(r.agent, None);
        (p, a, active)
    }))
}

/// Revokes every live token and refresh token the agent has. Returns how many.
pub async fn revoke_all(
    conn: &mut sqlx::PgConnection,
    agent_id: Uuid,
    by: Option<Uuid>,
) -> ApiResult<u64> {
    let n = crate::timing::db(
        sqlx::query(
            "UPDATE agent_token SET revoked_at = now(), revoked_by = $2
              WHERE agent_id = $1 AND revoked_at IS NULL AND expires_at > now()",
        )
        .bind(agent_id)
        .bind(by)
        .execute(&mut *conn),
    )
    .await?
    .rows_affected();
    crate::timing::db(
        sqlx::query(
            "UPDATE oauth_refresh SET revoked_at = now() WHERE agent_id = $1 AND revoked_at IS NULL",
        )
        .bind(agent_id)
        .execute(&mut *conn),
    )
    .await?;
    Ok(n)
}

/// For handlers that must refuse agents.
pub fn people_only() -> ApiError {
    ApiError::forbidden(
        "people_only",
        "Only a person can do this. Agents ask, and a person decides.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_look_right() {
        let t = generate(PREFIX);
        assert!(t.starts_with("bl_agt_"));
        assert_eq!(t.len(), 7 + 32);
        assert!(t[7..].bytes().all(|c| c.is_ascii_alphanumeric()));
        assert_ne!(generate(PREFIX), t);
        let mut h = HeaderMap::new();
        h.insert(
            header::AUTHORIZATION,
            format!("Bearer {t}").parse().unwrap(),
        );
        assert_eq!(bearer(&h), Some(t.as_str()));
        h.insert(
            header::AUTHORIZATION,
            "Bearer session-token".parse().unwrap(),
        );
        assert_eq!(bearer(&h), None);
    }
}
