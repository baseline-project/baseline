//! Password sign-in (Argon2id), always followed by a second step.
use super::{
    ApiError, ApiJson, ApiResult, CurrentPrincipal, crypto, oidc,
    session::{self, ClientInfo, challenge},
    throttle, totp,
};
use crate::AppState;
use axum::{Json, extract::State, http::StatusCode, response::Response};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

pub const MIN_LEN: usize = 12;

pub fn check_new_password(pw: &str) -> ApiResult<()> {
    let n = pw.chars().count();
    if n < MIN_LEN {
        return Err(ApiError::bad_request(
            "password_too_short",
            format!("Choose a password with at least {MIN_LEN} characters."),
        ));
    }
    if n > 1024 {
        return Err(ApiError::bad_request(
            "password_too_long",
            "That password is too long.",
        ));
    }
    Ok(())
}

pub async fn hash(state: &AppState, pw: &str) -> ApiResult<String> {
    let params = state.auth.config.argon2.clone();
    let pw = pw.to_string();
    tokio::task::spawn_blocking(move || crypto::hash_password(&params, &pw))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::internal)
}

pub async fn verify(state: &AppState, stored: Option<String>, pw: &str) -> ApiResult<bool> {
    let params = state.auth.config.argon2.clone();
    let pw = pw.to_string();
    tokio::task::spawn_blocking(move || crypto::verify_password(&params, stored.as_deref(), &pw))
        .await
        .map_err(ApiError::internal)
}

/// After a correct password: ask for the TOTP code, or to set one up.
pub async fn next_step(state: &AppState, person_id: Uuid) -> ApiResult<Value> {
    let has_totp = crate::timing::db(
        sqlx::query_scalar!(
            r#"SELECT EXISTS(SELECT 1 FROM totp WHERE person_id = $1) AS "e!""#,
            person_id
        )
        .fetch_one(&state.db),
    )
    .await?;
    let (kind, next) = if has_totp {
        (challenge::SECOND_STEP, "totp")
    } else {
        (challenge::SECOND_STEP_SETUP, "totp_setup")
    };
    let token = challenge::put(
        state,
        kind,
        Some(person_id),
        &json!({}),
        chrono::Duration::minutes(10),
    )
    .await?;
    Ok(json!({ "status": "second_step", "next": next, "challenge": token }))
}

#[derive(Deserialize)]
pub struct SignInInput {
    pub email: String,
    pub password: String,
}

fn wrong() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "wrong_email_or_password",
        "That email and password do not match.",
    )
}

/// `POST /api/v1/auth/password {email, password}`. Never signs in by itself:
/// answers `next: "totp"` or `next: "totp_setup"` with a `challenge`.
pub async fn sign_in(
    State(state): State<AppState>,
    client: ClientInfo,
    ApiJson(input): ApiJson<SignInInput>,
) -> ApiResult<Json<Value>> {
    let email = input.email.trim().to_lowercase();
    throttle::check_both(&state, Some(&email), client.ip.as_deref()).await?;
    oidc::refuse_if_sso_only(&state.db, &email).await?;
    let person = crate::timing::db(
        sqlx::query!(
            "SELECT id, status, password_hash FROM person WHERE lower(email) = $1",
            email
        )
        .fetch_optional(&state.db),
    )
    .await?;
    let stored = person.as_ref().and_then(|p| p.password_hash.clone());
    let ok = verify(&state, stored, &input.password).await?;
    let Some(person) = person.filter(|_| ok) else {
        throttle::fail_both(&state, Some(&email), client.ip.as_deref()).await?;
        return Err(wrong());
    };
    if person.status != "active" {
        return Err(ApiError::forbidden(
            "account_off",
            "This account is turned off. Ask an administrator.",
        ));
    }
    Ok(Json(next_step(&state, person.id).await?))
}

#[derive(Deserialize)]
pub struct SecondStepInput {
    pub challenge: String,
    pub code: Option<String>,
    pub recovery_code: Option<String>,
}

/// `POST /api/v1/auth/second-step {challenge, code | recovery_code}`.
pub async fn second_step(
    State(state): State<AppState>,
    client: ClientInfo,
    ApiJson(input): ApiJson<SecondStepInput>,
) -> ApiResult<Response> {
    let (_, t) =
        challenge::peek::<Value>(&state, &input.challenge, &[challenge::SECOND_STEP]).await?;
    let person_id = t
        .principal_id
        .ok_or_else(|| ApiError::internal("challenge without principal"))?;
    let email = crate::timing::db(
        sqlx::query_scalar!("SELECT email FROM person WHERE id = $1", person_id)
            .fetch_one(&state.db),
    )
    .await?;
    throttle::check_both(&state, Some(&email), client.ip.as_deref()).await?;
    let ok = match (&input.code, &input.recovery_code) {
        (Some(code), _) => totp::verify(&state, person_id, code).await?,
        (None, Some(rc)) => totp::use_recovery_code(&state, person_id, rc).await?,
        (None, None) => {
            return Err(ApiError::bad_request(
                "code_required",
                "Enter the code from your authenticator app, or a recovery code.",
            ));
        }
    };
    if !ok {
        throttle::fail_both(&state, Some(&email), client.ip.as_deref()).await?;
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "wrong_code",
            "That code is not right.",
        ));
    }
    challenge::delete(&state, &input.challenge).await?;
    throttle::clear(&state.db, &throttle::account_key(&email)).await?;
    session::signed_in(&state, person_id, "password", None, &client).await
}

#[derive(Deserialize)]
pub struct ChangeInput {
    pub current_password: Option<String>,
    pub new_password: String,
}

/// `PUT /api/v1/auth/me/password`: set or change your password (H04).
pub async fn change(
    State(state): State<AppState>,
    client: ClientInfo,
    me: CurrentPrincipal,
    ApiJson(input): ApiJson<ChangeInput>,
) -> ApiResult<StatusCode> {
    let row = crate::timing::db(
        sqlx::query!(
            "SELECT email, password_hash FROM person WHERE id = $1",
            me.id
        )
        .fetch_optional(&state.db),
    )
    .await?
    .ok_or_else(|| ApiError::forbidden("not_a_person", "Only people have passwords."))?;
    oidc::refuse_if_sso_only(&state.db, &row.email).await?;
    if row.password_hash.is_some() {
        throttle::check_both(&state, Some(&row.email), client.ip.as_deref()).await?;
        let current = input.current_password.as_deref().unwrap_or("");
        if !verify(&state, row.password_hash, current).await? {
            throttle::fail_both(&state, Some(&row.email), client.ip.as_deref()).await?;
            return Err(ApiError::bad_request(
                "wrong_password",
                "Your current password is not right.",
            ));
        }
    }
    check_new_password(&input.new_password)?;
    let h = hash(&state, &input.new_password).await?;
    crate::timing::db(
        sqlx::query!(
            "UPDATE person SET password_hash = $2, updated_at = now() WHERE id = $1",
            me.id,
            h
        )
        .execute(&state.db),
    )
    .await?;
    super::audit::record(&state.db, me.id, "password.change", "person", me.id, None).await?;
    Ok(StatusCode::NO_CONTENT)
}
