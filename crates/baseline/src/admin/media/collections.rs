//! M05 collections: the list, with New collection, Rename and Delete in place, and Who can add
//! (M05-who, `who.rs`) from each row's Actions menu. Each change is a
//! plain link to this page in a mode (`?new=1`, `?rename=<id>`, `?delete=<id>`) and a form post,
//! so nothing needs a script. Also the two ways files go in and out of collections: M01's
//! selection bar (`POST /admin/media/collections/items`) and M03's Collections panel
//! (`POST /admin/media/{id}/collections`). Every change goes through `media::collections`, the
//! same functions as the JSON API.

use super::{Me, PageError, PageResult, enc, html, no_access, thousands};
use crate::AppState;
use crate::admin::gate;
use crate::content::Problem;
use crate::media::{self, collections as coll};
use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use baseline_ui::{Crumb, Section, Shell};
use serde::Deserialize;
use uuid::Uuid;

pub const BASE: &str = "/admin/media/collections";

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Params {
    new: String,
    rename: String,
    delete: String,
    done: String,
    name: String,
}

pub struct Row {
    pub id: String,
    pub name: String,
    /// The library, showing only this collection.
    pub href: String,
    pub items: String,
    /// "214 items", for phones.
    pub items_m: String,
    pub who: String,
    /// "Dec 2, Dana Okafor"
    pub changed: String,
    /// The row's one Actions menu: Rename, and Delete in red.
    pub actions: Vec<baseline_ui::ActionItem>,
    pub editing: bool,
    pub deleting: bool,
}

#[derive(Template)]
#[template(path = "admin/media/collections.html")]
struct ListPage {
    shell: Shell,
    rows: Vec<Row>,
    can_create: bool,
    adding: bool,
    /// The name typed (new or rename) and what was wrong with it.
    typed: String,
    error: String,
    notice: String,
}

/// The kit's shell for M05: `Media / Collections`.
async fn shell(s: &AppState, me: &Me) -> Shell {
    let site = gate::site(s).await;
    Shell::new(site.name, me.name.clone())
        .site(site.host, site.origin)
        .ext_pages(crate::extensions::pages::menu_for(&|p| me.actor.can(p)))
        .at(Section::Media, "Collections")
        .crumbs(vec![
            Crumb::link("Media", Section::Media.href()),
            Crumb::here("Collections"),
        ])
}

/// "Dec 2", or "Dec 2, 2025" outside this year, in the site's time zone.
fn day(at: chrono::DateTime<chrono::Utc>, clock: &crate::admin::people::fmt::Clock) -> String {
    let local = at.with_timezone(&clock.offset);
    let now = clock.now.with_timezone(&clock.offset);
    if chrono::Datelike::year(&local) == chrono::Datelike::year(&now) {
        local.format("%b %-d").to_string()
    } else {
        local.format("%b %-d, %Y").to_string()
    }
}

enum Mode {
    View,
    New,
    Rename(Uuid),
    Delete(Uuid),
}

async fn draw(
    s: &AppState,
    me: &Me,
    mode: Mode,
    typed: String,
    error: String,
    notice: String,
) -> Result<ListPage, Problem> {
    let (shell, list, clock) = tokio::join!(
        shell(s, me),
        coll::list(&s.db, &me.actor),
        crate::admin::people::fmt::Clock::load(&s.db)
    );
    let list = list?;
    let clock = clock?;
    let can_edit = me.can(media::MEDIA_EDIT);
    let can_delete = me.can(media::MEDIA_DELETE);
    let can_who = me.can(crate::auth::permissions::SETTINGS_CHANGE);
    let rows = list
        .iter()
        .map(|c| {
            let changed = if c.updated_by_name.is_empty() {
                day(c.updated_at, &clock)
            } else {
                format!("{}, {}", day(c.updated_at, &clock), c.updated_by_name)
            };
            let mut actions = Vec::new();
            if can_edit && c.you_can_add {
                actions.push(baseline_ui::ActionItem::link(
                    "Rename",
                    "pencil",
                    &format!("/admin/media/collections?rename={}#c-{}", c.id, c.id),
                ));
            }
            if can_who {
                actions.push(baseline_ui::ActionItem::link(
                    "Who can add",
                    "users",
                    &format!("/admin/media/collections/{}/who", c.id),
                ));
            }
            if can_delete && c.you_can_add {
                actions.push(
                    baseline_ui::ActionItem::link(
                        "Delete",
                        "trash-2",
                        &format!("/admin/media/collections?delete={}#c-{}", c.id, c.id),
                    )
                    .danger(),
                );
            }
            Row {
                actions,
                id: c.id.to_string(),
                name: c.name.clone(),
                href: format!("/admin/media?collection={}&view=list", c.id),
                items: thousands(c.item_count),
                items_m: super::count(c.item_count, "item", "items"),
                who: c.can_add_words.clone(),
                changed,
                editing: matches!(mode, Mode::Rename(id) if id == c.id)
                    && can_edit
                    && c.you_can_add,
                deleting: matches!(mode, Mode::Delete(id) if id == c.id)
                    && can_delete
                    && c.you_can_add,
            }
        })
        .collect::<Vec<_>>();
    let typed = match (&mode, typed.is_empty()) {
        (Mode::Rename(id), true) => list
            .iter()
            .find(|c| c.id == *id)
            .map_or(String::new(), |c| c.name.clone()),
        _ => typed,
    };
    Ok(ListPage {
        shell,
        rows,
        can_create: can_edit,
        adding: matches!(mode, Mode::New) && can_edit,
        typed,
        error,
        notice,
    })
}

