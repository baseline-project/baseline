//! The review queue (C14): everything waiting on a decision, and what was decided lately.
//!
//! Nothing about a review is kept twice. What is in review is `content_item.status`. Who asked
//! for each review and when, and every decision, is the audit trail (`audit`), which each move
//! writes in its own transaction (`items::transition`). Migration 1040 adds the three indexes
//! that make those reads cheap and the one thing that is stored: the line that says what
//! changed ([`remember`]).
//!
//! - **In the queue:** this site's items, not in the trash, whose status is `in_review` (the
//!   shape: a workflow may have several states of it).
//! - **Asked by, waiting since:** the newest move into review in the audit trail: a
//!   `content.submit`, or a `content.move` into a review state. An item with no such entry (a
//!   site imported or seeded straight into review) shows who last changed it, and when.
//! - **Waiting on you:** you may make at least one move out of the state the item is in
//!   (`workflows::Mover`, the check every move goes through) and you are not the one who
//!   asked. **Waiting on others:** every other item in review. The split only says which list
//!   an item is in: nothing here stops anyone making a move their role allows.
//! - **Recently decided:** moves out of a review state in the last [`DECIDED_DAYS`] days.
//!
//! The list is worked out from every item in review on each load (one read of the index for the
//! items, one for who asked), so its cost grows with how much is waiting, not with the site.

use super::actor::Actor;
use super::diff::{self, FieldDiff, Op, RevisionDiff, SectionChange};
use super::error::{Problem, Result};
use super::items;
use super::types;
use super::validate::Section;
use super::workflow::{Action, Status};
use super::workflows::{self, Move, Mover};
use crate::permissions as perm;
use axum::http::StatusCode;
use chrono::{DateTime, Utc};
use serde_json::{Map, Value};
use sqlx::{PgConnection, PgPool};
use std::collections::HashMap;
use uuid::Uuid;

/// Rows on a page of the queue, as on the content list.
pub const PAGE_SIZE: i64 = 25;
/// How long a decision stays under Recently decided.
pub const DECIDED_DAYS: i32 = 30;

/// Which list of the queue to show.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Show {
    #[default]
    You,
    Others,
    Decided,
}

impl Show {
    /// `?show=`: anything else is the first list.
    pub fn parse(s: &str) -> Show {
        match s {
            "others" => Show::Others,
            "decided" => Show::Decided,
            _ => Show::You,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Show::You => "you",
            Show::Others => "others",
            Show::Decided => "decided",
        }
    }
}

/// A person or an agent, as a row names them.
#[derive(Clone, Debug)]
pub struct Who {
    pub id: Uuid,
    /// Empty for an account that is gone (`fmt::name_or_removed` has the words for that).
    pub name: String,
    pub agent: bool,
}

/// An item waiting for a decision.
#[derive(Debug)]
pub struct Waiting {
    pub id: Uuid,
    pub title: String,
    pub type_label: String,
    /// Who sent it for review (a person or an agent), and when.
    pub asked_by: Who,
    pub asked_at: DateTime<Utc>,
    /// What changed, in one line: words, or when those are the same the page's own settings
    /// (`content::since`).
    pub changed: String,
    /// The moves the viewer may make from the state it is in, in the workflow's order.
    pub moves: Vec<Move>,
}

/// A decision: a move out of a review state.
#[derive(Debug)]
pub struct Decision {
    pub item_id: Uuid,
    pub title: String,
    pub type_label: String,
    /// The move's name in the workflow ("Approve and publish").
    pub decision: String,
    pub by: Who,
    pub at: DateTime<Utc>,
}

/// One page of the queue.
#[derive(Debug, Default)]
pub struct Queue {
    /// How many items wait on the viewer, and on others.
    pub you: i64,
    pub others: i64,
    /// The page shown, once it is kept within what there is.
    pub page: i64,
    /// [`Show::You`] or [`Show::Others`]: this page's items, the newest request first.
    pub waiting: Vec<Waiting>,
    /// [`Show::Decided`]: this page's decisions, the newest first.
    pub decided: Vec<Decision>,
    /// Whether a page follows this one.
    pub more: bool,
}

