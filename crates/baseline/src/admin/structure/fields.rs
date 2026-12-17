//! S03 (add a field: choose its kind), S04 (field settings), and the X04 confirms for deleting
//! a field and changing its kind. Shared by content types and section types.

use super::dialog::{Confirm, Dialog, KindRow, Kinds};
use super::form::{Form, Query, encode};
use super::kinds::{self, KindInfo};
use super::{
    Editor, Errors, PAGE, PageResult, TEMPLATES, count, fixable, html, page_get, post, see_other,
    shell,
};
use crate::AppState;
use crate::content::Problem;
use crate::content::error::FieldError;
use crate::content::fields::{self, Def, Owner};
use crate::content::schema::{FieldDef, FieldKind, NumberShow, RefTarget};
use crate::manifest::{Route, Routes};
use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use baseline_ui::{Choice, Crumb, Shell};
use sqlx::PgConnection;

/// Content type fields or section type fields.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Of {
    Type,
    Section,
}

impl Of {
    pub fn owner(self, name: &str) -> Owner {
        match self {
            Of::Type => Owner::ContentType(name.to_owned()),
            Of::Section => Owner::SectionType(name.to_owned()),
        }
    }
    /// The owner's own page (S02 or S06).
    pub fn href(self, name: &str) -> String {
        match self {
            Of::Type => format!("{}/content-types/{name}", super::BASE),
            Of::Section => format!("{}/sections/{name}", super::BASE),
        }
    }
    fn list_crumb(self) -> Crumb {
        match self {
            Of::Type => Crumb::link("Content types", baseline_ui::Section::Structure.href()),
            Of::Section => Crumb::link(
                "Sections",
                baseline_ui::Section::Structure.page_href("Sections"),
            ),
        }
    }
    fn menu_page(self) -> &'static str {
        match self {
            Of::Type => "Content types",
            Of::Section => "Sections",
        }
    }
    /// "every Service" / "this section".
    fn noun(self, label: &str) -> String {
        match self {
            Of::Type => format!("a {label}"),
            Of::Section => format!("a {label} section"),
        }
    }
}

const FIELD_TEMPLATES: &[&str] = &[
    "crates/baseline/templates/admin/structure/field.html",
    "crates/baseline/templates/admin/structure/_dialog.html",
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/ui.html",
];

