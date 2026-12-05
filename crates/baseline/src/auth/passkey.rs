//! Passkeys (WebAuthn), several per person. Discoverable credentials are
//! supported: sign-in can start without an email.
use super::{
    ApiError, ApiJson, ApiResult, CurrentPrincipal, oidc,
    session::{self, ClientInfo, challenge},
    throttle,
};
use crate::AppState;
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;
use webauthn_rs::prelude::{
    CredentialID, DiscoverableAuthentication, Passkey, PasskeyAuthentication, PasskeyRegistration,
    PublicKeyCredential, RegisterPublicKeyCredential,
};

const CEREMONY_TTL_MINUTES: i64 = 5;

pub struct StoredPasskey {
    pub id: Uuid,
    pub passkey: Passkey,
}

pub async fn load_for(state: &AppState, person_id: Uuid) -> ApiResult<Vec<StoredPasskey>> {
    crate::timing::db(
        sqlx::query!(
            "SELECT id, passkey FROM passkey WHERE person_id = $1",
            person_id
        )
        .fetch_all(&state.db),
    )
    .await?
    .into_iter()
    .map(|r| {
        Ok(StoredPasskey {
            id: r.id,
            passkey: serde_json::from_value(r.passkey).map_err(ApiError::internal)?,
        })
    })
    .collect()
}

#[derive(Serialize, Deserialize)]
struct RegState {
    person_id: Uuid,
    reg: PasskeyRegistration,
    /// Set when this registration accepts an invitation (G04).
    invitation_id: Option<Uuid>,
    /// Name to give the person when the invitation is accepted.
    person_name: Option<String>,
}

/// Start a passkey registration. Used by "Add a passkey" and by invitations.
pub async fn begin_registration(
    state: &AppState,
    person_id: Uuid,
    invitation_id: Option<Uuid>,
    person_name: Option<String>,
) -> ApiResult<Value> {
    let p = crate::timing::db(
        sqlx::query!("SELECT name, email FROM person WHERE id = $1", person_id)
            .fetch_optional(&state.db),
    )
    .await?
    .ok_or_else(|| ApiError::forbidden("not_a_person", "Only people can add a passkey."))?;
    let existing: Vec<CredentialID> = load_for(state, person_id)
        .await?
        .into_iter()
        .map(|s| s.passkey.cred_id().clone())
        .collect();
    let display = person_name.clone().unwrap_or(p.name);
    let (options, reg) = state
        .auth
        .webauthn
        .start_passkey_registration(
            person_id,
            &p.email,
            if display.is_empty() {
                &p.email
            } else {
                &display
            },
            Some(existing),
        )
        .map_err(ApiError::internal)?;
    let token = challenge::put(
        state,
        challenge::PASSKEY_REGISTER,
        Some(person_id),
        &RegState {
            person_id,
            reg,
            invitation_id,
            person_name,
        },
        chrono::Duration::minutes(CEREMONY_TTL_MINUTES),
    )
    .await?;
    Ok(json!({ "challenge": token, "options": options }))
}

/// `POST /api/v1/auth/passkeys/register/start`: "Add a passkey" (H04, G02).
pub async fn register_start(
    State(state): State<AppState>,
    me: CurrentPrincipal,
) -> ApiResult<Json<Value>> {
    Ok(Json(begin_registration(&state, me.id, None, None).await?))
}

#[derive(Deserialize)]
pub struct RegisterFinishInput {
    pub challenge: String,
    pub credential: RegisterPublicKeyCredential,
    /// "Passkey on MacBook". Defaults to "Passkey".
    pub name: Option<String>,
}

/// `POST /api/v1/auth/passkeys/register/finish`. When the registration came
/// from an invitation, this also accepts it and signs the person in.
pub async fn register_finish(
    State(state): State<AppState>,
    client: ClientInfo,
    me: Option<CurrentPrincipal>,
    ApiJson(input): ApiJson<RegisterFinishInput>,
) -> ApiResult<Response> {
    let (_, t) =
        challenge::take::<RegState>(&state, &input.challenge, &[challenge::PASSKEY_REGISTER])
            .await?;
    let rs = t.data;
    if rs.invitation_id.is_none() && me.as_ref().map(|m| m.id) != Some(rs.person_id) {
        return Err(ApiError::unauthorized());
    }
    let passkey = state
        .auth
        .webauthn
        .finish_passkey_registration(&input.credential, &rs.reg)
        .map_err(|e| {
            ApiError::bad_request(
                "passkey_rejected",
                format!("The passkey could not be added ({e}). Try again."),
            )
        })?;
    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Passkey")
        .chars()
        .take(100)
        .collect::<String>();
    let id = Uuid::now_v7();
    let mut tx = crate::timing::db(state.db.begin()).await?;
    crate::timing::db(sqlx::query!(
        "INSERT INTO passkey (id, person_id, credential_id, name, passkey) VALUES ($1, $2, $3, $4, $5)",
        id,
        rs.person_id,
        AsRef::<[u8]>::as_ref(passkey.cred_id()),
        name,
        serde_json::to_value(&passkey).map_err(ApiError::internal)?
    )
    .execute(&mut *tx))
    .await?;
    if let Some(inv) = rs.invitation_id {
        super::people::accept_invitation_tx(&mut tx, inv, rs.person_id, rs.person_name.as_deref())
            .await?;
        super::audit::record(
            &mut *tx,
            rs.person_id,
            "passkey.add",
            "passkey",
            id,
            Some(json!({"name": name})),
        )
        .await?;
        crate::timing::db(tx.commit()).await?;
        return session::signed_in(&state, rs.person_id, "passkey", None, &client).await;
    }
    super::audit::record(
        &mut *tx,
        rs.person_id,
        "passkey.add",
        "passkey",
        id,
        Some(json!({"name": name})),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id, "name": name }))).into_response())
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
enum LoginState {
    Known {
        person_id: Uuid,
        auth: PasskeyAuthentication,
    },
    Discoverable {
        auth: DiscoverableAuthentication,
    },
}

