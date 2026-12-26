//! C09 edit as a form, with C16 accessibility problems inline, and C07 section settings.
//!
//! Every field is in one column, sections in order. Adding, moving and removing a section are
//! submit buttons in the same form (`op=up:2`), so whatever was typed is saved with the move.
//! Each save is a new revision through `items::save_draft`; nothing is saved when nothing
//! changed. "Send for review" and "Publish" save first, then check the saved revision with
//! baseline-a11y and refuse while problems remain (C16), then go through the transitions API.

use super::checks::{self, HEAD, RailCheck, Shown};
use super::form::{Posted, read_section, read_values};
use super::{
    AdminError, AdminResult, Editor, Site, fmt, icon_or, page_with, see_other, shell, site,
};
use crate::AppState;
use crate::content::Problem;
use crate::content::details::{self, Details};
use crate::content::items::{self, ItemView, SaveInput, TransitionInput};
use crate::content::schema::{ContentType, FieldDef, FieldKind, RefTarget, SectionType};
use crate::content::validate::{Section, SectionInput};
use crate::content::workflow::{Action, Status};
use crate::content::{steps, table, types};
use crate::listings::calendar::{self, Listable};
use askama::Template;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::Response;
use baseline_ui::{Choice, Crumb, Section as MenuSection, Shell};
use chrono::Utc;
use serde_json::{Map, Value};
use std::collections::HashMap;
use uuid::Uuid;

// --- Field widgets -------------------------------------------------------------------------

/// One field, ready for `fields.html`.
pub struct FieldView {
    pub id: String,
    pub name: String,
    pub label: String,
    pub help: String,
    pub error: String,
    /// `input`, `area`, `select`, `check` or `links`.
    pub widget: &'static str,
    pub itype: &'static str,
    pub value: String,
    pub checked: bool,
    pub options: Vec<Choice>,
    pub links: Vec<LinkRow>,
    pub rows: u32,
    pub mono: bool,
    /// Formatted text: the box grows with its content.
    pub grow: bool,
    pub step: String,
    /// `aria-describedby`: help and error ids.
    pub described: String,
    /// Media fields: the picker (M06), returning here with the chosen id. Set by `with_return`.
    pub pick_href: String,
    /// Media fields: the chosen file as people see it (never its id). Set by `fill_media`.
    pub media_name: String,
    pub media_thumb: String,
    pub media_alt: String,
    /// Term fields: every term that may be chosen, by name (`terms` widget). Set by `fill_terms`.
    pub terms: Vec<TermBox>,
    /// The first part of an extension's field type opens its fieldset, with this legend
    /// ("Place"); the last closes it (`crate::extensions`).
    pub group_start: String,
    pub group_end: bool,
    /// Extra class on the field's wrapper: ` fld-wide` for a part that takes the whole row.
    pub cell: &'static str,
}

/// One term as a checkbox (or radio, for a one-term field) on C09.
pub struct TermBox {
    pub id: String,
    pub value: String,
    pub name: String,
    pub indent: usize,
    pub checked: bool,
}

pub struct LinkRow {
    pub n: usize,
    pub url_name: String,
    pub url_id: String,
    pub url: String,
    pub title_name: String,
    pub title_id: String,
    pub title: String,
}

fn html_id(name: &str) -> String {
    format!("f-{}", name.replace('.', "-"))
}

fn text_of(v: Option<&Value>) -> String {
    match v {
        Some(Value::String(s)) => s.clone(),
        // A whole number reads back as typed: 85, not 85.0.
        Some(Value::Number(n)) => match n.as_f64() {
            Some(f) if n.is_f64() && f.fract() == 0.0 && f.abs() < 1e15 => (f as i64).to_string(),
            _ => n.to_string(),
        },
        Some(Value::Bool(b)) => b.to_string(),
        _ => String::new(),
    }
}

fn link_of(v: Option<&Value>) -> (String, String) {
    let get = |k: &str| {
        v.and_then(|v| v.get(k))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    (get("url"), get("title"))
}

/// The media picker (M06) for the form field `name`: images only when the field is named
/// like one. `with_return` adds where to come back to.
fn pick_href(name: &str, field: &str) -> String {
    let kind = if field.contains("image") || field.contains("photo") || field.contains("picture") {
        "&kind=image"
    } else {
        ""
    };
    format!("/admin/media/picker?field={}{kind}", super::fmt::q(name))
}

/// Names, thumbnails and alt text for the files media fields point at (one query).
pub async fn fill_media<'a>(
    db: &sqlx::PgPool,
    fields: impl IntoIterator<Item = &'a mut FieldView>,
) -> Result<(), Problem> {
    let mut fields: Vec<&mut FieldView> = fields
        .into_iter()
        .filter(|f| f.widget == "media" && !f.value.is_empty())
        .collect();
    let ids: Vec<Uuid> = fields
        .iter()
        .filter_map(|f| Uuid::parse_str(&f.value).ok())
        .collect();
    if ids.is_empty() {
        return Ok(());
    }
    let rows: Vec<crate::media::Media> = crate::timing::db(
        sqlx::query_as(&format!(
            "SELECT {} FROM media WHERE id = ANY($1) AND site_id = COALESCE($2::uuid, site_only())",
            crate::media::COLUMNS
        ))
        .bind(&ids)
        .bind(crate::sites::current())
        .fetch_all(db),
    )
    .await?;
    for f in fields.iter_mut() {
        match rows.iter().find(|m| m.id.to_string() == f.value) {
            Some(m) => {
                f.media_name = m.filename.clone();
                f.media_thumb = crate::media::html::thumb(m).map_or(String::new(), |d| d.url());
                f.media_alt = if m.decorative {
                    "Decorative: no description needed".into()
                } else if m.alt_text.trim().is_empty() {
                    String::new()
                } else {
                    m.alt_text.clone()
                };
            }
            None => f.media_name = "This file was deleted".into(),
        }
    }
    Ok(())
}

/// Point every media field's picker back at `to` (this page).
pub fn with_return<'a>(fields: impl IntoIterator<Item = &'a mut FieldView>, to: &str) {
    for f in fields {
        if !f.pick_href.is_empty() && !f.pick_href.contains("&return_to=") {
            f.pick_href.push_str(&format!(
                "&return_to={}",
                super::fmt::q(&format!("{to}#{}", f.id))
            ));
        }
    }
}

/// `?pick=<form name>&media=<id>`, from the picker: the field to fill and the chosen id.
fn picked(q: &str) -> Option<(String, Uuid)> {
    let p = super::form::pairs(q);
    let get = |k: &str| p.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.clone());
    Some((get("pick")?, Uuid::parse_str(&get("media")?).ok()?))
}