/// Registers the same field screens under content types and section types.
macro_rules! field_routes {
    ($r:expr, $of:expr, $base:literal, $owner:literal, $field:literal) => {{
        let owner = &[("name", $owner)][..];
        let both = &[("name", $owner), ("field", $field)][..];
        let with_kind = &[("name", $owner), ("kind", "number")][..];
        $r.add(
            Route {
                path: concat!($base, "/{name}/add-field"),
                params: owner,
                query: "q=num&kind=number",
                templates: TEMPLATES,
                ..PAGE
            },
            page_get(|s: State<AppState>, e: Editor, p: Path<String>, q: Query| {
                choose_kind($of, s, e, p, q)
            }),
        )
        .add(
            Route {
                path: concat!($base, "/{name}/add-field/{kind}"),
                params: with_kind,
                templates: FIELD_TEMPLATES,
                ..PAGE
            },
            page_get(
                |s: State<AppState>, e: Editor, p: Path<(String, String)>, q: Query| {
                    new_field($of, s, e, p, q)
                },
            ),
        )
        .add(
            Route {
                params: with_kind,
                ..post(concat!($base, "/{name}/add-field/{kind}"), "label=Fee")
            },
            axum::routing::post(
                |s: State<AppState>, e: Editor, p: Path<(String, String)>, f: Form| {
                    create_field($of, s, e, p, f)
                },
            ),
        )
        .add(
            Route {
                path: concat!($base, "/{name}/fields/{field}"),
                params: both,
                templates: FIELD_TEMPLATES,
                ..PAGE
            },
            page_get(|s: State<AppState>, e: Editor, p: Path<(String, String)>| {
                edit_field($of, s, e, p)
            }),
        )
        .add(
            Route {
                params: both,
                ..post(concat!($base, "/{name}/fields/{field}"), "label=Summary")
            },
            axum::routing::post(
                |s: State<AppState>, e: Editor, p: Path<(String, String)>, f: Form| {
                    save_field($of, s, e, p, f)
                },
            ),
        )
        .add(
            Route {
                path: concat!($base, "/{name}/fields/{field}/delete"),
                params: both,
                templates: FIELD_TEMPLATES,
                ..PAGE
            },
            page_get(|s: State<AppState>, e: Editor, p: Path<(String, String)>| {
                confirm_delete($of, s, e, p)
            }),
        )
        .add(
            Route {
                params: both,
                ..post(concat!($base, "/{name}/fields/{field}/delete"), "")
            },
            axum::routing::post(|s: State<AppState>, e: Editor, p: Path<(String, String)>| {
                delete_field($of, s, e, p)
            }),
        )
        .add(
            Route {
                path: concat!($base, "/{name}/fields/{field}/kind"),
                params: both,
                query: "kind=text",
                templates: FIELD_TEMPLATES,
                ..PAGE
            },
            page_get(
                |s: State<AppState>, e: Editor, p: Path<(String, String)>, q: Query| {
                    change_kind_page($of, s, e, p, q)
                },
            ),
        )
        .add(
            Route {
                params: both,
                ..post(concat!($base, "/{name}/fields/{field}/kind"), "kind=text")
            },
            axum::routing::post(
                |s: State<AppState>, e: Editor, p: Path<(String, String)>, f: Form| {
                    change_kind($of, s, e, p, f)
                },
            ),
        )
    }};
}

pub fn routes(r: Routes) -> Routes {
    let r = field_routes!(
        r,
        Of::Type,
        "/admin/structure/content-types",
        "page",
        "summary"
    );
    field_routes!(
        r,
        Of::Section,
        "/admin/structure/sections",
        "callout",
        "heading"
    )
}

// --- S03: choose a kind -------------------------------------------------------------------

async fn choose_kind(
    of: Of,
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
    Query(q): Query,
) -> PageResult {
    let mut c = s.db.acquire().await?;
    let def = fields::load(&mut c, &of.owner(&name)).await?;
    let base = of.href(&name);
    let dialog = kind_dialog(
        format!("Add a field to {}", def.label()),
        format!("{base}/add-field"),
        format!("{base}/add-field/go"),
        q.get("q"),
        q.get("kind"),
        None,
        base.clone(),
        if q.has("missing") {
            "Choose a kind of field."
        } else {
            ""
        },
    );
    owner_page(&mut c, of, &ed, &name, Some(Dialog::Kinds(dialog))).await
}

#[allow(clippy::too_many_arguments)]
fn kind_dialog(
    title: String,
    search_action: String,
    continue_action: String,
    q: &str,
    selected: &str,
    except: Option<&str>,
    cancel: String,
    error: &str,
) -> Kinds {
    let rows: Vec<KindRow> = kinds::search(q)
        .into_iter()
        .filter(|k| Some(k.code) != except)
        .map(|k| KindRow {
            code: k.code,
            label: k.label,
            icon: k.icon,
            example: k.example,
            selected: k.code == selected,
        })
        .collect();
    let button = match kinds::info(selected) {
        Some(k) => format!("Add {} field", k.label),
        None => "Add field".into(),
    };
    Kinds {
        title,
        search_action,
        continue_action,
        q: q.to_owned(),
        rows,
        button,
        cancel,
        error: error.to_owned(),
    }
}

async fn owner_page(
    c: &mut PgConnection,
    of: Of,
    ed: &Editor,
    name: &str,
    dialog: Option<Dialog>,
) -> PageResult {
    match of {
        Of::Type => super::types::page(c, ed, name, dialog).await,
        Of::Section => super::sections::page(c, ed, name, dialog).await,
    }
}