fn notice_for(done: &str, name: &str) -> String {
    match done {
        "new" => format!("Made {name}. Add files from the library or a file's page."),
        "rename" => format!("Renamed to {name}."),
        "delete" => format!("Deleted {name}. Its files are still in the library."),
        "who" => format!("Saved who can add to {name}."),
        _ => String::new(),
    }
}

/// `GET /admin/media/collections`.
pub async fn page(State(s): State<AppState>, me: Me, Query(p): Query<Params>) -> PageResult {
    let mode = if !p.new.is_empty() {
        Mode::New
    } else if let Ok(id) = Uuid::parse_str(&p.rename) {
        Mode::Rename(id)
    } else if let Ok(id) = Uuid::parse_str(&p.delete) {
        Mode::Delete(id)
    } else {
        Mode::View
    };
    let page = draw(
        &s,
        &me,
        mode,
        String::new(),
        String::new(),
        notice_for(&p.done, &p.name),
    )
    .await?;
    html(StatusCode::OK, crate::timing::render(&page))
}

#[derive(Deserialize, Default)]
pub struct NameForm {
    #[serde(default)]
    name: String,
}

fn done(what: &str, name: &str) -> axum::response::Response {
    gate::see_other(&format!("{BASE}?done={what}&name={}", enc(name)))
}

/// A refused name: the form again with the message.
async fn again(s: &AppState, me: &Me, mode: Mode, typed: String, e: Problem) -> PageResult {
    if e.status != StatusCode::UNPROCESSABLE_ENTITY {
        return Err(PageError(e));
    }
    let msg = e
        .errors
        .first()
        .map_or(e.title.clone(), |x| x.message.clone());
    let page = draw(s, me, mode, typed, msg, String::new()).await?;
    html(
        StatusCode::UNPROCESSABLE_ENTITY,
        crate::timing::render(&page),
    )
}

/// `POST /admin/media/collections`: New collection.
pub async fn create(
    State(s): State<AppState>,
    me: Me,
    axum::Form(f): axum::Form<NameForm>,
) -> PageResult {
    if !me.can(media::MEDIA_EDIT) {
        return Ok(no_access(media::MEDIA_EDIT));
    }
    let input = coll::CreateInput {
        name: f.name.clone(),
        can_add: None,
    };
    match coll::create(&s.db, &me.actor, input).await {
        Ok(c) => Ok(done("new", &c.name)),
        Err(e) => again(&s, &me, Mode::New, f.name, e).await,
    }
}

/// `POST /admin/media/collections/{id}`: Save name.
pub async fn rename(
    State(s): State<AppState>,
    me: Me,
    Path(id): Path<Uuid>,
    axum::Form(f): axum::Form<NameForm>,
) -> PageResult {
    if !me.can(media::MEDIA_EDIT) {
        return Ok(no_access(media::MEDIA_EDIT));
    }
    let input = coll::UpdateInput {
        name: Some(f.name.clone()),
        can_add: None,
    };
    match coll::update(&s.db, &me.actor, id, input).await {
        Ok(c) => Ok(done("rename", &c.name)),
        Err(e) => again(&s, &me, Mode::Rename(id), f.name, e).await,
    }
}

