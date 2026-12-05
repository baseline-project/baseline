//! S16, the form builder, and the delete confirm.
//!
//! Field names: `label`, `machine_name` (new forms), `status`, `submit_label`, `email_to`,
//! `store`, `keep_days`, `spam_check`, `confirmation`; the questions in order as repeated
//! `qid`, and each question's `q.<id>.kind`, `.label`, `.help`, `.required`, `.options` (one
//! per line), `.max_mb`, `.rule` (`<question>|<answer>`, `|*` taking `.eq`) and, on the open
//! question, `.pos`. `open` is the open question. Buttons: `then=save`, `then=add` (with
//! `new_kind`), `edit=<id>` (empty closes), `remove=<id>`.

use super::{BASE, PAGE, Staff, count, fixable, href, html, post, see_other, shell};
use crate::AppState;
use crate::admin::structure::{Form as Fields, PageResult, Query};
use crate::content::Problem;
use crate::forms::{self as svc, FORMS_CHANGE, Form, Kind, Question, Rule, Status};
use crate::manifest::{Route, Routes};
use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::IntoResponse;
use axum::routing::{get, post as post_route};
use baseline_ui::{Choice, Crumb, FormErrors, Shell};

const BUILDER: &[&str] = &[
    "crates/baseline/templates/admin/forms/builder.html",
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/ui.html",
];
const CONFIRM: &[&str] = &["crates/baseline/templates/admin/forms/confirm.html"];

pub fn routes(r: Routes) -> Routes {
    let one = &[("name", "report_a_pothole")][..];
    r.add(
        Route {
            path: "/admin/structure/forms/new",
            templates: BUILDER,
            ..PAGE
        },
        get(new),
    )
    .add(
        post(
            "/admin/structure/forms",
            "label=Tell+us&status=draft&store=on&confirmation=Thanks&submit_label=Send&then=save",
        ),
        post_route(create),
    )
    .add(
        Route {
            path: "/admin/structure/forms/{name}",
            params: one,
            templates: BUILDER,
            ..PAGE
        },
        get(builder),
    )
    .add(
        Route {
            params: one,
            ..post(
                "/admin/structure/forms/{name}",
                "label=Report+a+pothole&status=published&store=on&confirmation=Thanks&submit_label=Send&then=save",
            )
        },
        post_route(save),
    )
    .add(
        Route {
            path: "/admin/structure/forms/{name}/delete",
            params: one,
            templates: CONFIRM,
            ..PAGE
        },
        get(confirm_delete),
    )
    .add(
        Route {
            params: one,
            ..post("/admin/structure/forms/{name}/delete", "")
        },
        post_route(delete),
    )
}

/// How long answers can be kept (S16's "Keep answers for"), longest last.
const KEEP: &[(i32, &str)] = &[
    (30, "30 days"),
    (90, "90 days"),
    (180, "6 months"),
    (365, "1 year"),
    (730, "2 years"),
];

fn keep_label(days: i64) -> String {
    KEEP.iter()
        .find(|(d, _)| i64::from(*d) == days)
        .map_or_else(|| format!("{days} days"), |(_, l)| (*l).to_owned())
}

// --- Reading the draft ------------------------------------------------------------------------

/// The builder's state: a definition, the open question and what was typed but isn't valid yet.
struct Draft {
    form: Form,
    open: String,
    /// Typed values that didn't parse: (field id, text).
    typed: Vec<(String, String)>,
}

fn rule_value(r: &Option<Rule>) -> String {
    r.as_ref()
        .map(|r| format!("{}|{}", r.question, r.equals))
        .unwrap_or_default()
}