/// An item in review, as the split needs it.
struct InReview {
    id: Uuid,
    type_name: String,
    state_id: Option<Uuid>,
    asked_by: Uuid,
    asked_at: DateTime<Utc>,
}

/// The queue for `actor`: the counts, and the page of `show` asked for. Needs `content.view`.
pub async fn queue(db: &PgPool, actor: &Actor, show: Show, page: i64) -> Result<Queue> {
    actor.require(perm::CONTENT_VIEW)?;
    let mut conn = db.acquire().await?;
    let site = items::current_site(&mut conn).await?;

    // Everything in review (from `content_item_in_review` alone), with who asked and when.
    // The audit predicate is written exactly as `audit_event_review_asked` has it, and the
    // items are handed to it as one list, so who asked for all of them is one pass over that
    // index (a look-up for each item took nearly twice as long with a thousand waiting).
    let all: Vec<InReview> = crate::timing::db(
        sqlx::query_as::<_, (Uuid, String, Option<Uuid>, Uuid, DateTime<Utc>)>(
            "WITH r AS MATERIALIZED (
                 SELECT id, id::text AS target, type, state_id, updated_by, updated_at
                   FROM content_item
                  WHERE site_id = $1 AND status = 'in_review' AND trashed_at IS NULL),
             asked AS (
                 SELECT DISTINCT ON (e.target_id) e.target_id, e.actor_id, e.at
                   FROM audit_event e
                  WHERE e.target_type = 'content_item'
                    AND (e.action = 'content.submit'
                         OR (e.action = 'content.move' AND e.after ->> 'status' = 'in_review'))
                    AND e.target_id = ANY ((SELECT array_agg(target) FROM r)::text[])
                  ORDER BY e.target_id, e.at DESC)
             SELECT r.id, r.type, r.state_id,
                    COALESCE(a.actor_id, r.updated_by), COALESCE(a.at, r.updated_at)
               FROM r LEFT JOIN asked a ON a.target_id = r.target",
        )
        .bind(site)
        .fetch_all(&mut *conn),
    )
    .await?
    .into_iter()
    .map(|(id, type_name, state_id, asked_by, asked_at)| InReview {
        id,
        type_name,
        state_id,
        asked_by,
        asked_at,
    })
    .collect();

    // The moves the viewer may make, for each content type and state something waits in.
    let mut at: Vec<(String, Option<Uuid>)> = all
        .iter()
        .map(|r| (r.type_name.clone(), r.state_id))
        .collect();
    at.sort();
    at.dedup();
    let positions = workflows::positions(&mut conn, Status::InReview, &at).await?;
    let mut mover = Mover::default();
    let mut may: HashMap<(&str, Option<Uuid>), Vec<Move>> = HashMap::with_capacity(at.len());
    for ((type_name, state_id), pos) in at.iter().zip(positions) {
        let mut allowed = Vec::new();
        for m in pos.moves {
            match mover.check(&mut conn, actor, &m).await {
                Ok(()) => allowed.push(m),
                Err(p) if p.status == StatusCode::FORBIDDEN => {}
                Err(p) => return Err(p),
            }
        }
        may.insert((type_name.as_str(), *state_id), allowed);
    }
    let on_you = |r: &InReview| !moves_of(&may, r).is_empty() && r.asked_by != actor.id;

    let you = all.iter().filter(|r| on_you(r)).count() as i64;
    let mut out = Queue {
        you,
        others: all.len() as i64 - you,
        page: page.max(1),
        ..Queue::default()
    };
    if show == Show::Decided {
        let mut rows = decided(&mut conn, site, out.page).await?;
        if rows.is_empty() && out.page > 1 {
            // Past the end (a link kept from a longer list): the first page.
            out.page = 1;
            rows = decided(&mut conn, site, 1).await?;
        }
        out.more = rows.len() as i64 > PAGE_SIZE;
        rows.truncate(PAGE_SIZE as usize);
        out.decided = rows;
        return Ok(out);
    }

    let mut list: Vec<&InReview> = all
        .iter()
        .filter(|r| on_you(r) == (show == Show::You))
        .collect();
    list.sort_by(|a, b| b.asked_at.cmp(&a.asked_at).then(b.id.cmp(&a.id)));
    let pages = pages_of(list.len() as i64);
    out.page = out.page.min(pages);
    out.more = out.page < pages;
    let shown: Vec<&InReview> = list
        .into_iter()
        .skip(((out.page - 1) * PAGE_SIZE) as usize)
        .take(PAGE_SIZE as usize)
        .collect();
    if shown.is_empty() {
        return Ok(out);
    }

    // The page's own words, in one read: title, type, what changed, and who asked by name.
    let ids: Vec<Uuid> = shown.iter().map(|r| r.id).collect();
    let askers: Vec<Uuid> = shown.iter().map(|r| r.asked_by).collect();
    let mut details: HashMap<Uuid, Detail> = crate::timing::db(
        sqlx::query_as::<_, DetailRow>(&format!(
            "SELECT i.id, i.title, COALESCE(t.label, i.type),
                    i.published_revision_id IS NOT NULL,
                    EXISTS (SELECT 1 FROM content_publication p WHERE p.item_id = i.id),
                    s.summary, {NAME}, COALESCE(pr.kind = 'agent', false), i.latest_revision_id
               FROM unnest($1::uuid[], $2::uuid[]) AS u(id, asker)
               JOIN content_item i ON i.id = u.id
               LEFT JOIN content_type t ON t.site_id = i.site_id AND t.machine_name = i.type
               LEFT JOIN content_review_summary s
                      ON s.item_id = i.id AND s.revision_id = i.latest_revision_id
                     AND s.published_revision_id = i.published_revision_id
               LEFT JOIN principal pr ON pr.id = u.asker
               LEFT JOIN person pe ON pe.id = u.asker
               LEFT JOIN agent a ON a.id = u.asker"
        ))
        .bind(&ids)
        .bind(&askers)
        .fetch_all(&mut *conn),
    )
    .await?
    .into_iter()
    .map(
        |(id, title, type_label, live, was_live, summary, name, agent, latest)| {
            let detail = Detail {
                title,
                type_label,
                live,
                was_live,
                summary,
                name,
                agent,
                latest,
            };
            (id, detail)
        },
    )
    .collect();
    // What changed in the pages' own settings since each was last published.
    let mut since = super::since::since(&mut conn, &ids).await?;
    out.waiting = shown
        .into_iter()
        .filter_map(|r| {
            let d = details.remove(&r.id)?;
            let own = since.remove(&r.id);
            let changed = match (d.live, d.summary) {
                (true, Some(s)) if s == SAME => {
                    match own.map(|o| super::since::words(&o.changed())) {
                        Some(w) if !w.is_empty() => format!("{w} since it was published"),
                        _ => s,
                    }
                }
                (true, Some(s)) => s,
                (true, None) => UNKNOWN.to_owned(),
                (false, _) if d.was_live => {
                    // Only when nothing newer than what was published is waiting: else its
                    // settings are not all that changed.
                    match own.filter(|o| o.revision_id == d.latest) {
                        Some(o) if !o.changed().is_empty() => {
                            format!("{OFF_THE_SITE}. {}", super::since::words(&o.changed()))
                        }
                        _ => OFF_THE_SITE.to_owned(),
                    }
                }
                (false, _) => new_words(&d.type_label),
            };
            Some(Waiting {
                id: r.id,
                title: d.title,
                type_label: d.type_label,
                asked_by: Who {
                    id: r.asked_by,
                    name: d.name,
                    agent: d.agent,
                },
                asked_at: r.asked_at,
                changed,
                moves: moves_of(&may, r).to_vec(),
            })
        })
        .collect();
    Ok(out)
}

