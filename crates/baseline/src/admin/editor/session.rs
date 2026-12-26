//! Editing sessions: autosave into a working copy, one revision when the session ends.
//!
//! - **Autosave** ([`save`]) validates the whole page as a draft (formatted text sanitised
//!   first) and stores it in `editor_working_copy`, keyed by the session the editor page made.
//!   No revision is written, so the history isn't one revision per pause in typing.
//! - **Commit** ([`commit`]) turns the working copy into one revision through
//!   `content::items::save_draft`, the same service as `PUT /api/v1/content/{id}/draft`, with
//!   the session's base revision, so the API's stale-save check applies. When someone else
//!   saved in the meantime, the two are merged section by section ([`merge`]); if both changed
//!   the same section or field, the commit is refused (409) and names who changed what.
//! - Sessions commit on Send for review, on accepting a suggestion, when the page is left
//!   (`navigator.sendBeacon`), and after 10 minutes without an edit ([`spawn_sweeper`]).

use crate::content::items::{self, ItemView, SaveInput as DraftInput};
use crate::content::schema::{ContentType, FieldDef, FieldKind, SectionType};
use crate::content::table;
use crate::content::validate::{self, Section, SectionInput};
use crate::content::{Actor, Problem, types};
use crate::permissions as perm;
use crate::timing;
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::{Map, Value};
use sqlx::{PgConnection, PgPool};
use std::collections::HashMap;
use uuid::Uuid;

/// A session with no edit for this long is committed by the sweeper.
pub const IDLE_MINUTES: i32 = 10;

/// The route manifest's sample session (the load test autosaves into it). Never committed.
pub const LOADTEST_SESSION: Uuid = Uuid::from_u128(0x0190d5a8_0000_7000_8000_00000000e417);

#[derive(Debug, Deserialize)]
pub struct SaveBody {
    pub session: Uuid,
    pub base_revision_id: Uuid,
    /// The working copy version the client last saw (absent on its first save, or from a
    /// script that does not care).
    #[serde(default)]
    pub version: Option<i32>,
    #[serde(default)]
    pub values: Map<String, Value>,
    #[serde(default)]
    pub sections: Vec<SectionInput>,
    /// Sections the client wants drawn again (changed in the rail, added or duplicated).
    #[serde(default)]
    pub render: Vec<Uuid>,
}

/// The item as the editor needs it, in one query.
#[derive(Debug, sqlx::FromRow)]
pub struct ItemState {
    pub id: Uuid,
    pub site_id: Uuid,
    #[sqlx(rename = "type")]
    pub type_name: String,
    pub status: String,
    pub latest_revision_id: Uuid,
    pub revision_count: i32,
    pub trashed: bool,
}

/// A content type without `types::content_type`'s item count (which counts every item of
/// the type: too slow for an autosave).
pub async fn content_type(conn: &mut PgConnection, name: &str) -> Result<ContentType, Problem> {
    #[allow(clippy::type_complexity)]
    let row: Option<(String, String, String, String, Value, Value, Option<String>, Vec<String>)> =
        timing::db(
            sqlx::query_as(&format!(
                "SELECT machine_name, label, description, icon, fields, default_sections, url_pattern,
                        ARRAY(SELECT s.machine_name FROM section_type s
                               WHERE s.allowed_everywhere
                                  OR s.machine_name IN (SELECT section_type FROM content_type_section_type
                                                         WHERE site_id = c.site_id AND content_type = c.machine_name)
                               ORDER BY s.machine_name) || {}
                   FROM content_type c
                  WHERE machine_name = $1 AND site_id IS NOT DISTINCT FROM COALESCE($2::uuid, site_only())",
                crate::extensions::ALLOWED_SQL
            ))
            .bind(name)
            .bind(crate::sites::current())
            .fetch_optional(&mut *conn),
        )
        .await?;
    let (machine_name, label, description, icon, fields, defaults, url_pattern, allowed) =
        row.ok_or_else(|| Problem::not_found("Content type"))?;
    Ok(ContentType {
        machine_name,
        label,
        description,
        icon,
        fields: serde_json::from_value(fields)?,
        default_sections: serde_json::from_value(defaults)?,
        allowed_section_types: allowed,
        url_pattern,
    })
}

