//! Approval requests (P10): writes an agent's policy did not let it make alone.
//!
//! Each holds the exact request (method, address, body) and a preview: the item it is about,
//! a one-line summary ("News, 84 words changed") and, for content, a word-level diff of what
//! would change. A person with `agents.review` who could make the change themselves approves
//! it, which replays the request as the agent (credited to both: the agent in the change's own
//! audit entry, the person in `agent.approval.approve` and on the request), or declines it with
//! a reason.
use super::{AgentCtx, CallOrigin, PERM_REVIEW, Via, calls, tokens};
use crate::AppState;
use crate::auth::{ApiError, ApiResult, CurrentPrincipal, PrincipalKind, audit};
use crate::content::{
    diff, items, suggestions,
    validate::{Section, SectionInput},
};
use crate::mcp::dispatch::Dispatch;
use crate::mcp::registry::{Class, Op, registry};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use std::time::Instant;
use uuid::Uuid;

/// The request as the agent sent it.
pub struct Request<'a> {
    pub method: &'static str,
    pub uri: String,
    pub body: Option<Value>,
    pub args: &'a Map<String, Value>,
}

#[derive(Default, Debug)]
struct Preview {
    target_type: Option<&'static str>,
    target_id: Option<String>,
    label: String,
    summary: String,
    diff: Option<Value>,
}

#[derive(sqlx::FromRow)]
struct ItemInfo {
    title: String,
    status: String,
    type_label: String,
}

fn words_changed(v: &Value) -> usize {
    match v {
        Value::Object(o) => {
            let here = match (o.get("op").and_then(Value::as_str), o.get("text")) {
                (Some("insert" | "delete"), Some(Value::String(t))) => t.split_whitespace().count(),
                _ => 0,
            };
            here + o.values().map(words_changed).sum::<usize>()
        }
        Value::Array(a) => a.iter().map(words_changed).sum(),
        _ => 0,
    }
}

fn sections_from(v: Option<&Value>) -> Option<Vec<Section>> {
    let inputs: Vec<SectionInput> = serde_json::from_value(v?.clone()).ok()?;
    Some(
        inputs
            .into_iter()
            .map(|s| Section {
                id: s.id.unwrap_or_else(Uuid::now_v7),
                section_type: s.section_type,
                values: s.values,
            })
            .collect(),
    )
}

/// A diff from `(a_values, a_sections)` to `(b_values, b_sections)` for the item's type.
async fn content_diff(
    conn: &mut sqlx::PgConnection,
    type_name: &str,
    a: (&Value, &Value),
    b: (Map<String, Value>, Vec<Section>),
) -> Option<Value> {
    let ct = crate::content::types::content_type(conn, type_name)
        .await
        .ok()??;
    let sts = crate::content::types::section_types(conn).await.ok()?;
    let av: Map<String, Value> = serde_json::from_value(a.0.clone()).ok()?;
    let asec: Vec<Section> = serde_json::from_value(a.1.clone()).ok()?;
    let d = diff::compare(&ct.fields, &sts, &av, &asec, &b.0, &b.1);
    serde_json::to_value(d).ok()
}