/// A principal's name as people see it, over `person pe` and `agent a` (as `fmt::Names` reads
/// it): empty for an account that is gone.
const NAME: &str = "COALESCE(NULLIF(pe.name, ''), pe.email, a.name, '')";

type DetailRow = (
    Uuid,
    String,
    String,
    bool,
    bool,
    Option<String>,
    String,
    bool,
    Uuid,
);

/// What the page says of one waiting item, beside when it was sent.
struct Detail {
    title: String,
    type_label: String,
    /// Something is live now; something was once.
    live: bool,
    was_live: bool,
    summary: Option<String>,
    /// Who asked: their name, and whether they are an agent.
    name: String,
    agent: bool,
    /// The revision in review.
    latest: Uuid,
}

/// How many pages `n` rows make: at least one.
pub fn pages_of(n: i64) -> i64 {
    ((n + PAGE_SIZE - 1) / PAGE_SIZE).max(1)
}

/// The moves the viewer may make from where `r` is.
fn moves_of<'a>(
    may: &'a HashMap<(&'a str, Option<Uuid>), Vec<Move>>,
    r: &'a InReview,
) -> &'a [Move] {
    may.get(&(r.type_name.as_str(), r.state_id))
        .map(Vec::as_slice)
        .unwrap_or_default()
}

