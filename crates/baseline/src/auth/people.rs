//! People, roles, agents, invitations, access resets, and "me".
use super::{
    ApiError, ApiJson, ApiResult, CurrentPrincipal, Email, crypto, oidc, passkey, password,
    permissions as perm,
    session::{self, ClientInfo},
    throttle,
};
use crate::AppState;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

/// The role seeded by migration 0100: every permission.
pub const ADMIN_ROLE_ID: Uuid = Uuid::from_u128(0x01938a00_0000_7000_8000_000000000001);

/// SQL: whether the person whose id is `col` shows on this site (`crate::sites`): they hold a
/// role here, or no role on any site (just invited without one, or every role taken away).
/// `$n` is bound to [`crate::sites::current`]. Anyone else's id answers 404 here.
pub fn here_sql(col: &str, n: u8) -> String {
    format!(
        "(EXISTS (SELECT 1 FROM principal_role hpr WHERE hpr.principal_id = {col}
                     AND hpr.site_id IS NOT DISTINCT FROM COALESCE(${n}::uuid, site_only()))
          OR NOT EXISTS (SELECT 1 FROM principal_role hpr WHERE hpr.principal_id = {col}))"
    )
}

/// Whether the person `id` exists and shows on this site ([`here_sql`]).
pub async fn shows_here<'e>(db: impl sqlx::PgExecutor<'e>, id: Uuid) -> sqlx::Result<bool> {
    crate::timing::db(
        sqlx::query_scalar(&format!(
            "SELECT EXISTS (SELECT 1 FROM person pe WHERE pe.id = $1 AND {})",
            here_sql("pe.id", 2)
        ))
        .bind(id)
        .bind(crate::sites::current())
        .fetch_one(db),
    )
    .await
}

/// [`shows_here`] as the API's 404.
async fn person_here(state: &AppState, id: Uuid) -> ApiResult<()> {
    if shows_here(&state.db, id).await? {
        Ok(())
    } else {
        Err(ApiError::not_found("That person"))
    }
}

/// A person gives only what they hold: refuses unless `me` has every permission in each of
/// `role_ids` (`admin::people::roles::can_give`, the rule the screens use to offer roles).
/// Without this, anyone who may manage people or connect agents could hand out the
/// administrator role, to themselves included.
pub async fn may_give(
    conn: &mut PgConnection,
    me: &CurrentPrincipal,
    role_ids: &[Uuid],
) -> ApiResult<()> {
    if role_ids.is_empty() || me.permissions.iter().any(|p| p == "*") {
        return Ok(());
    }
    let roles: Vec<(String, Vec<String>)> = crate::timing::db(
        sqlx::query_as("SELECT name, permissions FROM role WHERE id = ANY($1) ORDER BY name")
            .bind(role_ids)
            .fetch_all(&mut *conn),
    )
    .await?;
    match roles
        .iter()
        .find(|(_, perms)| !crate::admin::people::roles::can_give(me, perms))
    {
        None => Ok(()),
        Some((name, _)) => Err(role_too_broad(name)),
    }
}

fn role_too_broad(name: &str) -> ApiError {
    ApiError::forbidden(
        "role_too_broad",
        format!("You can't give or change the role {name}: it has permissions you don't have."),
    )
}

/// Refuses unless `me` holds every permission `principal` (a person or an agent) holds on
/// this site. Changing someone's email, resetting their second step or making a token for an
/// agent is a way to act as them, so it is only for those who could already do all they can.
/// An install administrator or emergency-access holder counts as holding everything.
pub async fn may_act_for(
    conn: &mut PgConnection,
    me: &CurrentPrincipal,
    principal: Uuid,
) -> ApiResult<()> {
    if me.id == principal || me.permissions.iter().any(|p| p == "*") {
        return Ok(());
    }
    let (perms, owner): (Vec<String>, bool) = crate::timing::db(
        sqlx::query_as(
            "SELECT COALESCE((SELECT array_agg(DISTINCT perm)
                                FROM principal_role pr
                                JOIN role r ON r.id = pr.role_id
                                CROSS JOIN LATERAL unnest(r.permissions) AS perm
                               WHERE pr.principal_id = $1
                                 AND pr.site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())),
                             '{}'),
                    COALESCE((SELECT install_admin OR emergency_access FROM person WHERE id = $1),
                             false)",
        )
        .bind(principal)
        .bind(crate::sites::current())
        .fetch_one(&mut *conn),
    )
    .await?;
    if owner || !crate::admin::people::roles::can_give(me, &perms) {
        return Err(ApiError::forbidden(
            "outranks_you",
            "They can do things you can't, so you can't change their account or act for them. Ask an administrator.",
        ));
    }
    Ok(())
}

/// Changing a person's account (not their roles here) changes it on every site: install
/// administrators only once there are several sites.
async fn account_change(state: &AppState, me: &CurrentPrincipal) -> ApiResult<()> {
    if crate::sites::may_change_shared(&state.db, me.id).await? {
        Ok(())
    } else {
        Err(crate::sites::shared_forbidden())
    }
}

fn normalize_email(e: &str) -> ApiResult<String> {
    let e = e.trim().to_lowercase();
    let ok = e
        .split_once('@')
        .is_some_and(|(l, d)| !l.is_empty() && d.contains('.') && !d.starts_with('.'))
        && !e.contains(char::is_whitespace)
        && e.len() <= 254;
    if ok {
        Ok(e)
    } else {
        Err(ApiError::bad_request(
            "invalid_email",
            "Enter an email address, like name@example.org.",
        ))
    }
}

pub async fn create_person(
    conn: &mut PgConnection,
    name: &str,
    email: &str,
    status: &str,
) -> ApiResult<Uuid> {
    let id = Uuid::now_v7();
    crate::timing::db(
        sqlx::query!("INSERT INTO principal (id, kind) VALUES ($1, 'person')", id)
            .execute(&mut *conn),
    )
    .await?;
    crate::timing::db(
        sqlx::query!(
            "INSERT INTO person (id, name, email, status) VALUES ($1, $2, $3, $4)",
            id,
            name.trim(),
            email,
            status
        )
        .execute(&mut *conn),
    )
    .await
    .map_err(|e| match ApiError::from(e) {
        e if e.code == "already_exists" => {
            ApiError::conflict("email_taken", format!("Someone already uses {email}."))
        }
        e => e,
    })?;
    Ok(id)
}

#[derive(Deserialize, Serialize, Clone, Debug)]
pub struct RoleGrantInput {
    pub role_id: Uuid,
    #[serde(default)]
    pub departments: Vec<String>,
}

async fn set_manual_roles(
    conn: &mut PgConnection,
    principal_id: Uuid,
    roles: &[RoleGrantInput],
) -> ApiResult<()> {
    // Roles on this site only (`crate::sites`); other sites keep theirs.
    let site = crate::sites::current();
    crate::timing::db(
        sqlx::query(
            "DELETE FROM principal_role WHERE principal_id = $1 AND source = 'manual'
                AND site_id IS NOT DISTINCT FROM COALESCE($2, site_only())",
        )
        .bind(principal_id)
        .bind(site)
        .execute(&mut *conn),
    )
    .await?;
    for r in roles {
        let departments: Vec<String> = r
            .departments
            .iter()
            .map(|d| d.trim().to_string())
            .filter(|d| !d.is_empty())
            .collect();
        // A hand-given role takes over an SSO one for the same role.
        crate::timing::db(
            sqlx::query(
                "INSERT INTO principal_role (principal_id, role_id, source, departments, site_id)
             VALUES ($1, $2, 'manual', $3, COALESCE($4, site_only()))
             ON CONFLICT (principal_id, role_id, site_id) DO UPDATE
               SET source = 'manual', provider_id = NULL, departments = EXCLUDED.departments",
            )
            .bind(principal_id)
            .bind(r.role_id)
            .bind(&departments)
            .bind(site)
            .execute(&mut *conn),
        )
        .await?;
    }
    Ok(())
}

