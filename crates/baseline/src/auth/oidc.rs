//! OpenID Connect single sign-on (G01, T12, P12).
//!
//! Authorization code flow with PKCE, `state` (also pinned to the browser by
//! a cookie, against login CSRF) and `nonce`. ID tokens are checked by the
//! `openidconnect` crate: signature against the provider's JWKS, issuer,
//! audience, expiry and nonce. Provider metadata and keys are cached for 15
//! minutes; when a token is signed with a key we do not have, the metadata is
//! fetched again once, so key rotation needs no restart.
use super::{
    ApiError, ApiJson, ApiResult, CurrentPrincipal, mapping, permissions,
    session::{self, ClientInfo, challenge},
};
use crate::AppState;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use openidconnect::{
    AuthorizationCode, ClientId, ClientSecret, CsrfToken, IssuerUrl, Nonce, PkceCodeChallenge,
    PkceCodeVerifier, RedirectUrl, Scope, TokenResponse,
    core::{CoreAuthenticationFlow, CoreClient, CoreProviderMetadata},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    sync::RwLock,
    time::{Duration, Instant},
};
use uuid::Uuid;

const METADATA_TTL: Duration = Duration::from_secs(15 * 60);

// ---- Providers -------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct ProviderRow {
    pub id: Uuid,
    pub name: String,
    pub issuer_url: String,
    pub client_id: String,
    pub client_secret_enc: Option<Vec<u8>>,
    pub redirect_url: String,
    pub enabled: bool,
    pub jit_create: bool,
    pub scopes: Vec<String>,
}

pub async fn load_provider(db: &sqlx::PgPool, id: Uuid) -> ApiResult<ProviderRow> {
    crate::timing::db(sqlx::query_as!(
        ProviderRow,
        "SELECT id, name, issuer_url, client_id, client_secret_enc, redirect_url, enabled, jit_create, scopes
         FROM oidc_provider WHERE id = $1",
        id
    )
    .fetch_optional(db))
    .await?
    .ok_or_else(|| ApiError::not_found("That sign-in provider"))
}

#[derive(Serialize)]
pub struct ProviderView {
    pub id: Uuid,
    pub name: String,
    pub vendor: String,
    pub issuer_url: String,
    pub client_id: String,
    pub client_secret_set: bool,
    pub client_secret_hint: String,
    pub redirect_url: String,
    pub email_domains: Vec<String>,
    pub enabled: bool,
    pub sso_only: bool,
    pub jit_create: bool,
    pub single_logout: bool,
    pub scopes: Vec<String>,
    pub groups_claim: String,
    pub default_role_id: Option<Uuid>,
    pub remove_stale_roles: bool,
    /// `working`, `failing`, `untested` or `off`.
    pub status: &'static str,
    pub last_test_message: String,
    pub last_test_at: Option<chrono::DateTime<chrono::Utc>>,
}

async fn views(db: &sqlx::PgPool, only: Option<Uuid>) -> ApiResult<Vec<ProviderView>> {
    let rows = crate::timing::db(
        sqlx::query!(
            r#"SELECT p.id, p.name, p.vendor, p.issuer_url, p.client_id,
                  (p.client_secret_enc IS NOT NULL) AS "secret_set!", p.client_secret_hint,
                  p.redirect_url, p.enabled, p.sso_only, p.jit_create, p.single_logout, p.scopes,
                  p.groups_claim, p.default_role_id, p.remove_stale_roles,
                  p.last_test_ok, p.last_test_message, p.last_test_at,
                  COALESCE((SELECT array_agg(d.domain ORDER BY d.domain) FROM oidc_domain d
                            WHERE d.provider_id = p.id), '{}') AS "domains!: Vec<String>"
           FROM oidc_provider p
           WHERE $1::uuid IS NULL OR p.id = $1
           ORDER BY p.name"#,
            only
        )
        .fetch_all(db),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|r| ProviderView {
            status: match (r.enabled, r.last_test_ok) {
                (false, _) => "off",
                (true, Some(true)) => "working",
                (true, Some(false)) => "failing",
                (true, None) => "untested",
            },
            id: r.id,
            name: r.name,
            vendor: r.vendor,
            issuer_url: r.issuer_url,
            client_id: r.client_id,
            client_secret_set: r.secret_set,
            client_secret_hint: r.client_secret_hint,
            redirect_url: r.redirect_url,
            email_domains: r.domains,
            enabled: r.enabled,
            sso_only: r.sso_only,
            jit_create: r.jit_create,
            single_logout: r.single_logout,
            scopes: r.scopes,
            groups_claim: r.groups_claim,
            default_role_id: r.default_role_id,
            remove_stale_roles: r.remove_stale_roles,
            last_test_message: r.last_test_message,
            last_test_at: r.last_test_at,
        })
        .collect())
}

#[derive(Deserialize, Default)]
pub struct ProviderInput {
    pub name: Option<String>,
    pub vendor: Option<String>,
    pub issuer_url: Option<String>,
    pub client_id: Option<String>,
    /// Write-only. Empty string removes it.
    pub client_secret: Option<String>,
    pub redirect_url: Option<String>,
    pub email_domains: Option<Vec<String>>,
    pub enabled: Option<bool>,
    pub sso_only: Option<bool>,
    pub jit_create: Option<bool>,
    pub single_logout: Option<bool>,
    pub scopes: Option<Vec<String>>,
    pub groups_claim: Option<String>,
}

fn check_url(field: &str, s: &str) -> ApiResult<String> {
    let s = s.trim();
    let u = url::Url::parse(s).map_err(|_| {
        ApiError::bad_request("invalid_url", format!("The {field} is not a web address."))
    })?;
    let loopback = matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if u.scheme() != "https" && !(u.scheme() == "http" && loopback) {
        return Err(ApiError::bad_request(
            "invalid_url",
            format!("The {field} must start with https://."),
        ));
    }
    if crate::net::Guard::inside().check(&u).is_err() {
        return Err(ApiError::bad_request(
            "invalid_url",
            format!("The {field} is not an address Baseline will fetch."),
        ));
    }
    Ok(s.trim_end_matches('/').to_string())
}

