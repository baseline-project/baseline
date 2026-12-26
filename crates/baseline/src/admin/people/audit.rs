//! P11 People › Audit log: every change by a person or an agent, filterable, newest first,
//! with cursor pages (`before`/`after` an id). Also `GET /api/v1/people/audit` (the
//! `people.audit.list` tool) and a CSV export.
//!
//! Fast at any size: ids are UUID v7, so a page is an index range on the primary key; a date
//! range is an id range; "one person or agent" and "one kind of action" have their own
//! `(…, id DESC)` indexes (migration 0440); "all agents", "all people" and search walk each
//! matching actor's or item's index and merge the heads, instead of filtering the whole table.
use super::fmt::{self, Clock, zone_sql};
use crate::AppState;
use crate::admin::gate::{self, SignedIn};
use crate::auth::{ApiError, ApiResult, CurrentPrincipal, permissions};
use crate::manifest::{Auth, Kind, Route, Routes};
use crate::mcp::registry::{Op, obj, one_of, string, uuid};
use askama::Template;
use axum::{
    Json,
    extract::{Query, State},
    http::header,
    response::{IntoResponse, Response},
    routing::get,
};
use baseline_ui::{Choice, Section, Shell};
use chrono::{DateTime, Duration, NaiveDateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{Postgres, QueryBuilder};
use uuid::Uuid;

pub const BASE: &str = "/admin/people/audit-log";
pub const API: &str = "/api/v1/people/audit";
const T: &[&str] = &["crates/baseline/templates/admin/people/audit.html"];
pub const PAGE: i64 = 25;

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
    .add(
        Route {
            path: "/admin/people/audit-log/export",
            auth: Auth::Admin,
            kind: Kind::Text,
            load_test: false, // a download of up to 10,000 rows, not a screen
            ..Route::GET
        },
        get(export),
    )
    .add(
        Route {
            path: API,
            auth: Auth::Admin,
            kind: Kind::Json,
            ..Route::GET
        },
        get(api),
    )
}

pub const OPS: &[Op] = &[Op {
    name: "people.audit.list",
    title: "Read the audit log",
    description: "Every change by a person or an agent, newest first, 25 to a page. Filter by who \
                  (a person's or agent's id, or people, or agents), by kind of action, by days, or \
                  search names and titles. Pass next_before as before for the next page.",
    path: API,
    permission: Some(permissions::AUDIT_VIEW),
    input: || {
        obj(
            json!({
                "q": string("Search names of people, agents and items"),
                "who": string("people, agents, or a person's or agent's id"),
                "action": one_of("Kind of action", CATEGORY_KEYS),
                "days": one_of("How far back", &["1", "7", "30"]),
                "before": uuid("Page cursor: the next_before of the previous page"),
                "after": uuid("Page cursor: rows newer than this id"),
            }),
            &[],
        )
    },
    ..Op::GET
}];

/// The "Any action" groups (`audit_category()` in migration 0440).
pub const CATEGORIES: &[(&str, &str)] = &[
    ("content", "Content"),
    ("media", "Media"),
    ("structure", "Structure"),
    ("people", "People and roles"),
    ("agents", "Agents"),
    ("sign_in", "Sign-ins"),
    ("settings", "Settings"),
];
const CATEGORY_KEYS: &[&str] = &[
    "content",
    "media",
    "structure",
    "people",
    "agents",
    "sign_in",
    "settings",
];
pub const RANGES: &[(&str, &str)] = &[
    ("", "Any time"),
    ("1", "Last 24 hours"),
    ("7", "Last 7 days"),
    ("30", "Last 30 days"),
];

#[derive(Deserialize, Default, Clone, Debug)]
pub struct Filter {
    #[serde(default)]
    pub q: Option<String>,
    #[serde(default)]
    pub who: Option<String>,
    #[serde(default)]
    pub action: Option<String>,
    #[serde(default)]
    pub days: Option<String>,
    #[serde(default)]
    pub before: Option<Uuid>,
    #[serde(default)]
    pub after: Option<Uuid>,
    /// Page number for the "26–50" range (screens only).
    #[serde(default)]
    pub p: Option<i64>,
}