pub async fn item_state(conn: &mut PgConnection, id: Uuid) -> Result<ItemState, Problem> {
    timing::db(
        sqlx::query_as::<_, ItemState>(
            "SELECT id, site_id, type, status, latest_revision_id, revision_count,
                    trashed_at IS NOT NULL AS trashed
               FROM content_item WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())",
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(&mut *conn),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Content item"))
}

#[derive(Debug, Clone, sqlx::FromRow, Deserialize)]
pub struct WorkingCopy {
    pub session_id: Uuid,
    pub item_id: Uuid,
    pub author_id: Uuid,
    pub base_revision_id: Uuid,
    pub title: String,
    pub field_values: Value,
    pub sections: Value,
    pub version: i32,
    pub updated_at: DateTime<Utc>,
}

const WC_COLUMNS: &str = "session_id, item_id, author_id, base_revision_id, title, field_values,
                          sections, version, updated_at";

/// The newest working copy `author` left on `item`, to carry on with.
pub async fn resume(
    conn: &mut PgConnection,
    item: Uuid,
    author: Uuid,
) -> Result<Option<WorkingCopy>, Problem> {
    Ok(timing::db(
        sqlx::query_as::<_, WorkingCopy>(&format!(
            "SELECT {WC_COLUMNS} FROM editor_working_copy
              WHERE item_id = $1 AND author_id = $2 AND session_id <> $3
              ORDER BY updated_at DESC LIMIT 1"
        ))
        .bind(item)
        .bind(author)
        .bind(LOADTEST_SESSION)
        .fetch_optional(&mut *conn),
    )
    .await?)
}

/// Formatted text from the browser goes through the sanitiser; plain text is trimmed of
/// markup. Done before validation, so what is stored always checks.
pub fn clean(
    ct: &ContentType,
    sts: &HashMap<String, SectionType>,
    values: &mut Map<String, Value>,
    sections: &mut [SectionInput],
) {
    clean_values(&ct.fields, values);
    for s in sections.iter_mut() {
        if let Some(st) = sts.get(&s.section_type) {
            // A table's rows are left as they are: its cells are text and drawn as text, and
            // tidying a line would join the cells its tabs keep apart.
            let rows = if table::is_table(&s.section_type, &st.fields) {
                s.values.remove(table::ROWS)
            } else {
                None
            };
            clean_values(&st.fields, &mut s.values);
            if let Some(rows) = rows {
                s.values.insert(table::ROWS.to_owned(), rows);
            }
        }
    }
}

fn clean_values(fields: &[FieldDef], values: &mut Map<String, Value>) {
    for f in fields {
        let Some(v) = values.get_mut(&f.name) else {
            continue;
        };
        let fix = |s: &str| -> Value {
            match f.kind {
                FieldKind::FormattedText { .. } => Value::String(super::sanitize::formatted(s)),
                FieldKind::Text { .. } if s.contains('<') => {
                    Value::String(super::sanitize::plain(s))
                }
                _ => Value::String(s.to_string()),
            }
        };
        match v {
            Value::String(s) => *v = fix(s),
            Value::Array(list) => {
                for x in list.iter_mut() {
                    if let Value::String(s) = x {
                        *x = fix(s);
                    }
                }
                // An emptied step or link is not a value.
                if matches!(f.kind, FieldKind::Text { .. }) {
                    list.retain(|x| x.as_str().is_none_or(|s| !s.trim().is_empty()));
                }
            }
            _ => {}
        }
        if matches!(
            f.kind,
            FieldKind::FormattedText { .. } | FieldKind::Text { .. }
        ) && v.as_str().is_some_and(str::is_empty)
            && !f.required
        {
            values.remove(&f.name);
        }
    }
}

pub struct Saved {
    pub version: i32,
    pub saved_at: DateTime<Utc>,
    pub title: String,
    pub values: Map<String, Value>,
    pub sections: Vec<Section>,
    pub item: ItemState,
    pub ct: ContentType,
    pub sts: HashMap<String, SectionType>,
}

/// Autosave: validate and store the working copy. No revision is written.
pub async fn save(
    db: &PgPool,
    actor: &Actor,
    item_id: Uuid,
    body: SaveBody,
) -> Result<Saved, Problem> {
    actor.require(perm::CONTENT_EDIT)?;
    // No transaction and no row locks: one session is one browser tab, which sends one save
    // at a time. The write is conditional on the version the client saw (optimistic), and a
    // save that changes nothing writes nothing.
    let mut c = db.acquire().await?;
    let item = item_state(&mut c, item_id).await?;
    if item.trashed {
        return Err(Problem::conflict(
            "trashed",
            "This item is in the trash. Restore it before editing.",
        ));
    }
    if item.status == "archived" {
        return Err(Problem::conflict(
            "archived",
            "This item is archived. Unarchive it before editing.",
        ));
    }
    #[allow(clippy::type_complexity)]
    let existing: Option<(Uuid, Uuid, i32, DateTime<Utc>, String, Value, Value)> = timing::db(
        sqlx::query_as(
            "SELECT item_id, author_id, version, updated_at, title, field_values, sections
               FROM editor_working_copy WHERE session_id = $1",
        )
        .bind(body.session)
        .fetch_optional(&mut *c),
    )
    .await?;
    match &existing {
        Some((item, ..)) if *item != item_id => {
            return Err(Problem::bad_request(
                "That editing session is for another page.",
            ));
        }
        Some((_, author, ..)) if *author != actor.id => {
            return Err(Problem::conflict(
                "not_yours",
                "That editing session belongs to someone else. Reload the page to start your own.",
            ));
        }
        Some((_, _, v, ..)) if body.version.is_some_and(|b| b != *v) => return Err(moved()),
        Some(_) => {}
        None => {
            let ok: bool = timing::db(
                sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM content_revision WHERE id = $1 AND item_id = $2)",
                )
                .bind(body.base_revision_id)
                .bind(item_id)
                .fetch_one(&mut *c),
            )
            .await?;
            if !ok {
                return Err(Problem::bad_request(
                    "The base revision is not one of this item's.",
                ));
            }
        }
    }
    let (ct, sts) = types_for(&mut c, &item.type_name).await?;
    let (mut values, mut sections) = (body.values, body.sections);
    clean(&ct, &sts, &mut values, &mut sections);
    let checked = validate::check_revision(&ct, &sts, values, sections, validate::Mode::Draft)?;
    let new_values = Value::Object(checked.values.clone());
    let new_sections = serde_json::to_value(&checked.sections)?;
    if let Some((_, _, v, at, title, fv, secs)) = &existing
        && *title == checked.title
        && *fv == new_values
        && *secs == new_sections
    {
        return Ok(Saved {
            version: *v,
            saved_at: *at,
            title: checked.title,
            values: checked.values,
            sections: checked.sections,
            item,
            ct,
            sts,
        });
    }
    let row: Option<(i32, DateTime<Utc>)> = timing::db(
        sqlx::query_as(
            "INSERT INTO editor_working_copy
                    (session_id, item_id, author_id, base_revision_id, title, field_values, sections)
             VALUES ($1, $2, $3, $4, $5, $6, $7)
             ON CONFLICT (session_id) DO UPDATE SET
                title = excluded.title, field_values = excluded.field_values,
                sections = excluded.sections, version = editor_working_copy.version + 1,
                updated_at = now()
              WHERE editor_working_copy.version = $8 AND editor_working_copy.author_id = $3
             RETURNING version, updated_at",
        )
        .bind(body.session)
        .bind(item_id)
        .bind(actor.id)
        .bind(body.base_revision_id)
        .bind(&checked.title)
        .bind(&new_values)
        .bind(&new_sections)
        .bind(existing.as_ref().map_or(0, |e| e.2))
        .fetch_optional(&mut *c),
    )
    .await?;
    let Some((version, saved_at)) = row else {
        return Err(moved());
    };
    Ok(Saved {
        version,
        saved_at,
        title: checked.title,
        values: checked.values,
        sections: checked.sections,
        item,
        ct,
        sts,
    })
}