#[derive(Serialize, sqlx::FromRow)]
pub struct GrantView {
    pub role_id: Uuid,
    pub slug: String,
    pub name: String,
    /// `manual` or `sso` ("From single sign-on": change it in role mapping).
    pub source: String,
    pub departments: Vec<String>,
}

async fn grants(state: &AppState, principal_id: Uuid) -> ApiResult<Vec<GrantView>> {
    Ok(crate::timing::db(
        sqlx::query_as::<_, GrantView>(
            "SELECT r.id AS role_id, r.slug, r.name, pr.source, pr.departments
         FROM principal_role pr JOIN role r ON r.id = pr.role_id
         WHERE pr.principal_id = $1 AND pr.site_id IS NOT DISTINCT FROM COALESCE($2, site_only())
         ORDER BY r.name",
        )
        .bind(principal_id)
        .bind(crate::sites::current())
        .fetch_all(&state.db),
    )
    .await?)
}

// ---- Me (H04) ---------------------------------------------------------------

/// `GET /api/v1/auth/me`.
pub async fn me(State(state): State<AppState>, me: CurrentPrincipal) -> ApiResult<Json<Value>> {
    let methods = crate::timing::db(sqlx::query!(
        r#"SELECT (pe.password_hash IS NOT NULL) AS "password!",
                  EXISTS(SELECT 1 FROM totp t WHERE t.person_id = pe.id) AS "totp!",
                  (SELECT count(*) FROM recovery_code rc WHERE rc.person_id = pe.id AND rc.used_at IS NULL) AS "recovery_codes_left!",
                  p.name AS "sso_provider?", pe.emergency_access
           FROM person pe LEFT JOIN oidc_provider p ON p.id = pe.sso_provider_id
           WHERE pe.id = $1"#,
        me.id
    )
    .fetch_optional(&state.db))
    .await?;
    let passkeys = passkey::views(&state, me.id).await?;
    Ok(Json(json!({
        "principal": me,
        "roles": grants(&state, me.id).await?,
        "sign_in": methods.map(|m| json!({
            "password": m.password,
            "totp": m.totp,
            "recovery_codes_left": m.recovery_codes_left,
            "sso_provider": m.sso_provider,
            "emergency_access": m.emergency_access,
            "passkeys": passkeys,
        })),
    })))
}

#[derive(Deserialize)]
pub struct MeInput {
    pub name: Option<String>,
    pub email: Option<String>,
}

/// `PATCH /api/v1/auth/me {name?, email?}`. Email is fixed for SSO accounts.
pub async fn update_me(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    ApiJson(input): ApiJson<MeInput>,
) -> ApiResult<StatusCode> {
    let email = input.email.as_deref().map(normalize_email).transpose()?;
    if let Some(e) = &email {
        let sso = crate::timing::db(
            sqlx::query_scalar!(
                r#"SELECT (sso_subject IS NOT NULL) AS "s!" FROM person WHERE id = $1"#,
                me.id
            )
            .fetch_optional(&state.db),
        )
        .await?
        .ok_or_else(|| ApiError::forbidden("not_a_person", "Only people have an email."))?;
        if sso && Some(e) != me.email.as_ref() {
            return Err(ApiError::forbidden(
                "managed_by_provider",
                "Your email comes from single sign-on. Change it there.",
            ));
        }
    }
    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    // Only write (and audit) a real change: saving an unchanged form costs one read.
    let changed = crate::timing::db(sqlx::query!(
        "UPDATE person SET name = COALESCE($2, name), email = COALESCE($3, email), updated_at = now()
         WHERE id = $1 AND (name, email) IS DISTINCT FROM (COALESCE($2, name), COALESCE($3, email))",
        me.id,
        name,
        email
    )
    .execute(&state.db))
    .await
    .map_err(|e| match ApiError::from(e) {
        e if e.code == "already_exists" => ApiError::conflict("email_taken", "Someone else uses that email."),
        e => e,
    })?
    .rows_affected();
    if changed == 0 {
        return Ok(StatusCode::NO_CONTENT);
    }
    super::audit::record(
        &state.db,
        me.id,
        "person.update",
        "person",
        me.id,
        Some(json!({"name": input.name, "email": email})),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- Sessions ----------------------------------------------------------------

/// `GET /api/v1/auth/sessions`: your sessions, this one marked `current`.
pub async fn my_sessions(
    State(state): State<AppState>,
    me: CurrentPrincipal,
) -> ApiResult<Json<Value>> {
    Ok(Json(
        json!({ "sessions": session::list(&state, me.id, Some(me.session_id)).await? }),
    ))
}

/// `DELETE /api/v1/auth/sessions/{id}`: sign one of your sessions out.
pub async fn revoke_my_session(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    let n = crate::timing::db(
        sqlx::query!(
            "DELETE FROM auth_session WHERE id = $1 AND principal_id = $2",
            id,
            me.id
        )
        .execute(&state.db),
    )
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::not_found("That session"));
    }
    super::audit::record(
        &state.db,
        me.id,
        "auth.session_revoke",
        "auth_session",
        id,
        None,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

fn signed_out(state: &AppState, count: u64) -> Response {
    let mut res = Json(json!({ "status": "signed_out", "sessions_ended": count })).into_response();
    res.headers_mut().append(
        header::SET_COOKIE,
        session::clear_session_cookie(&state.auth.config),
    );
    res
}

/// `POST /api/v1/auth/sign-out`.
pub async fn sign_out(
    State(state): State<AppState>,
    me: Option<CurrentPrincipal>,
) -> ApiResult<Response> {
    let mut n = 0;
    if let Some(me) = me {
        n = crate::timing::db(
            sqlx::query!("DELETE FROM auth_session WHERE id = $1", me.session_id)
                .execute(&state.db),
        )
        .await?
        .rows_affected();
        super::audit::record(&state.db, me.id, "auth.sign_out", "person", me.id, None).await?;
    }
    Ok(signed_out(&state, n))
}

/// `POST /api/v1/auth/sign-out-everywhere`: every session, this one included.
pub async fn sign_out_everywhere(
    State(state): State<AppState>,
    me: CurrentPrincipal,
) -> ApiResult<Response> {
    let n = session::revoke_all(&state, me.id).await?;
    super::audit::record(
        &state.db,
        me.id,
        "auth.sign_out_everywhere",
        "person",
        me.id,
        Some(json!({"sessions_ended": n})),
    )
    .await?;
    Ok(signed_out(&state, n))
}

// ---- People (P01, P02) ---------------------------------------------------------

#[derive(sqlx::FromRow)]
struct ListRow {
    id: Uuid,
    name: String,
    email: String,
    status: String,
    emergency_access: bool,
    last_sign_in_method: Option<String>,
    sso_provider: Option<String>,
    last_active_at: Option<chrono::DateTime<chrono::Utc>>,
    roles: Vec<String>,
    has_passkey: bool,
    total: i64,
}

#[derive(Deserialize)]
pub struct ListQuery {
    pub status: Option<String>,
    pub q: Option<String>,
    pub limit: Option<i64>,
    pub offset: Option<i64>,
}

/// `GET /api/v1/people?status=&q=&limit=&offset=`.
pub async fn list(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Query(q): Query<ListQuery>,
) -> ApiResult<Json<Value>> {
    me.require(perm::PEOPLE_VIEW)?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let offset = q.offset.unwrap_or(0).max(0);
    let search =
        q.q.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.replace(['%', '_'], "")));
    let rows = crate::timing::db(
        sqlx::query_as::<_, ListRow>(&format!(
            r#"SELECT pe.id, pe.name, pe.email, pe.status, pe.emergency_access, pe.last_sign_in_method,
                  op.name AS sso_provider,
                  GREATEST(pe.last_sign_in_at, (SELECT max(s.last_seen_at) FROM auth_session s WHERE s.principal_id = pe.id)) AS last_active_at,
                  COALESCE((SELECT array_agg(r.name ORDER BY r.name) FROM principal_role pr JOIN role r ON r.id = pr.role_id
                            WHERE pr.principal_id = pe.id
                              AND pr.site_id IS NOT DISTINCT FROM COALESCE($5::uuid, site_only())), '{{}}') AS roles,
                  EXISTS(SELECT 1 FROM passkey k WHERE k.person_id = pe.id) AS has_passkey,
                  count(*) OVER () AS total
           FROM person pe LEFT JOIN oidc_provider op ON op.id = pe.sso_provider_id
           WHERE ($1::text IS NULL OR pe.status = $1)
             AND ($2::text IS NULL OR pe.name ILIKE $2 OR pe.email ILIKE $2)
             AND {}
           ORDER BY lower(pe.name), pe.email
           LIMIT $3 OFFSET $4"#,
            here_sql("pe.id", 5)
        ))
        .bind(&q.status)
        .bind(&search)
        .bind(limit)
        .bind(offset)
        .bind(crate::sites::current())
        .fetch_all(&state.db),
    )
    .await?;
    let total = rows.first().map(|r| r.total).unwrap_or(0);
    let people: Vec<Value> = rows
        .into_iter()
        .map(|r| {
            let method = match (
                &r.sso_provider,
                r.has_passkey,
                r.last_sign_in_method.as_deref(),
            ) {
                (Some(p), _, _) => p.clone(),
                (None, true, _) => "Passkey".into(),
                (None, false, Some("password")) => "Password".into(),
                _ => "Not set up".into(),
            };
            json!({
                "id": r.id, "name": r.name, "email": r.email, "status": r.status,
                "roles": r.roles, "last_active_at": r.last_active_at,
                "sign_in_method": method, "emergency_access": r.emergency_access,
            })
        })
        .collect();
    Ok(Json(json!({ "people": people, "total": total })))
}

