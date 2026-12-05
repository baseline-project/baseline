//! C04 new content: choose a type, then name the item. It is created as a draft with the
//! type's default sections and opens in the inline editor (C05), where everything else is typed
//! on the page. Only the title is asked first: the item's address is made from it.

use super::edit::{FieldView, field_views};
use super::form::{Posted, read_values};
use super::{
    AdminError, AdminResult, Editor, fmt, icon_or, page_with, render_page, see_other, shell, site,
};
use crate::AppState;
use crate::content::items::{self, CreateInput};
use crate::content::{Problem, types};
use askama::Template;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use baseline_ui::{Crumb, Section, Shell};
use std::collections::HashMap;

pub struct TypeRow {
    pub label: String,
    pub description: String,
    pub icon: String,
    pub count: String,
    pub count_short: String,
    pub href: String,
}

#[derive(Template)]
#[template(path = "admin/content/new.html")]
struct ChoosePage {
    shell: Shell,
    types: Vec<TypeRow>,
}

fn crumbs(shell: Shell, last: Option<&str>) -> Shell {
    let mut c = vec![
        Crumb::link("Content", "/admin/content"),
        Crumb::link("All content", "/admin/content"),
    ];
    match last {
        Some(l) => {
            c.push(Crumb::link("New content", "/admin/content/new"));
            c.push(Crumb::here(l));
        }
        None => c.push(Crumb::here("New content")),
    }
    shell.crumbs(c)
}

pub async fn choose(State(s): State<AppState>, me: Editor) -> AdminResult<Response> {
    me.need(crate::auth::permissions::CONTENT_EDIT)?;
    let site = site(&s.db).await?;
    let mut c = s.db.acquire().await?;
    let all = types::content_types(&mut c).await?;
    let types = all
        .into_iter()
        .map(|t| TypeRow {
            href: format!("/admin/content/new/{}", t.ty.machine_name),
            icon: icon_or(&t.ty.icon, "file-text"),
            count: fmt::count(t.items, "item", "items"),
            count_short: fmt::num(t.items),
            label: t.ty.label,
            description: t.ty.description,
        })
        .collect();
    render_page(&ChoosePage {
        shell: crumbs(shell(&site, &me, Section::Content, "All content"), None),
        types,
    })
}

#[derive(Template)]
#[template(path = "admin/content/new_type.html")]
struct NewPage {
    shell: Shell,
    label: String,
    heading: String,
    action: String,
    title: FieldView,
    sections: String,
}

async fn draw(
    s: &AppState,
    me: &Editor,
    type_name: &str,
    posted: Option<(&Posted, HashMap<String, String>)>,
) -> AdminResult<(StatusCode, NewPage)> {
    let site = site(&s.db).await?;
    let mut c = s.db.acquire().await?;
    let ct = types::content_type(&mut c, type_name)
        .await?
        .ok_or_else(|| Problem::not_found("Content type"))?;
    let sts = types::section_types(&mut c).await?;
    let (values, errors, status) = match posted {
        Some((p, e)) => (
            read_values(p, "v.", &ct.fields),
            e,
            StatusCode::UNPROCESSABLE_ENTITY,
        ),
        None => {
            let mut v = serde_json::Map::new();
            crate::content::validate::apply_defaults(&ct.fields, &mut v);
            (v, HashMap::new(), StatusCode::OK)
        }
    };
    let (title, _) = field_views(&ct.fields, &values, "v.", &errors, false);
    let sections = ct
        .default_sections
        .iter()
        .map(|d| {
            sts.get(&d.section_type)
                .map_or(d.section_type.clone(), |t| t.label.clone())
        })
        .collect::<Vec<_>>()
        .join(", ");
    Ok((
        status,
        NewPage {
            shell: crumbs(
                shell(&site, me, Section::Content, "All content"),
                Some(&ct.label),
            ),
            action: format!("/admin/content/new/{}", ct.machine_name),
            heading: format!("New {}", ct.label.to_lowercase()),
            label: ct.label,
            title,
            sections,
        },
    ))
}

pub async fn form(
    State(s): State<AppState>,
    me: Editor,
    Path(type_name): Path<String>,
) -> AdminResult<Response> {
    me.need(crate::auth::permissions::CONTENT_EDIT)?;
    let (_, p) = draw(&s, &me, &type_name, None).await?;
    render_page(&p)
}

pub async fn create(
    State(s): State<AppState>,
    me: Editor,
    Path(type_name): Path<String>,
    body: String,
) -> AdminResult<Response> {
    me.need(crate::auth::permissions::CONTENT_EDIT)?;
    let posted = Posted::parse(&body);
    let mut c = s.db.acquire().await?;
    let ct = types::content_type(&mut c, &type_name)
        .await?
        .ok_or_else(|| Problem::not_found("Content type"))?;
    drop(c);
    let values = read_values(&posted, "v.", &ct.fields);
    match items::create(
        &s.db,
        &me.actor,
        CreateInput {
            type_name: ct.machine_name.clone(),
            values,
            sections: None,
            path: None,
            message: "Created".into(),
        },
    )
    .await
    {
        Ok(v) => Ok(see_other(&format!(
            "/admin/content/{}/edit?done=create",
            v.id
        ))),
        Err(p) if p.status == StatusCode::UNPROCESSABLE_ENTITY => {
            let errors = super::edit::error_map(&p);
            let (status, page) = draw(&s, &me, &type_name, Some((&posted, errors))).await?;
            page_with(status, &page)
        }
        Err(p) => Err(AdminError::Problem(p)),
    }
}