// --- S04: field settings ------------------------------------------------------------------

#[derive(Template)]
#[template(path = "admin/structure/field.html")]
struct FieldPage {
    shell: Shell,
    title: String,
    owner_label: String,
    owner_href: String,
    action: String,
    kind: &'static KindInfo,
    is_new: bool,
    is_title: bool,
    machine_name: String,
    label_value: String,
    help_value: String,
    required: bool,
    min_length: String,
    max_length: String,
    min: String,
    max: String,
    decimals: Vec<Choice>,
    /// Numbers: "Show on the page as".
    show: Vec<Choice>,
    with_time: bool,
    options: String,
    ref_types: Vec<Choice>,
    ref_vocabularies: Vec<Choice>,
    cardinality: Vec<Choice>,
    default: String,
    default_choices: Vec<Choice>,
    errors: Errors,
    required_help: String,
    editor_sample: String,
    visitor_sample: String,
    used_by: String,
    change_kind_href: String,
    delete_href: String,
    dialog: Option<Dialog>,
}

impl FieldPage {
    fn err(&self, key: &str) -> String {
        self.errors.get(key)
    }

    /// After a refused save, every box shows exactly what was typed, even what could not be
    /// read (a Minimum of "lots"), so the person can see and fix it.
    fn keep_typed(&mut self, form: &Form) {
        for (key, slot) in [
            ("label", &mut self.label_value),
            ("help", &mut self.help_value),
            ("min_length", &mut self.min_length),
            ("max_length", &mut self.max_length),
            ("min", &mut self.min),
            ("max", &mut self.max),
            ("default", &mut self.default),
            ("options", &mut self.options),
        ] {
            if form.has(key) {
                *slot = form.get(key).to_owned();
            }
        }
    }
}

struct Ctx {
    shell: Shell,
    def: Def,
    types: Vec<(String, String)>,
    vocabularies: Vec<(String, String)>,
}

async fn context(
    c: &mut PgConnection,
    of: Of,
    ed: &Editor,
    name: &str,
    here: &str,
) -> Result<Ctx, Problem> {
    let def = fields::load(c, &of.owner(name)).await?;
    let (shell, _) = shell(
        c,
        &ed.name,
        &ed.actor,
        of.menu_page(),
        vec![
            of.list_crumb(),
            Crumb::link(def.label(), of.href(name)),
            Crumb::here(here),
        ],
    )
    .await?;
    let types: Vec<(String, String)> = crate::timing::db(
        sqlx::query_as("SELECT machine_name, label FROM content_type WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only()) ORDER BY label")
            .bind(crate::sites::current())
            .fetch_all(&mut *c),
    )
    .await?;
    let vocabularies = crate::taxonomy::choices(c).await?;
    Ok(Ctx {
        shell,
        def,
        types,
        vocabularies,
    })
}