/// `GET /api/v1/people/{id}`.
pub async fn get(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    if me.id != id {
        me.require(perm::PEOPLE_VIEW)?;
        person_here(&state, id).await?;
    }
    let p = crate::timing::db(sqlx::query!(
        r#"SELECT pe.id, pe.name, pe.email, pe.status, pe.emergency_access, pe.sso_groups,
                  pe.last_sign_in_at, pe.last_sign_in_method, pe.created_at,
                  op.id AS "provider_id?", op.name AS "provider_name?", op.vendor AS "provider_vendor?",
                  (pe.password_hash IS NOT NULL) AS "password!",
                  EXISTS(SELECT 1 FROM totp t WHERE t.person_id = pe.id) AS "totp!"
           FROM person pe LEFT JOIN oidc_provider op ON op.id = pe.sso_provider_id
           WHERE pe.id = $1"#,
        id
    )
    .fetch_optional(&state.db))
    .await?
    .ok_or_else(|| ApiError::not_found("That person"))?;
    let show_sessions = me.id == id || me.can(perm::PEOPLE_MANAGE);
    let sessions = if show_sessions {
        Some(session::list(&state, id, Some(me.session_id)).await?)
    } else {
        None
    };
    Ok(Json(json!({
        "id": p.id, "name": p.name, "email": p.email, "status": p.status,
        "emergency_access": p.emergency_access, "created_at": p.created_at,
        "roles": grants(&state, id).await?,
        "sign_in": {
            "provider": p.provider_id.map(|pid| json!({ "id": pid, "name": p.provider_name, "vendor": p.provider_vendor })),
            "groups": p.sso_groups,
            "last_sign_in_at": p.last_sign_in_at,
            "last_sign_in_method": p.last_sign_in_method,
            "password": p.password, "totp": p.totp,
            "passkeys": passkey::views(&state, id).await?,
        },
        "sessions": sessions,
    })))
}

#[derive(Deserialize)]
pub struct PersonInput {
    pub name: Option<String>,
    pub email: Option<String>,
    /// `active` or `suspended` ("Turn off account").
    pub status: Option<String>,
}

async fn emergency_holders(state: &AppState) -> ApiResult<i64> {
    Ok(crate::timing::db(
        sqlx::query_scalar!(
            r#"SELECT count(*) AS "n!" FROM person WHERE emergency_access AND status = 'active'"#
        )
        .fetch_one(&state.db),
    )
    .await?)
}