/// A page of decisions and one more row (to say whether another page follows): moves out of a
/// review state in the last [`DECIDED_DAYS`] days, the newest first. Read from the audit trail
/// through `audit_event_review_decided`.
async fn decided(conn: &mut PgConnection, site: Uuid, page: i64) -> Result<Vec<Decision>> {
    type Row = (
        Uuid,
        String,
        String,
        Uuid,
        DateTime<Utc>,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
        String,
        bool,
    );
    let rows: Vec<Row> = crate::timing::db(
        sqlx::query_as(&format!(
            // A move made before moves were named in the trail: the workflow's own name for a
            // move from a review state to where the item went.
            "SELECT i.id, i.title, COALESCE(t.label, i.type), e.actor_id, e.at, e.action,
                    e.after ->> 'move', named.name, e.after ->> 'state',
                    {NAME}, COALESCE(pr.kind = 'agent', false)
               FROM audit_event e
               JOIN content_item i
                 ON i.id = CASE WHEN e.target_id ~* '^[0-9a-f-]{{36}}$' THEN e.target_id::uuid END
               LEFT JOIN content_type t ON t.site_id = i.site_id AND t.machine_name = i.type
               LEFT JOIN principal pr ON pr.id = e.actor_id
               LEFT JOIN person pe ON pe.id = e.actor_id
               LEFT JOIN agent a ON a.id = e.actor_id
               LEFT JOIN LATERAL (
                    SELECT tr.name FROM workflow_transition tr
                      JOIN workflow_state fs ON fs.id = tr.from_state AND fs.shape = 'in_review'
                     WHERE tr.workflow_id = t.workflow_id
                       AND tr.to_state = CASE WHEN e.after ->> 'state_id' ~* '^[0-9a-f-]{{36}}$'
                                              THEN (e.after ->> 'state_id')::uuid END
                     ORDER BY tr.position LIMIT 1) named ON e.after ->> 'move' IS NULL
              WHERE e.target_type = 'content_item'
                AND e.before ->> 'status' = 'in_review'
                AND e.action IN ('content.publish', 'content.return', 'content.schedule',
                                 'content.archive', 'content.move')
                AND e.at > now() - make_interval(days => $2)
                AND i.site_id = $1 AND i.trashed_at IS NULL
              ORDER BY e.at DESC, e.id DESC
              LIMIT $3 OFFSET $4"
        ))
        .bind(site)
        .bind(DECIDED_DAYS)
        .bind(PAGE_SIZE + 1)
        .bind((page - 1) * PAGE_SIZE)
        .fetch_all(conn),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(
            |(item_id, title, type_label, by, at, action, named, found, state, name, agent)| {
                Decision {
                    item_id,
                    title,
                    type_label,
                    decision: named
                        .or(found)
                        .unwrap_or_else(|| action_words(&action, state.as_deref())),
                    by: Who {
                        id: by,
                        name,
                        agent,
                    },
                    at,
                }
            },
        )
        .collect())
}

