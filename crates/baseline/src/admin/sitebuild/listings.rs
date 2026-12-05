//! S11 (listings) and S12 (the listing builder), and the delete confirm.
//!
//! The builder is one form. Its definition travels in the form fields; the buttons that change
//! it without saving (add or remove a rule or field, Update preview) submit it as a GET to the
//! same address (`draft=1` marks that), so the preview is a plain GET round trip.

use super::taxonomies::ConfirmPage;
use super::{
    BASE, Editor, PAGE, count, fixable, html, link, page_href, positions, post, see_other, shell,
};
use crate::AppState;
use crate::admin::structure::{Errors, Form, PageResult, Query};
use crate::listings::{self as svc, Context, Filters, Listing, Relative, Rule, Status};
use crate::manifest::{Route, Routes};
use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::{get, post as post_route};
use baseline_ui::{Choice, Crumb, Shell};
use chrono::NaiveDate;
use uuid::Uuid;

const LIST: &[&str] = &["crates/baseline/templates/admin/sitebuild/listings.html"];
const BUILDER: &[&str] = &["crates/baseline/templates/admin/sitebuild/listing.html"];
const CONFIRM: &[&str] = &["crates/baseline/templates/admin/sitebuild/confirm.html"];

pub fn routes(r: Routes) -> Routes {
    let one = &[("name", "latest_news")][..];
    r.add(
        Route {
            path: "/admin/structure/listings",
            templates: LIST,
            ..PAGE
        },
        get(list),
    )
    .add(
        Route {
            path: "/admin/structure/listings/new",
            templates: BUILDER,
            ..PAGE
        },
        get(new),
    )
    .add(
        post(
            "/admin/structure/listings",
            "label=Recent+pages&type=page&sort=newest&per_page=10&field=title",
        ),
        post_route(create),
    )
    .add(
        Route {
            path: "/admin/structure/listings/{name}",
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
                "/admin/structure/listings/{name}",
                "label=Latest+news&type=news&sort=newest&per_page=10&field=title",
            )
        },
        post_route(save),
    )
    .add(
        Route {
            path: "/admin/structure/listings/{name}/delete",
            params: one,
            templates: CONFIRM,
            ..PAGE
        },
        get(confirm_delete),
    )
    .add(
        Route {
            params: one,
            ..post("/admin/structure/listings/{name}/delete", "")
        },
        post_route(delete),
    )
}

fn href(name: &str) -> String {
    format!("{BASE}/listings/{name}")
}

// --- S11 ------------------------------------------------------------------------------------

struct Row {
    href: String,
    label: String,
    shows: String,
    used: String,
    items: String,
    sub: String,
}

#[derive(Template)]
#[template(path = "admin/sitebuild/listings.html")]
struct ListPage {
    shell: Shell,
    rows: Vec<Row>,
    total: String,
}

async fn list(State(s): State<AppState>, ed: Editor) -> PageResult {
    let mut c = s.db.acquire().await?;
    let (shell, site) = shell(&mut c, &ed, "Listings", vec![Crumb::here("Listings")]).await?;
    let all = svc::list(&s.db, site).await?;
    let total = count(all.len() as i64, "listing", "listings");
    let rows = all
        .into_iter()
        .map(|l| Row {
            sub: if l.used_on.is_empty() {
                "Not on a page yet".to_owned()
            } else {
                format!("Used on {}", l.used_on.join(", "))
            },
            href: href(&l.listing.machine_name),
            label: l.listing.label,
            shows: l.shows,
            used: if l.used_on.is_empty() {
                "Not on a page yet".into()
            } else {
                l.used_on.join(", ")
            },
            items: if l.items_now >= svc::ITEMS_CAP {
                format!("{}+", crate::admin::structure::thousands(svc::ITEMS_CAP))
            } else {
                crate::admin::structure::thousands(l.items_now)
            },
        })
        .collect();
    html(
        StatusCode::OK,
        crate::timing::render(&ListPage { shell, rows, total }),
    )
}