fn parse(f: &Fields, name: &str) -> Draft {
    let mut typed = Vec::new();
    let mut questions: Vec<Question> = Vec::new();
    for id in f.all("qid") {
        let k = |x: &str| format!("q.{id}.{x}");
        // The open question's fields are named by their ids (`q-<id>-label`).
        let val = |x: &str| {
            f.opt(&format!("q-{id}-{x}"))
                .unwrap_or_else(|| f.get(&format!("q.{id}.{x}")))
                .to_owned()
        };
        let Some(kind) = Kind::parse(f.get(&k("kind"))) else {
            continue;
        };
        let max_text = f.get(&k("max_mb")).trim().to_owned();
        let max_mb = if kind == Kind::File {
            match max_text.parse::<u32>() {
                Ok(n) => Some(n),
                Err(_) => {
                    typed.push((format!("q-{id}-max_mb"), max_text));
                    Some(0)
                }
            }
        } else {
            None
        };
        let rule = f.get(&k("rule"));
        let show_if = rule.split_once('|').map(|(src, eq)| Rule {
            question: src.to_owned(),
            equals: if eq == "*" {
                f.get(&k("eq")).to_owned()
            } else {
                eq.to_owned()
            },
        });
        questions.push(Question {
            id: id.to_owned(),
            kind,
            label: val("label"),
            help: val("help"),
            required: f.has(&k("required")),
            options: val("options")
                .lines()
                .map(|l| l.trim().to_owned())
                .filter(|l| !l.is_empty())
                .collect(),
            max_mb,
            show_if,
        });
    }
    let open = f.get("open").to_owned();
    // The open question's Position select.
    if let Some(i) = questions.iter().position(|q| q.id == open)
        && let Ok(p) = f.get(&format!("q.{open}.pos")).parse::<usize>()
        && p >= 1
        && p != i + 1
    {
        let q = questions.remove(i);
        questions.insert((p - 1).min(questions.len()), q);
    }
    let keep = f.get("keep_days").trim();
    let form = Form {
        id: uuid::Uuid::nil(),
        machine_name: if name.is_empty() {
            f.get("machine_name").trim().to_owned()
        } else {
            name.to_owned()
        },
        label: f.get("label").to_owned(),
        status: Status::parse(f.get("status")),
        questions,
        confirmation: f.get("confirmation").replace("\r\n", "\n"),
        submit_label: f.get("submit_label").to_owned(),
        email_to: f
            .get("email_to")
            .split([',', '\n', ';'])
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
            .collect(),
        store: f.has("store"),
        keep_days: keep.parse().ok(),
        spam_check: f.has("spam_check"),
    };
    Draft { form, open, typed }
}

/// Applies Edit, Done, Remove or Add question. True when the draft changed shape.
fn apply(d: &mut Draft, f: &Fields) {
    if f.has("edit") {
        d.open = f.get("edit").to_owned();
    }
    if let Some(id) = f.opt("remove") {
        d.form.questions.retain(|q| q.id != id);
        // Rules that looked at it go too.
        for q in &mut d.form.questions {
            if q.show_if.as_ref().is_some_and(|r| r.question == id) {
                q.show_if = None;
            }
        }
        if d.open == id {
            d.open.clear();
        }
    }
    if f.get("then") == "add"
        && let Some(kind) = Kind::parse(f.get("new_kind"))
    {
        let q = Question::new(kind);
        d.open = q.id.clone();
        d.form.questions.push(q);
    }
}

// --- Drawing it -------------------------------------------------------------------------------

struct QRow {
    id: String,
    label: String,
    /// The question as typed (the field's value; `label` has a stand-in when empty).
    text: String,
    summary: String,
    kind: &'static str,
    kind_label: &'static str,
    open: bool,
    /// Hidden fields for a closed question.
    hidden: Vec<(String, String)>,
    help: String,
    required: bool,
    options: String,
    max_mb: String,
    rules: Vec<Choice>,
    /// The typed answer for a "is…" rule on a text question.
    eq: String,
    /// An earlier typed question exists, so "the answer below" means something.
    eq_shown: bool,
    positions: Vec<Choice>,
    has_error: bool,
}

#[derive(Template)]
#[template(path = "admin/forms/builder.html")]
struct BuilderPage {
    shell: Shell,
    title: String,
    is_new: bool,
    action: String,
    cancel: String,
    name_value: String,
    machine_name: String,
    published: bool,
    submit_label: String,
    email_to: String,
    store: bool,
    keep: Vec<Choice>,
    keep_help: String,
    spam_check: bool,
    confirmation: String,
    questions: Vec<QRow>,
    open: String,
    kinds: Vec<Choice>,
    errors: FormErrors,
    saved: bool,
    draft: bool,
    answers_href: String,
    answers: String,
    delete_href: String,
}

impl BuilderPage {
    fn err(&self, k: impl std::fmt::Display) -> &str {
        self.errors.get(&k.to_string())
    }
}

/// `questions[2].label` → (question index, field).
fn question_path(path: &str) -> Option<(usize, &str)> {
    let rest = path.strip_prefix("questions[")?;
    let (i, rest) = rest.split_once(']')?;
    Some((i.parse().ok()?, rest.trim_start_matches('.')))
}

