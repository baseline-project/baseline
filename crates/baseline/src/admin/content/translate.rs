//! C13 Translate: the original and the translation side by side, part by part, with each part's
//! state (translated, started, not started, or changed in the original since it was
//! translated). Saving makes a translation revision (`content::translations::save`); the move
//! chosen under "After saving" goes through `items::transition`, as every status change does.
//! Suggested translations (usually from agents) show as tracked changes at the foot of their
//! part, with Dismiss and Accept. Each translated section is checked for accessibility in its
//! own language.
//!
//! No script: the page is one form that posts back and redirects (303), or draws itself again
//! with the problems beside the fields (422).

use super::checks::{self, Shown};
use super::{AdminResult, Editor, fmt, page_with, see_other, shell, site};
use crate::AppState;
use crate::content::html::escape;
use crate::content::items::TransitionInput;
use crate::content::languages;
use crate::content::translations::{self, Part, PartState, SaveInput, TranslationView};
use crate::content::validate::Section as ContentSection;
use crate::content::workflow::Status;
use crate::content::{Problem, render, workflows};
use askama::Template;
use axum::extract::{Path, RawQuery, State};
use axum::http::StatusCode;
use axum::response::Response;
use baseline_ui::{Choice, Crumb, Section, Shell};
use serde_json::{Map, Value};
use std::collections::{BTreeSet, HashMap};
use uuid::Uuid;

pub struct Line {
    pub id: String,
    pub n: usize,
    /// The original has a line break in it (a step with a title): a box, not a one-line field.
    pub tall: bool,
    pub value: String,
    pub placeholder: String,
}

pub struct FieldView {
    /// The form name: `v.title`, `s.<uuid>.body`.
    pub name: String,
    pub id: String,
    pub label: String,
    /// Several fields in one part: each shows its own label.
    pub show_label: bool,
    pub list: bool,
    pub short: bool,
    /// The page's title: big and bold, as on the page.
    pub big: bool,
    /// The original, ready to show (formatted text is the stored, checked HTML).
    pub original_html: String,
    pub original_lines: Vec<String>,
    /// The translation as typed (formatted text as plain text with light marks).
    pub value: String,
    pub rows: usize,
    pub lines: Vec<Line>,
    pub placeholder: String,
    pub error: String,
}

pub struct SuggestionView {
    pub who: String,
    pub agent: bool,
    pub note: String,
    /// (field label, what is there now, what is suggested).
    pub changes: Vec<(String, String, String)>,
    pub accept: String,
    pub dismiss: String,
}

pub struct PartView {
    pub id: String,
    pub label: String,
    pub kind: &'static str,
    pub state: String,
    pub fields: Vec<FieldView>,
    pub suggestions: Vec<SuggestionView>,
    /// Accessibility problems in this part, in its language: "What is wrong. How to fix it."
    pub problems: Vec<String>,
}

#[derive(Template)]
#[template(path = "admin/content/translate.html")]
struct TranslatePage {
    shell: Shell,
    meta: String,
    progress: String,
    language: String,
    pct: usize,
    from: String,
    from_upper: String,
    to: String,
    to_upper: String,
    parts: Vec<PartView>,
    action: String,
    ask_action: String,
    base: String,
    status_kind: &'static str,
    status_label: String,
    then: Vec<Choice>,
    others: Vec<(String, String, bool)>,
    notice: String,
    error: String,
    problems: Vec<(String, String)>,
    live_href: String,
    empty: bool,
}

/// `/admin/content/{id}/translate`: the first language other than the default.
pub async fn first(
    State(s): State<AppState>,
    me: Editor,
    Path(id): Path<Uuid>,
) -> AdminResult<Response> {
    me.need(crate::permissions::CONTENT_VIEW)?;
    let mut c = s.db.acquire().await?;
    let site = crate::content::items::current_site(&mut c).await?;
    let langs = languages::load(&mut c, site).await?;
    Ok(match langs.list.iter().find(|l| !l.is_default) {
        Some(l) => see_other(&format!("/admin/content/{id}/translate/{}", l.code)),
        None => see_other("/admin/settings/languages"),
    })
}

