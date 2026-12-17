//! S14: addresses and redirects. Three views on one page (patterns per content type, the
//! redirects list with add, edit and delete, and conflicts), a redirect form, and the X04
//! confirm for deleting a redirect.

use super::dialog::{Confirm, Dialog};
use super::form::{Form, Query};
use super::{
    BASE, Editor, Errors, PAGE, PageResult, count, fixable, html, icon_or_default, page_get, post,
    see_other, shell, thousands,
};
use crate::AppState;
use crate::content::Problem;
use crate::content::items::current_site;
use crate::content::path;
use crate::content::redirects::{self, CreateInput};
use crate::content::types as svc;
use crate::manifest::{Route, Routes};
use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::routing::post as post_route;
use baseline_ui::{ActionItem, Chip, Crumb, PageLink, Shell};
use sqlx::PgConnection;
use uuid::Uuid;

const LIST: &[&str] = &[
    "crates/baseline/templates/admin/structure/addresses.html",
    "crates/baseline/templates/admin/structure/_dialog.html",
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/ui.html",
];
const FORM: &[&str] = &[
    "crates/baseline/templates/admin/structure/redirect.html",
    "crates/baseline-ui/templates/kit/layout.html",
    "crates/baseline-ui/templates/kit/ui.html",
];

/// 25 a page, as C01: a phone shows each redirect as a block of four lines.
const PER_PAGE: i64 = 25;

/// id, from, to, status code, hits, item, principal kind, principal name.
type RedirectDbRow = (
    Uuid,
    String,
    String,
    i16,
    i64,
    Option<Uuid>,
    Option<String>,
    Option<String>,
);

pub fn routes(r: Routes) -> Routes {
    let id = &[("id", super::REDIRECT)][..];
    r.add(
        Route {
            path: "/admin/structure/addresses",
            templates: LIST,
            ..PAGE
        },
        page_get(list),
    )
    .add(
        post(
            "/admin/structure/addresses/patterns",
            "pattern.news=%2Fnews%2F%7Byear%7D%2F%7Btitle%7D",
        ),
        post_route(save_patterns),
    )
    .add(
        Route {
            path: "/admin/structure/addresses/redirects/new",
            templates: FORM,
            ..PAGE
        },
        page_get(new_redirect),
    )
    .add(
        post(
            "/admin/structure/addresses/redirects",
            "from_path=%2Fold&to_path=%2Fabout&status_code=301",
        ),
        post_route(create_redirect),
    )
    .add(
        Route {
            path: "/admin/structure/addresses/redirects/{id}",
            params: id,
            templates: FORM,
            ..PAGE
        },
        page_get(edit_redirect),
    )
    .add(
        Route {
            params: id,
            ..post(
                "/admin/structure/addresses/redirects/{id}",
                "from_path=%2Fabout-us&to_path=%2Fabout&status_code=301",
            )
        },
        post_route(save_redirect),
    )
    .add(
        Route {
            path: "/admin/structure/addresses/redirects/{id}/delete",
            params: id,
            templates: LIST,
            ..PAGE
        },
        page_get(confirm_delete),
    )
    .add(
        Route {
            params: id,
            ..post("/admin/structure/addresses/redirects/{id}/delete", "")
        },
        post_route(delete_redirect),
    )
}

fn base() -> String {
    format!("{BASE}/addresses")
}

pub struct RedirectRow {
    pub from: String,
    pub to: String,
    pub kind: &'static str,
    pub hits: String,
    pub by: String,
    pub by_agent: bool,
    pub actions: Vec<ActionItem>,
}

pub struct PatternRow {
    pub machine: String,
    pub label: String,
    pub icon: String,
    pub pattern: String,
    pub example: String,
    pub error: String,
    pub href: String,
}

pub struct ConflictRow {
    pub kind: &'static str,
    pub detail: String,
    pub fix: String,
}

#[derive(Template)]
#[template(path = "admin/structure/addresses.html")]
struct ListPage {
    shell: Shell,
    show: &'static str,
    chips: Vec<Chip>,
    first_conflict: Option<ConflictRow>,
    redirects: Vec<RedirectRow>,
    summary: String,
    pages: Vec<PageLink>,
    next: String,
    prev: String,
    patterns: Vec<PatternRow>,
    conflicts: Vec<ConflictRow>,
    errors: Errors,
    saved: bool,
    dialog: Option<Dialog>,
}