fn some(s: &Option<String>) -> Option<&str> {
    s.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

impl Filter {
    fn category(&self) -> Option<&'static str> {
        some(&self.action).and_then(|a| CATEGORY_KEYS.iter().copied().find(|k| *k == a))
    }
    fn days(&self) -> Option<i64> {
        some(&self.days)
            .and_then(|d| d.parse().ok())
            .filter(|d| [1, 7, 30].contains(d))
    }
    pub fn in_use(&self) -> usize {
        [
            some(&self.who).is_some(),
            self.category().is_some(),
            self.days().is_some(),
        ]
        .iter()
        .filter(|b| **b)
        .count()
    }
    /// The query string for these filters, without cursors.
    pub fn query(&self) -> String {
        let mut parts = Vec::new();
        for (k, v) in [
            ("q", some(&self.q)),
            ("who", some(&self.who)),
            ("action", some(&self.action)),
            ("days", some(&self.days)),
        ] {
            if let Some(v) = v {
                parts.push(format!("{k}={}", fmt::q(v)));
            }
        }
        parts.join("&")
    }
}

/// The smallest UUID v7 at `t`: ids at or after `t` sort at or above it.
pub fn v7_floor(t: DateTime<Utc>) -> Uuid {
    let ms = t.timestamp_millis().max(0) as u64;
    let mut b = [0u8; 16];
    b[..6].copy_from_slice(&ms.to_be_bytes()[2..]);
    b[6] = 0x70;
    b[8] = 0x80;
    Uuid::from_bytes(b)
}

#[derive(sqlx::FromRow, Debug)]
pub struct Row {
    pub id: Uuid,
    pub at: DateTime<Utc>,
    pub local_at: NaiveDateTime,
    pub actor_id: Uuid,
    pub actor_name: String,
    pub actor_agent: bool,
    pub action: String,
    pub target_type: String,
    pub target_id: String,
    pub after: Option<Value>,
    pub label: Option<String>,
    pub via: Option<String>,
}

impl Row {
    pub fn who(&self) -> String {
        if self.actor_name.is_empty() {
            if self.actor_agent {
                "A removed agent".into()
            } else {
                "A removed person".into()
            }
        } else {
            self.actor_name.clone()
        }
    }

    /// "Published", "Invited", "Changed role to Reviewer".
    pub fn words(&self) -> String {
        words(&self.action, self.after.as_ref())
    }

    /// The item's name, or a plain description when it has none.
    pub fn item(&self) -> String {
        match &self.label {
            Some(l) if !l.trim().is_empty() => l.clone(),
            _ => match self.target_type.as_str() {
                // Sessions and redirects have no name worth showing; a site has one stylesheet.
                "auth_session" | "redirect" | "passkey" | "site_stylesheet" => "—".into(),
                "content_item" => "A deleted item".into(),
                "person" | "principal" => "A removed person".into(),
                "agent" => "A removed agent".into(),
                "scim_group" => self
                    .after
                    .as_ref()
                    .and_then(|a| a.get("display_name"))
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| "A removed group".into()),
                _ => self.target_id.clone(),
            },
        }
    }

    /// Where the item lives in the admin, if anywhere.
    pub fn href(&self) -> Option<String> {
        self.label.as_ref()?;
        match self.target_type.as_str() {
            "content_item" => Some(format!("/admin/content/{}", self.target_id)),
            "person" => Some(format!("/admin/people/{}", self.target_id)),
            "agent" => Some(format!("/admin/people/agents/{}", self.target_id)),
            "role" => Some(format!("/admin/people/roles/{}", self.target_id)),
            _ => None,
        }
    }

    /// Admin, MCP, API.
    pub fn from_where(&self) -> &'static str {
        if !self.actor_agent {
            return "Admin";
        }
        match self.via.as_deref() {
            Some("mcp") => "MCP",
            Some("approval") => "MCP, approved",
            _ => "API",
        }
    }

    pub fn json(&self) -> Value {
        json!({
            "id": self.id,
            "at": self.at,
            "actor": {"id": self.actor_id, "name": self.who(),
                      "kind": if self.actor_agent { "agent" } else { "person" }},
            "action": self.action,
            "words": self.words(),
            "target": {"type": self.target_type, "id": self.target_id, "label": self.item()},
            "from": self.from_where(),
            "details": self.after,
        })
    }
}

