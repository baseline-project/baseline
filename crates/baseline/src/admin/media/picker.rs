//! M06 the media picker. Content editing links here with `return_to` (the page to go back to)
//! and `field` (the field to fill). Choosing a tile is a link back to this page with
//! `selected=<id>`; "Use this image" posts the alt text (an image needs one) and goes back to
//! `return_to?pick=<field>&media=<id>`, which fills the field. No script needed.

use super::{Me, PageResult, Tile, enc, html, tile};
use crate::AppState;
use crate::admin::gate;
use crate::media::{self, Kind, ListQuery, UpdateInput};
use askama::Template;
use axum::extract::{Query, State};
use axum::http::StatusCode;
use baseline_ui::{Choice, PageLink, Shell};
use serde::Deserialize;
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Deserialize, Default, Clone)]
#[serde(default)]
pub struct Params {
    return_to: String,
    field: String,
    q: String,
    kind: String,
    collection: String,
    selected: String,
    page: u32,
}

#[derive(Template)]
#[template(path = "admin/media/picker.html")]
struct PickerPage {
    shell: Shell,
    heading: &'static str,
    return_to: String,
    field: String,
    q: String,
    kinds: Vec<Choice>,
    collections: Vec<Choice>,
    tiles: Vec<Tile>,
    upload_href: String,
    summary: String,
    pages: Vec<PageLink>,
    next_href: String,
    selected: String,
    selected_name: String,
    selected_image: bool,
    alt: String,
    alt_error: String,
    can_edit: bool,
    use_label: &'static str,
}

fn safe_return(s: &str) -> String {
    gate::safe_next(s).unwrap_or_else(|| "/admin/media".into())
}

fn href(p: &Params, page: u32, selected: &str) -> String {
    let mut h = format!(
        "/admin/media/picker?return_to={}&field={}",
        enc(&p.return_to),
        enc(&p.field)
    );
    for (k, v) in [
        ("q", p.q.trim()),
        ("kind", p.kind.as_str()),
        ("collection", p.collection.as_str()),
        ("selected", selected),
    ] {
        if !v.is_empty() {
            h.push_str(&format!("&{k}={}", enc(v)));
        }
    }
    if page > 1 {
        h.push_str(&format!("&page={page}"));
    }
    h
}

async fn draw(
    s: &AppState,
    me: &Me,
    mut p: Params,
    typed_alt: Option<String>,
    alt_error: String,
) -> Result<PickerPage, crate::content::Problem> {
    p.return_to = safe_return(&p.return_to);
    let kind = Kind::parse(&p.kind);
    let names = media::collections::names(&s.db, &me.actor).await?;
    let collection = Uuid::parse_str(&p.collection)
        .ok()
        .filter(|id| names.iter().any(|(c, _)| c == id));
    p.collection = collection.map_or(String::new(), |c| c.to_string());
    let lq = ListQuery {
        kind,
        usage: None,
        q: p.q.trim().to_string(),
        collection,
        page: p.page.max(1),
        per_page: 12,
    };
    let selected = Uuid::parse_str(&p.selected).ok();
    let (shell, page, chosen) = tokio::join!(
        super::shell(s, me, Vec::new()),
        media::list(&s.db, &me.actor, &lq),
        async {
            match selected {
                Some(id) => media::get_many(&s.db, &me.actor, &[id]).await,
                None => Ok(Vec::new()),
            }
        }
    );
    let page = page?;
    let chosen = chosen?.into_iter().next();
    let sel = chosen.as_ref().map_or(String::new(), |m| m.id.to_string());
    // The chosen file comes first, on every page, so it is always in view beside its alt text.
    let mut tiles: Vec<Tile> = Vec::with_capacity(page.items.len() + 1);
    if let Some(m) = &chosen
        && kind.is_none_or(|k| k == m.kind())
    {
        let mut t = tile(m, href(&p, page.page, &sel));
        t.selected = true;
        tiles.push(t);
    }
    tiles.extend(
        page.items
            .iter()
            .filter(|m| m.id.to_string() != sel)
            .map(|m| tile(m, href(&p, page.page, &m.id.to_string()))),
    );
    tiles.truncate(page.per_page as usize);
    let per = i64::from(page.per_page);
    let last = ((page.total + per - 1) / per).max(1) as u32;
    let cur = page.page.min(last);
    let from = i64::from(cur - 1) * per + 1;
    let summary = if page.total == 0 {
        "Nothing matches.".into()
    } else {
        format!(
            "{}–{} of {}",
            super::thousands(from),
            super::thousands((from + per - 1).min(page.total)),
            super::thousands(page.total)
        )
    };
    let pages = if last > 1 {
        (cur.saturating_sub(1).max(1)..=(cur + 1).min(last))
            .map(|n| PageLink {
                number: n,
                href: href(&p, n, &sel),
                current: n == cur,
                wide_only: false,
            })
            .collect()
    } else {
        Vec::new()
    };
    let next_href = if cur < last {
        href(&p, cur + 1, &sel)
    } else {
        String::new()
    };
    let mut kinds = vec![Choice::new("", "All files", "", kind.is_none())];
    kinds.extend(
        Kind::ALL
            .into_iter()
            .map(|k| Choice::new(k.as_str(), k.plural(), "", kind == Some(k))),
    );
    let mut collections = Vec::new();
    if !names.is_empty() {
        collections.push(Choice::new("", "All collections", "", collection.is_none()));
        collections.extend(
            names
                .iter()
                .map(|(id, n)| Choice::new(&id.to_string(), n, "", collection == Some(*id))),
        );
    }
    let upload_href = format!("/admin/media/upload?return_to={}", enc(&href(&p, 1, "")));
    let selected_image = chosen.as_ref().is_some_and(|m| m.is_image());
    Ok(PickerPage {
        shell,
        heading: if kind == Some(Kind::Image) {
            "Choose an image"
        } else {
            "Choose a file"
        },
        return_to: p.return_to.clone(),
        field: p.field.clone(),
        q: p.q.trim().to_string(),
        kinds,
        collections,
        tiles,
        upload_href,
        summary,
        pages,
        next_href,
        selected: sel,
        selected_name: chosen
            .as_ref()
            .map_or(String::new(), |m| m.filename.clone()),
        selected_image,
        alt: typed_alt.unwrap_or_else(|| {
            chosen
                .as_ref()
                .map_or(String::new(), |m| m.alt_text.clone())
        }),
        alt_error,
        can_edit: me.can(media::MEDIA_EDIT),
        use_label: if selected_image {
            "Use this image"
        } else {
            "Use this file"
        },
    })
}

