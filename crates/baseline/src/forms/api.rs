//! JSON API for forms and what people send. Forms need `forms.change`; reading and deleting
//! answers needs `forms.submissions.view`.
//!
//! | Method and path | What |
//! |---|---|
//! | `GET, POST /api/v1/forms` | list, with counts; create a definition |
//! | `GET, PUT, DELETE /api/v1/forms/{name}` | one; replace; delete (with its answers) |
//! | `GET /api/v1/forms/{name}/submissions?before&limit` | newest first, 25 at a time; `before` is the last id seen |
//! | `GET, DELETE /api/v1/forms/{name}/submissions/{id}` | one (reading marks it read); delete |
//!
//! A definition: `{label, machine_name?, status: draft|published, questions: [{id?, kind,
//! label, help?, required?, options?, max_mb?, show_if?: {question, equals}}], confirmation,
//! submit_label?, email_to: [...], store, keep_days?, spam_check?}`.

use super::Form;
use crate::AppState;
use crate::content::{Actor, Problem};
use crate::manifest::{Method, Route, Routes};
use crate::taxonomy::api::{API, write};
use crate::timing;
use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

type ApiResult = Result<Response, Problem>;

/// `baseline-loadtest id form_submission 0`.
const SAMPLE_SUBMISSION: &str = "1e481a9d-dd6f-845a-bcc6-1618d335b4e5";

pub fn routes(r: Routes) -> Routes {
    let one = &[("name", "report_a_pothole")][..];
    let sub = &[("name", "report_a_pothole"), ("id", SAMPLE_SUBMISSION)][..];
    r.add(
        Route {
            path: "/api/v1/forms",
            ..API
        },
        get(list),
    )
    .add(
        Route {
            expect_status: 201,
            ..write(Method::Post, "/api/v1/forms", "{}")
        },
        post(create),
    )
    .add(
        Route {
            path: "/api/v1/forms/{name}",
            params: one,
            ..API
        },
        get(one_form),
    )
    .add(
        Route {
            params: one,
            ..write(Method::Put, "/api/v1/forms/{name}", "{}")
        },
        put(update),
    )
    .add(
        Route {
            params: one,
            ..write(Method::Delete, "/api/v1/forms/{name}", "")
        },
        delete(remove),
    )
    .add(
        Route {
            path: "/api/v1/forms/{name}/submissions",
            params: one,
            ..API
        },
        get(submissions),
    )
    .add(
        Route {
            path: "/api/v1/forms/{name}/submissions/{id}",
            params: sub,
            // Reading marks it read: a write, so not in the load test.
            load_test: false,
            ..API
        },
        get(one_submission),
    )
    .add(
        Route {
            params: sub,
            ..write(Method::Delete, "/api/v1/forms/{name}/submissions/{id}", "")
        },
        delete(remove_submission),
    )
}

async fn site(s: &AppState) -> Result<(sqlx::pool::PoolConnection<sqlx::Postgres>, Uuid), Problem> {
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    Ok((c, site))
}

async fn list(State(s): State<AppState>, a: Actor) -> ApiResult {
    if !a.can(super::FORMS_CHANGE) {
        a.require(super::FORMS_SUBMISSIONS_VIEW)?;
    }
    let (mut c, site) = site(&s).await?;
    let rows = super::list(&mut c, site).await?;
    Ok(Json(json!({"items": rows.iter().map(super::view).collect::<Vec<_>>()})).into_response())
}

async fn create(State(s): State<AppState>, a: Actor, Json(f): Json<Form>) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let (row, purge) = super::save(&mut tx, site, &a, f, false).await?;
    tx.commit().await?;
    purge.send();
    Ok((StatusCode::CREATED, Json(super::view(&row))).into_response())
}

async fn one_form(State(s): State<AppState>, a: Actor, Path(name): Path<String>) -> ApiResult {
    if !a.can(super::FORMS_CHANGE) {
        a.require(super::FORMS_SUBMISSIONS_VIEW)?;
    }
    let (mut c, site) = site(&s).await?;
    Ok(Json(super::view(&super::get(&mut c, site, &name).await?)).into_response())
}

async fn update(
    State(s): State<AppState>,
    a: Actor,
    Path(name): Path<String>,
    Json(mut f): Json<Form>,
) -> ApiResult {
    f.machine_name = name;
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let (row, purge) = super::save(&mut tx, site, &a, f, true).await?;
    tx.commit().await?;
    purge.send();
    Ok(Json(super::view(&row)).into_response())
}

async fn remove(State(s): State<AppState>, a: Actor, Path(name): Path<String>) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let purge = super::delete(&mut tx, site, &a, &name).await?;
    tx.commit().await?;
    purge.send();
    Ok(StatusCode::NO_CONTENT.into_response())
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    before: Option<Uuid>,
    #[serde(default)]
    limit: Option<i64>,
}

/// One submission as the API shows it.
#[derive(sqlx::FromRow)]
pub struct SubmissionRow {
    pub id: Uuid,
    pub created_at: DateTime<Utc>,
    pub answers: Value,
    pub page_path: String,
    pub read_at: Option<DateTime<Utc>>,
}

pub const SUBMISSION_COLUMNS: &str = "id, created_at, answers, page_path, read_at";

fn submission_json(f: &Form, r: &SubmissionRow) -> Value {
    let answers: Vec<Value> = super::public::answer_lines(f, &r.answers)
        .into_iter()
        .map(|(q, a)| json!({"question": q, "answer": a}))
        .collect();
    json!({
        "id": r.id,
        "sent_at": r.created_at,
        "read": r.read_at.is_some(),
        "page": r.page_path,
        "answers": answers,
        "raw": r.answers,
    })
}

