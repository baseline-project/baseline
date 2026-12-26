//! What changed in a page's own settings since it was last published: its address, title for
//! search and sharing image. The compare screen (C12) and the review queue show it.
//!
//! These belong to the item, not to a revision, so no two revisions can be compared for them.
//! What they were at the last publish is read from the audit trail, which cannot be changed:
//!
//! - the publish's own entry has the address as it was;
//! - each later change of one has the value before it, so the first change after the publish
//!   says what it was then; with no change since, the last one before it does (or it was never
//!   set).
//!
//! When the trail does not have the last publish (content copied from production is written
//! without one), or does not lead to the address there is now, there is nothing to compare
//! with, and [`since`] leaves the item out rather than guess.

use super::error::Result;
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub path: String,
    /// Empty: the page's title and the site's name.
    pub search_title: String,
    /// `None`: the site's own sharing image.
    pub share_image: Option<Uuid>,
}

/// A page's settings at its last publish, and now.
#[derive(Clone, Debug)]
pub struct Since {
    /// The revision last published, and when.
    pub revision_id: Uuid,
    pub revision: i32,
    pub published_at: DateTime<Utc>,
    pub was: Settings,
    pub now: Settings,
}

pub const ADDRESS: &str = "Address";
pub const SEARCH_TITLE: &str = "Title for search";
pub const SHARE_IMAGE: &str = "Sharing image";

impl Since {
    /// The labels of the ones that changed, in the order the settings screen has them.
    pub fn changed(&self) -> Vec<&'static str> {
        [
            (ADDRESS, self.was.path != self.now.path),
            (SEARCH_TITLE, self.was.search_title != self.now.search_title),
            (SHARE_IMAGE, self.was.share_image != self.now.share_image),
        ]
        .into_iter()
        .filter_map(|(label, changed)| changed.then_some(label))
        .collect()
    }

    /// As `GET /api/v1/content/{id}/compare` answers it.
    pub fn json(&self) -> Value {
        let row = |name: &str, label: &str, before: Value, after: Value| {
            let changed = before != after;
            json!({"name": name, "label": label, "before": before, "after": after, "changed": changed})
        };
        json!({
            "since": {"revision": self.revision, "published_at": self.published_at},
            "fields": [
                row("path", ADDRESS, json!(self.was.path), json!(self.now.path)),
                row("search_title", SEARCH_TITLE, json!(self.was.search_title), json!(self.now.search_title)),
                row("share_image", SHARE_IMAGE, json!(self.was.share_image), json!(self.now.share_image)),
            ],
        })
    }
}

/// "Address and title for search changed", for the labels of [`Since::changed`]; empty for none.
pub fn words(changed: &[&str]) -> String {
    let Some((first, rest)) = changed.split_first() else {
        return String::new();
    };
    let rest: Vec<String> = rest.iter().map(|l| l.to_lowercase()).collect();
    match rest.as_slice() {
        [] => format!("{first} changed"),
        [one] => format!("{first} and {one} changed"),
        [more @ .., last] => format!("{first}, {} and {last} changed", more.join(", ")),
    }
}

/// One entry of the trail that says something of these settings.
struct Event {
    action: String,
    at: DateTime<Utc>,
    before: Value,
    after: Value,
}

/// For each of `ids` that was published once: its settings then and now. Two reads, however
/// many items.
pub async fn since(conn: &mut PgConnection, ids: &[Uuid]) -> Result<HashMap<Uuid, Since>> {
    type Row = (Uuid, String, String, Option<Uuid>, Uuid, i32, DateTime<Utc>);
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<Row> = crate::timing::db(
        sqlx::query_as(
            "SELECT i.id, i.path, i.search_title, i.share_image, p.revision_id, r.number,
                    p.published_at
               FROM content_item i
              CROSS JOIN LATERAL (SELECT revision_id, published_at FROM content_publication
                                   WHERE item_id = i.id ORDER BY published_at DESC LIMIT 1) p
               JOIN content_revision r ON r.id = p.revision_id
              WHERE i.id = ANY ($1) AND i.site_id = COALESCE($2::uuid, site_only())",
        )
        .bind(ids)
        .bind(crate::sites::current())
        .fetch_all(&mut *conn),
    )
    .await?;
    let targets: Vec<String> = rows.iter().map(|r| r.0.to_string()).collect();
    let mut events: HashMap<String, Vec<Event>> = HashMap::new();
    if !targets.is_empty() {
        type Entry = (String, String, DateTime<Utc>, Option<Value>, Option<Value>);
        let trail: Vec<Entry> = crate::timing::db(
            sqlx::query_as(
                // Ids sort by time, and an entry's id is made once its item is locked, so this
                // is the order the changes were made in.
                "SELECT target_id, action, at, before, after FROM audit_event
                  WHERE target_type = 'content_item' AND target_id = ANY ($1)
                    AND action IN ('content.create', 'content.publish', 'content.change_path',
                                   'content.settings')
                  ORDER BY id",
            )
            .bind(&targets)
            .fetch_all(&mut *conn),
        )
        .await?;
        for (target, action, at, before, after) in trail {
            events.entry(target).or_default().push(Event {
                action,
                at,
                before: before.unwrap_or_default(),
                after: after.unwrap_or_default(),
            });
        }
    }
    Ok(rows
        .into_iter()
        .filter_map(
            |(id, path, search_title, share_image, revision_id, revision, published_at)| {
                let now = Settings {
                    path,
                    search_title,
                    share_image,
                };
                let was = at_publish(events.get(&id.to_string())?, published_at, &now)?;
                Some((
                    id,
                    Since {
                        revision_id,
                        revision,
                        published_at,
                        was,
                        now,
                    },
                ))
            },
        )
        .collect())
}

