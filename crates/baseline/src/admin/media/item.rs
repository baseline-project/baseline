//! M03 one file: the picture with its focal point, details, alt text, caption and credit (for a
//! file that is not a picture, its title: the words visitors read as the link to it), the
//! crops and where it is used. M04 (replace the file) and X04 (delete) are dialogs over it,
//! reached by plain links, so nothing needs a script.

use super::{Me, PageError, PageResult, count, dims, html, no_access, shell};
use crate::AppState;
use crate::admin::gate;
use crate::content::Problem;
use crate::media::api::read_multipart;
use crate::media::html::{Pic, crop_thumb, picture, thumb};
use crate::media::{self, Media, ReplaceInput, UpdateInput, derive};
use askama::Template;
use axum::extract::{Multipart, Path, Query, State};
use axum::http::StatusCode;
use baseline_ui::{Crumb, Shell};
use serde::Deserialize;
use std::collections::HashMap;
use uuid::Uuid;

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Params {
    done: String,
    name: String,
}

pub struct CropView {
    pub label: String,
    /// "4:3 · 800 × 600"
    pub shape: String,
    pub thumb: String,
    /// The tile's box, in the crop's shape (at most 60 × 40).
    pub box_w: u32,
    pub box_h: u32,
}

pub struct UsedOn {
    pub title: String,
    pub href: String,
}

/// A collection the file is in (M03's Collections panel).
pub struct InCollection {
    pub id: String,
    pub name: String,
    /// The library, showing only this collection.
    pub href: String,
    pub can_remove: bool,
}

pub enum Dialog {
    Replace {
        error: String,
        keep_alt: bool,
        alt: String,
    },
    Delete,
}

