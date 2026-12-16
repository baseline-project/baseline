//! `CurrentPrincipal`: the extractor other modules use to know who is calling.
use super::{ApiError, ApiResult, crypto, session};
use crate::AppState;
use axum::{
    extract::{FromRef, FromRequestParts, OptionalFromRequestParts},
    http::request::Parts,
};
use serde::Serialize;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum PrincipalKind {
    Person,
    Agent,
}

/// The signed-in person or agent.
///
/// As an extractor it answers 401 JSON when there is no valid session; use
/// `Option<CurrentPrincipal>` where signed-out callers are fine.
/// One query per request: session, principal and permissions together.
#[derive(Clone, Debug, Serialize)]
pub struct CurrentPrincipal {
    pub id: Uuid,
    pub kind: PrincipalKind,
    pub name: String,
    pub email: Option<String>,
    pub session_id: Uuid,
    /// Union of the permissions of every role held.
    pub permissions: Vec<String>,
}

impl CurrentPrincipal {
    /// `*` grants everything; `area.*` grants everything in an area.
    pub fn can(&self, permission: &str) -> bool {
        self.permissions.iter().any(|p| {
            p == "*"
                || p == permission
                || p.strip_suffix(".*").is_some_and(|area| {
                    permission
                        .strip_prefix(area)
                        .is_some_and(|rest| rest.starts_with('.'))
                })
        })
    }

    /// `Err(403 JSON)` unless the principal has `permission`.
    pub fn require(&self, permission: &str) -> ApiResult<()> {
        require(self, permission)
    }
}

/// `Err(403 JSON)` unless `principal` has `permission`.
pub fn require(principal: &CurrentPrincipal, permission: &str) -> ApiResult<()> {
    if principal.can(permission) {
        Ok(())
    } else {
        Err(ApiError::forbidden(
            "missing_permission",
            format!("You do not have permission to do this ({permission})."),
        ))
    }
}

#[derive(sqlx::FromRow)]
struct SessionRow {
    session_id: Uuid,
    principal_id: Uuid,
    kind: String,
    stale: bool,
    name: String,
    email: Option<String>,
    status: String,
    permissions: Vec<String>,
    /// My account's Theme: light, dark or system (None: never chosen).
    theme: Option<String>,
}

async fn lookup(parts: &mut Parts, app: &AppState) -> ApiResult<Option<CurrentPrincipal>> {
    if let Some(p) = parts.extensions.get::<CurrentPrincipal>() {
        return Ok(Some(p.clone()));
    }
    let Some(token) = session::token_from_headers(&parts.headers, &app.auth.config) else {
        return Ok(None);
    };
    if token.starts_with(crate::agents::tokens::PREFIX) {
        // An agent is only ever let in by `crate::agents::gate`, which checks its policy,
        // limits and approvals and leaves the principal in the request (found above). A token
        // that reaches here went round the gate (sent as the session cookie, say): it is no one.
        return Ok(None);
    }
    let idle = app.auth.config.session_idle.num_seconds() as f64;
    // Permissions are the roles held on this request's site (`crate::sites`).
    let row: Option<SessionRow> = crate::timing::db(
        sqlx::query_as(
            "SELECT s.id AS session_id, s.principal_id, p.kind,
                    (s.last_seen_at < now() - interval '60 seconds') AS stale,
                    COALESCE(pe.name, a.name) AS name,
                    pe.email AS email,
                    COALESCE(pe.status, a.status) AS status,
                    COALESCE((SELECT array_agg(DISTINCT perm)
                              FROM principal_role pr
                              JOIN role r ON r.id = pr.role_id
                              CROSS JOIN LATERAL unnest(r.permissions) AS perm
                              WHERE pr.principal_id = s.principal_id
                                AND pr.site_id IS NOT DISTINCT FROM COALESCE($3, site_only())),
                             '{}') AS permissions,
                    (SELECT theme FROM account_preference WHERE person_id = s.principal_id) AS theme
             FROM auth_session s
             JOIN principal p ON p.id = s.principal_id
             LEFT JOIN person pe ON pe.id = s.principal_id
             LEFT JOIN agent a ON a.id = s.principal_id
             WHERE s.token_hash = $1
               AND s.expires_at > now()
               AND s.last_seen_at > now() - make_interval(secs => $2)",
        )
        .bind(crypto::hash_token(&token))
        .bind(idle)
        .bind(crate::sites::current())
        .fetch_optional(&app.db),
    )
    .await?;
    let Some(r) = row else { return Ok(None) };
    if r.status != "active" {
        return Ok(None);
    }
    if r.stale {
        // Idle expiry is measured from here. Written at most once a minute, by one request:
        // the others that found it stale skip it rather than queue on the row's lock.
        crate::timing::db(
            sqlx::query(
                "UPDATE auth_session SET last_seen_at = now()
                  WHERE id = (SELECT id FROM auth_session WHERE id = $1
                                 AND last_seen_at < now() - interval '60 seconds'
                                 FOR UPDATE SKIP LOCKED)",
            )
            .bind(r.session_id)
            .execute(&app.db),
        )
        .await?;
    }
    // The kit draws `data-theme` on this request's pages from it.
    baseline_ui::theme::set(baseline_ui::Theme::parse(r.theme.as_deref().unwrap_or("")));
    let p = CurrentPrincipal {
        id: r.principal_id,
        kind: if r.kind == "agent" {
            PrincipalKind::Agent
        } else {
            PrincipalKind::Person
        },
        name: r.name,
        email: r.email,
        session_id: r.session_id,
        permissions: r.permissions,
    };
    parts.extensions.insert(p.clone());
    Ok(Some(p))
}

impl<S> FromRequestParts<S> for CurrentPrincipal
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        lookup(parts, &AppState::from_ref(state))
            .await?
            .ok_or_else(ApiError::unauthorized)
    }
}

impl<S> OptionalFromRequestParts<S> for CurrentPrincipal
where
    AppState: FromRef<S>,
    S: Send + Sync,
{
    type Rejection = ApiError;

    async fn from_request_parts(
        parts: &mut Parts,
        state: &S,
    ) -> Result<Option<Self>, Self::Rejection> {
        lookup(parts, &AppState::from_ref(state)).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(perms: &[&str]) -> CurrentPrincipal {
        CurrentPrincipal {
            id: Uuid::nil(),
            kind: PrincipalKind::Person,
            name: String::new(),
            email: None,
            session_id: Uuid::nil(),
            permissions: perms.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn permission_matching() {
        assert!(p(&["*"]).can("people.view"));
        assert!(p(&["people.view"]).can("people.view"));
        assert!(!p(&["people.view"]).can("people.invite"));
        assert!(p(&["people.*"]).can("people.invite"));
        assert!(!p(&["people.*"]).can("peoplex.invite"));
        assert!(p(&[]).require("people.view").is_err());
    }
}
