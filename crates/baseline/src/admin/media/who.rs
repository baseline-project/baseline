//! M05-who: who can add to a collection, from the collection's Actions menu. Roles as tick boxes
//! (in the plural, "Editors", so a role does not read as a person), named people and agents with
//! Remove, and a search to add one more. Site administrators always can, so their role is not
//! listed.
//!
//! One form, no script: Remove and Add post the form back and draw it again with the change
//! (nothing is saved yet); "Save who can add" saves it through `media::collections::update`, the
//! same function as `PATCH /api/v1/media/collections/{id}` (`media.collections.update`). A search
//! that finds more than one asks which. Another site's collection, person or agent is a
//! missing one.

use super::collections::BASE;
use super::{Me, PageResult, enc, html};
use crate::AppState;
use crate::admin::gate;
use crate::auth::permissions as perm;
use crate::content::Problem;
use crate::media::collections::{self as coll, Grant, Who};
use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use baseline_ui::{Crumb, Section, Shell};
use uuid::Uuid;

/// How many matches a search shows before asking for more of the name.
const MATCHES: usize = 8;

pub struct RoleRow {
    pub id: String,
    pub name: String,
    /// "12 people"
    pub holders: String,
    pub ticked: bool,
}

pub struct WhoRow {
    pub id: String,
    pub name: String,
    pub detail: String,
    pub agent: bool,
}

impl From<&Who> for WhoRow {
    fn from(w: &Who) -> Self {
        WhoRow {
            id: w.id.to_string(),
            name: w.name.clone(),
            detail: w.detail.clone(),
            agent: w.agent,
        }
    }
}

#[derive(Template)]
#[template(path = "admin/media/who.html")]
struct WhoPage {
    shell: Shell,
    id: String,
    name: String,
    roles: Vec<RoleRow>,
    who: Vec<WhoRow>,
    /// The search as typed, and what was wrong with it.
    q: String,
    error: String,
    /// Help under the search box (not an error): "More than 8 match…".
    hint: String,
    /// `aria-describedby` for the search box: its error or help, if any.
    q_described: &'static str,
    /// More than one match: "Which one?"
    matches: Vec<WhoRow>,
    /// "Added Dana Tanaka. Save to keep it."
    notice: String,
}

/// What the form holds: ticked roles and the people and agents listed.
#[derive(Default)]
struct Draft {
    roles: Vec<Uuid>,
    who: Vec<Uuid>,
    q: String,
    /// The search the "Which one?" list answered; a pick counts only while the search is unchanged.
    asked: String,
    pick: Option<Uuid>,
    remove: Option<Uuid>,
    op: String,
}

impl Draft {
    fn parse(body: &str) -> Self {
        let mut d = Draft::default();
        for (k, v) in url::form_urlencoded::parse(body.as_bytes()) {
            match k.as_ref() {
                "role" => d.roles.extend(Uuid::parse_str(&v).ok()),
                "who" => d.who.extend(Uuid::parse_str(&v).ok()),
                "q" => d.q = v.into_owned(),
                "asked" => d.asked = v.into_owned(),
                "pick" => d.pick = Uuid::parse_str(&v).ok(),
                "remove" => d.remove = Uuid::parse_str(&v).ok(),
                "op" => d.op = v.into_owned(),
                _ => {}
            }
        }
        // "Search" (the first button while "Which one?" shows) searches again; a pick counts only
        // for "Add the one chosen", and only while the search is unchanged.
        if d.op == "search" || d.asked.split_whitespace().ne(d.q.split_whitespace()) {
            d.pick = None;
        }
        d.roles.sort();
        d.roles.dedup();
        let mut seen = Vec::new();
        d.who.retain(|id| {
            let new = !seen.contains(id);
            seen.push(*id);
            new
        });
        d
    }

    fn grants(&self) -> Vec<Grant> {
        self.roles
            .iter()
            .map(|id| Grant::Role {
                id: *id,
                name: String::new(),
            })
            .chain(self.who.iter().map(|id| Grant::Principal {
                id: *id,
                name: String::new(),
            }))
            .collect()
    }
}

fn refuse() -> PageResult {
    Ok(super::no_access(perm::SETTINGS_CHANGE))
}

#[derive(Default)]
struct Extra {
    q: String,
    error: String,
    hint: String,
    matches: Vec<Who>,
    notice: String,
}

async fn draw(
    s: &AppState,
    me: &Me,
    id: Uuid,
    roles: &[Uuid],
    who: &[Uuid],
    extra: Extra,
    status: StatusCode,
) -> PageResult {
    let c = coll::get(&s.db, &me.actor, id).await?;
    let (site, choices, listed) = tokio::join!(
        gate::site(s),
        coll::role_choices(&s.db, &me.actor),
        coll::who(&s.db, &me.actor, who)
    );
    let roles = choices?
        .into_iter()
        .map(|r| RoleRow {
            id: r.id.to_string(),
            ticked: roles.contains(&r.id),
            holders: super::count(r.holders, "person", "people"),
            name: r.name,
        })
        .collect();
    let shell = Shell::new(site.name, me.name.clone())
        .site(site.host, site.origin)
        .ext_pages(crate::extensions::pages::menu_for(&|p| me.actor.can(p)))
        .at(Section::Media, "Collections")
        .crumbs(vec![
            Crumb::link("Media", Section::Media.href()),
            Crumb::link("Collections", BASE),
            Crumb::here(&c.name),
        ]);
    let page = WhoPage {
        shell,
        id: c.id.to_string(),
        name: c.name,
        roles,
        who: listed?.iter().map(WhoRow::from).collect(),
        q: extra.q,
        q_described: if !extra.error.is_empty() {
            "mw-q-error"
        } else if !extra.hint.is_empty() {
            "mw-q-hint"
        } else {
            ""
        },
        error: extra.error,
        hint: extra.hint,
        matches: extra.matches.iter().map(WhoRow::from).collect(),
        notice: extra.notice,
    };
    html(status, crate::timing::render(&page))
}