/// `PATCH /api/v1/people/{id}`. Turning an account off ends its sessions.
pub async fn update(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    ApiJson(input): ApiJson<PersonInput>,
) -> ApiResult<StatusCode> {
    me.require(perm::PEOPLE_MANAGE)?;
    person_here(&state, id).await?;
    let email = input.email.as_deref().map(normalize_email).transpose()?;
    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    // The account is every site's: a real change to it is the install's to make. Saving the
    // person page unchanged (it posts name and email with every role change) is not one.
    let changes: bool = crate::timing::db(
        sqlx::query_scalar(
            "SELECT (name, email, status) IS DISTINCT FROM
                    (COALESCE($2, name), COALESCE($3, email), COALESCE($4, status))
               FROM person WHERE id = $1",
        )
        .bind(id)
        .bind(name)
        .bind(&email)
        .bind(&input.status)
        .fetch_optional(&state.db),
    )
    .await?
    .unwrap_or(false);
    if changes {
        account_change(&state, &me).await?;
        // A new email is a way in (access reset goes to it): not for someone who outranks you.
        let mut c = crate::timing::db(state.db.acquire()).await?;
        may_act_for(&mut c, &me, id).await?;
    }
    if let Some(s) = &input.status {
        if s != "active" && s != "suspended" {
            return Err(ApiError::bad_request(
                "invalid_status",
                "Status is active or suspended.",
            ));
        }
        if s == "suspended" {
            if id == me.id {
                return Err(ApiError::conflict(
                    "cannot_suspend_self",
                    "You cannot turn off your own account.",
                ));
            }
            let holder = crate::timing::db(
                sqlx::query_scalar!("SELECT emergency_access FROM person WHERE id = $1", id)
                    .fetch_optional(&state.db),
            )
            .await?
            .unwrap_or(false);
            if holder && emergency_holders(&state).await? <= 1 {
                return Err(ApiError::conflict(
                    "last_emergency_access",
                    "This is the only person with emergency access. Give it to someone else first.",
                ));
            }
        }
    }
    let n = crate::timing::db(
        sqlx::query!(
            "UPDATE person SET name = COALESCE($2, name), email = COALESCE($3, email),
            status = COALESCE($4, status), updated_at = now() WHERE id = $1",
            id,
            name,
            email,
            input.status
        )
        .execute(&state.db),
    )
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::not_found("That person"));
    }
    if input.status.as_deref() == Some("suspended") {
        session::revoke_all(&state, id).await?;
    }
    super::audit::record(
        &state.db,
        me.id,
        "person.update",
        "person",
        id,
        Some(json!({"name": input.name, "email": email, "status": input.status})),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct RolesInput {
    pub roles: Vec<RoleGrantInput>,
}

/// `PUT /api/v1/people/{id}/roles {roles: [{role_id, departments}]}`.
/// Replaces hand-given roles; roles from single sign-on stay.
pub async fn set_roles(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    ApiJson(input): ApiJson<RolesInput>,
) -> ApiResult<Json<Value>> {
    me.require(perm::PEOPLE_MANAGE)?;
    let mut tx = crate::timing::db(state.db.begin()).await?;
    // A person who shows here, or an agent of this site.
    let exists: bool = crate::timing::db(
        sqlx::query_scalar(&format!(
            "SELECT EXISTS (SELECT 1 FROM person pe WHERE pe.id = $1 AND {})
                 OR EXISTS (SELECT 1 FROM agent a WHERE a.id = $1
                              AND a.site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only()))",
            here_sql("pe.id", 2)
        ))
        .bind(id)
        .bind(crate::sites::current())
        .fetch_one(&mut *tx),
    )
    .await?;
    if !exists {
        return Err(ApiError::not_found("That person or agent"));
    }
    // Only the roles this changes (given or taken away) need to be the caller's to give.
    let before: Vec<Uuid> = crate::timing::db(
        sqlx::query_scalar(
            "SELECT role_id FROM principal_role WHERE principal_id = $1 AND source = 'manual'
                AND site_id IS NOT DISTINCT FROM COALESCE($2, site_only())",
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_all(&mut *tx),
    )
    .await?;
    let after: Vec<Uuid> = input.roles.iter().map(|r| r.role_id).collect();
    let changed: Vec<Uuid> = before
        .iter()
        .filter(|r| !after.contains(r))
        .chain(after.iter().filter(|r| !before.contains(r)))
        .copied()
        .collect();
    may_give(&mut tx, &me, &changed).await?;
    let had_admin = site_has_administrator(&mut tx).await?;
    set_manual_roles(&mut tx, id, &input.roles).await?;
    if had_admin && !site_has_administrator(&mut tx).await? {
        return Err(ApiError::conflict(
            "last_administrator",
            "This is the site's only administrator. Make someone else an administrator first.",
        ));
    }
    super::audit::record(
        &mut *tx,
        me.id,
        "person.roles",
        "principal",
        id,
        Some(json!({"roles": input.roles})),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    Ok(Json(json!({ "roles": grants(&state, id).await? })))
}

/// Whether a person who is not turned off holds every permission (`*`) on this site.
async fn site_has_administrator(conn: &mut PgConnection) -> ApiResult<bool> {
    Ok(crate::timing::db(
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM principal_role pr
                              JOIN role r ON r.id = pr.role_id
                              JOIN person pe ON pe.id = pr.principal_id
                             WHERE '*' = ANY(r.permissions) AND pe.status <> 'suspended'
                               AND pr.site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only()))",
        )
        .bind(crate::sites::current())
        .fetch_one(&mut *conn),
    )
    .await?)
}

#[derive(Deserialize)]
pub struct EmergencyInput {
    pub enabled: bool,
}

