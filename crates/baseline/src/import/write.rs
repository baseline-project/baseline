//! Writing imported pages: a new item, or a new revision of one an earlier run made.
//!
//! Items are written here rather than through `content::items::create` so they keep what
//! Drupal knows: their id (chosen before any page is written, so links between pages resolve
//! in one pass), their address, when they were created and changed, who wrote them, and
//! whether they are live. Values are still validated by `content::validate`, exactly as an
//! editor's would be; a value that fails is left out and noted.

use crate::content::audit;
use crate::content::error::{Problem, Result};
use crate::content::render;
use crate::content::schema::{ContentType, SectionType};
use crate::content::validate::{self, Mode, SectionInput};
use crate::timing;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};
use sqlx::PgPool;
use std::collections::HashMap;
use uuid::Uuid;

pub struct ItemIn {
    pub id: Uuid,
    pub type_name: String,
    pub values: Map<String, Value>,
    pub sections: Vec<SectionInput>,
    pub path: String,
    pub published: bool,
    pub created: Option<DateTime<Utc>>,
    pub changed: Option<DateTime<Utc>>,
    /// Who made the page (Drupal's `uid`), or the importer.
    pub created_by: Uuid,
    /// Who wrote this revision (Drupal's `revision_uid`), or the importer.
    pub author: Uuid,
    pub message: String,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Written {
    Created,
    Updated,
    /// Left alone: in the trash or archived here.
    Skipped(String),
}

/// Content and section types, read once per page of items.
pub struct Types {
    pub content: HashMap<String, ContentType>,
    pub sections: HashMap<String, SectionType>,
}

/// Drops the values a validation problem names (`values.fee`, `sections[2].values.link`),
/// noting each message. False when nothing could be dropped.
fn drop_bad(
    p: &Problem,
    values: &mut Map<String, Value>,
    sections: &mut [SectionInput],
    notes: &mut Vec<String>,
) -> bool {
    let mut any = false;
    for e in &p.errors {
        let path = e.path.as_str();
        if let Some(k) = path.strip_prefix("values.") {
            let k = k.split(['.', '[']).next().unwrap_or(k);
            if k != "title" && values.remove(k).is_some() {
                notes.push(format!("Left out: {}", e.message));
                any = true;
            }
        } else if let Some(rest) = path.strip_prefix("sections[")
            && let Some((i, rest)) = rest.split_once(']')
            && let Ok(i) = i.parse::<usize>()
            && let Some(k) = rest.strip_prefix(".values.")
        {
            let k = k.split(['.', '[']).next().unwrap_or(k);
            if let Some(s) = sections.get_mut(i)
                && s.values.remove(k).is_some()
            {
                notes.push(format!("Left out: {}", e.message));
                any = true;
            }
        }
    }
    any
}

/// Validates (dropping what fails), then creates or updates the item.
pub async fn save(
    db: &PgPool,
    agent: Uuid,
    site: Uuid,
    types: &Types,
    mut item: ItemIn,
    notes: &mut Vec<String>,
) -> Result<Written> {
    let ct = types
        .content
        .get(&item.type_name)
        .ok_or_else(|| Problem::not_found("Content type"))?;
    let mut checked = None;
    for _ in 0..4 {
        match validate::check_revision(
            ct,
            &types.sections,
            item.values.clone(),
            item.sections.clone(),
            Mode::Draft,
        ) {
            Ok(c) => {
                checked = Some(c);
                break;
            }
            Err(p) if drop_bad(&p, &mut item.values, &mut item.sections, notes) => continue,
            Err(p) => return Err(p),
        }
    }
    let checked = checked
        .ok_or_else(|| Problem::bad_request("The page's values could not be made valid."))?;
    let mut publish = item.published;
    if publish
        && let Err(p) = validate::check_revision(
            ct,
            &types.sections,
            checked.values.clone(),
            checked
                .sections
                .iter()
                .map(|s| SectionInput {
                    id: Some(s.id),
                    section_type: s.section_type.clone(),
                    values: s.values.clone(),
                })
                .collect(),
            Mode::Complete,
        )
    {
        publish = false;
        let why: Vec<String> = p.errors.iter().map(|e| e.message.clone()).collect();
        notes.push(format!(
            "Published in Drupal, kept as a draft here: {}",
            why.join(" ")
        ));
    }
    let values = Value::Object(checked.values);
    let sections = serde_json::to_value(&checked.sections)?;
    let now = Utc::now();
    let changed = item.changed.unwrap_or(now);

    let mut tx = db.begin().await?;
    type Existing = (i32, String, Option<DateTime<Utc>>, Option<Uuid>, String);
    let existing: Option<Existing> = timing::db(
        sqlx::query_as(
            "SELECT revision_count, status, trashed_at, published_revision_id, path
               FROM content_item WHERE id = $1 AND site_id = $2 FOR UPDATE",
        )
        .bind(item.id)
        .bind(site)
        .fetch_optional(&mut *tx),
    )
    .await?;
    let rev = Uuid::now_v7();
    let written = match existing {
        None => {
            timing::db(
                sqlx::query(
                    "INSERT INTO content_item (id, site_id, type, status, title, path, latest_revision_id,
                                               published_revision_id, published_at, revision_count,
                                               created_by, updated_by, created_at, updated_at)
                     VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, 1, $10, $11, $12, $13)",
                )
                .bind(item.id)
                .bind(site)
                .bind(&item.type_name)
                .bind(if publish { "published" } else { "draft" })
                .bind(&checked.title)
                .bind(&item.path)
                .bind(rev)
                .bind(publish.then_some(rev))
                .bind(publish.then_some(changed))
                .bind(item.created_by)
                .bind(agent)
                .bind(item.created.unwrap_or(now))
                .bind(changed)
                .execute(&mut *tx),
            )
            .await?;
            insert_revision(
                &mut tx,
                rev,
                &item,
                1,
                &checked.title,
                &values,
                &sections,
                agent,
                changed,
            )
            .await?;
            audit::record(
                &mut tx,
                agent,
                "content.create",
                "content_item",
                item.id,
                None,
                Some(
                    json!({"type": item.type_name, "title": checked.title, "path": item.path,
                            "revision": 1, "from": "drupal"}),
                ),
            )
            .await?;
            if publish {
                publication(&mut tx, rev, item.id, agent).await?;
            }
            Written::Created
        }
        Some((_, _, Some(_), _, _)) => {
            Written::Skipped("It is in the trash here, so it was left alone.".into())
        }
        Some((_, status, ..)) if status == "archived" => {
            Written::Skipped("It is archived here, so it was left alone.".into())
        }
        Some((count, status, None, published_rev, _old_path)) => {
            let number = count + 1;
            insert_revision(
                &mut tx,
                rev,
                &item,
                number,
                &checked.title,
                &values,
                &sections,
                agent,
                now,
            )
            .await?;
            let was_live = published_rev.is_some();
            let (new_status, new_pub) = if publish {
                ("published", Some(rev))
            } else if was_live && status == "published" {
                // Unpublished in Drupal: take it down here too.
                ("draft", None)
            } else {
                ("draft", published_rev)
            };
            timing::db(
                sqlx::query(
                    "UPDATE content_item SET latest_revision_id = $2, revision_count = $3, title = $4,
                            status = $5, published_revision_id = $6,
                            published_at = CASE WHEN $6::uuid IS DISTINCT FROM published_revision_id AND $6::uuid IS NOT NULL
                                                THEN now() ELSE published_at END,
                            scheduled_revision_id = NULL, publish_at = NULL, scheduled_by = NULL,
                            updated_by = $7, updated_at = now()
                      WHERE id = $1",
                )
                .bind(item.id)
                .bind(rev)
                .bind(number)
                .bind(&checked.title)
                .bind(new_status)
                .bind(new_pub)
                .bind(agent)
                .execute(&mut *tx),
            )
            .await?;
            audit::record(
                &mut tx,
                agent,
                "content.save",
                "content_item",
                item.id,
                Some(json!({"status": status})),
                Some(json!({"status": new_status, "revision": number, "from": "drupal"})),
            )
            .await?;
            if publish {
                publication(&mut tx, rev, item.id, agent).await?;
            } else if was_live && new_pub.is_none() {
                audit::record(
                    &mut tx,
                    agent,
                    "content.unpublish",
                    "content_item",
                    item.id,
                    None,
                    None,
                )
                .await?;
            }
            Written::Updated
        }
    };
    let purge = if written == Written::Updated {
        render::item_changed(&mut tx, site, item.id, &item.type_name).await?
    } else {
        render::Purge::default()
    };
    tx.commit().await?;
    purge.send();
    Ok(written)
}