/// Plain words for an action code.
pub fn words(action: &str, after: Option<&Value>) -> String {
    let s = |k: &str| after.and_then(|a| a.get(k)).and_then(Value::as_str);
    let fixed = match action {
        "content.create" => "Created",
        "content.save" | "content.draft.save" | "content.update" => "Edited",
        "content.restore" => "Restored an earlier revision of",
        "content.publish" => "Published",
        "content.unpublish" => "Unpublished",
        "content.schedule" => "Scheduled",
        "content.schedule_failed" => "Did not go live on schedule:",
        "content.unschedule" => "Unscheduled",
        "content.submit" => "Sent for review",
        "content.return" => "Sent back to its author",
        "content.archive" => "Archived",
        "content.unarchive" => "Brought back from the archive",
        "content.trash" => "Moved to the trash",
        "content.untrash" => "Took out of the trash",
        "content.delete" => "Deleted for good",
        "content.change_path" => "Changed the address of",
        "suggestion.create" => "Suggested a change to",
        "suggestion.accept" => "Accepted a suggestion on",
        "suggestion.dismiss" => "Dismissed a suggestion on",
        "redirect.create" => "Added a redirect",
        "redirect.update" => "Changed a redirect",
        "redirect.delete" => "Removed a redirect",
        "content_type.create" => "Added the content type",
        "content_type.update" => "Changed the content type",
        "content_type.delete" => "Removed the content type",
        "section_type.create" => "Added the section",
        "section_type.update" => "Changed the section",
        "section_type.delete" => "Removed the section",
        "person.invite" => "Invited",
        "person.update" => match s("status") {
            Some("suspended") => "Turned off the account of",
            Some("active") => "Turned on the account of",
            _ => "Changed the details of",
        },
        "person.remove" => "Removed",
        "person.import" => "Added from Drupal:",
        "import.run" => "Imported from Drupal",
        "import.start" => "Started an import from Drupal",
        "import.plan" => "Planned an import from Drupal",
        "import.source" => "Set the Drupal site to import from",
        "import.cancel" => "Stopped the Drupal import",
        "person.roles" => "Changed the roles of",
        "person.emergency_access" => "Changed emergency access for",
        "person.second_step_reset" => "Reset the second step of",
        "invitation.accept" => "Accepted the invitation as",
        "role.create" => "Added the role",
        "role.update" => "Changed the role",
        "role.delete" => "Removed the role",
        "auth.sign_in" => "Signed in",
        "auth.sign_out" => "Signed out",
        "auth.sign_out_everywhere" => "Signed out everywhere",
        "auth.session_revoke" => "Ended a session",
        "passkey.add" => "Added a passkey",
        "passkey.remove" => "Removed a passkey",
        "password.change" => "Changed their password",
        "password.reset" => "Reset their password",
        "totp.add" => "Set up an authenticator app",
        "totp.remove" => "Removed their authenticator app",
        "recovery_codes.replace" => "Made new recovery codes",
        "second_step.later" => "Chose to set up a second step later",
        "agent.create" => "Connected the agent",
        "agent.update" => match s("status") {
            Some("suspended") => "Paused the agent",
            Some("active") => "Resumed the agent",
            _ => "Changed the agent",
        },
        "agent.token.create" => "Made a new token for",
        "agent.token.revoke" => "Revoked a token of",
        "agent.token.revoke_all" => "Revoked every token of",
        "agent.approval.request" => "Asked to change",
        "agent.approval.approve" => "Approved a change to",
        "agent.approval.decline" => "Declined a change to",
        "agent.oauth.approve" => "Approved a connection from",
        "agent.oauth.deny" => "Denied a connection from",
        "sso_provider.create" => "Added the sign-on provider",
        "sso_provider.update" => "Changed the sign-on provider",
        "sso_provider.delete" => "Removed the sign-on provider",
        "sso_mapping.update" => "Changed the role mapping for",
        "sso.roles_applied" => "Got roles from single sign-on:",
        "person.provision" => "Provisioned",
        "person.deprovision" => "Took off provisioning, keeping the account of",
        "scim.token.create" => "Made a provisioning token for",
        "scim.stop" => "Stopped provisioning from",
        "scim_group.create" => "Added the provisioned group",
        "scim_group.update" => "Changed the provisioned group",
        "scim_group.delete" => "Removed the provisioned group",
        "stylesheet.create" => "Added the stylesheet",
        "stylesheet.update" => "Changed the stylesheet",
        "stylesheet.delete" => "Removed the stylesheet",
        _ => "",
    };
    if !fixed.is_empty() {
        return fixed.to_owned();
    }
    // "media.upload" → "Media upload"
    let last = action
        .rsplit('.')
        .next()
        .unwrap_or(action)
        .replace('_', " ");
    let mut c = last.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => action.to_owned(),
    }
}