// --- S12 ------------------------------------------------------------------------------------

/// The builder's working state: a definition plus what the person typed that isn't valid yet.
struct Draft {
    listing: Listing,
    /// Rules as typed: `(kind, value)`.
    rules: Vec<(String, String)>,
    per_page_text: String,
}

fn draft_of(l: Listing) -> Draft {
    let rules = l
        .filters
        .rules
        .iter()
        .map(|r| {
            (
                match r {
                    Rule::DateField { field, .. } => format!("date_field:{field}"),
                    other => other.kind().to_owned(),
                },
                match r {
                    Rule::Term { term } => term.to_string(),
                    Rule::Author { author } => author.to_string(),
                    Rule::PublishedAfter { date } | Rule::PublishedBefore { date } => {
                        date.to_string()
                    }
                    Rule::DateField { when, .. } => when.key().to_owned(),
                    Rule::Related => String::new(),
                },
            )
        })
        .collect();
    Draft {
        per_page_text: l.per_page.to_string(),
        listing: l,
        rules,
    }
}

/// Reads the form (a POST body or a draft's query string) and applies its button.
fn parse(f: &Form, machine_name: &str, errors: &mut Vec<(String, String)>) -> Draft {
    let kinds = f.all("rule_kind");
    let values = f.all("rule_value");
    let mut rules: Vec<(String, String)> = kinds
        .iter()
        .zip(values.iter().chain(std::iter::repeat(&"")))
        .map(|(k, v)| ((*k).to_owned(), (*v).trim().to_owned()))
        .collect();
    let mut fields: Vec<String> = f.all("field").into_iter().map(str::to_owned).collect();
    // Field order from the position selects (rows that stay keep their order).
    let pos: Vec<Option<usize>> = f.all("field_pos").iter().map(|p| p.parse().ok()).collect();
    if pos.len() == fields.len() {
        let mut stayed = Vec::new();
        let mut moved = Vec::new();
        for (i, name) in fields.into_iter().enumerate() {
            match pos[i] {
                Some(p) if p != i + 1 => moved.push((p, i, name)),
                _ => stayed.push(name),
            }
        }
        moved.sort();
        for (p, _, name) in moved {
            let at = (p.max(1) - 1).min(stayed.len());
            stayed.insert(at, name);
        }
        fields = stayed;
    }
    match f.get("then") {
        "add_rule" => {
            let k = f.get("new_rule");
            if [
                "term",
                "author",
                "published_after",
                "published_before",
                "related",
            ]
            .contains(&k)
            {
                rules.push((k.to_owned(), String::new()));
            } else if k.starts_with("date_field:") {
                rules.push((k.to_owned(), Relative::TodayOrLater.key().to_owned()));
            }
        }
        "add_field" => {
            let k = f.get("new_field");
            if !k.is_empty() && !fields.iter().any(|x| x == k) {
                fields.push(k.to_owned());
            }
        }
        _ => {}
    }
    if let Ok(i) = f.get("remove_rule").parse::<usize>()
        && i < rules.len()
    {
        rules.remove(i);
    }
    if let Ok(i) = f.get("remove_field").parse::<usize>()
        && i < fields.len()
    {
        fields.remove(i);
    }
    let mut typed = Vec::new();
    for (i, (k, v)) in rules.iter().enumerate() {
        let date = |v: &str| NaiveDate::parse_from_str(v, "%Y-%m-%d").ok();
        let rule = match k.as_str() {
            "term" => Uuid::parse_str(v).ok().map(|term| Rule::Term { term }),
            "author" => Uuid::parse_str(v)
                .ok()
                .map(|author| Rule::Author { author }),
            "published_after" => date(v).map(|date| Rule::PublishedAfter { date }),
            "published_before" => date(v).map(|date| Rule::PublishedBefore { date }),
            "related" => Some(Rule::Related),
            other => other.strip_prefix("date_field:").and_then(|field| {
                Relative::parse(v).map(|when| Rule::DateField {
                    field: field.to_owned(),
                    when,
                })
            }),
        };
        match rule {
            Some(r) => typed.push(r),
            None if v.is_empty() => {} // a new rule, not filled in yet: ignored until it is
            None => errors.push((
                format!("rule{i}"),
                "Give this rule a value (dates look like 2026-12-31).".into(),
            )),
        }
    }
    let per_page_text = f.get("per_page").trim().to_owned();
    let per_page = per_page_text.parse::<i32>().unwrap_or(0);
    let ty = f.get("type").trim();
    Draft {
        listing: Listing {
            id: Uuid::nil(),
            machine_name: if machine_name.is_empty() {
                f.get("machine_name").trim().to_owned()
            } else {
                machine_name.to_owned()
            },
            label: f.get("label").trim().to_owned(),
            content_type: (!ty.is_empty()).then(|| ty.to_owned()),
            filters: Filters {
                status: status_of(f),
                rules: typed,
            },
            sort: f.get("sort").to_owned(),
            per_page,
            fields,
        },
        rules,
        per_page_text,
    }
}

