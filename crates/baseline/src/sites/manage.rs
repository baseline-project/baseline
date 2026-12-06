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

/// Who may add sites and domains: an install administrator who may change settings, on any
/// install (Settings › Sites shows only to them). People only.
pub async fn may_manage(db: &PgPool, me: &CurrentPrincipal) -> sqlx::Result<bool> {
    Ok(me.kind == PrincipalKind::Person
        && me.can(permissions::SETTINGS_CHANGE)
        && super::is_install_admin(db, me.id).await?)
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

// ---- Removing a site ------------------------------------------------------------------------

/// The job that deletes a removed site's rows and files (`run_removal`).
pub const REMOVE_JOB: &str = "sites.remove";

/// Why a site was not removed.
#[derive(Debug)]
pub enum RemoveError {
    NotFound,
    /// The name typed doesn't match.
    NameMismatch,
    /// The request came to this site's own address.
    Current,
    /// The install's last site.
    Last,
    Db(sqlx::Error),
}

impl From<sqlx::Error> for RemoveError {
    fn from(e: sqlx::Error) -> Self {
        RemoveError::Db(e)
    }
}

impl RemoveError {
    pub fn words(&self) -> &'static str {
        match self {
            RemoveError::NotFound => "There is no such site.",
            RemoveError::NameMismatch => "Type the site's name exactly as it is shown.",
            RemoveError::Current => {
                "You can't remove the site you are on. Switch to another site to remove this one."
            }
            RemoveError::Last => "This is the install's only site, so it can't be removed.",
            RemoveError::Db(_) => "The site could not be removed. Try again.",
        }
    }
}

impl From<RemoveError> for ApiError {
    fn from(e: RemoveError) -> Self {
        match e {
            RemoveError::NotFound => ApiError::not_found("That site"),
            RemoveError::NameMismatch => ApiError::bad_request("confirm_name", e.words()),
            RemoveError::Current => ApiError::conflict("current_site", e.words()),
            RemoveError::Last => ApiError::conflict("last_site", e.words()),
            RemoveError::Db(e) => e.into(),
        }
    }
}

/// Checks the typed name and queues the removal. At once, the site stops answering (its
/// addresses go) and leaves every list; the job then deletes everything on it.
pub async fn queue_removal(
    db: &PgPool,
    me: &CurrentPrincipal,
    site: Uuid,
    typed: &str,
) -> Result<(), RemoveError> {
    let mut tx = crate::timing::db(db.begin()).await?;
    let row: Option<(String, i64)> = crate::timing::db(
        sqlx::query_as(
            "SELECT name, (SELECT count(*) FROM site) FROM site WHERE id = $1 FOR UPDATE",
        )
        .bind(site)
        .fetch_optional(&mut *tx),
    )
    .await?;
    let Some((name, count)) = row else {
        return Err(RemoveError::NotFound);
    };
    if super::current() == Some(site) {
        return Err(RemoveError::Current);
    }
    if count <= 1 {
        return Err(RemoveError::Last);
    }
    if typed.trim() != name.trim() {
        return Err(RemoveError::NameMismatch);
    }
    // Nobody reaches it from here on: no address, no roles.
    crate::timing::db(
        sqlx::query("DELETE FROM site_domain WHERE site_id = $1")
            .bind(site)
            .execute(&mut *tx),
    )
    .await?;
    crate::timing::db(
        sqlx::query("DELETE FROM principal_role WHERE site_id = $1")
            .bind(site)
            .execute(&mut *tx),
    )
    .await?;
    crate::jobs::enqueue(
        &mut *tx,
        crate::jobs::Job::new(REMOVE_JOB, serde_json::json!({"site": site, "by": me.id}))
            .dedupe(format!("{REMOVE_JOB}:{site}"))
            .site(None),
    )
    .await?;
    crate::auth::audit::record(
        &mut *tx,
        me.id,
        "site.remove",
        "site",
        site,
        Some(serde_json::json!({"name": name})),
    )
    .await
    .map_err(|e| RemoveError::Db(sqlx::Error::Protocol(e.message)))?;
    crate::timing::db(tx.commit()).await?;
    Ok(())
}

/// `sites.remove`: deletes the site's media (and their files, unless another site has the same
/// file), its backups' files, its content, then the site itself; everything else on it goes with
/// the site (search term counts, backups, staging targets and config sync state cascade).
pub async fn run_removal(db: &PgPool, site: Uuid, by: Uuid) -> anyhow::Result<()> {
    let exists: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM site WHERE id = $1)")
        .bind(site)
        .fetch_one(db)
        .await?;
    if !exists {
        return Ok(());
    }
    super::scope(site, async {
        let actor = crate::content::actor::Actor::system(by);
        loop {
            let ids: Vec<Uuid> =
                sqlx::query_scalar("SELECT id FROM media WHERE site_id = $1 LIMIT 200")
                    .bind(site)
                    .fetch_all(db)
                    .await?;
            if ids.is_empty() {
                break;
            }
            for id in ids {
                crate::media::service::delete(db, &actor, id, true)
                    .await
                    .map_err(|e| anyhow::anyhow!("media {id}: {}", e.title))?;
            }
        }
        // Its backup files (T10): the rows go with the site, the files would not.
        crate::backups::forget_site(db, site).await?;
        // Content first, on its own: its counters settle when that commits. Then the site, and
        // everything that hangs off it.
        let mut tx = db.begin().await?;
        for sql in [
            "DELETE FROM a11y_page_check WHERE site_id = $1",
            "DELETE FROM content_item WHERE site_id = $1",
        ] {
            sqlx::query(sql).bind(site).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        let mut tx = db.begin().await?;
        for sql in [
            "DELETE FROM structure_usage WHERE site_id = $1",
            "DELETE FROM content_status_count WHERE site_id = $1",
            "DELETE FROM traffic_hour WHERE site_id = $1",
            "DELETE FROM traffic_24h WHERE site_id = $1",
            "DELETE FROM site WHERE id = $1",
        ] {
            sqlx::query(sql).bind(site).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        crate::admin::settings::runtime::refresh(db).await;
        anyhow::Ok(())
    })
    .await
}

/// The removal job's handler.
pub fn handlers(h: crate::jobs::Handlers) -> crate::jobs::Handlers {
    h.on(REMOVE_JOB, |db, payload| {
        Box::pin(async move {
            let site: Uuid = serde_json::from_value(payload["site"].clone())?;
            let by: Uuid = serde_json::from_value(payload["by"].clone()).unwrap_or(Uuid::nil());
            run_removal(&db, site, by).await
        })
    })
}