const UUID_RE: &str = "'^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'";

fn label_sql() -> String {
    let u = |q: &str| format!("CASE WHEN e.target_id ~* {UUID_RE} THEN ({q}) END");
    let t = "e.target_id::uuid";
    format!(
        "CASE e.target_type
           WHEN 'content_item' THEN {}
           WHEN 'person' THEN {}
           WHEN 'principal' THEN {}
           WHEN 'agent' THEN {}
           WHEN 'role' THEN {}
           WHEN 'agent_approval' THEN {}
           WHEN 'oauth_grant' THEN {}
           WHEN 'oidc_provider' THEN {}
           WHEN 'redirect' THEN {}
           WHEN 'content_type' THEN (SELECT ct.label FROM content_type ct WHERE ct.machine_name = e.target_id
                                              AND ct.site_id IS NOT DISTINCT FROM e.site_id)
           WHEN 'section_type' THEN (SELECT st.label FROM section_type st WHERE st.machine_name = e.target_id)
         END",
        u(&format!(
            "SELECT ci.title FROM content_item ci WHERE ci.id = {t}"
        )),
        u(&format!(
            "SELECT COALESCE(NULLIF(x.name, ''), x.email) FROM person x WHERE x.id = {t}"
        )),
        u(&format!(
            "SELECT COALESCE(NULLIF(x.name, ''), x.email, y.name) FROM principal pp
               LEFT JOIN person x ON x.id = pp.id LEFT JOIN agent y ON y.id = pp.id WHERE pp.id = {t}"
        )),
        u(&format!("SELECT y.name FROM agent y WHERE y.id = {t}")),
        u(&format!("SELECT r.name FROM role r WHERE r.id = {t}")),
        u(&format!(
            "SELECT NULLIF(ap.target_label, '') FROM agent_approval ap WHERE ap.id = {t}"
        )),
        u(&format!(
            "SELECT oc.name FROM oauth_grant g JOIN oauth_client oc ON oc.id = g.client_id WHERE g.id = {t}"
        )),
        u(&format!(
            "SELECT op.name FROM oidc_provider op WHERE op.id = {t}"
        )),
        u(&format!(
            "SELECT rd.from_path FROM redirect rd WHERE rd.id = {t}"
        )),
    )
}

pub struct Page {
    pub rows: Vec<Row>,
    /// Older rows exist: link with `before`.
    pub next_before: Option<Uuid>,
    /// Newer rows exist: link with `after`.
    pub prev_after: Option<Uuid>,
}

/// Who the filter or search narrows the actors to; `None` is everyone.
async fn actor_set(db: &sqlx::PgPool, who: Option<&str>) -> ApiResult<Option<Vec<Uuid>>> {
    let Some(who) = who else { return Ok(None) };
    if let Ok(id) = who.parse::<Uuid>() {
        return Ok(Some(vec![id]));
    }
    let kind = match who {
        "people" => "person",
        "agents" => "agent",
        _ => {
            return Err(ApiError::bad_request(
                "invalid_who",
                "who is people, agents, or an id.",
            ));
        }
    };
    Ok(Some(
        crate::timing::db(
            sqlx::query_scalar("SELECT id FROM principal WHERE kind = $1")
                .bind(kind)
                .fetch_all(db),
        )
        .await?,
    ))
}

/// Whether `viewer` sees the install's own rows (no site: sign-ins, people's accounts, checks
/// across sites): on a one-site install everyone the page lets in; else install administrators.
pub async fn sees_install_rows(db: &sqlx::PgPool, viewer: Uuid) -> sqlx::Result<bool> {
    crate::timing::db(
        sqlx::query_scalar(
            "SELECT (SELECT count(*) <= 1 FROM (SELECT 1 FROM site LIMIT 2) s)
                 OR EXISTS (SELECT 1 FROM person WHERE id = $1 AND install_admin AND status = 'active')",
        )
        .bind(viewer)
        .fetch_one(db),
    )
    .await
}