/// Put a chosen media id into a field's values (added to the list for a many-valued field).
fn put_pick(values: &mut Map<String, Value>, defs: &[FieldDef], field: &str, id: Uuid) -> bool {
    let Some(def) = defs.iter().find(|d| d.name == field) else {
        return false;
    };
    let is_media = matches!(
        def.kind,
        FieldKind::Media
            | FieldKind::Reference {
                target: RefTarget::Media,
                ..
            }
    );
    if !is_media {
        return false;
    }
    let v = Value::String(id.to_string());
    if def.cardinality == 1 {
        values.insert(field.to_string(), v);
    } else {
        let list = values
            .entry(field.to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        match list {
            Value::Array(a) => {
                if !a.contains(&v) {
                    a.push(v);
                }
            }
            other => *other = Value::Array(vec![v]),
        }
    }
    true
}

/// A widget for one field definition and its current value.
pub fn field_view(
    f: &FieldDef,
    value: Option<&Value>,
    prefix: &str,
    errors: &HashMap<String, String>,
) -> FieldView {
    let name = format!("{prefix}{}", f.name);
    let id = html_id(&name);
    let error = errors.get(&name).cloned().unwrap_or_default();
    let many = f.cardinality != 1;
    let mut help = f.help.clone();
    let add_help = |help: &mut String, more: &str| {
        if help.is_empty() {
            *help = more.to_string();
        } else if !help.contains(more) {
            help.push(' ');
            help.push_str(more);
        }
    };
    let mut v = FieldView {
        id: id.clone(),
        name: name.clone(),
        label: f.label.clone(),
        help: String::new(),
        error,
        widget: "input",
        itype: "text",
        value: String::new(),
        checked: false,
        options: Vec::new(),
        links: Vec::new(),
        rows: 3,
        mono: false,
        grow: false,
        step: String::new(),
        described: String::new(),
        pick_href: String::new(),
        media_name: String::new(),
        media_thumb: String::new(),
        media_alt: String::new(),
        terms: Vec::new(),
        group_start: String::new(),
        group_end: false,
        cell: "",
    };
    // A part of an extension's field type: labelled by its own name inside the group's
    // fieldset; numbers sit two to a row on wide screens.
    if let Some(g) = &f.group {
        v.label = f
            .label
            .strip_prefix(&format!("{}: ", g.label))
            .unwrap_or(&f.label)
            .to_owned();
        if !matches!(f.kind, FieldKind::Number { .. }) {
            v.cell = " fld-wide";
        }
    }
    match &f.kind {
        FieldKind::Link => {
            v.widget = "links";
            let mut list: Vec<(String, String)> = match value {
                Some(Value::Array(a)) => a.iter().map(|x| link_of(Some(x))).collect(),
                Some(x) if !many => vec![link_of(Some(x))],
                _ => Vec::new(),
            };
            let room = if many {
                f.cardinality == 0 || (list.len() as u32) < f.cardinality
            } else {
                list.is_empty()
            };
            if room {
                list.push((String::new(), String::new()));
            }
            v.links = list
                .into_iter()
                .enumerate()
                .map(|(n, (url, title))| {
                    let at = if many {
                        format!("{name}.{n}")
                    } else {
                        name.clone()
                    };
                    LinkRow {
                        n: n + 1,
                        url_id: html_id(&format!("{at}.url")),
                        url_name: format!("{at}.url"),
                        url,
                        title_id: html_id(&format!("{at}.title")),
                        title_name: format!("{at}.title"),
                        title,
                    }
                })
                .collect();
            if many {
                add_help(
                    &mut help,
                    "Leave the last row empty if you need no more links.",
                );
            }
        }
        kind if many => {
            v.widget = "area";
            v.value = match value {
                Some(Value::Array(a)) => a
                    .iter()
                    .map(|x| text_of(Some(x)))
                    .collect::<Vec<_>>()
                    .join("\n"),
                other => text_of(other),
            };
            v.rows = (v
                .value
                .lines()
                .map(|l| l.chars().count() as u32 / 30 + 1)
                .sum::<u32>()
                + 1)
            .clamp(3, 40);
            v.mono = matches!(kind, FieldKind::Reference { .. } | FieldKind::Media);
            if matches!(kind, FieldKind::Media) {
                v.pick_href = pick_href(&name, &f.name);
            }
            // Unless the field's own words already say what a line is.
            if !help.contains("line") {
                add_help(&mut help, "One per line.");
            }
        }
        FieldKind::Text { max_length, .. } => {
            v.value = text_of(value);
            if max_length.is_none_or(|m| m > 200) {
                v.widget = "area";
                v.rows = 3;
            }
        }
        FieldKind::FormattedText { .. } => {
            v.widget = "area";
            v.value = crate::content::plain::to_text(&text_of(value));
            v.grow = true;
            // One row per line, plus wrapped lines at about 60 characters; CSS field-sizing
            // grows it further where browsers support it.
            v.rows = (v
                .value
                .lines()
                .map(|l| l.chars().count() as u32 / 60 + 1)
                .sum::<u32>()
                + 1)
            .clamp(4, 40);
            add_help(
                &mut help,
                "Leave a blank line between paragraphs. Start a line with ## for a heading \
                 (## is level 2, ### level 3), - for a list item or 1. for a numbered one. \
                 **Bold**, _italic_.\nLinks: [the words](/the-address)",
            );
        }
        FieldKind::Number {
            decimals, min, max, ..
        } => {
            v.itype = "number";
            v.value = text_of(value);
            v.step = if *decimals == 0 {
                "1".into()
            } else {
                format!(
                    "0.{}1",
                    "0".repeat(usize::from(*decimals).saturating_sub(1))
                )
            };
            if let (Some(a), Some(b)) = (min, max) {
                add_help(&mut help, &format!("From {a} to {b}."));
            }
        }
        FieldKind::Boolean => {
            v.widget = "check";
            v.checked = value.and_then(Value::as_bool).unwrap_or(false);
        }
        FieldKind::Date { with_time } => {
            let raw = text_of(value);
            if *with_time {
                v.itype = "datetime-local";
                v.value = raw.chars().take(16).collect();
                add_help(&mut help, "Times are UTC.");
            } else {
                v.itype = "date";
                v.value = raw;
            }
        }
        FieldKind::Email => {
            v.itype = "email";
            v.value = text_of(value);
        }
        FieldKind::Reference { target, .. } => {
            v.mono = true;
            v.value = text_of(value);
            if *target == RefTarget::Media && !many {
                v.pick_href = pick_href(&name, &f.name);
            }
            let what = match target {
                RefTarget::Content => "item",
                RefTarget::Term => "term",
                RefTarget::Media => "media item",
            };
            add_help(&mut help, &format!("The {what}'s id."));
        }
        FieldKind::Media => {
            v.widget = "media";
            v.value = text_of(value);
            v.pick_href = pick_href(&name, &f.name);
        }
        FieldKind::List { options } => {
            v.widget = "select";
            let current = text_of(value);
            if !f.required || current.is_empty() {
                v.options
                    .push(Choice::new("", "None", "", current.is_empty()));
            }
            v.options.extend(
                options
                    .iter()
                    .map(|o| Choice::new(&o.value, &o.label, "", o.value == current)),
            );
        }
    }
    if f.required && !matches!(f.kind, FieldKind::Boolean) {
        v.label = format!("{} (required)", f.label);
    }
    let mut d = Vec::new();
    if !help.is_empty() {
        d.push(format!("{id}-help"));
    }
    if !v.error.is_empty() {
        d.push(format!("{id}-error"));
    }
    v.described = d.join(" ");
    v.help = help;
    v
}

/// A section's fields. The rows of a table get room to paste into, and a line that says what
/// they come to; steps are shown a line each, with the lines under a title indented.
fn section_fields(
    section_type: &str,
    defs: &[FieldDef],
    values: &Map<String, Value>,
    prefix: &str,
    errors: &HashMap<String, String>,
) -> Vec<FieldView> {
    let mut out: Vec<FieldView> = defs
        .iter()
        .map(|f| field_view(f, values.get(&f.name), prefix, errors))
        .collect();
    if table::is_table(section_type, defs) {
        let name = format!("{prefix}{}", table::ROWS);
        if let Some(v) = out.iter_mut().find(|v| v.name == name) {
            v.rows = v.rows.max(8);
            if !v.value.trim().is_empty() {
                v.help.push_str(&format!("\nNow: {}.", table::note(values)));
            }
        }
    }
    if steps::is_steps(section_type, defs) {
        let name = format!("{prefix}{}", steps::FIELD);
        if let Some(v) = out.iter_mut().find(|v| v.name == name) {
            v.value = steps::to_box(values.get(steps::FIELD));
            v.help = "One step per line, in order. For a step with a title, put the title on its \
                      line and the text under it, starting with a space."
                .into();
        }
    }
    out
}

/// The item's title field, and the rest.
pub fn field_views(
    defs: &[FieldDef],
    values: &Map<String, Value>,
    prefix: &str,
    errors: &HashMap<String, String>,
    _sections: bool,
) -> (FieldView, Vec<FieldView>) {
    let mut title = None;
    let mut rest: Vec<FieldView> = Vec::new();
    for (i, f) in defs.iter().enumerate() {
        let mut v = field_view(f, values.get(&f.name), prefix, errors);
        if let Some(g) = &f.group {
            let same = |o: Option<&FieldDef>| {
                o.and_then(|o| o.group.as_ref())
                    .is_some_and(|og| og.field == g.field)
            };
            if !same(i.checked_sub(1).and_then(|j| defs.get(j))) {
                v.group_start = g.label.clone();
            }
            v.group_end = !same(defs.get(i + 1));
        }
        if f.name == "title" && title.is_none() {
            title = Some(v);
        } else {
            rest.push(v);
        }
    }
    let title = title.unwrap_or_else(|| {
        let def: FieldDef = serde_json::from_value(serde_json::json!({
            "name": "title", "label": "Title", "kind": "text", "required": true, "max_length": 200
        }))
        .expect("title field");
        field_view(&def, values.get("title"), prefix, errors)
    });
    (title, rest)
}

/// The Listing section's choices that depend on what it lists. "Show as" is List or Calendar,
/// for one content type with a date field; left empty it is a list. "Let visitors narrow it by"
/// is one of the type's fields with a set of values, for a list.
fn listing_fields(fields: &mut Vec<FieldView>, listable: &Listable, values: &Map<String, Value>) {
    let of = listable.of(values);
    let calendar = of.is_some_and(|t| t.calendar) && calendar::wanted(values);
    let by = values.get("filter").and_then(Value::as_str).unwrap_or("");
    fields.retain_mut(|f| match f.name.rsplit('.').next() {
        Some("display") => {
            f.options = vec![
                Choice::new("", "List", "", !calendar),
                Choice::new("calendar", "Calendar", "", calendar),
            ];
            of.is_some_and(|t| t.calendar)
        }
        Some("filter") => {
            let Some(t) = of.filter(|t| !t.filters.is_empty() && !calendar) else {
                return false;
            };
            f.widget = "select";
            f.options = vec![Choice::new("", "None", "", by.is_empty())];
            f.options.extend(
                t.filters
                    .iter()
                    .map(|(name, label)| Choice::new(name, label, "", name == by)),
            );
            true
        }
        Some("first_only") => !calendar,
        _ => true,
    });
}

/// Term fields get the terms by name, as checkboxes (radios for a one-term field), never ids.
/// One query for the site's terms; each field keeps to its own vocabularies.
pub async fn fill_terms(
    db: &sqlx::PgPool,
    site: Uuid,
    defs: &[FieldDef],
    views: &mut [FieldView],
    values: &Map<String, Value>,
) -> Result<(), Problem> {
    let wanted: Vec<&FieldDef> = defs
        .iter()
        .filter(|f| {
            matches!(
                f.kind,
                FieldKind::Reference {
                    target: RefTarget::Term,
                    ..
                }
            )
        })
        .collect();
    if wanted.is_empty() {
        return Ok(());
    }
    let rows: Vec<(Uuid, Option<Uuid>, String, String)> = crate::timing::db(
        sqlx::query_as(
            "SELECT t.id, t.parent_id, t.name, v.machine_name
               FROM term t JOIN vocabulary v ON v.id = t.vocabulary_id
              WHERE v.site_id = $1
              ORDER BY v.label, t.weight, t.name",
        )
        .bind(site)
        .fetch_all(db),
    )
    .await?;
    for f in wanted {
        let FieldKind::Reference { vocabularies, .. } = &f.kind else {
            continue;
        };
        let suffix = format!(".{}", f.name);
        let Some(view) = views.iter_mut().find(|v| v.name.ends_with(&suffix)) else {
            continue;
        };
        let chosen: Vec<String> = match values.get(&f.name) {
            Some(Value::Array(a)) => a
                .iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect(),
            Some(Value::String(s)) => vec![s.clone()],
            _ => Vec::new(),
        };
        let mine: Vec<&(Uuid, Option<Uuid>, String, String)> = rows
            .iter()
            .filter(|r| vocabularies.is_empty() || vocabularies.contains(&r.3))
            .collect();
        let many = f.cardinality != 1;
        let mut boxes = Vec::new();
        if !many {
            boxes.push(TermBox {
                id: format!("{}-none", view.id),
                value: String::new(),
                name: "None".into(),
                indent: 0,
                checked: chosen.is_empty(),
            });
        }
        for (i, (r, depth)) in crate::taxonomy::order_tree(mine, |r| r.0, |r| r.1)
            .into_iter()
            .enumerate()
        {
            let value = r.0.to_string();
            boxes.push(TermBox {
                id: format!("{}-{i}", view.id),
                checked: chosen.contains(&value),
                value,
                name: r.2.clone(),
                indent: depth,
            });
        }
        view.widget = "terms";
        view.itype = if many { "checkbox" } else { "radio" };
        view.mono = false;
        view.terms = boxes;
        view.help = f.help.clone();
        let mut d = Vec::new();
        if !view.help.is_empty() {
            d.push(format!("{}-help", view.id));
        }
        if !view.error.is_empty() {
            d.push(format!("{}-error", view.id));
        }
        view.described = d.join(" ");
    }
    Ok(())
}

/// Problem paths from validation (`values.title`, `sections[2].values.steps[0]`) as form names
/// (`v.title`, `s.2.steps`); problems with a section itself are under `s.2`.
pub fn error_map(p: &Problem) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for e in &p.errors {
        let key = if let Some(rest) = e.path.strip_prefix("values.") {
            format!("v.{}", field_part(rest))
        } else if let Some(rest) = e.path.strip_prefix("sections[") {
            let (i, rest) = rest.split_once(']').unwrap_or((rest, ""));
            match rest.strip_prefix(".values.") {
                Some(f) => format!("s.{i}.{}", field_part(f)),
                None => format!("s.{i}"),
            }
        } else {
            e.path.clone()
        };
        out.entry(key).or_insert_with(|| e.message.clone());
    }
    out
}