fn kind_word(code: i16) -> &'static str {
    if code == 302 {
        "Temporary"
    } else {
        "Permanent"
    }
}

async fn conflicts(c: &mut PgConnection, site: Uuid) -> Result<Vec<ConflictRow>, Problem> {
    // Same rules as `redirects::conflicts`, on this request's connection.
    let rows: Vec<(String, Uuid, String)> = crate::timing::db(
        sqlx::query_as(
            r#"SELECT 'shadowed', r.id,
                      r.from_path || ' points to two pages: "' || i.title || '" and ' || r.to_path
                 FROM redirect r JOIN content_item i ON i.site_id = r.site_id AND i.path = r.from_path
                WHERE r.site_id = $1
               UNION ALL
               SELECT 'chain', r.id,
                      r.from_path || ' redirects to ' || r.to_path || ', which redirects to ' || r2.to_path
                 FROM redirect r JOIN redirect r2 ON r2.site_id = r.site_id AND r2.from_path = r.to_path
                WHERE r.site_id = $1
                ORDER BY 3"#,
        )
        .bind(site)
        .fetch_all(&mut *c),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|(k, id, detail)| ConflictRow {
            kind: if k == "chain" { "chain" } else { "shadowed" },
            detail,
            fix: format!("{}/redirects/{id}", base()),
        })
        .collect())
}

async fn patterns(c: &mut PgConnection) -> Result<Vec<PatternRow>, Problem> {
    let rows: Vec<(String, String, String, Option<String>)> = crate::timing::db(
        sqlx::query_as(
            "SELECT machine_name, label, icon, url_pattern FROM content_type WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only()) ORDER BY label",
        )
        .bind(crate::sites::current())
        .fetch_all(&mut *c),
    )
    .await?;
    Ok(rows
        .into_iter()
        .map(|(m, label, icon, p)| {
            let pattern = p.unwrap_or_default();
            PatternRow {
                example: example(&pattern, &m),
                href: format!("{BASE}/content-types/{m}"),
                machine: m,
                label,
                icon: icon_or_default(&icon, "file-text"),
                pattern,
                error: String::new(),
            }
        })
        .collect())
}

fn example(pattern: &str, ty: &str) -> String {
    let p = if pattern.is_empty() {
        "/{title}"
    } else {
        pattern
    };
    if path::check_pattern(p).is_err() {
        return String::new();
    }
    let raw = path::expand(
        p,
        "Apply for a building permit",
        ty,
        Uuid::nil(),
        chrono::Utc::now(),
    );
    path::normalise(&raw).unwrap_or(raw)
}