/// `PUT /api/v1/people/{id}/emergency-access {enabled}` (T12). Someone must keep it.
pub async fn set_emergency_access(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    ApiJson(input): ApiJson<EmergencyInput>,
) -> ApiResult<StatusCode> {
    me.require(perm::SETTINGS_CHANGE)?;
    person_here(&state, id).await?;
    account_change(&state, &me).await?;
    if !input.enabled && emergency_holders(&state).await? <= 1 {
        let holder = crate::timing::db(
            sqlx::query_scalar!("SELECT emergency_access FROM person WHERE id = $1", id)
                .fetch_optional(&state.db),
        )
        .await?
        .unwrap_or(false);
        if holder {
            return Err(ApiError::conflict(
                "last_emergency_access",
                "Keep at least one person with emergency access, so nobody is locked out if the provider is down.",
            ));
        }
    }
    let n = crate::timing::db(
        sqlx::query!(
            "UPDATE person SET emergency_access = $2, updated_at = now() WHERE id = $1",
            id,
            input.enabled
        )
        .execute(&state.db),
    )
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::not_found("That person"));
    }
    super::audit::record(
        &state.db,
        me.id,
        "person.emergency_access",
        "person",
        id,
        Some(json!({"enabled": input.enabled})),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /api/v1/people/{id}/sessions`.
pub async fn person_sessions(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    if me.id != id {
        me.require(perm::PEOPLE_MANAGE)?;
        person_here(&state, id).await?;
    }
    Ok(Json(
        json!({ "sessions": session::list(&state, id, Some(me.session_id)).await? }),
    ))
}

/// `DELETE /api/v1/people/{id}/sessions/{session_id}` (P02 "Sign out").
pub async fn revoke_person_session(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path((id, sid)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    if me.id != id {
        me.require(perm::PEOPLE_MANAGE)?;
        person_here(&state, id).await?;
        account_change(&state, &me).await?;
    }
    let n = crate::timing::db(
        sqlx::query!(
            "DELETE FROM auth_session WHERE id = $1 AND principal_id = $2",
            sid,
            id
        )
        .execute(&state.db),
    )
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::not_found("That session"));
    }
    super::audit::record(
        &state.db,
        me.id,
        "auth.session_revoke",
        "auth_session",
        sid,
        None,
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/people/{id}/sign-out-everywhere`.
pub async fn person_sign_out_everywhere(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<Json<Value>> {
    me.require(perm::PEOPLE_MANAGE)?;
    person_here(&state, id).await?;
    account_change(&state, &me).await?;
    let n = session::revoke_all(&state, id).await?;
    super::audit::record(
        &state.db,
        me.id,
        "auth.sign_out_everywhere",
        "person",
        id,
        Some(json!({"sessions_ended": n})),
    )
    .await?;
    Ok(Json(json!({ "sessions_ended": n })))
}

/// `POST /api/v1/people/{id}/reset-second-step`: for a lost phone with no
/// recovery codes. They set up a new app at their next password sign-in.
pub async fn reset_second_step(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    me.require(perm::PEOPLE_MANAGE)?;
    person_here(&state, id).await?;
    account_change(&state, &me).await?;
    let mut tx = crate::timing::db(state.db.begin()).await?;
    may_act_for(&mut tx, &me, id).await?;
    crate::timing::db(sqlx::query!("DELETE FROM totp WHERE person_id = $1", id).execute(&mut *tx))
        .await?;
    crate::timing::db(
        sqlx::query!("DELETE FROM recovery_code WHERE person_id = $1", id).execute(&mut *tx),
    )
    .await?;
    crate::timing::db(
        sqlx::query!("DELETE FROM auth_session WHERE principal_id = $1", id).execute(&mut *tx),
    )
    .await?;
    super::audit::record(
        &mut *tx,
        me.id,
        "person.second_step_reset",
        "person",
        id,
        None,
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- Invitations (P03, G04) -------------------------------------------------

#[derive(Deserialize)]
pub struct InviteInput {
    pub email: String,
    pub name: Option<String>,
    #[serde(default)]
    pub roles: Vec<RoleGrantInput>,
    /// A personal note at the top of the email (P03).
    #[serde(default)]
    pub note: Option<String>,
}

/// Create (or re-issue) an invitation and mail it. Returns (person, token).
pub async fn invite(
    state: &AppState,
    invited_by: Option<&CurrentPrincipal>,
    input: &InviteInput,
) -> ApiResult<(Uuid, String, chrono::DateTime<chrono::Utc>)> {
    let email = normalize_email(&input.email)?;
    let mut tx = crate::timing::db(state.db.begin()).await?;
    let existing = crate::timing::db(
        sqlx::query!(
            "SELECT id, status FROM person WHERE lower(email) = $1 FOR UPDATE",
            email
        )
        .fetch_optional(&mut *tx),
    )
    .await?;
    let person_id = match existing {
        Some(p) if p.status != "invited" => {
            return Err(ApiError::conflict(
                "already_member",
                format!("{email} already has an account."),
            ));
        }
        Some(p) => p.id,
        None => {
            create_person(
                &mut tx,
                input.name.as_deref().unwrap_or(""),
                &email,
                "invited",
            )
            .await?
        }
    };
    if !input.roles.is_empty() {
        if let Some(by) = invited_by {
            let ids: Vec<Uuid> = input.roles.iter().map(|r| r.role_id).collect();
            may_give(&mut tx, by, &ids).await?;
        }
        set_manual_roles(&mut tx, person_id, &input.roles).await?;
    }
    // A new invitation replaces any earlier one.
    crate::timing::db(
        sqlx::query!(
            "DELETE FROM invitation WHERE person_id = $1 AND accepted_at IS NULL",
            person_id
        )
        .execute(&mut *tx),
    )
    .await?;
    let token = crypto::random_token();
    let expires = chrono::Utc::now() + state.auth.config.invitation_ttl;
    crate::timing::db(sqlx::query!(
        "INSERT INTO invitation (id, person_id, token_hash, invited_by, expires_at) VALUES ($1, $2, $3, $4, $5)",
        Uuid::now_v7(),
        person_id,
        crypto::hash_token(&token),
        invited_by.map(|p| p.id),
        expires
    )
    .execute(&mut *tx))
    .await?;
    super::audit::record(
        &mut *tx,
        invited_by.map(|p| p.id).unwrap_or(person_id),
        "person.invite",
        "person",
        person_id,
        Some(json!({"email": email})),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    let site = &state.auth.config.site_name;
    let link = format!("{}/invite/{token}", state.auth.config.base());
    let who = invited_by
        .map(|p| p.name.as_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("An administrator");
    let note = input
        .note
        .as_deref()
        .map(str::trim)
        .filter(|n| !n.is_empty())
        .map(|n| format!("{n}\n\n"))
        .unwrap_or_default();
    // "Dec 11, 2026" on the site's clock.
    let expires_day = {
        use crate::admin::content::fmt;
        fmt::local(expires, &fmt::tz(&fmt::site_zone_name()))
            .format("%b %-d, %Y")
            .to_string()
    };
    let (subject, text) = super::templates::render(
        &state.db,
        "invitation",
        &[
            ("inviter", who),
            ("site", site),
            ("link", &link),
            ("expires", &expires_day),
            ("note", &note),
        ],
    )
    .await;
    let mail = Email {
        to: email.clone(),
        subject,
        text,
    };
    if let Err(e) = state.auth.mailer.send(mail).await {
        tracing::error!(error = %e, "could not send invitation");
        return Err(ApiError::unavailable(
            "mail_failed",
            "The invitation was saved, but the email could not be sent. Check the mail settings and send it again.",
        ));
    }
    Ok((person_id, token, expires))
}

/// `POST /api/v1/people/invitations {email, name?, roles}`.
pub async fn create_invitation(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    ApiJson(input): ApiJson<InviteInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    me.require(perm::PEOPLE_INVITE)?;
    if !input.roles.is_empty() {
        me.require(perm::PEOPLE_MANAGE)?;
    }
    let (person_id, _, expires) = invite(&state, Some(&me), &input).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "person_id": person_id, "expires_at": expires })),
    ))
}

struct LiveInvitation {
    id: Uuid,
    person_id: Uuid,
    email: String,
    name: String,
    invited_by: Option<String>,
    expires_at: chrono::DateTime<chrono::Utc>,
}

async fn live_invitation(state: &AppState, token: &str) -> ApiResult<LiveInvitation> {
    crate::timing::db(
        sqlx::query_as!(
            LiveInvitation,
            r#"SELECT i.id, i.person_id, pe.email, pe.name, by_p.name AS "invited_by?", i.expires_at
           FROM invitation i
           JOIN person pe ON pe.id = i.person_id
           LEFT JOIN person by_p ON by_p.id = i.invited_by
           WHERE i.token_hash = $1 AND i.accepted_at IS NULL AND i.expires_at > now()
             AND pe.status = 'invited'"#,
            crypto::hash_token(token)
        )
        .fetch_optional(&state.db),
    )
    .await?
    .ok_or_else(|| {
        ApiError::new(
            StatusCode::GONE,
            "invitation_invalid",
            "This invitation has expired or was already used. Ask for a new one.",
        )
    })
}

/// `GET /api/v1/auth/invitations/{token}`: what G04 shows.
pub async fn show_invitation(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> ApiResult<Json<Value>> {
    let inv = live_invitation(&state, &token).await?;
    let roles = crate::timing::db(
        sqlx::query!(
            "SELECT r.name, r.description FROM principal_role pr JOIN role r ON r.id = pr.role_id
         WHERE pr.principal_id = $1 ORDER BY r.name",
            inv.person_id
        )
        .fetch_all(&state.db),
    )
    .await?;
    let sso = oidc::provider_for_email(&state.db, &inv.email).await?;
    let methods: Vec<&str> = match &sso {
        Some(p) if p.sso_only => vec!["sso"],
        Some(_) => vec!["sso", "passkey", "password"],
        None => vec!["passkey", "password"],
    };
    Ok(Json(json!({
        "email": inv.email,
        "name": inv.name,
        "invited_by": inv.invited_by,
        "site_name": state.auth.config.site_name,
        "roles": roles.into_iter().map(|r| json!({ "name": r.name, "description": r.description })).collect::<Vec<_>>(),
        "expires_at": inv.expires_at,
        "methods": methods,
        "provider": sso.map(|p| json!({ "id": p.id, "name": p.name, "vendor": p.vendor })),
        "password_min_length": password::MIN_LEN,
    })))
}

/// Mark an invitation accepted and the person active. Inside the caller's transaction.
pub async fn accept_invitation_tx(
    conn: &mut PgConnection,
    invitation_id: Uuid,
    person_id: Uuid,
    name: Option<&str>,
) -> ApiResult<()> {
    let n = crate::timing::db(
        sqlx::query!(
            "UPDATE invitation SET accepted_at = now()
         WHERE id = $1 AND person_id = $2 AND accepted_at IS NULL AND expires_at > now()",
            invitation_id,
            person_id
        )
        .execute(&mut *conn),
    )
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::new(
            StatusCode::GONE,
            "invitation_invalid",
            "This invitation has expired or was already used. Ask for a new one.",
        ));
    }
    crate::timing::db(sqlx::query!(
        "UPDATE person SET status = 'active', name = COALESCE($2, name), updated_at = now() WHERE id = $1",
        person_id,
        name.map(str::trim).filter(|s| !s.is_empty())
    )
    .execute(&mut *conn))
    .await?;
    super::audit::record(
        &mut *conn,
        person_id,
        "invitation.accept",
        "person",
        person_id,
        None,
    )
    .await?;
    Ok(())
}