fn field_part(s: &str) -> &str {
    s.split(['[', '.']).next().unwrap_or(s)
}

// --- The form's contents ---------------------------------------------------------------------

/// What the form holds: saved, or as posted.
struct Draft {
    values: Map<String, Value>,
    sections: Vec<SectionInput>,
}

impl Draft {
    fn from_saved(item: &ItemView) -> Result<Draft, Problem> {
        let values: Map<String, Value> =
            serde_json::from_value(item.latest_revision.values.clone())?;
        let sections: Vec<Section> = serde_json::from_value(item.latest_revision.sections.clone())?;
        Ok(Draft {
            values,
            sections: sections
                .into_iter()
                .map(|s| SectionInput {
                    id: Some(s.id),
                    section_type: s.section_type,
                    values: s.values,
                })
                .collect(),
        })
    }

    fn from_post(p: &Posted, ct: &ContentType, sts: &HashMap<String, SectionType>) -> Draft {
        let values = read_values(p, "v.", &ct.fields);
        let mut sections = Vec::new();
        for i in 0..500 {
            let Some(t) = p.get(&format!("s.{i}.type")) else {
                break;
            };
            let id = Uuid::parse_str(p.str(&format!("s.{i}.id"))).ok();
            let values = sts
                .get(t)
                .map(|st| read_section(p, &format!("s.{i}."), t, &st.fields))
                .unwrap_or_default();
            sections.push(SectionInput {
                id,
                section_type: t.to_string(),
                values,
            });
        }
        Draft { values, sections }
    }