#[allow(clippy::too_many_arguments)]
async fn insert_revision(
    conn: &mut sqlx::PgConnection,
    rev: Uuid,
    item: &ItemIn,
    number: i32,
    title: &str,
    values: &Value,
    sections: &Value,
    agent: Uuid,
    at: DateTime<Utc>,
) -> Result<()> {
    // The Drupal author wrote it; the importer is credited for bringing it here.
    let credited: Vec<Uuid> = if item.author == agent {
        Vec::new()
    } else {
        vec![agent]
    };
    timing::db(
        sqlx::query(
            "INSERT INTO content_revision (id, item_id, number, title, field_values, sections,
                                           author_id, credited_ids, message, created_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
        )
        .bind(rev)
        .bind(item.id)
        .bind(number)
        .bind(title)
        .bind(values)
        .bind(sections)
        .bind(item.author)
        .bind(&credited)
        .bind(&item.message)
        .bind(at)
        .execute(conn),
    )
    .await?;
    Ok(())
}

async fn publication(
    conn: &mut sqlx::PgConnection,
    rev: Uuid,
    item: Uuid,
    agent: Uuid,
) -> Result<()> {
    timing::db(
        sqlx::query(
            "INSERT INTO content_publication (revision_id, item_id, published_by) VALUES ($1, $2, $3)",
        )
        .bind(rev)
        .bind(item)
        .bind(agent)
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        agent,
        "content.publish",
        "content_item",
        item,
        None,
        Some(json!({"from": "drupal"})),
    )
    .await
}