#[derive(Deserialize)]
pub struct AcceptInput {
    pub name: String,
    /// `passkey`, `password` or `sso`.
    pub method: String,
    pub password: Option<String>,
}

/// `POST /api/v1/auth/invitations/{token}/accept {name, method, password?}` (G04).
///
/// - `passkey`: answers `{next: "passkey", challenge, options}`; finish with
///   `POST /api/v1/auth/passkeys/register/finish`, which signs in.
/// - `password`: saves it and answers `{next: "totp_setup", challenge}`.
/// - `sso`: answers `{next: "sso", redirect_url}`.
pub async fn accept_invitation(
    State(state): State<AppState>,
    Path(token): Path<String>,
    ApiJson(input): ApiJson<AcceptInput>,
) -> ApiResult<Json<Value>> {
    let inv = live_invitation(&state, &token).await?;
    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err(ApiError::bad_request("name_required", "Enter your name."));
    }
    let sso = oidc::provider_for_email(&state.db, &inv.email).await?;
    match input.method.as_str() {
        "sso" => {
            let p = sso.ok_or_else(|| {
                ApiError::bad_request("no_provider", "Your email domain has no single sign-on.")
            })?;
            crate::timing::db(
                sqlx::query!(
                    "UPDATE person SET name = $2, updated_at = now() WHERE id = $1",
                    inv.person_id,
                    name
                )
                .execute(&state.db),
            )
            .await?;
            let url = format!(
                "/api/v1/auth/oidc/{}/start?login_hint={}",
                p.id,
                url::form_urlencoded::byte_serialize(inv.email.as_bytes()).collect::<String>()
            );
            Ok(Json(json!({ "next": "sso", "redirect_url": url })))
        }
        "passkey" | "password" => {
            oidc::refuse_if_sso_only(&state.db, &inv.email).await?;
            if input.method == "passkey" {
                let mut v =
                    passkey::begin_registration(&state, inv.person_id, Some(inv.id), Some(name))
                        .await?;
                v["next"] = json!("passkey");
                return Ok(Json(v));
            }
            let pw = input.password.as_deref().unwrap_or("");
            password::check_new_password(pw)?;
            let h = password::hash(&state, pw).await?;
            let mut tx = crate::timing::db(state.db.begin()).await?;
            crate::timing::db(
                sqlx::query!(
                    "UPDATE person SET password_hash = $2 WHERE id = $1",
                    inv.person_id,
                    h
                )
                .execute(&mut *tx),
            )
            .await?;
            accept_invitation_tx(&mut tx, inv.id, inv.person_id, Some(&name)).await?;
            crate::timing::db(tx.commit()).await?;
            Ok(Json(password::next_step(&state, inv.person_id).await?))
        }
        _ => Err(ApiError::bad_request(
            "invalid_method",
            "Choose passkey, password or sso.",
        )),
    }
}

// ---- Access reset (G03) --------------------------------------------------------

#[derive(Deserialize)]
pub struct ResetRequestInput {
    pub email: String,
}

/// `POST /api/v1/auth/reset {email}`: always 202, so it does not reveal who has an account.
pub async fn request_reset(
    State(state): State<AppState>,
    client: ClientInfo,
    ApiJson(input): ApiJson<ResetRequestInput>,
) -> ApiResult<StatusCode> {
    let email = input.email.trim().to_lowercase();
    let key = format!("reset:{email}");
    // Five reset mails per account per window; every request counts.
    throttle::check(&state.db, &key, 5, state.auth.config.throttle_window).await?;
    throttle::check_both(&state, None, client.ip.as_deref()).await?;
    throttle::fail(&state.db, &key, state.auth.config.throttle_window).await?;
    // Every request counts against the address too, whoever it names: otherwise one address
    // could ask for a reset for every email it can think of.
    throttle::fail_both(&state, None, client.ip.as_deref()).await?;
    let person = crate::timing::db(
        sqlx::query!(
            "SELECT id FROM person WHERE lower(email) = $1 AND status = 'active'",
            email
        )
        .fetch_optional(&state.db),
    )
    .await?;
    let sso_only = oidc::provider_for_email(&state.db, &email)
        .await?
        .is_some_and(|p| p.sso_only);
    let Some(person) = person.filter(|_| !sso_only) else {
        return Ok(StatusCode::ACCEPTED);
    };
    let token = crypto::random_token();
    let ttl = state.auth.config.reset_ttl;
    crate::timing::db(sqlx::query!(
        "INSERT INTO access_reset (id, person_id, token_hash, expires_at) VALUES ($1, $2, $3, $4)",
        Uuid::now_v7(),
        person.id,
        crypto::hash_token(&token),
        chrono::Utc::now() + ttl
    )
    .execute(&state.db))
    .await?;
    let site = &state.auth.config.site_name;
    let link = format!("{}/reset/{token}", state.auth.config.base());
    let minutes = ttl.num_minutes().to_string();
    let (subject, text) = super::templates::render(
        &state.db,
        "reset",
        &[("site", site), ("link", &link), ("minutes", &minutes)],
    )
    .await;
    let mail = Email {
        to: email,
        subject,
        text,
    };
    if state.auth.config.smtp_url.is_some() {
        // Not waited for: talking to the mail server takes long enough to tell, from how
        // long the answer took, that the address has an account.
        let auth = state.auth.clone();
        tokio::spawn(async move {
            if let Err(e) = auth.mailer.send(mail).await {
                tracing::error!(error = %e, "could not send reset mail");
            }
        });
    } else if let Err(e) = state.auth.mailer.send(mail).await {
        tracing::error!(error = %e, "could not send reset mail");
    }
    Ok(StatusCode::ACCEPTED)
}

async fn live_reset(state: &AppState, token: &str) -> ApiResult<(Uuid, Uuid, String)> {
    let r = crate::timing::db(sqlx::query!(
        "SELECT r.id, r.person_id, pe.email FROM access_reset r JOIN person pe ON pe.id = r.person_id
         WHERE r.token_hash = $1 AND r.used_at IS NULL AND r.expires_at > now() AND pe.status = 'active'",
        crypto::hash_token(token)
    )
    .fetch_optional(&state.db))
    .await?
    .ok_or_else(|| {
        ApiError::new(
            StatusCode::GONE,
            "reset_invalid",
            "This link has expired or was already used. Ask for a new one.",
        )
    })?;
    Ok((r.id, r.person_id, r.email))
}