/// Field errors as the kit's summary, each linked to its field, and which question to open.
fn errors_of(p: &Problem, d: &Draft) -> (FormErrors, Option<String>) {
    let mut out = FormErrors::new();
    let mut open = None;
    for fe in &p.errors {
        if let Some((i, field)) = question_path(&fe.path) {
            let Some(q) = d.form.questions.get(i) else {
                continue;
            };
            let name = if q.label.trim().is_empty() {
                format!("Question {}", i + 1)
            } else {
                q.label.clone()
            };
            let id = match field {
                "label" | "help" | "options" | "max_mb" => format!("q-{}-{field}", q.id),
                "show_if" => format!("q-{}-rule", q.id),
                _ => format!("q-{}", q.id),
            };
            // Only the open question's fields are on the page; the others link to their row.
            let first = open.get_or_insert_with(|| q.id.clone()).clone();
            let target = if first == q.id {
                id
            } else {
                format!("q-{}", q.id)
            };
            out.add(&target, format!("{name}: {}", fe.message));
        } else {
            let id = fe.path.split(['.', '[']).next().unwrap_or("");
            let label = match id {
                "label" => "Name",
                "machine_name" => "Machine name",
                "email_to" => "Email to",
                "store" => "Save answers here",
                "confirmation" => "After sending",
                "submit_label" => "Send button",
                "keep_days" => "Keep answers for",
                "questions" => "Questions",
                _ => "",
            };
            let id = if id == "questions" { "questions-h" } else { id };
            if label.is_empty() {
                out.add(id, fe.message.clone());
            } else {
                out.add(id, format!("{label}: {}", fe.message));
            }
        }
    }
    if !out.any() {
        let msg = match &p.detail {
            Some(x) => format!("{} {x}", p.title),
            None => p.title.clone(),
        };
        out.add("", msg);
    }
    (out.finish(), open)
}

