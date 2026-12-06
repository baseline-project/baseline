//! Hooks on an extension's content types (API 1.1), and its field types' checks.
//!
//! - **Save check** ([`check_save`]): when an item of one of its types listed under
//!   `[hooks] check` is saved, the extension's `check` runs in a sandbox with no content access
//!   and a few milliseconds of fuel. Its problems refuse the save (422), at their fields. The
//!   parts of each of its field types are checked by its `validate` the same way. A check that
//!   crashes lets the save through and is logged: a broken extension never locks editors out.
//! - **After publish** ([`published`]): publishing an item of a type under
//!   `[hooks] after_publish` queues [`AFTER_PUBLISH_JOB`]. The job runs the extension's
//!   `after-publish` with the item, reading and (with `write = [...]`) making drafts as the
//!   person who published. It is retried on failure, can't change or stop the publish, and never
//!   runs on a visitor's request.
use super::{DbHost, Live, live};
use crate::content::error::{FieldError, Problem, Result};
use crate::content::schema::ContentType;
use crate::content::validate::Checked;
use crate::jobs::{self, Handlers, Job};
use crate::timing;
use baseline_ext::{Limits, Runtime};
use serde_json::{Map, Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

pub const AFTER_PUBLISH_JOB: &str = "extensions.after_publish";

/// The extension that owns a content type (`hello.event` → `hello`, `event`).
fn owner(type_name: &str) -> Option<(&str, &str)> {
    type_name.split_once('.')
}

/// The parts of each field type in `fields`, grouped: (group, its value as an object).
pub fn groups(
    fields: &[crate::content::schema::FieldDef],
    values: &Map<String, Value>,
) -> Vec<(
    crate::content::schema::FieldGroup,
    Map<String, Value>,
    String,
)> {
    let mut out: Vec<(
        crate::content::schema::FieldGroup,
        Map<String, Value>,
        String,
    )> = Vec::new();
    for f in fields {
        let Some(g) = &f.group else { continue };
        let part = f
            .name
            .strip_prefix(&format!("{}__", g.field))
            .unwrap_or(&f.name)
            .to_owned();
        let v = values.get(&f.name).cloned().unwrap_or(Value::Null);
        match out.iter_mut().find(|(og, _, _)| og.field == g.field) {
            Some((_, m, _)) => {
                m.insert(part, v);
            }
            None => {
                let mut m = Map::new();
                m.insert(part, v);
                out.push((g.clone(), m, f.name.clone()));
            }
        }
    }
    out
}

/// Runs the extension's checks on a save of one of its content types.
pub async fn check_save(
    conn: &mut PgConnection,
    site: Uuid,
    ct: &ContentType,
    checked: &Checked,
) -> Result<()> {
    let Some((ext, local)) = owner(&ct.machine_name) else {
        return Ok(());
    };
    let Some(live) = live(conn, site, ext).await? else {
        return Ok(());
    };
    let checks_type = live.manifest.hooks.check.iter().any(|t| t == local);
    let groups: Vec<_> = groups(&ct.fields, &checked.values)
        .into_iter()
        .filter(|(_, m, _)| m.values().any(|v| !v.is_null()))
        .collect();
    if !checks_type && groups.is_empty() {
        return Ok(());
    }
    let loaded = match live.loaded(conn, site).await? {
        Ok(l) => l,
        Err(e) => {
            tracing::error!(extension = ext, error = %e, "extensions: could not load for a save check");
            return Ok(());
        }
    };
    let mut errors = Vec::new();
    if checks_type {
        let values = Value::Object(checked.values.clone()).to_string();
        match Runtime::global()
            .check(&loaded, local, &checked.title, values, Limits::CHECK)
            .await
        {
            Ok(problems) => {
                for (field, message) in problems {
                    let path = match field.as_str() {
                        "" | "title" => "values.title".to_owned(),
                        f => format!("values.{f}"),
                    };
                    errors.push(FieldError::new(path, "extension_check", message));
                }
            }
            Err(e) => {
                tracing::error!(extension = ext, error = %e, "extensions: a save check failed; the save goes ahead")
            }
        }
    }
    for (g, value, first_part) in groups {
        let Some((_, field_type)) = g.field_type.split_once('.') else {
            continue;
        };
        match Runtime::global()
            .validate_field(
                &loaded,
                field_type,
                Value::Object(value).to_string(),
                Limits::CHECK,
            )
            .await
        {
            Ok(problems) => {
                for message in problems {
                    errors.push(FieldError::new(
                        format!("values.{first_part}"),
                        "extension_check",
                        format!("{}: {message}", g.label),
                    ));
                }
            }
            Err(e) => {
                tracing::error!(extension = ext, error = %e, "extensions: a field check failed; the save goes ahead")
            }
        }
    }
    Problem::from_errors(errors)
}

/// After an item is published: queue the extension's after-publish hook if it has one for the
/// item's type. In the publish's own transaction, so it runs only if the publish holds.
pub async fn published(
    conn: &mut PgConnection,
    site: Uuid,
    item: Uuid,
    type_name: &str,
    actor: Uuid,
) -> Result<()> {
    let Some((ext, local)) = owner(type_name) else {
        return Ok(());
    };
    let Some(live) = live(conn, site, ext).await? else {
        return Ok(());
    };
    if !live.manifest.hooks.after_publish.iter().any(|t| t == local) {
        return Ok(());
    }
    jobs::enqueue(
        &mut *conn,
        Job::new(
            AFTER_PUBLISH_JOB,
            json!({"extension": ext, "item": item, "actor": actor}),
        )
        .site(Some(site)),
    )
    .await?;
    Ok(())
}

pub fn handlers(h: Handlers) -> Handlers {
    h.on(AFTER_PUBLISH_JOB, |db, payload| {
        Box::pin(async move {
            let ext = payload["extension"].as_str().unwrap_or("").to_owned();
            let item: Uuid = payload["item"]
                .as_str()
                .and_then(|s| s.parse().ok())
                .ok_or_else(|| anyhow::anyhow!("no item"))?;
            let actor: Uuid = payload["actor"]
                .as_str()
                .and_then(|s| s.parse().ok())
                .unwrap_or(Uuid::nil());
            run_after_publish(&db, &ext, item, actor).await
        })
    })
}

/// The job: the extension's `after-publish` with the published item.
pub async fn run_after_publish(
    db: &sqlx::PgPool,
    ext: &str,
    item: Uuid,
    actor: Uuid,
) -> anyhow::Result<()> {
    let site = crate::sites::id(db).await?;
    let mut conn = db.acquire().await?;
    let Some(live): Option<Live> = live(&mut conn, site, ext)
        .await
        .map_err(|p| anyhow::anyhow!("{}", p.title))?
    else {
        return Ok(()); // turned off or removed since
    };
    let scope = live.scope();
    // The item as it is now published; unpublished since: nothing to do.
    let Some(it) = timing::db(
        sqlx::query_as::<_, super::ItemRow>(
            "SELECT i.id, i.type AS type_name, r.title, i.path, r.field_values, i.published_at
               FROM content_item i JOIN content_revision r ON r.id = i.published_revision_id
              WHERE i.site_id = $1 AND i.id = $2 AND i.trashed_at IS NULL",
        )
        .bind(site)
        .bind(item)
        .fetch_optional(&mut *conn),
    )
    .await?
    else {
        return Ok(());
    };
    let loaded = live
        .loaded(&mut conn, site)
        .await
        .map_err(|p| anyhow::anyhow!("{}", p.title))?
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    drop(conn);
    let mut item: baseline_ext::Item = it.into();
    // The guest sees its own types by their short names, as in its manifest.
    if let Some(short) = item.type_name.strip_prefix(&format!("{ext}.")) {
        item.type_name = short.to_owned();
    }
    let host = DbHost {
        db: db.clone(),
        site,
        scope,
        actor: crate::content::actor::Actor::system(actor),
        settings: live.settings.to_string(),
    };
    Runtime::global()
        .after_publish(&loaded, item, Box::new(host), Limits::JOB)
        .await
        .map_err(|e| anyhow::anyhow!("the {ext} extension's after-publish hook: {e}"))
}
