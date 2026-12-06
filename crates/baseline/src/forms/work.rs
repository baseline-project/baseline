//! What happens after a form is sent, and on a schedule. Nothing slow runs in the request.
//!
//! | Job | When | What |
//! |---|---|---|
//! | `forms.email` | one per address, queued with the submission | emails the answers (never files) |
//! | `forms.files.delete` | with a deleted submission or form | removes its files from the media store |
//! | `forms.retention` | nightly (`checks::TASKS`) | deletes answers older than the form keeps them, never longer than Settings › Privacy and retention (T11) |
//! | `forms.refresh` | nightly | drops stored pages whose form token is a week old, so they render again with a fresh one |
use super::{Checked, Form};
use crate::auth::{Email, Mailer};
use crate::checks::activity::{self, Level};
use crate::content::error::Result;
use crate::jobs::{self, Handlers, Job};
use crate::timing;
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgPool};
use std::sync::Arc;
use uuid::Uuid;

pub const EMAIL_JOB: &str = "forms.email";
pub const FILES_JOB: &str = "forms.files.delete";
pub const RETENTION_JOB: &str = "forms.retention";
pub const REFRESH_JOB: &str = "forms.refresh";

/// A random store key for an uploaded file: `o/<2>/<32 hex>.<ext>`. Not content-addressed, so
/// it can't be guessed from the file, and it is never put on a page; staff fetch files through
/// the submissions screen.
fn file_key(ext: &str) -> String {
    let hex = Uuid::new_v4().simple().to_string();
    crate::media::keys::original(&hex, ext)
}

/// Stores a checked submission (and its files), and queues its emails, in one transaction.
/// Returns the new submission's id when the form keeps answers.
pub async fn accept(db: &PgPool, f: &Form, c: Checked, page: &str) -> Result<Option<Uuid>> {
    let Checked { mut answers, files } = c;
    let mut keys = Vec::new();
    for (qid, up, t) in files {
        let key = file_key(t.ext);
        crate::media::store()
            .put(&key, up.bytes.clone(), t.mime)
            .await
            .map_err(|e| {
                tracing::error!(error = %e, "forms: could not store a file");
                crate::content::Problem::new(
                    axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                    "internal",
                    "The file could not be kept",
                )
            })?;
        let name: String = up
            .filename
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("file")
            .chars()
            .filter(|c| !c.is_control())
            .take(120)
            .collect();
        answers.insert(
            qid,
            json!({"key": key, "name": name, "size": up.bytes.len(), "type": t.mime}),
        );
        keys.push(key);
    }
    let id = Uuid::now_v7();
    let insert = |q| {
        sqlx::query(q)
            .bind(id)
            .bind(f.id)
            .bind(Value::Object(answers.clone()))
            .bind(&keys)
            .bind(page)
    };
    const INSERT: &str = "INSERT INTO form_submission (id, form_id, answers, file_keys, page_path)
                          VALUES ($1, $2, $3, $4, $5)";
    if f.email_to.is_empty() {
        // The common case is one statement: one round trip, one commit.
        timing::db(insert(INSERT).execute(db)).await?;
        return Ok(Some(id));
    }
    let mut tx = timing::db(db.begin()).await?;
    if f.store {
        timing::db(insert(INSERT).execute(&mut *tx)).await?;
    }
    for to in &f.email_to {
        let mut payload = json!({"form": f.id, "to": to, "page": page});
        if f.store {
            payload["submission"] = json!(id);
        } else {
            // Not kept here: the job carries the answers, and its row goes once sent.
            payload["answers"] = Value::Object(answers.clone());
        }
        timing::db(jobs::enqueue(
            &mut *tx,
            Job::new(EMAIL_JOB, payload)
                .dedupe(format!("{EMAIL_JOB}:{id}:{to}"))
                .attempts(8),
        ))
        .await?;
    }
    timing::db(tx.commit()).await?;
    Ok(f.store.then_some(id))
}

/// Queues the removal of files from the media store (after the rows that name them are gone).
pub async fn forget_files(conn: &mut PgConnection, keys: Vec<String>) -> Result<()> {
    for chunk in keys.chunks(500) {
        timing::db(jobs::enqueue(
            &mut *conn,
            Job::new(FILES_JOB, json!({"keys": chunk})),
        ))
        .await?;
    }
    Ok(())
}

/// The job handlers. `origin` is the admin's address, for the link in each email.
pub fn handlers(h: Handlers, mailer: Arc<dyn Mailer>, origin: String) -> Handlers {
    h.on(EMAIL_JOB, move |db, payload| {
        let mailer = mailer.clone();
        let origin = origin.clone();
        Box::pin(async move { email(&db, mailer.as_ref(), &origin, &payload).await })
    })
    .on(FILES_JOB, |_db, payload| {
        Box::pin(async move { delete_files(&payload).await })
    })
    .on(RETENTION_JOB, |db, _| {
        Box::pin(async move {
            retention(&db).await?;
            Ok(())
        })
    })
    .on(REFRESH_JOB, |db, _| {
        Box::pin(async move {
            refresh(&db, 7).await?;
            Ok(())
        })
    })
}