#[allow(clippy::too_many_arguments)]
fn field_page(
    of: Of,
    owner: &str,
    ctx: Ctx,
    f: &FieldDef,
    is_new: bool,
    used: Option<i64>,
    errors: Errors,
    dialog: Option<Dialog>,
) -> FieldPage {
    let base = of.href(owner);
    let kind = kinds::info_of(&f.kind);
    let s = |o: Option<u32>| o.map(|n| n.to_string()).unwrap_or_default();
    let fnum = |o: Option<f64>| o.map(|n| n.to_string()).unwrap_or_default();
    let (min_length, max_length, min, max, decimals, with_time) = match &f.kind {
        FieldKind::Text {
            min_length,
            max_length,
        } => (
            s(*min_length),
            s(*max_length),
            String::new(),
            String::new(),
            0,
            false,
        ),
        FieldKind::FormattedText { max_length } => (
            String::new(),
            s(*max_length),
            String::new(),
            String::new(),
            0,
            false,
        ),
        FieldKind::Number {
            min, max, decimals, ..
        } => (
            String::new(),
            String::new(),
            fnum(*min),
            fnum(*max),
            *decimals,
            false,
        ),
        FieldKind::Date { with_time } => (
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            0,
            *with_time,
        ),
        _ => (
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            0,
            false,
        ),
    };
    let chosen_types: &[String] = match &f.kind {
        FieldKind::Reference {
            target: RefTarget::Content,
            content_types,
            ..
        } => content_types,
        _ => &[],
    };
    let chosen_vocabularies: &[String] = match &f.kind {
        FieldKind::Reference {
            target: RefTarget::Term,
            vocabularies,
            ..
        } => vocabularies,
        _ => &[],
    };
    let ref_vocabularies = ctx
        .vocabularies
        .iter()
        .map(|(m, l)| Choice::new(m, l, &format!("voc-{m}"), chosen_vocabularies.contains(m)))
        .collect();
    let ref_types = ctx
        .types
        .iter()
        .map(|(m, l)| Choice::new(m, l, &format!("ref-{m}"), chosen_types.contains(m)))
        .collect();
    let mut cardinality = vec![Choice::new("1", "One", "", f.cardinality == 1)];
    for n in 2..=10u32 {
        cardinality.push(Choice::new(
            &n.to_string(),
            &format!("Up to {n}"),
            "",
            f.cardinality == n,
        ));
    }
    cardinality.push(Choice::new("0", "Any number", "", f.cardinality == 0));
    let default = kinds::default_text(f);
    let default_choices = match &f.kind {
        FieldKind::Boolean => vec![
            Choice::new("", "Empty", "", default.is_empty()),
            Choice::new("yes", "Yes", "", default == "yes"),
            Choice::new("no", "No", "", default == "no"),
        ],
        FieldKind::List { options } => {
            std::iter::once(Choice::new("", "Empty", "", default.is_empty()))
                .chain(
                    options
                        .iter()
                        .map(|o| Choice::new(&o.value, &o.label, "", o.value == default)),
                )
                .collect()
        }
        _ => Vec::new(),
    };
    let owner_label = ctx.def.label().to_owned();
    let lower = f.label.to_lowercase();
    let used_by = match used {
        None => format!("{owner_label}. Nothing is stored until you save."),
        Some(0) => format!(
            "{owner_label}. No item has {} filled in yet.",
            lower_article(&lower)
        ),
        Some(n) => format!(
            "{owner_label}. {} {} filled in.",
            count(n, "item has", "items have"),
            lower_article(&lower)
        ),
    };
    let is_title = of == Of::Type && f.name == "title";
    let field_base = format!("{base}/fields/{}", f.name);
    FieldPage {
        shell: ctx.shell,
        title: if is_new {
            format!("New {} field", kind.label.to_lowercase())
        } else {
            f.label.clone()
        },
        owner_href: base.clone(),
        action: if is_new {
            format!("{base}/add-field/{}", kind.code)
        } else {
            field_base.clone()
        },
        kind,
        is_new,
        is_title,
        machine_name: if is_new {
            String::new()
        } else {
            f.name.clone()
        },
        label_value: f.label.clone(),
        help_value: f.help.clone(),
        required: f.required,
        min_length,
        max_length,
        min,
        max,
        decimals: (0..=4u8)
            .map(|d| Choice::new(&d.to_string(), &d.to_string(), "", d == decimals))
            .collect(),
        with_time,
        show: match &f.kind {
            FieldKind::Number { decimals, show, .. } => {
                [NumberShow::Plain, NumberShow::Money, NumberShow::Percent]
                    .iter()
                    .map(|s| Choice::new(s.code(), &s.format(85.0, *decimals), "", s == show))
                    .collect()
            }
            _ => Vec::new(),
        },
        options: kinds::options_text(f),
        ref_types,
        ref_vocabularies,
        cardinality,
        default,
        default_choices,
        errors,
        required_help: format!(
            "Editors cannot save {} without {}",
            of.noun(&owner_label),
            lower_article(if lower.is_empty() { "this" } else { &lower })
        ),
        editor_sample: kinds::sample(f),
        visitor_sample: kinds::shown(f),
        used_by,
        change_kind_href: format!("{field_base}/kind"),
        delete_href: format!("{field_base}/delete"),
        owner_label,
        dialog,
    }
}