pub fn normalize_domain(d: &str) -> ApiResult<String> {
    let d = d.trim().trim_start_matches('@').to_lowercase();
    if d.is_empty()
        || !d.contains('.')
        || d.starts_with('.')
        || d.ends_with('.')
        || !d
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
    {
        return Err(ApiError::bad_request(
            "invalid_domain",
            format!("\"{d}\" is not an email domain, like portalder.gov."),
        ));
    }
    Ok(d)
}

fn secret_hint(s: &str) -> String {
    let n = s.chars().count();
    s.chars().skip(n.saturating_sub(4)).collect()
}

async fn set_domains(
    tx: &mut sqlx::PgConnection,
    provider_id: Uuid,
    domains: &[String],
) -> ApiResult<()> {
    let mut clean: Vec<String> = domains
        .iter()
        .map(|d| normalize_domain(d))
        .collect::<ApiResult<_>>()?;
    clean.sort();
    clean.dedup();
    crate::timing::db(
        sqlx::query!(
            "DELETE FROM oidc_domain WHERE provider_id = $1",
            provider_id
        )
        .execute(&mut *tx),
    )
    .await?;
    for d in &clean {
        let taken = crate::timing::db(sqlx::query_scalar!(
            "SELECT p.name FROM oidc_domain d JOIN oidc_provider p ON p.id = d.provider_id WHERE d.domain = $1",
            d
        )
        .fetch_optional(&mut *tx))
        .await?;
        if let Some(other) = taken {
            return Err(ApiError::conflict(
                "domain_claimed",
                format!("{d} already signs in with {other}. A domain can use only one provider."),
            ));
        }
        crate::timing::db(
            sqlx::query!(
                "INSERT INTO oidc_domain (domain, provider_id) VALUES ($1, $2)",
                d,
                provider_id
            )
            .execute(&mut *tx),
        )
        .await?;
    }
    Ok(())
}

fn clean_scopes(scopes: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = vec!["openid".into()];
    for s in scopes {
        let s = s.trim().to_string();
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

pub async fn list_providers(
    State(state): State<AppState>,
    me: CurrentPrincipal,
) -> ApiResult<Json<Value>> {
    me.require(permissions::SETTINGS_CHANGE)?;
    Ok(Json(json!({ "providers": views(&state.db, None).await? })))
}

pub async fn get_provider(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<ProviderView>> {
    me.require(permissions::SETTINGS_CHANGE)?;
    views(&state.db, Some(id))
        .await?
        .pop()
        .map(Json)
        .ok_or_else(|| ApiError::not_found("That sign-in provider"))
}

/// Sign-in providers are the install's: with several sites, install administrators change them.
async fn shared(state: &AppState, me: &CurrentPrincipal) -> ApiResult<()> {
    if crate::sites::may_change_shared(&state.db, me.id).await? {
        Ok(())
    } else {
        Err(crate::sites::shared_forbidden())
    }
}

pub async fn create_provider(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    ApiJson(input): ApiJson<ProviderInput>,
) -> ApiResult<(StatusCode, Json<ProviderView>)> {
    me.require(permissions::SETTINGS_CHANGE)?;
    shared(&state, &me).await?;
    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("name_required", "Give the provider a name."))?;
    let issuer = check_url(
        "issuer address",
        input.issuer_url.as_deref().unwrap_or_default(),
    )?;
    let client_id = input
        .client_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("client_id_required", "Enter the client ID."))?;
    let redirect = match input.redirect_url.as_deref() {
        Some(r) if !r.trim().is_empty() => check_url("redirect address", r)?,
        _ => format!("{}/sso/callback", state.auth.config.base()),
    };
    let (secret_enc, hint) = match input.client_secret.as_deref().map(str::trim) {
        Some(s) if !s.is_empty() => (
            Some(state.auth.secrets()?.encrypt(s.as_bytes())),
            secret_hint(s),
        ),
        _ => (None, String::new()),
    };
    let scopes = clean_scopes(
        input
            .scopes
            .unwrap_or_else(|| vec!["email".into(), "profile".into()]),
    );
    let id = Uuid::now_v7();
    let vendor = input.vendor.unwrap_or_default();
    let mut tx = crate::timing::db(state.db.begin()).await?;
    crate::timing::db(sqlx::query!(
        "INSERT INTO oidc_provider (id, name, vendor, issuer_url, client_id, client_secret_enc, client_secret_hint,
            redirect_url, enabled, sso_only, jit_create, single_logout, scopes, groups_claim)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14)",
        id,
        name,
        vendor.trim(),
        issuer,
        client_id,
        secret_enc,
        hint,
        redirect,
        input.enabled.unwrap_or(true),
        input.sso_only.unwrap_or(false),
        input.jit_create.unwrap_or(false),
        input.single_logout.unwrap_or(false),
        &scopes,
        input.groups_claim.as_deref().map(str::trim).filter(|s| !s.is_empty()).unwrap_or("groups")
    )
    .execute(&mut *tx))
    .await?;
    set_domains(&mut tx, id, input.email_domains.as_deref().unwrap_or(&[])).await?;
    super::audit::record(
        &mut *tx,
        me.id,
        "sso_provider.create",
        "oidc_provider",
        id,
        Some(json!({"name": name, "issuer_url": issuer})),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    let view = views(&state.db, Some(id))
        .await?
        .pop()
        .ok_or_else(|| ApiError::internal("provider vanished"))?;
    Ok((StatusCode::CREATED, Json(view)))
}

