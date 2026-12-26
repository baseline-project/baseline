//! Content items, revisions, workflow transitions, addresses and the trash.

use super::actor::Actor;
use super::audit;
use super::diff;
use super::error::{Problem, Result};
use super::path;
use super::render::{self, Purge};
use super::schema::ContentType;
use super::types;
use super::validate::{self, Section, SectionInput};
use super::workflow::{Action, Status};
use super::workflows::{self, Move, StateRef};
#[cfg(feature = "manage")]
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

/// Items stay in the trash this long before they are deleted for good (C15).
pub const TRASH_DAYS: i64 = 30;

/// The site content belongs to: the request's (see `crate::sites`). Every loader here
/// ([`lock`], [`view`], [`revision_by_number`]) answers only for this site's items: another
/// site's item is a missing one (404).
pub async fn current_site(conn: &mut PgConnection) -> Result<Uuid> {
    Ok(crate::sites::id(conn).await?)
}

#[derive(Debug, Clone, sqlx::FromRow)]
pub struct ItemRow {
    pub id: Uuid,
    pub site_id: Uuid,
    pub type_name: String,
    pub status: String,
    pub title: String,
    pub path: String,
    pub latest_revision_id: Uuid,
    pub published_revision_id: Option<Uuid>,
    pub scheduled_revision_id: Option<Uuid>,
    pub publish_at: Option<DateTime<Utc>>,
    pub scheduled_by: Option<Uuid>,
    pub published_at: Option<DateTime<Utc>>,
    pub revision_count: i32,
    pub created_by: Uuid,
    pub updated_by: Uuid,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub trashed_at: Option<DateTime<Utc>>,
    pub trashed_by: Option<Uuid>,
    pub unpublish_at: Option<DateTime<Utc>>,
    pub unpublish_by: Option<Uuid>,
    pub search_title: String,
    pub share_image: Option<Uuid>,
    /// The named state in its workflow (`content::workflows`); `None`: the first of its shape.
    pub state_id: Option<Uuid>,
}

/// Why a page's own settings (its address, title for search and sharing image), and putting it
/// in the trash or taking it out again, are not an editor's: visitors see the change at once,
/// with no publish in between.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Live {
    /// It has a published revision. In the trash it still counts: restoring puts it back on
    /// the site as it is.
    Published,
    /// Nobody has published it, but a revision is scheduled: the change would go live with it.
    Scheduled,
}

impl Live {
    fn of(published: bool, scheduled: bool) -> Option<Live> {
        if published {
            Some(Live::Published)
        } else if scheduled {
            Some(Live::Scheduled)
        } else {
            None
        }
    }

    /// "This page …", for a refusal.
    pub fn words(self, trashed: bool) -> &'static str {
        match (self, trashed) {
            (Live::Published, false) => "is live",
            (Live::Scheduled, false) => "is scheduled to go live",
            (Live::Published, true) => "was live when it went to the trash",
            (Live::Scheduled, true) => "was scheduled to go live when it went to the trash",
        }
    }
}

impl ItemRow {
    fn status(&self) -> Status {
        Status::parse(&self.status).unwrap_or(Status::Draft)
    }
    /// Whether changing this item's own settings, or trashing or restoring it, changes what
    /// visitors see (or will see) without anyone publishing.
    pub fn live(&self) -> Option<Live> {
        Live::of(
            self.published_revision_id.is_some(),
            self.scheduled_revision_id.is_some(),
        )
    }
    /// The rule for a live page: what `doing` names ("changing its address", "moving it to the
    /// trash") changes the site at once, so it is publishing and needs `content.publish`. A
    /// page nobody has published or scheduled stays `content.edit`'s. Checked on the locked
    /// row, in the functions that write ([`set_path`], [`trash`], [`untrash`],
    /// `page::update`), so every caller is held to it.
    #[cfg(feature = "manage")]
    pub(crate) fn publisher_only(&self, actor: &Actor, doing: &str) -> Result<()> {
        match self.live() {
            Some(live) if !actor.can(crate::permissions::CONTENT_PUBLISH) => Err(
                super::actor::forbidden_live(live.words(self.trashed_at.is_some()), doing),
            ),
            _ => Ok(()),
        }
    }
    fn summary(&self) -> Value {
        json!({
            "status": self.status,
            "path": self.path,
            "revision": self.revision_count,
            "published_revision_id": self.published_revision_id,
            "trashed": self.trashed_at.is_some(),
        })
    }
}

