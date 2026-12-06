//! Switching site keeps you signed in (H05).
//!
//! Each site answers at its own address, and a browser keeps one session cookie per address.
//! `POST /admin/sites/switch` makes a one-time code (a minute, single use) tied to the caller's
//! session and the site they chose, and sends the browser to that site's
//! `/admin/sites/arrive?code=…`. There the code becomes a session of the same person, signed in
//! the same way, ending when the first one ends. No password, no second sign-in.
use crate::AppState;
use crate::auth::{CurrentPrincipal, crypto, session};
use axum::http::{HeaderValue, header};
use axum::response::Response;
use uuid::Uuid;

/// How long a code lasts.
const CODE_SECS: f64 = 60.0;

/// A code for `me`'s session to arrive on `site`.
pub async fn issue(db: &sqlx::PgPool, me: &CurrentPrincipal, site: Uuid) -> sqlx::Result<String> {
    let code = crypto::random_token();
    crate::timing::db(
        sqlx::query(
            "WITH gone AS (DELETE FROM site_handoff WHERE expires_at < now())
             INSERT INTO site_handoff (token_hash, session_id, site_id, expires_at)
             VALUES ($1, $2, $3, now() + make_interval(secs => $4))",
        )
        .bind(crypto::hash_token(&code))
        .bind(me.session_id)
        .bind(site)
        .bind(CODE_SECS)
        .execute(db),
    )
    .await?;
    Ok(code)
}

/// Trades a code for a new session on this request's site. `None`: no such code, used,
/// expired, for another site, or its session has ended.
pub async fn redeem(
    state: &AppState,
    code: &str,
    client: &session::ClientInfo,
) -> sqlx::Result<Option<String>> {
    let Some(site) = super::current() else {
        return Ok(None);
    };
    let token = crypto::random_token();
    let made: Option<Uuid> = crate::timing::db(
        sqlx::query_scalar(
            "WITH used AS (
                DELETE FROM site_handoff
                 WHERE token_hash = $1 AND site_id = $2 AND expires_at > now()
                RETURNING session_id, site_id, expires_at)
             INSERT INTO auth_session (id, principal_id, token_hash, method, provider_id, user_agent, ip, expires_at)
             SELECT $3, s.principal_id, $4, s.method, s.provider_id, $5, $6, s.expires_at
               FROM used u JOIN auth_session s ON s.id = u.session_id
              WHERE u.site_id = $2 AND u.expires_at > now() AND s.expires_at > now()
             RETURNING principal_id",
        )
        .bind(crypto::hash_token(code))
        .bind(site)
        .bind(Uuid::now_v7())
        .bind(crypto::hash_token(&token))
        .bind(&client.user_agent)
        .bind(&client.ip)
        .fetch_optional(&state.db),
    )
    .await?;
    Ok(made.map(|_| token))
}

/// Where the browser goes to arrive on `origin`'s site with `code`.
pub fn arrive_url(origin: &str, code: &str) -> String {
    format!(
        "{}/admin/sites/arrive?code={}",
        origin.trim_end_matches('/'),
        crate::admin::gate::enc(code)
    )
}

/// The hand-over page (H05 ruling 3): signed in here now, it says where you are going in the
/// band's style and goes on to the admin home at once (a meta refresh: no script needed).
#[derive(askama::Template)]
#[template(path = "admin/sites/arrive.html")]
struct Arriving<'a> {
    name: &'a str,
}

/// The session cookie for a redeemed code, on the hand-over page.
pub fn signed_in(state: &AppState, token: &str, site_name: &str) -> Response {
    let mut res = crate::admin::gate::render(&Arriving { name: site_name });
    let cookie: HeaderValue = session::session_cookie(&state.auth.config, token);
    res.headers_mut().append(header::SET_COOKIE, cookie);
    res
}