pub async fn update_provider(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    ApiJson(input): ApiJson<ProviderInput>,
) -> ApiResult<Json<ProviderView>> {
    me.require(permissions::SETTINGS_CHANGE)?;
    load_provider(&state.db, id).await?;
    shared(&state, &me).await?;
    let issuer = input
        .issuer_url
        .as_deref()
        .map(|u| check_url("issuer address", u))
        .transpose()?;
    let redirect = input
        .redirect_url
        .as_deref()
        .map(|u| check_url("redirect address", u))
        .transpose()?;
    let mut tx = crate::timing::db(state.db.begin()).await?;
    if let Some(secret) = input.client_secret.as_deref().map(str::trim) {
        let (enc, hint) = if secret.is_empty() {
            (None, String::new())
        } else {
            (
                Some(state.auth.secrets()?.encrypt(secret.as_bytes())),
                secret_hint(secret),
            )
        };
        crate::timing::db(sqlx::query!(
            "UPDATE oidc_provider SET client_secret_enc = $2, client_secret_hint = $3 WHERE id = $1",
            id,
            enc,
            hint
        )
        .execute(&mut *tx))
        .await?;
    }
    let scopes = input.scopes.map(clean_scopes);
    crate::timing::db(sqlx::query!(
        "UPDATE oidc_provider SET
            name = COALESCE($2, name), vendor = COALESCE($3, vendor), issuer_url = COALESCE($4, issuer_url),
            client_id = COALESCE($5, client_id), redirect_url = COALESCE($6, redirect_url),
            enabled = COALESCE($7, enabled), sso_only = COALESCE($8, sso_only),
            jit_create = COALESCE($9, jit_create), single_logout = COALESCE($10, single_logout),
            scopes = COALESCE($11, scopes), groups_claim = COALESCE($12, groups_claim),
            last_test_ok = CASE WHEN $4 IS NOT NULL AND $4 <> issuer_url THEN NULL ELSE last_test_ok END,
            updated_at = now()
         WHERE id = $1",
        id,
        input.name.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        input.vendor.as_deref().map(str::trim),
        issuer,
        input.client_id.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        redirect,
        input.enabled,
        input.sso_only,
        input.jit_create,
        input.single_logout,
        scopes.as_deref(),
        input.groups_claim.as_deref().map(str::trim).filter(|s| !s.is_empty())
    )
    .execute(&mut *tx))
    .await?;
    if let Some(domains) = &input.email_domains {
        set_domains(&mut tx, id, domains).await?;
    }
    super::audit::record(
        &mut *tx,
        me.id,
        "sso_provider.update",
        "oidc_provider",
        id,
        None,
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    state.auth.oidc_cache.forget(id);
    views(&state.db, Some(id))
        .await?
        .pop()
        .map(Json)
        .ok_or_else(|| ApiError::not_found("That sign-in provider"))
}

pub async fn delete_provider(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    me.require(permissions::SETTINGS_CHANGE)?;
    shared(&state, &me).await?;
    let n = crate::timing::db(
        sqlx::query!("DELETE FROM oidc_provider WHERE id = $1", id).execute(&state.db),
    )
    .await?
    .rows_affected();
    state.auth.oidc_cache.forget(id);
    if n == 0 {
        return Err(ApiError::not_found("That sign-in provider"));
    }
    super::audit::record(
        &state.db,
        me.id,
        "sso_provider.delete",
        "oidc_provider",
        id,
        None,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- Domain routing --------------------------------------------------------

pub struct DomainProvider {
    pub id: Uuid,
    pub name: String,
    pub vendor: String,
    pub sso_only: bool,
}

pub fn email_domain(email: &str) -> Option<String> {
    email
        .rsplit_once('@')
        .map(|(_, d)| d.trim().to_lowercase())
        .filter(|d| !d.is_empty())
}

/// The enabled provider that claims this email's domain, if any.
pub async fn provider_for_email(
    db: &sqlx::PgPool,
    email: &str,
) -> sqlx::Result<Option<DomainProvider>> {
    let Some(domain) = email_domain(email) else {
        return Ok(None);
    };
    crate::timing::db(
        sqlx::query_as!(
            DomainProvider,
            "SELECT p.id, p.name, p.vendor, p.sso_only FROM oidc_domain d
         JOIN oidc_provider p ON p.id = d.provider_id
         WHERE d.domain = $1 AND p.enabled",
            domain
        )
        .fetch_optional(db),
    )
    .await
}

/// Refuse password and passkey sign-in for an email on an SSO-only domain.
pub async fn refuse_if_sso_only(db: &sqlx::PgPool, email: &str) -> ApiResult<()> {
    if let Some(p) = provider_for_email(db, email).await?
        && p.sso_only
    {
        return Err(ApiError::forbidden(
            "sso_only",
            format!(
                "{} signs in with {} only. Use \"Sign in with {}\".",
                email_domain(email).unwrap_or_default(),
                p.name,
                p.name
            ),
        ));
    }
    Ok(())
}

fn start_url(provider_id: Uuid, login_hint: Option<&str>, return_to: Option<&str>) -> String {
    let mut q = url::form_urlencoded::Serializer::new(String::new());
    if let Some(h) = login_hint {
        q.append_pair("login_hint", h);
    }
    if let Some(r) = return_to {
        q.append_pair("return_to", r);
    }
    let q = q.finish();
    if q.is_empty() {
        format!("/api/v1/auth/oidc/{provider_id}/start")
    } else {
        format!("/api/v1/auth/oidc/{provider_id}/start?{q}")
    }
}

#[derive(Deserialize)]
pub struct StartInput {
    pub email: String,
    pub return_to: Option<String>,
}

/// `POST /api/v1/auth/start {email}`: which way this person signs in.
pub async fn start(
    State(state): State<AppState>,
    ApiJson(input): ApiJson<StartInput>,
) -> ApiResult<Json<Value>> {
    let email = input.email.trim().to_lowercase();
    if !email.contains('@') {
        return Err(ApiError::bad_request(
            "invalid_email",
            "Enter your work email, like name@example.org.",
        ));
    }
    let return_to = input.return_to.as_deref().map(safe_return_to);
    Ok(Json(match provider_for_email(&state.db, &email).await? {
        Some(p) => json!({
            "method": "sso",
            "provider": { "id": p.id, "name": p.name, "vendor": p.vendor },
            "sso_only": p.sso_only,
            "redirect_url": start_url(p.id, Some(&email), return_to.as_deref()),
        }),
        None => json!({ "method": "local", "options": ["passkey", "password"] }),
    }))
}

/// `GET /api/v1/auth/methods`: enabled providers, for "Sign in with …" buttons.
pub async fn methods(State(state): State<AppState>) -> ApiResult<Json<Value>> {
    let rows = crate::timing::db(
        sqlx::query!("SELECT id, name, vendor FROM oidc_provider WHERE enabled ORDER BY name")
            .fetch_all(&state.db),
    )
    .await?;
    let providers: Vec<Value> = rows
        .into_iter()
        .map(|r| json!({ "id": r.id, "name": r.name, "vendor": r.vendor, "start_url": start_url(r.id, None, None) }))
        .collect();
    Ok(Json(
        json!({ "providers": providers, "local": ["passkey", "password"] }),
    ))
}

/// Only same-site paths, so the callback cannot be used as an open redirect.
pub fn safe_return_to(s: &str) -> String {
    // The rule every other `next` goes through. The one that was here let `/<tab>/evil.example`
    // pass, which a browser reads as `//evil.example`: another site.
    crate::admin::gate::safe_next(s).unwrap_or_else(|| "/".to_string())
}

// ---- Metadata cache --------------------------------------------------------

#[derive(Default)]
pub struct MetadataCache(RwLock<HashMap<Uuid, (Instant, String, CoreProviderMetadata)>>);

impl MetadataCache {
    pub fn forget(&self, id: Uuid) {
        if let Ok(mut m) = self.0.write() {
            m.remove(&id);
        }
    }

    fn get(&self, id: Uuid, issuer: &str) -> Option<CoreProviderMetadata> {
        let m = self.0.read().ok()?;
        let (at, iss, md) = m.get(&id)?;
        (iss == issuer && at.elapsed() < METADATA_TTL).then(|| md.clone())
    }

    fn put(&self, id: Uuid, issuer: &str, md: CoreProviderMetadata) {
        if let Ok(mut m) = self.0.write() {
            m.insert(id, (Instant::now(), issuer.to_string(), md));
        }
    }
}

async fn discover(state: &AppState, issuer: &str) -> Result<CoreProviderMetadata, String> {
    let url = IssuerUrl::new(issuer.to_string()).map_err(|e| e.to_string())?;
    let md = CoreProviderMetadata::discover_async(url, &state.auth.http)
        .await
        .map_err(|e| describe_discovery_error(issuer, &e))?;
    // The provider's document names the addresses sign-in will call. Names are checked when
    // they are resolved; an address written as numbers is checked here.
    let guard = crate::net::Guard::inside();
    let endpoints = [
        Some(md.authorization_endpoint().url()),
        md.token_endpoint().map(|u| u.url()),
        md.userinfo_endpoint().map(|u| u.url()),
        Some(md.jwks_uri().url()),
    ];
    if let Some(bad) = endpoints
        .into_iter()
        .flatten()
        .find(|u| guard.check(u).is_err())
    {
        return Err(format!(
            "{issuer} points sign-in at {bad}, which is not an address Baseline will fetch."
        ));
    }
    Ok(md)
}

async fn metadata(
    state: &AppState,
    p: &ProviderRow,
    fresh: bool,
) -> Result<CoreProviderMetadata, String> {
    if !fresh && let Some(md) = state.auth.oidc_cache.get(p.id, &p.issuer_url) {
        return Ok(md);
    }
    let md = discover(state, &p.issuer_url).await?;
    state.auth.oidc_cache.put(p.id, &p.issuer_url, md.clone());
    Ok(md)
}

fn describe_discovery_error<E: std::error::Error + 'static>(
    issuer: &str,
    e: &openidconnect::DiscoveryError<E>,
) -> String {
    use openidconnect::DiscoveryError as D;
    match e {
        D::Request(_) => format!(
            "Baseline could not reach {issuer}. Check the issuer address, and that this server can reach it."
        ),
        D::Response(status, _, _) => format!(
            "{issuer} answered with an error ({status}). Check the issuer address: it is usually the address before /.well-known/openid-configuration."
        ),
        D::Parse(_) => format!(
            "{issuer} answered, but not with OpenID Connect settings. Check that this is the issuer address, not the sign-in page."
        ),
        D::Validation(msg) if msg.contains("issuer") => format!(
            "The provider gives a different issuer address from {issuer}. Copy the issuer exactly as the provider shows it. ({msg})"
        ),
        other => format!("The provider's settings could not be read: {other}."),
    }
}

// ---- Test connection (T12) -------------------------------------------------

#[derive(Serialize)]
pub struct TestResult {
    pub ok: bool,
    pub message: String,
    pub issuer: String,
    pub authorization_endpoint: Option<String>,
    pub token_endpoint: Option<String>,
    pub signing_keys: usize,
}

pub async fn test_issuer(state: &AppState, issuer: &str) -> TestResult {
    let fail = |message: String| TestResult {
        ok: false,
        message,
        issuer: issuer.to_string(),
        authorization_endpoint: None,
        token_endpoint: None,
        signing_keys: 0,
    };
    let md = match discover(state, issuer).await {
        Ok(md) => md,
        Err(msg) => return fail(msg),
    };
    let keys = md.jwks().keys().len();
    let token = md.token_endpoint().map(|t| t.to_string());
    let auth = md.authorization_endpoint().to_string();
    let (ok, message) = if token.is_none() {
        (
            false,
            "The provider has no token address, so Baseline cannot finish a sign-in with it."
                .to_string(),
        )
    } else if keys == 0 {
        (
            false,
            "The provider publishes no signing keys, so Baseline cannot check who signed in."
                .to_string(),
        )
    } else {
        (
            true,
            format!(
                "Connection works. Baseline read the provider's settings and {keys} signing key{}.",
                if keys == 1 { "" } else { "s" }
            ),
        )
    };
    TestResult {
        ok,
        message,
        issuer: issuer.to_string(),
        authorization_endpoint: Some(auth),
        token_endpoint: token,
        signing_keys: keys,
    }
}

/// `POST /api/v1/auth/providers/{id}/test`. Records the result for the status column.
pub async fn test_provider(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<TestResult>> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let p = load_provider(&state.db, id).await?;
    let mut result = test_issuer(&state, &p.issuer_url).await;
    if result.ok && p.client_secret_enc.is_none() {
        result
            .message
            .push_str(" Add the client secret before people sign in.");
    }
    crate::timing::db(sqlx::query!(
        "UPDATE oidc_provider SET last_test_ok = $2, last_test_message = $3, last_test_at = now() WHERE id = $1",
        id,
        result.ok,
        result.message
    )
    .execute(&state.db))
    .await?;
    state.auth.oidc_cache.forget(id);
    Ok(Json(result))
}

#[derive(Deserialize)]
pub struct TestInput {
    pub issuer_url: String,
}

/// `POST /api/v1/auth/providers/test {issuer_url}`: test before saving.
pub async fn test_unsaved(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    ApiJson(input): ApiJson<TestInput>,
) -> ApiResult<Json<TestResult>> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let issuer = check_url("issuer address", &input.issuer_url)?;
    Ok(Json(test_issuer(&state, &issuer).await))
}

// ---- The flow --------------------------------------------------------------

#[derive(Serialize, Deserialize)]
struct FlowState {
    provider_id: Uuid,
    nonce: String,
    pkce_verifier: String,
    return_to: String,
}

fn flow_cookie_name(state: &AppState) -> &'static str {
    if state.auth.config.cookie_secure {
        "__Host-baseline_oidc"
    } else {
        "baseline_oidc"
    }
}