/// `GET /api/v1/auth/reset/{token}`.
pub async fn show_reset(
    State(state): State<AppState>,
    Path(token): Path<String>,
) -> ApiResult<Json<Value>> {
    let (_, person_id, email) = live_reset(&state, &token).await?;
    let has_totp = crate::timing::db(
        sqlx::query_scalar!(
            r#"SELECT EXISTS(SELECT 1 FROM totp WHERE person_id = $1) AS "e!""#,
            person_id
        )
        .fetch_one(&state.db),
    )
    .await?;
    Ok(Json(
        json!({ "email": email, "second_step": has_totp, "password_min_length": password::MIN_LEN }),
    ))
}

#[derive(Deserialize)]
pub struct ResetInput {
    pub password: String,
}

/// `POST /api/v1/auth/reset/{token} {password}`. Ends every session. The
/// second step still applies: a lost phone is what recovery codes are for.
pub async fn complete_reset(
    State(state): State<AppState>,
    Path(token): Path<String>,
    ApiJson(input): ApiJson<ResetInput>,
) -> ApiResult<Json<Value>> {
    let (reset_id, person_id, email) = live_reset(&state, &token).await?;
    oidc::refuse_if_sso_only(&state.db, &email).await?;
    password::check_new_password(&input.password)?;
    let h = password::hash(&state, &input.password).await?;
    let mut tx = crate::timing::db(state.db.begin()).await?;
    let n = crate::timing::db(
        sqlx::query!(
            "UPDATE access_reset SET used_at = now() WHERE id = $1 AND used_at IS NULL",
            reset_id
        )
        .execute(&mut *tx),
    )
    .await?
    .rows_affected();
    if n == 0 {
        return Err(ApiError::not_found("That reset link"));
    }
    crate::timing::db(
        sqlx::query!(
            "UPDATE person SET password_hash = $2, updated_at = now() WHERE id = $1",
            person_id,
            h
        )
        .execute(&mut *tx),
    )
    .await?;
    crate::timing::db(
        sqlx::query!(
            "DELETE FROM auth_session WHERE principal_id = $1",
            person_id
        )
        .execute(&mut *tx),
    )
    .await?;
    super::audit::record(
        &mut *tx,
        person_id,
        "password.reset",
        "person",
        person_id,
        None,
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    throttle::clear(&state.db, &throttle::account_key(&email)).await?;
    Ok(Json(password::next_step(&state, person_id).await?))
}

// ---- Roles (P04, P05) ---------------------------------------------------------

/// `GET /api/v1/people/roles`.
pub async fn list_roles(
    State(state): State<AppState>,
    me: CurrentPrincipal,
) -> ApiResult<Json<Value>> {
    me.require(perm::PEOPLE_VIEW)?;
    // Role definitions are the install's; who holds them is counted on this site.
    let rows = crate::timing::db(
        sqlx::query_as::<_, (Uuid, String, String, String, Vec<String>, i64, i64)>(
            "SELECT r.id, r.slug, r.name, r.description, r.permissions,
                    count(pr.principal_id) FILTER (WHERE p.kind = 'person'),
                    count(pr.principal_id) FILTER (WHERE p.kind = 'agent')
               FROM role r
               LEFT JOIN principal_role pr ON pr.role_id = r.id
                    AND pr.site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())
               LEFT JOIN principal p ON p.id = pr.principal_id
              GROUP BY r.id ORDER BY r.name",
        )
        .bind(crate::sites::current())
        .fetch_all(&state.db),
    )
    .await?;
    let roles: Vec<Value> = rows
        .into_iter()
        .map(
            |(id, slug, name, description, permissions, people, agents)| {
                json!({ "id": id, "slug": slug, "name": name, "description": description,
                         "permissions": permissions, "people": people, "agents": agents })
            },
        )
        .collect();
    Ok(Json(json!({ "roles": roles })))
}

/// `GET /api/v1/people/permissions`: the catalogue for P05.
pub async fn permission_catalogue(me: CurrentPrincipal) -> ApiResult<Json<Value>> {
    me.require(perm::PEOPLE_VIEW)?;
    let items: Vec<Value> = perm::CATALOGUE
        .iter()
        .map(|(group, key, label)| json!({ "group": group, "key": key, "label": label }))
        .collect();
    Ok(Json(json!({ "permissions": items })))
}

#[derive(Deserialize)]
pub struct RoleInput {
    pub slug: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    pub permissions: Option<Vec<String>>,
}

fn slugify(s: &str) -> String {
    let mut out = String::new();
    for c in s.trim().to_lowercase().chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    out.trim_matches('_').to_string()
}

fn clean_permissions(p: Vec<String>) -> Vec<String> {
    let mut out: Vec<String> = p
        .into_iter()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// `POST /api/v1/people/roles {name, slug?, description?, permissions}`.
pub async fn create_role(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    ApiJson(input): ApiJson<RoleInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    me.require(perm::SETTINGS_CHANGE)?;
    account_change(&state, &me).await?;
    let name = input
        .name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("name_required", "Give the role a name."))?;
    let slug = slugify(input.slug.as_deref().unwrap_or(name));
    if slug.is_empty() {
        return Err(ApiError::bad_request(
            "invalid_slug",
            "The machine name needs letters or numbers.",
        ));
    }
    let id = Uuid::now_v7();
    let permissions = clean_permissions(input.permissions.unwrap_or_default());
    // A role is made of permissions its maker holds: otherwise making one is a way to more.
    if !crate::admin::people::roles::can_give(&me, &permissions) {
        return Err(role_too_broad(name));
    }
    crate::timing::db(sqlx::query!(
        "INSERT INTO role (id, slug, name, description, permissions) VALUES ($1, $2, $3, $4, $5)",
        id,
        slug,
        name,
        input.description.unwrap_or_default(),
        &permissions
    )
    .execute(&state.db))
    .await?;
    super::audit::record(
        &state.db,
        me.id,
        "role.create",
        "role",
        id,
        Some(json!({"name": name, "slug": slug})),
    )
    .await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": id, "slug": slug, "name": name })),
    ))
}

