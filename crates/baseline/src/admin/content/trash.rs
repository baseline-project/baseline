//! C15 trash: restore, or delete for good after an X04 confirm (`?delete=<id>` draws it).

use super::form::pairs;
use super::{AdminResult, Editor, fmt, render_page, see_other, shell, site};
use crate::AppState;
use crate::content::items::{self, TRASH_DAYS};
use crate::content::{Problem, types};
use askama::Template;
use axum::extract::{Path, RawQuery, State};
use axum::response::Response;
use baseline_ui::{ActionItem, Section, Shell};
use chrono::Utc;
use std::collections::HashMap;
use uuid::Uuid;

pub struct TrashRow {
    pub title: String,
    pub kind: String,
    pub who: String,
    pub agent: bool,
    pub deleted: String,
    pub left: String,
    pub left_lower: String,
    /// "live" or "scheduled" when it was and this person may not publish: restoring it is not
    /// theirs (`content::items::untrash`), and the row says so. Empty otherwise.
    pub locked: String,
    pub actions: Vec<ActionItem>,
}

pub struct Confirm {
    pub title: String,
    pub action: String,
}

#[derive(Template)]
#[template(path = "admin/content/trash.html")]
struct TrashPage {
    shell: Shell,
    days: i64,
    rows: Vec<TrashRow>,
    confirm: Option<Confirm>,
    notice: String,
}

pub async fn page(
    State(s): State<AppState>,
    me: Editor,
    RawQuery(q): RawQuery,
) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_VIEW)?;
    let q = pairs(q.as_deref().unwrap_or(""));
    let get = |k: &str| q.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.as_str());
    let (site, list, ctypes) = tokio::try_join!(
        async { site(&s.db).await },
        async { Ok(items::trash_list(&s.db, &me.actor).await?) },
        async {
            let mut c = s.db.acquire().await.map_err(Problem::from)?;
            Ok::<_, super::AdminError>(types::content_types(&mut c).await?)
        },
    )?;
    let labels: HashMap<&str, &str> = ctypes
        .iter()
        .map(|t| (t.ty.machine_name.as_str(), t.ty.label.as_str()))
        .collect();
    let mut ids: Vec<Uuid> = list.iter().filter_map(|r| r.trashed_by).collect();
    ids.sort();
    ids.dedup();
    let names = fmt::Names::load(&s.db, &ids).await?;
    let now = Utc::now();
    let title_of = |t: &str| {
        if t.trim().is_empty() {
            "Untitled".to_string()
        } else {
            t.to_string()
        }
    };
    let confirm = get("delete")
        .and_then(|v| Uuid::parse_str(v).ok())
        .and_then(|id| list.iter().find(|r| r.id == id))
        .map(|r| Confirm {
            title: title_of(&r.title),
            action: format!("/admin/content/trash/{}/delete", r.id),
        });
    let rows = list
        .iter()
        .map(|r| {
            let days = (r.purge_at - now).num_days().max(0);
            let left = if days == 0 {
                "Deleted for good today".to_string()
            } else {
                format!("Deleted for good in {}", fmt::count(days, "day", "days"))
            };
            let was = r.live.as_deref().unwrap_or("");
            let locked = !was.is_empty() && !me.can(crate::permissions::CONTENT_PUBLISH);
            TrashRow {
                locked: if locked && me.can(crate::permissions::CONTENT_EDIT) {
                    was.to_owned()
                } else {
                    String::new()
                },
                title: title_of(&r.title),
                kind: labels
                    .get(r.type_name.as_str())
                    .map_or(r.type_name.clone(), |l| (*l).to_string()),
                who: r.trashed_by.map_or("Someone".into(), |id| names.name(id)),
                agent: r.trashed_by.is_some_and(|id| names.agent(id)),
                deleted: fmt::day(r.trashed_at, now),
                left: left.clone(),
                left_lower: lower_first(&left),
                actions: {
                    let mut a = Vec::new();
                    if me.can(crate::permissions::CONTENT_EDIT) && !locked {
                        a.push(ActionItem::post(
                            "Restore",
                            "undo-2",
                            &format!("/admin/content/trash/{}/restore", r.id),
                        ));
                    }
                    if me.can(crate::permissions::CONTENT_DELETE) {
                        a.push(
                            ActionItem::link(
                                "Delete for good",
                                "trash-2",
                                &format!("/admin/content/trash?delete={}", r.id),
                            )
                            .danger(),
                        );
                    }
                    a
                },
            }
        })
        .collect();
    let notice = match get("done") {
        Some("restore") => "Restored. It is back in the content list where it was.",
        Some("restore-late") => {
            "Restored as a draft. Its time to go live passed while it was in the trash, so its \
             schedule was cleared. Set a new time in page settings."
        }
        Some("delete") => "Deleted for good.",
        _ => "",
    }
    .to_string();
    render_page(&TrashPage {
        shell: shell(&site, &me, Section::Content, "Trash"),
        days: TRASH_DAYS,
        rows,
        confirm,
        notice,
    })
}

pub async fn restore(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_EDIT)?;
    // Another site's item is a missing one here (`items::view`).
    let was = {
        let mut c = s.db.acquire().await?;
        items::view(&mut c, id).await?
    };
    let (now, purge) = items::untrash(&s.db, &me.actor, id).await?;
    purge.send();
    let done = if was.scheduled.is_some() && now.scheduled.is_none() {
        "restore-late"
    } else {
        "restore"
    };
    Ok(see_other(&format!("/admin/content/trash?done={done}")))
}

pub async fn delete(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_DELETE)?;
    super::on_this_site(&s.db, id).await?;
    items::delete_for_good(&s.db, &me.actor, id).await?.send();
    Ok(see_other("/admin/content/trash?done=delete"))
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_lowercase().chain(c).collect())
        .unwrap_or_default()
}
