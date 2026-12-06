//! `/scim/v2/Groups`: the provider's groups on this site. A group gives roles through the
//! provider's role mapping (P12), matched by display name; one no rule names gives nothing.
use super::filter::{CORE_GROUP, get_ci, key_ci};
use super::patch::{self, Kind};
use super::users::{load_mapping, sync_roles};
use super::{
    Client, ListQuery, ScimError, audit, changed, list_response, parse_id, run, scim_json, stamp,
};
use crate::AppState;
use crate::auth::mapping::Mapping;
use axum::{
    body::Bytes,
    extract::{OriginalUri, Path, Query, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(sqlx::FromRow, Debug)]
pub struct Row {
    pub id: Uuid,
    pub display_name: String,
    pub external_id: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// `None` when the query left members out.
    pub members: Option<Value>,
}

fn select(members: bool) -> String {
    let members = if members {
        "COALESCE((SELECT json_agg(json_build_object('value', su.id,
                        'display', COALESCE(NULLIF(pe.name, ''), pe.email)) ORDER BY su.id)
                    FROM scim_member mb JOIN scim_user su ON su.id = mb.user_id
                    JOIN person pe ON pe.id = su.person_id
                   WHERE mb.group_id = g.id), '[]'::json)"
    } else {
        "NULL::json"
    };
    format!(
        "SELECT g.id, g.display_name, g.external_id, g.created_at, g.updated_at, {members} AS members
           FROM scim_group g WHERE g.provider_id = $1 AND g.site_id = $2"
    )
}

pub fn resource(c: &Client, r: &Row) -> Value {
    let mut v = json!({
        "schemas": [CORE_GROUP],
        "id": r.id,
        "displayName": r.display_name,
        "meta": {
            "resourceType": "Group",
            "created": stamp(r.created_at),
            "lastModified": stamp(r.updated_at),
            "location": c.location("Groups", r.id),
        },
    });
    if let Some(x) = &r.external_id {
        v["externalId"] = json!(x);
    }
    if let Some(ms) = r.members.as_ref().and_then(Value::as_array) {
        let ms: Vec<Value> = ms
            .iter()
            .map(|m| {
                let mut m = m.clone();
                if let Some(id) = m["value"].as_str() {
                    m["$ref"] = json!(format!("{}/Users/{id}", c.base));
                }
                m
            })
            .collect();
        v["members"] = Value::Array(ms);
    }
    v
}

async fn fetch(
    conn: &mut PgConnection,
    c: &Client,
    id: Uuid,
    members: bool,
) -> Result<Option<Row>, ScimError> {
    Ok(crate::timing::db(
        sqlx::query_as::<_, Row>(&format!("{} AND g.id = $3", select(members)))
            .bind(c.provider_id)
            .bind(c.site_id)
            .bind(id)
            .fetch_optional(&mut *conn),
    )
    .await?)
}

/// The `value`s of a members list (an array of `{value}`, or one such object).
fn member_values(v: &Value) -> Vec<String> {
    let one = |m: &Value| -> Option<String> {
        match m {
            Value::String(s) => Some(s.clone()),
            _ => get_ci(m, "value")
                .and_then(Value::as_str)
                .map(str::to_owned),
        }
    };
    match v {
        Value::Array(a) => a.iter().filter_map(one).collect(),
        Value::Null => vec![],
        m => one(m).into_iter().collect(),
    }
}

/// This client's live users among `values`; any other id is refused.
async fn members_here(
    conn: &mut PgConnection,
    c: &Client,
    values: &[String],
) -> Result<BTreeSet<Uuid>, ScimError> {
    let mut ids = BTreeSet::new();
    for v in values {
        ids.insert(v.trim().parse::<Uuid>().map_err(|_| {
            ScimError::bad("invalidValue", format!("No user with the id {v} here."))
        })?);
    }
    if ids.is_empty() {
        return Ok(ids);
    }
    let want: Vec<Uuid> = ids.iter().copied().collect();
    let found: Vec<Uuid> = crate::timing::db(
        sqlx::query_scalar(
            "SELECT id FROM scim_user WHERE provider_id = $1 AND site_id = $2
                AND deleted_at IS NULL AND id = ANY($3)",
        )
        .bind(c.provider_id)
        .bind(c.site_id)
        .bind(&want)
        .fetch_all(&mut *conn),
    )
    .await?;
    if let Some(missing) = want.iter().find(|w| !found.contains(w)) {
        return Err(ScimError::bad(
            "invalidValue",
            format!("No user with the id {missing} here."),
        ));
    }
    Ok(ids)
}