#[derive(Deserialize, Default)]
pub struct LoginStartInput {
    pub email: Option<String>,
}

/// `POST /api/v1/auth/passkeys/login/start {email?}`. With no email (or an
/// email with no passkeys) the browser offers any passkey it holds for this
/// site. SSO-only domains are refused, except for people with emergency access.
pub async fn login_start(
    State(state): State<AppState>,
    ApiJson(input): ApiJson<LoginStartInput>,
) -> ApiResult<Json<Value>> {
    let email = input
        .email
        .map(|e| e.trim().to_lowercase())
        .filter(|e| !e.is_empty());
    let mut known = None;
    if let Some(email) = &email {
        let person = crate::timing::db(
            sqlx::query!(
                "SELECT id, emergency_access FROM person WHERE lower(email) = $1",
                email
            )
            .fetch_optional(&state.db),
        )
        .await?;
        if !person.as_ref().is_some_and(|p| p.emergency_access) {
            oidc::refuse_if_sso_only(&state.db, email).await?;
        }
        if let Some(p) = person {
            let keys: Vec<Passkey> = load_for(&state, p.id)
                .await?
                .into_iter()
                .map(|s| s.passkey)
                .collect();
            if !keys.is_empty() {
                known = Some((p.id, keys));
            }
        }
    }
    let (options, st) = match known {
        Some((person_id, keys)) => {
            let (o, auth) = state
                .auth
                .webauthn
                .start_passkey_authentication(&keys)
                .map_err(ApiError::internal)?;
            (
                serde_json::to_value(o).map_err(ApiError::internal)?,
                LoginState::Known { person_id, auth },
            )
        }
        None => {
            let (o, auth) = state
                .auth
                .webauthn
                .start_discoverable_authentication()
                .map_err(ApiError::internal)?;
            (
                serde_json::to_value(o).map_err(ApiError::internal)?,
                LoginState::Discoverable { auth },
            )
        }
    };
    let token = challenge::put(
        &state,
        challenge::PASSKEY_LOGIN,
        None,
        &st,
        chrono::Duration::minutes(CEREMONY_TTL_MINUTES),
    )
    .await?;
    Ok(Json(json!({ "challenge": token, "options": options })))
}

#[derive(Deserialize)]
pub struct LoginFinishInput {
    pub challenge: String,
    pub credential: PublicKeyCredential,
}

fn rejected() -> ApiError {
    ApiError::new(
        StatusCode::UNAUTHORIZED,
        "passkey_rejected",
        "That passkey did not work here. Try again, or use another way to sign in.",
    )
}