pub async fn page(State(s): State<AppState>, me: Me, Query(p): Query<Params>) -> PageResult {
    let page = draw(&s, &me, p, None, String::new()).await?;
    html(StatusCode::OK, crate::timing::render(&page))
}

pub async fn choose(State(s): State<AppState>, me: Me, body: String) -> PageResult {
    let vals: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    let get = |k: &str| vals.get(k).cloned().unwrap_or_default();
    let p = Params {
        return_to: get("return_to"),
        field: get("field"),
        q: get("q"),
        kind: get("kind"),
        collection: get("collection"),
        selected: get("selected"),
        page: 1,
    };
    let Ok(id) = Uuid::parse_str(&p.selected) else {
        let page = draw(&s, &me, p, None, "Choose a file first.".into()).await?;
        return html(
            StatusCode::UNPROCESSABLE_ENTITY,
            crate::timing::render(&page),
        );
    };
    let m = media::get(&s.db, &me.actor, id).await?;
    if m.is_image() && vals.contains_key("alt_text") {
        let alt = get("alt_text");
        if alt.trim() != m.alt_text || m.missing_alt() {
            let res = if me.can(media::MEDIA_EDIT) {
                media::update(
                    &s.db,
                    &me.actor,
                    id,
                    UpdateInput {
                        alt_text: Some(alt.clone()),
                        decorative: Some(m.decorative && alt.trim().is_empty()),
                        ..UpdateInput::default()
                    },
                )
                .await
                .map(|_| ())
            } else if m.missing_alt() {
                Err(crate::content::Problem::validation(vec![
                    crate::content::error::FieldError::new(
                        "alt_text",
                        "required",
                        "This image has no alt text, and your role cannot add it. Choose another, or ask an editor.",
                    ),
                ]))
            } else {
                Ok(())
            };
            if let Err(e) = res {
                if e.status.is_server_error() {
                    return Err(e.into());
                }
                let msg = e
                    .errors
                    .first()
                    .map_or(e.title.clone(), |x| x.message.clone());
                let page = draw(&s, &me, p, Some(alt), msg).await?;
                return html(
                    StatusCode::UNPROCESSABLE_ENTITY,
                    crate::timing::render(&page),
                );
            }
        }
    }
    let to = safe_return(&p.return_to);
    let frag = to
        .find('#')
        .map(|i| to[i..].to_string())
        .unwrap_or_default();
    let base = to.split('#').next().unwrap_or("").to_string();
    let sep = if base.contains('?') { '&' } else { '?' };
    Ok(gate::see_other(&format!(
        "{base}{sep}pick={}&media={id}{frag}",
        enc(&p.field)
    )))
}