/// `GET /admin/media/collections/{id}/who`.
pub async fn page(State(s): State<AppState>, me: Me, Path(id): Path<Uuid>) -> PageResult {
    if !me.can(perm::SETTINGS_CHANGE) {
        return refuse();
    }
    let c = coll::get(&s.db, &me.actor, id).await?;
    let (mut roles, mut who) = (Vec::new(), Vec::new());
    for g in &c.can_add {
        match g {
            Grant::Role { id, .. } => roles.push(*id),
            Grant::Principal { id, .. } => who.push(*id),
        }
    }
    let none = Extra::default();
    draw(&s, &me, id, &roles, &who, none, StatusCode::OK).await
}

/// `POST /admin/media/collections/{id}/who`: Remove, Add, or Save who can add.
pub async fn save(
    State(s): State<AppState>,
    me: Me,
    Path(id): Path<Uuid>,
    body: String,
) -> PageResult {
    if !me.can(perm::SETTINGS_CHANGE) {
        return refuse();
    }
    let mut d = Draft::parse(&body);
    let mut extra = Extra::default();
    let mut status = StatusCode::OK;
    if let Some(gone) = d.remove {
        let named = coll::who(&s.db, &me.actor, &[gone]).await?;
        d.who.retain(|w| *w != gone);
        if let Some(w) = named.first() {
            extra.notice = format!("Took {} off the list. Save to keep this.", w.name);
        }
    } else if d.op == "save" {
        let input = coll::UpdateInput {
            name: None,
            can_add: Some(d.grants()),
        };
        return match coll::update(&s.db, &me.actor, id, input).await {
            Ok(c) => Ok(gate::see_other(&format!(
                "{BASE}?done=who&name={}#c-{}",
                enc(&c.name),
                c.id
            ))),
            Err(e) if e.status == StatusCode::UNPROCESSABLE_ENTITY => {
                extra.error = first_message(&e);
                draw(
                    &s,
                    &me,
                    id,
                    &d.roles,
                    &d.who,
                    extra,
                    StatusCode::UNPROCESSABLE_ENTITY,
                )
                .await
            }
            Err(e) => Err(e.into()),
        };
    } else {
        // Add (the button, or Enter in the search box).
        let picked = match d.pick {
            Some(p) => coll::who(&s.db, &me.actor, &[p]).await?,
            None => coll::find_who(&s.db, &me.actor, &d.q, &d.who, MATCHES + 1).await?,
        };
        let typed = d.q.split_whitespace().collect::<Vec<_>>().join(" ");
        match picked.as_slice() {
            [one] if !d.who.contains(&one.id) => {
                d.who.push(one.id);
                extra.notice = format!("Added {}. Save to keep this.", one.name);
            }
            [one] => extra.notice = format!("{} is already on the list.", one.name),
            [] if typed.is_empty() => {
                extra.error = "Type a name to search for.".into();
                status = StatusCode::UNPROCESSABLE_ENTITY;
            }
            [] => {
                extra.q = typed.clone();
                extra.error = format!("Nobody on this site is called {typed}. Check the spelling.");
                status = StatusCode::UNPROCESSABLE_ENTITY;
            }
            many => {
                if d.op == "add" && !d.asked.is_empty() {
                    // "Add the one chosen" with nobody chosen.
                    extra.error = "Choose one of these first.".into();
                    status = StatusCode::UNPROCESSABLE_ENTITY;
                } else if many.len() > MATCHES {
                    extra.hint = format!(
                        "More than {MATCHES} match. Type more of the name, or choose one of these."
                    );
                }
                extra.q = typed;
                extra.matches = many.iter().take(MATCHES).cloned().collect();
            }
        }
    }
    draw(&s, &me, id, &d.roles, &d.who, extra, status).await
}

fn first_message(e: &Problem) -> String {
    e.errors
        .first()
        .map_or(e.title.clone(), |x| x.message.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_form_reads_back() {
        let a = Uuid::now_v7();
        let b = Uuid::now_v7();
        let d = Draft::parse(&format!(
            "role={a}&who={b}&who={b}&who=nonsense&q=Dana+T&asked=Dana&pick={a}&remove={b}&op=add"
        ));
        assert_eq!(d.roles, vec![a]);
        assert_eq!(d.who, vec![b], "repeats and junk dropped");
        assert_eq!(d.q, "Dana T");
        assert_eq!(d.remove, Some(b));
        assert_eq!(d.pick, None, "a pick from an older search");
        assert_eq!(d.grants().len(), 2);
    }
}
