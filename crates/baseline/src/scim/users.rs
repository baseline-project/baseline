//! `/scim/v2/Users`: people, as one site's provisioning knows them.
use super::filter::{CORE_USER, ENTERPRISE, get_ci, key_ci};
use super::{
    Client, ListQuery, ScimError, audit, changed, list_response, parse_id, run, scim_json, stamp,
    truthy,
};
use crate::AppState;
use crate::auth::mapping::{self, Mapping, Outcome};
use axum::{
    body::Bytes,
    extract::{OriginalUri, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(sqlx::FromRow, Debug)]
pub struct Row {
    pub id: Uuid,
    pub person_id: Uuid,
    pub user_name: String,
    pub external_id: Option<String>,
    pub active: bool,
    pub attrs: Value,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub name: String,
    pub email: String,
    pub status: String,
    pub groups: Value,
}

/// This client's users; `$1` provider, `$2` site.
const SELECT: &str =
    "SELECT su.id, su.person_id, su.user_name, su.external_id, su.active, su.attrs,
        su.created_at, su.updated_at, pe.name, pe.email, pe.status,
        COALESCE((SELECT json_agg(json_build_object('value', g.id, 'display', g.display_name)
                                  ORDER BY g.display_name)
                    FROM scim_member m JOIN scim_group g ON g.id = m.group_id
                   WHERE m.user_id = su.id), '[]'::json) AS groups
   FROM scim_user su JOIN person pe ON pe.id = su.person_id
  WHERE su.provider_id = $1 AND su.site_id = $2 AND su.deleted_at IS NULL";

/// The SCIM resource for a row.
pub fn resource(c: &Client, r: &Row) -> Value {
    let mut v = match &r.attrs {
        Value::Object(o) => o.clone(),
        _ => Map::new(),
    };
    let mut schemas = vec![json!(CORE_USER)];
    if key_ci(&v, ENTERPRISE).is_some() {
        schemas.push(json!(ENTERPRISE));
    }
    v.insert("schemas".into(), Value::Array(schemas));
    v.insert("id".into(), json!(r.id));
    v.insert("userName".into(), json!(r.user_name));
    if let Some(x) = &r.external_id {
        v.insert("externalId".into(), json!(x));
    }
    v.insert("active".into(), json!(r.active));
    if key_ci(&v, "name").is_none() && !r.name.is_empty() {
        v.insert("name".into(), json!({"formatted": r.name}));
    }
    if key_ci(&v, "displayName").is_none() && !r.name.is_empty() {
        v.insert("displayName".into(), json!(r.name));
    }
    if key_ci(&v, "emails").is_none() {
        v.insert(
            "emails".into(),
            json!([{"value": r.email, "type": "work", "primary": true}]),
        );
    }
    let groups: Vec<Value> = r
        .groups
        .as_array()
        .map(|gs| {
            gs.iter()
                .map(|g| {
                    let mut g = g.clone();
                    if let Some(id) = g["value"].as_str() {
                        g["$ref"] = json!(format!("{}/Groups/{id}", c.base));
                    }
                    g
                })
                .collect()
        })
        .unwrap_or_default();
    v.insert("groups".into(), Value::Array(groups));
    v.insert(
        "meta".into(),
        json!({
            "resourceType": "User",
            "created": stamp(r.created_at),
            "lastModified": stamp(r.updated_at),
            "location": c.location("Users", r.id),
        }),
    );
    Value::Object(v)
}

/// The resource as PATCH works on it: what was sent, with the email and name it stands for.
fn patchable(r: &Row) -> Value {
    let mut v = match &r.attrs {
        Value::Object(o) => o.clone(),
        _ => Map::new(),
    };
    v.insert("userName".into(), json!(r.user_name));
    if let Some(x) = &r.external_id {
        v.insert("externalId".into(), json!(x));
    }
    v.insert("active".into(), json!(r.active));
    if key_ci(&v, "emails").is_none() {
        v.insert(
            "emails".into(),
            json!([{"value": r.email, "type": "work", "primary": true}]),
        );
    }
    Value::Object(v)
}

pub async fn fetch(
    conn: &mut PgConnection,
    c: &Client,
    id: Uuid,
) -> Result<Option<Row>, ScimError> {
    Ok(crate::timing::db(
        sqlx::query_as::<_, Row>(&format!("{SELECT} AND su.id = $3"))
            .bind(c.provider_id)
            .bind(c.site_id)
            .bind(id)
            .fetch_optional(&mut *conn),
    )
    .await?)
}

// ---- What a body asks for -------------------------------------------------------------------

/// A user body, read.
#[derive(Debug, Clone)]
pub struct Wanted {
    pub user_name: String,
    pub external_id: Option<String>,
    pub active: bool,
    pub email: String,
    pub name: String,
    /// Everything else that was sent, kept to give back.
    pub attrs: Value,
}

/// Attributes kept in columns or made by Baseline, not in `attrs`.
const NOT_ATTRS: &[&str] = &[
    "id",
    "meta",
    "schemas",
    "userName",
    "externalId",
    "active",
    "groups",
    "password",
];

/// "Sam Lee (sam.lee@portalder.gov)", or the email alone when there is no name.
fn who_of(w: &Wanted) -> String {
    if w.name.is_empty() {
        w.email.clone()
    } else {
        format!("{} ({})", w.name, w.email)
    }
}

pub fn normalize_email(e: &str) -> Option<String> {
    let e = e.trim().to_lowercase();
    let ok = e.split_once('@').is_some_and(|(l, d)| {
        !l.is_empty() && d.contains('.') && !d.starts_with('.') && !d.ends_with('.')
    }) && !e.contains(char::is_whitespace)
        && e.len() <= 254;
    ok.then_some(e)
}

pub fn wanted(v: &Value) -> Result<Wanted, ScimError> {
    if !v.is_object() {
        return Err(ScimError::bad("invalidSyntax", "A user is a JSON object."));
    }
    let s = |k: &str| {
        get_ci(v, k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    let user_name = s("userName")
        .ok_or_else(|| ScimError::bad("invalidValue", "userName is required."))?
        .to_owned();
    let active = match get_ci(v, "active") {
        None | Some(Value::Null) => true,
        Some(a) => {
            truthy(a).ok_or_else(|| ScimError::bad("invalidValue", "active is true or false."))?
        }
    };
    // The primary email, else the work one, else the first; else a userName that is one.
    let emails: Vec<&Value> = get_ci(v, "emails")
        .and_then(Value::as_array)
        .map(|a| a.iter().collect())
        .unwrap_or_default();
    let pick = emails
        .iter()
        .find(|e| get_ci(e, "primary").and_then(truthy) == Some(true))
        .or_else(|| {
            emails.iter().find(|e| {
                get_ci(e, "type")
                    .and_then(Value::as_str)
                    .is_some_and(|t| t.eq_ignore_ascii_case("work"))
            })
        })
        .or_else(|| emails.first())
        .and_then(|e| get_ci(e, "value"))
        .and_then(Value::as_str);
    let email = pick
        .and_then(normalize_email)
        .or_else(|| normalize_email(&user_name))
        .ok_or_else(|| {
            ScimError::bad(
                "invalidValue",
                "Baseline needs an email address, in emails or as the userName.",
            )
        })?;
    let formatted = s("name.formatted").map(str::to_owned);
    let parts = [s("name.givenName"), s("name.familyName")]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" ");
    let name = formatted
        .or_else(|| (!parts.is_empty()).then_some(parts))
        .or_else(|| s("displayName").map(str::to_owned))
        .unwrap_or_default();
    let mut attrs = v.as_object().cloned().unwrap_or_default();
    attrs.retain(|k, _| !NOT_ATTRS.iter().any(|n| n.eq_ignore_ascii_case(k)));
    Ok(Wanted {
        user_name,
        external_id: s("externalId").map(str::to_owned),
        active,
        email,
        name,
        attrs: Value::Object(attrs),
    })
}

// ---- The person behind a user ---------------------------------------------------------------

#[derive(sqlx::FromRow)]
struct Account {
    name: String,
    email: String,
    status: String,
    /// The account is this site's provisioning's to change: no role on another site, not
    /// provisioned by anyone else, not an install administrator.
    may_change: bool,
    /// And turning it off would not leave nobody with emergency access.
    may_turn_off: bool,
}

async fn account(conn: &mut PgConnection, c: &Client, person: Uuid) -> Result<Account, ScimError> {
    Ok(crate::timing::db(
        sqlx::query_as::<_, Account>(
            "WITH p AS (
               SELECT pe.name, pe.email, pe.status, pe.emergency_access,
                      NOT pe.install_admin
                  AND NOT EXISTS (SELECT 1 FROM principal_role pr WHERE pr.principal_id = pe.id
                                     AND pr.site_id IS DISTINCT FROM $2)
                  AND NOT EXISTS (SELECT 1 FROM scim_user o WHERE o.person_id = pe.id
                                     AND o.deleted_at IS NULL
                                     AND (o.provider_id <> $3 OR o.site_id <> $2)) AS may_change
                 FROM person pe WHERE pe.id = $1 FOR UPDATE)
             SELECT name, email, status, may_change,
                    may_change AND NOT (emergency_access AND
                       (SELECT count(*) FROM person WHERE emergency_access AND status = 'active') <= 1)
                    AS may_turn_off
               FROM p",
        )
        .bind(person)
        .bind(c.site_id)
        .bind(c.provider_id)
        .fetch_one(&mut *conn),
    )
    .await?)
}

/// Brings the person's account in line: name and email when the account is this
/// provisioning's to change, on or off, and sessions ended when off. Returns what changed,
/// for the audit log.
async fn settle_account(
    conn: &mut PgConnection,
    c: &Client,
    person: Uuid,
    name: Option<&str>,
    email: Option<&str>,
    active: bool,
) -> Result<(Map<String, Value>, String), ScimError> {
    let a = account(conn, c, person).await?;
    let mut changes = Map::new();
    let mut new_name = a.name.clone();
    let mut new_email = a.email.clone();
    let mut new_status = a.status.clone();
    if a.may_change {
        if let Some(n) = name.filter(|n| !n.is_empty() && *n != a.name) {
            new_name = n.to_owned();
            changes.insert("name".into(), json!(n));
        }
        if let Some(e) = email.filter(|e| !e.eq_ignore_ascii_case(&a.email)) {
            new_email = e.to_owned();
            changes.insert("email".into(), json!(e));
        }
    }
    if !active {
        if a.may_turn_off && a.status != "suspended" {
            new_status = "suspended".into();
            changes.insert("status".into(), json!("suspended"));
        }
        // Turned off here: whatever they had open ends now.
        crate::timing::db(
            sqlx::query("DELETE FROM auth_session WHERE principal_id = $1")
                .bind(person)
                .execute(&mut *conn),
        )
        .await?;
    } else if a.may_change && a.status != "active" {
        new_status = "active".into();
        changes.insert("status".into(), json!("active"));
    }
    if !changes.is_empty() {
        crate::timing::db(
            sqlx::query(
                "UPDATE person SET name = $2, email = $3, status = $4, updated_at = now() WHERE id = $1",
            )
            .bind(person)
            .bind(&new_name)
            .bind(&new_email)
            .bind(&new_status)
            .execute(&mut *conn),
        )
        .await
        .map_err(|e| match ScimError::from(e) {
            e if e.status == StatusCode::CONFLICT => {
                ScimError::conflict(format!("Someone else already uses {new_email}."))
            }
            e => e,
        })?;
    }
    let who = if new_name.is_empty() {
        new_email
    } else {
        new_name
    };
    Ok((changes, who))
}

/// The roles this provider gives the person on this site, by name.
async fn sso_roles(
    conn: &mut PgConnection,
    c: &Client,
    person: Uuid,
) -> Result<Vec<String>, ScimError> {
    Ok(crate::timing::db(
        sqlx::query_scalar(
            "SELECT r.name FROM principal_role pr JOIN role r ON r.id = pr.role_id
              WHERE pr.principal_id = $1 AND pr.source = 'sso' AND pr.provider_id = $2
                AND pr.site_id = $3
              ORDER BY r.name",
        )
        .bind(person)
        .bind(c.provider_id)
        .bind(c.site_id)
        .fetch_all(&mut *conn),
    )
    .await?)
}

/// Re-applies role mapping (P12) for one user from their groups here: what a sign-in does with
/// the groups claim. A user turned off or deleted gets nothing from this provider here. Returns
/// whether their roles changed.
pub async fn sync_roles(
    conn: &mut PgConnection,
    c: &Client,
    m: &Mapping,
    user: Uuid,
) -> Result<bool, ScimError> {
    let (person, live, groups): (Uuid, bool, Vec<String>) = crate::timing::db(
        sqlx::query_as(
            "SELECT su.person_id, su.active AND su.deleted_at IS NULL,
                    ARRAY(SELECT g.display_name FROM scim_member mb JOIN scim_group g ON g.id = mb.group_id
                           WHERE mb.user_id = su.id ORDER BY g.display_name)
               FROM scim_user su WHERE su.id = $1",
        )
        .bind(user)
        .fetch_one(&mut *conn),
    )
    .await?;
    let before = sso_roles(conn, c, person).await?;
    let outcome = if live {
        mapping::resolve(&m.rules, m.default_role_id, &groups)
    } else {
        Outcome {
            grants: vec![],
            used_default: false,
        }
    };
    mapping::apply(
        conn,
        person,
        c.provider_id,
        &outcome,
        m.remove_stale_roles || !live,
    )
    .await?;
    let after = sso_roles(conn, c, person).await?;
    if before == after {
        return Ok(false);
    }
    audit(
        &mut *conn,
        c,
        "person.roles",
        "principal",
        person,
        json!({"roles": after, "groups": groups, "provider_id": c.provider_id, "via": "scim"}),
    )
    .await?;
    Ok(true)
}

pub async fn load_mapping(state: &AppState, c: &Client) -> Result<Mapping, ScimError> {
    mapping::load(&state.db, c.provider_id)
        .await?
        .ok_or_else(|| ScimError::unauthorized("This provider was removed."))
}

/// Whether `w` is what the user and their account already are: providers resend unchanged
/// users, and that needs no lock and no write.
fn unchanged(row: &Row, w: &Wanted) -> bool {
    row.user_name == w.user_name
        && row.external_id == w.external_id
        && row.active == w.active
        && row.attrs == w.attrs
        && row.email.eq_ignore_ascii_case(&w.email)
        && (w.name.is_empty() || row.name == w.name)
        && row.status == if w.active { "active" } else { "suspended" }
}

/// The user as it stands, without a lock.
async fn peek(state: &AppState, c: &Client, id: &str) -> Result<Row, ScimError> {
    let id = parse_id(id, "user")?;
    let mut conn = crate::timing::db(state.db.acquire()).await?;
    fetch(&mut conn, c, id)
        .await?
        .ok_or_else(|| ScimError::not_found("user"))
}

/// Saves `w` onto an existing user, and everything that follows from it.
async fn update(
    conn: &mut PgConnection,
    c: &Client,
    m: &Mapping,
    row: &Row,
    w: Wanted,
) -> Result<(), ScimError> {
    // Providers resend what they already sent; nothing to write then.
    let same = row.user_name == w.user_name
        && row.external_id == w.external_id
        && row.active == w.active
        && row.attrs == w.attrs;
    if !same {
        update_row(conn, row, &w).await?;
    }
    let (changes, who) = settle_account(
        conn,
        c,
        row.person_id,
        Some(&w.name),
        Some(&w.email),
        w.active,
    )
    .await?;
    let roles = sync_roles(conn, c, m, row.id).await?;
    if same && changes.is_empty() && !roles {
        return Ok(());
    }
    let words = if !changes.is_empty() {
        audit(
            &mut *conn,
            c,
            "person.update",
            "person",
            row.person_id,
            Value::Object(changes.clone()),
        )
        .await?;
        match changes.get("status").and_then(Value::as_str) {
            Some("suspended") => format!("Turned off the account of {who}"),
            Some("active") => format!("Turned on the account of {who}"),
            _ => format!("Changed the details of {who}"),
        }
    } else if row.active && !w.active {
        format!("Turned off {who} here")
    } else if roles {
        format!("Changed the roles of {who}")
    } else {
        format!("Updated {who}")
    };
    changed(&mut *conn, c, &words).await
}

async fn update_row(conn: &mut PgConnection, row: &Row, w: &Wanted) -> Result<(), ScimError> {
    crate::timing::db(
        sqlx::query(
            "UPDATE scim_user SET user_name = $2, external_id = $3, active = $4, attrs = $5,
                    updated_at = now() WHERE id = $1",
        )
        .bind(row.id)
        .bind(&w.user_name)
        .bind(&w.external_id)
        .bind(w.active)
        .bind(&w.attrs)
        .execute(&mut *conn),
    )
    .await
    .map_err(|e| match ScimError::from(e) {
        e if e.status == StatusCode::CONFLICT => ScimError::conflict(format!(
            "Another user here already has the userName {}.",
            w.user_name
        )),
        e => e,
    })?;
    Ok(())
}

fn created(c: &Client, r: &Row) -> Response {
    let mut res = scim_json(StatusCode::CREATED, &resource(c, r));
    if let Ok(v) = HeaderValue::from_str(&c.location("Users", r.id)) {
        res.headers_mut().insert(header::LOCATION, v);
    }
    res
}

// ---- Handlers -------------------------------------------------------------------------------

/// `GET /scim/v2/Users`: with `filter=userName eq "…"` (or externalId, id, emails), paged.
pub async fn list(
    State(state): State<AppState>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Query(q): Query<ListQuery>,
) -> Response {
    run(&state.clone(), &headers, "GET", &uri, |c| async move {
        let (start, count) = q.paging()?;
        let filter = q.filter()?;
        let cond = match &filter {
            None => "",
            Some(f) => match f.attr.to_ascii_lowercase().as_str() {
                "username" => " AND lower(su.user_name) = lower($3)",
                "externalid" => " AND su.external_id = $3",
                "id" => " AND su.id::text = lower($3)",
                "emails" | "emails.value" => " AND lower(pe.email) = lower($3)",
                _ => {
                    return Err(super::filter::filter_error(
                        q.filter.as_deref().unwrap_or_default(),
                    ));
                }
            },
        };
        let arg = filter.as_ref().map(|f| f.text()).unwrap_or_default();
        let rows = if count == 0 {
            vec![]
        } else {
            crate::timing::db(
                sqlx::query_as::<_, Row>(&format!(
                    "{SELECT} AND $3::text IS NOT NULL{cond} ORDER BY su.id OFFSET $4 LIMIT $5"
                ))
                .bind(c.provider_id)
                .bind(c.site_id)
                .bind(&arg)
                .bind(start - 1)
                .bind(count)
                .fetch_all(&state.db),
            )
            .await?
        };
        // The total needs its own count only when this page may not hold everything.
        let total = if start == 1 && (rows.len() as i64) < count {
            rows.len() as i64
        } else {
            crate::timing::db(
                sqlx::query_scalar::<_, i64>(&format!(
                    "SELECT count(*) FROM scim_user su JOIN person pe ON pe.id = su.person_id
                      WHERE su.provider_id = $1 AND su.site_id = $2 AND su.deleted_at IS NULL
                        AND ($3::text IS NOT NULL){cond}"
                ))
                .bind(c.provider_id)
                .bind(c.site_id)
                .bind(&arg)
                .fetch_one(&state.db),
            )
            .await?
        };
        Ok(list_response(
            total,
            start,
            rows.iter().map(|r| resource(&c, r)).collect(),
        ))
    })
    .await
}

/// `GET /scim/v2/Users/{id}`.
pub async fn get_one(
    State(state): State<AppState>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Path(id): Path<String>,
) -> Response {
    run(&state.clone(), &headers, "GET", &uri, |c| async move {
        let id = parse_id(&id, "user")?;
        let mut conn = crate::timing::db(state.db.acquire()).await?;
        let row = fetch(&mut conn, &c, id)
            .await?
            .ok_or_else(|| ScimError::not_found("user"))?;
        Ok(scim_json(StatusCode::OK, &resource(&c, &row)))
    })
    .await
}

/// `POST /scim/v2/Users`: a new person, or one Baseline already has (by email) linked.
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Response {
    run(&state.clone(), &headers, "POST", &uri, |c| async move {
        let w = wanted(&super::body_json(&body)?)?;
        let mut tx = crate::timing::db(state.db.begin()).await?;
        // Named as Baseline knows them: the person already here.
        let taken: Option<(String, String)> = crate::timing::db(
            sqlx::query_as(
                "SELECT pe.name, pe.email FROM scim_user su JOIN person pe ON pe.id = su.person_id
                  WHERE su.provider_id = $1 AND su.site_id = $2
                    AND lower(su.user_name) = lower($3) AND su.deleted_at IS NULL",
            )
            .bind(c.provider_id)
            .bind(c.site_id)
            .bind(&w.user_name)
            .fetch_optional(&mut *tx),
        )
        .await?;
        if let Some((name, email)) = taken {
            let who = if name.is_empty() {
                email
            } else {
                format!("{name} ({email})")
            };
            return Err(ScimError::conflict(format!("{who} is already here.")));
        }
        let m = load_mapping(&state, &c).await?;
        let existing: Option<Uuid> = crate::timing::db(
            sqlx::query_scalar("SELECT id FROM person WHERE lower(email) = $1 FOR UPDATE")
                .bind(&w.email)
                .fetch_optional(&mut *tx),
        )
        .await?;
        let (person, linked) = match existing {
            Some(p) => (p, true),
            None => {
                let status = if w.active { "active" } else { "suspended" };
                let p =
                    crate::auth::people::create_person(&mut tx, &w.name, &w.email, status).await?;
                (p, false)
            }
        };
        // One user per person here: a deleted one comes back; a live one is a conflict.
        let prior: Option<(Uuid, bool)> = crate::timing::db(
            sqlx::query_as(
                "SELECT id, deleted_at IS NOT NULL FROM scim_user
                  WHERE provider_id = $1 AND site_id = $2 AND person_id = $3 FOR UPDATE",
            )
            .bind(c.provider_id)
            .bind(c.site_id)
            .bind(person)
            .fetch_optional(&mut *tx),
        )
        .await?;
        let id = match prior {
            Some((_, false)) => {
                return Err(ScimError::conflict(format!(
                    "{} is already here, under another userName.",
                    who_of(&w)
                )));
            }
            Some((id, true)) => {
                crate::timing::db(
                    sqlx::query(
                        "UPDATE scim_user SET deleted_at = NULL, user_name = $2, external_id = $3,
                                active = $4, attrs = $5, updated_at = now() WHERE id = $1",
                    )
                    .bind(id)
                    .bind(&w.user_name)
                    .bind(&w.external_id)
                    .bind(w.active)
                    .bind(&w.attrs)
                    .execute(&mut *tx),
                )
                .await?;
                id
            }
            None => {
                let id = Uuid::now_v7();
                crate::timing::db(
                    sqlx::query(
                        "INSERT INTO scim_user (id, provider_id, site_id, person_id, user_name,
                                                external_id, active, attrs)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
                    )
                    .bind(id)
                    .bind(c.provider_id)
                    .bind(c.site_id)
                    .bind(person)
                    .bind(&w.user_name)
                    .bind(&w.external_id)
                    .bind(w.active)
                    .bind(&w.attrs)
                    .execute(&mut *tx),
                )
                .await?;
                id
            }
        };
        let (changes, who) = if linked {
            settle_account(&mut tx, &c, person, Some(&w.name), None, w.active).await?
        } else {
            (
                Map::new(),
                if w.name.is_empty() {
                    w.email.clone()
                } else {
                    w.name.clone()
                },
            )
        };
        audit(
            &mut *tx,
            &c,
            "person.provision",
            "person",
            person,
            json!({"user_name": w.user_name, "external_id": w.external_id, "active": w.active,
                   "linked": linked, "changes": changes}),
        )
        .await?;
        sync_roles(&mut tx, &c, &m, id).await?;
        changed(&mut *tx, &c, &format!("Added {who}")).await?;
        let row = fetch(&mut tx, &c, id)
            .await?
            .ok_or_else(|| ScimError::internal("user vanished"))?;
        crate::timing::db(tx.commit()).await?;
        Ok(created(&c, &row))
    })
    .await
}