fn moved() -> Problem {
    Problem::conflict(
        "session_moved",
        "This page is open in another tab or window, and was saved there. Reload to carry on here.",
    )
}

/// The content type and every section type, in one round trip.
pub async fn types_for(
    conn: &mut PgConnection,
    type_name: &str,
) -> Result<(ContentType, HashMap<String, SectionType>), Problem> {
    let ct = content_type(conn, type_name).await?;
    let sts = types::section_types(conn).await?;
    Ok((ct, sts))
}

/// What a commit did.
pub enum Committed {
    /// There was no working copy (or it matched the latest revision): nothing new.
    Nothing,
    /// A new revision.
    Revision(Box<ItemView>),
}

/// Turns the session's working copy into one revision. `system` commits for the sweeper,
/// as the session's author.
pub async fn commit(
    db: &PgPool,
    actor: &Actor,
    item_id: Uuid,
    session: Uuid,
) -> Result<Committed, Problem> {
    actor.require(perm::CONTENT_EDIT)?;
    let mut tx = db.begin().await?;
    let wc: Option<WorkingCopy> = timing::db(
        sqlx::query_as::<_, WorkingCopy>(&format!(
            "SELECT {WC_COLUMNS} FROM editor_working_copy
              WHERE session_id = $1 AND item_id = $2 FOR UPDATE"
        ))
        .bind(session)
        .bind(item_id)
        .fetch_optional(&mut *tx),
    )
    .await?;
    let Some(wc) = wc else {
        return Ok(Committed::Nothing);
    };
    if wc.author_id != actor.id {
        return Err(Problem::conflict(
            "not_yours",
            "That editing session belongs to someone else.",
        ));
    }
    let item = item_state(&mut tx, item_id).await?;
    let revs: Vec<(Uuid, Value, Value, Uuid)> = timing::db(
        sqlx::query_as(
            "SELECT id, field_values, sections, author_id FROM content_revision WHERE id = ANY($1)",
        )
        .bind(vec![wc.base_revision_id, item.latest_revision_id])
        .fetch_all(&mut *tx),
    )
    .await?;
    let find = |id: Uuid| revs.iter().find(|r| r.0 == id);
    let latest = find(item.latest_revision_id).ok_or_else(|| Problem::not_found("Revision"))?;
    let mine_values: Map<String, Value> = serde_json::from_value(wc.field_values.clone())?;
    let mine_sections: Vec<Section> = serde_json::from_value(wc.sections.clone())?;
    let unchanged = |r: Option<&(Uuid, Value, Value, Uuid)>| {
        r.is_some_and(|r| r.1 == wc.field_values && r.2 == wc.sections)
    };
    if unchanged(Some(latest)) || unchanged(find(wc.base_revision_id)) {
        delete(&mut tx, session).await?;
        tx.commit().await?;
        return Ok(Committed::Nothing);
    }
    let (values, sections) = if item.latest_revision_id == wc.base_revision_id {
        (mine_values, mine_sections)
    } else {
        let base = find(wc.base_revision_id).ok_or_else(|| Problem::not_found("Revision"))?;
        let theirs = (
            serde_json::from_value::<Map<String, Value>>(latest.1.clone())?,
            serde_json::from_value::<Vec<Section>>(latest.2.clone())?,
        );
        let base = (
            serde_json::from_value::<Map<String, Value>>(base.1.clone())?,
            serde_json::from_value::<Vec<Section>>(base.2.clone())?,
        );
        match merge(&base, &theirs, &(mine_values, mine_sections)) {
            Ok(m) => m,
            Err(what) => {
                let ct = content_type(&mut tx, &item.type_name).await.ok();
                let sts = types::section_types(&mut tx).await?;
                let label = conflict_label(&what, ct.as_ref(), &sts, &theirs.1);
                let who = super::name_of(&mut tx, latest.3).await;
                return Err(Problem::conflict(
                    "conflict",
                    format!("{who} changed {label} while you were editing it."),
                )
                .detail(
                    "Your version is kept on this device. Reload to see theirs, then make your change again.",
                ));
            }
        }
    };
    let input = DraftInput {
        values,
        sections: sections
            .into_iter()
            .map(|s| SectionInput {
                id: Some(s.id),
                section_type: s.section_type,
                values: s.values,
            })
            .collect(),
        message: String::new(),
        base_revision_id: Some(item.latest_revision_id),
    };
    // Its own transaction: the working copy stays locked (and kept, if this fails).
    let view = items::save_draft(db, actor, item_id, input).await?;
    delete(&mut tx, session).await?;
    tx.commit().await?;
    Ok(Committed::Revision(Box::new(view)))
}