/// One page of the log, as `viewer` may see it: this site's rows, and the install's own if
/// [`sees_install_rows`].
pub async fn load(db: &sqlx::PgPool, viewer: Uuid, f: &Filter, limit: i64) -> ApiResult<Page> {
    let site = crate::sites::current();
    let install = sees_install_rows(db, viewer).await?;
    // One site: every row is its own or the install's, so no condition at all (and the plans
    // stay the ones v1 tuned).
    let one_site = !crate::sites::several(db).await?;
    let back = f.after.is_some() && f.before.is_none();
    let dir = if back { "ASC" } else { "DESC" };
    let lim = limit + 1;
    let who = actor_set(db, some(&f.who)).await?;
    let lo = f.days().map(|d| v7_floor(Utc::now() - Duration::days(d)));
    let category = f.category();

    // Search: matching people, agents and items, as actors and as targets.
    let search = some(&f.q).map(|q| format!("%{}%", q.replace(['%', '_', '\\'], "")));
    let (mut actors, mut targets): (Option<Vec<Uuid>>, Vec<(String, String)>) =
        (who.clone(), vec![]);
    if let Some(pat) = &search {
        let names = crate::timing::db(
            sqlx::query_as(
                "SELECT p.id, p.kind = 'agent' FROM principal p
                   LEFT JOIN person pe ON pe.id = p.id LEFT JOIN agent a ON a.id = p.id
                  WHERE pe.name ILIKE $1 OR pe.email ILIKE $1 OR a.name ILIKE $1 LIMIT 200",
            )
            .bind(pat)
            .fetch_all(db),
        );
        let items = crate::timing::db(
            sqlx::query_scalar(
                "SELECT id::text FROM content_item WHERE title ILIKE $1
                    AND site_id = COALESCE($2::uuid, site_only())
                  ORDER BY updated_at DESC LIMIT 100",
            )
            .bind(pat)
            .bind(site)
            .fetch_all(db),
        );
        let (names, items) = tokio::join!(names, items);
        let (names, items): (Vec<(Uuid, bool)>, Vec<String>) = (names?, items?);
        let matched: Vec<Uuid> = names
            .iter()
            .map(|(id, _)| *id)
            .filter(|id| who.as_ref().is_none_or(|w| w.contains(id)))
            .collect();
        for (id, agent) in &names {
            for tt in if *agent {
                &["agent", "principal"][..]
            } else {
                &["person", "principal"][..]
            } {
                targets.push(((*tt).to_owned(), id.to_string()));
            }
        }
        targets.extend(items.into_iter().map(|i| ("content_item".to_owned(), i)));
        actors = Some(matched);
    }

    let mut qb: QueryBuilder<Postgres> = QueryBuilder::new(format!(
        "SELECT e.id, e.at, (e.at AT TIME ZONE z.z) AS local_at, e.actor_id,
                COALESCE(NULLIF(pe.name, ''), pe.email, ag.name, '') AS actor_name,
                (ag.id IS NOT NULL OR pr.kind = 'agent') AS actor_agent,
                e.action, e.target_type, e.target_id, e.after,
                {} AS label,
                CASE WHEN ag.id IS NOT NULL THEN
                  (SELECT c.via FROM agent_call c WHERE c.agent_id = e.actor_id
                      AND c.at >= e.at AND c.at <= e.at + interval '5 seconds' AND c.write
                    ORDER BY c.at LIMIT 1)
                END AS via
           FROM (",
        label_sql()
    ));
    // The index a branch walks is pinned with a range (`x >= v AND x <= v`) and an ORDER BY on
    // its columns: with `x = v` a generic plan may walk the whole table by id instead, looking
    // for a rare actor or kind of action. `lead` keeps that column's order matched to `dir`.
    let lead = if back { "DESC" } else { "ASC" };
    // Conditions shared by every branch.
    let conds = |qb: &mut QueryBuilder<Postgres>, with_who: bool, with_category: bool| {
        // This site's rows; the install's own (no site) only for those who see them.
        if !one_site {
            qb.push(" AND (e.site_id = COALESCE(")
                .push_bind(site)
                .push("::uuid, site_only()) OR (e.site_id IS NULL AND ")
                .push_bind(install)
                .push("))");
        }
        if with_category && let Some(c) = category {
            qb.push(" AND audit_category(e.action) = ").push_bind(c);
        }
        if let Some(lo) = lo {
            qb.push(" AND e.id >= ").push_bind(lo);
        }
        if let Some(b) = f.before {
            qb.push(" AND e.id < ").push_bind(b);
        } else if let Some(a) = f.after {
            qb.push(" AND e.id > ").push_bind(a);
        }
        if with_who && let Some(w) = &who {
            qb.push(" AND e.actor_id = ANY(")
                .push_bind(w.clone())
                .push(")");
        }
    };
    let by_actor = |qb: &mut QueryBuilder<Postgres>, ids: &[Uuid]| {
        qb.push("SELECT e.* FROM unnest(")
            .push_bind(ids.to_vec())
            .push("::uuid[]) a(id) CROSS JOIN LATERAL (SELECT * FROM audit_event e WHERE e.actor_id >= a.id AND e.actor_id <= a.id");
        conds(qb, false, true);
        qb.push(format!(
            " ORDER BY e.actor_id {lead}, e.id {dir} LIMIT {lim}) e"
        ));
    };
    match (&search, &actors) {
        (Some(_), Some(ids)) => {
            qb.push("SELECT * FROM (");
            by_actor(&mut qb, ids);
            qb.push(" UNION SELECT e.* FROM unnest(")
                .push_bind(targets.iter().map(|t| t.0.clone()).collect::<Vec<_>>())
                .push("::text[], ")
                .push_bind(targets.iter().map(|t| t.1.clone()).collect::<Vec<_>>())
                .push("::text[]) t(tt, ti) CROSS JOIN LATERAL (SELECT * FROM audit_event e WHERE e.target_type = t.tt AND e.target_id = t.ti");
            conds(&mut qb, true, true);
            qb.push(format!(" ORDER BY e.id {dir} LIMIT {lim}) e) u"));
            qb.push(format!(" ORDER BY id {dir} LIMIT {lim}"));
        }
        (None, Some(ids)) if ids.len() == 1 => {
            qb.push("SELECT * FROM audit_event e WHERE e.actor_id >= ")
                .push_bind(ids[0])
                .push(" AND e.actor_id <= ")
                .push_bind(ids[0]);
            conds(&mut qb, false, true);
            qb.push(format!(
                " ORDER BY e.actor_id {lead}, e.id {dir} LIMIT {lim}"
            ));
        }
        (None, Some(ids)) => {
            qb.push("SELECT * FROM (");
            by_actor(&mut qb, ids);
            qb.push(format!(") u ORDER BY id {dir} LIMIT {lim}"));
        }
        _ => match category {
            Some(c) => {
                qb.push("SELECT * FROM audit_event e WHERE audit_category(e.action) >= ")
                    .push_bind(c)
                    .push(" AND audit_category(e.action) <= ")
                    .push_bind(c);
                conds(&mut qb, false, false);
                qb.push(format!(
                    " ORDER BY audit_category(e.action) {lead}, e.id {dir} LIMIT {lim}"
                ));
            }
            None => {
                qb.push("SELECT * FROM audit_event e WHERE true");
                conds(&mut qb, false, false);
                qb.push(format!(" ORDER BY e.id {dir} LIMIT {lim}"));
            }
        },
    }
    qb.push(format!(
        ") e CROSS JOIN (SELECT {} AS z) z
           LEFT JOIN principal pr ON pr.id = e.actor_id
           LEFT JOIN person pe ON pe.id = e.actor_id
           LEFT JOIN agent ag ON ag.id = e.actor_id
          ORDER BY e.id {dir}",
        zone_sql()
    ));
    let mut rows: Vec<Row> = crate::timing::db(qb.build_query_as::<Row>().fetch_all(db)).await?;
    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    if back {
        rows.reverse();
    }
    let (next_before, prev_after) = if back {
        (
            rows.last().map(|r| r.id),
            if more {
                rows.first().map(|r| r.id)
            } else {
                None
            },
        )
    } else {
        (
            if more {
                rows.last().map(|r| r.id)
            } else {
                None
            },
            if f.before.is_some() {
                rows.first().map(|r| r.id)
            } else {
                None
            },
        )
    };
    Ok(Page {
        rows,
        next_before,
        prev_after,
    })
}

/// The latest `n` actions of one person or agent (P02 "Activity").
pub async fn latest_by(
    db: &sqlx::PgPool,
    viewer: Uuid,
    actor: Uuid,
    n: i64,
) -> ApiResult<Vec<Row>> {
    let f = Filter {
        who: Some(actor.to_string()),
        ..Filter::default()
    };
    Ok(load(db, viewer, &f, n).await?.rows)
}

async fn api(
    State(state): State<AppState>,
    me: CurrentPrincipal,
    Query(f): Query<Filter>,
) -> ApiResult<Json<Value>> {
    me.require(permissions::AUDIT_VIEW)?;
    let p = load(&state.db, me.id, &f, PAGE).await?;
    Ok(Json(json!({
        "items": p.rows.iter().map(Row::json).collect::<Vec<_>>(),
        "next_before": p.next_before,
        "prev_after": p.prev_after,
    })))
}

// --- The screen ------------------------------------------------------------------------------

pub struct Line {
    pub when: String,
    pub who: String,
    pub initials: String,
    pub agent: bool,
    pub who_href: String,
    pub words: String,
    pub item: String,
    pub item_href: String,
    pub from: &'static str,
}

#[derive(Template)]
#[template(path = "admin/people/audit.html")]
struct AuditPage {
    shell: Shell,
    lines: Vec<Line>,
    q: String,
    who: Vec<Choice>,
    actions: Vec<Choice>,
    days: Vec<Choice>,
    in_use: usize,
    summary: String,
    range: String,
    prev_href: String,
    next_href: String,
    export_href: String,
    zone: String,
    filtered: bool,
    error: String,
}

pub fn lines(rows: &[Row], clock: &Clock) -> Vec<Line> {
    rows.iter()
        .map(|r| {
            let who = r.who();
            Line {
                when: clock.stamp(r.local_at),
                initials: if r.actor_name.is_empty() {
                    String::new()
                } else {
                    fmt::initials(&who)
                },
                who_href: if r.actor_name.is_empty() {
                    String::new()
                } else if r.actor_agent {
                    format!("/admin/people/agents/{}", r.actor_id)
                } else {
                    format!("/admin/people/{}", r.actor_id)
                },
                who,
                agent: r.actor_agent,
                words: r.words(),
                item: r.item(),
                item_href: r.href().unwrap_or_default(),
                from: r.from_where(),
            }
        })
        .collect()
}

async fn page(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Query(f): Query<Filter>,
) -> Response {
    if let Err(r) = gate::require(&state, &me, permissions::AUDIT_VIEW, "the audit log").await {
        return r;
    }
    // The people who show on this site and this site's agents.
    let actors_sql = format!(
                "SELECT p.id, COALESCE(NULLIF(pe.name, ''), pe.email, a.name) AS name, p.kind = 'agent'
                   FROM principal p LEFT JOIN person pe ON pe.id = p.id LEFT JOIN agent a ON a.id = p.id
                  WHERE COALESCE(pe.status, a.status) <> 'invited' AND COALESCE(pe.email, '') NOT LIKE '%.invalid'
                    AND CASE WHEN a.id IS NOT NULL
                             THEN a.site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only())
                             ELSE {} END
                  ORDER BY p.kind DESC, lower(COALESCE(NULLIF(pe.name, ''), pe.email, a.name)) LIMIT 300",
        crate::auth::people::here_sql("p.id", 1)
    );
    let (loaded, clock, actors) = tokio::join!(
        load(&state.db, me.id, &f, PAGE),
        Clock::load(&state.db),
        crate::timing::db(
            sqlx::query_as::<_, (Uuid, String, bool)>(&actors_sql)
                .bind(crate::sites::current())
                .fetch_all(&state.db)
        )
    );
    let clock = match clock {
        Ok(c) => c,
        Err(e) => return gate::internal(e),
    };
    let actors = actors.unwrap_or_default();
    let (rows, next_before, prev_after, error) = match loaded {
        Ok(p) => (p.rows, p.next_before, p.prev_after, String::new()),
        Err(e) if e.status.is_client_error() => (vec![], None, None, e.message),
        Err(e) => return gate::internal(e.message),
    };
    let who = some(&f.who).unwrap_or("");
    let mut who_choices = vec![
        Choice::new("", "Everyone", "", who.is_empty()),
        Choice::new("people", "All people", "", who == "people"),
        Choice::new("agents", "All agents", "", who == "agents"),
    ];
    for (id, name, agent) in &actors {
        let v = id.to_string();
        let label = if *agent {
            format!("{name} (agent)")
        } else {
            name.clone()
        };
        who_choices.push(Choice::new(&v, &label, "", who == v));
    }
    let act = f.category().unwrap_or("");
    let mut actions = vec![Choice::new("", "Any action", "", act.is_empty())];
    actions.extend(
        CATEGORIES
            .iter()
            .map(|(k, l)| Choice::new(k, l, "", act == *k)),
    );
    let d = f.days().map(|d| d.to_string()).unwrap_or_default();
    let days: Vec<Choice> = RANGES
        .iter()
        .map(|(k, l)| Choice::new(k, l, "", d == *k))
        .collect();
    let base_q = f.query();
    let with = |extra: String| {
        let mut s = format!("{BASE}?");
        if !base_q.is_empty() {
            s.push_str(&base_q);
            s.push('&');
        }
        s.push_str(&extra);
        s
    };
    let p = f.p.unwrap_or(1).max(1);
    let start = (p - 1) * PAGE + 1;
    let range = if rows.is_empty() {
        String::new()
    } else {
        format!(
            "{}–{}",
            fmt::num(start),
            fmt::num(start + rows.len() as i64 - 1)
        )
    };
    let summary = {
        let mut parts = vec![];
        if let Some(c) = who_choices
            .iter()
            .find(|c| c.selected && !c.value.is_empty())
        {
            parts.push(c.label.clone());
        }
        if let Some(c) = actions.iter().find(|c| c.selected && !c.value.is_empty()) {
            parts.push(c.label.clone());
        }
        if let Some(d) = f.days() {
            parts.push(format!(
                "{} to {}",
                clock.day(Utc::now() - Duration::days(d)),
                clock.day(Utc::now())
            ));
        }
        if parts.is_empty() {
            "Everything, newest first".into()
        } else {
            parts.join(" · ")
        }
    };
    let filtered = f.in_use() > 0 || some(&f.q).is_some();
    let page = AuditPage {
        shell: gate::shell(&state, &me)
            .await
            .at(Section::People, "Audit log"),
        lines: lines(&rows, &clock),
        q: some(&f.q).unwrap_or("").to_owned(),
        who: who_choices,
        actions,
        days,
        in_use: f.in_use(),
        summary,
        range,
        prev_href: prev_after
            .map(|a| with(format!("after={a}&p={}", (p - 1).max(1))))
            .unwrap_or_default(),
        next_href: next_before
            .map(|b| with(format!("before={b}&p={}", p + 1)))
            .unwrap_or_default(),
        export_href: if base_q.is_empty() {
            format!("{BASE}/export")
        } else {
            format!("{BASE}/export?{base_q}")
        },
        zone: clock.zone.clone(),
        filtered,
        error,
    };
    gate::render(&page)
}