async fn current_members(
    conn: &mut PgConnection,
    group: Uuid,
) -> Result<BTreeSet<Uuid>, ScimError> {
    Ok(crate::timing::db(
        sqlx::query_scalar::<_, Uuid>("SELECT user_id FROM scim_member WHERE group_id = $1")
            .bind(group)
            .fetch_all(&mut *conn),
    )
    .await?
    .into_iter()
    .collect())
}

/// Makes the group's members `want`, and re-applies role mapping for everyone whose groups
/// changed (everyone in it, old and new, when `renamed`).
async fn settle(
    conn: &mut PgConnection,
    c: &Client,
    m: &Mapping,
    group: Uuid,
    before: &BTreeSet<Uuid>,
    want: &BTreeSet<Uuid>,
    renamed: bool,
) -> Result<usize, ScimError> {
    let gone: Vec<Uuid> = before.difference(want).copied().collect();
    let new: Vec<Uuid> = want.difference(before).copied().collect();
    if !gone.is_empty() {
        crate::timing::db(
            sqlx::query("DELETE FROM scim_member WHERE group_id = $1 AND user_id = ANY($2)")
                .bind(group)
                .bind(&gone)
                .execute(&mut *conn),
        )
        .await?;
    }
    if !new.is_empty() {
        crate::timing::db(
            sqlx::query(
                "INSERT INTO scim_member (group_id, user_id) SELECT $1, u FROM unnest($2::uuid[]) u
                 ON CONFLICT DO NOTHING",
            )
            .bind(group)
            .bind(&new)
            .execute(&mut *conn),
        )
        .await?;
    }
    let touched: BTreeSet<Uuid> = if renamed {
        before.union(want).copied().collect()
    } else {
        gone.iter().chain(new.iter()).copied().collect()
    };
    let mut changed_roles = 0;
    for u in touched {
        if sync_roles(conn, c, m, u).await? {
            changed_roles += 1;
        }
    }
    Ok(changed_roles)
}

/// What a group body asks for.
struct Wanted {
    display_name: String,
    external_id: Option<String>,
    members: Vec<String>,
}

fn wanted(v: &Value) -> Result<Wanted, ScimError> {
    let s = |k: &str| {
        get_ci(v, k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    };
    Ok(Wanted {
        display_name: s("displayName")
            .ok_or_else(|| ScimError::bad("invalidValue", "displayName is required."))?
            .to_owned(),
        external_id: s("externalId").map(str::to_owned),
        members: get_ci(v, "members").map(member_values).unwrap_or_default(),
    })
}

fn mapped(m: &Mapping, name: &str) -> bool {
    m.rules.iter().any(|r| r.group.trim() == name.trim())
}

fn name_taken(name: &str) -> impl FnOnce(ScimError) -> ScimError + '_ {
    move |e| {
        if e.status == StatusCode::CONFLICT {
            ScimError::conflict(format!("A group named {name} already exists here."))
        } else {
            e
        }
    }
}

// ---- Handlers -------------------------------------------------------------------------------