#[allow(clippy::too_many_arguments)]
async fn render(
    s: &AppState,
    staff: &Staff,
    d: Draft,
    is_new: bool,
    mut errors: FormErrors,
    saved: bool,
    draft: bool,
    counts: (i64, i64),
    status: StatusCode,
) -> PageResult {
    let mut c = s.db.acquire().await?;
    let f = &d.form;
    let title = if is_new {
        "New form".to_owned()
    } else if f.label.trim().is_empty() {
        f.machine_name.clone()
    } else {
        f.label.clone()
    };
    let (shell, _) = shell(&mut c, staff, vec![Crumb::here(title.clone())]).await?;
    drop(c);
    for (id, _) in &d.typed {
        if errors.get(id).is_empty() {
            errors.add(id, "Use a whole number of MB, like 10.");
        }
    }
    let errors = if errors.any() && errors.title.is_empty() {
        errors.finish()
    } else {
        errors
    };
    let site_days = svc::site_keep_days(&s.db).await;
    let n = f.questions.len();
    let questions = f
        .questions
        .iter()
        .enumerate()
        .map(|(i, q)| {
            let open = q.id == d.open;
            // Rules may look at questions above this one (and not at files).
            let mut rules = vec![Choice::new("", "Always", "", q.show_if.is_none())];
            let current = rule_value(&q.show_if);
            let mut eq = String::new();
            for src in f.questions[..i].iter().filter(|p| p.kind != Kind::File) {
                let name = if src.label.is_empty() {
                    src.id.as_str()
                } else {
                    src.label.as_str()
                };
                match src.kind {
                    Kind::Single | Kind::Multiple => {
                        for o in &src.options {
                            let v = format!("{}|{o}", src.id);
                            rules.push(Choice::new(
                                &v,
                                &format!("Only when “{name}” is “{o}”"),
                                "",
                                v == current,
                            ));
                        }
                    }
                    Kind::Checkbox => {
                        for (v, words) in [("yes", "is ticked"), ("no", "is not ticked")] {
                            let v = format!("{}|{v}", src.id);
                            rules.push(Choice::new(
                                &v,
                                &format!("Only when “{name}” {words}"),
                                "",
                                v == current,
                            ));
                        }
                    }
                    _ => {
                        let v = format!("{}|*", src.id);
                        let here = q.show_if.as_ref().is_some_and(|r| r.question == src.id);
                        if here {
                            eq = q
                                .show_if
                                .as_ref()
                                .map(|r| r.equals.clone())
                                .unwrap_or_default();
                        }
                        rules.push(Choice::new(
                            &v,
                            &format!("Only when “{name}” is a typed answer"),
                            "",
                            here,
                        ));
                    }
                }
            }
            // A rule on something no longer above it still shows, so it can be fixed.
            if q.show_if.is_some() && !rules.iter().any(|c| c.selected) {
                rules.push(Choice::new(
                    &current,
                    "A question that is no longer above this one",
                    "",
                    true,
                ));
            }
            let mut hidden = vec![
                (format!("q.{}.kind", q.id), q.kind.as_str().to_owned()),
                (format!("q.{}.label", q.id), q.label.clone()),
                (format!("q.{}.help", q.id), q.help.clone()),
            ];
            if q.required {
                hidden.push((format!("q.{}.required", q.id), "on".into()));
            }
            if !q.options.is_empty() {
                hidden.push((format!("q.{}.options", q.id), q.options.join("\n")));
            }
            if let Some(m) = q.max_mb {
                hidden.push((format!("q.{}.max_mb", q.id), m.to_string()));
            }
            if let Some(r) = &q.show_if {
                hidden.push((
                    format!("q.{}.rule", q.id),
                    format!("{}|{}", r.question, r.equals),
                ));
            }
            let has_error = errors.items.iter().any(|(k, _)| {
                k == &format!("q-{}", q.id) || k.starts_with(&format!("q-{}-", q.id))
            });
            // Only a rule on a typed answer takes "When the answer is".
            let eq_shown = rules.iter().any(|c| c.selected && c.value.ends_with("|*"));
            QRow {
                eq_shown,
                text: q.label.clone(),
                label: if q.label.is_empty() {
                    format!("New {} question", q.kind.label().to_lowercase())
                } else {
                    q.label.clone()
                },
                summary: q.summary(),
                kind: q.kind.as_str(),
                kind_label: q.kind.label(),
                open,
                hidden,
                help: q.help.clone(),
                required: q.required,
                options: q.options.join("\n"),
                max_mb: d
                    .typed
                    .iter()
                    .find(|(k, _)| *k == format!("q-{}-max_mb", q.id))
                    .map(|(_, v)| v.clone())
                    .or_else(|| q.max_mb.map(|m| m.to_string()))
                    .unwrap_or_default(),
                rules,
                eq,
                positions: (1..=n)
                    .map(|p| Choice::new(&p.to_string(), &format!("{p} of {n}"), "", p == i + 1))
                    .collect(),
                has_error,
                id: q.id.clone(),
            }
        })
        .collect();
    let mut keep = vec![Choice::new(
        "",
        &format!("Site setting: {}", keep_label(site_days)),
        "",
        f.keep_days.is_none(),
    )];
    for (days, label) in KEEP.iter().filter(|(d, _)| i64::from(*d) <= site_days) {
        keep.push(Choice::new(
            &days.to_string(),
            label,
            "",
            f.keep_days == Some(*days),
        ));
    }
    if let Some(k) = f.keep_days
        && !keep.iter().any(|c| c.selected)
    {
        keep.push(Choice::new(
            &k.to_string(),
            &keep_label(i64::from(k)),
            "",
            true,
        ));
    }
    let kinds = Kind::ALL
        .iter()
        .map(|k| Choice::new(k.as_str(), k.label(), "", *k == Kind::ShortText))
        .collect();
    let here = if is_new {
        format!("{BASE}/new")
    } else {
        href(&f.machine_name)
    };
    let page = BuilderPage {
        shell,
        title,
        is_new,
        action: if is_new {
            BASE.to_owned()
        } else {
            here.clone()
        },
        cancel: BASE.to_owned(),
        name_value: f.label.clone(),
        machine_name: f.machine_name.clone(),
        published: f.status == Status::Published,
        submit_label: f.submit_label.clone(),
        email_to: f.email_to.join(", "),
        store: f.store,
        keep,
        keep_help: format!(
            "Then they are deleted. Settings › Privacy and retention keeps them at most {}.",
            keep_label(site_days).to_lowercase()
        ),
        spam_check: f.spam_check,
        confirmation: f.confirmation.clone(),
        questions,
        open: d.open.clone(),
        kinds,
        errors,
        saved,
        draft,
        answers_href: format!("{here}/answers"),
        answers: count(counts.1, "answer", "answers"),
        delete_href: format!("{here}/delete"),
    };
    html(status, crate::timing::render(&page))
}

// --- Handlers ---------------------------------------------------------------------------------

async fn new(State(s): State<AppState>, staff: Staff) -> PageResult {
    if let Err(r) = staff.need(&s, FORMS_CHANGE).await {
        return Ok(r);
    }
    let d = Draft {
        form: Form::default(),
        open: String::new(),
        typed: Vec::new(),
    };
    render(
        &s,
        &staff,
        d,
        true,
        FormErrors::new(),
        false,
        false,
        (0, 0),
        StatusCode::OK,
    )
    .await
}