fn notice(done: &str) -> String {
    match done {
        "saved" => "Translation saved.",
        "unchanged" => "Nothing changed, so nothing was saved.",
        "asked" => "Agents were asked to suggest a translation. Their suggestions appear here, under each part.",
        "accepted" => "Suggestion accepted and saved.",
        "dismissed" => "Suggestion dismissed.",
        _ => "",
    }
    .to_owned()
}

fn text_of(v: &Value) -> String {
    v.as_str().unwrap_or("").to_owned()
}

/// Who suggested what: names by principal id, and whether each is an agent.
async fn names(
    conn: &mut sqlx::PgConnection,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, (String, bool)>, Problem> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(Uuid, String, bool)> = crate::timing::db(
        sqlx::query_as(
            "SELECT pp.id, COALESCE(NULLIF(x.name, ''), x.email, y.name, 'Someone'),
                    y.id IS NOT NULL
               FROM principal pp LEFT JOIN person x ON x.id = pp.id
               LEFT JOIN agent y ON y.id = pp.id WHERE pp.id = ANY($1)",
        )
        .bind(ids)
        .fetch_all(conn),
    )
    .await?;
    Ok(rows.into_iter().map(|(i, n, a)| (i, (n, a))).collect())
}

fn shown_text(kind: &str, v: &Value) -> String {
    match v {
        Value::Array(a) => a
            .iter()
            .enumerate()
            .filter_map(|(i, x)| {
                x.as_str()
                    .filter(|s| !s.is_empty())
                    .map(|s| format!("{}. {s}", i + 1))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::String(s) if kind == "formatted_text" => crate::content::plain::to_text(s),
        Value::String(s) => s.clone(),
        _ => String::new(),
    }
}

/// The page. `posted`: what was typed, drawn again after a problem.
#[allow(clippy::too_many_arguments)]
async fn draw(
    s: &AppState,
    me: &Editor,
    id: Uuid,
    lang: &str,
    done: &str,
    posted: Option<&HashMap<String, Vec<String>>>,
    problem: Option<&Problem>,
    status: StatusCode,
) -> AdminResult {
    let mut c = s.db.acquire().await?;
    let (v, loaded) = translations::get_full(&mut c, &me.actor, id, lang).await?;
    let site = site(&s.db).await?;
    let site_uuid = loaded.site_id;
    let langs = &loaded.langs;
    let to = langs
        .get(lang)
        .cloned()
        .ok_or_else(|| Problem::not_found("Language"))?;
    let item_type = &loaded.ct;
    let sts = &loaded.sts;
    let (placeholder, _) = languages::placeholder(lang, None);
    let field_errors: HashMap<String, String> = problem
        .map(|p| {
            p.errors
                .iter()
                .map(|e| (e.path.clone(), e.message.clone()))
                .collect()
        })
        .unwrap_or_default();

    // Accessibility: each translated section as visitors would see it, in its language.
    let mut a11y: HashMap<String, Vec<Shown>> = HashMap::new();
    {
        let mut sections: Vec<ContentSection> = loaded.sections.clone();
        let t_sections = v
            .latest_revision
            .as_ref()
            .and_then(|r| r.sections.as_object().cloned())
            .unwrap_or_default();
        let settings = &loaded.settings;
        let mut values = Map::new();
        translations::merge(
            item_type,
            sts,
            settings,
            &mut values,
            &mut sections,
            &Map::new(),
            &t_sections,
        );
        let mut html = String::new();
        let mut deps = BTreeSet::new();
        for p in &v.parts {
            let Some(sid) = p.section_id else { continue };
            if p.state == PartState::NotStarted {
                continue;
            }
            let Some(sec) = sections.iter().find(|x| x.id == sid) else {
                continue;
            };
            let Some(st) = sts.get(&sec.section_type) else {
                continue;
            };
            let h = render::render_section(&mut c, site_uuid, sec, &st.fields, &mut deps).await?;
            html.push_str(&format!("<div data-section=\"{sid}\">\n{h}</div>\n"));
        }
        if !html.is_empty() {
            let report = checks::check_sections_in(&html, lang);
            for p in &v.parts {
                if let Some(sid) = p.section_id {
                    let found: Vec<Shown> = report
                        .for_section(&sid.to_string())
                        .map(Shown::from)
                        .collect();
                    if !found.is_empty() {
                        a11y.insert(p.key.clone(), found);
                    }
                }
            }
        }
    }

    let who_ids: Vec<Uuid> = v
        .pending_suggestions
        .iter()
        .map(|s| s.suggested_by)
        .collect();
    let who = names(&mut c, &who_ids).await?;
    let parts: Vec<PartView> = v
        .parts
        .iter()
        .enumerate()
        .map(|(i, p)| {
            part_view(
                i,
                p,
                &v,
                lang,
                posted,
                &field_errors,
                &who,
                &mut a11y,
                &placeholder,
            )
        })
        .collect();

    // What can happen after saving: the moves from where the save leaves the translation.
    let status_now = Status::parse(&v.status).unwrap_or(Status::Draft);
    let after = status_now.after_save().unwrap_or(status_now);
    let moves = if !v.exists || after != status_now {
        let mut pos = workflows::position(&mut c, &v.type_name, after, None).await?;
        pos.moves.retain(|m| m.status != Status::Scheduled);
        pos.moves
    } else {
        v.moves.clone()
    };
    // The state's own name, unless a live translation is under this one: then the words for
    // that, as for the page itself (`fmt::item_status`).
    let live = v.published_revision.is_some();
    let shown = match fmt::live_label(&v.status, live, None, chrono::Utc::now()) {
        _ if !v.exists => ("draft", "Not translated yet".to_owned()),
        Some(words) => ("published", words),
        None => (
            status_now.kind(),
            v.state
                .as_ref()
                .map_or(status_now.label().to_owned(), |s| s.name.clone()),
        ),
    };
    let here = if !v.exists || after != status_now {
        after.label().to_owned()
    } else {
        v.state
            .as_ref()
            .map_or(status_now.label().to_owned(), |s| s.name.clone())
    };
    // Named by what happens to the page visitors see.
    let keep = if v.published_revision.is_some() {
        "Keep the live page as it is".to_owned()
    } else {
        format!("Keep it as {}", here.to_lowercase())
    };
    let mut then = vec![Choice::new("", &keep, "", true)];
    then.extend(moves.iter().filter_map(|m| {
        use crate::content::workflow::Action;
        let label = match m.action {
            Some(Action::Publish) if v.published_revision.is_some() => {
                "Publish these changes".to_owned()
            }
            Some(Action::Publish) => format!("Publish it in {}", v.language),
            Some(Action::Unpublish) => "Take it off the site".to_owned(),
            _ => m.name.clone(),
        };
        Some(Choice::new(
            &m.to
                .map(|t| t.to_string())
                .or(m.action.map(|a| a.as_str().to_owned()))?,
            &label,
            "",
            false,
        ))
    }));
    let pct = (v.translated * 100).checked_div(v.total).unwrap_or(0);
    let default = langs.default_language().clone();
    let page = TranslatePage {
        shell: shell(&site, me, Section::Content, "All content").crumbs(vec![
            Crumb::link("Content", "/admin/content"),
            Crumb::link("All content", "/admin/content"),
            Crumb::here("Translate"),
        ]),
        meta: format!(
            "{} · {} · {} to {}",
            if v.original_title.trim().is_empty() {
                "Untitled"
            } else {
                v.original_title.trim()
            },
            v.type_label,
            v.from_language,
            v.language
        ),
        progress: format!(
            "{} of {} translated",
            v.translated,
            fmt::count(v.total as i64, "section", "sections")
        ),
        language: v.language.clone(),
        pct,
        from: default.code.clone(),
        from_upper: v.from_language.to_uppercase(),
        to: lang.to_owned(),
        to_upper: v.language.to_uppercase(),
        empty: parts.is_empty(),
        parts,
        action: format!("/admin/content/{id}/translate/{lang}"),
        ask_action: format!("/admin/content/{id}/translate/{lang}/request"),
        base: v
            .latest_revision
            .as_ref()
            .map(|r| r.id.to_string())
            .unwrap_or_default(),
        status_kind: shown.0,
        status_label: shown.1,
        then,
        others: langs
            .list
            .iter()
            .filter(|l| !l.is_default)
            .map(|l| {
                (
                    l.name.clone(),
                    format!("/admin/content/{id}/translate/{}", l.code),
                    l.code == lang,
                )
            })
            .collect(),
        notice: notice(done),
        error: problem.map_or(String::new(), |p| {
            if p.errors.is_empty() {
                p.detail.clone().unwrap_or(p.title.clone())
            } else {
                "Check the parts marked below.".into()
            }
        }),
        problems: problem
            .map(|p| {
                p.errors
                    .iter()
                    .map(|e| (dom_id_of(&e.path), e.message.clone()))
                    .collect()
            })
            .unwrap_or_default(),
        live_href: if v.published_revision.is_some() && v.original_published && to.live {
            v.public_path.clone()
        } else {
            String::new()
        },
    };
    page_with(status, &page)
}

/// The field's form id from an error path: `values.title` → `v-title`.
fn dom_id_of(path: &str) -> String {
    let p = path.split('[').next().unwrap_or(path);
    if let Some(name) = p.strip_prefix("values.") {
        return format!("v-{name}");
    }
    if let Some(rest) = p.strip_prefix("sections.") {
        return format!("s-{}", rest.replace('.', "-"));
    }
    String::new()
}

#[allow(clippy::too_many_arguments)]
fn part_view(
    i: usize,
    p: &Part,
    v: &TranslationView,
    lang: &str,
    posted: Option<&HashMap<String, Vec<String>>>,
    errors: &HashMap<String, String>,
    who: &HashMap<Uuid, (String, bool)>,
    a11y: &mut HashMap<String, Vec<Shown>>,
    placeholder: &str,
) -> PartView {
    let many = p.fields.len() > 1;
    let fields = p
        .fields
        .iter()
        .map(|f| {
            let (name, id, path) = match p.section_id {
                None => (
                    format!("v.{}", f.name),
                    format!("v-{}", f.name),
                    format!("values.{}", f.name),
                ),
                Some(sid) => (
                    format!("s.{sid}.{}", f.name),
                    format!("s-{sid}-{}", f.name),
                    format!("sections.{sid}.{}", f.name),
                ),
            };
            let typed = posted.and_then(|m| m.get(&name));
            let original_lines: Vec<String> = match &f.original {
                Value::Array(a) => a.iter().map(text_of).collect(),
                _ => Vec::new(),
            };
            let original_html = match (&f.original, f.kind) {
                (Value::String(s), "formatted_text") => s.clone(),
                (Value::String(s), _) => escape(s),
                _ => String::new(),
            };
            let lines = if f.list {
                let tr = f.translated.as_array();
                original_lines
                    .iter()
                    .enumerate()
                    .map(|(n, original)| Line {
                        tall: original.contains('\n'),
                        id: format!("{id}-{n}"),
                        n: n + 1,
                        value: typed.and_then(|t| t.get(n).cloned()).unwrap_or_else(|| {
                            tr.and_then(|t| t.get(n)).map(text_of).unwrap_or_default()
                        }),
                        placeholder: languages::placeholder(lang, Some(n + 1)).0,
                    })
                    .collect()
            } else {
                Vec::new()
            };
            let value = typed
                .and_then(|t| t.first().cloned())
                .unwrap_or_else(|| shown_text(f.kind, &f.translated));
            let rows = if f.short {
                1
            } else {
                let longest = value.len().max(shown_text(f.kind, &f.original).len());
                (longest / 70 + value.lines().count().max(1)).clamp(2, 30)
            };
            FieldView {
                error: errors
                    .iter()
                    .find(|(k, _)| k.starts_with(&path))
                    .map(|(_, m)| m.clone())
                    .unwrap_or_default(),
                name,
                id,
                label: f.label.clone(),
                show_label: many,
                list: f.list,
                short: f.short,
                big: p.section_id.is_none() && f.name == "title",
                original_html,
                original_lines,
                value,
                rows,
                lines,
                placeholder: placeholder.to_owned(),
            }
        })
        .collect();
    let suggestions = v
        .pending_suggestions
        .iter()
        .filter(|s| s.unit == p.key)
        .map(|s| {
            let (name, agent) = who
                .get(&s.suggested_by)
                .cloned()
                .unwrap_or(("Someone".into(), false));
            SuggestionView {
                who: name,
                agent,
                note: s.note.clone(),
                changes: p
                    .fields
                    .iter()
                    .filter_map(|f| {
                        let new = s.proposed_values.get(&f.name)?;
                        Some((
                            f.label.clone(),
                            shown_text(f.kind, &f.translated),
                            shown_text(f.kind, new),
                        ))
                    })
                    .collect(),
                accept: format!(
                    "/admin/content/{}/translate/{}/suggestions/{}/accept",
                    v.item_id, v.lang, s.id
                ),
                dismiss: format!(
                    "/admin/content/{}/translate/{}/suggestions/{}/dismiss",
                    v.item_id, v.lang, s.id
                ),
            }
        })
        .collect();
    PartView {
        id: format!("part-{i}"),
        label: p.label.clone(),
        kind: p.state.kind(),
        state: p.state.label(),
        fields,
        suggestions,
        problems: a11y
            .remove(&p.key)
            .unwrap_or_default()
            .into_iter()
            .map(|s| {
                let mut t = s.title.trim_end_matches('.').to_owned();
                if !s.fix.is_empty() {
                    t.push_str(". ");
                    t.push_str(&s.fix);
                }
                t
            })
            .collect(),
    }
}

fn done_of(q: &Option<String>) -> String {
    url::form_urlencoded::parse(q.as_deref().unwrap_or("").as_bytes())
        .find(|(k, _)| k == "done")
        .map(|(_, v)| v.into_owned())
        .unwrap_or_default()
}

pub async fn page(
    State(s): State<AppState>,
    me: Editor,
    Path((id, lang)): Path<(Uuid, String)>,
    RawQuery(q): RawQuery,
) -> AdminResult {
    me.need(crate::permissions::CONTENT_VIEW)?;
    draw(&s, &me, id, &lang, &done_of(&q), None, None, StatusCode::OK).await
}

/// "Save translation": a new translation revision, then the move chosen under After saving.
pub async fn save(
    State(s): State<AppState>,
    me: Editor,
    Path((id, lang)): Path<(Uuid, String)>,
    body: String,
) -> AdminResult {
    me.need(crate::permissions::CONTENT_EDIT)?;
    let mut posted: HashMap<String, Vec<String>> = HashMap::new();
    for (k, v) in url::form_urlencoded::parse(body.as_bytes()) {
        posted
            .entry(k.into_owned())
            .or_default()
            .push(v.into_owned());
    }
    let one = |k: &str| {
        posted
            .get(k)
            .and_then(|v| v.first())
            .cloned()
            .unwrap_or_default()
    };
    let view = {
        let mut c = s.db.acquire().await?;
        translations::get(&mut c, &me.actor, id, &lang).await?
    };
    // Only what the translator changed: an untouched part keeps its words exactly, and so its
    // "changed in the original" mark.
    let mut input = SaveInput {
        base_revision_id: Uuid::parse_str(&one("base")).ok(),
        new: one("base").is_empty(),
        ..Default::default()
    };
    for p in &view.parts {
        for f in &p.fields {
            let name = match p.section_id {
                None => format!("v.{}", f.name),
                Some(sid) => format!("s.{sid}.{}", f.name),
            };
            let Some(typed) = posted.get(&name) else {
                continue;
            };
            let value = if f.list {
                let before: Vec<String> = f
                    .translated
                    .as_array()
                    .map(|a| a.iter().map(text_of).collect())
                    .unwrap_or_default();
                let mut now = typed.clone();
                while now.last().is_some_and(|l| l.trim().is_empty()) {
                    now.pop();
                }
                let mut b = before.clone();
                while b.last().is_some_and(|l| l.trim().is_empty()) {
                    b.pop();
                }
                if now.iter().map(|l| l.trim()).eq(b.iter().map(|l| l.trim())) {
                    continue;
                }
                Value::Array(typed.iter().map(|l| Value::String(l.clone())).collect())
            } else {
                let raw = typed.first().cloned().unwrap_or_default();
                if raw.trim() == shown_text(f.kind, &f.translated).trim() {
                    continue;
                }
                if f.kind == "formatted_text" && !raw.trim().is_empty() {
                    Value::String(crate::content::plain::to_html(&raw))
                } else {
                    Value::String(raw)
                }
            };
            match p.section_id {
                None => {
                    input.values.insert(f.name.clone(), value);
                }
                Some(sid) => {
                    if let Some(m) = input
                        .sections
                        .entry(sid.to_string())
                        .or_insert_with(|| Value::Object(Map::new()))
                        .as_object_mut()
                    {
                        m.insert(f.name.clone(), value);
                    }
                }
            }
        }
    }
    let changed = !input.values.is_empty() || !input.sections.is_empty();
    let saved = if changed {
        match translations::save(&s.db, &me.actor, id, &lang, input).await {
            Ok(v) => Some(v),
            Err(p)
                if p.status == StatusCode::UNPROCESSABLE_ENTITY
                    || p.status == StatusCode::CONFLICT =>
            {
                return draw(&s, &me, id, &lang, "", Some(&posted), Some(&p), p.status).await;
            }
            Err(p) => return Err(p.into()),
        }
    } else {
        None
    };
    let then = one("then");
    if !then.is_empty() && (saved.is_some() || view.exists) {
        let mut t = TransitionInput::default();
        match Uuid::parse_str(&then) {
            Ok(to) => t.to = Some(to),
            Err(_) => t.action = serde_json::from_value(Value::String(then.clone())).ok(),
        }
        match translations::transition(&s.db, &me.actor, id, &lang, t).await {
            Ok((_, purge)) => purge.send(),
            Err(p) if p.status == StatusCode::CONFLICT || p.status == StatusCode::FORBIDDEN => {
                return draw(&s, &me, id, &lang, "", None, Some(&p), p.status).await;
            }
            Err(p) => return Err(p.into()),
        }
    }
    let done = if changed || !then.is_empty() {
        "saved"
    } else {
        "unchanged"
    };
    Ok(see_other(&format!(
        "/admin/content/{id}/translate/{lang}?done={done}"
    )))
}

/// "Suggest a translation": asks agents for one.
pub async fn ask(
    State(s): State<AppState>,
    me: Editor,
    Path((id, lang)): Path<(Uuid, String)>,
) -> AdminResult {
    me.need(crate::permissions::CONTENT_EDIT)?;
    translations::request(&s.db, &me.actor, id, &lang).await?;
    Ok(see_other(&format!(
        "/admin/content/{id}/translate/{lang}?done=asked"
    )))
}

pub async fn accept(
    State(s): State<AppState>,
    me: Editor,
    Path((id, lang, sid)): Path<(Uuid, String, Uuid)>,
) -> AdminResult {
    me.need(crate::permissions::CONTENT_EDIT)?;
    match translations::accept(&s.db, &me.actor, sid).await {
        Ok(_) => Ok(see_other(&format!(
            "/admin/content/{id}/translate/{lang}?done=accepted"
        ))),
        Err(p) if p.status == StatusCode::CONFLICT => {
            draw(&s, &me, id, &lang, "", None, Some(&p), StatusCode::CONFLICT).await
        }
        Err(p) => Err(p.into()),
    }
}

pub async fn dismiss(
    State(s): State<AppState>,
    me: Editor,
    Path((id, lang, sid)): Path<(Uuid, String, Uuid)>,
) -> AdminResult {
    me.need(crate::permissions::CONTENT_EDIT)?;
    translations::dismiss(&s.db, &me.actor, sid, "").await?;
    Ok(see_other(&format!(
        "/admin/content/{id}/translate/{lang}?done=dismissed"
    )))
}