/// `GET /scim/v2/Groups`: with `filter=displayName eq "…"` (or externalId, id), paged;
/// `excludedAttributes=members` leaves the members out.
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
                "displayname" => " AND lower(g.display_name) = lower($3)",
                "externalid" => " AND g.external_id = $3",
                "id" => " AND g.id::text = lower($3)",
                _ => {
                    return Err(ScimError::bad(
                        "invalidFilter",
                        format!(
                            "Groups can be filtered by displayName, externalId or id, not {}.",
                            f.attr
                        ),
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
                    "{} AND $3::text IS NOT NULL{cond} ORDER BY g.id OFFSET $4 LIMIT $5",
                    select(!q.leaves_out("members"))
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
        let total = if start == 1 && (rows.len() as i64) < count {
            rows.len() as i64
        } else {
            crate::timing::db(
                sqlx::query_scalar::<_, i64>(&format!(
                    "SELECT count(*) FROM scim_group g WHERE g.provider_id = $1 AND g.site_id = $2
                        AND $3::text IS NOT NULL{cond}"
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

/// `GET /scim/v2/Groups/{id}`.
pub async fn get_one(
    State(state): State<AppState>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Path(id): Path<String>,
    Query(q): Query<ListQuery>,
) -> Response {
    run(&state.clone(), &headers, "GET", &uri, |c| async move {
        let id = parse_id(&id, "group")?;
        let mut conn = crate::timing::db(state.db.acquire()).await?;
        let row = fetch(&mut conn, &c, id, !q.leaves_out("members"))
            .await?
            .ok_or_else(|| ScimError::not_found("group"))?;
        Ok(scim_json(StatusCode::OK, &resource(&c, &row)))
    })
    .await
}

/// `POST /scim/v2/Groups`.
pub async fn create(
    State(state): State<AppState>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    body: Bytes,
) -> Response {
    run(&state.clone(), &headers, "POST", &uri, |c| async move {
        let w = wanted(&super::body_json(&body)?)?;
        let taken: bool = crate::timing::db(
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM scim_group WHERE provider_id = $1 AND site_id = $2
                    AND lower(display_name) = lower($3))",
            )
            .bind(c.provider_id)
            .bind(c.site_id)
            .bind(&w.display_name)
            .fetch_one(&state.db),
        )
        .await?;
        if taken {
            return Err(name_taken(&w.display_name)(ScimError::conflict("")));
        }
        let m = load_mapping(&state, &c).await?;
        let mut tx = crate::timing::db(state.db.begin()).await?;
        let want = members_here(&mut tx, &c, &w.members).await?;
        let id = Uuid::now_v7();
        crate::timing::db(
            sqlx::query(
                "INSERT INTO scim_group (id, provider_id, site_id, display_name, external_id)
                 VALUES ($1, $2, $3, $4, $5)",
            )
            .bind(id)
            .bind(c.provider_id)
            .bind(c.site_id)
            .bind(&w.display_name)
            .bind(&w.external_id)
            .execute(&mut *tx),
        )
        .await
        .map_err(ScimError::from)
        .map_err(name_taken(&w.display_name))?;
        settle(&mut tx, &c, &m, id, &BTreeSet::new(), &want, false).await?;
        audit(
            &mut *tx,
            &c,
            "scim_group.create",
            "scim_group",
            id,
            json!({"display_name": w.display_name, "members": want.len(),
                   "mapped": mapped(&m, &w.display_name)}),
        )
        .await?;
        changed(&mut *tx, &c, &format!("Added the group {}", w.display_name)).await?;
        let row = fetch(&mut tx, &c, id, true)
            .await?
            .ok_or_else(|| ScimError::internal("group vanished"))?;
        crate::timing::db(tx.commit()).await?;
        let mut res = scim_json(StatusCode::CREATED, &resource(&c, &row));
        if let Ok(v) = HeaderValue::from_str(&c.location("Groups", id)) {
            res.headers_mut().insert(header::LOCATION, v);
        }
        Ok(res)
    })
    .await
}

async fn locked(conn: &mut PgConnection, c: &Client, id: &str) -> Result<Row, ScimError> {
    locked_or_not(conn, c, id, true).await
}

async fn locked_or_not(
    conn: &mut PgConnection,
    c: &Client,
    id: &str,
    lock: bool,
) -> Result<Row, ScimError> {
    let id = parse_id(id, "group")?;
    let lock = if lock { " FOR UPDATE" } else { "" };
    crate::timing::db(
        sqlx::query_as::<_, Row>(&format!("{} AND g.id = $3{lock}", select(false)))
            .bind(c.provider_id)
            .bind(c.site_id)
            .bind(id)
            .fetch_optional(&mut *conn),
    )
    .await?
    .ok_or_else(|| ScimError::not_found("group"))
}

/// Saves a new name, external id and members onto a group.
async fn save(
    conn: &mut PgConnection,
    c: &Client,
    m: &Mapping,
    row: &Row,
    name: &str,
    external_id: Option<&str>,
    want: &BTreeSet<Uuid>,
) -> Result<(), ScimError> {
    let before = current_members(conn, row.id).await?;
    let renamed = name != row.display_name;
    if !renamed && external_id == row.external_id.as_deref() && *want == before {
        return Ok(()); // sent again as it is
    }
    crate::timing::db(
        sqlx::query(
            "UPDATE scim_group SET display_name = $2, external_id = $3, updated_at = now() WHERE id = $1",
        )
        .bind(row.id)
        .bind(name)
        .bind(external_id)
        .execute(&mut *conn),
    )
    .await
    .map_err(ScimError::from)
    .map_err(name_taken(name))?;
    let roles = settle(conn, c, m, row.id, &before, want, renamed).await?;
    let added = want.difference(&before).count();
    let removed = before.difference(want).count();
    audit(
        &mut *conn,
        c,
        "scim_group.update",
        "scim_group",
        row.id,
        json!({"display_name": name, "was": if renamed { json!(row.display_name) } else { Value::Null },
               "added": added, "removed": removed, "roles_changed": roles,
               "mapped": mapped(m, name)}),
    )
    .await?;
    let words = match (renamed, added, removed) {
        (true, _, _) => format!("Renamed the group {} to {name}", row.display_name),
        (false, 0, 0) => format!("Updated the group {name}"),
        (false, a, 0) => format!("Added {a} {} to {name}", people(a)),
        (false, 0, r) => format!("Took {r} {} out of {name}", people(r)),
        (false, a, r) => format!("Added {a} and took {r} out of {name}"),
    };
    changed(&mut *conn, c, &words).await
}

fn people(n: usize) -> &'static str {
    if n == 1 { "person" } else { "people" }
}

/// `PUT /scim/v2/Groups/{id}`: replaces the group and its members.
pub async fn replace(
    State(state): State<AppState>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    run(&state.clone(), &headers, "PUT", &uri, |c| async move {
        let w = wanted(&super::body_json(&body)?)?;
        {
            let mut conn = crate::timing::db(state.db.acquire()).await?;
            let row = locked_or_not(&mut conn, &c, &id, false).await?;
            let want = members_here(&mut conn, &c, &w.members).await?;
            if w.display_name == row.display_name
                && w.external_id == row.external_id
                && want == current_members(&mut conn, row.id).await?
            {
                let row = fetch(&mut conn, &c, row.id, true)
                    .await?
                    .ok_or_else(|| ScimError::not_found("group"))?;
                return Ok(scim_json(StatusCode::OK, &resource(&c, &row)));
            }
        }
        let m = load_mapping(&state, &c).await?;
        let mut tx = crate::timing::db(state.db.begin()).await?;
        let row = locked(&mut tx, &c, &id).await?;
        let want = members_here(&mut tx, &c, &w.members).await?;
        save(
            &mut tx,
            &c,
            &m,
            &row,
            &w.display_name,
            w.external_id.as_deref(),
            &want,
        )
        .await?;
        let row = fetch(&mut tx, &c, row.id, true)
            .await?
            .ok_or_else(|| ScimError::not_found("group"))?;
        crate::timing::db(tx.commit()).await?;
        Ok(scim_json(StatusCode::OK, &resource(&c, &row)))
    })
    .await
}

/// `PATCH /scim/v2/Groups/{id}`: renames and member changes, as Entra and Okta send them.
/// Answers 204.
pub async fn patch(
    State(state): State<AppState>,
    headers: HeaderMap,
    OriginalUri(uri): OriginalUri,
    Path(id): Path<String>,
    body: Bytes,
) -> Response {
    run(&state.clone(), &headers, "PATCH", &uri, |c| async move {
        let ops = patch::parse(&super::body_json(&body)?)?;
        // First without a lock: a resend that changes nothing ends here.
        {
            let mut conn = crate::timing::db(state.db.acquire()).await?;
            let row = locked_or_not(&mut conn, &c, &id, false).await?;
            let before = current_members(&mut conn, row.id).await?;
            let (name, external, want) = plan(&mut conn, &c, &row, &ops, before.clone()).await?;
            if name == row.display_name && external == row.external_id && want == before {
                return Ok(StatusCode::NO_CONTENT.into_response());
            }
        }
        let m = load_mapping(&state, &c).await?;
        let mut tx = crate::timing::db(state.db.begin()).await?;
        let row = locked(&mut tx, &c, &id).await?;
        let before = current_members(&mut tx, row.id).await?;
        let (name, external, want) = plan(&mut tx, &c, &row, &ops, before).await?;
        save(&mut tx, &c, &m, &row, &name, external.as_deref(), &want).await?;
        crate::timing::db(tx.commit()).await?;
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}

/// What a PATCH makes of a group: its name, external id and members.
async fn plan(
    conn: &mut PgConnection,
    c: &Client,
    row: &Row,
    ops: &[patch::Op],
    mut want: BTreeSet<Uuid>,
) -> Result<(String, Option<String>, BTreeSet<Uuid>), ScimError> {
    // Everything but members, on a small document, by the generic rules.
    let mut doc = json!({"displayName": row.display_name});
    if let Some(x) = &row.external_id {
        doc["externalId"] = json!(x);
    }
    for op in ops {
        let on_members = |p: &str| p.eq_ignore_ascii_case("members");
        match (&op.path, &op.value) {
            (Some(p), value) if p.schema.is_none() && on_members(&p.attr) => {
                let values = value.as_ref().map(member_values).unwrap_or_default();
                match (op.kind, &p.filter) {
                    (Kind::Remove, Some(f)) => {
                        let v = f.text();
                        want.retain(|u| u.to_string() != v.trim().to_ascii_lowercase());
                    }
                    (Kind::Remove, None) if values.is_empty() => want.clear(),
                    (Kind::Remove, None) => {
                        let gone: Vec<String> = values
                            .iter()
                            .map(|v| v.trim().to_ascii_lowercase())
                            .collect();
                        want.retain(|u| !gone.contains(&u.to_string()));
                    }
                    (Kind::Add, _) => {
                        want.extend(members_here(&mut *conn, c, &values).await?);
                    }
                    (Kind::Replace, _) => {
                        want = members_here(&mut *conn, c, &values).await?;
                    }
                }
            }
            (None, Some(Value::Object(attrs))) => {
                let mut rest = attrs.clone();
                if let Some(k) = key_ci(attrs, "members") {
                    let values = member_values(&attrs[&k]);
                    let ids = members_here(&mut *conn, c, &values).await?;
                    match op.kind {
                        Kind::Add => want.extend(ids),
                        _ => want = ids,
                    }
                    rest.remove(&k);
                }
                let op = patch::Op {
                    kind: op.kind,
                    path: None,
                    value: Some(Value::Object(rest)),
                };
                patch::apply(&mut doc, &op)?;
            }
            _ => patch::apply(&mut doc, op)?,
        }
    }
    let s = |k: &str| {
        get_ci(&doc, k)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    let name = s("displayName")
        .ok_or_else(|| ScimError::bad("invalidValue", "displayName is required."))?;
    Ok((name, s("externalId"), want))
}

/// `DELETE /scim/v2/Groups/{id}`: the group goes; its members lose what it gave them.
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
        let members = current_members(&mut tx, row.id).await?;
        crate::timing::db(
            sqlx::query("DELETE FROM scim_group WHERE id = $1")
                .bind(row.id)
                .execute(&mut *tx),
        )
        .await?;
        for u in &members {
            sync_roles(&mut tx, &c, &m, *u).await?;
        }
        audit(
            &mut *tx,
            &c,
            "scim_group.delete",
            "scim_group",
            row.id,
            json!({"display_name": row.display_name, "members": members.len()}),
        )
        .await?;
        changed(
            &mut *tx,
            &c,
            &format!("Removed the group {}", row.display_name),
        )
        .await?;
        crate::timing::db(tx.commit()).await?;
        Ok(StatusCode::NO_CONTENT.into_response())
    })
    .await
}