#[allow(clippy::too_many_arguments)]
async fn render(
    c: &mut PgConnection,
    ed: &Editor,
    q: &Form,
    patterns_override: Option<Vec<PatternRow>>,
    errors: Errors,
    dialog: Option<Dialog>,
    status: StatusCode,
) -> PageResult {
    let (shell, site) = shell(
        c,
        &ed.name,
        &ed.actor,
        "Addresses",
        vec![
            Crumb::link(
                "Addresses",
                baseline_ui::Section::Structure.page_href("Addresses"),
            ),
            Crumb::here("Addresses and redirects"),
        ],
    )
    .await?;
    let show: &'static str = match q.get("show") {
        "patterns" => "patterns",
        "conflicts" => "conflicts",
        _ => "redirects",
    };
    let total: i64 = crate::timing::db(
        sqlx::query_scalar("SELECT count(*) FROM redirect WHERE site_id = $1")
            .bind(site)
            .fetch_one(&mut *c),
    )
    .await?;
    let conflicts = conflicts(c, site).await?;
    let here = base();
    let chips = vec![
        Chip::new(
            "Patterns",
            "",
            &format!("{here}?show=patterns"),
            show == "patterns",
        ),
        Chip::new(
            "Redirects",
            &thousands(total),
            &format!("{here}?show=redirects"),
            show == "redirects",
        ),
        Chip::new(
            "Conflicts",
            &thousands(conflicts.len() as i64),
            &format!("{here}?show=conflicts"),
            show == "conflicts",
        ),
    ];
    let pages_total = ((total + PER_PAGE - 1) / PER_PAGE).max(1);
    let page_no = q
        .get("page")
        .parse::<i64>()
        .unwrap_or(1)
        .clamp(1, pages_total);
    let mut redirects = Vec::new();
    let mut summary = String::new();
    let mut pages = Vec::new();
    let mut next = String::new();
    let mut prev = String::new();
    if show == "redirects" {
        let rows: Vec<RedirectDbRow> = crate::timing::db(
            sqlx::query_as(
                "SELECT r.id, r.from_path, r.to_path, r.status_code, r.hits, r.item_id,
                            p.kind, coalesce(pe.name, a.name)
                       FROM redirect r
                       LEFT JOIN principal p ON p.id = r.created_by
                       LEFT JOIN person pe ON pe.id = r.created_by
                       LEFT JOIN agent a ON a.id = r.created_by
                      WHERE r.site_id = $1
                      ORDER BY r.id DESC
                      LIMIT $2 OFFSET $3",
            )
            .bind(site)
            .bind(PER_PAGE)
            .bind((page_no - 1) * PER_PAGE)
            .fetch_all(&mut *c),
        )
        .await?;
        let start = (page_no - 1) * PER_PAGE;
        summary = if total == 0 {
            String::new()
        } else {
            format!(
                "{}–{} of {}",
                thousands(start + 1),
                thousands(start + rows.len() as i64),
                thousands(total)
            )
        };
        if pages_total > 1 {
            let lo = (page_no - 2).max(1);
            let hi = (lo + 4).min(pages_total);
            for n in lo..=hi {
                pages.push(PageLink {
                    number: n as u32,
                    href: format!("{here}?show=redirects&page={n}"),
                    current: n == page_no,
                    wide_only: (n - page_no).abs() > 1,
                });
            }
            if page_no < pages_total {
                next = format!("{here}?show=redirects&page={}", page_no + 1);
            }
            if page_no > 1 {
                prev = format!("{here}?show=redirects&page={}", page_no - 1);
            }
        }
        redirects = rows
            .into_iter()
            .map(|(id, from, to, code, hits, item, kind, name)| {
                let by_agent = kind.as_deref() == Some("agent");
                let by = match (name, item) {
                    (Some(n), _) => n,
                    (None, Some(_)) => "Address change".into(),
                    (None, None) => "Someone".into(),
                };
                let edit = format!("{here}/redirects/{id}");
                RedirectRow {
                    actions: vec![
                        ActionItem::link("Edit", "pencil", &edit),
                        ActionItem::link("Delete", "trash-2", &format!("{edit}/delete")).danger(),
                    ],
                    from,
                    to,
                    kind: kind_word(code),
                    hits: thousands(hits),
                    by,
                    by_agent,
                }
            })
            .collect();
    }
    let patterns = match patterns_override {
        Some(p) => p,
        None if show == "patterns" => patterns(c).await?,
        None => Vec::new(),
    };
    let first_conflict = conflicts.first().map(|f| ConflictRow {
        kind: f.kind,
        detail: f.detail.clone(),
        fix: f.fix.clone(),
    });
    let page = ListPage {
        shell,
        show,
        chips,
        first_conflict,
        redirects,
        summary,
        pages,
        next,
        prev,
        patterns,
        conflicts: if show == "conflicts" {
            conflicts
        } else {
            Vec::new()
        },
        errors,
        saved: q.has("saved"),
        dialog,
    };
    html(status, crate::timing::render(&page))
}

async fn list(State(s): State<AppState>, ed: Editor, Query(q): Query) -> PageResult {
    let mut c = s.db.acquire().await?;
    render(
        &mut c,
        &ed,
        &q,
        None,
        Errors::default(),
        None,
        StatusCode::OK,
    )
    .await
}