/// `PATCH /api/v1/people/roles/{id}`.
pub async fn update_role(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
    ApiJson(input): ApiJson<RoleInput>,
) -> ApiResult<StatusCode> {
    me.require(perm::SETTINGS_CHANGE)?;
    account_change(&state, &me).await?;
    if id == ADMIN_ROLE_ID && input.permissions.is_some() {
        return Err(ApiError::conflict(
            "admin_role_fixed",
            "The administrator role always has every permission.",
        ));
    }
    let permissions = input.permissions.map(clean_permissions);
    if let Some(wanted) = &permissions {
        // Neither adding to a role nor taking from it, beyond what the caller holds.
        let (name, current): (String, Vec<String>) = crate::timing::db(
            sqlx::query_as("SELECT name, permissions FROM role WHERE id = $1")
                .bind(id)
                .fetch_optional(&state.db),
        )
        .await?
        .ok_or_else(|| ApiError::not_found("That role"))?;
        let changed: Vec<String> = wanted
            .iter()
            .filter(|p| !current.contains(p))
            .chain(current.iter().filter(|p| !wanted.contains(p)))
            .cloned()
            .collect();
        if !crate::admin::people::roles::can_give(&me, &changed) {
            return Err(role_too_broad(&name));
        }
    }
    let n =
        crate::timing::db(
            sqlx::query!(
        "UPDATE role SET name = COALESCE($2, name), description = COALESCE($3, description),
            permissions = COALESCE($4, permissions), updated_at = now() WHERE id = $1",
        id,
        input.name.as_deref().map(str::trim).filter(|s| !s.is_empty()),
        input.description,
        permissions.as_deref()
    )
            .execute(&state.db),
        )
        .await?
        .rows_affected();
    if n == 0 {
        return Err(ApiError::not_found("That role"));
    }
    super::audit::record(
        &state.db,
        me.id,
        "role.update",
        "role",
        id,
        Some(json!({"permissions": permissions})),
    )
    .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/v1/people/roles/{id}`.
pub async fn delete_role(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Path(id): Path<Uuid>,
) -> ApiResult<StatusCode> {
    me.require(perm::SETTINGS_CHANGE)?;
    account_change(&state, &me).await?;
    if id == ADMIN_ROLE_ID {
        return Err(ApiError::conflict(
            "admin_role_fixed",
            "The administrator role cannot be removed.",
        ));
    }
    let n =
        crate::timing::db(sqlx::query!("DELETE FROM role WHERE id = $1", id).execute(&state.db))
            .await?
            .rows_affected();
    if n == 0 {
        return Err(ApiError::not_found("That role"));
    }
    super::audit::record(&state.db, me.id, "role.delete", "role", id, None).await?;
    Ok(StatusCode::NO_CONTENT)
}

// ---- Agents (minimal) ----------------------------------------------------------

/// `GET /api/v1/people/agents`.
pub async fn list_agents(
    State(state): State<AppState>,
    me: CurrentPrincipal,
) -> ApiResult<Json<Value>> {
    me.require(perm::PEOPLE_VIEW)?;
    // This site's agents, with their roles here.
    let rows = crate::timing::db(
        sqlx::query_as::<_, (Uuid, String, String, chrono::DateTime<chrono::Utc>, Vec<String>)>(
            "SELECT a.id, a.name, a.status, a.created_at,
                    COALESCE((SELECT array_agg(r.name ORDER BY r.name) FROM principal_role pr JOIN role r ON r.id = pr.role_id
                              WHERE pr.principal_id = a.id
                                AND pr.site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())), '{}')
               FROM agent a
              WHERE a.site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())
              ORDER BY lower(a.name)",
        )
        .bind(crate::sites::current())
        .fetch_all(&state.db),
    )
    .await?;
    let agents: Vec<Value> = rows
        .into_iter()
        .map(|(id, name, status, created_at, roles)| json!({ "id": id, "name": name, "status": status, "roles": roles, "created_at": created_at }))
        .collect();
    Ok(Json(json!({ "agents": agents })))
}

#[derive(Deserialize)]
pub struct AgentInput {
    pub name: String,
    #[serde(default)]
    pub roles: Vec<RoleGrantInput>,
}

/// `POST /api/v1/people/agents {name, roles}`. No tokens or MCP yet.
pub async fn create_agent(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    ApiJson(input): ApiJson<AgentInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    me.require(perm::AGENTS_CONNECT)?;
    let name = input.name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request(
            "name_required",
            "Give the agent a name.",
        ));
    }
    let id = Uuid::now_v7();
    let mut tx = crate::timing::db(state.db.begin()).await?;
    crate::timing::db(
        sqlx::query!("INSERT INTO principal (id, kind) VALUES ($1, 'agent')", id).execute(&mut *tx),
    )
    .await?;
    let site = crate::sites::id(&mut *tx).await?;
    crate::timing::db(
        sqlx::query("INSERT INTO agent (id, name, created_by, site_id) VALUES ($1, $2, $3, $4)")
            .bind(id)
            .bind(name)
            .bind(me.id)
            .bind(site)
            .execute(&mut *tx),
    )
    .await?;
    let ids: Vec<Uuid> = input.roles.iter().map(|r| r.role_id).collect();
    may_give(&mut tx, &me, &ids).await?;
    set_manual_roles(&mut tx, id, &input.roles).await?;
    super::audit::record(
        &mut *tx,
        me.id,
        "agent.create",
        "agent",
        id,
        Some(json!({"name": name})),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id, "name": name }))))
}

// ---- Bootstrap ---------------------------------------------------------------

#[derive(Deserialize)]
pub struct BootstrapInput {
    pub name: String,
    pub email: String,
    /// The value of `BASELINE_INSTALL_TOKEN`, when the server has one.
    #[serde(default)]
    pub install_code: String,
}

/// What a missing or wrong install code is answered with (the installer shows it at the field).
pub const INSTALL_CODE_NEEDED: &str =
    "Enter the install code. It is the value of BASELINE_INSTALL_TOKEN in this server's settings.";

/// Create the install owner: an administrator with emergency access, invited.
/// For the installer (G05). Refuses once anyone exists, and, when the server has a
/// `BASELINE_INSTALL_TOKEN`, without it: every way to become the owner comes through here.
pub async fn create_owner(
    state: &AppState,
    name: &str,
    email: &str,
    install_code: &str,
) -> ApiResult<(Uuid, String)> {
    if !state.auth.config.install_code_matches(install_code) {
        tracing::warn!("install refused: wrong or missing install code");
        return Err(ApiError::forbidden("install_code", INSTALL_CODE_NEEDED));
    }
    let email = normalize_email(email)?;
    let mut tx = crate::timing::db(state.db.begin()).await?;
    // Serialise concurrent installers.
    crate::timing::db(sqlx::query!("SELECT pg_advisory_xact_lock(100100)").execute(&mut *tx))
        .await?;
    let any = crate::timing::db(
        sqlx::query_scalar!(r#"SELECT EXISTS(SELECT 1 FROM person) AS "e!""#).fetch_one(&mut *tx),
    )
    .await?;
    if any {
        return Err(ApiError::conflict(
            "already_installed",
            "This site already has people. Ask an administrator for an invitation.",
        ));
    }
    let id = create_person(&mut tx, name, &email, "invited").await?;
    crate::timing::db(
        // The install's owner administers every site (`crate::sites`).
        sqlx::query(
            "UPDATE person SET emergency_access = true, install_admin = true WHERE id = $1",
        )
        .bind(id)
        .execute(&mut *tx),
    )
    .await?;
    set_manual_roles(
        &mut tx,
        id,
        &[RoleGrantInput {
            role_id: ADMIN_ROLE_ID,
            departments: vec![],
        }],
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    let (_, token, _) = invite(
        state,
        None,
        &InviteInput {
            email,
            name: Some(name.to_string()),
            roles: vec![],
            note: None,
        },
    )
    .await?;
    Ok((id, token))
}

/// `POST /api/v1/auth/bootstrap {name, email, install_code}`: only while there are no people,
/// and only with the install code when the server has a `BASELINE_INSTALL_TOKEN` (403 without).
/// Answers the invitation link so the installer can continue straight to G04.
pub async fn bootstrap(
    State(state): State<AppState>,
    ApiJson(input): ApiJson<BootstrapInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let (id, token) = create_owner(&state, &input.name, &input.email, &input.install_code).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "person_id": id,
            "invitation_token": token,
            "invitation_url": format!("{}/invite/{token}", state.auth.config.base()),
        })),
    ))
}