/// The status rule: shown only while it is "Published" (choosing "Any status" leaves it out:
/// drafts too, in previews and for agents); New rule › Status adds it back.
fn status_of(f: &Form) -> Status {
    if (f.get("then") == "add_rule" && f.get("new_rule") == "status")
        || f.get("status") == "published"
    {
        Status::Published
    } else {
        Status::Any
    }
}

struct RuleRow {
    index: usize,
    id: String,
    subject: String,
    verb: &'static str,
    kind: String,
    /// "select" or "date"
    widget: &'static str,
    options: Vec<Choice>,
    /// Options in labelled groups, after `options` (terms, by vocabulary).
    groups: Vec<(String, Vec<Choice>)>,
    /// A line under the rule (whose "today" a date rule means).
    note: String,
    value: String,
    error: String,
}

struct FieldRow {
    key: String,
    label: String,
    index: usize,
    positions: Vec<Choice>,
}

struct Card {
    title: String,
    lines: Vec<(String, String)>,
}

#[derive(Template)]
#[template(path = "admin/sitebuild/listing.html")]
struct BuilderPage {
    shell: Shell,
    title: String,
    is_new: bool,
    action: String,
    here: String,
    label_value: String,
    machine_name: String,
    types: Vec<Choice>,
    show_help: String,
    statuses: Vec<Choice>,
    status_published: bool,
    rules: Vec<RuleRow>,
    new_rules: Vec<Choice>,
    sorts: Vec<Choice>,
    fields: Vec<FieldRow>,
    new_fields: Vec<Choice>,
    per_page: String,
    columns: Vec<String>,
    rows: Vec<Vec<String>>,
    cards: Vec<Card>,
    result_count: String,
    /// For related content: which page the preview runs as on.
    as_on: String,
    errors: Errors,
    saved: bool,
    delete_href: String,
}

impl BuilderPage {
    fn err(&self, k: &str) -> String {
        self.errors.get(k)
    }
}

async fn new(State(s): State<AppState>, ed: Editor, Query(q): Query) -> PageResult {
    let mut c = s.db.acquire().await?;
    let mut errs = Vec::new();
    let d = if q.has("draft") {
        parse(&q, "", &mut errs)
    } else {
        draft_of(Listing {
            fields: vec!["title".into(), "published".into()],
            ..Listing::default()
        })
    };
    let errors = typed_errors(errs);
    render(&mut c, &ed, d, true, errors, false, StatusCode::OK).await
}

async fn builder(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
    Query(q): Query,
) -> PageResult {
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    let saved = svc::get(&mut c, site, &name).await?;
    let mut errs = Vec::new();
    let d = if q.has("draft") {
        parse(&q, &name, &mut errs)
    } else {
        draft_of(saved)
    };
    let errors = typed_errors(errs);
    render(
        &mut c,
        &ed,
        d,
        false,
        errors,
        q.has("saved"),
        StatusCode::OK,
    )
    .await
}