/// Saves every changed pattern; shows them again with errors if any is refused.
async fn save_patterns(State(s): State<AppState>, ed: Editor, form: Form) -> PageResult {
    let mut tx = s.db.begin().await?;
    let names: Vec<String> = crate::timing::db(
        sqlx::query_scalar("SELECT machine_name FROM content_type WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only()) ORDER BY label")
            .bind(crate::sites::current())
            .fetch_all(&mut *tx),
    )
    .await?;
    let everywhere: Vec<String> = crate::timing::db(
        sqlx::query_scalar("SELECT machine_name FROM section_type WHERE allowed_everywhere")
            .fetch_all(&mut *tx),
    )
    .await?;
    let mut errors: Vec<(String, String)> = Vec::new();
    let mut purges = Vec::new();
    for name in &names {
        let Some(v) = form.opt(&format!("pattern.{name}")) else {
            continue;
        };
        let v = v.trim();
        let Some(mut ty) = svc::content_type(&mut tx, name).await? else {
            continue;
        };
        let new = (!v.is_empty()).then(|| v.to_owned());
        if new == ty.url_pattern {
            continue;
        }
        ty.url_pattern = new;
        ty.allowed_section_types.retain(|s| !everywhere.contains(s));
        match svc::save_content_type(&mut tx, ed.id, ty, true).await {
            Ok((_, p)) => purges.push(p),
            Err(p) if fixable(&p) => {
                let msg = p
                    .errors
                    .first()
                    .map_or_else(|| p.title.clone(), |e| e.message.clone());
                errors.push((name.clone(), msg));
            }
            Err(p) => return Err(p.into()),
        }
    }
    if errors.is_empty() {
        tx.commit().await?;
        for p in purges {
            p.send();
        }
        return Ok(see_other(&format!("{}?show=patterns&saved=1", base())));
    }
    drop(tx);
    let mut c = s.db.acquire().await?;
    let mut rows = patterns(&mut c).await?;
    for r in &mut rows {
        if let Some(v) = form.opt(&format!("pattern.{}", r.machine)) {
            r.pattern = v.to_owned();
            r.example = example(v, &r.machine);
        }
        if let Some((_, m)) = errors.iter().find(|(n, _)| *n == r.machine) {
            r.error = m.clone();
        }
    }
    let q = Form::parse("show=patterns");
    let e = Errors {
        by_path: Vec::new(),
        summary: "Some patterns need fixing. Nothing was saved.".into(),
    };
    render(
        &mut c,
        &ed,
        &q,
        Some(rows),
        e,
        None,
        StatusCode::UNPROCESSABLE_ENTITY,
    )
    .await
}

// --- The redirect form ---------------------------------------------------------------------

#[derive(Template)]
#[template(path = "admin/structure/redirect.html")]
struct RedirectPage {
    shell: Shell,
    title: String,
    action: String,
    from_path: String,
    to_path: String,
    permanent: bool,
    hits: String,
    errors: Errors,
}

impl RedirectPage {
    fn err(&self, key: &str) -> String {
        self.errors.get(key)
    }
}

#[allow(clippy::too_many_arguments)]
async fn render_form(
    c: &mut PgConnection,
    ed: &Editor,
    id: Option<Uuid>,
    input: &CreateInput,
    hits: Option<i64>,
    errors: Errors,
    status: StatusCode,
) -> PageResult {
    let title = if id.is_some() {
        "Edit redirect"
    } else {
        "New redirect"
    };
    let (shell, _) = shell(
        c,
        &ed.name,
        &ed.actor,
        "Addresses",
        vec![
            Crumb::link(
                "Addresses",
                baseline_ui::Section::Structure.page_href("Addresses"),
            ),
            Crumb::here(title),
        ],
    )
    .await?;
    let page = RedirectPage {
        shell,
        title: title.into(),
        action: match id {
            Some(id) => format!("{}/redirects/{id}", base()),
            None => format!("{}/redirects", base()),
        },
        from_path: input.from_path.clone(),
        to_path: input.to_path.clone(),
        permanent: input.status_code != 302,
        hits: hits.map_or_else(String::new, |h| {
            format!("Visitors have used it {}.", count(h, "time", "times"))
        }),
        errors,
    };
    html(status, crate::timing::render(&page))
}

fn input(form: &Form) -> CreateInput {
    CreateInput {
        from_path: form.get("from_path").to_owned(),
        to_path: form.get("to_path").to_owned(),
        status_code: if form.get("status_code") == "302" {
            302
        } else {
            301
        },
    }
}

/// A clash (`path_taken`, `loop`, `exists`) is about the from or to address; put it there.
fn redirect_errors(p: &Problem) -> Errors {
    let mut e = Errors::from_problem(p);
    match p.kind {
        "path_taken" | "exists" => e.by_path.push(("from_path".into(), p.title.clone())),
        "loop" => e.by_path.push(("to_path".into(), p.title.clone())),
        _ => {}
    }
    e
}

