//! Server-side sessions and the short-lived challenge store.
use super::{ApiError, ApiResult, AuthConfig, crypto};
use crate::AppState;
use axum::{
    Json,
    extract::{ConnectInfo, FromRef, FromRequestParts},
    http::{HeaderMap, HeaderValue, header, request::Parts},
    response::{IntoResponse, Response},
};
use chrono::Duration;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::json;
use std::net::SocketAddr;
use uuid::Uuid;

pub fn cookie_name(cfg: &AuthConfig) -> &'static str {
    // `__Host-` makes the browser insist on Secure, Path=/ and no Domain.
    if cfg.cookie_secure {
        "__Host-baseline_session"
    } else {
        "baseline_session"
    }
}

pub fn read_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'))
        .filter_map(|kv| kv.trim().split_once('='))
        .find(|(k, _)| *k == name)
        .map(|(_, v)| v.to_string())
}

/// The session token from the cookie, or from `Authorization: Bearer` for API clients.
pub fn token_from_headers(headers: &HeaderMap, cfg: &AuthConfig) -> Option<String> {
    read_cookie(headers, cookie_name(cfg)).or_else(|| {
        headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "))
            .map(|s| s.trim().to_string())
    })
}

pub fn cookie(cfg: &AuthConfig, name: &str, value: &str, max_age: i64) -> HeaderValue {
    let secure = if cfg.cookie_secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{name}={value}; Path=/; HttpOnly; SameSite=Lax; Max-Age={max_age}{secure}"
    ))
    .expect("cookie is ASCII")
}

pub fn session_cookie(cfg: &AuthConfig, token: &str) -> HeaderValue {
    cookie(cfg, cookie_name(cfg), token, cfg.session_max.num_seconds())
}

pub fn clear_session_cookie(cfg: &AuthConfig) -> HeaderValue {
    cookie(cfg, cookie_name(cfg), "", 0)
}

/// Who is calling: browser and address, for the session list and rate limits.
#[derive(Clone, Debug, Default)]
pub struct ClientInfo {
    pub user_agent: String,
    pub ip: Option<String>,
}

impl<S> FromRequestParts<S> for ClientInfo
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = std::convert::Infallible;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let app = AppState::from_ref(state);
        let user_agent = parts
            .headers
            .get(header::USER_AGENT)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .chars()
            .take(512)
            .collect();
        let forwarded = app
            .auth
            .config
            .trust_proxy
            .then(|| {
                parts
                    .headers
                    .get("x-forwarded-for")
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.split(',').next())
                    .map(|s| s.trim().to_string())
            })
            .flatten();
        let ip = forwarded.or_else(|| {
            parts
                .extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|c| c.0.ip().to_string())
        });
        Ok(Self { user_agent, ip })
    }
}

/// Start a session. Returns the raw token for the cookie.
pub async fn create(
    state: &AppState,
    principal_id: Uuid,
    method: &str,
    provider_id: Option<Uuid>,
    client: &ClientInfo,
) -> ApiResult<String> {
    let token = crypto::random_token();
    let expires = chrono::Utc::now() + state.auth.config.session_max;
    let mut tx = crate::timing::db(state.db.begin()).await?;
    crate::timing::db(sqlx::query!(
        "INSERT INTO auth_session (id, principal_id, token_hash, method, provider_id, user_agent, ip, expires_at)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        Uuid::now_v7(),
        principal_id,
        crypto::hash_token(&token),
        method,
        provider_id,
        client.user_agent,
        client.ip,
        expires
    )
    .execute(&mut *tx))
    .await?;
    crate::timing::db(
        sqlx::query!(
            "UPDATE person SET last_sign_in_at = now(), last_sign_in_method = $2 WHERE id = $1",
            principal_id,
            method
        )
        .execute(&mut *tx),
    )
    .await?;
    super::audit::record(
        &mut *tx,
        principal_id,
        "auth.sign_in",
        "person",
        principal_id,
        Some(json!({"method": method, "provider_id": provider_id, "ip": client.ip})),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    Ok(token)
}

/// Start a session and answer `{"status": "signed_in"}` with the cookie set.
pub async fn signed_in(
    state: &AppState,
    principal_id: Uuid,
    method: &str,
    provider_id: Option<Uuid>,
    client: &ClientInfo,
) -> ApiResult<Response> {
    let token = create(state, principal_id, method, provider_id, client).await?;
    let mut res =
        Json(json!({ "status": "signed_in", "principal_id": principal_id })).into_response();
    res.headers_mut().append(
        header::SET_COOKIE,
        session_cookie(&state.auth.config, &token),
    );
    Ok(res)
}

pub async fn revoke_all(state: &AppState, principal_id: Uuid) -> ApiResult<u64> {
    Ok(crate::timing::db(
        sqlx::query!(
            "DELETE FROM auth_session WHERE principal_id = $1",
            principal_id
        )
        .execute(&state.db),
    )
    .await?
    .rows_affected())
}

#[derive(Serialize)]
pub struct SessionView {
    pub id: Uuid,
    pub method: String,
    pub provider_name: Option<String>,
    pub user_agent: String,
    pub ip: Option<String>,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub last_seen_at: chrono::DateTime<chrono::Utc>,
    pub expires_at: chrono::DateTime<chrono::Utc>,
    pub current: bool,
}

pub async fn list(
    state: &AppState,
    principal_id: Uuid,
    current: Option<Uuid>,
) -> ApiResult<Vec<SessionView>> {
    let idle = state.auth.config.session_idle.num_seconds() as f64;
    let rows = crate::timing::db(
        sqlx::query!(
            r#"SELECT s.id, s.method, p.name AS "provider_name?", s.user_agent, s.ip,
                  s.created_at, s.last_seen_at, s.expires_at
           FROM auth_session s LEFT JOIN oidc_provider p ON p.id = s.provider_id
           WHERE s.principal_id = $1 AND s.expires_at > now()
             AND s.last_seen_at > now() - make_interval(secs => $2)
           ORDER BY s.last_seen_at DESC"#,
            principal_id,
            idle
        )
        .fetch_all(&state.db),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| SessionView {
            current: Some(r.id) == current,
            id: r.id,
            method: r.method,
            provider_name: r.provider_name,
            user_agent: r.user_agent,
            ip: r.ip,
            created_at: r.created_at,
            last_seen_at: r.last_seen_at,
            expires_at: r.expires_at,
        })
        .collect())
}

