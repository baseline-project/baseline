//! M02 upload: choose files (or drop them, with the script), see each one arrive in the queue,
//! and describe each image there before finishing. Without script it is two plain forms: a
//! multipart upload that comes back to this page with the batch's queue, and "Finish upload",
//! which saves the alt text for every image in the batch.

use super::{Me, PageResult, enc, html, no_access, shell};
use crate::AppState;
use crate::admin::gate;
use crate::content::Problem;
use crate::media::api::read_multipart;
use crate::media::{self, Kind, UpdateInput, UploadInput};
use askama::Template;
use axum::Json;
use axum::extract::{Multipart, Query, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use baseline_ui::{Crumb, Shell};
use serde::Deserialize;
use serde_json::json;
use std::collections::HashMap;
use uuid::Uuid;

/// Form values or errors by name.
type Fields = HashMap<String, String>;

/// One request may carry several files of up to the limit each.
pub fn request_limit() -> usize {
    (media::max_bytes() as usize) * 10 + 1_000_000
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct Params {
    batch: String,
    return_to: String,
}

pub struct QueueView {
    pub id: String,
    /// The queue row's id, for Remove.
    pub row: String,
    /// A ready thumbnail, or "".
    pub thumb: String,
    pub filename: String,
    pub meta: String,
    pub icon: &'static str,
    /// A status kind for the mark: `saved` (uploaded) or `failed`.
    pub status: &'static str,
    pub status_label: String,
    pub failed: bool,
    pub is_image: bool,
    pub alt: String,
    pub decorative: bool,
    pub alt_error: String,
}

#[derive(Template)]
#[template(path = "admin/media/upload.html")]
struct UploadPage {
    shell: Shell,
    batch: String,
    return_to: String,
    action: String,
    back_href: String,
    back_label: String,
    rows: Vec<QueueView>,
    queue_title: String,
    remove_action: String,
    limit: String,
    form_error: String,
}

fn safe_return(s: &str) -> String {
    if s.is_empty() {
        String::new()
    } else {
        gate::safe_next(s).unwrap_or_default()
    }
}

fn here(batch: Uuid, return_to: &str) -> String {
    let mut h = format!("/admin/media/upload?batch={batch}");
    if !return_to.is_empty() {
        h.push_str(&format!("&return_to={}", enc(return_to)));
    }
    h
}

async fn draw(
    s: &AppState,
    me: &Me,
    batch: Uuid,
    return_to: &str,
    typed: Option<(&Fields, &Fields)>,
    form_error: String,
) -> Result<UploadPage, Problem> {
    let (shell, rows) = tokio::join!(
        shell(s, me, vec![Crumb::here("Upload")]),
        media::batch(&s.db, &me.actor, batch)
    );
    let rows = rows?;
    let ids: Vec<Uuid> = rows.iter().filter_map(|r| r.media_id).collect();
    let thumbs: HashMap<Uuid, String> = if ids.is_empty() {
        HashMap::new()
    } else {
        media::get_many(&s.db, &me.actor, &ids)
            .await?
            .iter()
            .filter_map(|m| crate::media::html::thumb(m).map(|d| (m.id, d.url())))
            .collect()
    };
    let rows: Vec<QueueView> = rows
        .into_iter()
        .map(|r| {
            let kind = Kind::parse(&r.kind).unwrap_or(Kind::Document);
            let id = r.media_id.map_or(String::new(), |u| u.to_string());
            let failed = r.media_id.is_none();
            let (alt, decorative, alt_error) = match typed {
                Some((vals, errs)) if !id.is_empty() => (
                    vals.get(&format!("alt.{id}")).cloned().unwrap_or_default(),
                    vals.contains_key(&format!("deco.{id}")),
                    errs.get(&id).cloned().unwrap_or_default(),
                ),
                _ => (
                    r.alt_text.clone().unwrap_or_default(),
                    r.decorative.unwrap_or(false),
                    String::new(),
                ),
            };
            let label = match kind {
                Kind::Document => crate::media::sniff::ACCEPTED
                    .iter()
                    .find(|t| {
                        r.filename
                            .to_ascii_lowercase()
                            .ends_with(&format!(".{}", t.ext))
                    })
                    .map_or("Document", |t| t.label),
                k => k.label(),
            };
            QueueView {
                row: r.id.to_string(),
                thumb: r
                    .media_id
                    .and_then(|u| thumbs.get(&u).cloned())
                    .unwrap_or_default(),
                id,
                filename: r.filename,
                meta: format!("{label} · {}", media::human_size(r.size)),
                icon: kind.icon(),
                status: if failed { "failed" } else { "saved" },
                status_label: if failed { r.error } else { "Uploaded".into() },
                failed,
                is_image: kind == Kind::Image && !failed,
                alt,
                decorative,
                alt_error,
            }
        })
        .collect();
    let queue_title = format!(
        "Queue · {}",
        super::count(rows.len() as i64, "file", "files")
    );
    let (back_href, back_label) = if return_to.is_empty() {
        ("/admin/media".to_string(), "Media".to_string())
    } else {
        (return_to.to_string(), "Back".to_string())
    };
    Ok(UploadPage {
        shell,
        batch: batch.to_string(),
        return_to: return_to.to_string(),
        action: here(batch, return_to),
        remove_action: format!(
            "/admin/media/upload/remove?batch={batch}{}",
            if return_to.is_empty() {
                String::new()
            } else {
                format!("&return_to={}", enc(return_to))
            }
        ),
        back_href,
        back_label,
        rows,
        queue_title,
        limit: media::human_size(media::max_bytes()),
        form_error,
    })
}

pub async fn page(State(s): State<AppState>, me: Me, Query(p): Query<Params>) -> PageResult {
    if !me.can(media::MEDIA_UPLOAD) {
        return Ok(no_access(media::MEDIA_UPLOAD));
    }
    let batch = Uuid::parse_str(&p.batch).unwrap_or_else(|_| Uuid::now_v7());
    let page = draw(
        &s,
        &me,
        batch,
        &safe_return(&p.return_to),
        None,
        String::new(),
    )
    .await?;
    html(StatusCode::OK, crate::timing::render(&page))
}

fn wants_json(h: &HeaderMap) -> bool {
    h.get(header::ACCEPT)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("application/json"))
}

/// The upload form (one or many files in `files`); the script sends one file at a time and
/// asks for JSON.
pub async fn receive(
    State(s): State<AppState>,
    me: Me,
    Query(p): Query<Params>,
    headers: HeaderMap,
    mp: Multipart,
) -> Result<Response, super::PageError> {
    if !me.can(media::MEDIA_UPLOAD) {
        return Ok(no_access(media::MEDIA_UPLOAD));
    }
    let batch = Uuid::parse_str(&p.batch).unwrap_or_else(|_| Uuid::now_v7());
    let return_to = safe_return(&p.return_to);
    let json = wants_json(&headers);
    let form = match read_multipart(mp).await {
        Ok(f) => f,
        Err(e) if json => return Ok((e.status, Json(json!({"error": e.title}))).into_response()),
        Err(e) => {
            let page = draw(&s, &me, batch, &return_to, None, e.title).await?;
            return html(e.status, crate::timing::render(&page));
        }
    };
    let alt = form.get("alt_text").to_string();
    let single = form.files.len() == 1;
    let mut results = Vec::new();
    for f in form.files {
        let kind = crate::media::sniff::sniff(&f.bytes[..f.bytes.len().min(8192)])
            .map_or(Kind::Document, |t| t.kind);
        let error = if f.too_large {
            media::too_large_words(f.size)
        } else {
            match media::upload(
                &s.db,
                &me.actor,
                UploadInput {
                    filename: f.filename.clone(),
                    bytes: f.bytes,
                    alt_text: if single { alt.clone() } else { String::new() },
                    batch: Some(batch),
                    ..UploadInput::default()
                },
            )
            .await
            {
                Ok(m) => {
                    results.push(json!({"id": m.id, "filename": m.filename}));
                    continue;
                }
                Err(e) if e.status.is_server_error() => return Err(e.into()),
                Err(e) => match e.kind {
                    "unsupported_type" => {
                        format!("Not a file we accept. Use {}", media::accepted_words())
                    }
                    _ => e
                        .errors
                        .first()
                        .map_or(e.title.clone(), |x| x.message.clone()),
                },
            }
        };
        let mut conn = s.db.acquire().await?;
        media::record_upload(
            &mut conn,
            batch,
            me.id,
            &f.filename
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or("")
                .chars()
                .filter(|c| !c.is_control())
                .take(255)
                .collect::<String>(),
            f.size,
            kind,
            None,
            &error,
        )
        .await?;
        results.push(json!({"filename": f.filename, "error": error}));
    }
    if json {
        return Ok(Json(json!({"batch": batch, "files": results})).into_response());
    }
    Ok(gate::see_other(&here(batch, &return_to)))
}

/// "Finish upload": every image's alt text (or decorative), checked like any edit.
pub async fn finish(State(s): State<AppState>, me: Me, body: String) -> PageResult {
    if !me.can(media::MEDIA_UPLOAD) {
        return Ok(no_access(media::MEDIA_UPLOAD));
    }
    let vals: HashMap<String, String> = url::form_urlencoded::parse(body.as_bytes())
        .into_owned()
        .collect();
    let get = |k: &str| vals.get(k).map_or("", String::as_str);
    let batch = Uuid::parse_str(get("batch")).unwrap_or_else(|_| Uuid::nil());
    let return_to = safe_return(get("return_to"));
    let rows = media::batch(&s.db, &me.actor, batch).await?;
    let mut errs: HashMap<String, String> = HashMap::new();
    let mut added = 0;
    let mut last_image = None;
    for r in &rows {
        let Some(id) = r.media_id else { continue };
        added += 1;
        if r.kind != "image" {
            continue;
        }
        last_image = Some(id);
        let alt = get(&format!("alt.{id}")).to_string();
        let deco = vals.contains_key(&format!("deco.{id}"));
        if r.alt_text.as_deref() == Some(alt.trim())
            && r.decorative == Some(deco)
            && !alt.trim().is_empty()
        {
            continue;
        }
        let input = UpdateInput {
            alt_text: Some(alt),
            decorative: Some(deco),
            ..UpdateInput::default()
        };
        // Finishing needs only upload rights: these are the uploader's own new files.
        let actor = crate::content::Actor::system(me.id);
        if let Err(e) = media::update(&s.db, &actor, id, input).await {
            if e.status.is_server_error() {
                return Err(e.into());
            }
            let msg = e
                .errors
                .first()
                .map_or(e.title.clone(), |x| x.message.clone());
            errs.insert(id.to_string(), msg);
        }
    }
    if !errs.is_empty() {
        let n = errs.len();
        let page = draw(
            &s,
            &me,
            batch,
            &return_to,
            Some((&vals, &errs)),
            if n == 1 {
                "One image needs its alt text fixed before you finish.".into()
            } else {
                format!("{n} images need their alt text fixed before you finish.")
            },
        )
        .await?;
        return html(
            StatusCode::UNPROCESSABLE_ENTITY,
            crate::timing::render(&page),
        );
    }
    if !return_to.is_empty() {
        let sep = if return_to.contains('?') { '&' } else { '?' };
        let to = match last_image.or(rows.iter().rev().find_map(|r| r.media_id)) {
            Some(id) => format!("{return_to}{sep}selected={id}"),
            None => return_to,
        };
        return Ok(gate::see_other(&to));
    }
    Ok(gate::see_other(&format!(
        "/admin/media?done=upload&n={added}"
    )))
}

#[derive(Deserialize, Default)]
#[serde(default)]
pub struct RemoveParams {
    batch: String,
    return_to: String,
    row: String,
}

/// "Remove" on a queue row: a button in the finish form with its own `formaction`.
pub async fn remove(
    State(s): State<AppState>,
    me: Me,
    Query(p): Query<RemoveParams>,
) -> PageResult {
    if !me.can(media::MEDIA_UPLOAD) {
        return Ok(no_access(media::MEDIA_UPLOAD));
    }
    let (Ok(batch), Ok(row)) = (Uuid::parse_str(&p.batch), Uuid::parse_str(&p.row)) else {
        return Ok(gate::see_other("/admin/media/upload"));
    };
    media::remove_from_batch(&s.db, &me.actor, batch, row).await?;
    Ok(gate::see_other(&here(batch, &safe_return(&p.return_to))))
}
