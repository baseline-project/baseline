//! TOTP second step (RFC 6238: SHA-1, 6 digits, 30 seconds, one step of drift)
//! and recovery codes.
use super::{
    ApiError, ApiJson, ApiResult, CurrentPrincipal, crypto,
    session::{self, ClientInfo, challenge},
    throttle,
};
use crate::AppState;
use axum::{
    Json,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use totp_rs::{Algorithm, TOTP};
use uuid::Uuid;

const STEP: u64 = 30;
pub const RECOVERY_CODES: usize = 10;

fn now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn totp(secret: &[u8]) -> TOTP {
    TOTP::new_unchecked(Algorithm::SHA1, 6, 0, STEP, secret.to_vec())
}

/// The time step a code matches (now, one before, or one after), if any.
pub fn matching_step(secret: &[u8], code: &str, at: u64) -> Option<i64> {
    let code: String = code.chars().filter(|c| c.is_ascii_digit()).collect();
    if code.len() != 6 {
        return None;
    }
    let t = totp(secret);
    let step = at / STEP;
    [step.saturating_sub(1), step, step + 1]
        .into_iter()
        .find(|s| crypto::constant_time_eq(t.generate(s * STEP).as_bytes(), code.as_bytes()))
        .map(|s| s as i64)
}

/// Current code for a secret. For tests and for the setup screen's preview.
pub fn code_at(secret: &[u8], at: u64) -> String {
    totp(secret).generate(at)
}

pub fn base32(bytes: &[u8]) -> String {
    const A: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let (mut buf, mut bits) = (0u32, 0u32);
    for &b in bytes {
        buf = (buf << 8) | b as u32;
        bits += 8;
        while bits >= 5 {
            out.push(A[((buf >> (bits - 5)) & 31) as usize] as char);
            bits -= 5;
        }
    }
    if bits > 0 {
        out.push(A[((buf << (5 - bits)) & 31) as usize] as char);
    }
    out
}

fn pct(s: &str) -> String {
    s.bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~@".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

/// Check a TOTP code for a person and burn its time step so it cannot be replayed.
pub async fn verify(state: &AppState, person_id: Uuid, code: &str) -> ApiResult<bool> {
    let Some(row) = crate::timing::db(
        sqlx::query!(
            "SELECT secret_enc, last_step FROM totp WHERE person_id = $1",
            person_id
        )
        .fetch_optional(&state.db),
    )
    .await?
    else {
        return Ok(false);
    };
    let secret = state.auth.secrets()?.decrypt(&row.secret_enc)?;
    let Some(step) = matching_step(&secret, code, now()) else {
        return Ok(false);
    };
    if step <= row.last_step {
        return Ok(false);
    }
    let n = crate::timing::db(sqlx::query!(
        "UPDATE totp SET last_step = $2, last_used_at = now() WHERE person_id = $1 AND last_step < $2",
        person_id,
        step
    )
    .execute(&state.db))
    .await?
    .rows_affected();
    Ok(n == 1)
}

/// Use up a recovery code.
pub async fn use_recovery_code(state: &AppState, person_id: Uuid, code: &str) -> ApiResult<bool> {
    let n = crate::timing::db(sqlx::query!(
        "UPDATE recovery_code SET used_at = now() WHERE person_id = $1 AND code_hash = $2 AND used_at IS NULL",
        person_id,
        crypto::hash_recovery_code(code)
    )
    .execute(&state.db))
    .await?
    .rows_affected();
    Ok(n == 1)
}

/// Replace a person's recovery codes. Returns the new codes, shown once.
pub async fn new_recovery_codes(
    conn: &mut sqlx::PgConnection,
    person_id: Uuid,
) -> ApiResult<Vec<String>> {
    crate::timing::db(
        sqlx::query!("DELETE FROM recovery_code WHERE person_id = $1", person_id)
            .execute(&mut *conn),
    )
    .await?;
    let codes: Vec<String> = (0..RECOVERY_CODES)
        .map(|_| crypto::recovery_code())
        .collect();
    for c in &codes {
        crate::timing::db(
            sqlx::query!(
                "INSERT INTO recovery_code (id, person_id, code_hash) VALUES ($1, $2, $3)",
                Uuid::now_v7(),
                person_id,
                crypto::hash_recovery_code(c)
            )
            .execute(&mut *conn),
        )
        .await?;
    }
    Ok(codes)
}

#[derive(Serialize, Deserialize)]
struct SetupState {
    person_id: Uuid,
    /// Encrypted with BASELINE_SECRET_KEY, base64.
    secret_enc: String,
    /// Set when this setup finishes a password sign-in.
    via_sign_in: bool,
}

#[derive(Deserialize, Default)]
pub struct SetupInput {
    /// The `challenge` from a password sign-in that answered `next: "totp_setup"`.
    pub challenge: Option<String>,
}

/// `POST /api/v1/auth/totp/setup`: start adding an authenticator app (G02).
/// Signed in, or partway through a password sign-in with `challenge`.
pub async fn setup(
    State(state): State<AppState>,
    me: Option<CurrentPrincipal>,
    ApiJson(input): ApiJson<SetupInput>,
) -> ApiResult<Json<Value>> {
    let (person_id, via_sign_in) = match (&input.challenge, &me) {
        (Some(c), _) => {
            let (_, t) =
                challenge::peek::<Value>(&state, c, &[challenge::SECOND_STEP_SETUP]).await?;
            (
                t.principal_id
                    .ok_or_else(|| ApiError::internal("challenge without principal"))?,
                true,
            )
        }
        (None, Some(me)) => (me.id, false),
        (None, None) => return Err(ApiError::unauthorized()),
    };
    let email = crate::timing::db(
        sqlx::query_scalar!("SELECT email FROM person WHERE id = $1", person_id)
            .fetch_optional(&state.db),
    )
    .await?
    .ok_or_else(|| {
        ApiError::forbidden("not_a_person", "Only people can add an authenticator app.")
    })?;
    let mut secret = [0u8; 20];
    rand::rng().fill_bytes(&mut secret);
    let sb = state.auth.secrets()?;
    let setup = SetupState {
        person_id,
        secret_enc: STANDARD.encode(sb.encrypt(&secret)),
        via_sign_in,
    };
    let setup_id = challenge::put(
        &state,
        challenge::TOTP_SETUP,
        Some(person_id),
        &setup,
        chrono::Duration::minutes(10),
    )
    .await?;
    let b32 = base32(&secret);
    let issuer = &state.auth.config.site_name;
    let uri = format!(
        "otpauth://totp/{}:{}?secret={b32}&issuer={}&algorithm=SHA1&digits=6&period=30",
        pct(issuer),
        pct(&email),
        pct(issuer)
    );
    Ok(Json(
        json!({ "setup_id": setup_id, "secret": b32, "otpauth_uri": uri }),
    ))
}

#[derive(Deserialize)]
pub struct ConfirmInput {
    pub setup_id: String,
    pub code: String,
    /// Required when the setup started from a password sign-in.
    pub challenge: Option<String>,
}

/// `POST /api/v1/auth/totp/confirm`: check the first code, save the app, and
/// hand out recovery codes. Finishes the sign-in when it started from one.
pub async fn confirm(
    State(state): State<AppState>,
    client: ClientInfo,
    me: Option<CurrentPrincipal>,
    ApiJson(input): ApiJson<ConfirmInput>,
) -> ApiResult<Response> {
    let (_, t) =
        challenge::peek::<SetupState>(&state, &input.setup_id, &[challenge::TOTP_SETUP]).await?;
    let setup = t.data;
    if setup.via_sign_in {
        let c = input.challenge.as_deref().ok_or_else(|| {
            ApiError::bad_request("challenge_required", "Send the sign-in challenge too.")
        })?;
        let (_, t) = challenge::peek::<Value>(&state, c, &[challenge::SECOND_STEP_SETUP]).await?;
        if t.principal_id != Some(setup.person_id) {
            return Err(ApiError::bad_request(
                "challenge_mismatch",
                "These steps do not belong together.",
            ));
        }
    } else if me.as_ref().map(|m| m.id) != Some(setup.person_id) {
        return Err(ApiError::unauthorized());
    }
    let sb = state.auth.secrets()?;
    let enc = STANDARD
        .decode(&setup.secret_enc)
        .map_err(ApiError::internal)?;
    let secret = sb.decrypt(&enc)?;
    let email = email_of(&state, setup.person_id).await?;
    throttle::check_both(&state, email.as_deref(), client.ip.as_deref()).await?;
    let Some(step) = matching_step(&secret, &input.code, now()) else {
        throttle::fail_both(&state, email.as_deref(), client.ip.as_deref()).await?;
        return Err(ApiError::bad_request(
            "wrong_code",
            "That code is not right. Check the time on your phone and try the newest code.",
        ));
    };
    let mut tx = crate::timing::db(state.db.begin()).await?;
    crate::timing::db(
        sqlx::query!(
            "INSERT INTO totp (person_id, secret_enc, last_step) VALUES ($1, $2, $3)
         ON CONFLICT (person_id) DO UPDATE SET secret_enc = EXCLUDED.secret_enc,
           last_step = EXCLUDED.last_step, created_at = now(), last_used_at = NULL",
            setup.person_id,
            enc,
            step
        )
        .execute(&mut *tx),
    )
    .await?;
    let codes = new_recovery_codes(&mut tx, setup.person_id).await?;
    super::audit::record(
        &mut *tx,
        setup.person_id,
        "totp.add",
        "person",
        setup.person_id,
        None,
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    challenge::delete(&state, &input.setup_id).await?;
    let body = json!({ "status": if setup.via_sign_in { "signed_in" } else { "saved" }, "recovery_codes": codes });
    if setup.via_sign_in {
        if let Some(c) = &input.challenge {
            challenge::delete(&state, c).await?;
        }
        let token = session::create(&state, setup.person_id, "password", None, &client).await?;
        let mut res = Json(body).into_response();
        res.headers_mut().append(
            header::SET_COOKIE,
            session::session_cookie(&state.auth.config, &token),
        );
        return Ok(res);
    }
    Ok(Json(body).into_response())
}

async fn email_of(state: &AppState, person_id: Uuid) -> ApiResult<Option<String>> {
    Ok(crate::timing::db(
        sqlx::query_scalar::<_, String>("SELECT email FROM person WHERE id = $1")
            .bind(person_id)
            .fetch_optional(&state.db),
    )
    .await?)
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct RemoveInput {
    /// The current password, for someone who has one.
    pub password: Option<String>,
    /// Otherwise a code from the app, or a recovery code.
    pub code: Option<String>,
}

/// `DELETE /api/v1/auth/me/totp {password | code}`: turn the authenticator app off and remove
/// the recovery codes. Asks again who you are first: your password if you have one, otherwise a
/// code from the app (or a recovery code). Wrong answers count toward the sign-in rate limit.
/// Refused with 403 `second_step_required` when the site requires a second step for password
/// accounts and you have a password.
pub async fn remove(
    State(state): State<AppState>,
    client: ClientInfo,
    me: CurrentPrincipal,
    body: axum::body::Bytes,
) -> ApiResult<StatusCode> {
    let input: RemoveInput = if body.iter().all(u8::is_ascii_whitespace) {
        RemoveInput::default()
    } else {
        serde_json::from_slice(&body)
            .map_err(|e| ApiError::bad_request("invalid_json", e.to_string()))?
    };
    let row: Option<(String, Option<String>)> = crate::timing::db(
        sqlx::query_as("SELECT email, password_hash FROM person WHERE id = $1")
            .bind(me.id)
            .fetch_optional(&state.db),
    )
    .await?;
    let (email, hash) = row.ok_or_else(|| {
        ApiError::forbidden("not_a_person", "Only people have an authenticator app.")
    })?;
    if hash.is_some() && super::password::second_step_required(&state).await {
        return Err(ApiError::forbidden(
            "second_step_required",
            "This site asks everyone who signs in with a password to keep an authenticator app.",
        ));
    }
    throttle::check_both(&state, Some(&email), client.ip.as_deref()).await?;
    let ok = match (&hash, input.password.as_deref(), input.code.as_deref()) {
        (Some(_), Some(pw), _) => super::password::verify(&state, hash.clone(), pw).await?,
        (Some(_), None, _) => {
            return Err(ApiError::bad_request(
                "password_required",
                "Enter your current password to turn the app off.",
            ));
        }
        (None, _, Some(code)) => {
            verify(&state, me.id, code).await? || use_recovery_code(&state, me.id, code).await?
        }
        (None, _, None) => {
            return Err(ApiError::bad_request(
                "code_required",
                "Enter a code from your authenticator app to turn it off.",
            ));
        }
    };
    if !ok {
        throttle::fail_both(&state, Some(&email), client.ip.as_deref()).await?;
        return Err(if hash.is_some() {
            ApiError::bad_request("wrong_password", "Your current password is not right.")
        } else {
            ApiError::bad_request("wrong_code", "That code is not right.")
        });
    }
    let mut tx = crate::timing::db(state.db.begin()).await?;
    crate::timing::db(
        sqlx::query!("DELETE FROM totp WHERE person_id = $1", me.id).execute(&mut *tx),
    )
    .await?;
    crate::timing::db(
        sqlx::query!("DELETE FROM recovery_code WHERE person_id = $1", me.id).execute(&mut *tx),
    )
    .await?;
    super::audit::record(&mut *tx, me.id, "totp.remove", "person", me.id, None).await?;
    crate::timing::db(tx.commit()).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/auth/me/recovery-codes`: replace recovery codes.
pub async fn regenerate_codes(
    State(state): State<AppState>,
    me: CurrentPrincipal,
) -> ApiResult<Json<Value>> {
    let has = crate::timing::db(
        sqlx::query_scalar!(
            r#"SELECT EXISTS(SELECT 1 FROM totp WHERE person_id = $1) AS "e!""#,
            me.id
        )
        .fetch_one(&state.db),
    )
    .await?;
    if !has {
        return Err(ApiError::bad_request(
            "no_second_step",
            "Add an authenticator app first.",
        ));
    }
    let mut tx = crate::timing::db(state.db.begin()).await?;
    let codes = new_recovery_codes(&mut tx, me.id).await?;
    super::audit::record(
        &mut *tx,
        me.id,
        "recovery_codes.replace",
        "person",
        me.id,
        None,
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    Ok(Json(json!({ "recovery_codes": codes })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rfc6238_sha1_vectors() {
        // RFC 6238 appendix B, SHA-1, truncated to 6 digits.
        let secret = b"12345678901234567890";
        assert_eq!(code_at(secret, 59), "287082");
        assert_eq!(code_at(secret, 1111111109), "081804");
        assert_eq!(code_at(secret, 1234567890), "005924");
    }

    #[test]
    fn drift_of_one_step_is_allowed() {
        let secret = b"12345678901234567890";
        let at = 1_000_000_000;
        let prev = code_at(secret, at - 30);
        assert_eq!(matching_step(secret, &prev, at), Some((at / 30 - 1) as i64));
        let old = code_at(secret, at - 90);
        assert_eq!(matching_step(secret, &old, at), None);
        assert_eq!(matching_step(secret, "12345", at), None);
    }

    #[test]
    fn base32_matches_rfc4648() {
        assert_eq!(base32(b"foobar"), "MZXW6YTBOI");
        assert_eq!(base32(b"f"), "MY");
    }
}
