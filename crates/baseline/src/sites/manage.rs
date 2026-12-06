//! Sites and their domains, as the switcher (H05), the Sites pages and the API see them.
use crate::auth::{ApiError, ApiResult, CurrentPrincipal, PrincipalKind, permissions};
use serde::Serialize;
use sqlx::PgPool;
use uuid::Uuid;

/// One site, with its address.
#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct SiteRow {
    pub id: Uuid,
    pub name: String,
    /// `https://parks.portalder.gov`.
    pub origin: String,
    /// The primary domain: `parks.portalder.gov`.
    pub host: String,
    pub time_zone: String,
}

const SITE_COLUMNS: &str = "s.id, s.name, s.origin,
    COALESCE((SELECT d.host FROM site_domain d WHERE d.site_id = s.id AND d.is_primary),
             site_origin_host(s.origin), s.origin) AS host,
    s.time_zone";

/// The sites `me` can reach: those they hold a role on, every site for an install
/// administrator, and an agent's own site only. Oldest first.
pub async fn reachable(db: &PgPool, me: &CurrentPrincipal) -> sqlx::Result<Vec<SiteRow>> {
    crate::timing::db(
        sqlx::query_as::<_, SiteRow>(&format!(
            "SELECT {SITE_COLUMNS} FROM site s
              WHERE EXISTS (SELECT 1 FROM principal_role pr
                             WHERE pr.principal_id = $1 AND pr.site_id = s.id)
                 OR ($2 AND EXISTS (SELECT 1 FROM person pe
                                     WHERE pe.id = $1 AND pe.install_admin AND pe.status = 'active'))
                 OR (NOT $2 AND EXISTS (SELECT 1 FROM agent a WHERE a.id = $1 AND a.site_id = s.id))
              ORDER BY s.created_at, s.id"
        ))
        .bind(me.id)
        .bind(me.kind == PrincipalKind::Person)
        .fetch_all(db),
    )
    .await
}

/// Every site (install administrators' list).
pub async fn all(db: &PgPool) -> sqlx::Result<Vec<SiteRow>> {
    crate::timing::db(
        sqlx::query_as::<_, SiteRow>(&format!(
            "SELECT {SITE_COLUMNS} FROM site s ORDER BY s.created_at, s.id"
        ))
        .fetch_all(db),
    )
    .await
}

pub async fn get(db: &PgPool, id: Uuid) -> sqlx::Result<Option<SiteRow>> {
    crate::timing::db(
        sqlx::query_as::<_, SiteRow>(&format!(
            "SELECT {SITE_COLUMNS} FROM site s WHERE s.id = $1"
        ))
        .bind(id)
        .fetch_optional(db),
    )
    .await
}

/// One of a site's addresses.
#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Domain {
    pub host: String,
    pub is_primary: bool,
}

pub async fn domains(db: &PgPool, site: Uuid) -> sqlx::Result<Vec<Domain>> {
    crate::timing::db(
        sqlx::query_as::<_, Domain>(
            "SELECT host, is_primary FROM site_domain WHERE site_id = $1
              ORDER BY is_primary DESC, host",
        )
        .bind(site)
        .fetch_all(db),
    )
    .await
}

/// Who may add sites and domains: someone who may change settings and, once there are several
/// sites, an install administrator (`super::may_change_shared`). People only.
pub async fn may_manage(db: &PgPool, me: &CurrentPrincipal) -> sqlx::Result<bool> {
    Ok(me.kind == PrincipalKind::Person
        && me.can(permissions::SETTINGS_CHANGE)
        && super::may_change_shared(db, me.id).await?)
}

/// `parks.portalder.gov`, `www.parks.example:8443` from what someone typed (a host, or an
/// address with a scheme). `None` if it isn't one.
pub fn clean_host(input: &str) -> Option<String> {
    let t = input.trim().trim_end_matches('/');
    if t.is_empty() {
        return None;
    }
    let with_scheme = if t.contains("://") {
        t.to_owned()
    } else {
        format!("https://{t}")
    };
    let u = url::Url::parse(&with_scheme).ok()?;
    if u.path() != "/" || u.query().is_some() || !u.username().is_empty() {
        return None;
    }
    let host = u.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    let ok = !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-');
    if !ok {
        return None;
    }
    Some(match u.port() {
        Some(p) => format!("{host}:{p}"),
        None => host,
    })
}