    fn same_as(&self, saved: &Draft) -> bool {
        fn clean(m: &Map<String, Value>) -> Map<String, Value> {
            m.iter()
                .filter(|(_, v)| !v.is_null() && *v != &Value::Bool(false))
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        }
        clean(&self.values) == clean(&saved.values)
            && self.sections.len() == saved.sections.len()
            && self.sections.iter().zip(&saved.sections).all(|(a, b)| {
                a.id == b.id
                    && a.section_type == b.section_type
                    && clean(&a.values) == clean(&b.values)
            })
    }
}

// --- The page ------------------------------------------------------------------------------

pub struct SectionView {
    pub idx: usize,
    pub id: String,
    pub anchor: String,
    pub type_name: String,
    pub label: String,
    pub icon: String,
    pub note: String,
    pub fields: Vec<FieldView>,
    pub first: bool,
    pub last: bool,
    pub error: String,
    pub problems: Vec<Shown>,
    pub first_problem: String,
    pub settings_href: String,
}

pub struct AddType {
    pub value: String,
    pub label: String,
    pub icon: String,
    pub description: String,
}

pub struct StripLink {
    pub href: String,
    pub label: String,
}

pub struct RevLine {
    pub number: i32,
    pub who: String,
    /// An agent wrote it: drawn with the bot mark.
    pub agent: bool,
    pub when: String,
    pub published: bool,
}

pub struct Notice {
    pub kind: &'static str,
    pub text: String,
}

#[derive(Template)]
#[template(path = "admin/content/edit.html")]
struct EditPage {
    shell: Shell,
    action: String,
    base: String,
    title: FieldView,
    fields: Vec<FieldView>,
    head_problems: Vec<Shown>,
    sections: Vec<SectionView>,
    add_types: Vec<AddType>,
    status: &'static str,
    status_label: String,
    /// The day of a live page's update, after the words (`fmt::status_day`).
    status_day: String,
    status_note: String,
    can_save: bool,
    can_submit: bool,
    can_publish: bool,
    can_unarchive: bool,
    trashed: bool,
    problems: usize,
    /// The title box's rows before CSS sizes it to the words (about 18 characters a row at
    /// 36px on a phone).
    title_rows: usize,
    fix_words: String,
    strip: Vec<StripLink>,
    rail_checks: Vec<RailCheck>,
    path: String,
    live_href: String,
    scheduled: String,
    revisions: Vec<RevLine>,
    revisions_href: String,
    settings_href: String,
    /// C13, for a site with more than one language.
    translate_href: String,
    preview_href: String,
    notice: Option<Notice>,
    /// A refused save: the summary at the top, each problem linked to its field.
    errors: baseline_ui::FormErrors,
}

/// The kit's error summary for an editor form: every field with a message, by its label and
/// linked to it, then problems with a whole section; `form_error` alone when nothing is placed.
pub fn summary<'a>(
    form_error: &str,
    views: impl Iterator<Item = &'a FieldView>,
    sections: &[(String, String, String)],
) -> baseline_ui::FormErrors {
    let mut out = baseline_ui::FormErrors::new();
    if form_error.is_empty() {
        return out;
    }
    for v in views.filter(|v| !v.error.is_empty()) {
        let label = v.label.trim_end_matches(" (required)");
        if v.error.starts_with(label) {
            out.add(&v.id, v.error.clone());
        } else {
            out.add(&v.id, format!("{label}: {}", v.error));
        }
    }
    for (anchor, label, error) in sections {
        if !error.is_empty() {
            out.add(anchor, format!("{label}: {error}"));
        }
    }
    if !out.any() {
        out.add(
            "",
            form_error
                .trim_start_matches("Nothing was saved. ")
                .to_owned(),
        );
    }
    out.finish()
}

/// Everything about the saved item the page needs.
struct Loaded {
    site: Site,
    item: ItemView,
    ct: ContentType,
    sts: HashMap<String, SectionType>,
}

async fn load(s: &AppState, me: &Editor, id: Uuid) -> AdminResult<Loaded> {
    let (site, item, sts) = tokio::try_join!(
        async { site(&s.db).await },
        async {
            let mut c = s.db.acquire().await.map_err(Problem::from)?;
            Ok::<_, AdminError>(super::get_here(&mut c, &me.actor, id).await?)
        },
        async {
            let mut c = s.db.acquire().await.map_err(Problem::from)?;
            Ok::<_, AdminError>(types::section_types(&mut c).await?)
        },
    )?;
    let mut c = s.db.acquire().await?;
    let ct = types::content_type(&mut c, &item.type_name)
        .await?
        .ok_or_else(|| Problem::not_found("Content type"))?;
    Ok(Loaded {
        site,
        item,
        ct,
        sts,
    })
}

/// The saved revision, checked: (report, section ids in order, the HTML of each).
async fn check_saved(
    s: &AppState,
    l: &Loaded,
) -> AdminResult<(baseline_a11y::Report, HashMap<Uuid, String>)> {
    let d = Draft::from_saved(&l.item)?;
    let sections: Vec<Section> = d
        .sections
        .into_iter()
        .filter_map(|x| {
            x.id.map(|id| Section {
                id,
                section_type: x.section_type,
                values: x.values,
            })
        })
        .collect();
    let mut c = s.db.acquire().await?;
    let (html, each) = Details::new(l.item.id, l.ct.clone(), d.values.clone())
        .scope(checks::render_sections(
            &mut c,
            l.item.site_id,
            &l.item.latest_revision.title,
            &d.values,
            &sections,
            &l.sts,
        ))
        .await?;
    Ok((checks::check_sections(&html), each))
}