fn typed_errors(errs: Vec<(String, String)>) -> Errors {
    let mut e = Errors::default();
    if !errs.is_empty() {
        e.summary = "Some rules need fixing.".into();
        e.by_path = errs;
    }
    e
}

async fn render(
    c: &mut sqlx::PgConnection,
    ed: &Editor,
    d: Draft,
    is_new: bool,
    errors: Errors,
    saved: bool,
    status: StatusCode,
) -> PageResult {
    let l = &d.listing;
    let site = crate::theme::site_id(c).await?;
    let ctx = Context::load(c, site).await?;
    let title = if is_new {
        "New listing".to_owned()
    } else if l.label.is_empty() {
        l.machine_name.clone()
    } else {
        l.label.clone()
    };
    let (shell, _) = shell(
        c,
        ed,
        "Listings",
        vec![
            link(&page_href("Listings"), "Listings"),
            Crumb::here(title.clone()),
        ],
    )
    .await?;
    let ty = l.content_type.as_deref();
    let mut types = vec![Choice::new("", "Any type", "", ty.is_none())];
    for (m, lb, _) in &ctx.types {
        types.push(Choice::new(m, lb, "", ty == Some(m.as_str())));
    }
    let terms = crate::taxonomy::all_terms(c, site).await?;
    let zone: String = crate::timing::db(
        sqlx::query_scalar("SELECT time_zone FROM site WHERE id = $1")
            .bind(site)
            .fetch_one(&mut *c),
    )
    .await?;
    let today_note = format!(
        "Today is the site's date ({}). The listing updates at midnight.",
        crate::admin::content::fmt::zone_place(&zone)
    );
    let rules = d
        .rules
        .iter()
        .enumerate()
        .map(|(i, (k, v))| {
            let mut groups: Vec<(String, Vec<Choice>)> = Vec::new();
            let (subject, verb, widget, options) = match k.as_str() {
                "term" => {
                    // The vocabulary goes in the label and the option groups, so the select
                    // holds only the term's name and fits a phone.
                    let o = vec![Choice::new("", "Choose a term", "", v.is_empty())];
                    let mut subject = "Term".to_owned();
                    for (vocab, t) in &terms {
                        let id = t.term.id.to_string();
                        if &id == v {
                            subject = vocab.clone();
                        }
                        let c = Choice::new(
                            &id,
                            &format!("{}{}", "– ".repeat(t.depth), t.term.name),
                            "",
                            &id == v,
                        );
                        match groups.last_mut() {
                            Some((g, list)) if g == vocab => list.push(c),
                            _ => groups.push((vocab.clone(), vec![c])),
                        }
                    }
                    (subject, "is", "select", o)
                }
                "author" => {
                    let mut o = vec![Choice::new("", "Choose a person", "", v.is_empty())];
                    for (id, name) in &ctx.people {
                        let id = id.to_string();
                        o.push(Choice::new(&id, name, "", &id == v));
                    }
                    ("Author".to_owned(), "is", "select", o)
                }
                "published_after" => ("Published".to_owned(), "on or after", "date", Vec::new()),
                "published_before" => ("Published".to_owned(), "before", "date", Vec::new()),
                "related" => (
                    "Shares a term".to_owned(),
                    "with the page it is on",
                    "none",
                    Vec::new(),
                ),
                other => {
                    let field = other.strip_prefix("date_field:").unwrap_or(other);
                    let o = Relative::ALL
                        .iter()
                        .map(|r| Choice::new(r.key(), r.label(), "", r.key() == v))
                        .collect();
                    (
                        ctx.field_label(ty, &format!("f:{field}")),
                        "is",
                        "select",
                        o,
                    )
                }
            };
            RuleRow {
                index: i,
                id: format!("rule{i}"),
                subject,
                verb,
                kind: k.clone(),
                widget,
                options,
                groups,
                note: if k.starts_with("date_field:") {
                    today_note.clone()
                } else if k == "related" {
                    "Related content: items with any of the page's terms, never the page itself."
                        .to_owned()
                } else {
                    String::new()
                },
                value: v.clone(),
                error: errors.get(&format!("rule{i}")),
            }
        })
        .collect();
    let dates = ctx.date_fields(ty);
    let mut new_rules = vec![
        Choice::new("term", "Term is…", "", true),
        Choice::new("author", "Author is…", "", false),
    ];
    if !l.filters.rules.contains(&Rule::Related) {
        new_rules.push(Choice::new(
            "related",
            "Shares a term with the page it is on (related content)",
            "",
            false,
        ));
    }
    for (name, label) in &dates {
        new_rules.push(Choice::new(
            &format!("date_field:{name}"),
            &format!("{label} is today or later, or before today…"),
            "",
            false,
        ));
    }
    new_rules.push(Choice::new(
        "published_after",
        "Published on or after…",
        "",
        false,
    ));
    new_rules.push(Choice::new(
        "published_before",
        "Published before…",
        "",
        false,
    ));
    if l.filters.status == Status::Any {
        new_rules.push(Choice::new("status", "Status is published", "", false));
    }
    let mut sorts: Vec<Choice> = svc::SORTS
        .iter()
        .map(|(k, lb)| Choice::new(k, lb, "", *k == l.sort))
        .collect();
    for (name, label) in &dates {
        for (key, how) in [
            (format!("f:{name}"), "soonest first"),
            (format!("f:{name}:desc"), "latest first"),
        ] {
            let selected = key == l.sort;
            sorts.push(Choice::new(&key, &format!("{label}, {how}"), "", selected));
        }
    }
    let choices = ctx.field_choices(ty);
    let fields = l
        .fields
        .iter()
        .enumerate()
        .map(|(i, k)| FieldRow {
            key: k.clone(),
            label: ctx.field_label(ty, k),
            index: i,
            positions: positions(l.fields.len(), i + 1),
        })
        .collect();
    let new_fields: Vec<Choice> = choices
        .iter()
        .filter(|(k, _)| !l.fields.contains(k))
        .map(|(k, lb)| Choice::new(k, lb, "", false))
        .collect();
    // The preview: run what's on screen when it is valid enough to run.
    let mut columns = Vec::new();
    let mut rows = Vec::new();
    let mut cards = Vec::new();
    let mut result_count = String::new();
    let runnable = (1..=100).contains(&l.per_page)
        && !l.fields.is_empty()
        && l.fields.iter().all(|f| choices.iter().any(|(k, _)| k == f))
        && ty.is_none_or(|t| ctx.types.iter().any(|x| x.0 == t));
    let mut as_on = String::new();
    if runnable {
        let shown = i64::from(l.per_page).min(25);
        // Related content runs as on an example page.
        let example = if svc::is_related(l) {
            svc::example_page(c, site).await?
        } else {
            None
        };
        let res = match &example {
            Some((id, title)) => {
                as_on = format!("As on \u{201c}{title}\u{201d}, the newest page with a term.");
                crate::theme::CURRENT_ITEM
                    .scope(*id, svc::run(c, site, l, l.filters.status, shown, 0))
                    .await?
            }
            None => svc::run(c, site, l, l.filters.status, shown, 0).await?,
        };
        columns = res.columns.iter().map(|(_, lb)| lb.clone()).collect();
        for r in &res.rows {
            let cells: Vec<String> = r.cells.iter().map(|c| c.text.clone()).collect();
            let mut lines = Vec::new();
            for ((key, lb), cell) in res.columns.iter().zip(&r.cells) {
                if key != "title" && !cell.text.is_empty() {
                    lines.push((lb.clone(), cell.text.clone()));
                }
            }
            cards.push(Card {
                title: r.title.clone(),
                lines,
            });
            rows.push(cells);
        }
        result_count = if res.total == 0 {
            "No results".into()
        } else {
            format!(
                "{} of {}",
                crate::admin::structure::thousands(res.rows.len() as i64),
                count(res.total, "result", "results")
            )
        };
    }
    let here = if is_new {
        format!("{BASE}/listings/new")
    } else {
        href(&l.machine_name)
    };
    let show_help = match ty {
        Some(t) => format!(
            "The kind of content this listing picks from: {}.",
            ctx.type_label(t)
        ),
        None => "The kind of content this listing picks from.".into(),
    };
    html(
        status,
        crate::timing::render(&BuilderPage {
            shell,
            title,
            is_new,
            action: if is_new {
                format!("{BASE}/listings")
            } else {
                here.clone()
            },
            delete_href: format!("{here}/delete"),
            here,
            label_value: l.label.clone(),
            machine_name: l.machine_name.clone(),
            types,
            show_help,
            statuses: vec![
                Choice::new(
                    "published",
                    "Published",
                    "",
                    l.filters.status == Status::Published,
                ),
                Choice::new("any", "Any status", "", l.filters.status == Status::Any),
            ],
            status_published: l.filters.status == Status::Published,
            rules,
            new_rules,
            sorts,
            fields,
            new_fields,
            per_page: d.per_page_text.clone(),
            columns,
            rows,
            cards,
            result_count,
            as_on,
            errors,
            saved,
        }),
    )
}