#[derive(Deserialize)]
pub struct FlowStartQuery {
    pub login_hint: Option<String>,
    pub return_to: Option<String>,
}

/// `GET /api/v1/auth/oidc/{id}/start`: redirect the browser to the provider.
/// Problems redirect to `/sign-in?sso_error=<code>`, like the callback.
pub async fn flow_start(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Query(q): Query<FlowStartQuery>,
) -> Response {
    match flow_start_inner(&state, id, q).await {
        Ok(res) => res,
        Err(f) => {
            tracing::info!(code = f.code, detail = %f.detail, "single sign-on not started");
            (
                StatusCode::SEE_OTHER,
                [(header::LOCATION, format!("/sign-in?sso_error={}", f.code))],
            )
                .into_response()
        }
    }
}

async fn flow_start_inner(
    state: &AppState,
    id: Uuid,
    q: FlowStartQuery,
) -> Result<Response, SsoFail> {
    let p = load_provider(&state.db, id)
        .await
        .map_err(|e| fail("provider_missing", e.message))?;
    if !p.enabled {
        return Err(fail("provider_off", ""));
    }
    let md = metadata(state, &p, false)
        .await
        .map_err(|m| fail("provider_unreachable", m))?;
    let redirect =
        RedirectUrl::new(p.redirect_url.clone()).map_err(|e| fail("internal", e.to_string()))?;
    let client = CoreClient::from_provider_metadata(md, ClientId::new(p.client_id.clone()), None)
        .set_redirect_uri(redirect);
    let (pkce_challenge, pkce_verifier) = PkceCodeChallenge::new_random_sha256();
    let mut req = client
        .authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .set_pkce_challenge(pkce_challenge);
    for s in p.scopes.iter().filter(|s| s.as_str() != "openid") {
        req = req.add_scope(Scope::new(s.clone()));
    }
    if let Some(h) = q.login_hint.as_deref().filter(|h| !h.is_empty()) {
        req = req.add_extra_param("login_hint", h.to_string());
    }
    let (url, csrf, nonce) = req.url();
    let flow = FlowState {
        provider_id: p.id,
        nonce: nonce.secret().clone(),
        pkce_verifier: pkce_verifier.secret().clone(),
        return_to: safe_return_to(q.return_to.as_deref().unwrap_or("/")),
    };
    challenge::put_with_token(
        state,
        csrf.secret(),
        challenge::OIDC,
        None,
        &flow,
        chrono::Duration::minutes(10),
    )
    .await
    .map_err(|e| fail("internal", e.message))?;
    let mut res = (StatusCode::SEE_OTHER, [(header::LOCATION, url.to_string())]).into_response();
    res.headers_mut().append(
        header::SET_COOKIE,
        session::cookie(
            &state.auth.config,
            flow_cookie_name(state),
            csrf.secret(),
            600,
        ),
    );
    Ok(res)
}