/// A decision with no name to go by: the v1 action's own words.
fn action_words(action: &str, state: Option<&str>) -> String {
    let a = action.strip_prefix("content.").unwrap_or(action);
    match Action::ALL.into_iter().find(|x| x.as_str() == a) {
        Some(a) => a.label().to_owned(),
        None => match state {
            Some(s) if !s.is_empty() => format!("Move to {s}"),
            _ => "Moved".to_owned(),
        },
    }
}

// --- What changed -----------------------------------------------------------------------------

/// The line for a published page whose changes were never summed up (it went into review before
/// this was kept, or not through `items`).
const UNKNOWN: &str = "Changed since it was published";
/// The line for a page that was live once and is not now.
const OFF_THE_SITE: &str = "Published before, not on the site now";
/// The line when the revision in review says what the live one says.
const SAME: &str = "Same as the published page";

/// "New page", "New meeting": the line for an item that was never published.
fn new_words(type_label: &str) -> String {
    // "Page" becomes "page"; "FAQ" stays as it is.
    let label = lower_first(type_label.trim());
    if label.is_empty() {
        "New".to_owned()
    } else if label.to_lowercase().starts_with("new") {
        // "New news" reads as a slip.
        format!("New {label} item")
    } else {
        format!("New {label}")
    }
}

/// Words in `s`.
fn word_count(s: &str) -> usize {
    s.split_whitespace().count()
}

/// Words changed in one text field: for each run of change, the longer of what was taken out and
/// what was put in (a word swapped for another is one word changed).
fn words_changed(f: &FieldDiff) -> usize {
    let Some(pieces) = &f.words else { return 0 };
    let (mut total, mut del, mut ins) = (0, 0, 0);
    for p in pieces {
        match p.op {
            Op::Delete => del += word_count(&p.text),
            Op::Insert => ins += word_count(&p.text),
            // Spaces between a struck run and what replaced it are part of the run.
            Op::Equal if p.text.trim().is_empty() => {}
            Op::Equal => {
                total += del.max(ins);
                (del, ins) = (0, 0);
            }
        }
    }
    total + del.max(ins)
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!(
        "{} {}",
        crate::fmt::num(n as i64),
        if n == 1 { one } else { many }
    )
}

/// One short line for a compare of the live revision with the one in review: "84 words changed
/// in 2 sections", "Place and time changed", "1 section added".
pub fn summary(d: &RevisionDiff) -> String {
    let mut parts: Vec<String> = Vec::new();

    // The item's own fields, by name while they are few.
    let fields: Vec<&FieldDiff> = d.fields.iter().filter(|f| f.changed).collect();
    match fields.as_slice() {
        [] => {}
        [a] => parts.push(format!("{} changed", a.label)),
        [a, b] => parts.push(format!("{} and {} changed", a.label, lower_first(&b.label))),
        more => parts.push(format!("{} changed", plural(more.len(), "field", "fields"))),
    }

    let count = |c: SectionChange| d.sections.iter().filter(|s| s.change == c).count();
    let changed = count(SectionChange::Changed);
    if changed > 0 {
        let words: usize = d
            .sections
            .iter()
            .filter(|s| s.change == SectionChange::Changed)
            .flat_map(|s| s.fields.iter())
            .map(words_changed)
            .sum();
        let sections = plural(changed, "section", "sections");
        parts.push(if words > 0 {
            format!("{} changed in {sections}", plural(words, "word", "words"))
        } else {
            format!("{sections} changed")
        });
    }
    for (change, verb) in [
        (SectionChange::Added, "added"),
        (SectionChange::Removed, "removed"),
        (SectionChange::Moved, "moved"),
    ] {
        let n = count(change);
        if n > 0 {
            parts.push(format!("{} {verb}", plural(n, "section", "sections")));
        }
    }
    if parts.is_empty() {
        return SAME.to_owned();
    }
    // Sentence case: only the first part keeps its capital.
    let mut line = parts.remove(0);
    for p in parts {
        line.push_str(", ");
        line.push_str(&lower_first(&p));
    }
    line.chars().take(200).collect()
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    match (c.next(), c.clone().next()) {
        // "FAQ answer" keeps its capitals.
        (Some(first), second) if second.is_none_or(|x| !x.is_uppercase()) => {
            first.to_lowercase().chain(c).collect()
        }
        _ => s.to_owned(),
    }
}