async fn delete(conn: &mut PgConnection, session: Uuid) -> Result<(), Problem> {
    timing::db(
        sqlx::query("DELETE FROM editor_working_copy WHERE session_id = $1")
            .bind(session)
            .execute(&mut *conn),
    )
    .await?;
    Ok(())
}

/// What two people both changed.
#[derive(Debug, PartialEq)]
pub enum Clash {
    Field(String),
    Section(Uuid),
    Order,
}

fn conflict_label(
    c: &Clash,
    ct: Option<&ContentType>,
    sts: &HashMap<String, SectionType>,
    sections: &[Section],
) -> String {
    match c {
        Clash::Field(name) => ct
            .and_then(|t| t.fields.iter().find(|f| &f.name == name))
            .map_or(name.clone(), |f| f.label.clone()),
        Clash::Section(id) => sections
            .iter()
            .find(|s| s.id == *id)
            .and_then(|s| sts.get(&s.section_type))
            .map_or("a section".into(), |t| t.label.clone()),
        Clash::Order => "the order of the sections".into(),
    }
}

type Doc = (Map<String, Value>, Vec<Section>);

/// Three-way merge of a page, field by field and section by section. Each side's changes
/// since `base` are kept; the same thing changed differently on both sides is a [`Clash`].
pub fn merge(base: &Doc, theirs: &Doc, mine: &Doc) -> Result<Doc, Clash> {
    // Item fields.
    let mut values = Map::new();
    let keys: std::collections::BTreeSet<&String> = base
        .0
        .keys()
        .chain(theirs.0.keys())
        .chain(mine.0.keys())
        .collect();
    for k in keys {
        let (b, t, m) = (base.0.get(k), theirs.0.get(k), mine.0.get(k));
        let v = if m == b {
            t
        } else if t == b || t == m {
            m
        } else {
            return Err(Clash::Field(k.clone()));
        };
        if let Some(v) = v {
            values.insert(k.clone(), v.clone());
        }
    }
    // Sections: presence and values.
    let find = |list: &[Section], id: Uuid| list.iter().find(|s| s.id == id).cloned();
    let mut kept: HashMap<Uuid, Section> = HashMap::new();
    let ids: Vec<Uuid> = base
        .1
        .iter()
        .chain(&theirs.1)
        .chain(&mine.1)
        .map(|s| s.id)
        .collect();
    for id in ids {
        if kept.contains_key(&id) {
            continue;
        }
        let (b, t, m) = (find(&base.1, id), find(&theirs.1, id), find(&mine.1, id));
        let pick = if m == b {
            t
        } else if t == b || t == m {
            m
        } else {
            return Err(Clash::Section(id));
        };
        if let Some(s) = pick {
            kept.insert(id, s);
        }
    }
    // Order: whoever reordered wins; both reordering differently is a clash.
    let order = |list: &[Section]| -> Vec<Uuid> {
        list.iter()
            .map(|s| s.id)
            .filter(|id| base.1.iter().any(|b| b.id == *id))
            .collect()
    };
    let base_order: Vec<Uuid> = base.1.iter().map(|s| s.id).collect();
    let (t_order, m_order) = (order(&theirs.1), order(&mine.1));
    let same = |o: &[Uuid]| {
        let b: Vec<Uuid> = base_order
            .iter()
            .copied()
            .filter(|id| o.contains(id))
            .collect();
        b == o
    };
    let lead: &[Section] = match (same(&t_order), same(&m_order)) {
        (_, true) => &theirs.1,
        (true, false) => &mine.1,
        (false, false) => {
            let t: Vec<Uuid> = t_order
                .iter()
                .copied()
                .filter(|id| m_order.contains(id))
                .collect();
            let m: Vec<Uuid> = m_order
                .iter()
                .copied()
                .filter(|id| t_order.contains(id))
                .collect();
            if t != m {
                return Err(Clash::Order);
            }
            &mine.1
        }
    };
    let other: &[Section] = if std::ptr::eq(lead, &theirs.1[..]) {
        &mine.1
    } else {
        &theirs.1
    };
    let mut out: Vec<Section> = Vec::with_capacity(kept.len());
    for s in lead {
        if let Some(k) = kept.remove(&s.id) {
            out.push(k);
        }
    }
    // Sections only the other side has (it added them): after their predecessor there.
    for (i, s) in other.iter().enumerate() {
        if let Some(k) = kept.remove(&s.id) {
            let after = other[..i]
                .iter()
                .rev()
                .find_map(|p| out.iter().position(|o| o.id == p.id));
            match after {
                Some(p) => out.insert(p + 1, k),
                None => out.insert(0, k),
            }
        }
    }
    Ok((values, out))
}