#[derive(Deserialize)]
pub struct CallbackQuery {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
    pub error_description: Option<String>,
}

/// Why an SSO sign-in failed. `code` goes to the sign-in page as `?sso_error=`.
#[derive(Debug)]
pub struct SsoFail {
    pub code: &'static str,
    pub detail: String,
}

fn fail(code: &'static str, detail: impl Into<String>) -> SsoFail {
    SsoFail {
        code,
        detail: detail.into(),
    }
}

impl From<sqlx::Error> for SsoFail {
    fn from(e: sqlx::Error) -> Self {
        fail("internal", e.to_string())
    }
}

/// `GET /sso/callback` (and `/api/v1/auth/oidc/callback`): the provider sends
/// the browser back here. Success redirects to `return_to` with a session;
/// failure redirects to `/sign-in?sso_error=<code>`.
pub async fn callback(
    State(state): State<AppState>,
    client_info: ClientInfo,
    headers: HeaderMap,
    Query(q): Query<CallbackQuery>,
) -> Response {
    let cookie_name = flow_cookie_name(&state);
    let result = callback_inner(&state, &headers, cookie_name, q).await;
    let (location, session) = match result {
        Ok((person, provider, return_to)) => {
            match session::create(&state, person, "sso", Some(provider), &client_info).await {
                Ok(token) => (return_to, Some(token)),
                Err(_) => ("/sign-in?sso_error=internal".to_string(), None),
            }
        }
        Err(f) => {
            tracing::info!(code = f.code, detail = %f.detail, "single sign-on refused");
            (format!("/sign-in?sso_error={}", f.code), None)
        }
    };
    let mut res = (StatusCode::SEE_OTHER, [(header::LOCATION, location)]).into_response();
    let h = res.headers_mut();
    h.append(
        header::SET_COOKIE,
        session::cookie(&state.auth.config, cookie_name, "", 0),
    );
    if let Some(token) = session {
        h.append(
            header::SET_COOKIE,
            session::session_cookie(&state.auth.config, &token),
        );
    }
    res
}

