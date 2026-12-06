//! P01 People: everyone with an account, their roles, how they sign in (the provider's name
//! for single sign-on) and when they were last active. Filters: All, Invited, Turned off; a
//! role (from P05's "See all"); a search over names and email addresses.
use super::fmt::{self, Clock};
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::auth::permissions;
use crate::manifest::{Auth, Route, Routes};
use askama::Template;
use axum::{
    extract::{Query, State},
    response::Response,
    routing::get,
};
use baseline_ui::{Chip, PageLink, Section, Shell};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use uuid::Uuid;

pub const BASE: &str = "/admin/people";
const T: &[&str] = &["crates/baseline/templates/admin/people/list.html"];
/// 25 a page, as C01 and S14: on the phone each person is a block of five lines.
const PER_PAGE: i64 = 25;

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: BASE,
            auth: Auth::Admin,
            templates: T,
            ..Route::GET
        },
        get(page),
    )
}

#[derive(Deserialize, Default)]
pub struct ListQuery {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    q: Option<String>,
    #[serde(default)]
    role: Option<Uuid>,
    #[serde(default)]
    page: Option<i64>,
}

pub struct PersonRow {
    pub href: String,
    pub name: String,
    pub email: String,
    pub initials: String,
    pub roles: String,
    pub sign_in: String,
    pub last_active: String,
    pub status: &'static str,
    pub status_label: &'static str,
}

#[derive(Template)]
#[template(path = "admin/people/list.html")]
struct ListPage {
    shell: Shell,
    rows: Vec<PersonRow>,
    chips: Vec<Chip>,
    q: String,
    status: String,
    role: String,
    role_name: String,
    can_invite: bool,
    summary: String,
    pages: Vec<PageLink>,
    prev_href: String,
    next_href: String,
}

#[derive(sqlx::FromRow)]
struct Row {
    id: Uuid,
    name: String,
    email: String,
    status: String,
    provider: Option<String>,
    passkey: bool,
    password: bool,
    totp: bool,
    seen: Option<DateTime<Utc>>,
    invited_at: Option<DateTime<Utc>>,
    roles: sqlx::types::Json<Vec<(String, Vec<String>)>>,
    total: i64,
}

/// "Town staff (SSO)", "SSO and passkey", "Password and app", "Not yet".
pub fn sign_in_words(
    status: &str,
    provider: Option<&str>,
    passkey: bool,
    password: bool,
    totp: bool,
) -> String {
    if status == "invited" {
        return "Not yet".into();
    }
    match (provider, passkey, password) {
        (Some(_), true, _) => "SSO and passkey".into(),
        (Some(p), false, _) => format!("{p} (SSO)"),
        (None, true, true) => "Passkey or password".into(),
        (None, true, false) => "Passkey".into(),
        (None, false, true) if totp => "Password and app".into(),
        (None, false, true) => "Password".into(),
        _ => "Not set up".into(),
    }
}

/// The kit's mark kind and the word for a person's status.
pub fn status_mark(status: &str) -> (&'static str, &'static str) {
    match status {
        "active" => ("active", "Active"),
        "invited" => ("scheduled", "Invited"),
        _ => ("off", "Off"),
    }
}