fn csv(s: &str) -> String {
    let s = s.trim_start_matches(['=', '+', '-', '@', '\t', '\r']);
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_owned()
    }
}

/// `GET …/export`: the filtered log as CSV, newest first, up to 10,000 rows.
async fn export(
    State(state): State<AppState>,
    SignedIn(me): SignedIn,
    Query(mut f): Query<Filter>,
) -> Response {
    if let Err(r) = gate::require(&state, &me, permissions::AUDIT_VIEW, "the audit log").await {
        return r;
    }
    f.after = None;
    let mut out = String::from("When (UTC),Who,Kind,Action,Item,From where,Action code\n");
    for _ in 0..10 {
        let p = match load(&state.db, me.id, &f, 1000).await {
            Ok(p) => p,
            Err(e) => return gate::api_problem(e),
        };
        for r in &p.rows {
            out.push_str(&format!(
                "{},{},{},{},{},{},{}\n",
                r.at.format("%Y-%m-%d %H:%M:%S"),
                csv(&r.who()),
                if r.actor_agent { "agent" } else { "person" },
                csv(&r.words()),
                csv(&r.item()),
                r.from_where(),
                csv(&r.action)
            ));
        }
        match p.next_before {
            Some(b) => f.before = Some(b),
            None => break,
        }
    }
    (
        [
            (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
            (
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"audit-log.csv\"",
            ),
        ],
        out,
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn floors_sort_below_ids_of_their_time() {
        let t = Utc.with_ymd_and_hms(2026, 12, 4, 9, 41, 0).unwrap();
        let floor = v7_floor(t);
        assert_eq!(floor.get_version_num(), 7);
        let id = Uuid::new_v7(uuid::Timestamp::from_unix(
            uuid::NoContext,
            t.timestamp() as u64,
            1,
        ));
        assert!(floor <= id);
        assert!(v7_floor(t + Duration::seconds(1)) > id);
    }

    #[test]
    fn action_words() {
        assert_eq!(words("content.publish", None), "Published");
        assert_eq!(
            words("person.update", Some(&json!({"status": "suspended"}))),
            "Turned off the account of"
        );
        assert_eq!(words("media.alt_text", None), "Alt text");
        assert_eq!(csv("=cmd"), "cmd");
        assert_eq!(csv("a,b"), "\"a,b\"");
    }
}