/// How many accessibility problems the saved revision has (C16). Send for review and Publish
/// here wait until there are none; so does a move that publishes from the review queue (C14).
pub(super) async fn problems(s: &AppState, me: &Editor, id: Uuid) -> AdminResult<usize> {
    let l = load(s, me, id).await?;
    let (report, _) = check_saved(s, &l).await?;
    Ok(report.problems().count())
}

fn section_note(s: &SectionInput) -> String {
    let v = &s.values;
    let count = |k: &str| v.get(k).and_then(Value::as_array).map_or(0, Vec::len) as i64;
    match s.section_type.as_str() {
        "page_head" => "Title, summary".into(),
        "text" => {
            let body = v.get("body").and_then(Value::as_str).unwrap_or("");
            fmt::count(
                body.matches("<p>").count() as i64,
                "paragraph",
                "paragraphs",
            )
        }
        "steps" => fmt::count(count("steps"), "step", "steps"),
        table::TYPE if v.contains_key(table::ROWS) => table::note(v),
        "related_links" => fmt::count(count("links"), "link", "links"),
        "disclosure" => v
            .get("heading")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        "contact" | "callout" => v
            .get("name")
            .or_else(|| v.get("heading"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        "listing" => v
            .get("heading")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        _ => String::new(),
    }
}

fn anchor(s: &SectionInput, i: usize) -> String {
    match s.id {
        Some(id) => format!("s-{id}"),
        None => format!("s-new-{i}"),
    }
}

async fn draw(
    s: &AppState,
    me: &Editor,
    l: &Loaded,
    draft: Option<(Draft, HashMap<String, String>, String)>,
    notice: Option<Notice>,
) -> AdminResult<EditPage> {
    let now = Utc::now();
    let item = &l.item;
    let (report, _) = check_saved(s, l).await?;
    let revs = items::revisions(&s.db, &me.actor, item.id).await?;
    let mut ids: Vec<Uuid> = revs.iter().take(3).map(|r| r.author_id).collect();
    ids.sort();
    ids.dedup();
    let names = fmt::Names::load(&s.db, &ids).await?;

    let (d, errors, form_error) = match draft {
        Some(x) => x,
        None => (Draft::from_saved(item)?, HashMap::new(), String::new()),
    };
    let (mut title, mut fields) = field_views(&l.ct.fields, &d.values, "v.", &errors, true);
    fill_terms(&s.db, item.site_id, &l.ct.fields, &mut fields, &d.values).await?;
    let title_rows = (title.value.chars().count() / 18 + 1).clamp(1, 8);

    let head_id = d
        .sections
        .iter()
        .find(|x| x.section_type == "page_head")
        .and_then(|x| x.id)
        .map_or(HEAD.to_string(), |id| id.to_string());
    let shown = |sid: &str| -> Vec<Shown> {
        report
            .for_section(sid)
            .filter(|i| i.severity != baseline_a11y::Severity::Notice)
            .map(Shown::from)
            .collect()
    };
    let n = d.sections.len();
    let mut sections: Vec<SectionView> = d
        .sections
        .iter()
        .enumerate()
        .map(|(i, x)| {
            let st = l.sts.get(&x.section_type);
            let prefix = format!("s.{i}.");
            let problems = if x.section_type == "page_head" {
                Vec::new()
            } else {
                x.id.map_or(Vec::new(), |id| shown(&id.to_string()))
            };
            SectionView {
                idx: i,
                id: x.id.map_or(String::new(), |u| u.to_string()),
                anchor: anchor(x, i),
                type_name: x.section_type.clone(),
                label: st.map_or(x.section_type.clone(), |t| t.label.clone()),
                icon: icon_or(st.map_or("", |t| t.icon.as_str()), "layout-template"),
                note: section_note(x),
                fields: st.map_or(Vec::new(), |t| {
                    section_fields(&x.section_type, &t.fields, &x.values, &prefix, &errors)
                }),
                first: i == 0,
                last: i + 1 == n,
                error: errors.get(&format!("s.{i}")).cloned().unwrap_or_default(),
                problems: problems.clone(),
                first_problem: problems.first().map_or(String::new(), |p| p.title.clone()),
                settings_href: x.id.map_or(String::new(), |id| {
                    format!("/admin/content/{}/sections/{id}", item.id)
                }),
            }
        })
        .collect();

    for (sv, x) in sections.iter_mut().zip(&d.sections) {
        if let Some(t) = l.sts.get(&x.section_type) {
            fill_terms(&s.db, item.site_id, &t.fields, &mut sv.fields, &x.values).await?;
        }
    }
    if d.sections.iter().any(|x| x.section_type == "listing") {
        let mut c = s.db.acquire().await?;
        let listable = calendar::listable(&mut c, item.site_id).await?;
        for (sv, x) in sections.iter_mut().zip(&d.sections) {
            if x.section_type == "listing" {
                listing_fields(&mut sv.fields, &listable, &x.values);
            }
        }
    }

    // The strip under the band: every problem, linked to where it is.
    let mut strip = Vec::new();
    for issue in report.problems() {
        let sid = issue
            .location
            .as_ref()
            .and_then(|loc| loc.section.clone())
            .unwrap_or_default();
        let (label, href) = match sections.iter().find(|x| x.id == sid) {
            Some(x) if x.type_name != "page_head" => {
                (x.label.clone(), format!("#a11y-{}", x.anchor))
            }
            _ => ("Title and summary".to_string(), "#a11y-head".to_string()),
        };
        strip.push(StripLink {
            href,
            label: format!("{label}: {}", lower_first(&issue.title)),
        });
    }
    let problems = strip.len();
    let fix_words = match problems {
        0 => String::new(),
        1 => "Fix it to send for review.".into(),
        2 => "Fix both to send for review.".into(),
        n => format!("Fix all {n} to send for review."),
    };

    let mut add_types: Vec<AddType> =
        l.ct.allowed_section_types
            .iter()
            .filter_map(|t| l.sts.get(t))
            .filter(|t| t.machine_name != "page_head")
            .filter(|t| !details::is_details(&t.machine_name, &t.fields) || details::has_any(&l.ct))
            .map(|t| AddType {
                value: format!("add:{}", t.machine_name),
                label: t.label.clone(),
                icon: icon_or(&t.icon, "layout-template"),
                description: t.description.clone(),
            })
            .collect();
    add_types.sort_by(|a, b| a.label.cmp(&b.label));

    let status = Status::parse(&item.status).unwrap_or(Status::Draft);
    let allowed = &item.allowed_actions;
    let latest = item.latest_revision.number;
    let status_note = match &item.published_revision {
        Some(p) if p.number == latest => format!("Visitors see revision {latest}, the latest."),
        Some(p) => format!(
            "Visitors still see revision {}. Your changes are saved as revision {latest}.",
            p.number
        ),
        None => format!("Not published yet. Your changes are saved as revision {latest}."),
    };
    let status_note = match status {
        Status::Draft | Status::InReview => {
            let mut c = s.db.acquire().await?;
            let missed = items::missed_note(&mut c, item.id, &item.title).await?;
            format!("{missed} {status_note}").trim_start().to_owned()
        }
        _ => status_note,
    };
    let scheduled = match &item.scheduled {
        Some(sc) => {
            let at = sc.publish_at;
            format!(
                "Publishes {}, {} {}.",
                fmt::day(at, now),
                fmt::clock(at),
                fmt::tz_words(&l.site.time_zone)
            )
        }
        None => "Not scheduled.".into(),
    };
    let revisions = revs
        .iter()
        .take(3)
        .map(|r| RevLine {
            number: r.number,
            who: names.name(r.author_id),
            agent: names.agent(r.author_id),
            when: fmt::ago(r.created_at, now),
            published: r.was_published,
        })
        .collect();
    let mut sh = shell(&l.site, me, MenuSection::Content, "All content");
    sh = sh.crumbs(vec![
        Crumb::link("Content", "/admin/content"),
        Crumb::link("All content", "/admin/content"),
        Crumb::here(if item.title.trim().is_empty() {
            "Untitled".to_string()
        } else {
            item.title.clone()
        }),
    ]);
    let here = format!("/admin/content/{}", item.id);
    with_return(std::iter::once(&mut title), &here);
    with_return(fields.iter_mut(), &here);
    for x in sections.iter_mut() {
        with_return(x.fields.iter_mut(), &here);
    }
    fill_media(
        &s.db,
        fields
            .iter_mut()
            .chain(sections.iter_mut().flat_map(|x| x.fields.iter_mut())),
    )
    .await?;
    let errors = summary(
        &form_error,
        std::iter::once(&title)
            .chain(fields.iter())
            .chain(sections.iter().flat_map(|s| s.fields.iter())),
        &sections
            .iter()
            .map(|s| (s.anchor.clone(), s.label.clone(), s.error.clone()))
            .collect::<Vec<_>>(),
    );
    Ok(EditPage {
        shell: sh,
        action: format!("/admin/content/{}", item.id),
        base: item.latest_revision.id.to_string(),
        title,
        fields,
        head_problems: shown(&head_id),
        sections,
        add_types,
        status: item.shown_status(false).0,
        status_label: item.shown_status(false).1,
        status_day: item.status_day(),
        status_note,
        can_save: item.trashed_at.is_none()
            && status.after_save().is_some()
            && me.can(crate::permissions::CONTENT_EDIT),
        can_submit: allowed.contains(&Action::Submit) && me.can(crate::permissions::CONTENT_EDIT),
        can_publish: allowed.contains(&Action::Publish)
            && me.can(crate::permissions::CONTENT_PUBLISH),
        can_unarchive: allowed.contains(&Action::Unarchive)
            && me.can(crate::permissions::CONTENT_EDIT),
        trashed: item.trashed_at.is_some(),
        problems,
        title_rows,
        fix_words,
        strip,
        rail_checks: checks::rail(&report),
        path: item.path.clone(),
        live_href: if item.published_revision.is_some() && item.trashed_at.is_none() {
            item.path.clone()
        } else {
            String::new()
        },
        scheduled,
        revisions,
        revisions_href: format!("/admin/content/{}/revisions", item.id),
        settings_href: format!("/admin/content/{}/settings", item.id),
        translate_href: format!("/admin/content/{}/translate", item.id),
        preview_href: format!("/admin/content/{}/preview?from=form", item.id),
        notice,
        errors,
    })
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_lowercase().chain(c).collect(),
        None => String::new(),
    }
}

fn picked_notice() -> Notice {
    Notice {
        kind: "draft",
        text: "File chosen. Save to keep it.".into(),
    }
}

fn notice_from(q: &str) -> Option<Notice> {
    let p = super::form::pairs(q);
    let get = |k: &str| p.iter().find(|(kk, _)| kk == k).map(|(_, v)| v.as_str());
    if let Some(op) = get("blocked") {
        let n = get("n").unwrap_or("some");
        let what = if op == "publish" {
            "publish"
        } else {
            "send it for review"
        };
        return Some(Notice {
            kind: "failed",
            text: format!(
                "Saved, but {n} accessibility problems need fixing before you can {what}."
            ),
        });
    }
    let text = match get("done")? {
        "create" => "Created as a draft.",
        "save" => "Saved.",
        "same" => "Nothing changed since the last save.",
        "submit" => "Saved and sent for review.",
        "publish" => "Published. Visitors see this revision now.",
        "unarchive" => "Unarchived. It is a draft again.",
        "restore" => "Restored as the newest revision.",
        "add" => "Section added.",
        "up" | "down" => "Section moved.",
        "remove" => "Section removed. Its content is still in the earlier revision.",
        "settings" => "Section saved.",
        "duplicate" => "Section duplicated. This is the copy.",
        _ => return None,
    };
    Some(Notice {
        kind: "saved",
        text: text.into(),
    })
}

pub async fn page(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
    RawQuery(q): RawQuery,
) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_VIEW)?;
    let l = load(&s, &me, id).await?;
    let q = q.as_deref().unwrap_or("");
    // Back from the media picker (M06): the chosen file fills the field, unsaved.
    if let Some((name, media)) = picked(q) {
        let mut d = Draft::from_saved(&l.item)?;
        let done = match name.strip_prefix("v.") {
            Some(field) => put_pick(&mut d.values, &l.ct.fields, field, media),
            None => name
                .strip_prefix("s.")
                .and_then(|r| r.split_once('.'))
                .and_then(|(i, field)| Some((i.parse::<usize>().ok()?, field)))
                .is_some_and(|(i, field)| match d.sections.get_mut(i) {
                    Some(sec) => l
                        .sts
                        .get(&sec.section_type)
                        .is_some_and(|st| put_pick(&mut sec.values, &st.fields, field, media)),
                    None => false,
                }),
        };
        if done {
            let p = draw(
                &s,
                &me,
                &l,
                Some((d, HashMap::new(), String::new())),
                Some(picked_notice()),
            )
            .await?;
            return super::render_page(&p);
        }
    }
    let p = draw(&s, &me, &l, None, notice_from(q)).await?;
    super::render_page(&p)
}