pub(crate) async fn lock(conn: &mut PgConnection, id: Uuid) -> Result<ItemRow> {
    crate::timing::db(sqlx::query_as::<_, ItemRow>(r#"SELECT id, site_id, type AS type_name, status, title, path, latest_revision_id,
                  published_revision_id, scheduled_revision_id, publish_at, scheduled_by, published_at,
                  revision_count, created_by, updated_by, created_at, updated_at, trashed_at, trashed_by,
                  unpublish_at, unpublish_by, search_title, share_image, state_id
             FROM content_item WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())
              FOR UPDATE"#).bind(id).bind(crate::sites::current()).fetch_optional(conn)).await?
    .ok_or_else(|| Problem::not_found("Content item"))
}

#[derive(Debug, Clone, Serialize, sqlx::FromRow)]
pub struct Revision {
    pub id: Uuid,
    pub item_id: Uuid,
    pub number: i32,
    pub title: String,
    pub values: Value,
    pub sections: Value,
    pub author_id: Uuid,
    pub credited_ids: Vec<Uuid>,
    pub message: String,
    pub restored_from: Option<Uuid>,
    pub created_at: DateTime<Utc>,
}

async fn revision_by_id(conn: &mut PgConnection, id: Uuid) -> Result<Revision> {
    crate::timing::db(
        sqlx::query_as::<_, Revision>(
            r#"SELECT id, item_id, number, title, field_values AS "values", sections, author_id,
                  credited_ids, message, restored_from, created_at
             FROM content_revision WHERE id = $1"#,
        )
        .bind(id)
        .fetch_one(conn),
    )
    .await
    .map_err(Problem::from)
}

pub async fn revision_by_number(
    conn: &mut PgConnection,
    item_id: Uuid,
    number: i32,
) -> Result<Revision> {
    crate::timing::db(
        sqlx::query_as::<_, Revision>(
            r#"SELECT id, item_id, number, title, field_values AS "values", sections, author_id,
                  credited_ids, message, restored_from, created_at
             FROM content_revision r WHERE item_id = $1 AND number = $2
              AND EXISTS (SELECT 1 FROM content_item i WHERE i.id = r.item_id
                            AND i.site_id = COALESCE($3::uuid, site_only()))"#,
        )
        .bind(item_id)
        .bind(number)
        .bind(crate::sites::current())
        .fetch_optional(conn),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Revision"))
}

#[derive(Debug, Serialize)]
pub struct RevisionRef {
    pub id: Uuid,
    pub number: i32,
}

#[derive(Debug, Serialize)]
pub struct Scheduled {
    pub revision_id: Uuid,
    pub publish_at: DateTime<Utc>,
    pub scheduled_by: Option<Uuid>,
}

/// An item as the API returns it: the latest revision in full, plus what visitors see.
#[derive(Debug, Serialize)]
pub struct ItemView {
    pub id: Uuid,
    pub site_id: Uuid,
    #[serde(rename = "type")]
    pub type_name: String,
    pub status: String,
    pub title: String,
    pub path: String,
    pub created_by: Uuid,
    pub updated_by: Uuid,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    /// The revision editors work on ("Your changes are saved as revision 14").
    pub latest_revision: Revision,
    /// What visitors see ("Visitors still see revision 12"), if anything.
    pub published_revision: Option<RevisionRef>,
    pub published_at: Option<DateTime<Utc>>,
    pub scheduled: Option<Scheduled>,
    pub trashed_at: Option<DateTime<Utc>>,
    pub trashed_by: Option<Uuid>,
    /// The v1 actions its workflow allows now.
    pub allowed_actions: Vec<Action>,
    /// The named state it is in, in its type's workflow (`None` if the workflow has no state
    /// of its status).
    pub state: Option<StateRef>,
    /// Every move its workflow allows now: send `{"to": <state id>}` or the action. A live
    /// page with a newer draft has `unpublish` among them, which leaves the item in its state.
    pub moves: Vec<Move>,
    pub pending_suggestions: i64,
    /// C10 "Unpublish on": when the live page comes off the site.
    pub unpublish_at: Option<DateTime<Utc>>,
    /// C10 "Title for search": the page's `<title>` when set.
    pub search_title: String,
    /// C10 sharing image (a media id); the site's default when `None`.
    pub share_image: Option<Uuid>,
}

impl ItemView {
    /// Its status as the admin shows it (`fmt::item_status`): the mark's kind and the words.
    /// `day`: with the day a scheduled update goes out, where there is room for it.
    pub fn shown_status(&self, day: bool) -> (&'static str, String) {
        crate::fmt::item_status(
            &self.status,
            self.published_revision.is_some(),
            self.scheduled
                .as_ref()
                .filter(|_| day)
                .map(|s| s.publish_at),
            Utc::now(),
        )
    }

    /// The day on its own, for after the words (`fmt::status_day`).
    pub fn status_day(&self) -> String {
        crate::fmt::status_day(
            &self.status,
            self.published_revision.is_some(),
            self.scheduled.as_ref().map(|s| s.publish_at),
            Utc::now(),
        )
    }

    /// The same for a phone's header (`fmt::status_short`).
    pub fn short_status(&self) -> &'static str {
        crate::fmt::status_short(&self.status, self.published_revision.is_some())
    }

    /// As [`ItemRow::live`]: its address, title for search and sharing image need
    /// `content.publish` to change.
    pub fn live(&self) -> Option<Live> {
        Live::of(self.published_revision.is_some(), self.scheduled.is_some())
    }
}

/// One item, for a caller: needs `content.view`.
pub async fn get(conn: &mut PgConnection, actor: &Actor, id: Uuid) -> Result<ItemView> {
    actor.require(crate::permissions::CONTENT_VIEW)?;
    view(conn, id).await
}

/// One revision, for a caller: needs `content.view`.
pub async fn revision(
    conn: &mut PgConnection,
    actor: &Actor,
    item_id: Uuid,
    number: i32,
) -> Result<Revision> {
    actor.require(crate::permissions::CONTENT_VIEW)?;
    revision_by_number(conn, item_id, number).await
}

/// Where an item is in its workflow and every move it can make now, the live page's own among
/// them when a newer revision is over it (`workflows::with_live_page`).
async fn place(conn: &mut PgConnection, item: &ItemRow) -> Result<workflows::Position> {
    let mut pos =
        workflows::position(&mut *conn, &item.type_name, item.status(), item.state_id).await?;
    if item.trashed_at.is_some() {
        pos.moves.clear();
    } else if item.published_revision_id.is_some() {
        workflows::with_live_page(conn, &item.type_name, &mut pos).await?;
    }
    Ok(pos)
}

/// The item, unchecked: for this module's own use after a write it has checked.
pub async fn view(conn: &mut PgConnection, id: Uuid) -> Result<ItemView> {
    let item = crate::timing::db(sqlx::query_as::<_, ItemRow>(r#"SELECT id, site_id, type AS type_name, status, title, path, latest_revision_id,
                  published_revision_id, scheduled_revision_id, publish_at, scheduled_by, published_at,
                  revision_count, created_by, updated_by, created_at, updated_at, trashed_at, trashed_by,
                  unpublish_at, unpublish_by, search_title, share_image, state_id
             FROM content_item WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())"#).bind(id).bind(crate::sites::current()).fetch_optional(&mut *conn)).await?
    .ok_or_else(|| Problem::not_found("Content item"))?;
    let latest = revision_by_id(conn, item.latest_revision_id).await?;
    let published = match item.published_revision_id {
        Some(p) if p == latest.id => Some(RevisionRef {
            id: p,
            number: latest.number,
        }),
        Some(p) => Some(RevisionRef {
            id: p,
            number: crate::timing::db(
                sqlx::query_scalar("SELECT number FROM content_revision WHERE id = $1")
                    .bind(p)
                    .fetch_one(&mut *conn),
            )
            .await?,
        }),
        None => None,
    };
    let pending = crate::timing::db(sqlx::query_scalar(r#"SELECT count(*) AS n FROM content_suggestion WHERE item_id = $1 AND status = 'pending'"#).bind(id).fetch_one(&mut *conn)).await?;
    let pos = place(&mut *conn, &item).await?;
    Ok(ItemView {
        allowed_actions: pos.actions(),
        state: pos.state,
        moves: pos.moves,
        scheduled: match (item.scheduled_revision_id, item.publish_at) {
            (Some(revision_id), Some(publish_at)) => Some(Scheduled {
                revision_id,
                publish_at,
                scheduled_by: item.scheduled_by,
            }),
            _ => None,
        },
        id: item.id,
        site_id: item.site_id,
        type_name: item.type_name,
        status: item.status,
        title: item.title,
        path: item.path,
        created_by: item.created_by,
        updated_by: item.updated_by,
        created_at: item.created_at,
        updated_at: item.updated_at,
        latest_revision: latest,
        published_revision: published,
        published_at: item.published_at,
        trashed_at: item.trashed_at,
        trashed_by: item.trashed_by,
        pending_suggestions: pending,
        unpublish_at: item.unpublish_at,
        search_title: item.search_title,
        share_image: item.share_image,
    })
}

async fn load_type(conn: &mut PgConnection, name: &str) -> Result<ContentType> {
    types::content_type(conn, name).await?.ok_or_else(|| {
        Problem::validation(vec![super::error::FieldError::new(
            "type",
            "unknown_content_type",
            format!("There is no content type called {name}."),
        )])
    })
}

/// Picks a free address: `base`, then `base-2`, `base-3`, ...
async fn free_path(conn: &mut PgConnection, site_id: Uuid, base: &str) -> Result<String> {
    for n in 1..=1000 {
        let candidate = if n == 1 {
            base.to_string()
        } else {
            format!("{base}-{n}")
        };
        if !path_taken(conn, site_id, &candidate, None).await? {
            return Ok(candidate);
        }
    }
    Err(Problem::conflict(
        "path_taken",
        format!("No free address near {base}."),
    ))
}

/// Whether an address belongs to another item or a redirect that is not this item's own.
async fn path_taken(
    conn: &mut PgConnection,
    site_id: Uuid,
    p: &str,
    except_item: Option<Uuid>,
) -> Result<bool> {
    Ok(crate::timing::db(
        sqlx::query_scalar(
            r#"SELECT EXISTS (SELECT 1 FROM content_item WHERE site_id = $1 AND path = $2
                            AND id IS DISTINCT FROM $3)
               OR EXISTS (SELECT 1 FROM redirect WHERE site_id = $1 AND from_path = $2
                            AND (item_id IS NULL OR item_id IS DISTINCT FROM $3)) AS taken"#,
        )
        .bind(site_id)
        .bind(p)
        .bind(except_item)
        .fetch_one(conn),
    )
    .await?)
}

#[derive(Debug, Deserialize)]
pub struct CreateInput {
    #[serde(rename = "type")]
    pub type_name: String,
    #[serde(default)]
    pub values: Map<String, Value>,
    /// Leave out to start with the type's default sections.
    #[serde(default)]
    pub sections: Option<Vec<SectionInput>>,
    /// Leave out to use the type's address pattern.
    #[serde(default)]
    pub path: Option<String>,
    #[serde(default)]
    pub message: String,
}

#[cfg(feature = "manage")]
pub async fn create(db: &PgPool, actor: &Actor, input: CreateInput) -> Result<ItemView> {
    actor.require(crate::permissions::CONTENT_EDIT)?;
    let actor = actor.id;

    let mut tx = db.begin().await?;
    let site_id = current_site(&mut tx).await?;
    let ct = load_type(&mut tx, &input.type_name).await?;
    let sts = types::section_types(&mut tx).await?;
    let mut values = input.values;
    validate::apply_defaults(&ct.fields, &mut values);
    let sections = input.sections.unwrap_or_else(|| {
        ct.default_sections
            .iter()
            .map(|d| SectionInput {
                id: None,
                section_type: d.section_type.clone(),
                values: Map::new(),
            })
            .collect()
    });
    let checked = validate::check_revision(&ct, &sts, values, sections, validate::Mode::Draft)?;
    // An extension's content type: its save check (`crate::extensions::hooks`).
    crate::extensions::hooks::check_save(&mut tx, site_id, &ct, &checked).await?;
    let id = Uuid::now_v7();
    let item_path = match input.path {
        Some(p) => {
            let p = path::normalise(&p).map_err(|m| path_error(&m))?;
            if path_taken(&mut tx, site_id, &p, None).await? {
                return Err(Problem::conflict(
                    "path_taken",
                    format!("{p} is already used by another page or redirect."),
                ));
            }
            p
        }
        None => {
            let pattern = ct.url_pattern.as_deref().unwrap_or("/{title}");
            let raw = path::expand(pattern, &checked.title, &ct.machine_name, id, Utc::now());
            let p = path::normalise(&raw).map_err(|m| path_error(&m))?;
            free_path(&mut tx, site_id, &p).await?
        }
    };
    let rev_id = Uuid::now_v7();
    crate::timing::db(
        sqlx::query(
            "INSERT INTO content_item (id, site_id, type, status, title, path, latest_revision_id,
                                   revision_count, created_by, updated_by)
         VALUES ($1, $2, $3, 'draft', $4, $5, $6, 1, $7, $7)",
        )
        .bind(id)
        .bind(site_id)
        .bind(&ct.machine_name)
        .bind(&checked.title)
        .bind(&item_path)
        .bind(rev_id)
        .bind(actor)
        .execute(&mut *tx),
    )
    .await?;
    crate::timing::db(sqlx::query("INSERT INTO content_revision (id, item_id, number, title, field_values, sections, author_id, message)
         VALUES ($1, $2, 1, $3, $4, $5, $6, $7)").bind(rev_id).bind(id).bind(&checked.title).bind(Value::Object(checked.values)).bind(serde_json::to_value(&checked.sections)?).bind(actor).bind(&input.message).execute(&mut *tx)).await?;
    audit::record(
        &mut tx,
        actor,
        "content.create",
        "content_item",
        id,
        None,
        Some(json!({"type": ct.machine_name, "title": checked.title, "path": item_path, "revision": 1})),
    )
    .await?;
    let v = view(&mut tx, id).await?;
    tx.commit().await?;
    Ok(v)
}

fn path_error(m: &str) -> Problem {
    Problem::validation(vec![super::error::FieldError::new("path", "path", m)])
}

/// What to save as a new revision.
pub struct NewRevision {
    pub values: Map<String, Value>,
    pub sections: Vec<SectionInput>,
    pub message: String,
    pub credited: Vec<Uuid>,
    pub restored_from: Option<Uuid>,
}

#[cfg(feature = "manage")]
/// Validates and stores a new revision on a locked item, and moves the item's pointers.
/// Visitors keep seeing the published revision.
async fn save_revision(
    conn: &mut PgConnection,
    actor: Uuid,
    item: &ItemRow,
    rev: NewRevision,
    audit_action: &str,
) -> Result<Revision> {
    if item.trashed_at.is_some() {
        return Err(Problem::conflict(
            "trashed",
            "This item is in the trash. Restore it before editing.",
        ));
    }
    let Some(next_status) = item.status().after_save() else {
        return Err(Problem::conflict(
            "archived",
            "This item is archived. Unarchive it before editing.",
        ));
    };
    let ct = load_type(conn, &item.type_name).await?;
    let sts = types::section_types(conn).await?;
    let (mut values, mut sections) = (rev.values, rev.sections);
    let base = revision_by_id(conn, rev.restored_from.unwrap_or(item.latest_revision_id)).await?;
    validate::drop_orphans(
        &ct,
        &sts,
        &mut values,
        &mut sections,
        &base.values,
        &base.sections,
    );
    let checked = validate::check_revision(&ct, &sts, values, sections, validate::Mode::Draft)?;
    crate::extensions::hooks::check_save(conn, item.site_id, &ct, &checked).await?;
    let number = item.revision_count + 1;
    let rev_id = Uuid::now_v7();
    crate::timing::db(sqlx::query("INSERT INTO content_revision (id, item_id, number, title, field_values, sections, author_id,
                                       credited_ids, message, restored_from)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)").bind(rev_id).bind(item.id).bind(number).bind(&checked.title).bind(Value::Object(checked.values)).bind(serde_json::to_value(&checked.sections)?).bind(actor).bind(&rev.credited).bind(&rev.message).bind(rev.restored_from).execute(&mut *conn)).await?;
    // A save un-schedules: what was scheduled is no longer the latest revision.
    crate::timing::db(sqlx::query("UPDATE content_item SET latest_revision_id = $2, revision_count = $3, title = $4, status = $5,
                updated_by = $6, updated_at = now(),
                scheduled_revision_id = NULL, publish_at = NULL, scheduled_by = NULL
          WHERE id = $1").bind(item.id).bind(rev_id).bind(number).bind(&checked.title).bind(next_status.as_str()).bind(actor).execute(&mut *conn)).await?;
    audit::record(
        conn,
        actor,
        audit_action,
        "content_item",
        item.id,
        Some(item.summary()),
        Some(json!({"status": next_status.as_str(), "revision": number, "credited": rev.credited})),
    )
    .await?;
    // Saved while it waits for review: the queue's line about what changed follows.
    if next_status == Status::InReview {
        super::review::remember(conn, item.id).await?;
    }
    revision_by_id(conn, rev_id).await
}

#[derive(Debug, Deserialize)]
pub struct SaveInput {
    #[serde(default)]
    pub values: Map<String, Value>,
    #[serde(default)]
    pub sections: Vec<SectionInput>,
    #[serde(default)]
    pub message: String,
    /// The revision the editor started from. If someone saved since, the save is refused (409)
    /// rather than silently overwriting their work.
    #[serde(default)]
    pub base_revision_id: Option<Uuid>,
}

#[cfg(feature = "manage")]
pub async fn save_draft(
    db: &PgPool,
    actor: &Actor,
    id: Uuid,
    input: SaveInput,
) -> Result<ItemView> {
    actor.require(crate::permissions::CONTENT_EDIT)?;
    let actor = actor.id;

    let mut tx = db.begin().await?;
    let item = lock(&mut tx, id).await?;
    if let Some(base) = input.base_revision_id
        && base != item.latest_revision_id
    {
        return Err(Problem::conflict(
            "stale",
            "Someone saved a newer revision since you started. Reload to see it.",
        ));
    }
    save_revision(
        &mut tx,
        actor,
        &item,
        NewRevision {
            values: input.values,
            sections: input.sections,
            message: input.message,
            credited: Vec::new(),
            restored_from: None,
        },
        "content.save",
    )
    .await?;
    let v = view(&mut tx, id).await?;
    tx.commit().await?;
    Ok(v)
}

#[cfg(feature = "manage")]
/// Restores an old revision by saving a copy of it as the newest revision.
pub async fn restore(db: &PgPool, actor: &Actor, id: Uuid, number: i32) -> Result<ItemView> {
    actor.require(crate::permissions::CONTENT_EDIT)?;
    let actor = actor.id;

    let mut tx = db.begin().await?;
    let item = lock(&mut tx, id).await?;
    let old = revision_by_number(&mut tx, id, number).await?;
    let values: Map<String, Value> = serde_json::from_value(old.values)?;
    let sections: Vec<Section> = serde_json::from_value(old.sections)?;
    save_revision(
        &mut tx,
        actor,
        &item,
        NewRevision {
            values,
            sections: sections
                .into_iter()
                .map(|s| SectionInput {
                    id: Some(s.id),
                    section_type: s.section_type,
                    values: s.values,
                })
                .collect(),
            message: format!("Restored revision {number}"),
            credited: Vec::new(),
            restored_from: Some(old.id),
        },
        "content.restore_revision",
    )
    .await?;
    let v = view(&mut tx, id).await?;
    tx.commit().await?;
    Ok(v)
}

#[cfg(feature = "manage")]
/// Saves an accepted suggestion's change (see `suggestions`).
pub(super) async fn save_from_suggestion(
    conn: &mut PgConnection,
    accepter: Uuid,
    item_id: Uuid,
    build: impl FnOnce(&ItemRow, Revision) -> Result<NewRevision>,
) -> Result<Revision> {
    let item = lock(conn, item_id).await?;
    let latest = revision_by_id(conn, item.latest_revision_id).await?;
    let rev = build(&item, latest)?;
    save_revision(conn, accepter, &item, rev, "content.accept_suggestion").await
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct RevisionSummary {
    pub id: Uuid,
    pub number: i32,
    pub title: String,
    pub author_id: Uuid,
    pub credited_ids: Vec<Uuid>,
    pub message: String,
    pub restored_from: Option<Uuid>,
    pub created_at: DateTime<Utc>,
    /// Visitors see this revision now.
    pub is_published: bool,
    /// This revision was live at some point (C12 labels it "Published").
    pub was_published: bool,
    pub is_latest: bool,
}

pub async fn revisions(db: &PgPool, actor: &Actor, id: Uuid) -> Result<Vec<RevisionSummary>> {
    actor.require(crate::permissions::CONTENT_VIEW)?;

    let mut conn = db.acquire().await?;
    view(&mut conn, id).await?; // 404 for a missing item
    Ok(crate::timing::db(sqlx::query_as::<_, RevisionSummary>(r#"SELECT r.id, r.number, r.title, r.author_id, r.credited_ids, r.message, r.restored_from,
                  r.created_at,
                  (r.id = i.published_revision_id) IS TRUE AS is_published,
                  EXISTS (SELECT 1 FROM content_publication p WHERE p.revision_id = r.id) AS was_published,
                  (r.id = i.latest_revision_id) AS is_latest
             FROM content_revision r JOIN content_item i ON i.id = r.item_id
            WHERE r.item_id = $1 ORDER BY r.number DESC"#).bind(id).fetch_all(&mut *conn)).await?)
}

/// What changed from revision `from` to `to`. With the newest revision as `to`, `settings` has
/// the page's address, title for search and sharing image at its last publish and now
/// (`content::since`); `null` when the page was never published, or that cannot be known.
pub async fn compare(db: &PgPool, actor: &Actor, id: Uuid, from: i32, to: i32) -> Result<Value> {
    actor.require(crate::permissions::CONTENT_VIEW)?;

    let mut conn = db.acquire().await?;
    let item = view(&mut conn, id).await?;
    let a = revision_by_number(&mut conn, id, from).await?;
    let b = revision_by_number(&mut conn, id, to).await?;
    let ct = load_type(&mut conn, &item.type_name).await?;
    let sts = types::section_types(&mut conn).await?;
    let av: Map<String, Value> = serde_json::from_value(a.values)?;
    let bv: Map<String, Value> = serde_json::from_value(b.values)?;
    let asec: Vec<Section> = serde_json::from_value(a.sections)?;
    let bsec: Vec<Section> = serde_json::from_value(b.sections)?;
    let d = diff::compare(&ct.fields, &sts, &av, &asec, &bv, &bsec);
    // The page's own settings go with the newest revision only: they are what they are now.
    let settings = if b.id == item.latest_revision.id {
        super::since::since(&mut conn, &[id]).await?.remove(&id)
    } else {
        None
    };
    Ok(json!({
        "from": {"id": a.id, "number": a.number, "author_id": a.author_id, "created_at": a.created_at},
        "to": {"id": b.id, "number": b.number, "author_id": b.author_id, "created_at": b.created_at},
        "diff": d,
        "settings": settings.map(|s| s.json()),
    }))
}

#[derive(Debug, Default, Deserialize)]
pub struct TransitionInput {
    /// The v1 action (`publish`); the workflow decides which state it lands in.
    #[serde(default)]
    pub action: Option<Action>,
    /// Or the state to move to, by id (the item's `moves` list them).
    #[serde(default)]
    pub to: Option<Uuid>,
    /// For `schedule`: when the latest revision goes live.
    #[serde(default)]
    pub publish_at: Option<DateTime<Utc>>,
    #[serde(default)]
    pub message: String,
    /// Move this language's translation instead of the original (`content::translations`).
    #[serde(default)]
    pub lang: Option<String>,
}

impl TransitionInput {
    /// Just the action, as the admin screens send it.
    pub fn action(action: Action) -> Self {
        TransitionInput {
            action: Some(action),
            ..Default::default()
        }
    }
}

#[cfg(feature = "manage")]
/// Moves an item through its type's workflow, by action or to a named state. The one gate for
/// every status change people and agents make (the editor, C09, bulk actions, the API, MCP and
/// approved agent requests): the workflow must have the move, and the actor must hold its
/// permission and one of its roles (`workflows::check_move`).
pub async fn transition(
    db: &PgPool,
    actor: &Actor,
    id: Uuid,
    input: TransitionInput,
) -> Result<(ItemView, Purge)> {
    if let Some(a) = input.action {
        actor.require(super::actor::action_permission(a))?;
    }
    let mut tx = db.begin().await?;
    let item = lock(&mut tx, id).await?;
    if item.trashed_at.is_some() {
        return Err(Problem::conflict(
            "trashed",
            "This item is in the trash. Restore it first.",
        ));
    }
    if let Some(lang) = input.lang.clone() {
        let purge =
            super::translations::apply_transition(&mut tx, actor, &item, &lang, &input).await?;
        let v = view(&mut tx, id).await?;
        tx.commit().await?;
        return Ok((v, purge));
    }
    let pos = place(&mut tx, &item).await?;
    let m = pos.pick(input.action, input.to)?;
    workflows::check_move(&mut tx, actor, &m).await?;
    let purge = apply_transition(&mut tx, actor.id, &item, &m, input).await?;
    let v = view(&mut tx, id).await?;
    tx.commit().await?;
    Ok((v, purge))
}

#[cfg(feature = "manage")]
/// Makes a move the caller has checked (or the scheduler's publish).
async fn apply_transition(
    conn: &mut PgConnection,
    actor: Uuid,
    item: &ItemRow,
    m: &Move,
    input: TransitionInput,
) -> Result<Purge> {
    if item.trashed_at.is_some() {
        return Err(Problem::conflict(
            "trashed",
            "This item is in the trash. Restore it first.",
        ));
    }
    let to = m.status;
    let Some(action) = m.action else {
        return move_within_shape(conn, actor, item, m, &input.message).await;
    };
    if matches!(action, Action::Submit | Action::Schedule | Action::Publish) {
        check_complete(conn, item).await?;
    }
    // Pointers after the transition.
    let mut published = item.published_revision_id;
    let mut published_at = item.published_at;
    let (mut sched_rev, mut publish_at, mut sched_by) = (
        item.scheduled_revision_id,
        item.publish_at,
        item.scheduled_by,
    );
    let mut visible_change = false;
    // Unpublishing a page with a newer revision over it takes down the one visitors see. The
    // newer one stays as it is: its state, and its schedule if it has one.
    let stays = action == Action::Unpublish && item.status() != Status::Published;
    match action {
        Action::Schedule => {
            let at = input.publish_at.ok_or_else(|| {
                Problem::validation(vec![super::error::FieldError::new(
                    "publish_at",
                    "required",
                    "Choose when to publish.",
                )])
            })?;
            if at <= Utc::now() {
                return Err(Problem::validation(vec![super::error::FieldError::new(
                    "publish_at",
                    "past",
                    "Choose a time in the future, or publish now.",
                )]));
            }
            (sched_rev, publish_at, sched_by) =
                (Some(item.latest_revision_id), Some(at), Some(actor));
        }
        Action::Unschedule => (sched_rev, publish_at, sched_by) = (None, None, None),
        Action::Publish => {
            published = Some(item.latest_revision_id);
            published_at = Some(Utc::now());
            (sched_rev, publish_at, sched_by) = (None, None, None);
            visible_change = true;
        }
        Action::Unpublish | Action::Archive => {
            visible_change = published.is_some();
            published = None;
        }
        Action::Submit | Action::Return | Action::Unarchive => {}
    }
    // Taken off the site by hand: a pending "Unpublish on" has nothing left to do, unless it is
    // for the revision that is still scheduled to go live before it.
    let off = matches!(action, Action::Unpublish | Action::Archive)
        && !(sched_rev.is_some() && item.unpublish_at > publish_at);
    crate::timing::db(
        sqlx::query(
            "UPDATE content_item SET status = $2, published_revision_id = $3, published_at = $4,
                scheduled_revision_id = $5, publish_at = $6, scheduled_by = $7,
                updated_by = $8, updated_at = now(),
                unpublish_at = CASE WHEN $9 THEN NULL ELSE unpublish_at END,
                unpublish_by = CASE WHEN $9 THEN NULL ELSE unpublish_by END,
                state_id = $10
          WHERE id = $1",
        )
        .bind(item.id)
        .bind(to.as_str())
        .bind(published)
        .bind(published_at)
        .bind(sched_rev)
        .bind(publish_at)
        .bind(sched_by)
        .bind(actor)
        .bind(off)
        .bind(if stays { item.state_id } else { m.to })
        .execute(&mut *conn),
    )
    .await?;
    if action == Action::Publish {
        crate::timing::db(sqlx::query("INSERT INTO content_publication (revision_id, item_id, published_by) VALUES ($1, $2, $3)").bind(item.latest_revision_id).bind(item.id).bind(actor).execute(&mut *conn)).await?;
        // An extension's after-publish hook, queued (`crate::extensions::hooks`).
        crate::extensions::hooks::published(conn, item.site_id, item.id, &item.type_name, actor)
            .await?;
    }
    // Sent for review: what changed, in one line, for the review queue.
    if to == Status::InReview && !stays {
        super::review::remember(conn, item.id).await?;
    }
    // The move by its name in the workflow: the review queue says what was decided with it.
    let mut after =
        json!({"status": to.as_str(), "published_revision_id": published, "move": m.name});
    if let Some(state) = m.to {
        after["state_id"] = json!(state);
        after["state"] = json!(m.to_name);
    }
    if let Some(at) = publish_at {
        after["publish_at"] = json!(at);
    }
    if !input.message.is_empty() {
        after["message"] = json!(input.message);
    }
    audit::record(
        conn,
        actor,
        &format!("content.{}", action.as_str()),
        "content_item",
        item.id,
        Some(item.summary()),
        Some(after),
    )
    .await?;
    if visible_change {
        render::item_changed(conn, item.site_id, item.id, &item.type_name).await
    } else {
        Ok(Purge::default())
    }
}

/// A move between two states of one shape (Legal review to Final review): only the state
/// changes.
async fn move_within_shape(
    conn: &mut PgConnection,
    actor: Uuid,
    item: &ItemRow,
    m: &Move,
    message: &str,
) -> Result<Purge> {
    crate::timing::db(
        sqlx::query(
            "UPDATE content_item SET state_id = $2, updated_by = $3, updated_at = now() WHERE id = $1",
        )
        .bind(item.id)
        .bind(m.to)
        .bind(actor)
        .execute(&mut *conn),
    )
    .await?;
    let mut after =
        json!({"status": item.status, "state_id": m.to, "state": m.to_name, "move": m.name});
    if !message.is_empty() {
        after["message"] = json!(message);
    }
    audit::record(
        conn,
        actor,
        "content.move",
        "content_item",
        item.id,
        Some(json!({"status": item.status, "state_id": item.state_id})),
        Some(after),
    )
    .await?;
    Ok(Purge::default())
}

/// Before an item goes for review or live, its latest revision must be complete: every
/// required field filled in, in the item and in each section.
async fn check_complete(conn: &mut PgConnection, item: &ItemRow) -> Result<()> {
    let rev = revision_by_id(conn, item.latest_revision_id).await?;
    let ct = load_type(conn, &item.type_name).await?;
    let sts = types::section_types(conn).await?;
    let sections: Vec<Section> = serde_json::from_value(rev.sections)?;
    validate::check_revision(
        &ct,
        &sts,
        serde_json::from_value(rev.values)?,
        sections
            .into_iter()
            .map(|s| SectionInput {
                id: Some(s.id),
                section_type: s.section_type,
                values: s.values,
            })
            .collect(),
        validate::Mode::Complete,
    )
    .map(|_| ())
}

/// The audit action for an item whose scheduled publish did not happen ([`missed_schedule`]).
pub const SCHEDULE_FAILED: &str = "content.schedule_failed";

/// How long the scheduler keeps trying an item that the server, not the item, keeps from being
/// published (the database, a bug), in minutes. After that it is treated as any other item
/// that cannot be: off its schedule, and someone is told.
#[cfg(feature = "manage")]
const KEEP_TRYING: i64 = 10;

#[cfg(feature = "manage")]
/// Publishes scheduled items whose time has come, and empties the trash of items older than
/// [`TRASH_DAYS`], on every site. Returns (published, deleted).
///
/// Every item is on its own: one that cannot be published or deleted is reported, and the run
/// goes on to the next. An item in the trash is not published; its schedule waits with it.
pub async fn run_due(db: &PgPool) -> Result<(usize, usize)> {
    let published = publish_all_due(db).await;
    let deleted = empty_trash(db).await;
    Ok((published?, deleted?))
}

#[cfg(feature = "manage")]
async fn publish_all_due(db: &PgPool) -> Result<usize> {
    let mut published = 0;
    // Each item once in a run, whatever comes of it.
    let mut tried: Vec<Uuid> = Vec::new();
    loop {
        let due: Option<(Uuid, Uuid)> = crate::timing::db(
            sqlx::query_as(
                "SELECT id, site_id FROM content_item
                  WHERE status = 'scheduled' AND publish_at <= now() AND trashed_at IS NULL
                    AND id <> ALL ($1)
                  ORDER BY publish_at, id LIMIT 1",
            )
            .bind(&tried)
            .fetch_optional(db),
        )
        .await?;
        let Some((id, site)) = due else {
            return Ok(published);
        };
        tried.push(id);
        // Each item in its own site's scope (`crate::sites`), and on a task of its own, as the
        // job worker runs its jobs: a panic is this item's failure, not the scheduler's.
        let pool = db.clone();
        let one = crate::sites::scope(site, async move { publish_one(&pool, id).await });
        let done = tokio::spawn(one).await.unwrap_or_else(|e| {
            Err(Problem::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "internal",
                format!("Publishing stopped: {e}"),
            ))
        });
        match done {
            Ok(true) => published += 1,
            // Another server published it, or someone changed it in the meantime.
            Ok(false) => {}
            Err(p) => {
                tracing::warn!(error = %p, %id, "content: a scheduled item was not published");
                if let Err(e) = crate::sites::scope(site, not_published(db, id, &p)).await {
                    tracing::warn!(error = %e, %id, "content: could not record that");
                }
            }
        }
    }
}

#[cfg(feature = "manage")]
/// Publishes item `id` if it is still due and no other server is at it.
async fn publish_one(db: &PgPool, id: Uuid) -> Result<bool> {
    let mut tx = db.begin().await?;
    let due: Option<Uuid> = crate::timing::db(
        sqlx::query_scalar(
            "SELECT id FROM content_item
              WHERE id = $1 AND status = 'scheduled' AND publish_at <= now() AND trashed_at IS NULL
              FOR UPDATE SKIP LOCKED",
        )
        .bind(id)
        .fetch_optional(&mut *tx),
    )
    .await?;
    if due.is_none() {
        return Ok(false);
    }
    let purge = publish_due(&mut tx, id).await?;
    tx.commit().await?;
    purge.send();
    Ok(true)
}

#[cfg(feature = "manage")]
/// After a failed publish: the item comes off its schedule, so it is reported once and not
/// tried again. When the failure is the server's own, only once it is [`KEEP_TRYING`] minutes
/// late: the next run may do better.
async fn not_published(db: &PgPool, id: Uuid, p: &Problem) -> Result<()> {
    let mut tx = db.begin().await?;
    let item = lock(&mut tx, id).await?;
    let now = Utc::now();
    let Some(due) = item.publish_at.filter(|at| *at <= now) else {
        return Ok(());
    };
    if item.status() != Status::Scheduled || item.trashed_at.is_some() {
        return Ok(());
    }
    if p.status.is_server_error() && now - due < chrono::Duration::minutes(KEEP_TRYING) {
        return Ok(());
    }
    missed_schedule(&mut tx, &item, Why::Problem(p)).await?;
    tx.commit().await?;
    Ok(())
}

#[cfg(feature = "manage")]
/// A problem in a sentence or two, for the person who has to do something about it.
fn reason(p: &Problem) -> String {
    let words = if p.status.is_server_error() {
        SERVER.to_owned()
    } else if p.errors.is_empty() {
        p.title.clone()
    } else {
        let all: Vec<&str> = p
            .errors
            .iter()
            .take(3)
            .map(|e| e.message.as_str())
            .collect();
        all.join(" ")
    };
    if words.ends_with(['.', '!', '?']) {
        words
    } else {
        format!("{words}.")
    }
}

#[cfg(feature = "manage")]
const SERVER: &str = "Something went wrong on the server";

#[cfg(feature = "manage")]
/// The labels of the fields a publish found empty ("Contact"), when that is all it found;
/// empty when something else was wrong.
fn empty_fields(p: &Problem) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for e in &p.errors {
        // As `validate` words a required field with nothing in it.
        let Some(label) = e
            .message
            .strip_suffix(" is required.")
            .filter(|_| e.code == "required")
        else {
            return Vec::new();
        };
        if !out.iter().any(|l| l == label) {
            out.push(label.to_owned());
        }
    }
    out
}

#[cfg(feature = "manage")]
/// Why a scheduled publish did not happen ([`missed_schedule`]).
pub(crate) enum Why<'a> {
    /// What publishing it answered.
    Problem(&'a Problem),
    /// It was somewhere it could not be published from: "it was in the trash". It is back, so
    /// there is nothing to put right.
    Away(&'static str),
}

#[cfg(feature = "manage")]
/// A scheduled publish that did not happen, as its audit entry keeps it, in words for the
/// notification and for the item itself.
#[derive(Debug, Default)]
pub struct Missed {
    /// When it was to go live.
    due: Option<DateTime<Utc>>,
    /// The fields that were empty, when that is what stopped it.
    empty: Vec<String>,
    /// What stopped it otherwise, without a capital or a full stop.
    why: String,
    /// There is something to put right before it is scheduled again.
    fix: bool,
    /// An earlier version is still up.
    live: bool,
}

#[cfg(feature = "manage")]
impl Missed {
    fn new(item: &ItemRow, why: &Why<'_>) -> Self {
        let (empty, words, fix) = match why {
            Why::Problem(p) => {
                let empty = empty_fields(p);
                let words = reason(p);
                (empty, lower_first(words.trim_end_matches('.')), true)
            }
            Why::Away(words) => (Vec::new(), (*words).to_owned(), false),
        };
        Missed {
            due: item.publish_at,
            empty,
            why: words,
            fix,
            live: item.published_revision_id.is_some(),
        }
    }

    /// From the audit entry (`content.schedule_failed`, its `after`).
    pub fn read(after: &Value) -> Self {
        let text = |k: &str| after[k].as_str().unwrap_or_default().to_owned();
        Missed {
            due: after["publish_at"].as_str().and_then(|s| s.parse().ok()),
            empty: after["empty"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            why: text("why"),
            fix: after["fix"].as_bool().unwrap_or(true),
            live: after["live"].as_bool().unwrap_or(false),
        }
    }

    /// The audit entry's `after`.
    fn entry(&self, message: &str) -> Value {
        json!({"status": "draft", "publish_at": self.due, "message": message, "empty": self.empty,
               "why": self.why, "fix": self.fix, "live": self.live})
    }

    /// "Budget hearing didn't go live on Jan 12: its Contact field is empty."
    pub fn sentence(&self, title: &str, now: DateTime<Utc>) -> String {
        let title = if title.trim().is_empty() {
            "Untitled"
        } else {
            title.trim()
        };
        let when = self.due.map_or("on schedule".to_owned(), |at| {
            format!("on {}", crate::fmt::day(at, now))
        });
        let why = match self.empty.len() {
            0 => self.why.clone(),
            1 => format!("its {} field is empty", self.empty[0]),
            _ => format!("its {} fields are empty", listed(&self.empty)),
        };
        if why.is_empty() {
            format!("{title} didn't go live {when}.")
        } else {
            format!("{title} didn't go live {when}: {why}.")
        }
    }

    /// Where it is now, for the notification.
    pub fn now_in(&self) -> &'static str {
        if self.live {
            "The live version is still up, and this one is back in drafts."
        } else {
            "It's back in drafts."
        }
    }

    /// What to do about it, for the item itself.
    pub fn next(&self) -> String {
        match (self.empty.len(), self.fix) {
            (1..=3, _) => format!("Fill in {} and schedule it again.", listed(&self.empty)),
            (4.., _) => "Fill them in and schedule it again.".into(),
            (0, true) => "Schedule it again when that's fixed.".into(),
            (0, false) => "Schedule it again.".into(),
        }
    }
}

#[cfg(feature = "manage")]
/// "Contact", "Contact and Summary", "A, B and C", "A, B, C and 2 more".
fn listed(labels: &[String]) -> String {
    match labels {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] if labels.len() <= 3 => format!("{} and {last}", first.join(", ")),
        _ => format!("{} and {} more", labels[..3].join(", "), labels.len() - 3),
    }
}

#[cfg(feature = "manage")]
fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_lowercase().chain(c).collect())
        .unwrap_or_default()
}

#[cfg(feature = "manage")]
/// Takes an item off a schedule that passed without it going live: its revision is a draft
/// again, and what visitors see does not change. The audit entry keeps why ([`Missed`]); from
/// there `notifications::sweep` tells the person who scheduled it, and the editor says it on
/// the item ([`missed_note`]).
pub(crate) async fn missed_schedule(
    conn: &mut PgConnection,
    item: &ItemRow,
    why: Why<'_>,
) -> Result<()> {
    crate::timing::db(
        sqlx::query(
            "UPDATE content_item SET status = 'draft', scheduled_revision_id = NULL,
                    publish_at = NULL, scheduled_by = NULL, updated_at = now()
              WHERE id = $1",
        )
        .bind(item.id)
        .execute(&mut *conn),
    )
    .await?;
    audit::record(
        conn,
        item.scheduled_by.unwrap_or(item.updated_by),
        SCHEDULE_FAILED,
        "content_item",
        item.id,
        Some(item.summary()),
        Some(Missed::new(item, &why).entry(&match why {
            Why::Problem(p) => reason(p),
            Why::Away(words) => {
                let mut c = words.chars();
                c.next()
                    .map(|f| f.to_uppercase().chain(c).chain(['.']).collect())
                    .unwrap_or_default()
            }
        })),
    )
    .await
}

#[cfg(feature = "manage")]
/// "Budget hearing didn't go live on Jan 12: its Contact field is empty. Fill in Contact and
/// schedule it again.", for an item that last came off its schedule that way and has not been
/// published, scheduled or archived since; empty otherwise.
pub async fn missed_note(conn: &mut PgConnection, id: Uuid, title: &str) -> Result<String> {
    let last: Option<(String, Option<Value>)> = crate::timing::db(
        sqlx::query_as(
            "SELECT action, after FROM audit_event
              WHERE target_type = 'content_item' AND target_id = $1
                AND action IN ('content.schedule_failed', 'content.schedule', 'content.publish',
                               'content.archive')
              ORDER BY at DESC LIMIT 1",
        )
        .bind(id.to_string())
        .fetch_optional(conn),
    )
    .await?;
    Ok(match last {
        Some((action, after)) if action == SCHEDULE_FAILED => {
            let missed = Missed::read(&after.unwrap_or_default());
            format!("{} {}", missed.sentence(title, Utc::now()), missed.next())
        }
        _ => String::new(),
    })
}

#[cfg(feature = "manage")]
async fn empty_trash(db: &PgPool) -> Result<usize> {
    let old: Vec<(Uuid, Uuid, Uuid, String)> = crate::timing::db(
        sqlx::query_as(
            "SELECT id, coalesce(trashed_by, updated_by) AS by, site_id, title FROM content_item
          WHERE trashed_at < now() - make_interval(days => $1::int) AND held_by_extension IS NULL
          LIMIT 500",
        )
        .bind(TRASH_DAYS as i32)
        .fetch_all(db),
    )
    .await?;
    let mut deleted = 0;
    for (id, by, site, title) in old {
        let gone = async {
            match delete_for_good(db, &Actor::system(by), id).await {
                Ok(purge) => {
                    purge.send();
                    true
                }
                Err(p) => {
                    tracing::warn!(error = %p, %id, "content: could not empty the trash");
                    crate::checks::activity::log_daily(
                        db,
                        crate::checks::activity::Level::Failed,
                        "Retention",
                        &format!(
                            "\u{201c}{}\u{201d} could not be deleted from the trash. {}",
                            if title.trim().is_empty() {
                                "Untitled"
                            } else {
                                &title
                            },
                            reason(&p)
                        ),
                    )
                    .await;
                    false
                }
            }
        };
        deleted += usize::from(crate::sites::scope(site, gone).await);
    }
    Ok(deleted)
}

#[cfg(feature = "manage")]
/// Publishes one scheduled item, locked in `tx`.
async fn publish_due(tx: &mut PgConnection, id: Uuid) -> Result<Purge> {
    {
        let item = lock(tx, id).await?;
        let actor = item.scheduled_by.unwrap_or(item.updated_by);
        // The schedule was the move; it is kept even if the workflow changed since.
        let pos = workflows::position(tx, &item.type_name, item.status(), item.state_id).await?;
        let m = pos
            .pick(Some(Action::Publish), None)
            .unwrap_or_else(|_| Move {
                id: None,
                name: Action::Publish.label().into(),
                to: None,
                to_name: Status::Published.label().into(),
                status: Status::Published,
                action: Some(Action::Publish),
                roles: None,
                agents: true,
            });
        apply_transition(
            tx,
            actor,
            &item,
            &m,
            TransitionInput {
                message: "Published on schedule".into(),
                ..TransitionInput::action(Action::Publish)
            },
        )
        .await
    }
}

#[cfg(feature = "manage")]
/// Starts the background job that runs [`run_due`] every 30 seconds.
pub fn spawn_scheduler(db: PgPool) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(30));
        loop {
            tick.tick().await;
            if let Err(e) = run_due(&db).await {
                tracing::warn!(error = %e, "content: scheduled publishing failed");
            }
        }
    });
}

#[cfg(feature = "manage")]
/// Changes an item's address. If visitors could reach the old address, it becomes a
/// permanent redirect to the new one, and older redirects to it are pointed straight at the
/// new address so there are no chains.
///
/// Needs `content.edit`, and `content.publish` as well when the page is live or scheduled
/// ([`ItemRow::publisher_only`]): the page moves for visitors at once. Sending the address it
/// already has changes nothing and needs only `content.edit`. The redirects are part of the
/// change: whoever may make it needs no `structure.change` for them.
pub async fn set_path(
    db: &PgPool,
    actor: &Actor,
    id: Uuid,
    new_path: &str,
) -> Result<(ItemView, Purge)> {
    actor.require(crate::permissions::CONTENT_EDIT)?;

    let new_path = path::normalise(new_path).map_err(|m| path_error(&m))?;
    let mut tx = db.begin().await?;
    let item = lock(&mut tx, id).await?;
    if item.path == new_path {
        let v = view(&mut tx, id).await?;
        return Ok((v, Purge::default()));
    }
    item.publisher_only(actor, "changing its address")?;
    let actor = actor.id;
    if path_taken(&mut tx, item.site_id, &new_path, Some(id)).await? {
        return Err(Problem::conflict(
            "path_taken",
            format!("{new_path} is already used by another page or redirect."),
        ));
    }
    // Moving back to an address this item used before: its old redirect goes.
    crate::timing::db(
        sqlx::query("DELETE FROM redirect WHERE site_id = $1 AND from_path = $2 AND item_id = $3")
            .bind(item.site_id)
            .bind(&new_path)
            .bind(id)
            .execute(&mut *tx),
    )
    .await?;
    crate::timing::db(
        sqlx::query(
            "UPDATE content_item SET path = $2, updated_by = $3, updated_at = now() WHERE id = $1",
        )
        .bind(id)
        .bind(&new_path)
        .bind(actor)
        .execute(&mut *tx),
    )
    .await?;
    let was_public = item.published_revision_id.is_some() && item.trashed_at.is_none();
    if was_public {
        crate::timing::db(
            sqlx::query("UPDATE redirect SET to_path = $3 WHERE site_id = $1 AND to_path = $2")
                .bind(item.site_id)
                .bind(&item.path)
                .bind(&new_path)
                .execute(&mut *tx),
        )
        .await?;
        crate::timing::db(sqlx::query("INSERT INTO redirect (id, site_id, from_path, to_path, status_code, item_id, created_by)
             VALUES ($1, $2, $3, $4, 301, $5, $6)").bind(Uuid::now_v7()).bind(item.site_id).bind(&item.path).bind(&new_path).bind(id).bind(actor).execute(&mut *tx)).await?;
    }
    audit::record(
        &mut tx,
        actor,
        "content.change_path",
        "content_item",
        id,
        Some(json!({"path": item.path})),
        Some(json!({"path": new_path, "redirect_created": was_public})),
    )
    .await?;
    let mut purge = Purge::default();
    if was_public {
        purge = render::item_changed(&mut tx, item.site_id, id, &item.type_name).await?;
        purge.0.push(render::PurgeTarget {
            site_id: item.site_id,
            path: item.path.clone(),
        });
    }
    let v = view(&mut tx, id).await?;
    tx.commit().await?;
    Ok((v, purge))
}

#[cfg(feature = "manage")]
/// Puts an item in the trash, off the site.
///
/// Needs `content.edit`, and `content.publish` as well when the item is live or scheduled
/// ([`ItemRow::publisher_only`]): it leaves the site at once.
pub async fn trash(db: &PgPool, actor: &Actor, id: Uuid) -> Result<(ItemView, Purge)> {
    actor.require(crate::permissions::CONTENT_EDIT)?;

    let mut tx = db.begin().await?;
    let item = lock(&mut tx, id).await?;
    if item.trashed_at.is_some() {
        return Err(Problem::conflict(
            "trashed",
            "This item is already in the trash.",
        ));
    }
    item.publisher_only(actor, "moving it to the trash")?;
    let actor = actor.id;
    crate::timing::db(
        sqlx::query("UPDATE content_item SET trashed_at = now(), trashed_by = $2 WHERE id = $1")
            .bind(id)
            .bind(actor)
            .execute(&mut *tx),
    )
    .await?;
    audit::record(
        &mut tx,
        actor,
        "content.trash",
        "content_item",
        id,
        Some(item.summary()),
        Some(json!({"trashed": true})),
    )
    .await?;
    let purge = render::item_changed(&mut tx, item.site_id, id, &item.type_name).await?;
    let v = view(&mut tx, id).await?;
    tx.commit().await?;
    Ok((v, purge))
}

#[cfg(feature = "manage")]
/// Takes an item out of the trash, as it was.
///
/// Needs `content.edit`, and `content.publish` as well when the item was live or scheduled:
/// it is back on the site (or its schedule) at once. One whose time to go live passed in the
/// trash does not go live now: it comes back as a draft, off its schedule
/// ([`missed_schedule`]).
pub async fn untrash(db: &PgPool, actor: &Actor, id: Uuid) -> Result<(ItemView, Purge)> {
    actor.require(crate::permissions::CONTENT_EDIT)?;

    let mut tx = db.begin().await?;
    let item = lock(&mut tx, id).await?;
    if item.trashed_at.is_none() {
        return Err(Problem::conflict(
            "not_trashed",
            "This item is not in the trash.",
        ));
    }
    item.publisher_only(actor, "restoring it")?;
    let actor = actor.id;
    if item.status() == Status::Scheduled && item.publish_at.is_some_and(|at| at <= Utc::now()) {
        missed_schedule(&mut tx, &item, Why::Away("it was in the trash")).await?;
    }
    crate::timing::db(sqlx::query("UPDATE content_item SET trashed_at = NULL, trashed_by = NULL, updated_by = $2, updated_at = now()
          WHERE id = $1").bind(id).bind(actor).execute(&mut *tx)).await?;
    audit::record(
        &mut tx,
        actor,
        "content.untrash",
        "content_item",
        id,
        Some(item.summary()),
        Some(json!({"trashed": false})),
    )
    .await?;
    let purge = render::item_changed(&mut tx, item.site_id, id, &item.type_name).await?;
    let v = view(&mut tx, id).await?;
    tx.commit().await?;
    Ok((v, purge))
}

/// Deletes a trashed item and all its revisions. The audit trail keeps its record.
pub async fn delete_for_good(db: &PgPool, actor: &Actor, id: Uuid) -> Result<Purge> {
    actor.require(crate::permissions::CONTENT_DELETE)?;
    let actor = actor.id;

    let mut tx = db.begin().await?;
    let item = lock(&mut tx, id).await?;
    if item.trashed_at.is_none() {
        return Err(Problem::conflict(
            "not_trashed",
            "Move the item to the trash before deleting it for good.",
        ));
    }
    let purge = render::invalidate(
        &mut tx,
        Some(item.site_id),
        &[format!("item:{id}"), format!("listing:{}", item.type_name)],
    )
    .await?;
    crate::timing::db(
        sqlx::query("DELETE FROM content_item WHERE id = $1")
            .bind(id)
            .execute(&mut *tx),
    )
    .await?;
    audit::record(
        &mut tx,
        actor,
        "content.delete",
        "content_item",
        id,
        Some(
            json!({"title": item.title, "type": item.type_name, "path": item.path,
                    "revisions": item.revision_count}),
        ),
        None,
    )
    .await?;
    tx.commit().await?;
    Ok(purge)
}

// ---------------------------------------------------------------------------------------------
// Lists

#[derive(Debug, Default, Deserialize)]
pub struct ListQuery {
    pub status: Option<String>,
    #[serde(rename = "type")]
    pub type_name: Option<String>,
    pub author: Option<Uuid>,
    /// Only items last changed by this principal (C01 "Imported": the Drupal importer).
    #[serde(default)]
    pub updated_by: Option<Uuid>,
    /// Only pages visitors can see, whatever is over them: what "Published" means in the admin's
    /// list. (`status` is the item's own state, here and in the API.)
    #[serde(skip)]
    pub on_site: bool,
    /// Only items changed at or after this time (C01 "Updated").
    pub updated_since: Option<DateTime<Utc>>,
    pub cursor: Option<String>,
    /// The page before: items newer than this cursor (from [`Page::first_cursor`]). Ignored
    /// when `cursor` is set.
    pub before: Option<String>,
    pub limit: Option<i64>,
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct ListRow {
    pub id: Uuid,
    #[serde(rename = "type")]
    #[sqlx(rename = "type")]
    pub type_name: String,
    pub title: String,
    pub status: String,
    pub path: String,
    pub created_by: Uuid,
    pub updated_by: Uuid,
    pub updated_at: DateTime<Utc>,
    pub published_revision_id: Option<Uuid>,
    /// When a scheduled revision goes live, for the list's status words.
    #[serde(skip)]
    pub publish_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
pub struct Page<T> {
    pub items: Vec<T>,
    /// Pass as `cursor` for the next page; absent on the last page.
    pub next_cursor: Option<String>,
    /// The first item's cursor: pass as `before` for the page before this one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_cursor: Option<String>,
}

fn encode_cursor(at: DateTime<Utc>, id: Uuid) -> String {
    format!("{}_{}", at.timestamp_micros(), id.simple())
}

fn decode_cursor(c: &str) -> Result<(DateTime<Utc>, Uuid)> {
    let bad = || Problem::bad_request("That cursor is not valid.");
    let (ts, id) = c.split_once('_').ok_or_else(bad)?;
    let at = ts
        .parse::<i64>()
        .ok()
        .and_then(DateTime::from_timestamp_micros)
        .ok_or_else(bad)?;
    Ok((at, Uuid::parse_str(id).map_err(|_| bad())?))
}

/// The content list (C01): newest change first, filtered by status, type and author, with
/// keyset pagination. Each filter combination is served by one of the partial indexes on
/// `content_item`.
pub async fn list(db: &PgPool, actor: &Actor, q: &ListQuery) -> Result<Page<ListRow>> {
    actor.require(crate::permissions::CONTENT_VIEW)?;

    let mut conn = db.acquire().await?;
    let site_id = current_site(&mut conn).await?;
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    if let Some(s) = &q.status
        && Status::parse(s).is_none()
    {
        return Err(Problem::bad_request(format!("{s} is not a status.")));
    }
    // Dynamic filters, so a QueryBuilder rather than a compile-checked query. Every value is
    // a bound parameter.
    let mut b = sqlx::QueryBuilder::new(
        "SELECT id, type, title, status, path, created_by, updated_by, updated_at, published_revision_id,
                publish_at
           FROM content_item WHERE trashed_at IS NULL AND site_id = ",
    );
    b.push_bind(site_id);
    if let Some(s) = &q.status {
        b.push(" AND status = ").push_bind(s);
    }
    if q.on_site {
        b.push(" AND published_revision_id IS NOT NULL");
    }
    if let Some(t) = &q.type_name {
        b.push(" AND type = ").push_bind(t);
    }
    if let Some(a) = q.author {
        b.push(" AND created_by = ").push_bind(a);
    }
    if let Some(a) = q.updated_by {
        b.push(" AND updated_by = ").push_bind(a);
    }
    if let Some(t) = q.updated_since {
        b.push(" AND updated_at >= ").push_bind(t);
    }
    let backwards = q.cursor.is_none() && q.before.is_some();
    if let Some(c) = &q.cursor {
        let (at, id) = decode_cursor(c)?;
        b.push(" AND (updated_at, id) < (")
            .push_bind(at)
            .push(", ")
            .push_bind(id)
            .push(")");
    } else if let Some(c) = &q.before {
        let (at, id) = decode_cursor(c)?;
        b.push(" AND (updated_at, id) > (")
            .push_bind(at)
            .push(", ")
            .push_bind(id)
            .push(")");
    }
    if backwards {
        b.push(" ORDER BY updated_at ASC, id ASC LIMIT ");
    } else {
        b.push(" ORDER BY updated_at DESC, id DESC LIMIT ");
    }
    b.push_bind(limit + 1);
    let mut rows: Vec<ListRow> =
        crate::timing::db(b.build_query_as().fetch_all(&mut *conn)).await?;
    let more = rows.len() as i64 > limit;
    rows.truncate(limit as usize);
    let next_cursor = if backwards {
        // The page before `before` always has `before` itself after it.
        rows.reverse();
        rows.last().map(|r| encode_cursor(r.updated_at, r.id))
    } else if more {
        rows.last().map(|r| encode_cursor(r.updated_at, r.id))
    } else {
        None
    };
    Ok(Page {
        first_cursor: rows.first().map(|r| encode_cursor(r.updated_at, r.id)),
        items: rows,
        next_cursor,
    })
}

/// Counts per status for the list filters, from the maintained counters.
pub async fn counts(db: &PgPool, actor: &Actor) -> Result<Value> {
    actor.require(crate::permissions::CONTENT_VIEW)?;

    let mut conn = db.acquire().await?;
    let site_id = current_site(&mut conn).await?;
    let rows: Vec<(String, i64)> = crate::timing::db(
        sqlx::query_as("SELECT bucket, n FROM content_status_count WHERE site_id = $1")
            .bind(site_id)
            .fetch_all(&mut *conn),
    )
    .await?;
    let mut out = json!({"all": 0, "draft": 0, "in_review": 0, "scheduled": 0, "published": 0,
                         "archived": 0, "trash": 0});
    for (bucket, n) in rows {
        out[bucket] = json!(n);
    }
    Ok(out)
}

/// [`counts`] for the admin's list, where Published counts every page visitors can see, also one
/// with something newer over it. That page is under its own state too, so the counts can add up
/// to more than All. One read: the maintained counters, and the live pages from their index.
pub async fn counts_shown(db: &PgPool, actor: &Actor) -> Result<Value> {
    actor.require(crate::permissions::CONTENT_VIEW)?;

    let mut conn = db.acquire().await?;
    let site_id = current_site(&mut conn).await?;
    let rows: Vec<(String, i64)> = crate::timing::db(
        sqlx::query_as(
            "SELECT bucket, n FROM content_status_count WHERE site_id = $1 AND bucket <> 'published'
             UNION ALL
             SELECT 'published', count(*) FROM content_item
              WHERE site_id = $1 AND published_revision_id IS NOT NULL AND trashed_at IS NULL",
        )
        .bind(site_id)
        .fetch_all(&mut *conn),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|(bucket, n)| (bucket, json!(n)))
        .collect::<Map<String, Value>>()
        .into())
}

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct TrashRow {
    pub id: Uuid,
    #[serde(rename = "type")]
    pub type_name: String,
    pub title: String,
    pub trashed_by: Option<Uuid>,
    pub trashed_at: DateTime<Utc>,
    /// When it will be deleted for good.
    pub purge_at: DateTime<Utc>,
    /// `live` or `scheduled` when it was ([`ItemRow::live`]): restoring it puts it back, so
    /// that needs `content.publish`. `null` when it was neither.
    pub live: Option<String>,
}

pub async fn trash_list(db: &PgPool, actor: &Actor) -> Result<Vec<TrashRow>> {
    actor.require(crate::permissions::CONTENT_VIEW)?;

    let mut conn = db.acquire().await?;
    let site_id = current_site(&mut conn).await?;
    Ok(crate::timing::db(
        sqlx::query_as::<_, TrashRow>(
            r#"SELECT id, type AS type_name, title, trashed_by, trashed_at AS trashed_at,
                  trashed_at + make_interval(days => $2::int) AS purge_at,
                  CASE WHEN published_revision_id IS NOT NULL THEN 'live'
                       WHEN scheduled_revision_id IS NOT NULL THEN 'scheduled' END AS live
             FROM content_item WHERE site_id = $1 AND trashed_at IS NOT NULL
                  AND held_by_extension IS NULL
            ORDER BY trashed_at DESC, id DESC LIMIT 500"#,
        )
        .bind(site_id)
        .bind(TRASH_DAYS as i32)
        .fetch_all(&mut *conn),
    )
    .await?)
}

#[cfg(all(test, feature = "manage"))]
mod missed_tests {
    use super::super::error::FieldError;
    use super::*;

    fn missed(empty: &[&str], why: &str, fix: bool, live: bool) -> Missed {
        let m = Missed {
            due: DateTime::from_timestamp(1_799_755_200, 0), // Jan 12, 2027
            empty: empty.iter().map(|s| (*s).to_owned()).collect(),
            why: why.into(),
            fix,
            live,
        };
        // Through the audit entry and back.
        Missed::read(&m.entry("kept as it was"))
    }

    #[test]
    fn it_says_what_happened_and_what_to_do() {
        let now = DateTime::from_timestamp(1_799_841_600, 0).unwrap();
        let of = |m: &Missed| (m.sentence("Budget hearing 2027", now), m.now_in(), m.next());
        assert_eq!(
            of(&missed(&["Contact"], "x", true, false)),
            (
                "Budget hearing 2027 didn't go live on Jan 12: its Contact field is empty.".into(),
                "It's back in drafts.",
                "Fill in Contact and schedule it again.".into()
            )
        );
        assert_eq!(
            of(&missed(&["Contact", "Summary"], "x", true, true)),
            (
                "Budget hearing 2027 didn't go live on Jan 12: its Contact and Summary fields are empty.".into(),
                "The live version is still up, and this one is back in drafts.",
                "Fill in Contact and Summary and schedule it again.".into()
            )
        );
        let four = missed(&["A", "B", "C", "D"], "x", true, false);
        assert!(
            four.sentence("T", now)
                .ends_with("its A, B, C and 1 more fields are empty.")
        );
        assert_eq!(four.next(), "Fill them in and schedule it again.");
        let server = missed(&[], "something went wrong on the server", true, false);
        assert_eq!(
            server.sentence("", now),
            "Untitled didn't go live on Jan 12: something went wrong on the server."
        );
        assert_eq!(server.next(), "Schedule it again when that's fixed.");
        assert_eq!(
            missed(&[], "it was in the trash", false, false).next(),
            "Schedule it again."
        );
    }

    #[test]
    fn only_empty_fields_are_named() {
        let required =
            |l: &str| FieldError::new("values.x", "required", format!("{l} is required."));
        let of = |e: Vec<FieldError>| empty_fields(&Problem::validation(e));
        assert_eq!(
            of(vec![
                required("Contact"),
                required("Summary"),
                required("Contact")
            ]),
            ["Contact", "Summary"]
        );
        let other = FieldError::new("values.y", "too_long", "Keep it to 10 characters.");
        assert!(of(vec![required("Contact"), other]).is_empty());
        assert!(empty_fields(&Problem::not_found("Content type")).is_empty());
    }
}