/// Works out and keeps the line for item `id`, which is in review: its latest revision against
/// the one visitors see. `items` calls it in the transaction that sends an item for review, or
/// saves it while it waits; the seeds that write items straight into review call it too. An
/// item with nothing live needs no line, and one whose revisions cannot be read as this build's
/// shapes gets none: the queue then says only that it changed.
pub async fn remember(conn: &mut PgConnection, id: Uuid) -> Result<()> {
    type Revs = (String, Uuid, Option<Uuid>);
    let found: Option<Revs> = crate::timing::db(
        sqlx::query_as(
            "SELECT type, latest_revision_id, published_revision_id FROM content_item WHERE id = $1",
        )
        .bind(id)
        .fetch_optional(&mut *conn),
    )
    .await?;
    let Some((type_name, latest, Some(live))) = found else {
        return Ok(());
    };
    let line = if latest == live {
        SAME.to_owned()
    } else {
        let revs: Vec<(Uuid, Value, Value)> = crate::timing::db(
            sqlx::query_as(
                "SELECT id, field_values, sections FROM content_revision WHERE id = ANY($1)",
            )
            .bind(vec![live, latest])
            .fetch_all(&mut *conn),
        )
        .await?;
        let read = |want: Uuid| -> Option<(Map<String, Value>, Vec<Section>)> {
            let (_, values, sections) = revs.iter().find(|r| r.0 == want)?;
            Some((
                serde_json::from_value(values.clone()).ok()?,
                serde_json::from_value(sections.clone()).ok()?,
            ))
        };
        let (Some((a_values, a_sections)), Some((b_values, b_sections))) =
            (read(live), read(latest))
        else {
            return Ok(());
        };
        let Some(ct) = types::content_type(&mut *conn, &type_name).await? else {
            return Ok(());
        };
        let sts = types::section_types(&mut *conn).await?;
        summary(&diff::compare(
            &ct.fields,
            &sts,
            &a_values,
            &a_sections,
            &b_values,
            &b_sections,
        ))
    };
    crate::timing::db(
        sqlx::query(
            "INSERT INTO content_review_summary (item_id, revision_id, published_revision_id, summary)
             VALUES ($1, $2, $3, $4)
             ON CONFLICT (item_id) DO UPDATE
                SET revision_id = excluded.revision_id,
                    published_revision_id = excluded.published_revision_id,
                    summary = excluded.summary, created_at = now()",
        )
        .bind(id)
        .bind(latest)
        .bind(live)
        .bind(&line)
        .execute(&mut *conn),
    )
    .await?;
    Ok(())
}