/// Applies a section op from the form: `up:2`, `down:2`, `remove:2`, `duplicate:2`, `add:text`.
fn apply_op(op: &str, d: &mut Draft, sts: &HashMap<String, SectionType>) -> Option<usize> {
    let (verb, arg) = op.split_once(':')?;
    let n = d.sections.len();
    match verb {
        "up" | "down" | "remove" | "duplicate" => {
            let i: usize = arg.parse().ok().filter(|i| *i < n)?;
            match verb {
                "duplicate" => {
                    let mut copy = d.sections[i].clone();
                    copy.id = None;
                    d.sections.insert(i + 1, copy);
                    Some(i + 1)
                }
                "up" if i > 0 => {
                    d.sections.swap(i, i - 1);
                    Some(i - 1)
                }
                "down" if i + 1 < n => {
                    d.sections.swap(i, i + 1);
                    Some(i + 1)
                }
                "remove" => {
                    d.sections.remove(i);
                    Some(i.saturating_sub(1))
                }
                _ => Some(i),
            }
        }
        "add" if sts.contains_key(arg) => {
            d.sections.push(SectionInput {
                id: None,
                section_type: arg.to_string(),
                values: Map::new(),
            });
            Some(n)
        }
        _ => None,
    }
}

pub async fn save(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
    body: String,
) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_EDIT)?;
    let posted = Posted::parse(&body);
    let op = posted.str("op").to_string();
    let l = load(&s, &me, id).await?;
    let here = format!("/admin/content/{id}");

    if op == "unarchive" {
        let (_, purge) = items::transition(
            &s.db,
            &me.actor,
            id,
            TransitionInput::action(Action::Unarchive),
        )
        .await?;
        purge.send();
        return Ok(see_other(&format!("{here}?done=unarchive")));
    }

    let mut d = Draft::from_post(&posted, &l.ct, &l.sts);
    let moved_to = apply_op(&op, &mut d, &l.sts);
    let saved = Draft::from_saved(&l.item)?;
    let changed = !d.same_as(&saved);
    let base = Uuid::parse_str(posted.str("base")).ok();
    let verb = op.split(':').next().unwrap_or("save").to_string();

    let mut item = None;
    if changed {
        let input = SaveInput {
            values: d.values.clone(),
            sections: d.sections.clone(),
            message: match verb.as_str() {
                "add" => "Added a section".into(),
                "up" | "down" => "Moved a section".into(),
                "remove" => "Removed a section".into(),
                _ => String::new(),
            },
            base_revision_id: base,
        };
        match items::save_draft(&s.db, &me.actor, id, input).await {
            Ok(v) => item = Some(v),
            Err(p) if p.status == StatusCode::FORBIDDEN => return Err(p.into()),
            Err(p) => {
                let (errors, msg) = if p.status == StatusCode::UNPROCESSABLE_ENTITY {
                    (
                        error_map(&p),
                        "Nothing was saved. Fix the fields marked below.".into(),
                    )
                } else {
                    (HashMap::new(), format!("Nothing was saved. {}", p.title))
                };
                let page = draw(&s, &me, &l, Some((d, errors, msg)), None).await?;
                return page_with(p.status, &page);
            }
        }
    }

    // Where to land: the section that moved or was added.
    let anchor_for = |v: &ItemView, i: usize| -> String {
        v.latest_revision
            .sections
            .get(i)
            .and_then(|x| x.get("id"))
            .and_then(Value::as_str)
            .map_or(String::new(), |sid| format!("#s-{sid}"))
    };

    match verb.as_str() {
        "submit" | "publish" => {
            let l = match item {
                Some(v) => Loaded { item: v, ..l },
                None => l,
            };
            let (report, _) = check_saved(&s, &l).await?;
            let n = report.problems().count();
            if n > 0 {
                return Ok(see_other(&format!("{here}?blocked={verb}&n={n}#checks")));
            }
            let action = if verb == "submit" {
                Action::Submit
            } else {
                Action::Publish
            };
            match items::transition(&s.db, &me.actor, id, TransitionInput::action(action)).await {
                Ok((_, purge)) => {
                    purge.send();
                    Ok(see_other(&format!("{here}?done={verb}")))
                }
                Err(p) if p.status == StatusCode::FORBIDDEN => Err(p.into()),
                Err(p) => {
                    let errors = error_map(&p);
                    let msg = if errors.is_empty() {
                        p.detail
                            .clone()
                            .map_or(p.title.clone(), |d| format!("{} {d}", p.title))
                    } else {
                        "Saved, but some required fields are empty. Fill them in to continue."
                            .into()
                    };
                    let d = Draft::from_saved(&l.item)?;
                    let page = draw(&s, &me, &l, Some((d, errors, msg)), None).await?;
                    page_with(p.status, &page)
                }
            }
        }
        // C09 Preview: saved first, so the preview shows what was just typed.
        "preview" => Ok(see_other(&format!(
            "/admin/content/{id}/preview?from=form&saved=1"
        ))),
        _ => {
            let done = match (changed, verb.as_str()) {
                (false, "save") => "same",
                (_, "add" | "up" | "down" | "remove") => verb.as_str(),
                _ => "save",
            };
            let to = match (&item, moved_to) {
                (Some(v), Some(i)) => anchor_for(v, i),
                _ => String::new(),
            };
            Ok(see_other(&format!("{here}?done={done}{to}")))
        }
    }
}