async fn callback_inner(
    state: &AppState,
    headers: &HeaderMap,
    cookie_name: &str,
    q: CallbackQuery,
) -> Result<(Uuid, Uuid, String), SsoFail> {
    if let Some(e) = q.error {
        return Err(fail(
            "provider_error",
            format!("{e}: {}", q.error_description.unwrap_or_default()),
        ));
    }
    let st = q.state.ok_or_else(|| fail("state_missing", ""))?;
    let code = q.code.ok_or_else(|| fail("code_missing", ""))?;
    let pinned = session::read_cookie(headers, cookie_name).unwrap_or_default();
    if !super::crypto::constant_time_eq(pinned.as_bytes(), st.as_bytes()) {
        return Err(fail(
            "state_mismatch",
            "state does not match this browser's sign-in",
        ));
    }
    let (_, taken) = challenge::take::<FlowState>(state, &st, &[challenge::OIDC])
        .await
        .map_err(|e| fail("state_expired", e.message))?;
    let flow = taken.data;
    let p = load_provider(&state.db, flow.provider_id)
        .await
        .map_err(|e| fail("provider_missing", e.message))?;
    if !p.enabled {
        return Err(fail("provider_off", ""));
    }
    let secret = match &p.client_secret_enc {
        Some(enc) => {
            let sb = state
                .auth
                .secrets()
                .map_err(|e| fail("secret_key_missing", e.message))?;
            let plain = sb
                .decrypt(enc)
                .map_err(|e| fail("secret_unreadable", e.to_string()))?;
            Some(ClientSecret::new(
                String::from_utf8(plain).map_err(|e| fail("secret_unreadable", e.to_string()))?,
            ))
        }
        None => None,
    };
    let redirect =
        RedirectUrl::new(p.redirect_url.clone()).map_err(|e| fail("internal", e.to_string()))?;
    let md = metadata(state, &p, false)
        .await
        .map_err(|m| fail("provider_unreachable", m))?;
    let client =
        CoreClient::from_provider_metadata(md, ClientId::new(p.client_id.clone()), secret.clone())
            .set_redirect_uri(redirect.clone());
    let token = client
        .exchange_code(AuthorizationCode::new(code))
        .map_err(|e| fail("provider_misconfigured", e.to_string()))?
        .set_pkce_verifier(PkceCodeVerifier::new(flow.pkce_verifier))
        .request_async(&state.auth.http)
        .await
        .map_err(|e| fail("token_exchange_failed", format!("{e:?}")))?;
    let id_token = token
        .id_token()
        .ok_or_else(|| fail("no_id_token", "token response had no id_token"))?;
    let nonce = Nonce::new(flow.nonce);
    let claims = match id_token.claims(&client.id_token_verifier(), &nonce) {
        Ok(c) => c.clone(),
        Err(openidconnect::ClaimsVerificationError::SignatureVerification(first)) => {
            // Maybe the provider rotated its keys: fetch them again, once.
            let md = metadata(state, &p, true)
                .await
                .map_err(|m| fail("provider_unreachable", m))?;
            let client =
                CoreClient::from_provider_metadata(md, ClientId::new(p.client_id.clone()), secret)
                    .set_redirect_uri(redirect);
            id_token
                .claims(&client.id_token_verifier(), &nonce)
                .map_err(|e| {
                    claims_fail(e).tap_detail(format!("after key refresh; first: {first}"))
                })?
                .clone()
        }
        Err(e) => return Err(claims_fail(e)),
    };
    if claims.email_verified() == Some(false) {
        return Err(fail(
            "email_not_verified",
            "provider says the email is not verified",
        ));
    }
    let email = claims
        .email()
        .map(|e| e.as_str().trim().to_lowercase())
        .ok_or_else(|| {
            fail(
                "no_email",
                "the ID token has no email claim; add the email scope",
            )
        })?;
    let name = claims
        .name()
        .and_then(|n| n.get(None))
        .map(|n| n.as_str().to_string())
        .unwrap_or_default();
    let mapping = mapping::load(&state.db, p.id)
        .await?
        .ok_or_else(|| fail("provider_missing", ""))?;
    let groups = groups_from_jwt(&id_token.to_string(), &mapping.groups_claim);
    let person = sign_in_person(
        state,
        &p,
        &mapping,
        SsoIdentity {
            subject: claims.subject().as_str().to_string(),
            email,
            name,
            groups,
        },
    )
    .await?;
    Ok((person, p.id, flow.return_to))
}

trait TapDetail {
    fn tap_detail(self, extra: String) -> Self;
}
impl TapDetail for SsoFail {
    fn tap_detail(mut self, extra: String) -> Self {
        self.detail = format!("{} ({extra})", self.detail);
        self
    }
}

fn claims_fail(e: openidconnect::ClaimsVerificationError) -> SsoFail {
    use openidconnect::ClaimsVerificationError as C;
    let code = match &e {
        C::InvalidNonce(_) => "nonce_mismatch",
        C::InvalidAudience(_) => "audience_mismatch",
        C::Expired(_) => "token_expired",
        C::InvalidIssuer(_) => "issuer_mismatch",
        C::SignatureVerification(_) => "bad_signature",
        _ => "token_invalid",
    };
    fail(code, e.to_string())
}

/// Read the groups claim from a verified ID token. `path` may be dotted
/// (`realm_access.roles` for Keycloak). A single string counts as one group.
pub fn groups_from_jwt(jwt: &str, path: &str) -> Vec<String> {
    let Some(payload) = jwt.split('.').nth(1) else {
        return vec![];
    };
    let Ok(bytes) = URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')) else {
        return vec![];
    };
    let Ok(mut v) = serde_json::from_slice::<Value>(&bytes) else {
        return vec![];
    };
    for part in path.split('.') {
        v = match v.get(part) {
            Some(x) => x.clone(),
            None => return vec![],
        };
    }
    match v {
        Value::Array(a) => a
            .into_iter()
            .filter_map(|x| x.as_str().map(str::to_string))
            .collect(),
        Value::String(s) => vec![s],
        _ => vec![],
    }
}

pub struct SsoIdentity {
    pub subject: String,
    pub email: String,
    pub name: String,
    pub groups: Vec<String>,
}