async fn locked(conn: &mut PgConnection, c: &Client, id: &str) -> Result<Row, ScimError> {
    let id = parse_id(id, "user")?;
    crate::timing::db(
        sqlx::query("SELECT 1 FROM scim_user WHERE id = $1 AND provider_id = $2 AND site_id = $3 FOR UPDATE")
            .bind(id)
            .bind(c.provider_id)
            .bind(c.site_id)
            .execute(&mut *conn),
    )
    .await?;
    fetch(conn, c, id)
        .await?
        .ok_or_else(|| ScimError::not_found("user"))
}

/// `PUT /scim/v2/Users/{id}`: replaces the user.
pub async fn replace(
    State(state): State<AppState>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    run(&state.clone(), &headers, "PUT", &uri, |c| async move {
        let w = wanted(&super::body_json(&body)?)?;
        let now = peek(&state, &c, &id).await?;
        if unchanged(&now, &w) {
            return Ok(scim_json(StatusCode::OK, &resource(&c, &now)));
        }
        let m = load_mapping(&state, &c).await?;
        let mut tx = crate::timing::db(state.db.begin()).await?;
        let row = locked(&mut tx, &c, &id).await?;
        update(&mut tx, &c, &m, &row, w).await?;
        let row = fetch(&mut tx, &c, row.id)
            .await?
            .ok_or_else(|| ScimError::not_found("user"))?;
        crate::timing::db(tx.commit()).await?;
        Ok(scim_json(StatusCode::OK, &resource(&c, &row)))
    })
    .await
}