/// `POST /api/v1/auth/passkeys/login/finish`.
pub async fn login_finish(
    State(state): State<AppState>,
    client: ClientInfo,
    ApiJson(input): ApiJson<LoginFinishInput>,
) -> ApiResult<Response> {
    throttle::check_both(&state, None, client.ip.as_deref()).await?;
    let (_, t) =
        challenge::take::<LoginState>(&state, &input.challenge, &[challenge::PASSKEY_LOGIN])
            .await?;
    let wa = &state.auth.webauthn;
    let outcome = match t.data {
        LoginState::Known { person_id, auth } => wa
            .finish_passkey_authentication(&input.credential, &auth)
            .map(|r| (person_id, r))
            .ok(),
        LoginState::Discoverable { auth } => {
            match wa.identify_discoverable_authentication(&input.credential) {
                Ok((person_id, cred_id)) => {
                    let row = crate::timing::db(sqlx::query!(
                        "SELECT passkey FROM passkey WHERE person_id = $1 AND credential_id = $2",
                        person_id,
                        cred_id
                    )
                    .fetch_optional(&state.db))
                    .await?;
                    match row.and_then(|r| serde_json::from_value::<Passkey>(r.passkey).ok()) {
                        Some(pk) => wa
                            .finish_discoverable_authentication_v2(&input.credential, auth, &pk)
                            .map(|r| (person_id, r))
                            .ok(),
                        None => None,
                    }
                }
                Err(_) => None,
            }
        }
    };
    let Some((person_id, result)) = outcome else {
        throttle::fail_both(&state, None, client.ip.as_deref()).await?;
        return Err(rejected());
    };
    let person = crate::timing::db(
        sqlx::query!(
            "SELECT email, status, emergency_access FROM person WHERE id = $1",
            person_id
        )
        .fetch_one(&state.db),
    )
    .await?;
    if person.status != "active" {
        return Err(ApiError::forbidden(
            "account_off",
            "This account is turned off. Ask an administrator.",
        ));
    }
    if !person.emergency_access {
        oidc::refuse_if_sso_only(&state.db, &person.email).await?;
    }
    // Keep the signature counter and backup state current.
    let cred_id: &[u8] = AsRef::<[u8]>::as_ref(result.cred_id());
    if let Some(row) = crate::timing::db(
        sqlx::query!(
            "SELECT id, passkey FROM passkey WHERE person_id = $1 AND credential_id = $2",
            person_id,
            cred_id
        )
        .fetch_optional(&state.db),
    )
    .await?
    {
        let mut pk: Passkey = serde_json::from_value(row.passkey).map_err(ApiError::internal)?;
        let changed = pk.update_credential(&result).unwrap_or(false);
        crate::timing::db(
            sqlx::query!(
                "UPDATE passkey SET last_used_at = now(),
                passkey = CASE WHEN $3 THEN $2 ELSE passkey END WHERE id = $1",
                row.id,
                serde_json::to_value(&pk).map_err(ApiError::internal)?,
                changed
            )
            .execute(&state.db),
        )
        .await?;
    }
    session::signed_in(&state, person_id, "passkey", None, &client).await
}

#[derive(Serialize)]
pub struct PasskeyView {
    pub id: Uuid,
    pub name: String,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub last_used_at: Option<chrono::DateTime<chrono::Utc>>,
}

pub async fn views(state: &AppState, person_id: Uuid) -> ApiResult<Vec<PasskeyView>> {
    Ok(crate::timing::db(sqlx::query_as!(
        PasskeyView,
        "SELECT id, name, created_at, last_used_at FROM passkey WHERE person_id = $1 ORDER BY created_at",
        person_id
    )
    .fetch_all(&state.db))
    .await?)
}

/// `GET /api/v1/auth/me/passkeys`.
pub async fn list_mine(
    State(state): State<AppState>,
    me: CurrentPrincipal,
) -> ApiResult<Json<Value>> {
    Ok(Json(json!({ "passkeys": views(&state, me.id).await? })))
}

#[derive(Deserialize)]
pub struct RenameInput {
    pub name: String,
}

/// `PATCH /api/v1/auth/me/passkeys/{id} {name}`.
pub async fn rename_mine(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    ApiJson(input): ApiJson<RenameInput>,
) -> ApiResult<StatusCode> {
    let name: String = input.name.trim().chars().take(100).collect();
    if name.is_empty() {
        return Err(ApiError::bad_request(
            "name_required",
            "Give the passkey a name.",
        ));
    }
    let n = crate::timing::db(
        sqlx::query!(
            "UPDATE passkey SET name = $3 WHERE id = $1 AND person_id = $2",
            id,
            me.id,
            name
        )
        .execute(&state.db),
    )
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::not_found("That passkey"));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/v1/auth/me/passkeys/{id}`. Refuses to remove the last way in.
pub async fn delete_mine(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let r = crate::timing::db(
        sqlx::query!(
            r#"SELECT (SELECT count(*) FROM passkey WHERE person_id = $1) AS "passkeys!",
                  (password_hash IS NOT NULL) AS "has_password!",
                  (sso_subject IS NOT NULL) AS "has_sso!"
           FROM person WHERE id = $1"#,
            me.id
        )
        .fetch_one(&state.db),
    )
    .await?;
    if r.passkeys <= 1 && !r.has_password && !r.has_sso {
        return Err(ApiError::conflict(
            "last_method",
            "This is your only way to sign in. Add another passkey or a password first.",
        ));
    }
    let n = crate::timing::db(
        sqlx::query!(
            "DELETE FROM passkey WHERE id = $1 AND person_id = $2",
            id,
            me.id
        )
        .execute(&state.db),
    )
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::not_found("That passkey"));
    }
    super::audit::record(&state.db, me.id, "passkey.remove", "passkey", id, None).await?;
    Ok(StatusCode::NO_CONTENT)
}