/// Find or create the person, link them to the provider, and re-apply role
/// mapping. All in one transaction: a refusal leaves nothing behind.
pub async fn sign_in_person(
    state: &AppState,
    p: &ProviderRow,
    mapping: &mapping::Mapping,
    id: SsoIdentity,
) -> Result<Uuid, SsoFail> {
    let mut tx = crate::timing::db(state.db.begin()).await?;
    let domain = email_domain(&id.email).unwrap_or_default();
    let claimed = crate::timing::db(
        sqlx::query_scalar!(
            "SELECT provider_id FROM oidc_domain WHERE domain = $1",
            domain
        )
        .fetch_optional(&mut *tx),
    )
    .await?
        == Some(p.id);

    let linked = crate::timing::db(sqlx::query!(
        "SELECT id, status FROM person WHERE sso_provider_id = $1 AND sso_subject = $2 FOR UPDATE",
        p.id,
        id.subject
    )
    .fetch_optional(&mut *tx))
    .await?;
    let (person_id, status) = match linked {
        Some(r) => (r.id, r.status),
        None => {
            // Only trust the provider's word for email addresses on its own domains.
            if !claimed {
                return Err(fail(
                    "domain_not_claimed",
                    format!("{} is not one of this provider's domains", id.email),
                ));
            }
            let by_email = crate::timing::db(sqlx::query!(
                "SELECT id, status, sso_provider_id, sso_subject FROM person WHERE lower(email) = $1 FOR UPDATE",
                id.email
            )
            .fetch_optional(&mut *tx))
            .await?;
            let (pid, status) = match by_email {
                Some(r) => {
                    if r.sso_provider_id == Some(p.id) && r.sso_subject.is_some() {
                        return Err(fail(
                            "subject_changed",
                            "this email is linked to a different account at the provider",
                        ));
                    }
                    (r.id, r.status)
                }
                None if p.jit_create => {
                    let pid = Uuid::now_v7();
                    crate::timing::db(
                        sqlx::query!(
                            "INSERT INTO principal (id, kind) VALUES ($1, 'person')",
                            pid
                        )
                        .execute(&mut *tx),
                    )
                    .await?;
                    crate::timing::db(sqlx::query!(
                        "INSERT INTO person (id, name, email, status) VALUES ($1, $2, $3, 'active')",
                        pid,
                        id.name,
                        id.email
                    )
                    .execute(&mut *tx))
                    .await?;
                    (pid, "active".to_string())
                }
                None => {
                    return Err(fail(
                        "no_account",
                        format!(
                            "{} has no account and accounts are not created at first sign-in",
                            id.email
                        ),
                    ));
                }
            };
            crate::timing::db(
                sqlx::query!(
                    "UPDATE person SET sso_provider_id = $2, sso_subject = $3 WHERE id = $1",
                    pid,
                    p.id,
                    id.subject
                )
                .execute(&mut *tx),
            )
            .await?;
            (pid, status)
        }
    };
    if status == "suspended" {
        return Err(fail("account_suspended", ""));
    }

    let outcome = mapping::resolve(&mapping.rules, mapping.default_role_id, &id.groups);
    mapping::apply(
        &mut tx,
        person_id,
        p.id,
        &outcome,
        mapping.remove_stale_roles,
    )
    .await?;
    let roles = crate::timing::db(
        sqlx::query_scalar::<_, i64>(
            "SELECT count(*) FROM principal_role
              WHERE principal_id = $1 AND site_id IS NOT DISTINCT FROM COALESCE($2, site_only())",
        )
        .bind(person_id)
        .bind(crate::sites::current())
        .fetch_one(&mut *tx),
    )
    .await?;
    if roles == 0 {
        return Err(fail(
            "no_access",
            "no role mapping rule matched and there is no default role",
        ));
    }
    crate::timing::db(
        sqlx::query!(
            "UPDATE person SET status = 'active', sso_groups = $2,
            name = CASE WHEN name = '' THEN $3 ELSE name END, updated_at = now()
         WHERE id = $1",
            person_id,
            &id.groups,
            id.name
        )
        .execute(&mut *tx),
    )
    .await?;
    crate::timing::db(sqlx::query!(
        "UPDATE invitation SET accepted_at = now() WHERE person_id = $1 AND accepted_at IS NULL",
        person_id
    )
    .execute(&mut *tx))
    .await?;
    super::audit::record(
        &mut *tx,
        person_id,
        "sso.roles_applied",
        "person",
        person_id,
        Some(json!({"provider_id": p.id, "groups": id.groups, "roles": outcome.grants})),
    )
    .await
    .map_err(|e| fail("internal", e.message))?;
    crate::timing::db(tx.commit()).await?;
    Ok(person_id)
}

// ---- Role mapping endpoints (P12) ------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct RuleView {
    pub group: String,
    pub role_id: Uuid,
    pub role_name: String,
    pub departments: Vec<String>,
    /// People who signed in through this provider with this group.
    pub people: i64,
}

pub async fn get_mapping(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let m = mapping::load(&state.db, id)
        .await?
        .ok_or_else(|| ApiError::not_found("That sign-in provider"))?;
    let rules = crate::timing::db(
        sqlx::query_as::<_, RuleView>(&format!(
            r#"SELECT r.group_name AS "group", r.role_id, ro.name AS role_name, r.departments,
                  (SELECT count(*) FROM person pe
                   WHERE pe.sso_provider_id = r.provider_id AND r.group_name = ANY(pe.sso_groups)
                     AND {}) AS people
           FROM oidc_role_rule r JOIN role ro ON ro.id = r.role_id
           WHERE r.provider_id = $1 AND r.site_id IS NOT DISTINCT FROM COALESCE($2, site_only())
           ORDER BY r.position"#,
            super::people::here_sql("pe.id", 2)
        ))
        .bind(id)
        .bind(crate::sites::current())
        .fetch_all(&state.db),
    )
    .await?;
    Ok(Json(json!({
        "provider_id": id,
        "groups_claim": m.groups_claim,
        "default_role_id": m.default_role_id,
        "remove_stale_roles": m.remove_stale_roles,
        "rules": rules,
    })))
}

#[derive(Deserialize)]
pub struct MappingInput {
    pub groups_claim: Option<String>,
    /// `null` means "No access".
    pub default_role_id: Option<Uuid>,
    pub remove_stale_roles: bool,
    pub rules: Vec<mapping::Rule>,
}