#[derive(Template)]
#[template(path = "admin/media/item.html")]
struct ItemPage {
    shell: Shell,
    id: String,
    title: String,
    filename: String,
    can_edit: bool,
    can_delete: bool,
    notice: String,
    form_error: String,
    is_image: bool,
    kind: &'static str,
    icon: &'static str,
    preview: String,
    file_url: String,
    focal_x: u32,
    focal_y: u32,
    details: Vec<(&'static str, String)>,
    /// A file that is not a picture has a title: the words visitors read as the link to it.
    takes_title: bool,
    title_value: String,
    title_error: String,
    /// The title field's `aria-describedby`: its help, and its problem when it has one.
    title_described: &'static str,
    alt: String,
    decorative: bool,
    alt_error: String,
    focal_error: String,
    caption: String,
    credit: String,
    crops: Vec<CropView>,
    used: Vec<UsedOn>,
    used_more: String,
    in_collections: Vec<InCollection>,
    /// Collections this person can add the file to; empty hides the control.
    add_to: Vec<baseline_ui::Choice>,
    derive_note: String,
    /// "replace", "delete" or "".
    dialog: &'static str,
    d_error: String,
    d_keep_alt: bool,
    d_alt: String,
    // For the dialogs.
    thumb: String,
    dims: String,
    size: String,
    usage_words: String,
    used_words: String,
    replace_href: String,
    delete_href: String,
    delete_title: String,
    current_alt: String,
    accept: String,
}

/// What the form sent, to draw it again with its problems.
#[derive(Default)]
struct Typed {
    title: String,
    alt: String,
    decorative: bool,
    caption: String,
    credit: String,
    title_error: String,
    alt_error: String,
    focal_error: String,
    form_error: String,
}

async fn draw(
    s: &AppState,
    me: &Me,
    m: &Media,
    typed: Option<Typed>,
    notice: String,
    dialog: Option<Dialog>,
) -> Result<ItemPage, Problem> {
    let title = m.title();
    let (shell, used, who, crops, clock, all, mine) = tokio::join!(
        shell(s, me, vec![Crumb::here(title.clone())]),
        media::usage(&s.db, &me.actor, m.id),
        media::principal_name(&s.db, m.uploaded_by),
        async { crate::timing::db(derive::crop_styles(&s.db)).await },
        crate::admin::people::fmt::Clock::load(&s.db),
        media::collections::list(&s.db, &me.actor),
        media::collections::of_media(&s.db, &me.actor, m.id)
    );
    let (all, mine) = (all?, mine?);
    let can_edit = me.can(media::MEDIA_EDIT);
    let in_collections: Vec<InCollection> = mine
        .iter()
        .map(|c| InCollection {
            id: c.id.to_string(),
            name: c.name.clone(),
            href: format!("/admin/media?collection={}&view=list", c.id),
            can_remove: can_edit && c.you_can_add,
        })
        .collect();
    let add_to: Vec<baseline_ui::Choice> = if can_edit {
        all.iter()
            .filter(|c| c.you_can_add && !mine.iter().any(|x| x.id == c.id))
            .enumerate()
            .map(|(i, c)| baseline_ui::Choice::new(&c.id.to_string(), &c.name, "", i == 0))
            .collect()
    } else {
        Vec::new()
    };
    let clock = clock?;
    let used = used?;
    let mut seen = Vec::new();
    let mut list = Vec::new();
    for u in &used {
        if !seen.contains(&u.item_id) {
            seen.push(u.item_id);
            list.push(UsedOn {
                title: u.title.clone(),
                href: format!("/admin/content/{}", u.item_id),
            });
        }
    }
    let shown = 12;
    let used_more = if list.len() > shown {
        format!("and {} more", list.len() - shown)
    } else {
        String::new()
    };
    list.truncate(shown);

    let mut details = vec![("File name", m.filename.clone())];
    details.push(("Kind", format!("{}, {}", m.kind().label(), m.type_label())));
    details.push(("Size", media::human_size(m.size)));
    if !dims(m).is_empty() {
        details.push(("Dimensions", dims(m)));
    }
    let who = who?;
    details.push((
        "Uploaded by",
        if who.is_empty() {
            "Someone removed".into()
        } else {
            who
        },
    ));
    details.push((
        "When",
        // In the site's time zone: "Aug 19, 2025, 10:47 pm".
        m.created_at
            .with_timezone(&clock.offset)
            .format("%b %-d, %Y, %-I:%M %P")
            .to_string(),
    ));
    if !m.credit.is_empty() {
        details.push(("Credit", m.credit.clone()));
    }

    let crops = if m.is_image() {
        crops?
            .into_iter()
            .map(|c| {
                let (w, h) = (c.width.max(1) as f64, c.height.max(1) as f64);
                let scale = (60.0 / w).min(40.0 / h);
                CropView {
                    label: c.label.clone(),
                    shape: format!("{} · {} × {}", c.ratio_label, c.width, c.height),
                    thumb: crop_thumb(m, &c.name).map_or(String::new(), |d| d.url()),
                    box_w: (w * scale).round() as u32,
                    box_h: (h * scale).round() as u32,
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    let derive_note = if m.is_image() && derive::can_derive(&m.ext) && m.ready().is_empty() {
        if m.derive_error.is_empty() {
            "Sizes and crops are being made. Pages show the original until they are ready.".into()
        } else {
            "Sizes and crops could not be made yet; Baseline will try again. Pages show the original.".into()
        }
    } else {
        String::new()
    };
    let t = typed.unwrap_or_else(|| Typed {
        // What the file's links read now: its title, or the name worked out from its file name.
        title: m.title(),
        alt: m.alt_text.clone(),
        decorative: m.decorative,
        caption: m.caption.clone(),
        credit: m.credit.clone(),
        ..Typed::default()
    });
    let usage_words = match list.len() + used_more.len().min(1) {
        0 => "No pages use this file yet".to_string(),
        _ => format!(
            "{} will show the new file",
            count(i64::from(m.usage_count), "page", "pages")
        ),
    };
    let accept = crate::media::sniff::ACCEPTED
        .iter()
        .filter(|a| a.kind == m.kind())
        .map(|a| a.mime)
        .collect::<Vec<_>>()
        .join(",");
    Ok(ItemPage {
        shell,
        id: m.id.to_string(),
        title,
        filename: m.filename.clone(),
        can_edit: me.can(media::MEDIA_EDIT),
        can_delete: me.can(media::MEDIA_DELETE),
        notice,
        form_error: t.form_error,
        is_image: m.is_image(),
        kind: m.kind().as_str(),
        icon: m.kind().icon(),
        preview: if m.is_image() {
            picture(
                m,
                &Pic::new("(min-width: 64rem) 60vw, 100vw")
                    .eager()
                    .class("mi-img"),
            )
        } else {
            String::new()
        },
        file_url: m.url(),
        focal_x: (m.focal_x * 100.0).round() as u32,
        focal_y: (m.focal_y * 100.0).round() as u32,
        details,
        takes_title: m.takes_title(),
        title_value: t.title,
        title_described: if t.title_error.is_empty() {
            "m03-title-help"
        } else {
            "m03-title-help m03-title-error"
        },
        title_error: t.title_error,
        alt: t.alt,
        decorative: t.decorative,
        alt_error: t.alt_error,
        focal_error: t.focal_error,
        caption: t.caption,
        credit: t.credit,
        crops,
        used: list,
        used_more,
        in_collections,
        add_to,
        derive_note,
        dialog: match &dialog {
            Some(Dialog::Replace { .. }) => "replace",
            Some(Dialog::Delete) => "delete",
            None => "",
        },
        d_error: match &dialog {
            Some(Dialog::Replace { error, .. }) => error.clone(),
            _ => String::new(),
        },
        d_keep_alt: !matches!(
            &dialog,
            Some(Dialog::Replace {
                keep_alt: false,
                ..
            })
        ),
        d_alt: match &dialog {
            Some(Dialog::Replace { alt, .. }) => alt.clone(),
            _ => String::new(),
        },
        thumb: thumb(m).map_or(String::new(), |d| d.url()),
        dims: dims(m),
        size: media::human_size(m.size),
        usage_words,
        used_words: count(i64::from(m.usage_count), "page", "pages"),
        replace_href: format!("/admin/media/{}/replace", m.id),
        delete_href: format!("/admin/media/{}/delete", m.id),
        delete_title: format!("Delete {}?", m.filename),
        current_alt: if m.decorative {
            "Decorative: no alt text".into()
        } else if m.alt_text.is_empty() {
            "No alt text yet".into()
        } else {
            m.alt_text.clone()
        },
        accept,
    })
}

fn notice_for(done: &str, name: &str) -> String {
    match done {
        "added" => format!("Added to {name}."),
        "removed" => format!("Taken out of {name}. The file is still in the library."),
        "save" => "Saved.".into(),
        "replace" => "File replaced. Every page that uses it shows the new file.".into(),
        _ => String::new(),
    }
}

pub async fn page(
    State(s): State<AppState>,
    me: Me,
    Path(id): Path<Uuid>,
    Query(p): Query<Params>,
) -> PageResult {
    let m = media::get(&s.db, &me.actor, id).await?;
    let page = draw(&s, &me, &m, None, notice_for(&p.done, &p.name), None).await?;
    html(StatusCode::OK, crate::timing::render(&page))
}

fn pct(v: Option<&String>) -> Result<Option<f32>, ()> {
    match v.map(|s| s.trim()).filter(|s| !s.is_empty()) {
        None => Ok(None),
        Some(s) => match s.trim_end_matches('%').trim().parse::<f32>() {
            Ok(n) if (0.0..=100.0).contains(&n) => Ok(Some(n / 100.0)),
            _ => Err(()),
        },
    }
}

pub async fn save(
    State(s): State<AppState>,
    me: Me,
    Path(id): Path<Uuid>,
    body: String,
) -> PageResult {
    if !me.can(media::MEDIA_EDIT) {
        return Ok(no_access(media::MEDIA_EDIT));
    }
    let m = media::get(&s.db, &me.actor, id).await?;
    let vals: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    let get = |k: &str| vals.get(k).cloned().unwrap_or_default();
    let mut typed = Typed {
        title: get("title"),
        alt: get("alt_text"),
        decorative: vals.contains_key("decorative"),
        caption: get("caption"),
        credit: get("credit"),
        ..Typed::default()
    };
    let (fx, fy) = (pct(vals.get("focal_x")), pct(vals.get("focal_y")));
    if fx.is_err() || fy.is_err() {
        typed.focal_error = "Enter the focal point as percentages from 0 to 100.".into();
        typed.form_error = "Fix the focal point to save.".into();
        let page = draw(&s, &me, &m, Some(typed), String::new(), None).await?;
        return html(
            StatusCode::UNPROCESSABLE_ENTITY,
            crate::timing::render(&page),
        );
    }
    let image = m.is_image();
    let input = UpdateInput {
        // Only when the form carried it: a picture's form has no title.
        title: (m.takes_title() && vals.contains_key("title")).then(|| typed.title.clone()),
        alt_text: image.then(|| typed.alt.clone()),
        decorative: image.then_some(typed.decorative),
        caption: Some(typed.caption.clone()),
        credit: Some(typed.credit.clone()),
        focal_x: if image { fx.unwrap_or(None) } else { None },
        focal_y: if image { fy.unwrap_or(None) } else { None },
        ..UpdateInput::default()
    };
    match media::update(&s.db, &me.actor, id, input).await {
        Ok(_) => Ok(gate::see_other(&format!("/admin/media/{id}?done=save"))),
        Err(e) if e.status == StatusCode::UNPROCESSABLE_ENTITY => {
            for fe in &e.errors {
                if fe.path == "alt_text" && typed.alt_error.is_empty() {
                    typed.alt_error = fe.message.clone();
                } else if fe.path == "title" {
                    typed.title_error = fe.message.clone();
                } else if fe.path.starts_with("focal") {
                    typed.focal_error = fe.message.clone();
                }
            }
            typed.form_error = "Fix the problems below to save.".into();
            let page = draw(&s, &me, &m, Some(typed), String::new(), None).await?;
            html(
                StatusCode::UNPROCESSABLE_ENTITY,
                crate::timing::render(&page),
            )
        }
        Err(e) => Err(PageError(e)),
    }
}

// --- M04 replace ----------------------------------------------------------------------------

pub async fn replace_page(State(s): State<AppState>, me: Me, Path(id): Path<Uuid>) -> PageResult {
    if !me.can(media::MEDIA_EDIT) {
        return Ok(no_access(media::MEDIA_EDIT));
    }
    let m = media::get(&s.db, &me.actor, id).await?;
    let dialog = Dialog::Replace {
        error: String::new(),
        keep_alt: true,
        alt: String::new(),
    };
    let page = draw(&s, &me, &m, None, String::new(), Some(dialog)).await?;
    html(StatusCode::OK, crate::timing::render(&page))
}

pub async fn replace(
    State(s): State<AppState>,
    me: Me,
    Path(id): Path<Uuid>,
    mp: Multipart,
) -> PageResult {
    if !me.can(media::MEDIA_EDIT) {
        return Ok(no_access(media::MEDIA_EDIT));
    }
    let m = media::get(&s.db, &me.actor, id).await?;
    let again = |error: String, keep_alt: bool, alt: String| Dialog::Replace {
        error,
        keep_alt,
        alt,
    };
    let form = match read_multipart(mp).await {
        Ok(f) => f,
        Err(e) => {
            let page = draw(
                &s,
                &me,
                &m,
                None,
                String::new(),
                Some(again(e.title, true, String::new())),
            )
            .await?;
            return html(e.status, crate::timing::render(&page));
        }
    };
    let keep_alt = form.flag("keep_alt");
    let alt = form.get("alt_text").to_string();
    let file = form.files.into_iter().find(|f| f.field == "file");
    let result = match file {
        None => Err(Problem::validation(vec![
            crate::content::error::FieldError::new("file", "required", "Choose the new file."),
        ])),
        Some(f) if f.too_large => Err(Problem::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_large",
            media::too_large_words(f.size),
        )),
        Some(f) => {
            media::replace(
                &s.db,
                &me.actor,
                id,
                ReplaceInput {
                    filename: f.filename,
                    bytes: f.bytes,
                    keep_alt,
                    alt_text: alt.clone(),
                },
            )
            .await
        }
    };
    match result {
        Ok(_) => Ok(gate::see_other(&format!("/admin/media/{id}?done=replace"))),
        Err(e)
            if e.status.is_client_error()
                && e.status != StatusCode::FORBIDDEN
                && e.status != StatusCode::NOT_FOUND =>
        {
            let msg = e
                .errors
                .first()
                .map(|x| x.message.clone())
                .or(e.detail.clone().map(|d| format!("{}. {d}", e.title)))
                .unwrap_or(e.title.clone());
            let page = draw(
                &s,
                &me,
                &m,
                None,
                String::new(),
                Some(again(msg, keep_alt, alt)),
            )
            .await?;
            html(
                StatusCode::UNPROCESSABLE_ENTITY,
                crate::timing::render(&page),
            )
        }
        Err(e) => Err(PageError(e)),
    }
}

// --- X04 delete -----------------------------------------------------------------------------

pub async fn delete_page(State(s): State<AppState>, me: Me, Path(id): Path<Uuid>) -> PageResult {
    if !me.can(media::MEDIA_DELETE) {
        return Ok(no_access(media::MEDIA_DELETE));
    }
    let m = media::get(&s.db, &me.actor, id).await?;
    let page = draw(&s, &me, &m, None, String::new(), Some(Dialog::Delete)).await?;
    html(StatusCode::OK, crate::timing::render(&page))
}

pub async fn delete(State(s): State<AppState>, me: Me, Path(id): Path<Uuid>) -> PageResult {
    if !me.can(media::MEDIA_DELETE) {
        return Ok(no_access(media::MEDIA_DELETE));
    }
    let m = media::get(&s.db, &me.actor, id).await?;
    media::delete(&s.db, &me.actor, id, true).await?;
    Ok(gate::see_other(&format!(
        "/admin/media?done=delete&name={}",
        super::enc(&m.filename)
    )))
}