async fn new_redirect(State(s): State<AppState>, ed: Editor, Query(q): Query) -> PageResult {
    let mut c = s.db.acquire().await?;
    let i = CreateInput {
        from_path: q.get("from").to_owned(),
        to_path: q.get("to").to_owned(),
        status_code: 301,
    };
    render_form(
        &mut c,
        &ed,
        None,
        &i,
        None,
        Errors::default(),
        StatusCode::OK,
    )
    .await
}

async fn create_redirect(State(s): State<AppState>, ed: Editor, form: Form) -> PageResult {
    let i = input(&form);
    match redirects::create(
        &s.db,
        &ed.actor,
        CreateInput {
            from_path: i.from_path.clone(),
            to_path: i.to_path.clone(),
            status_code: i.status_code,
        },
    )
    .await
    {
        Ok(_) => Ok(see_other(&format!("{}?saved=1", base()))),
        Err(p) if fixable(&p) => {
            let mut c = s.db.acquire().await?;
            render_form(
                &mut c,
                &ed,
                None,
                &i,
                None,
                redirect_errors(&p),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
        Err(p) => Err(p.into()),
    }
}

async fn edit_redirect(State(s): State<AppState>, ed: Editor, Path(id): Path<Uuid>) -> PageResult {
    let mut c = s.db.acquire().await?;
    crate::admin::content::redirect_on_this_site(&mut *c, id).await?;
    let r = redirects::get(&mut c, id).await?;
    let i = CreateInput {
        from_path: r.from_path,
        to_path: r.to_path,
        status_code: r.status_code,
    };
    render_form(
        &mut c,
        &ed,
        Some(id),
        &i,
        Some(r.hits),
        Errors::default(),
        StatusCode::OK,
    )
    .await
}

async fn save_redirect(
    State(s): State<AppState>,
    ed: Editor,
    Path(id): Path<Uuid>,
    form: Form,
) -> PageResult {
    crate::admin::content::redirect_on_this_site(&s.db, id).await?;
    let i = input(&form);
    let copy = CreateInput {
        from_path: i.from_path.clone(),
        to_path: i.to_path.clone(),
        status_code: i.status_code,
    };
    match redirects::update(&s.db, &ed.actor, id, copy).await {
        Ok(_) => Ok(see_other(&format!("{}?saved=1", base()))),
        Err(p) if fixable(&p) => {
            let mut c = s.db.acquire().await?;
            render_form(
                &mut c,
                &ed,
                Some(id),
                &i,
                None,
                redirect_errors(&p),
                StatusCode::UNPROCESSABLE_ENTITY,
            )
            .await
        }
        Err(p) => Err(p.into()),
    }
}

async fn confirm_delete(State(s): State<AppState>, ed: Editor, Path(id): Path<Uuid>) -> PageResult {
    let mut c = s.db.acquire().await?;
    crate::admin::content::redirect_on_this_site(&mut *c, id).await?;
    let r = redirects::get(&mut c, id).await?;
    let _ = current_site(&mut c).await?;
    let mut paragraphs = vec![format!(
        "Visitors to {} get Not found instead of {}.",
        r.from_path, r.to_path
    )];
    if r.hits > 0 {
        paragraphs.push(format!(
            "It has been used {}.",
            count(r.hits, "time", "times")
        ));
    }
    if r.item_id.is_some() {
        paragraphs.push("It was made when a page's address changed.".into());
    }
    let dialog = Confirm {
        title: "Delete this redirect?".into(),
        lead: "This redirect stops working now:".into(),
        items: vec![format!("{} → {}", r.from_path, r.to_path)],
        paragraphs,
        action: format!("{}/redirects/{id}/delete", base()),
        hidden: Vec::new(),
        button: "Delete redirect".into(),
        cancel: base(),
        blocked: false,
        links: Vec::new(),
    };
    let q = Form::parse("show=redirects");
    render(
        &mut c,
        &ed,
        &q,
        None,
        Errors::default(),
        Some(Dialog::Confirm(dialog)),
        StatusCode::OK,
    )
    .await
}

async fn delete_redirect(
    State(s): State<AppState>,
    ed: Editor,
    Path(id): Path<Uuid>,
) -> PageResult {
    crate::admin::content::redirect_on_this_site(&s.db, id).await?;
    redirects::delete(&s.db, &ed.actor, id).await?;
    Ok(see_other(&base()))
}