// --- C07 section settings ------------------------------------------------------------------

pub struct PreviewPart {
    pub html: String,
    pub selected: bool,
    pub label: String,
    pub problems: Vec<Shown>,
    pub first_problem: String,
    pub anchor: String,
}

#[derive(Template)]
#[template(path = "admin/content/section.html")]
struct SectionPage {
    site_name: String,
    item_title: String,
    edit_href: String,
    action: String,
    base: String,
    label: String,
    status: &'static str,
    status_label: String,
    status_short: &'static str,
    parts: Vec<PreviewPart>,
    /// Settings, in the rail.
    fields: Vec<FieldView>,
    /// The section's formatted text, edited in the section on the page.
    text_fields: Vec<FieldView>,
    first: bool,
    last: bool,
    notice: Option<Notice>,
    errors: baseline_ui::FormErrors,
}

async fn section_draw(
    s: &AppState,
    l: &Loaded,
    sid: Uuid,
    posted: Option<(&Posted, HashMap<String, String>, String)>,
    notice: Option<Notice>,
    pick: Option<(String, Uuid)>,
) -> AdminResult<SectionPage> {
    let d = Draft::from_saved(&l.item)?;
    let idx = d
        .sections
        .iter()
        .position(|x| x.id == Some(sid))
        .ok_or_else(|| Problem::not_found("Section"))?;
    let sec = &d.sections[idx];
    let st = l
        .sts
        .get(&sec.section_type)
        .ok_or_else(|| Problem::not_found("Section type"))?;
    let (report, each) = check_saved(s, l).await?;
    let (mut values, errors, form_error) = match posted {
        Some((p, e, m)) => (read_section(p, "f.", &sec.section_type, &st.fields), e, m),
        None => (sec.values.clone(), HashMap::new(), String::new()),
    };
    let mut notice = notice;
    if let Some((name, id)) = &pick
        && let Some(field) = name.strip_prefix("f.")
        && put_pick(&mut values, &st.fields, field, *id)
    {
        notice = Some(picked_notice());
    }
    let mut fields = section_fields(&sec.section_type, &st.fields, &values, "f.", &errors);
    if sec.section_type == "listing" {
        let mut c = s.db.acquire().await?;
        listing_fields(
            &mut fields,
            &calendar::listable(&mut c, l.item.site_id).await?,
            &values,
        );
    }
    with_return(
        fields.iter_mut(),
        &format!("/admin/content/{}/sections/{sid}", l.item.id),
    );
    fill_media(&s.db, fields.iter_mut()).await?;
    // TODO(inline editor): the text moves into the rendered section, edited in place. A table
    // stays drawn, to see the rows as they are pasted, with every field beside it.
    let drawn = table::is_table(&sec.section_type, &st.fields);
    let (text_fields, fields): (Vec<FieldView>, Vec<FieldView>) =
        fields.into_iter().partition(|v| v.grow && !drawn);
    let mut parts = Vec::new();
    if !d.sections.iter().any(|x| x.section_type == "page_head") {
        parts.push(PreviewPart {
            html: format!(
                "<header class=\"page-head\"><h1>{}</h1></header>",
                crate::content::html::escape(&l.item.latest_revision.title)
            ),
            selected: false,
            label: String::new(),
            problems: Vec::new(),
            first_problem: String::new(),
            anchor: String::new(),
        });
    }
    for x in &d.sections {
        let Some(xid) = x.id else { continue };
        let Some(html) = each.get(&xid) else { continue };
        let selected = xid == sid;
        let problems: Vec<Shown> = if selected {
            report
                .for_section(&xid.to_string())
                .filter(|i| i.severity != baseline_a11y::Severity::Notice)
                .map(Shown::from)
                .collect()
        } else {
            Vec::new()
        };
        parts.push(PreviewPart {
            html: html.clone(),
            selected,
            label: l
                .sts
                .get(&x.section_type)
                .map_or(x.section_type.clone(), |t| t.label.clone()),
            first_problem: problems.first().map_or(String::new(), |p| p.title.clone()),
            problems,
            anchor: format!("s-{xid}"),
        });
    }
    let errors = summary(&form_error, text_fields.iter().chain(fields.iter()), &[]);
    Ok(SectionPage {
        site_name: l.site.name.clone(),
        item_title: l.item.title.clone(),
        edit_href: format!("/admin/content/{}#s-{sid}", l.item.id),
        action: format!("/admin/content/{}/sections/{sid}", l.item.id),
        base: l.item.latest_revision.id.to_string(),
        label: st.label.clone(),
        status: l.item.shown_status(false).0,
        status_label: l.item.shown_status(false).1,
        status_short: l.item.short_status(),
        parts,
        fields,
        text_fields,
        first: idx == 0,
        last: idx + 1 == d.sections.len(),
        notice,
        errors,
    })
}