/// `PATCH /scim/v2/Users/{id}`: Entra's and Okta's operations (`super::patch`).
pub async fn patch(
    State(state): State<AppState>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    run(&state.clone(), &headers, "PATCH", &uri, |c| async move {
        let ops = super::patch::parse(&super::body_json(&body)?)?;
        let patched = |row: &Row| -> Result<Wanted, ScimError> {
            let mut doc = patchable(row);
            for op in &ops {
                super::patch::apply(&mut doc, op)?;
            }
            wanted(&doc)
        };
        let now = peek(&state, &c, &id).await?;
        if unchanged(&now, &patched(&now)?) {
            return Ok(scim_json(StatusCode::OK, &resource(&c, &now)));
        }
        let m = load_mapping(&state, &c).await?;
        let mut tx = crate::timing::db(state.db.begin()).await?;
        let row = locked(&mut tx, &c, &id).await?;
        update(&mut tx, &c, &m, &row, patched(&row)?).await?;
        let row = fetch(&mut tx, &c, row.id)
            .await?
            .ok_or_else(|| ScimError::not_found("user"))?;
        crate::timing::db(tx.commit()).await?;
        Ok(scim_json(StatusCode::OK, &resource(&c, &row)))
    })
    .await
}

/// `DELETE /scim/v2/Users/{id}`: the person is turned off, never deleted. The user leaves its
/// groups and is gone from SCIM; a later POST with the same person brings it back.
pub async fn remove(
    State(state): State<AppState>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Path(id): Path<String>,
) -> Response {
    run(&state.clone(), &headers, "DELETE", &uri, |c| async move {
        let m = load_mapping(&state, &c).await?;
        let mut tx = crate::timing::db(state.db.begin()).await?;
        let row = locked(&mut tx, &c, &id).await?;
        crate::timing::db(
            sqlx::query(
                "WITH gone AS (DELETE FROM scim_member WHERE user_id = $1)
                 UPDATE scim_user SET deleted_at = now(), active = false, updated_at = now() WHERE id = $1",
            )
            .bind(row.id)
            .execute(&mut *tx),
        )
        .await?;
        let (changes, who) = settle_account(&mut tx, &c, row.person_id, None, None, false).await?;
        // Turned off, or (an account this provisioning may not turn off) only taken off it.
        let mut after = changes;
        after.insert("deleted".into(), json!(true));
        let action = if after.contains_key("status") {
            "person.update"
        } else {
            "person.deprovision"
        };
        audit(&mut *tx, &c, action, "person", row.person_id, Value::Object(after)).await?;
        sync_roles(&mut tx, &c, &m, row.id).await?;
        changed(&mut *tx, &c, &format!("Removed {who}")).await?;
        crate::timing::db(tx.commit()).await?;
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_entra_and_okta_users() {
        let w = wanted(&serde_json::from_str(super::super::fixtures::ENTRA_CREATE_USER).unwrap())
            .unwrap();
        assert_eq!(w.user_name, "Sam.Lee@portalder.gov");
        assert_eq!(w.email, "sam.lee@portalder.gov");
        assert_eq!(w.name, "Sam Lee");
        assert_eq!(
            w.external_id.as_deref(),
            Some("8c1d7b2e-5f4a-4c2b-9e3d-2a7f1b6c0d91")
        );
        assert!(w.active);
        assert!(w.attrs.get(ENTERPRISE).is_some());
        assert!(w.attrs.get("userName").is_none());

        let w = wanted(&serde_json::from_str(super::super::fixtures::OKTA_CREATE_USER).unwrap())
            .unwrap();
        assert_eq!(w.email, "rae.okafor@portalder.gov");
        assert_eq!(w.name, "Rae Okafor");
        assert!(w.attrs.get("password").is_none());

        let bad = json!({"userName": "no email here"});
        assert_eq!(wanted(&bad).unwrap_err().scim_type, Some("invalidValue"));
        let bad = json!({"emails": [{"value": "a@b.org"}]});
        assert!(wanted(&bad).is_err());
        let off = json!({"userName": "a@b.org", "active": "False"});
        assert!(!wanted(&off).unwrap().active);
    }
}