/// "fee" → "a fee"; "opening hours" → "opening hours" (plural-looking labels go bare).
fn lower_article(l: &str) -> String {
    if l.ends_with('s') || l == "this" {
        return l.to_owned();
    }
    let an = l.starts_with(['a', 'e', 'i', 'o', 'u']);
    format!("{} {l}", if an { "an" } else { "a" })
}

/// Pages using a field: on this site for a content type's (the type is this site's); on every
/// site for a section type's, which every site shares.
async fn usage(c: &mut PgConnection, owner: &Owner, field: &str) -> Result<i64, Problem> {
    let site = match owner {
        Owner::ContentType(_) => Some(crate::sites::id(&mut *c).await?),
        Owner::SectionType(_) => None,
    };
    Ok(crate::timing::db(
        sqlx::query_scalar::<_, i64>(
            "SELECT coalesce((SELECT sum(n) FROM structure_usage
                               WHERE key = $1 AND ($2::uuid IS NULL OR site_id = $2)), 0)::bigint",
        )
        .bind(owner.usage_key(field))
        .bind(site)
        .fetch_one(&mut *c),
    )
    .await?)
}

async fn new_field(
    of: Of,
    State(s): State<AppState>,
    ed: Editor,
    Path((name, code)): Path<(String, String)>,
    Query(q): Query,
) -> PageResult {
    // The S03 dialog's button lands here as `go?kind=…`.
    if code == "go" {
        return Ok(match kinds::info(q.get("kind")) {
            Some(k) => see_other(&format!("{}/add-field/{}", of.href(&name), k.code)),
            None => see_other(&format!("{}/add-field?missing=1", of.href(&name))),
        });
    }
    let Some(kind) = kinds::blank(&code) else {
        return Ok(see_other(&format!(
            "{}/add-field?missing=1",
            of.href(&name)
        )));
    };
    let mut c = s.db.acquire().await?;
    let ctx = context(&mut c, of, &ed, &name, "New field").await?;
    let f = FieldDef {
        name: String::new(),
        label: String::new(),
        kind,
        required: false,
        help: String::new(),
        default: None,
        cardinality: 1,
        group: None,
    };
    let page = field_page(of, &name, ctx, &f, true, None, Errors::default(), None);
    html(StatusCode::OK, crate::timing::render(&page))
}

async fn create_field(
    of: Of,
    State(s): State<AppState>,
    ed: Editor,
    Path((name, code)): Path<(String, String)>,
    form: Form,
) -> PageResult {
    if of == Of::Section
        && let Some(r) = super::shared_gate(&s, ed.id).await?
    {
        return Ok(r);
    }
    let owner = of.owner(&name);
    let mut tx = s.db.begin().await?;
    let def = fields::load(&mut tx, &owner).await?;
    let machine = match form.get("name").trim() {
        "" => fields::machine_name_for(form.get("label"), def.fields()),
        n => n.to_owned(),
    };
    let result = match kinds::from_form(&form, &code, &machine) {
        Ok(f) => fields::add(&mut tx, ed.id, &owner, f.clone())
            .await
            .map_err(|p| (f, p)),
        Err(errs) => {
            let f = kinds::from_form(&Form::default(), &code, &machine)
                .unwrap_or_else(|_| blank_field(&code));
            Err((f, Problem::validation(errs)))
        }
    };
    match result {
        Ok((f, purge)) => {
            tx.commit().await?;
            purge.send();
            Ok(see_other(&format!("{}/fields/{}", of.href(&name), f.name)))
        }
        Err((f, p)) if fixable(&p) => {
            drop(tx);
            let mut c = s.db.acquire().await?;
            let ctx = context(&mut c, of, &ed, &name, "New field").await?;
            let f = refill(&form, &code, f);
            let mut page = field_page(of, &name, ctx, &f, true, None, field_errors(&p), None);
            page.keep_typed(&form);
            html(
                StatusCode::UNPROCESSABLE_ENTITY,
                crate::timing::render(&page),
            )
        }
        Err((_, p)) => Err(p.into()),
    }
}