/// `POST /admin/media/collections/{id}/delete`.
pub async fn delete(State(s): State<AppState>, me: Me, Path(id): Path<Uuid>) -> PageResult {
    if !me.can(media::MEDIA_DELETE) {
        return Ok(no_access(media::MEDIA_DELETE));
    }
    let c = coll::delete(&s.db, &me.actor, id).await?;
    Ok(done("delete", &c.name))
}

/// The form's `back`, kept on this site's library.
fn back_to(back: &str) -> String {
    gate::safe_next(back)
        .filter(|b| b.starts_with("/admin/media"))
        .unwrap_or_else(|| "/admin/media".into())
}

fn with_query(url: &str, extra: &str) -> String {
    let sep = if url.contains('?') { '&' } else { '?' };
    format!("{url}{sep}{extra}")
}

/// `POST /admin/media/collections/items`: M01's selection bar. `op` is `add` or `remove`,
/// `collection` the collection, `ids` the files, `back` the list to go back to.
pub async fn items(State(s): State<AppState>, me: Me, body: String) -> PageResult {
    if !me.can(media::MEDIA_EDIT) {
        return Ok(no_access(media::MEDIA_EDIT));
    }
    let mut op = String::new();
    let mut back = String::new();
    let mut collection = None;
    let mut ids = Vec::new();
    for (k, v) in url::form_urlencoded::parse(body.as_bytes()) {
        match k.as_ref() {
            "op" => op = v.into_owned(),
            "back" => back = v.into_owned(),
            "collection" => collection = Uuid::parse_str(&v).ok(),
            "ids" => ids.extend(Uuid::parse_str(&v).ok()),
            _ => {}
        }
    }
    let back = back_to(&back);
    let add = op != "remove";
    // The dialog again, with what was wrong.
    let refused = |msg: &str| {
        let mut to = with_query(
            &back,
            &format!("confirm={}", if add { "add" } else { "remove" }),
        );
        for id in &ids {
            to.push_str(&format!("&ids={id}"));
        }
        to.push_str(&format!("&error={}", enc(msg)));
        gate::see_other(&to)
    };
    let Some(cid) = collection else {
        return Ok(refused("Choose a collection."));
    };
    let input = coll::ItemsInput {
        media_ids: ids.clone(),
    };
    let r = if add {
        coll::add_items(&s.db, &me.actor, cid, input).await
    } else {
        coll::remove_items(&s.db, &me.actor, cid, input).await
    };
    match r {
        Ok(ch) => Ok(gate::see_other(&with_query(
            &back,
            &format!(
                "done={}&n={}&name={}",
                if add { "added" } else { "removed" },
                ids.len(),
                enc(&ch.collection.name)
            ),
        ))),
        Err(e) if e.status == StatusCode::UNPROCESSABLE_ENTITY => {
            let msg = e
                .errors
                .first()
                .map_or(e.title.clone(), |x| x.message.clone());
            Ok(refused(&msg))
        }
        Err(e) => Err(PageError(e)),
    }
}

/// `POST /admin/media/{id}/collections`: M03's Collections panel. `add=<collection>` or
/// `remove=<collection>`.
pub async fn of_item(
    State(s): State<AppState>,
    me: Me,
    Path(id): Path<Uuid>,
    body: String,
) -> PageResult {
    if !me.can(media::MEDIA_EDIT) {
        return Ok(no_access(media::MEDIA_EDIT));
    }
    let mut add = None;
    let mut remove = None;
    for (k, v) in url::form_urlencoded::parse(body.as_bytes()) {
        match k.as_ref() {
            "add" => add = Uuid::parse_str(&v).ok(),
            "remove" => remove = Uuid::parse_str(&v).ok(),
            _ => {}
        }
    }
    let input = coll::ItemsInput {
        media_ids: vec![id],
    };
    let (r, word) = match (remove, add) {
        (Some(c), _) => (
            coll::remove_items(&s.db, &me.actor, c, input).await,
            "removed",
        ),
        (None, Some(c)) => (coll::add_items(&s.db, &me.actor, c, input).await, "added"),
        (None, None) => return Ok(gate::see_other(&format!("/admin/media/{id}#collections"))),
    };
    let c = r?;
    Ok(gate::see_other(&format!(
        "/admin/media/{id}?done={word}&name={}#collections",
        enc(&c.collection.name)
    )))
}