// ---- Challenges: single-use ceremony state -------------------------------

pub mod challenge {
    use super::*;

    pub const PASSKEY_REGISTER: &str = "passkey_register";
    pub const PASSKEY_LOGIN: &str = "passkey_login";
    pub const OIDC: &str = "oidc";
    /// Password accepted; waiting for a TOTP or recovery code.
    pub const SECOND_STEP: &str = "second_step";
    /// Password accepted; the person has no second step yet and must set one up.
    pub const SECOND_STEP_SETUP: &str = "second_step_setup";
    pub const TOTP_SETUP: &str = "totp_setup";

    /// Store state under a fresh random token and return the token.
    pub async fn put<T: Serialize>(
        state: &AppState,
        kind: &str,
        principal_id: Option<Uuid>,
        data: &T,
        ttl: Duration,
    ) -> ApiResult<String> {
        let token = crypto::random_token();
        put_with_token(state, &token, kind, principal_id, data, ttl).await?;
        Ok(token)
    }

    pub async fn put_with_token<T: Serialize>(
        state: &AppState,
        token: &str,
        kind: &str,
        principal_id: Option<Uuid>,
        data: &T,
        ttl: Duration,
    ) -> ApiResult<()> {
        let data = serde_json::to_value(data).map_err(ApiError::internal)?;
        // Housekeeping rides along: drop anything expired.
        crate::timing::db(
            sqlx::query!("DELETE FROM auth_challenge WHERE expires_at < now()").execute(&state.db),
        )
        .await?;
        crate::timing::db(
            sqlx::query!(
                "INSERT INTO auth_challenge (token_hash, kind, principal_id, data, expires_at)
             VALUES ($1, $2, $3, $4, $5)",
                crypto::hash_token(token),
                kind,
                principal_id,
                data,
                chrono::Utc::now() + ttl
            )
            .execute(&state.db),
        )
        .await?;
        Ok(())
    }

    pub struct Taken<T> {
        pub principal_id: Option<Uuid>,
        pub data: T,
    }

    fn expired() -> ApiError {
        ApiError::bad_request(
            "challenge_expired",
            "This step has expired or was already used. Start again.",
        )
    }

    /// Remove and return the challenge. Single use.
    pub async fn take<T: DeserializeOwned>(
        state: &AppState,
        token: &str,
        kinds: &[&str],
    ) -> ApiResult<(String, Taken<T>)> {
        let kinds: Vec<String> = kinds.iter().map(|s| s.to_string()).collect();
        let row = crate::timing::db(sqlx::query!(
            "DELETE FROM auth_challenge WHERE token_hash = $1 AND kind = ANY($2) RETURNING kind, principal_id, data, expires_at",
            crypto::hash_token(token),
            &kinds
        )
        .fetch_optional(&state.db))
        .await?
        .ok_or_else(expired)?;
        if row.expires_at < chrono::Utc::now() {
            return Err(expired());
        }
        let data = serde_json::from_value(row.data).map_err(ApiError::internal)?;
        Ok((
            row.kind,
            Taken {
                principal_id: row.principal_id,
                data,
            },
        ))
    }

    /// Read without removing (for steps that allow a retry, like a mistyped code).
    pub async fn peek<T: DeserializeOwned>(
        state: &AppState,
        token: &str,
        kinds: &[&str],
    ) -> ApiResult<(String, Taken<T>)> {
        let kinds: Vec<String> = kinds.iter().map(|s| s.to_string()).collect();
        let row = crate::timing::db(
            sqlx::query!(
                "SELECT kind, principal_id, data FROM auth_challenge
             WHERE token_hash = $1 AND kind = ANY($2) AND expires_at > now()",
                crypto::hash_token(token),
                &kinds
            )
            .fetch_optional(&state.db),
        )
        .await?
        .ok_or_else(expired)?;
        let data = serde_json::from_value(row.data).map_err(ApiError::internal)?;
        Ok((
            row.kind,
            Taken {
                principal_id: row.principal_id,
                data,
            },
        ))
    }

    pub async fn delete(state: &AppState, token: &str) -> ApiResult<()> {
        crate::timing::db(
            sqlx::query!(
                "DELETE FROM auth_challenge WHERE token_hash = $1",
                crypto::hash_token(token)
            )
            .execute(&state.db),
        )
        .await?;
        Ok(())
    }
}