/// Newest first, `limit` after `before` (a submission id).
pub async fn page(
    conn: &mut sqlx::PgConnection,
    form: Uuid,
    before: Option<Uuid>,
    limit: i64,
) -> Result<Vec<SubmissionRow>, Problem> {
    Ok(timing::db(
        sqlx::query_as(&format!(
            "SELECT {SUBMISSION_COLUMNS} FROM form_submission
              WHERE form_id = $1
                AND ($2::uuid IS NULL OR (created_at, id) < (SELECT created_at, id FROM form_submission WHERE id = $2 AND form_id = $1))
              ORDER BY created_at DESC, id DESC LIMIT $3"
        ))
        .bind(form)
        .bind(before)
        .bind(limit.clamp(1, 100))
        .fetch_all(conn),
    )
    .await?)
}

async fn submissions(
    State(s): State<AppState>,
    a: Actor,
    Path(name): Path<String>,
    Query(p): Query<Page>,
) -> ApiResult {
    a.require(super::FORMS_SUBMISSIONS_VIEW)?;
    let (mut c, site) = site(&s).await?;
    let row = super::get(&mut c, site, &name).await?;
    let f = row.form();
    let limit = p.limit.unwrap_or(25).clamp(1, 100);
    let rows = page(&mut c, f.id, p.before, limit).await?;
    let next = (rows.len() as i64 == limit).then(|| rows.last().map(|r| r.id));
    Ok(Json(json!({
        "form": f.machine_name,
        "total": row.submission_count,
        "unread": row.unread_count,
        "items": rows.iter().map(|r| submission_json(&f, r)).collect::<Vec<_>>(),
        "next_before": next.flatten(),
    }))
    .into_response())
}

/// One submission of `form`, marked read by `by`.
pub async fn read_one(
    conn: &mut sqlx::PgConnection,
    form: Uuid,
    id: Uuid,
    by: Uuid,
) -> Result<SubmissionRow, Problem> {
    let r: Option<SubmissionRow> = timing::db(
        sqlx::query_as(&format!(
            "SELECT {SUBMISSION_COLUMNS} FROM form_submission WHERE id = $1 AND form_id = $2"
        ))
        .bind(id)
        .bind(form)
        .fetch_optional(&mut *conn),
    )
    .await?;
    let r = r.ok_or_else(|| Problem::not_found("Answer"))?;
    if r.read_at.is_none() {
        timing::db(
            sqlx::query(
                "UPDATE form_submission SET read_at = now(), read_by = $2
                  WHERE id = $1 AND read_at IS NULL",
            )
            .bind(id)
            .bind(by)
            .execute(&mut *conn),
        )
        .await?;
    }
    Ok(r)
}

/// Deletes one submission (its files go by a job).
pub async fn delete_one(
    conn: &mut sqlx::PgConnection,
    actor: &Actor,
    form: &Form,
    id: Uuid,
) -> Result<(), Problem> {
    actor.require(super::FORMS_SUBMISSIONS_VIEW)?;
    let keys: Option<Vec<String>> = timing::db(
        sqlx::query_scalar(
            "DELETE FROM form_submission WHERE id = $1 AND form_id = $2 RETURNING file_keys",
        )
        .bind(id)
        .bind(form.id)
        .fetch_optional(&mut *conn),
    )
    .await?;
    let keys = keys.ok_or_else(|| Problem::not_found("Answer"))?;
    super::work::forget_files(&mut *conn, keys).await?;
    crate::content::audit::record(
        conn,
        actor.id,
        "form.submission.delete",
        "form",
        &form.machine_name,
        Some(json!({"submission": id})),
        None,
    )
    .await
}

/// Deletes the listed submissions of `form` (their files go by a job). Returns how many.
pub async fn delete_many(
    conn: &mut sqlx::PgConnection,
    actor: &Actor,
    form: &Form,
    ids: &[Uuid],
) -> Result<u64, Problem> {
    actor.require(super::FORMS_SUBMISSIONS_VIEW)?;
    let keys: Vec<Vec<String>> = timing::db(
        sqlx::query_scalar(
            "DELETE FROM form_submission WHERE id = ANY ($1) AND form_id = $2 RETURNING file_keys",
        )
        .bind(ids)
        .bind(form.id)
        .fetch_all(&mut *conn),
    )
    .await?;
    let n = keys.len() as u64;
    super::work::forget_files(&mut *conn, keys.into_iter().flatten().collect()).await?;
    if n > 0 {
        crate::content::audit::record(
            conn,
            actor.id,
            "form.submission.delete",
            "form",
            &form.machine_name,
            Some(json!({"submissions": n})),
            None,
        )
        .await?;
    }
    Ok(n)
}

async fn one_submission(
    State(s): State<AppState>,
    a: Actor,
    Path((name, id)): Path<(String, String)>,
) -> ApiResult {
    a.require(super::FORMS_SUBMISSIONS_VIEW)?;
    let (mut c, site) = site(&s).await?;
    let f = super::get(&mut c, site, &name).await?.form();
    let id = Uuid::parse_str(&id).map_err(|_| Problem::not_found("Answer"))?;
    let r = read_one(&mut c, f.id, id, a.id).await?;
    Ok(Json(submission_json(&f, &r)).into_response())
}

async fn remove_submission(
    State(s): State<AppState>,
    a: Actor,
    Path((name, id)): Path<(String, String)>,
) -> ApiResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let f = super::get(&mut tx, site, &name).await?.form();
    let id = Uuid::parse_str(&id).map_err(|_| Problem::not_found("Answer"))?;
    delete_one(&mut tx, &a, &f, id).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}
