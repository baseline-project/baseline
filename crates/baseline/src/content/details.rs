//! An item's details: its own fields with no place in a section (a meeting's date, time and
//! place), as a list of names and values.
//!
//! They are drawn once on a page: where a Details section is, or, on a page without one, at
//! the end. A second Details section draws nothing, and so does one on an item with no field
//! filled in. Both places call [`Details::list`], the one place that builds the list.
//!
//! A section is drawn on its own in the inline editor, the preview, the forms' checks and the
//! public content API, which know the section and not its item: they say which item it is with
//! [`Details::scope`].

use super::dates::{self, DateFields};
use super::error::Result;
use super::html::escape;
use super::render::{heading_lang, render_value};
use super::schema::{ContentType, FieldDef, FieldKind, RefTarget};
use super::validate::Section;
use crate::listings::calendar;
use crate::theme::words;
use crate::timing;
use serde_json::{Map, Value};
use sqlx::PgConnection;
use std::collections::{BTreeSet, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

/// The section type's machine name.
pub const TYPE: &str = "details";

/// Whether a section type is Baseline's own Details, which has nothing but a heading, and not
/// one a site made with the name.
pub fn is_details(section_type: &str, fields: &[FieldDef]) -> bool {
    section_type == TYPE && fields.iter().all(|f| f.name == "heading")
}

/// The fields of an item that can be in its details: all but its title and summary, and terms,
/// which are for finding pages (there are no term pages to link them to).
fn shown(ct: &ContentType) -> impl Iterator<Item = &FieldDef> {
    ct.fields
        .iter()
        .filter(|f| f.name != "title" && f.name != "summary")
        .filter(|f| {
            !matches!(
                f.kind,
                FieldKind::Reference {
                    target: RefTarget::Term,
                    ..
                }
            )
        })
}

/// Whether an item of this type can have details: a Details section is offered only then.
pub fn has_any(ct: &ContentType) -> bool {
    shown(ct).next().is_some()
}

/// One item's own fields, and whether a page has drawn them yet.
pub struct Details {
    item: Uuid,
    ct: ContentType,
    values: Map<String, Value>,
    /// The site's default language, on a page in another: the fields' names are its words.
    names_lang: Option<String>,
    /// Sections with words in the page's language: a heading of any other is in the default.
    translated: HashSet<Uuid>,
    drawn: AtomicBool,
}

tokio::task_local! {
    static ITEM: Arc<Details>;
}

impl Details {
    pub fn new(item: Uuid, ct: ContentType, values: Map<String, Value>) -> Details {
        Details {
            item,
            ct,
            values,
            names_lang: None,
            translated: HashSet::new(),
            drawn: AtomicBool::new(false),
        }
    }

    /// For a page in another language than the site's `default`.
    pub fn translated(mut self, default: &str, sections: HashSet<Uuid>) -> Details {
        self.names_lang = Some(default.to_owned());
        self.translated = sections;
        self
    }

    /// Runs `f`, which draws this item's sections one at a time ([`section_alone`]).
    pub async fn scope<F: Future>(self, f: F) -> F::Output {
        ITEM.scope(Arc::new(self), f).await
    }

    /// The names and values of the filled fields, as the inside of the `<dl>`; empty when there
    /// are none.
    async fn list(
        &self,
        conn: &mut PgConnection,
        site: Uuid,
        deps: &mut BTreeSet<String>,
    ) -> Result<String> {
        let mut dl = String::new();
        let mut groups_done: Vec<&str> = Vec::new();
        let filled = |f: &&FieldDef| self.values.get(&f.name).is_some_and(|v| !v.is_null());
        for f in shown(&self.ct).filter(filled) {
            // An extension's field type: its parts drawn together by the extension.
            if let Some(g) = &f.group {
                if groups_done.contains(&g.field.as_str()) {
                    continue;
                }
                groups_done.push(&g.field);
                let (_, value, _) = crate::extensions::hooks::groups(&self.ct.fields, &self.values)
                    .into_iter()
                    .find(|(og, _, _)| og.field == g.field)
                    .unwrap_or_default();
                let v = crate::extensions::display_group(conn, site, self.item, g, &value, deps)
                    .await?;
                if !v.is_empty() {
                    dl.push_str(&format!("<dt>{}</dt><dd>{v}</dd>\n", escape(&g.label)));
                }
                continue;
            }
            let v = render_value(conn, site, f, &self.values[&f.name], deps).await?;
            if !v.is_empty() {
                dl.push_str(&format!("<dt>{}</dt><dd>{v}</dd>\n", escape(&f.label)));
            }
        }
        Ok(dl)
    }

    /// "Add to calendar", under the list: for what happens at a time (a meeting, and not a
    /// notice with the day it was posted). A link to the page's own address with `.ics` after it
    /// ([`super::ics`]), named by the page's title and the day.
    async fn add_to_calendar(
        &self,
        conn: &mut PgConnection,
        deps: &mut BTreeSet<String>,
    ) -> Result<String> {
        let Some(fields) = dates::of(&self.ct.fields).filter(DateFields::keeps_time) else {
            return Ok(String::new());
        };
        let row: Option<(String, String)> = timing::db(
            sqlx::query_as(
                "SELECT i.path, s.time_zone FROM content_item i JOIN site s ON s.id = i.site_id
                  WHERE i.id = $1",
            )
            .bind(self.item)
            .fetch_optional(conn),
        )
        .await?;
        let Some((path, zone)) = row else {
            return Ok(String::new());
        };
        let Some(when) = fields.read(&self.values, &crate::fmt::tz(&zone)) else {
            return Ok(String::new());
        };
        // Another time zone can be another day.
        deps.insert(calendar::SITE_KEY.to_owned());
        let path = crate::theme::page_lang().map_or(path.clone(), |p| p.localize(&path));
        let title = self.values.get("title").and_then(Value::as_str);
        let (w, lang) = words::current();
        let day = w.month_day(when.day);
        let a = calendar::add_link(&path, title.unwrap_or(""), &day, w, &lang);
        Ok(if a.is_empty() {
            a
        } else {
            format!("<p>{a}</p>\n")
        })
    }

    /// The list in its section, with `add` under it: `open` is what names it, and its heading if
    /// it has one.
    fn wrap(&self, open: (String, String), dl: &str, add: &str) -> String {
        if dl.is_empty() {
            return String::new();
        }
        let (named, h2) = open;
        // Field names are the site's own words, in its default language.
        let dl_lang = self
            .names_lang
            .as_ref()
            .map_or(String::new(), |l| format!(" lang=\"{l}\""));
        format!(
            "<section class=\"details\"{named}>\n{h2}<dl{dl_lang}>\n{dl}</dl>\n{add}</section>\n"
        )
    }

    /// Named by the theme's word, with no heading.
    fn unheaded() -> (String, String) {
        let (w, _) = words::current();
        (
            format!(" aria-label=\"{}\"", escape(w.details)),
            String::new(),
        )
    }

    /// Where a Details section is: the list, under the section's heading. Only the first one on
    /// a page draws.
    pub async fn section(
        &self,
        conn: &mut PgConnection,
        site: Uuid,
        s: &Section,
        deps: &mut BTreeSet<String>,
    ) -> Result<String> {
        if self.drawn.swap(true, Ordering::Relaxed) {
            return Ok(String::new());
        }
        let dl = self.list(conn, site, deps).await?;
        let add = self.add_to_calendar(conn, deps).await?;
        let open = match s.values.get("heading").and_then(Value::as_str) {
            Some(h) if !h.trim().is_empty() => {
                let lang = match &self.names_lang {
                    Some(l) if !self.translated.contains(&s.id) => format!(" lang=\"{l}\""),
                    _ => String::new(),
                };
                heading_lang(s.id, h, &lang)
            }
            _ => Details::unheaded(),
        };
        Ok(self.wrap(open, &dl, &add))
    }

    /// At the end of a page: the list, unless a Details section had it.
    pub async fn at_the_end(
        &self,
        conn: &mut PgConnection,
        site: Uuid,
        deps: &mut BTreeSet<String>,
    ) -> Result<String> {
        if self.drawn.swap(true, Ordering::Relaxed) {
            return Ok(String::new());
        }
        let dl = self.list(conn, site, deps).await?;
        let add = self.add_to_calendar(conn, deps).await?;
        Ok(self.wrap(Details::unheaded(), &dl, &add))
    }
}

/// A Details section drawn on its own: for the item [`Details::scope`] names, or nothing.
pub async fn section_alone(
    conn: &mut PgConnection,
    site: Uuid,
    s: &Section,
    deps: &mut BTreeSet<String>,
) -> Result<String> {
    match ITEM.try_with(Arc::clone) {
        Ok(d) => d.section(conn, site, s, deps).await,
        Err(_) => Ok(String::new()),
    }
}