async fn preview(db: &PgPool, op: &Op, args: &Map<String, Value>) -> Preview {
    let mut p = Preview {
        summary: op.title.to_owned(),
        ..Preview::default()
    };
    let content_item = op.path.starts_with("/api/v1/content/{id}");
    if op.name == "content.create" {
        let ty = args.get("type").and_then(Value::as_str).unwrap_or("");
        let label: Option<String> = crate::timing::db(
            sqlx::query_scalar(
                "SELECT label FROM content_type
                  WHERE machine_name = $1 AND site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())",
            )
            .bind(ty)
            .bind(crate::sites::current())
            .fetch_optional(db),
        )
        .await
        .ok()
        .flatten();
        p.target_type = Some("content_item");
        p.label = args
            .get("values")
            .and_then(|v| v.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("Untitled")
            .to_owned();
        p.summary = format!("{}, new", label.unwrap_or_else(|| ty.to_owned()));
        return p;
    }
    if let Some(id) = args.get("id").and_then(Value::as_str) {
        p.target_id = Some(id.to_owned());
    }
    if !content_item {
        p.label = p.target_id.clone().unwrap_or_default();
        return p;
    }
    p.target_type = Some("content_item");
    let Some(id) = p.target_id.as_deref().and_then(|s| s.parse::<Uuid>().ok()) else {
        return p;
    };
    let Ok(mut conn) = db.acquire().await else {
        return p;
    };
    let info: Option<ItemInfo> = crate::timing::db(
        sqlx::query_as(
            "SELECT i.title, i.status, COALESCE(t.label, i.type) AS type_label
               FROM content_item i LEFT JOIN content_type t ON t.machine_name = i.type AND t.site_id = i.site_id
              WHERE i.id = $1 AND i.site_id = COALESCE($2::uuid, site_only())",
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(&mut *conn),
    )
    .await
    .ok()
    .flatten();
    let Some(info) = info else { return p };
    p.label = info.title;
    p.summary = format!("{}, {}", info.type_label, info.status.replace('_', " "));
    let Ok(item) = items::view(&mut conn, id).await else {
        return p;
    };
    // "Page, published, newer draft"
    let mut status = item.shown_status(true).1;
    if let Some(first) = status.get_mut(..1) {
        first.make_ascii_lowercase();
    }
    p.summary = format!("{}, {status}", info.type_label);
    let latest = &item.latest_revision;
    let diff = match op.name {
        "content.draft.save" => {
            let values: Map<String, Value> = args
                .get("values")
                .and_then(|v| serde_json::from_value(v.clone()).ok())
                .unwrap_or_default();
            let sections = sections_from(args.get("sections")).unwrap_or_default();
            content_diff(
                &mut conn,
                &item.type_name,
                (&latest.values, &latest.sections),
                (values, sections),
            )
            .await
        }
        // Takes the live page down: nothing of a newer draft goes anywhere.
        "content.transition" if args.get("action").and_then(Value::as_str) == Some("unpublish") => {
            if let Some(r) = item
                .published_revision
                .as_ref()
                .filter(|r| r.id != latest.id)
            {
                p.summary = format!(
                    "{}, live as revision {}; revision {} stays as it is",
                    info.type_label, r.number, latest.number
                );
            }
            None
        }
        "content.transition" => match &item.published_revision {
            Some(r) if r.id != latest.id => {
                match items::revision_by_number(&mut conn, id, r.number).await {
                    Ok(published) => {
                        let values =
                            serde_json::from_value(latest.values.clone()).unwrap_or_default();
                        let sections =
                            serde_json::from_value(latest.sections.clone()).unwrap_or_default();
                        content_diff(
                            &mut conn,
                            &item.type_name,
                            (&published.values, &published.sections),
                            (values, sections),
                        )
                        .await
                    }
                    Err(_) => None,
                }
            }
            Some(_) => None,
            None => {
                p.summary = format!("{}, new", info.type_label);
                None
            }
        },
        _ => None,
    };
    if let Some(d) = diff {
        let n = words_changed(&d);
        p.summary = format!(
            "{}, {n} word{} changed",
            info.type_label,
            if n == 1 { "" } else { "s" }
        );
        p.diff = Some(d);
    }
    p
}

/// Stores an approval request and answers what the agent is told (202).
pub async fn create(
    app: &AppState,
    agent: &AgentCtx,
    op: &Op,
    class: Class,
    req: Request<'_>,
) -> ApiResult<Value> {
    let p = preview(&app.db, op, req.args).await;
    let id = Uuid::now_v7();
    let note = req
        .args
        .get("message")
        .or_else(|| req.args.get("note"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut tx = crate::timing::db(app.db.begin()).await?;
    crate::timing::db(
        sqlx::query(
            "INSERT INTO agent_approval (id, agent_id, operation, verb, method, uri, body, args,
                                         target_type, target_id, target_label, summary, note, preview, site_id)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14,
                     COALESCE($15::uuid, site_only()))",
        )
        .bind(id)
        .bind(agent.id)
        .bind(op.name)
        .bind(class.verb)
        .bind(req.method)
        .bind(&req.uri)
        .bind(&req.body)
        .bind(Value::Object(req.args.clone()))
        .bind(p.target_type)
        .bind(&p.target_id)
        .bind(&p.label)
        .bind(&p.summary)
        .bind(&note)
        .bind(&p.diff)
        .bind(crate::sites::current())
        .execute(&mut *tx),
    )
    .await?;
    audit::record(
        &mut *tx,
        agent.id,
        "agent.approval.request",
        "agent_approval",
        id,
        Some(json!({"operation": op.name, "verb": class.verb, "target_id": p.target_id})),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    Ok(json!({
        "status": "waiting_for_approval",
        "approval": {
            "id": id,
            "operation": op.name,
            "verb": class.verb,
            "target": {"type": p.target_type, "id": p.target_id, "label": p.label},
            "summary": p.summary,
        },
        "message": format!(
            "Not done yet: {}'s policy ({}) needs a person to approve this. It is waiting as \
             approval request {id}; a person will approve or decline it.",
            agent.name,
            agent.policy.label()
        ),
    }))
}

/// For "suggest only": a draft save that only changes section values becomes one suggestion
/// per changed section. `Ok(None)` when it changes more than that (fields, sections added,
/// removed or moved), so it waits for approval instead.
pub async fn suggest_instead(
    db: &PgPool,
    agent: &AgentCtx,
    principal: &CurrentPrincipal,
    args: &Map<String, Value>,
) -> Result<Option<Value>, Response> {
    let actor = crate::content::Actor::from_principal(principal);
    let Some(id) = args
        .get("id")
        .and_then(Value::as_str)
        .and_then(|s| s.parse::<Uuid>().ok())
    else {
        return Ok(None);
    };
    let item = {
        let mut conn = db
            .acquire()
            .await
            .map_err(|e| ApiError::from(e).into_response())?;
        items::view(&mut conn, id)
            .await
            .map_err(IntoResponse::into_response)?
    };
    let latest = &item.latest_revision;
    if let Some(base) = args.get("base_revision_id").and_then(Value::as_str)
        && base != latest.id.to_string()
    {
        return Err(crate::content::Problem::conflict(
            "stale",
            "Someone saved a newer revision since you started. Reload to see it.",
        )
        .into_response());
    }
    let old_values: Map<String, Value> =
        serde_json::from_value(latest.values.clone()).unwrap_or_default();
    let new_values: Map<String, Value> = match args.get("values") {
        Some(Value::Object(m)) => m.clone(),
        Some(_) => return Ok(None),
        None => old_values.clone(),
    };
    if new_values != old_values {
        return Ok(None);
    }
    let old: Vec<Section> = serde_json::from_value(latest.sections.clone()).unwrap_or_default();
    let Some(new) = args
        .get("sections")
        .and_then(|v| serde_json::from_value::<Vec<SectionInput>>(v.clone()).ok())
    else {
        return Ok(None);
    };
    if new.len() != old.len() {
        return Ok(None);
    }
    let mut changed = Vec::new();
    for (o, n) in old.iter().zip(new) {
        if n.id != Some(o.id) || n.section_type != o.section_type {
            return Ok(None);
        }
        if n.values != o.values {
            changed.push((o.id, n.values));
        }
    }
    if changed.is_empty() {
        return Err(crate::content::Problem::validation(vec![
            crate::content::error::FieldError::new(
                "sections",
                "no_change",
                "This does not change anything.",
            ),
        ])
        .into_response());
    }
    let note = args
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_owned();
    let mut made = Vec::new();
    for (section_id, values) in changed {
        let s = suggestions::create(
            db,
            &actor,
            id,
            suggestions::SuggestInput {
                section_id,
                values,
                note: note.clone(),
            },
        )
        .await
        .map_err(IntoResponse::into_response)?;
        made.push(s);
    }
    let n = made.len();
    Ok(Some(json!({
        "status": "suggested",
        "suggestions": made,
        "message": format!(
            "Not saved: {} may only suggest, so this became {n} suggestion{} on \"{}\" for a person \
             to accept or dismiss.",
            agent.name,
            if n == 1 { "" } else { "s" },
            item.title
        ),
    })))
}

/// The same for a translation save (`translations.save`): one suggested translation per part
/// it sends. `Ok(None)` when it sends no words (a message alone): that goes for approval.
pub async fn suggest_translation_instead(
    db: &PgPool,
    principal: &CurrentPrincipal,
    args: &Map<String, Value>,
) -> Result<Option<Value>, Response> {
    let actor = crate::content::Actor::from_principal(principal);
    let (Some(id), Some(lang)) = (
        args.get("id")
            .and_then(Value::as_str)
            .and_then(|s| s.parse::<Uuid>().ok()),
        args.get("lang").and_then(Value::as_str),
    ) else {
        return Ok(None);
    };
    let made = crate::content::translations::suggest_instead(db, &actor, id, lang, args)
        .await
        .map_err(IntoResponse::into_response)?;
    let Some(made) = made else { return Ok(None) };
    let n = made.len();
    Ok(Some(json!({
        "status": "suggested",
        "suggestions": made,
        "message": format!(
            "Not saved: {} may only suggest, so this became {n} suggested translation{} for a \
             person to accept or dismiss.",
            principal.name,
            if n == 1 { "" } else { "s" },
        ),
    })))
}

// --- Reading -------------------------------------------------------------------------------

#[derive(Serialize, sqlx::FromRow)]
pub struct Row {
    pub id: Uuid,
    pub agent_id: Uuid,
    pub agent_name: String,
    pub operation: String,
    pub verb: String,
    pub method: String,
    pub uri: String,
    pub body: Option<Value>,
    pub args: Value,
    pub target_type: Option<String>,
    pub target_id: Option<String>,
    pub target_label: String,
    pub summary: String,
    pub note: String,
    pub preview: Option<Value>,
    pub status: String,
    pub created_at: DateTime<Utc>,
    pub decided_by: Option<Uuid>,
    pub decided_by_name: Option<String>,
    pub decided_at: Option<DateTime<Utc>>,
    pub decline_reason: Option<String>,
    pub result_status: Option<i32>,
    pub result: Option<Value>,
}

const SELECT: &str = "SELECT ap.id, ap.agent_id, a.name AS agent_name, ap.operation, ap.verb,
        ap.method, ap.uri, ap.body, ap.args, ap.target_type, ap.target_id, ap.target_label,
        ap.summary, ap.note, ap.preview, ap.status, ap.created_at, ap.decided_by,
        COALESCE(pe.name, da.name) AS decided_by_name, ap.decided_at, ap.decline_reason,
        ap.result_status, ap.result
   FROM agent_approval ap
   JOIN agent a ON a.id = ap.agent_id
   LEFT JOIN person pe ON pe.id = ap.decided_by
   LEFT JOIN agent da ON da.id = ap.decided_by";

/// This site's requests; `$2` is the request's site. Another site's are not there at all.
const HERE: &str = "ap.site_id = COALESCE($2::uuid, site_only())";

impl Row {
    /// For lists: without the request body, arguments and diff.
    pub fn brief(&self) -> Value {
        json!({
            "id": self.id,
            "agent": {"id": self.agent_id, "name": self.agent_name},
            "operation": self.operation,
            "verb": self.verb,
            "target": {"type": self.target_type, "id": self.target_id, "label": self.target_label},
            "summary": self.summary,
            "note": self.note,
            "status": self.status,
            "created_at": self.created_at,
            "decided_by": self.decided_by.map(|id| json!({"id": id, "name": self.decided_by_name})),
            "decided_at": self.decided_at,
            "decline_reason": self.decline_reason,
        })
    }

    pub fn full(&self) -> Value {
        let mut v = self.brief();
        v["request"] = json!({"method": self.method, "uri": self.uri, "body": self.body});
        v["args"] = self.args.clone();
        v["preview"] = self.preview.clone().unwrap_or(Value::Null);
        v["result"] = json!({"status": self.result_status, "body": self.result});
        v
    }
}

pub async fn get(db: &PgPool, id: Uuid) -> ApiResult<Row> {
    crate::timing::db(
        sqlx::query_as::<_, Row>(&format!("{SELECT} WHERE ap.id = $1 AND {HERE}"))
            .bind(id)
            .bind(crate::sites::current())
            .fetch_optional(db),
    )
    .await?
    .ok_or_else(|| ApiError::not_found("That approval request"))
}

pub async fn list(
    db: &PgPool,
    status: &str,
    verb: Option<&str>,
    agent: Option<Uuid>,
    limit: i64,
) -> ApiResult<Value> {
    let rows = crate::timing::db(
        sqlx::query_as::<_, Row>(&format!(
            "{SELECT} WHERE ($1 = 'all' OR ap.status = $1) AND ($3::text IS NULL OR ap.verb = $3)
               AND ($4::uuid IS NULL OR ap.agent_id = $4) AND {HERE}
             ORDER BY ap.created_at DESC LIMIT $5"
        ))
        .bind(status)
        .bind(crate::sites::current())
        .bind(verb)
        .bind(agent)
        .bind(limit.clamp(1, 200))
        .fetch_all(db),
    )
    .await?;
    let counts: Vec<(String, i64)> = crate::timing::db(
        sqlx::query_as(&format!(
            "SELECT verb, count(*) FROM agent_approval ap WHERE ($1 = 'all' OR status = $1)
               AND ($3::uuid IS NULL OR agent_id = $3) AND {HERE} GROUP BY verb ORDER BY verb",
        ))
        .bind(status)
        .bind(crate::sites::current())
        .bind(agent)
        .fetch_all(db),
    )
    .await?;
    let mut c = Map::new();
    c.insert(
        "all".into(),
        json!(counts.iter().map(|(_, n)| n).sum::<i64>()),
    );
    for (v, n) in counts {
        c.insert(v, json!(n));
    }
    Ok(json!({
        "items": rows.iter().map(Row::brief).collect::<Vec<_>>(),
        "counts": c,
    }))
}

// --- Deciding ------------------------------------------------------------------------------

fn decider(me: &CurrentPrincipal) -> ApiResult<()> {
    if me.kind == PrincipalKind::Agent {
        return Err(tokens::people_only());
    }
    me.require(PERM_REVIEW)
}

/// Approves and replays the request as the agent. The person must hold the operation's
/// permission too: nobody approves what they could not do themselves.
pub async fn approve(
    app: &AppState,
    dispatch: &Dispatch,
    me: &CurrentPrincipal,
    id: Uuid,
) -> ApiResult<Value> {
    decider(me)?;
    let mut tx = crate::timing::db(app.db.begin()).await?;
    let row = crate::timing::db(
        sqlx::query_as::<_, (Uuid, String, String, String, Option<Value>, Value, String)>(
            &format!(
                "SELECT agent_id, operation, method, uri, body, args, status
               FROM agent_approval ap WHERE ap.id = $1 AND {HERE} FOR UPDATE"
            ),
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(&mut *tx),
    )
    .await?
    .ok_or_else(|| ApiError::not_found("That approval request"))?;
    let (agent_id, operation, method, uri, body, args, status) = row;
    if status != "pending" {
        return Err(ApiError::conflict(
            "already_decided",
            format!("This request was already {status}."),
        ));
    }
    let op = registry().get(&operation).ok_or_else(|| {
        ApiError::conflict(
            "operation_gone",
            format!("{operation} no longer exists, so this cannot be approved. Decline it."),
        )
    })?;
    let no_args = Map::new();
    let args = args.as_object().unwrap_or(&no_args);
    let class = op.class(args);
    if let Some(p) = class.permission {
        me.require(p)?;
    }
    // And what the pages it touches add: moving a live page, changing its title for search or
    // sharing image, or putting it in the trash or taking it out, is `content.publish`'s to
    // approve (`content::page`).
    if let Some(p) = crate::content::page::live_change_permission(&app.db, op.name, args)
        .await
        .map_err(ApiError::internal)?
    {
        me.require(p)?;
    }
    let (principal, agent, active) = tokens::load_agent(&app.db, agent_id)
        .await?
        .ok_or_else(|| ApiError::not_found("The agent"))?;
    if !active {
        return Err(ApiError::conflict(
            "agent_paused",
            format!(
                "{} is paused. Resume it before approving its requests.",
                agent.name
            ),
        ));
    }
    crate::timing::db(
        sqlx::query(
            "UPDATE agent_approval SET status = 'approved', decided_by = $2, decided_at = now()
              WHERE id = $1",
        )
        .bind(id)
        .bind(me.id)
        .execute(&mut *tx),
    )
    .await?;
    audit::record(
        &mut *tx,
        me.id,
        "agent.approval.approve",
        "agent_approval",
        id,
        Some(json!({"agent_id": agent_id, "operation": operation})),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;

    let reply = dispatch
        .send(
            &method,
            &uri,
            body.as_ref(),
            principal,
            Some(agent),
            CallOrigin {
                via: Via::Approval,
                approved: Some((id, me.id)),
            },
        )
        .await;
    let ok = reply.status.is_success();
    let result = reply.json();
    crate::timing::db(
        sqlx::query(
            "UPDATE agent_approval SET status = $2, result_status = $3, result = $4 WHERE id = $1",
        )
        .bind(id)
        .bind(if ok { "approved" } else { "failed" })
        .bind(reply.status.as_u16() as i32)
        .bind(&result)
        .execute(&app.db),
    )
    .await?;
    let row = get(&app.db, id).await?;
    Ok(row.full())
}

pub async fn decline(
    app: &AppState,
    me: &CurrentPrincipal,
    id: Uuid,
    reason: &str,
) -> ApiResult<Value> {
    decider(me)?;
    let reason = reason.trim();
    if reason.is_empty() {
        return Err(ApiError::bad_request(
            "reason_required",
            "Say why, so the agent and its owner know.",
        ));
    }
    let start = Instant::now();
    let mut tx = crate::timing::db(app.db.begin()).await?;
    let row = crate::timing::db(
        sqlx::query_as::<_, (Uuid, String, String, Option<String>, Option<String>, Value)>(
            "UPDATE agent_approval SET status = 'declined', decided_by = $2, decided_at = now(),
                    decline_reason = $3
              WHERE id = $1 AND status = 'pending' AND site_id = COALESCE($4::uuid, site_only())
          RETURNING agent_id, operation, verb, target_type, target_id, args",
        )
        .bind(id)
        .bind(me.id)
        .bind(reason)
        .bind(crate::sites::current())
        .fetch_optional(&mut *tx),
    )
    .await?;
    let Some((agent_id, operation, verb, target_type, target_id, args)) = row else {
        let r = get(&app.db, id).await?;
        return Err(ApiError::conflict(
            "already_decided",
            format!("This request was already {}.", r.status),
        ));
    };
    audit::record(
        &mut *tx,
        me.id,
        "agent.approval.decline",
        "agent_approval",
        id,
        Some(json!({"agent_id": agent_id, "operation": operation, "reason": reason})),
    )
    .await?;
    crate::timing::db(tx.commit()).await?;
    calls::record(
        &app.db,
        calls::Call {
            agent_id,
            via: Via::Approval,
            tool: &operation,
            write: verb != "read",
            args: args.as_object().map(calls::summarize),
            target_type: match target_type.as_deref() {
                Some("content_item") => Some("content_item"),
                Some(_) => Some("other"),
                None => None,
            },
            target_id,
            result: calls::DECLINED,
            status_code: 200,
            error: Some(reason.to_owned()),
            duration: start.elapsed(),
            approval_id: Some(id),
            approved_by: None,
        },
    )
    .await;
    Ok(get(&app.db, id).await?.full())
}