/// The values of the "form" email template (`auth::templates`) for one submission.
pub fn template_values(f: &Form, answers: &Value, link: Option<String>) -> [(String, String); 3] {
    let mut text = String::new();
    for (q, a) in super::public::answer_lines(f, answers) {
        text.push_str(&q);
        text.push('\n');
        text.push_str(if a.is_empty() { "(no answer)" } else { &a });
        text.push_str("\n\n");
    }
    if f.has_files() {
        text.push_str("Files are not sent by email.\n");
    }
    let reading = match link {
        Some(l) => l,
        None => "This form does not keep answers, so this email is the only copy.".to_owned(),
    };
    [
        ("form".into(), f.label.clone()),
        ("answers".into(), text),
        ("reading".into(), reading),
    ]
}

/// The email for one submission to one address, in Baseline's own words.
pub fn compose(f: &Form, answers: &Value, link: Option<String>, to: &str) -> Email {
    let k = crate::auth::templates::kind("form").expect("the form template");
    let values = template_values(f, answers, link);
    let v: Vec<(&str, &str)> = values
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    Email {
        to: to.to_owned(),
        subject: crate::auth::templates::fill(k.subject, &v),
        text: crate::auth::templates::fill(k.body, &v),
    }
}

async fn email(db: &PgPool, mailer: &dyn Mailer, origin: &str, p: &Value) -> anyhow::Result<()> {
    let Some(form) = p
        .get("form")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
    else {
        return Ok(());
    };
    let to = p.get("to").and_then(Value::as_str).unwrap_or("");
    if !super::plausible_email(to) {
        return Ok(());
    }
    let mut c = db.acquire().await?;
    let Some(row) = super::by_id(&mut c, form).await? else {
        return Ok(()); // the form was deleted
    };
    let f = row.form();
    let (answers, link) = match p
        .get("submission")
        .and_then(Value::as_str)
        .and_then(|s| Uuid::parse_str(s).ok())
    {
        Some(id) => {
            let a: Option<Value> = sqlx::query_scalar(
                "SELECT answers FROM form_submission WHERE id = $1 AND form_id = $2",
            )
            .bind(id)
            .bind(form)
            .fetch_optional(&mut *c)
            .await?;
            let Some(a) = a else { return Ok(()) }; // deleted before it was sent
            (
                a,
                Some(format!(
                    "Reference {}. Read it, and any files, here:\n{}/admin/structure/forms/{}/answers/{id}",
                    super::reference(id),
                    origin.trim_end_matches('/'),
                    f.machine_name
                )),
            )
        }
        None => (
            p.get("answers")
                .cloned()
                .unwrap_or(Value::Object(Map::new())),
            None,
        ),
    };
    drop(c);
    let values = template_values(&f, &answers, link);
    let v: Vec<(&str, &str)> = values
        .iter()
        .map(|(a, b)| (a.as_str(), b.as_str()))
        .collect();
    let (subject, text) = crate::auth::templates::render(db, "form", &v).await;
    mailer
        .send(Email {
            to: to.to_owned(),
            subject,
            text,
        })
        .await
}

async fn delete_files(p: &Value) -> anyhow::Result<()> {
    for k in p
        .get("keys")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
    {
        if crate::media::keys::valid(k) {
            crate::media::store().delete(k).await?;
        }
    }
    Ok(())
}

/// Deletes answers past their form's time (never past the site's), in batches. Returns how many.
pub async fn retention(db: &PgPool) -> anyhow::Result<u64> {
    let site_days = super::site_keep_days(db).await as i32;
    let mut total = 0;
    for _ in 0..200 {
        let mut tx = db.begin().await?;
        let keys: Vec<Vec<String>> = sqlx::query_scalar(
            "DELETE FROM form_submission WHERE id IN (
                 SELECT s.id FROM form_submission s JOIN form f ON f.id = s.form_id
                  WHERE s.created_at < now() - make_interval(days => least(coalesce(f.keep_days, $1), $1))
                  LIMIT 5000)
             RETURNING file_keys",
        )
        .bind(site_days)
        .fetch_all(&mut *tx)
        .await?;
        let n = keys.len() as u64;
        let files: Vec<String> = keys.into_iter().flatten().collect();
        forget_files(&mut tx, files)
            .await
            .map_err(|e| anyhow::anyhow!("{e}"))?;
        tx.commit().await?;
        total += n;
        if n < 5000 {
            break;
        }
    }
    if total > 0 {
        activity::log(
            db,
            Level::Info,
            "Retention",
            &format!("Removed {total} form answers older than their forms keep them."),
        )
        .await;
    }
    Ok(total)
}

/// Drops stored pages with a form rendered more than `days` ago; they render again, with a
/// fresh token, on their next visit.
pub async fn refresh(db: &PgPool, days: i32) -> anyhow::Result<u64> {
    let rows: Vec<(Uuid, String)> = sqlx::query_as(
        "DELETE FROM rendered_page
          WHERE dependencies @> ARRAY[$1]::text[] AND rendered_at < now() - make_interval(days => $2)
          RETURNING site_id, path",
    )
    .bind(super::ANY_FORM)
    .bind(days)
    .fetch_all(db)
    .await?;
    let n = rows.len() as u64;
    crate::content::render::Purge(
        rows.into_iter()
            .map(|(site_id, path)| crate::content::render::PurgeTarget { site_id, path })
            .collect(),
    )
    .send();
    Ok(n)
}