/// Commits sessions left idle for [`IDLE_MINUTES`], every minute, and forgets stale presence.
pub fn spawn_sweeper(db: PgPool) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(std::time::Duration::from_secs(60));
        loop {
            tick.tick().await;
            if let Err(e) = sweep(&db).await {
                tracing::warn!(error = %e, "editor: committing idle sessions failed");
            }
        }
    });
}

pub async fn sweep(db: &PgPool) -> Result<usize, Problem> {
    let idle: Vec<(Uuid, Uuid, Uuid, Uuid)> = sqlx::query_as(
        "SELECT w.session_id, w.item_id, w.author_id, i.site_id
           FROM editor_working_copy w JOIN content_item i ON i.id = w.item_id
          WHERE w.updated_at < now() - make_interval(mins => $1)
            AND w.updated_at > now() - interval '7 days' AND w.session_id <> $2
          ORDER BY w.updated_at LIMIT 50",
    )
    .bind(IDLE_MINUTES)
    .bind(LOADTEST_SESSION)
    .fetch_all(db)
    .await?;
    let mut n = 0;
    for (session, item, author, site) in idle {
        // Still open in a browser (a heartbeat in the last minute): leave it.
        let live: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM editor_presence
                             WHERE session_id = $1 AND seen_at > now() - interval '1 minute')",
        )
        .bind(session)
        .fetch_one(db)
        .await?;
        if live {
            continue;
        }
        // In the item's site's scope (`crate::sites`).
        match crate::sites::scope(site, commit(db, &Actor::system(author), item, session)).await {
            Ok(_) => n += 1,
            Err(e) => tracing::info!(error = %e, %session, "editor: idle session not committed"),
        }
    }
    sqlx::query("DELETE FROM editor_presence WHERE seen_at < now() - interval '10 minutes'")
        .execute(db)
        .await?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sec(id: u128, body: &str) -> Section {
        Section {
            id: Uuid::from_u128(id),
            section_type: "text".into(),
            values: json!({"body": body}).as_object().unwrap().clone(),
        }
    }

    fn doc(title: &str, s: Vec<Section>) -> Doc {
        (json!({"title": title}).as_object().unwrap().clone(), s)
    }

    #[test]
    fn merges_different_sections() {
        let base = doc("T", vec![sec(1, "a"), sec(2, "b")]);
        let theirs = doc("T", vec![sec(1, "a2"), sec(2, "b")]);
        let mine = doc("T2", vec![sec(1, "a"), sec(2, "b2"), sec(3, "new")]);
        let (v, s) = merge(&base, &theirs, &mine).unwrap();
        assert_eq!(v["title"], "T2");
        assert_eq!(s, vec![sec(1, "a2"), sec(2, "b2"), sec(3, "new")]);
    }

    #[test]
    fn clashes_on_the_same_section() {
        let base = doc("T", vec![sec(1, "a")]);
        let theirs = doc("T", vec![sec(1, "x")]);
        let mine = doc("T", vec![sec(1, "y")]);
        assert_eq!(
            merge(&base, &theirs, &mine),
            Err(Clash::Section(Uuid::from_u128(1)))
        );
        // Both made the same change: fine.
        assert!(merge(&base, &theirs, &theirs).is_ok());
    }

    #[test]
    fn keeps_moves_and_removals() {
        let base = doc("T", vec![sec(1, "a"), sec(2, "b"), sec(3, "c")]);
        let theirs = doc("T", vec![sec(1, "a"), sec(3, "c")]); // removed 2
        let mine = doc(
            "T",
            vec![sec(3, "c"), sec(1, "a"), sec(2, "b"), sec(4, "d")],
        ); // moved 3 up
        let (_, s) = merge(&base, &theirs, &mine).unwrap();
        let ids: Vec<u128> = s.iter().map(|x| x.id.as_u128()).collect();
        assert_eq!(ids, vec![3, 1, 4]);
        // They added one after 1 while I moved things.
        let theirs = doc(
            "T",
            vec![sec(1, "a"), sec(5, "e"), sec(2, "b"), sec(3, "c")],
        );
        let (_, s) = merge(&base, &theirs, &mine).unwrap();
        let ids: Vec<u128> = s.iter().map(|x| x.id.as_u128()).collect();
        assert_eq!(ids, vec![3, 1, 5, 2, 4]);
    }
}