async fn save_or_create(s: &AppState, ed: &Editor, name: &str, f: Form) -> PageResult {
    let is_new = name.is_empty();
    let mut errs = Vec::new();
    let d = parse(&f, name, &mut errs);
    if !errs.is_empty() {
        let mut c = s.db.acquire().await?;
        return render(
            &mut c,
            ed,
            d,
            is_new,
            typed_errors(errs),
            false,
            StatusCode::UNPROCESSABLE_ENTITY,
        )
        .await;
    }
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    match svc::save(&mut tx, site, &ed.actor, d.listing.clone(), !is_new).await {
        Ok((l, purge)) => {
            tx.commit().await?;
            purge.send();
            Ok(see_other(&format!("{}?saved=1", href(&l.machine_name))))
        }
        Err(p) => {
            drop(tx);
            let errors = fixable(p)?;
            let mut c = s.db.acquire().await?;
            render(
                &mut c,
                ed,
                d,
                is_new,
                errors,
                false,
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
    }
}

async fn create(State(s): State<AppState>, ed: Editor, f: Form) -> PageResult {
    save_or_create(&s, &ed, "", f).await
}

async fn save(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
    f: Form,
) -> PageResult {
    save_or_create(&s, &ed, &name, f).await
}

async fn confirm_delete(
    State(s): State<AppState>,
    ed: Editor,
    Path(name): Path<String>,
) -> PageResult {
    let mut c = s.db.acquire().await?;
    let site = crate::theme::site_id(&mut c).await?;
    let l = svc::get(&mut c, site, &name).await?;
    let used = svc::used_on(&mut c, site, &name).await?;
    let (shell, _) = shell(
        &mut c,
        &ed,
        "Listings",
        vec![
            link(&page_href("Listings"), "Listings"),
            link(&href(&name), &l.label),
            Crumb::here("Delete"),
        ],
    )
    .await?;
    html(
        StatusCode::OK,
        crate::timing::render(&ConfirmPage {
            shell,
            title: format!("Delete {}?", l.label),
            body: if used.is_empty() {
                "No page shows this listing. Deleting it can't be undone.".into()
            } else {
                format!(
                    "{} show it and will show nothing in its place: {}.",
                    count(used.len() as i64, "place", "places"),
                    used.join(", ")
                )
            },
            action: format!("{}/delete", href(&name)),
            confirm: "Delete listing".into(),
            cancel: href(&name),
        }),
    )
}

async fn delete(State(s): State<AppState>, ed: Editor, Path(name): Path<String>) -> PageResult {
    let mut tx = s.db.begin().await?;
    let site = crate::theme::site_id(&mut tx).await?;
    let purge = svc::delete(&mut tx, site, &ed.actor, &name).await?;
    tx.commit().await?;
    purge.send();
    Ok(see_other(&page_href("Listings")))
}