async fn builder(
    State(s): State<AppState>,
    staff: Staff,
    Path(name): Path<String>,
    Query(q): Query,
) -> PageResult {
    if let Err(r) = staff.need(&s, FORMS_CHANGE).await {
        return Ok(r);
    }
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    let row = svc::get(&mut c, site, &name).await?;
    drop(c);
    let form = row.form();
    let open = q.get("q").to_owned();
    let d = Draft {
        open: if form.question(&open).is_some() {
            open
        } else {
            String::new()
        },
        form,
        typed: Vec::new(),
    };
    render(
        &s,
        &staff,
        d,
        false,
        FormErrors::new(),
        q.has("saved"),
        false,
        (row.unread_count, row.submission_count),
        StatusCode::OK,
    )
    .await
}

async fn save_or_create(s: &AppState, staff: &Staff, name: &str, f: Fields) -> PageResult {
    if let Err(r) = staff.need(s, FORMS_CHANGE).await {
        return Ok(r);
    }
    let is_new = name.is_empty();
    let counts = if is_new {
        (0, 0)
    } else {
        let mut c = s.db.acquire().await?;
        let site = crate::theme::site_id(&mut c).await?;
        let r = svc::get(&mut c, site, name).await?;
        (r.unread_count, r.submission_count)
    };
    let mut d = parse(&f, name);
    let saving =
        f.get("then") == "save" || !(f.has("edit") || f.has("remove") || f.get("then") == "add");
    if !saving {
        apply(&mut d, &f);
        return render(
            s,
            staff,
            d,
            is_new,
            FormErrors::new(),
            false,
            true,
            counts,
            StatusCode::OK,
        )
        .await;
    }
    if !d.typed.is_empty() {
        let open = d.typed[0]
            .0
            .trim_start_matches("q-")
            .split('-')
            .next()
            .unwrap_or("")
            .to_owned();
        d.open = open;
        return render(
            s,
            staff,
            d,
            is_new,
            FormErrors::new(),
            false,
            true,
            counts,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    match svc::save(&mut tx, site, &staff.actor, d.form.clone(), !is_new).await {
        Ok((row, purge)) => {
            tx.commit().await?;
            purge.send();
            Ok(see_other(&format!(
                "{}?saved=1",
                href(&row.form().machine_name)
            )))
        }
        Err(p) => {
            drop(tx);
            let p = fixable(p)?;
            svc::tidy(&mut d.form);
            let (errors, open) = errors_of(&p, &d);
            if let Some(o) = open {
                d.open = o;
            }
            render(
                s,
                staff,
                d,
                is_new,
                errors,
                false,
                true,
                counts,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    }
}

async fn create(State(s): State<AppState>, staff: Staff, f: Fields) -> PageResult {
    save_or_create(&s, &staff, "", f).await
}

async fn save(
    State(s): State<AppState>,
    staff: Staff,
    Path(name): Path<String>,
    f: Fields,
) -> PageResult {
    save_or_create(&s, &staff, &name, f).await
}

#[derive(Template)]
#[template(path = "admin/forms/confirm.html")]
pub(super) struct ConfirmPage {
    pub shell: Shell,
    pub title: String,
    pub body: String,
    pub action: String,
    pub confirm: String,
    pub cancel: String,
}

async fn confirm_delete(
    State(s): State<AppState>,
    staff: Staff,
    Path(name): Path<String>,
) -> PageResult {
    if let Err(r) = staff.need(&s, FORMS_CHANGE).await {
        return Ok(r);
    }
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    let row = svc::get(&mut c, site, &name).await?;
    let f = row.form();
    let (shell, _) = shell(
        &mut c,
        &staff,
        vec![
            Crumb::link(f.label.clone(), href(&name)),
            Crumb::here("Delete"),
        ],
    )
    .await?;
    let body = if row.submission_count == 0 {
        "No one has sent it yet. Pages showing it will show nothing in its place. Deleting it can't be undone.".to_owned()
    } else {
        format!(
            "Its {} and their files are deleted with it, and pages showing it will show nothing in its place. Download them first if you need them. Deleting can't be undone.",
            count(row.submission_count, "answer", "answers")
        )
    };
    html(
        StatusCode::OK,
        crate::timing::render(&ConfirmPage {
            shell,
            title: format!("Delete {}?", f.label),
            body,
            action: format!("{}/delete", href(&name)),
            confirm: "Delete form".into(),
            cancel: href(&name),
        }),
    )
}

async fn delete(State(s): State<AppState>, staff: Staff, Path(name): Path<String>) -> PageResult {
    if let Err(r) = staff.need(&s, FORMS_CHANGE).await {
        return Ok(r);
    }
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let purge = svc::delete(&mut tx, site, &staff.actor, &name).await?;
    tx.commit().await?;
    purge.send();
    Ok(see_other(BASE).into_response())
}