async fn page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Query(q): Query<ListQuery>,
) -> Response {
    if let Err(r) = gate::require(&state, &me, permissions::PEOPLE_VIEW, "People").await {
        return r;
    }
    let status = match q.status.as_deref() {
        Some("invited") => Some("invited"),
        Some("off") => Some("suspended"),
        _ => None,
    };
    let search =
        q.q.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(|s| format!("%{}%", s.replace(['%', '_', '\\'], "")));
    let page_n = q.page.unwrap_or(1).clamp(1, 10_000);
    // Everyone who shows on this site (`people::here_sql`), with their roles here.
    let here = crate::auth::people::here_sql("pe.id", 6);
    let list_sql = format!(
        "SELECT pe.id, pe.name, pe.email, pe.status, op.name AS provider,
                    EXISTS (SELECT 1 FROM passkey k WHERE k.person_id = pe.id) AS passkey,
                    pe.password_hash IS NOT NULL AS password,
                    EXISTS (SELECT 1 FROM totp t WHERE t.person_id = pe.id) AS totp,
                    GREATEST(pe.last_sign_in_at,
                             (SELECT max(s.last_seen_at) FROM auth_session s WHERE s.principal_id = pe.id)) AS seen,
                    (SELECT max(i.created_at) FROM invitation i WHERE i.person_id = pe.id) AS invited_at,
                    COALESCE((SELECT jsonb_agg(jsonb_build_array(r.name, pr.departments) ORDER BY r.name)
                                FROM principal_role pr JOIN role r ON r.id = pr.role_id
                               WHERE pr.principal_id = pe.id
                                 AND pr.site_id IS NOT DISTINCT FROM COALESCE($6::uuid, site_only())), '[]') AS roles,
                    count(*) OVER () AS total
               FROM person pe LEFT JOIN oidc_provider op ON op.id = pe.sso_provider_id
              WHERE ($1::text IS NULL OR pe.status = $1)
                AND ($2::text IS NULL OR pe.name ILIKE $2 OR pe.email ILIKE $2)
                AND ($3::uuid IS NULL OR EXISTS (SELECT 1 FROM principal_role pr
                                                  WHERE pr.principal_id = pe.id AND pr.role_id = $3
                                                    AND pr.site_id IS NOT DISTINCT FROM COALESCE($6::uuid, site_only())))
                AND {here}
              ORDER BY lower(pe.name), pe.email
              LIMIT $4 OFFSET $5"
    );
    let counts_sql = format!(
        "SELECT status, count(*) FROM person pe
          WHERE ($1::uuid IS NULL OR EXISTS (SELECT 1 FROM principal_role pr
                                              WHERE pr.principal_id = pe.id AND pr.role_id = $1
                                                AND pr.site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())))
            AND {}
          GROUP BY status",
        crate::auth::people::here_sql("pe.id", 2)
    );
    let list = crate::timing::db(
        sqlx::query_as::<_, Row>(&list_sql)
            .bind(status)
            .bind(&search)
            .bind(q.role)
            .bind(PER_PAGE)
            .bind((page_n - 1) * PER_PAGE)
            .bind(crate::sites::current())
            .fetch_all(&state.db),
    );
    let counts = crate::timing::db(
        sqlx::query_as::<_, (String, i64)>(&counts_sql)
            .bind(q.role)
            .bind(crate::sites::current())
            .fetch_all(&state.db),
    );
    let role_name = crate::timing::db(
        sqlx::query_scalar::<_, String>("SELECT name FROM role WHERE id = $1")
            .bind(q.role)
            .fetch_optional(&state.db),
    );
    let (list, counts, role_name, clock) =
        tokio::join!(list, counts, role_name, Clock::load(&state.db));
    let (list, counts, clock) = match (list, counts, clock) {
        (Ok(l), Ok(c), Ok(k)) => (l, c, k),
        (Err(e), _, _) | (_, Err(e), _) | (_, _, Err(e)) => return gate::internal(e),
    };
    let role_name = role_name.ok().flatten().unwrap_or_default();
    let n = |s: &str| {
        counts
            .iter()
            .filter(|(k, _)| s.is_empty() || k == s)
            .map(|(_, n)| n)
            .sum::<i64>()
    };
    let total = list.first().map(|r| r.total).unwrap_or(0);
    let keep = |status: &str| {
        let mut parts = vec![];
        if !status.is_empty() {
            parts.push(format!("status={status}"));
        }
        if let Some(r) = q.role {
            parts.push(format!("role={r}"));
        }
        if parts.is_empty() {
            BASE.to_owned()
        } else {
            format!("{BASE}?{}", parts.join("&"))
        }
    };
    let cur = q.status.as_deref().unwrap_or("");
    let cur = if cur == "invited" || cur == "off" {
        cur
    } else {
        ""
    };
    let chips = vec![
        Chip::new("All", &fmt::num(n("")), &keep(""), cur.is_empty()),
        Chip::new(
            "Invited",
            &fmt::num(n("invited")),
            &keep("invited"),
            cur == "invited",
        ),
        Chip::new(
            "Turned off",
            &fmt::num(n("suspended")),
            &keep("off"),
            cur == "off",
        ),
    ];
    let now = clock.now;
    let rows: Vec<PersonRow> = list
        .iter()
        .map(|r| {
            let (status, status_label) = status_mark(&r.status);
            let name = if r.name.trim().is_empty() {
                r.email.clone()
            } else {
                r.name.clone()
            };
            PersonRow {
                href: format!("{BASE}/{}", r.id),
                initials: fmt::initials(&name),
                name,
                email: r.email.clone(),
                roles: if r.roles.0.is_empty() {
                    "No role".into()
                } else {
                    r.roles
                        .0
                        .iter()
                        .map(|(n, d)| fmt::role_label(n, d))
                        .collect::<Vec<_>>()
                        .join(", ")
                },
                sign_in: sign_in_words(
                    &r.status,
                    r.provider.as_deref(),
                    r.passkey,
                    r.password,
                    r.totp,
                ),
                last_active: match (r.status.as_str(), r.invited_at, r.seen) {
                    ("invited", Some(at), _) => format!("Invited {}", clock.day(at)),
                    ("invited", None, _) => "Invited".into(),
                    (_, _, Some(seen)) if (now - seen).num_minutes() < 5 => "Active now".into(),
                    (_, _, Some(seen)) => clock.ago(seen),
                    _ => "Never".into(),
                },
                status,
                status_label,
            }
        })
        .collect();
    let base_q = {
        let mut parts = vec![];
        if !cur.is_empty() {
            parts.push(format!("status={cur}"));
        }
        if let Some(r) = q.role {
            parts.push(format!("role={r}"));
        }
        if let Some(s) = q.q.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
            parts.push(format!("q={}", fmt::q(s)));
        }
        parts.join("&")
    };
    let href_page = |p: i64| {
        let mut s = format!("{BASE}?");
        if !base_q.is_empty() {
            s.push_str(&base_q);
            s.push('&');
        }
        s.push_str(&format!("page={p}"));
        s
    };
    let pages_total = (total + PER_PAGE - 1) / PER_PAGE;
    let pages = if pages_total > 1 {
        (1..=pages_total.min(5))
            .map(|p| PageLink {
                number: p as u32,
                href: href_page(p),
                current: p == page_n,
                wide_only: p > 3,
            })
            .collect()
    } else {
        vec![]
    };
    let first = (page_n - 1) * PER_PAGE;
    let summary = if total == 0 {
        String::new()
    } else if rows.len() as i64 == total {
        format!("Showing {}", fmt::count(total, "person", "people"))
    } else {
        format!(
            "Showing {}–{} of {}",
            first + 1,
            first + rows.len() as i64,
            fmt::count(total, "person", "people")
        )
    };
    let page = ListPage {
        shell: gate::shell(&state, &me)
            .await
            .at(Section::People, "People")
            .crumbs(vec![baseline_ui::Crumb::here("People")]),
        rows,
        chips,
        q: q.q.clone().unwrap_or_default(),
        status: cur.to_owned(),
        role: q.role.map(|r| r.to_string()).unwrap_or_default(),
        role_name,
        can_invite: me.can(permissions::PEOPLE_INVITE),
        summary,
        pages,
        prev_href: if page_n > 1 {
            href_page(page_n - 1)
        } else {
            String::new()
        },
        next_href: if page_n < pages_total {
            href_page(page_n + 1)
        } else {
            String::new()
        },
    };
    gate::render(&page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_in_methods_in_words() {
        assert_eq!(
            sign_in_words("active", Some("Town staff"), false, false, false),
            "Town staff (SSO)"
        );
        assert_eq!(
            sign_in_words("active", Some("Town staff"), true, false, false),
            "SSO and passkey"
        );
        assert_eq!(
            sign_in_words("active", None, false, true, true),
            "Password and app"
        );
        assert_eq!(
            sign_in_words("invited", None, false, false, false),
            "Not yet"
        );
    }
}
