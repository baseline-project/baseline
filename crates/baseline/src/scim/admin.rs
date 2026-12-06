//! Provisioning on T12: the JSON behind the "Provisioning (SCIM)" section, and its token.
//!
//! - `GET /api/v1/auth/providers/{id}/scim`: the endpoint address, the token's last four
//!   characters, the last sync and change, and recent errors, for the request's site.
//! - `POST /api/v1/auth/providers/{id}/scim/token`: a new token (the old one stops working),
//!   shown once. People only.
use crate::AppState;
use crate::auth::{ApiError, ApiResult, CurrentPrincipal, PrincipalKind, oidc, permissions};
use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

#[derive(Serialize, Debug, Clone, sqlx::FromRow)]
pub struct ErrorView {
    pub at: DateTime<Utc>,
    pub method: String,
    pub path: String,
    pub status: i32,
    pub scim_type: Option<String>,
    pub detail: String,
}

#[derive(Serialize, Debug, Clone, Default)]
pub struct Status {
    pub endpoint: String,
    /// The live token's last four characters; `None` before the first token.
    pub token_hint: Option<String>,
    pub token_created_at: Option<DateTime<Utc>>,
    pub last_sync_at: Option<DateTime<Utc>>,
    pub last_change: String,
    pub last_change_at: Option<DateTime<Utc>>,
    /// The provider's actor on this site, once there is one.
    pub agent_id: Option<Uuid>,
    pub agent_name: String,
    /// `active` or `suspended` (paused on its agent page).
    pub agent_status: String,
    /// Errors since midnight UTC (of the newest kept).
    pub errors_today: i64,
    pub errors: Vec<ErrorView>,
}

#[derive(sqlx::FromRow)]
struct ClientRow {
    agent_id: Uuid,
    agent_name: String,
    agent_status: String,
    errors_today: i64,
    last_sync_at: Option<DateTime<Utc>>,
    last_change: String,
    last_change_at: Option<DateTime<Utc>>,
    token_hint: Option<String>,
    token_created_at: Option<DateTime<Utc>>,
}

/// Provisioning for `provider` on the request's site.
pub async fn status(state: &AppState, provider: Uuid) -> ApiResult<Status> {
    let site = crate::sites::id(&state.db).await?;
    let mut s = Status {
        endpoint: super::endpoint(state).await,
        ..Status::default()
    };
    let row = crate::timing::db(
        sqlx::query_as::<_, ClientRow>(
            "SELECT c.agent_id, a.name AS agent_name, a.status AS agent_status,
                    (SELECT count(*) FROM scim_error e WHERE e.provider_id = c.provider_id
                        AND e.site_id = c.site_id AND e.at >= date_trunc('day', now())) AS errors_today,
                    c.last_sync_at, c.last_change, c.last_change_at,
                    t.hint AS token_hint, t.created_at AS token_created_at
               FROM scim_client c JOIN agent a ON a.id = c.agent_id
               LEFT JOIN LATERAL (SELECT hint, created_at FROM scim_token t
                                   WHERE t.provider_id = c.provider_id AND t.site_id = c.site_id
                                     AND t.revoked_at IS NULL
                                   ORDER BY t.created_at DESC LIMIT 1) t ON true
              WHERE c.provider_id = $1 AND c.site_id = $2",
        )
        .bind(provider)
        .bind(site)
        .fetch_optional(&state.db),
    )
    .await?;
    let Some(row) = row else {
        return Ok(s);
    };
    s.agent_id = Some(row.agent_id);
    s.agent_name = row.agent_name;
    s.agent_status = row.agent_status;
    s.errors_today = row.errors_today;
    s.last_sync_at = row.last_sync_at;
    s.last_change = row.last_change;
    s.last_change_at = row.last_change_at;
    s.token_hint = row.token_hint;
    s.token_created_at = row.token_created_at;
    s.errors = crate::timing::db(
        sqlx::query_as::<_, ErrorView>(
            "SELECT at, method, path, status, scim_type, detail FROM scim_error
              WHERE provider_id = $1 AND site_id = $2 ORDER BY id DESC LIMIT 5",
        )
        .bind(provider)
        .bind(site)
        .fetch_all(&state.db),
    )
    .await?;
    Ok(s)
}