fn blank_field(code: &str) -> FieldDef {
    FieldDef {
        name: String::new(),
        label: String::new(),
        kind: kinds::blank(code).unwrap_or(FieldKind::Link),
        required: false,
        help: String::new(),
        default: None,
        cardinality: 1,
        group: None,
    }
}

/// What the person typed, as well as it can be read back, for showing the form again.
fn refill(form: &Form, code: &str, fallback: FieldDef) -> FieldDef {
    let mut lenient = form.clone();
    lenient.0.retain(|(k, v)| {
        !matches!(
            k.as_str(),
            "min" | "max" | "min_length" | "max_length" | "default"
        ) || v.trim().parse::<f64>().is_ok()
            || k == "default"
    });
    let mut f = kinds::from_form(&lenient, code, &fallback.name).unwrap_or(fallback);
    if f.default.is_none() && !form.get("default").is_empty() {
        f.default = Some(serde_json::Value::String(form.get("default").to_owned()));
    }
    f
}

/// Service errors name paths like `fields[3].default`; the form calls that `default`.
fn field_errors(p: &Problem) -> Errors {
    let mut e = Errors::from_problem(p);
    for (path, _) in &mut e.by_path {
        if let Some(rest) = path.strip_prefix("fields[")
            && let Some((_, tail)) = rest.split_once(']')
        {
            *path = tail.trim_start_matches('.').to_owned();
            if path.is_empty() {
                *path = "rules".into();
            }
        }
    }
    e
}

async fn edit_field(
    of: Of,
    State(s): State<AppState>,
    ed: Editor,
    Path((name, field)): Path<(String, String)>,
) -> PageResult {
    let mut c = s.db.acquire().await?;
    field_view(&mut c, of, &ed, &name, &field, None).await
}

async fn field_view(
    c: &mut PgConnection,
    of: Of,
    ed: &Editor,
    name: &str,
    field: &str,
    dialog: Option<Dialog>,
) -> PageResult {
    let ctx = context(c, of, ed, name, "Field").await?;
    let f = ctx
        .def
        .field(field)
        .cloned()
        .ok_or_else(|| Problem::not_found("Field"))?;
    let mut ctx = ctx;
    if let Some(last) = ctx.shell.crumbs.last_mut() {
        last.label = f.label.clone();
    }
    let used = usage(c, &of.owner(name), field).await?;
    let page = field_page(
        of,
        name,
        ctx,
        &f,
        false,
        Some(used),
        Errors::default(),
        dialog,
    );
    html(StatusCode::OK, crate::timing::render(&page))
}