/// The settings when the item was published at `published_at`, from its trail; `None` when the
/// trail cannot say.
fn at_publish(trail: &[Event], published_at: DateTime<Utc>, now: &Settings) -> Option<Settings> {
    // The publish and its entry are written in one transaction, so they have one time.
    let i = trail
        .iter()
        .rposition(|e| e.action == "content.publish" && e.at == published_at)?;
    let (then, later) = trail.split_at(i + 1);
    let text = |v: &Value| v.as_str().map(str::to_owned);

    let path = text(&then[i].before["path"])
        .or_else(|| {
            let change = later.iter().find(|e| e.action == "content.change_path")?;
            text(&change.before["path"])
        })
        .or_else(|| {
            // Not changed since, as far as the trail goes: it must lead to the address there is.
            let last = trail.iter().rev().find_map(|e| text(&e.after["path"]))?;
            (last == now.path).then_some(last)
        })?;

    let settings = |e: &&Event| e.action == "content.settings";
    let stated = match later.iter().find(settings) {
        Some(first) => Some(&first.before),
        None => then.iter().rev().find(settings).map(|last| &last.after),
    };
    // Never changed: as every page starts.
    let (search_title, share_image) = stated.map_or((String::new(), None), |v| {
        (
            text(&v["search_title"]).unwrap_or_default(),
            v["share_image"]
                .as_str()
                .and_then(|s| Uuid::parse_str(s).ok()),
        )
    });
    Some(Settings {
        path,
        search_title,
        share_image,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(action: &str, second: i64, before: Value, after: Value) -> Event {
        Event {
            action: format!("content.{action}"),
            at: DateTime::from_timestamp(second, 0).unwrap(),
            before,
            after,
        }
    }

    fn settings(path: &str, title: &str, image: Option<Uuid>) -> Settings {
        Settings {
            path: path.into(),
            search_title: title.into(),
            share_image: image,
        }
    }

    #[test]
    fn the_trail_says_what_they_were() {
        let pic = Uuid::now_v7();
        let t = |s| DateTime::from_timestamp(s, 0).unwrap();
        let made = || e("create", 1, Value::Null, json!({"path": "/a"}));
        let set = |s, b: (&str, Option<Uuid>), a: (&str, Option<Uuid>)| {
            e(
                "settings",
                s,
                json!({"search_title": b.0, "share_image": b.1}),
                json!({"search_title": a.0, "share_image": a.1}),
            )
        };
        let moved =
            |s, a: &str, b: &str| e("change_path", s, json!({"path": a}), json!({"path": b}));
        let publish = |s, path: Value| e("publish", s, path, json!({}));

        // Changed since, twice: what it was is what the first change found.
        let trail = [
            made(),
            set(2, ("", None), ("Old", None)),
            publish(3, json!({"path": "/a"})),
            set(4, ("Old", None), ("New", None)),
            set(5, ("New", None), ("Newer", Some(pic))),
            moved(6, "/a", "/b"),
        ];
        let now = settings("/b", "Newer", Some(pic));
        assert_eq!(
            at_publish(&trail, t(3), &now),
            Some(settings("/a", "Old", None))
        );
        // Not changed since: what was set before it. The image has left the library.
        let trail = [
            made(),
            set(2, ("", None), ("Old", Some(pic))),
            publish(3, json!({"path": "/a"})),
        ];
        assert_eq!(
            at_publish(&trail, t(3), &settings("/a", "Old", None)),
            Some(settings("/a", "Old", Some(pic)))
        );
        // A publish whose entry has no address (an import): the trail still leads to it.
        let trail = [made(), publish(3, Value::Null)];
        assert_eq!(
            at_publish(&trail, t(3), &settings("/a", "", None)),
            Some(settings("/a", "", None))
        );
        // It leads somewhere else, or the publish is not in it: nothing to say.
        assert_eq!(at_publish(&trail, t(3), &settings("/z", "", None)), None);
        assert_eq!(at_publish(&trail, t(9), &settings("/a", "", None)), None);
        assert_eq!(at_publish(&[], t(3), &settings("/a", "", None)), None);
    }

    #[test]
    fn in_words() {
        assert_eq!(words(&[]), "");
        assert_eq!(words(&[ADDRESS]), "Address changed");
        assert_eq!(
            words(&[ADDRESS, SEARCH_TITLE]),
            "Address and title for search changed"
        );
        assert_eq!(
            words(&[ADDRESS, SEARCH_TITLE, SHARE_IMAGE]),
            "Address, title for search and sharing image changed"
        );
    }
}