pub async fn section_page(
    State(s): State<AppState>,
    me: Editor,
    Path((id, sid)): Path<(Uuid, Uuid)>,
    RawQuery(q): RawQuery,
) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_VIEW)?;
    let l = load(&s, &me, id).await?;
    let q = q.as_deref().unwrap_or("");
    let p = section_draw(&s, &l, sid, None, notice_from(q), picked(q)).await?;
    super::render_page(&p)
}

pub async fn section_save(
    State(s): State<AppState>,
    me: Editor,
    Path((id, sid)): Path<(Uuid, Uuid)>,
    body: String,
) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_EDIT)?;
    let posted = Posted::parse(&body);
    let l = load(&s, &me, id).await?;
    let mut d = Draft::from_saved(&l.item)?;
    let Some(sec) = d.sections.iter_mut().find(|x| x.id == Some(sid)) else {
        return Err(Problem::not_found("Section").into());
    };
    let st = l
        .sts
        .get(&sec.section_type)
        .ok_or_else(|| Problem::not_found("Section type"))?;
    sec.values = read_section(&posted, "f.", &sec.section_type, &st.fields);
    let idx = d
        .sections
        .iter()
        .position(|x| x.id == Some(sid))
        .unwrap_or(0);
    // The black bar's buttons: move, duplicate or delete this section (saving the text too).
    let op = posted.str("op");
    let label = st.label.clone();
    let moved = match op {
        "up" | "down" | "duplicate" | "remove" => apply_op(&format!("{op}:{idx}"), &mut d, &l.sts),
        _ => None,
    };
    let message = match (op, moved) {
        ("up" | "down", Some(_)) => "Moved a section".into(),
        ("duplicate", Some(_)) => "Duplicated a section".into(),
        ("remove", Some(_)) => "Removed a section".into(),
        _ => format!("Changed {label} settings"),
    };
    let input = SaveInput {
        values: d.values,
        sections: d.sections,
        message,
        base_revision_id: Uuid::parse_str(posted.str("base")).ok(),
    };
    match items::save_draft(&s.db, &me.actor, id, input).await {
        Ok(v) => Ok(see_other(&match (op, moved) {
            ("remove", Some(_)) => format!("/admin/content/{id}?done=remove"),
            ("duplicate", Some(i)) => {
                let new_sid = v
                    .latest_revision
                    .sections
                    .get(i)
                    .and_then(|x| x.get("id"))
                    .and_then(Value::as_str)
                    .map_or(sid.to_string(), str::to_string);
                format!("/admin/content/{id}/sections/{new_sid}?done=duplicate")
            }
            ("up" | "down", Some(_)) => {
                format!("/admin/content/{id}/sections/{sid}?done={op}")
            }
            _ => format!("/admin/content/{id}/sections/{sid}?done=settings"),
        })),
        Err(p) if p.status == StatusCode::FORBIDDEN => Err(p.into()),
        Err(p) => {
            // Errors come back as `sections[i].values.x`; this page's fields are `f.x`.
            let errors = error_map(&p)
                .into_iter()
                .filter_map(|(k, v)| {
                    k.strip_prefix(&format!("s.{idx}."))
                        .map(|f| (format!("f.{f}"), v))
                })
                .collect();
            let msg = format!("Nothing was saved. {}", p.title);
            let page = section_draw(&s, &l, sid, Some((&posted, errors, msg)), None, None).await?;
            page_with(p.status, &page)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::content::error::FieldError;

    #[test]
    fn formatted_text_shows_as_text() {
        assert_eq!(
            crate::content::plain::to_text("<p>One &amp; two</p><h4>Fees</h4><p>Three<br>four</p>"),
            "One & two\n\n#### Fees\n\nThree\nfour"
        );
    }

    #[test]
    fn maps_error_paths() {
        let mut p = Problem::validation(vec![
            FieldError::new("values.title", "required", "Add a title."),
            FieldError::new("sections[2].values.steps[0]", "max_length", "Too long."),
            FieldError::new("sections[3].type", "section_not_allowed", "Not here."),
        ]);
        p.errors
            .push(FieldError::new("values.title", "x", "second"));
        let m = error_map(&p);
        assert_eq!(m["v.title"], "Add a title.");
        assert_eq!(m["s.2.steps"], "Too long.");
        assert_eq!(m["s.3"], "Not here.");
    }

    #[test]
    fn section_ops() {
        let sts: HashMap<String, SectionType> = [(
            "text".to_string(),
            serde_json::from_value(serde_json::json!({
                "machine_name": "text", "label": "Text", "fields": []
            }))
            .unwrap(),
        )]
        .into();
        let sec = |t: &str| SectionInput {
            id: Some(Uuid::now_v7()),
            section_type: t.into(),
            values: Map::new(),
        };
        let mut d = Draft {
            values: Map::new(),
            sections: vec![sec("a"), sec("b"), sec("c")],
        };
        assert_eq!(apply_op("up:1", &mut d, &sts), Some(0));
        assert_eq!(d.sections[0].section_type, "b");
        assert_eq!(apply_op("down:2", &mut d, &sts), Some(2), "last stays");
        assert_eq!(apply_op("remove:0", &mut d, &sts), Some(0));
        assert_eq!(d.sections.len(), 2);
        assert_eq!(apply_op("add:text", &mut d, &sts), Some(2));
        assert_eq!(apply_op("add:nope", &mut d, &sts), None);
        assert_eq!(apply_op("save", &mut d, &sts), None);
    }
}