async fn save_field(
    of: Of,
    State(s): State<AppState>,
    ed: Editor,
    Path((name, field)): Path<(String, String)>,
    form: Form,
) -> PageResult {
    if of == Of::Section
        && let Some(r) = super::shared_gate(&s, ed.id).await?
    {
        return Ok(r);
    }
    let owner = of.owner(&name);
    let mut tx = s.db.begin().await?;
    let def = fields::load(&mut tx, &owner).await?;
    let old = def
        .field(&field)
        .cloned()
        .ok_or_else(|| Problem::not_found("Field"))?;
    let code = kinds::code(&old.kind);
    let result = match kinds::from_form(&form, code, &field) {
        Ok(f) => fields::update(&mut tx, ed.id, &owner, &field, f.clone())
            .await
            .map_err(|p| (f, p)),
        Err(errs) => Err((old.clone(), Problem::validation(errs))),
    };
    match result {
        Ok((_, purge)) => {
            tx.commit().await?;
            purge.send();
            Ok(see_other(&of.href(&name)))
        }
        Err((f, p)) if fixable(&p) => {
            drop(tx);
            let mut c = s.db.acquire().await?;
            let mut ctx = context(&mut c, of, &ed, &name, &old.label).await?;
            if let Some(last) = ctx.shell.crumbs.last_mut() {
                last.label = old.label.clone();
            }
            let used = usage(&mut c, &owner, &field).await?;
            let f = refill(&form, code, f);
            let mut page = field_page(
                of,
                &name,
                ctx,
                &f,
                false,
                Some(used),
                field_errors(&p),
                None,
            );
            page.keep_typed(&form);
            html(
                StatusCode::UNPROCESSABLE_ENTITY,
                crate::timing::render(&page),
            )
        }
        Err((_, p)) => Err(p.into()),
    }
}

// --- X04: delete a field ------------------------------------------------------------------

fn impact_paragraphs(i: &fields::Impact, extra: &str) -> (String, Vec<String>, Vec<String>) {
    let lead = if i.items == 0 {
        format!(
            "No {} has a value in {} yet, so nothing is lost.",
            i.owner, i.label
        )
    } else {
        format!(
            "{} will lose what {} in {}:",
            count(i.items, "item", "items"),
            if i.items == 1 { "it has" } else { "they have" },
            i.label
        )
    };
    let mut items = i.examples.clone();
    if i.items > i.examples.len() as i64 && !items.is_empty() {
        items.push(format!(
            "and {} more",
            count(i.items - i.examples.len() as i64, "item", "items")
        ));
    }
    let mut paras = Vec::new();
    if i.items > 0 {
        paras.push(format!(
            "Editors and visitors stop seeing {} values now. Earlier revisions keep them, but they cannot come back into the field.",
            i.label
        ));
    }
    if !extra.is_empty() {
        paras.push(extra.to_owned());
    }
    (lead, items, paras)
}

async fn confirm_delete(
    of: Of,
    State(s): State<AppState>,
    ed: Editor,
    Path((name, field)): Path<(String, String)>,
) -> PageResult {
    let mut c = s.db.acquire().await?;
    let owner = of.owner(&name);
    let i = fields::impact(&mut c, &owner, &field).await?;
    let base = format!("{}/fields/{field}", of.href(&name));
    let title_field = of == Of::Type && field == "title";
    let (lead, items, paragraphs) = if title_field {
        (
            "Every content type keeps its title: lists, search and page headings use it.".into(),
            Vec::new(),
            Vec::new(),
        )
    } else {
        impact_paragraphs(&i, "")
    };
    let dialog = Confirm {
        title: format!("Delete {}?", i.label),
        lead,
        items,
        paragraphs,
        action: format!("{base}/delete"),
        hidden: Vec::new(),
        button: format!("Delete {}", i.label),
        cancel: base,
        blocked: title_field,
        links: Vec::new(),
    };
    field_view(
        &mut c,
        of,
        &ed,
        &name,
        &field,
        Some(Dialog::Confirm(dialog)),
    )
    .await
}

async fn delete_field(
    of: Of,
    State(s): State<AppState>,
    ed: Editor,
    Path((name, field)): Path<(String, String)>,
) -> PageResult {
    if of == Of::Section
        && let Some(r) = super::shared_gate(&s, ed.id).await?
    {
        return Ok(r);
    }
    let mut tx = s.db.begin().await?;
    let (_, purge) = fields::delete(&mut tx, ed.id, &of.owner(&name), &field, true).await?;
    tx.commit().await?;
    purge.send();
    Ok(see_other(&of.href(&name)))
}