/// `GET /api/v1/auth/providers/{id}/scim`.
pub async fn get_status(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Status>> {
    me.require(permissions::SETTINGS_CHANGE)?;
    oidc::load_provider(&state.db, id).await?;
    Ok(Json(status(&state, id).await?))
}

/// `POST /api/v1/auth/providers/{id}/scim/token`: a new token for this site; the one before
/// stops working. Shown once.
pub async fn make_token(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    me.require(permissions::SETTINGS_CHANGE)?;
    if me.kind == PrincipalKind::Agent {
        return Err(crate::agents::tokens::people_only());
    }
    let provider = oidc::load_provider(&state.db, id).await?;
    let site = crate::sites::id(&state.db).await?;
    let mut tx = crate::timing::db(state.db.begin()).await?;
    let token = super::mint(&mut tx, id, &provider.name, site, Some(me.id))
        .await
        .map_err(ApiError::from)?;
    crate::auth::audit::record(
        &mut *tx,
        me.id,
        "scim.token.create",
        "oidc_provider",
        id,
        Some(json!({"hint": &token[token.len() - 4..]})),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "token": token,
            "endpoint": super::endpoint(&state).await,
            "notice": "This token is shown only now. Copy it into your identity provider before you leave this page.",
        })),
    ))
}

/// `POST /api/v1/auth/providers/{id}/scim/stop`: stops provisioning on this site. The live
/// token stops working; people already added, and their groups, stay. A new token starts it
/// again.
pub async fn stop(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    me.require(permissions::SETTINGS_CHANGE)?;
    if me.kind == PrincipalKind::Agent {
        return Err(crate::agents::tokens::people_only());
    }
    oidc::load_provider(&state.db, id).await?;
    let site = crate::sites::id(&state.db).await?;
    let mut tx = crate::timing::db(state.db.begin()).await?;
    let n = crate::timing::db(
        sqlx::query(
            "UPDATE scim_token SET revoked_at = now()
              WHERE provider_id = $1 AND site_id = $2 AND revoked_at IS NULL",
        )
        .bind(id)
        .bind(site)
        .execute(&mut *tx),
    )
    .await?
    .rows_affected();
    if n > 0 {
        crate::auth::audit::record(&mut *tx, me.id, "scim.stop", "oidc_provider", id, None).await?;
    }
    crate::timing::db(tx.commit()).await?;
    Ok(Json(json!({"stopped": n > 0})))
}

// ---- Routes and operations --------------------------------------------------------------------

use crate::manifest::{Auth, Kind, Route, Routes};
use crate::mcp::registry::{Effect, Op, obj, uuid};

const PROVIDER: &[(&str, &str)] = &[("id", crate::auth::dev::LOADTEST_PROVIDER_ID_STR)];

pub fn routes(r: Routes) -> Routes {
    use axum::routing::{get, post};
    r.add(
        Route {
            path: "/api/v1/auth/providers/{id}/scim",
            params: PROVIDER,
            auth: Auth::Admin,
            kind: Kind::Json,
            ..Route::GET
        },
        get(get_status),
    )
    .add(
        Route {
            path: "/api/v1/auth/providers/{id}/scim/token",
            params: PROVIDER,
            auth: Auth::Admin,
            kind: Kind::Json,
            expect_status: 201,
            load_test: false, // makes a token, which stops the one before
            ..Route::POST
        },
        post(make_token),
    )
    .add(
        Route {
            path: "/api/v1/auth/providers/{id}/scim/stop",
            params: PROVIDER,
            auth: Auth::Admin,
            kind: Kind::Json,
            expect_status: 200,
            load_test: false, // stops provisioning
            ..Route::POST
        },
        post(stop),
    )
}

pub const OPS: &[Op] = &[
    Op {
        name: "auth.providers.scim.get",
        title: "Get provisioning status",
        description: "A sign-on provider's SCIM provisioning on this site: the endpoint address, the token's last four characters, the last sync and recent errors.",
        path: "/api/v1/auth/providers/{id}/scim",
        permission: Some(permissions::SETTINGS_CHANGE),
        input: || {
            obj(
                json!({"id": uuid("The single sign-on provider's id")}),
                &["id"],
            )
        },
        ..Op::GET
    },
    Op {
        name: "auth.providers.scim.token",
        title: "Make a provisioning token",
        description: "Makes a new SCIM token for this site; the one before stops working. Only a person can do this.",
        path: "/api/v1/auth/providers/{id}/scim/token",
        permission: Some(permissions::SETTINGS_CHANGE),
        people_only: true,
        input: || {
            obj(
                json!({"id": uuid("The single sign-on provider's id")}),
                &["id"],
            )
        },
        ..Op::write(Effect::Admin, "create")
    },
    Op {
        name: "auth.providers.scim.stop",
        title: "Stop provisioning",
        description: "Stops SCIM provisioning on this site: the token stops working. People already added stay. Only a person can do this.",
        path: "/api/v1/auth/providers/{id}/scim/stop",
        permission: Some(permissions::SETTINGS_CHANGE),
        people_only: true,
        input: || {
            obj(
                json!({"id": uuid("The single sign-on provider's id")}),
                &["id"],
            )
        },
        ..Op::write(Effect::Admin, "change")
    },
];