/// The title of an item on this site, for the line that says what a move did.
pub async fn title(db: &PgPool, actor: &Actor, id: Uuid) -> Result<String> {
    actor.require(perm::CONTENT_VIEW)?;
    crate::timing::db(
        sqlx::query_scalar(
            "SELECT title FROM content_item
              WHERE id = $1 AND site_id = COALESCE($2::uuid, site_only())",
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_optional(db),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Content item"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::diff::{Piece, SectionDiff};

    fn text(label: &str, pieces: &[(Op, &str)]) -> FieldDiff {
        let words: Vec<Piece> = pieces
            .iter()
            .map(|(op, t)| Piece {
                op: match op {
                    Op::Equal => Op::Equal,
                    Op::Insert => Op::Insert,
                    Op::Delete => Op::Delete,
                },
                text: (*t).to_owned(),
            })
            .collect();
        let changed = words.iter().any(|p| p.op != Op::Equal);
        FieldDiff {
            name: label.to_lowercase(),
            label: label.to_owned(),
            kind: "formatted_text",
            changed,
            changes: usize::from(changed),
            words: Some(words),
            before: None,
            after: None,
        }
    }

    fn other(label: &str, changed: bool) -> FieldDiff {
        FieldDiff {
            name: label.to_lowercase(),
            label: label.to_owned(),
            kind: "date",
            changed,
            changes: usize::from(changed),
            words: None,
            before: None,
            after: None,
        }
    }

    fn section(change: SectionChange, fields: Vec<FieldDiff>) -> SectionDiff {
        SectionDiff {
            id: Uuid::nil(),
            section_type: "text".into(),
            label: "Text".into(),
            change,
            from_index: None,
            to_index: None,
            changes: 1,
            fields,
        }
    }

    fn diff(fields: Vec<FieldDiff>, sections: Vec<SectionDiff>) -> RevisionDiff {
        RevisionDiff {
            fields_changed: fields.iter().filter(|f| f.changed).count(),
            sections_changed: sections
                .iter()
                .filter(|s| s.change != SectionChange::None)
                .count(),
            fields,
            sections,
        }
    }

    #[test]
    fn says_what_changed_in_one_line() {
        // A word swapped for another is one word; an added sentence counts every word.
        let body = text(
            "Text",
            &[
                (Op::Equal, "Reviewed within "),
                (Op::Delete, "10"),
                (Op::Equal, " "),
                (Op::Insert, "5"),
                (Op::Equal, " business days. "),
                (Op::Insert, "Large projects can take longer."),
            ],
        );
        assert_eq!(words_changed(&body), 6);
        let d = diff(
            vec![other("Title", false)],
            vec![
                section(SectionChange::Changed, vec![body]),
                section(
                    SectionChange::Changed,
                    vec![text("Text", &[(Op::Delete, "Closed Mondays.")])],
                ),
                section(SectionChange::None, vec![]),
            ],
        );
        assert_eq!(summary(&d), "8 words changed in 2 sections");

        let d = diff(vec![other("Place", true), other("Time", true)], vec![]);
        assert_eq!(summary(&d), "Place and time changed");
        let d = diff(vec![other("Title", true)], vec![]);
        assert_eq!(summary(&d), "Title changed");
        let d = diff(
            vec![other("A", true), other("B", true), other("C", true)],
            vec![],
        );
        assert_eq!(summary(&d), "3 fields changed");

        // Sections added, removed and moved are said as that, not as words changed.
        let d = diff(
            vec![other("Title", true)],
            vec![
                section(
                    SectionChange::Added,
                    vec![text("Text", &[(Op::Insert, "Forty new words")])],
                ),
                section(SectionChange::Removed, vec![]),
                section(SectionChange::Moved, vec![]),
                // A picture swapped: a section changed, with no words to count.
                section(SectionChange::Changed, vec![other("Image", true)]),
            ],
        );
        assert_eq!(
            summary(&d),
            "Title changed, 1 section changed, 1 section added, 1 section removed, 1 section moved"
        );
        assert_eq!(summary(&diff(vec![other("Title", false)], vec![])), SAME);
    }

    #[test]
    fn new_items_are_named_for_their_type() {
        assert_eq!(new_words("Page"), "New page");
        assert_eq!(new_words("News"), "New news item");
        assert_eq!(new_words("Meeting"), "New meeting");
        assert_eq!(new_words("FAQ"), "New FAQ");
        assert_eq!(new_words(""), "New");
        assert_eq!(lower_first("Start time"), "start time");
        assert_eq!(lower_first("FAQ answer"), "FAQ answer");
    }

    #[test]
    fn shows_and_decisions_have_words() {
        assert_eq!(Show::parse("others"), Show::Others);
        assert_eq!(Show::parse("decided"), Show::Decided);
        assert_eq!(Show::parse("anything"), Show::You);
        assert_eq!(Show::parse(Show::Decided.as_str()), Show::Decided);
        assert_eq!(action_words("content.return", None), "Request changes");
        assert_eq!(action_words("content.publish", None), "Publish");
        assert_eq!(
            action_words("content.move", Some("Final review")),
            "Move to Final review"
        );
        assert_eq!(action_words("content.move", None), "Moved");
    }
}