// --- Change a field's kind ----------------------------------------------------------------

async fn change_kind_page(
    of: Of,
    State(s): State<AppState>,
    ed: Editor,
    Path((name, field)): Path<(String, String)>,
    Query(q): Query,
) -> PageResult {
    let mut c = s.db.acquire().await?;
    let owner = of.owner(&name);
    let i = fields::impact(&mut c, &owner, &field).await?;
    let def = fields::load(&mut c, &owner).await?;
    let current = def
        .field(&field)
        .map(|f| kinds::code(&f.kind))
        .ok_or_else(|| Problem::not_found("Field"))?;
    let base = format!("{}/fields/{field}", of.href(&name));
    let target = kinds::info(q.get("kind")).filter(|k| k.code != current);
    let dialog = match target {
        // First choose the new kind (S03 over S04)...
        None => {
            let mut d = kind_dialog(
                format!("Change {} to…", i.label),
                format!("{base}/kind"),
                format!("{base}/kind"),
                q.get("q"),
                "",
                Some(current),
                base.clone(),
                "",
            );
            d.button = "Continue".into();
            Dialog::Kinds(d)
        }
        // ...then say what it costs (X04).
        Some(k) => {
            let extra = if i.items > 0 {
                format!(
                    "A new, empty {} field of kind {} takes its place, under a new machine name.",
                    i.label, k.label
                )
            } else {
                String::new()
            };
            let blocked = of == Of::Type && field == "title";
            let (lead, items, paragraphs) = if blocked {
                (
                    "The title is always short text: lists, search and page headings use it."
                        .into(),
                    Vec::new(),
                    Vec::new(),
                )
            } else {
                impact_paragraphs(&i, &extra)
            };
            Dialog::Confirm(Confirm {
                title: format!("Change {} to {}?", i.label, k.label),
                lead,
                items,
                paragraphs,
                action: format!("{base}/kind"),
                hidden: vec![("kind".into(), k.code.into())],
                button: format!("Change to {}", k.label),
                cancel: base,
                blocked,
                links: Vec::new(),
            })
        }
    };
    field_view(&mut c, of, &ed, &name, &field, Some(dialog)).await
}

async fn change_kind(
    of: Of,
    State(s): State<AppState>,
    ed: Editor,
    Path((name, field)): Path<(String, String)>,
    form: Form,
) -> PageResult {
    if of == Of::Section
        && let Some(r) = super::shared_gate(&s, ed.id).await?
    {
        return Ok(r);
    }
    let owner = of.owner(&name);
    let mut tx = s.db.begin().await?;
    let def = fields::load(&mut tx, &owner).await?;
    let old = def
        .field(&field)
        .cloned()
        .ok_or_else(|| Problem::not_found("Field"))?;
    let kind = kinds::blank(form.get("kind")).ok_or_else(|| {
        Problem::validation(vec![FieldError::new(
            "kind",
            "kind",
            "Choose a kind of field.",
        )])
    })?;
    // A list needs options; start it with one the builder can rename.
    let kind = match kind {
        FieldKind::List { .. } => FieldKind::List {
            options: vec![crate::content::schema::ListOption {
                value: "option_1".into(),
                label: "Option 1".into(),
            }],
        },
        k => k,
    };
    let new = FieldDef {
        name: field.clone(),
        label: old.label.clone(),
        kind,
        required: old.required,
        help: old.help.clone(),
        default: None,
        cardinality: old.cardinality,
        group: None,
    };
    let (f, _, purge) = fields::change_kind(&mut tx, ed.id, &owner, &field, new, true).await?;
    tx.commit().await?;
    purge.send();
    Ok(see_other(&format!(
        "{}/fields/{}?changed={}",
        of.href(&name),
        f.name,
        encode(kinds::info_of(&f.kind).label)
    )))
}