/// `PUT /api/v1/auth/providers/{id}/mapping`: replace the whole mapping ("Save mapping").
pub async fn put_mapping(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    ApiJson(input): ApiJson<MappingInput>,
) -> ApiResult<Json<Value>> {
    me.require(permissions::SETTINGS_CHANGE)?;
    load_provider(&state.db, id).await?;
    // The rules are this site's; the groups claim, default role and stale-role removal are the
    // provider's, on every site.
    let provider_changes: bool = crate::timing::db(
        sqlx::query_scalar(
            "SELECT (groups_claim, default_role_id, remove_stale_roles) IS DISTINCT FROM
                    (COALESCE($2, groups_claim), $3, $4)
               FROM oidc_provider WHERE id = $1",
        )
        .bind(id)
        .bind(
            input
                .groups_claim
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty()),
        )
        .bind(input.default_role_id)
        .bind(input.remove_stale_roles)
        .fetch_one(&state.db),
    )
    .await?;
    if provider_changes {
        shared(&state, &me).await?;
    }
    let mut tx = crate::timing::db(state.db.begin()).await?;
    // A rule gives its role to whoever is in the group: only roles the caller could give.
    let mut ids: Vec<Uuid> = input.rules.iter().map(|r| r.role_id).collect();
    if provider_changes {
        ids.extend(input.default_role_id);
    }
    super::people::may_give(&mut tx, &me, &ids).await?;
    crate::timing::db(
        sqlx::query!(
        "UPDATE oidc_provider SET groups_claim = COALESCE($2, groups_claim), default_role_id = $3,
            remove_stale_roles = $4, updated_at = now() WHERE id = $1",
        id,
        input
            .groups_claim
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty()),
        input.default_role_id,
        input.remove_stale_roles
    )
        .execute(&mut *tx),
    )
    .await?;
    crate::timing::db(
        sqlx::query(
            "DELETE FROM oidc_role_rule
              WHERE provider_id = $1 AND site_id IS NOT DISTINCT FROM COALESCE($2, site_only())",
        )
        .bind(id)
        .bind(crate::sites::current())
        .execute(&mut *tx),
    )
    .await?;
    for (i, r) in input.rules.iter().enumerate() {
        let group = r.group.trim();
        if group.is_empty() {
            return Err(ApiError::bad_request(
                "group_required",
                format!("Rule {} has no group.", i + 1),
            ));
        }
        let departments: Vec<String> = r
            .departments
            .iter()
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .collect();
        crate::timing::db(
            sqlx::query(
                "INSERT INTO oidc_role_rule (id, provider_id, position, group_name, role_id, departments, site_id)
             VALUES ($1, $2, $3, $4, $5, $6, COALESCE($7, site_only()))",
            )
            .bind(Uuid::now_v7())
            .bind(id)
            .bind(i as i32)
            .bind(group)
            .bind(r.role_id)
            .bind(&departments)
            .bind(crate::sites::current())
            .execute(&mut *tx),
        )
        .await?;
    }
    super::audit::record(
        &mut *tx,
        me.id,
        "sso_mapping.update",
        "oidc_provider",
        id,
        Some(json!({"rules": input.rules, "default_role_id": input.default_role_id})),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    get_mapping(State(state), me, Path(id)).await
}

#[derive(Deserialize)]
pub struct CheckInput {
    pub email: String,
    /// Groups to try. Omitted: the groups from the person's last sign-in.
    pub groups: Option<Vec<String>>,
    /// Unsaved rules to try instead of the saved ones (with `default_role_id`).
    pub rules: Option<Vec<mapping::Rule>>,
    pub default_role_id: Option<Uuid>,
}

#[derive(sqlx::FromRow)]
struct CheckedPerson {
    id: Uuid,
    name: String,
    sso_provider_id: Option<Uuid>,
    sso_groups: Vec<String>,
}

/// `POST /api/v1/auth/providers/{id}/mapping/check`: "Check a person".
pub async fn check_person(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    ApiJson(input): ApiJson<CheckInput>,
) -> ApiResult<Json<Value>> {
    me.require(permissions::SETTINGS_CHANGE)?;
    let m = mapping::load(&state.db, id)
        .await?
        .ok_or_else(|| ApiError::not_found("That sign-in provider"))?;
    let email = input.email.trim().to_lowercase();
    // Only someone who shows on this site (`people::here_sql`).
    let person = crate::timing::db(
        sqlx::query_as::<_, CheckedPerson>(&format!(
            "SELECT pe.id, pe.name, pe.sso_provider_id, pe.sso_groups FROM person pe
              WHERE lower(pe.email) = $1 AND {}",
            super::people::here_sql("pe.id", 2)
        ))
        .bind(&email)
        .bind(crate::sites::current())
        .fetch_optional(&state.db),
    )
    .await?;
    let groups = match (&input.groups, &person) {
        (Some(g), _) => g.clone(),
        (None, Some(p)) if p.sso_provider_id == Some(id) => p.sso_groups.clone(),
        _ => vec![],
    };
    let (rules, default) = match input.rules {
        Some(r) => (r, input.default_role_id),
        None => (m.rules, m.default_role_id),
    };
    let outcome = mapping::resolve(&rules, default, &groups);
    let ids: Vec<Uuid> = outcome.grants.iter().map(|g| g.role_id).collect();
    let names: HashMap<Uuid, String> = crate::timing::db(
        sqlx::query!("SELECT id, name FROM role WHERE id = ANY($1)", &ids).fetch_all(&state.db),
    )
    .await?
    .into_iter()
    .map(|r| (r.id, r.name))
    .collect();
    let roles: Vec<Value> = outcome
        .grants
        .iter()
        .map(|g| {
            json!({
                "role_id": g.role_id,
                "role_name": names.get(&g.role_id),
                "departments": g.departments,
                "from_groups": g.groups,
            })
        })
        .collect();
    let n = roles.len();
    let summary = if n == 0 {
        "Would get no roles, so could not sign in.".to_string()
    } else {
        format!("Would get {n} role{}", if n == 1 { "" } else { "s" })
    };
    Ok(Json(json!({
        "email": email,
        "person": person.map(|p| json!({ "id": p.id, "name": p.name })),
        "groups": groups,
        "roles": roles,
        "used_default": outcome.used_default,
        "access": n > 0,
        "summary": summary,
    })))
}

#[cfg(test)]
mod tests {
    use super::safe_return_to;

    /// After single sign-on the browser goes to `return_to`: only ever a path on this site.
    #[test]
    fn return_to_stays_on_this_site() {
        assert_eq!(safe_return_to("/admin/content?x=1"), "/admin/content?x=1");
        assert_eq!(safe_return_to("/"), "/");
        for bad in [
            "/\t/evil.example",
            "/\n/evil.example",
            "//evil.example",
            "/\\evil.example",
            "https://evil.example/",
            "javascript:alert(1)",
            "",
        ] {
            assert_eq!(safe_return_to(bad), "/", "{bad:?}");
        }
    }
}