/// Why a domain could not be added or removed.
#[derive(Debug, PartialEq, Eq)]
pub enum DomainError {
    Invalid,
    /// Another site answers there (or this one already does).
    Taken,
    /// The site's own address can't be removed: change it in Settings › Site basics.
    Primary,
    NotFound,
}

impl DomainError {
    pub fn words(&self) -> &'static str {
        match self {
            DomainError::Invalid => "Enter an address like parks.portalder.gov.",
            DomainError::Taken => "A site already answers at this address.",
            DomainError::Primary => {
                "This is the site's own address. Change it in Settings › Site basics."
            }
            DomainError::NotFound => "This site has no such address.",
        }
    }
}

impl From<DomainError> for ApiError {
    fn from(e: DomainError) -> Self {
        match e {
            DomainError::NotFound => ApiError::not_found("That address"),
            DomainError::Taken => ApiError::conflict("domain_taken", e.words()),
            DomainError::Invalid => ApiError::bad_request("invalid_domain", e.words()),
            DomainError::Primary => ApiError::conflict("primary_domain", e.words()),
        }
    }
}

pub async fn add_domain(
    db: &PgPool,
    site: Uuid,
    input: &str,
) -> ApiResult<Result<String, DomainError>> {
    let Some(host) = clean_host(input) else {
        return Ok(Err(DomainError::Invalid));
    };
    let done = crate::timing::db(
        sqlx::query(
            "INSERT INTO site_domain (host, site_id) VALUES ($1, $2) ON CONFLICT (host) DO NOTHING",
        )
        .bind(&host)
        .bind(site)
        .execute(db),
    )
    .await?
    .rows_affected();
    Ok(if done == 1 {
        Ok(host)
    } else {
        Err(DomainError::Taken)
    })
}

pub async fn remove_domain(
    db: &PgPool,
    site: Uuid,
    host: &str,
) -> ApiResult<Result<(), DomainError>> {
    let row: Option<bool> = crate::timing::db(
        sqlx::query_scalar("SELECT is_primary FROM site_domain WHERE site_id = $1 AND host = $2")
            .bind(site)
            .bind(host)
            .fetch_optional(db),
    )
    .await?;
    match row {
        None => return Ok(Err(DomainError::NotFound)),
        Some(true) => return Ok(Err(DomainError::Primary)),
        Some(false) => {}
    }
    crate::timing::db(
        sqlx::query("DELETE FROM site_domain WHERE site_id = $1 AND host = $2 AND NOT is_primary")
            .bind(site)
            .bind(host)
            .execute(db),
    )
    .await?;
    Ok(Ok(()))
}

/// Gives the person who made a site the Site administrator role on it, so it is theirs to set up.
pub async fn make_admin(db: &PgPool, site: Uuid, person: Uuid) -> sqlx::Result<()> {
    crate::timing::db(
        sqlx::query(
            "INSERT INTO principal_role (principal_id, role_id, site_id) VALUES ($1, $2, $3)
             ON CONFLICT DO NOTHING",
        )
        .bind(person)
        .bind(crate::auth::people::ADMIN_ROLE_ID)
        .bind(site)
        .execute(db),
    )
    .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hosts_are_cleaned() {
        assert_eq!(
            clean_host("Parks.PortAlder.gov").as_deref(),
            Some("parks.portalder.gov")
        );
        assert_eq!(
            clean_host("https://parks.portalder.gov/").as_deref(),
            Some("parks.portalder.gov")
        );
        assert_eq!(
            clean_host("http://localhost:18605").as_deref(),
            Some("localhost:18605")
        );
        assert_eq!(clean_host(""), None);
        assert_eq!(clean_host("parks.portalder.gov/news"), None);
        assert_eq!(clean_host("a b"), None);
    }
}
