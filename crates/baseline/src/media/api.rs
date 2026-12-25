//! Media JSON API, `/api/v1/media/*`. Errors are `application/problem+json`. Every call needs
//! a signed-in [`Actor`] (session cookie or `Authorization: Bearer`) with the permission the
//! service function names. Each route is one operation in [`super::ops`].
//!
//! | Method and path | Operation |
//! |---|---|
//! | `GET /api/v1/media?kind&use&q&collection&page&per_page` | `media.list` |
//! | `POST /api/v1/media` | `media.upload`: multipart (`file`, `alt_text`, `decorative`, `caption`, `credit`) or JSON with `data` in base64 |
//! | `GET /api/v1/media/sizes` | `media.sizes` |
//! | `GET /api/v1/media/{id}` | `media.get`, with where it is used |
//! | `PATCH /api/v1/media/{id}` | `media.update` |
//! | `PUT /api/v1/media/{id}/file` | `media.replace`: multipart or JSON, like upload, plus `keep_alt` |
//! | `DELETE /api/v1/media/{id}?confirm=true` | `media.delete` |
//! | `GET /api/v1/media/{id}/usage` | `media.usage` |
//! | `POST /api/v1/media/{id}/derive` | `media.derive` |
//! | `GET /api/v1/media/collections` | `media.collections.list` |
//! | `POST /api/v1/media/collections` | `media.collections.create` |
//! | `GET /api/v1/media/collections/{id}` | `media.collections.get` |
//! | `PATCH /api/v1/media/collections/{id}` | `media.collections.update`: rename, who can add |
//! | `DELETE /api/v1/media/collections/{id}` | `media.collections.delete` (the files stay) |
//! | `POST /api/v1/media/collections/{id}/items` | `media.collections.add_items` |
//! | `POST /api/v1/media/collections/{id}/items/remove` | `media.collections.remove_items` |

use super::collections as coll;
use super::service::{self as svc, ListQuery, ReplaceInput, UpdateInput, UploadInput, Usage};
use super::{Actor, Kind, Media, html};
use crate::AppState;
use crate::content::Problem;
use crate::content::error::FieldError;
use crate::manifest::{Auth, Body, Kind as RouteKind, Method, Route, Routes};
use axum::Json;
use axum::body::Bytes;
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Path, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, patch, post, put};
use base64::Engine;
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

type ApiResult<T = Response> = Result<T, Problem>;

/// `baseline-loadtest id media 0`: `harbor-ferry-dock.jpg`, used on three pages.
pub const SAMPLE: (&str, &str) = ("id", "364d5d8d-600b-8c0b-b65c-b0f8e42a26c5");

/// `baseline-loadtest id media_collection 0`: Harbor.
pub const SAMPLE_COLLECTION: (&str, &str) = ("id", "e74bb304-c95c-8b2e-ac62-840896a8b752");

/// No such collection: the write routes' sample (404), so the route check changes nothing.
pub const NO_COLLECTION: (&str, &str) = ("id", "01938a00-0000-7000-8000-0000000000ff");

const JSON_BODY: &str = "application/json";

fn read(path: &'static str) -> Route {
    Route {
        path,
        auth: Auth::Editor,
        kind: RouteKind::Json,
        ..Route::GET
    }
}

/// Writes are sent once by the route check, never by the load test (they change the site).
const fn write(method: Method, path: &'static str, data: &'static str) -> Route {
    Route {
        method,
        path,
        auth: Auth::Editor,
        kind: RouteKind::Json,
        body: Some(Body {
            content_type: JSON_BODY,
            data,
        }),
        load_test: false,
        expect_status: 200,
        ..Route::GET
    }
}

/// Upload bodies: the file, base64 or multipart overhead, and the other fields.
pub fn upload_limit() -> usize {
    (super::max_bytes() as usize) * 4 / 3 + 1_000_000
}

pub fn routes(r: Routes) -> Routes {
    let id = &[SAMPLE][..];
    let none = &[NO_COLLECTION][..];
    r.add(read("/api/v1/media"), get(list))
        .add(
            write(Method::Post, "/api/v1/media", "{}"),
            post(upload).layer(DefaultBodyLimit::max(upload_limit())),
        )
        .add(read("/api/v1/media/sizes"), get(sizes))
        .add(
            Route {
                params: id,
                ..read("/api/v1/media/{id}")
            },
            get(one),
        )
        .add(
            Route {
                params: id,
                ..write(Method::Patch, "/api/v1/media/{id}", "{}")
            },
            patch(update),
        )
        .add(
            Route {
                params: id,
                ..write(Method::Put, "/api/v1/media/{id}/file", "{}")
            },
            put(replace).layer(DefaultBodyLimit::max(upload_limit())),
        )
        .add(
            Route {
                params: id,
                body: None,
                ..write(Method::Delete, "/api/v1/media/{id}", "")
            },
            delete(remove),
        )
        .add(
            Route {
                params: id,
                ..read("/api/v1/media/{id}/usage")
            },
            get(usage),
        )
        .add(
            Route {
                params: id,
                ..write(Method::Post, "/api/v1/media/{id}/derive", "")
            },
            post(rederive),
        )
        .add(read("/api/v1/media/collections"), get(collections))
        .add(
            Route {
                expect_status: 422,
                ..write(Method::Post, "/api/v1/media/collections", "{}")
            },
            post(create_collection),
        )
        .add(
            Route {
                params: &[SAMPLE_COLLECTION],
                ..read("/api/v1/media/collections/{id}")
            },
            get(one_collection),
        )
        .add(
            Route {
                params: none,
                expect_status: 404,
                ..write(Method::Patch, "/api/v1/media/collections/{id}", "{}")
            },
            patch(update_collection),
        )
        .add(
            Route {
                params: none,
                body: None,
                expect_status: 404,
                ..write(Method::Delete, "/api/v1/media/collections/{id}", "")
            },
            delete(delete_collection),
        )
        .add(
            Route {
                params: none,
                expect_status: 422,
                ..write(Method::Post, "/api/v1/media/collections/{id}/items", "{}")
            },
            post(add_items),
        )
        .add(
            Route {
                params: none,
                expect_status: 422,
                ..write(
                    Method::Post,
                    "/api/v1/media/collections/{id}/items/remove",
                    "{}",
                )
            },
            post(remove_items),
        )
}

/// A file as the API shows it: the row, its URLs and ready derivatives. `title` is what the
/// file is called ([`Media::title`]): for a file that is not a picture, the words visitors
/// read as the link to it.
pub fn view(m: &Media) -> Value {
    let mut v = serde_json::to_value(m).unwrap_or(Value::Null);
    if let Value::Object(o) = &mut v {
        o.remove("derivatives");
        o.insert("url".into(), json!(m.url()));
        o.insert("title".into(), json!(m.title()));
        o.insert("missing_alt".into(), json!(m.missing_alt()));
        o.insert("thumb_url".into(), json!(html::thumb(m).map(|d| d.url())));
        let ready: Vec<Value> = m
            .ready()
            .iter()
            .map(|d| {
                json!({"name": d.name, "crop": d.crop, "format": d.format, "width": d.width,
                       "height": d.height, "bytes": d.bytes, "url": d.url()})
            })
            .collect();
        o.insert("derivatives".into(), Value::Array(ready));
        if m.is_image() {
            o.insert(
                "html".into(),
                json!(html::picture(m, &html::Pic::new("100vw"))),
            );
        }
    }
    v
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct ListParams {
    kind: String,
    #[serde(rename = "use")]
    usage: String,
    q: String,
    collection: String,
    page: u32,
    per_page: u32,
}

fn list_query(p: &ListParams) -> Result<ListQuery, Problem> {
    let kind = match p.kind.as_str() {
        "" | "all" => None,
        k => Some(Kind::parse(k).ok_or_else(|| {
            Problem::validation(vec![FieldError::new(
                "kind",
                "option",
                "kind is image, document, video or audio.",
            )])
        })?),
    };
    let usage = match p.usage.as_str() {
        "" | "any" => None,
        u => Some(Usage::parse(u).ok_or_else(|| {
            Problem::validation(vec![FieldError::new(
                "use",
                "option",
                "use is used, unused or no_alt.",
            )])
        })?),
    };
    let collection = match p.collection.as_str() {
        "" | "all" => None,
        c => Some(Uuid::parse_str(c).map_err(|_| {
            Problem::validation(vec![FieldError::new(
                "collection",
                "uuid",
                "collection is a collection's id.",
            )])
        })?),
    };
    Ok(ListQuery {
        kind,
        usage,
        q: p.q.clone(),
        collection,
        page: p.page,
        per_page: p.per_page,
    })
}

async fn list(State(s): State<AppState>, actor: Actor, Query(p): Query<ListParams>) -> ApiResult {
    let page = svc::list(&s.db, &actor, &list_query(&p)?).await?;
    let items: Vec<Value> = page.items.iter().map(view).collect();
    Ok(Json(json!({
        "items": items, "total": page.total, "page": page.page, "per_page": page.per_page,
        "counts": page.counts,
    }))
    .into_response())
}

async fn sizes(State(s): State<AppState>, actor: Actor) -> ApiResult {
    Ok(Json(svc::sizes(&s.db, &actor).await?).into_response())
}

async fn one(State(s): State<AppState>, actor: Actor, Path(id): Path<Uuid>) -> ApiResult {
    let m = svc::get(&s.db, &actor, id).await?;
    let used = svc::usage(&s.db, &actor, id).await?;
    let mut v = view(&m);
    v["usage"] = json!(used);
    v["uploaded_by_name"] = json!(svc::principal_name(&s.db, m.uploaded_by).await?);
    let colls = coll::of_media(&s.db, &actor, id).await?;
    v["collections"] = json!(
        colls
            .iter()
            .map(|c| json!({"id": c.id, "name": c.name}))
            .collect::<Vec<_>>()
    );
    Ok(Json(v).into_response())
}

// --- Collections (M05) ----------------------------------------------------------------------

async fn collections(State(s): State<AppState>, actor: Actor) -> ApiResult {
    Ok(Json(json!({ "collections": coll::list(&s.db, &actor).await? })).into_response())
}

async fn one_collection(
    State(s): State<AppState>,
    actor: Actor,
    Path(id): Path<Uuid>,
) -> ApiResult {
    Ok(Json(coll::get(&s.db, &actor, id).await?).into_response())
}

async fn create_collection(State(s): State<AppState>, actor: Actor, body: Bytes) -> ApiResult {
    let input: coll::CreateInput = parse_json(&body)?;
    let c = coll::create(&s.db, &actor, input).await?;
    Ok((StatusCode::CREATED, Json(c)).into_response())
}

async fn update_collection(
    State(s): State<AppState>,
    actor: Actor,
    Path(id): Path<Uuid>,
    body: Bytes,
) -> ApiResult {
    let input: coll::UpdateInput = parse_json(&body)?;
    Ok(Json(coll::update(&s.db, &actor, id, input).await?).into_response())
}

async fn delete_collection(
    State(s): State<AppState>,
    actor: Actor,
    Path(id): Path<Uuid>,
) -> ApiResult {
    coll::delete(&s.db, &actor, id).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn add_items(
    State(s): State<AppState>,
    actor: Actor,
    Path(id): Path<Uuid>,
    body: Bytes,
) -> ApiResult {
    let input: coll::ItemsInput = parse_json(&body)?;
    Ok(Json(coll::add_items(&s.db, &actor, id, input).await?).into_response())
}

async fn remove_items(
    State(s): State<AppState>,
    actor: Actor,
    Path(id): Path<Uuid>,
    body: Bytes,
) -> ApiResult {
    let input: coll::ItemsInput = parse_json(&body)?;
    Ok(Json(coll::remove_items(&s.db, &actor, id, input).await?).into_response())
}

async fn usage(State(s): State<AppState>, actor: Actor, Path(id): Path<Uuid>) -> ApiResult {
    // Another site's file (or none): 404, as for `media.get`.
    svc::get(&s.db, &actor, id).await?;
    Ok(Json(json!({ "items": svc::usage(&s.db, &actor, id).await? })).into_response())
}

fn parse_json<T: for<'de> Deserialize<'de>>(body: &[u8]) -> Result<T, Problem> {
    let b = if body.iter().all(u8::is_ascii_whitespace) {
        &b"{}"[..]
    } else {
        body
    };
    serde_json::from_slice(b)
        .map_err(|e| Problem::bad_request(format!("The body is not valid JSON for this call: {e}")))
}

async fn update(
    State(s): State<AppState>,
    actor: Actor,
    Path(id): Path<Uuid>,
    body: Bytes,
) -> ApiResult {
    let input: UpdateInput = parse_json(&body)?;
    Ok(Json(view(&svc::update(&s.db, &actor, id, input).await?)).into_response())
}

#[derive(Deserialize)]
struct ConfirmParams {
    #[serde(default)]
    confirm: bool,
}

async fn remove(
    State(s): State<AppState>,
    actor: Actor,
    Path(id): Path<Uuid>,
    Query(c): Query<ConfirmParams>,
) -> ApiResult {
    svc::delete(&s.db, &actor, id, c.confirm).await?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn rederive(State(s): State<AppState>, actor: Actor, Path(id): Path<Uuid>) -> ApiResult {
    svc::rederive(&s.db, &actor, id).await?;
    Ok((StatusCode::ACCEPTED, Json(json!({"queued": true}))).into_response())
}

// --- Uploads: multipart or JSON -----------------------------------------------------------

/// A file from a form. Too big a file is kept as its name and size only.
pub struct FilePart {
    pub field: String,
    pub filename: String,
    pub bytes: Bytes,
    pub size: i64,
    pub too_large: bool,
}

/// A multipart form: its text fields and its files.
#[derive(Default)]
pub struct Form {
    pub fields: Vec<(String, String)>,
    pub files: Vec<FilePart>,
}

impl Form {
    pub fn get(&self, k: &str) -> &str {
        self.fields
            .iter()
            .find(|(kk, _)| kk == k)
            .map_or("", |(_, v)| v.as_str())
    }
    pub fn flag(&self, k: &str) -> bool {
        matches!(self.get(k), "on" | "true" | "1" | "yes")
    }
}

/// Read a multipart body, keeping each file whole unless it is over the size limit (then only
/// its size is counted, so the rest of the form still arrives).
pub async fn read_multipart(mut mp: Multipart) -> Result<Form, Problem> {
    let max = super::max_bytes();
    let mut form = Form::default();
    let broken = |e: axum::extract::multipart::MultipartError| {
        let too_big = e.status() == StatusCode::PAYLOAD_TOO_LARGE;
        Problem::new(
            e.status(),
            if too_big { "too_large" } else { "bad_form" },
            if too_big {
                format!(
                    "Send at most {} at once. Upload fewer files at a time.",
                    super::human_size(upload_limit() as i64)
                )
            } else {
                "The upload did not arrive whole. Try again.".to_string()
            },
        )
    };
    while let Some(mut field) = mp.next_field().await.map_err(broken)? {
        let name = field.name().unwrap_or("").to_string();
        match field.file_name().map(str::to_string) {
            Some(filename) => {
                let mut buf: Vec<u8> = Vec::new();
                let mut size: i64 = 0;
                while let Some(chunk) = field.chunk().await.map_err(broken)? {
                    size += chunk.len() as i64;
                    if size <= max {
                        buf.extend_from_slice(&chunk);
                    } else if !buf.is_empty() {
                        buf = Vec::new();
                    }
                }
                if filename.is_empty() && size == 0 {
                    continue; // the browser's "no file chosen"
                }
                form.files.push(FilePart {
                    field: name,
                    filename,
                    too_large: size > max,
                    bytes: Bytes::from(buf),
                    size,
                });
            }
            None => {
                let text = field.text().await.map_err(broken)?;
                form.fields.push((name, text));
            }
        }
    }
    Ok(form)
}

#[derive(Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct UploadJson {
    filename: String,
    /// The file, base64.
    data: String,
    alt_text: String,
    decorative: bool,
    caption: String,
    credit: String,
    keep_alt: Option<bool>,
    /// For a file that is not a picture: the words visitors read as the link to it.
    title: Option<String>,
}

fn decode_b64(s: &str) -> Result<Bytes, Problem> {
    let s: String = s.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    let s = s.split_once("base64,").map_or(s.as_str(), |(_, b)| b);
    base64::engine::general_purpose::STANDARD
        .decode(s)
        .map(Bytes::from)
        .map_err(|_| {
            Problem::validation(vec![FieldError::new(
                "data",
                "base64",
                "data must be the file in base64.",
            )])
        })
}

fn is_multipart(req: &Request) -> bool {
    req.headers()
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("multipart/form-data"))
}

/// One file and its fields, from either body.
struct OneFile {
    filename: String,
    bytes: Bytes,
    alt_text: String,
    decorative: bool,
    caption: String,
    credit: String,
    keep_alt: Option<bool>,
    title: Option<String>,
}

async fn one_file(s: &AppState, req: Request) -> Result<OneFile, Problem> {
    if is_multipart(&req) {
        let mp = Multipart::from_request(req, s)
            .await
            .map_err(|e| Problem::bad_request(e.body_text()))?;
        let form = read_multipart(mp).await?;
        let get = |k: &str| form.get(k).to_string();
        let (alt_text, decorative, caption, credit) = (
            get("alt_text"),
            form.flag("decorative"),
            get("caption"),
            get("credit"),
        );
        let keep_alt = form
            .fields
            .iter()
            .any(|(k, _)| k == "keep_alt")
            .then(|| form.flag("keep_alt"));
        let title = form
            .fields
            .iter()
            .any(|(k, _)| k == "title")
            .then(|| get("title"));
        let Some(f) = form.files.into_iter().find(|f| f.field == "file") else {
            return Err(Problem::validation(vec![FieldError::new(
                "file",
                "required",
                "Send the file in a field called file.",
            )]));
        };
        if f.too_large {
            return Err(Problem::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                "too_large",
                svc::too_large_words(f.size),
            ));
        }
        Ok(OneFile {
            filename: f.filename,
            bytes: f.bytes,
            alt_text,
            decorative,
            caption,
            credit,
            keep_alt,
            title,
        })
    } else {
        let body = Bytes::from_request(req, s)
            .await
            .map_err(|e| Problem::new(e.status(), "bad_body", e.body_text()))?;
        let u: UploadJson = parse_json(&body)?;
        if u.data.is_empty() {
            return Err(Problem::validation(vec![FieldError::new(
                "data",
                "required",
                "Send the file: multipart field file, or data in base64.",
            )]));
        }
        Ok(OneFile {
            filename: u.filename,
            bytes: decode_b64(&u.data)?,
            alt_text: u.alt_text,
            decorative: u.decorative,
            caption: u.caption,
            credit: u.credit,
            keep_alt: u.keep_alt,
            title: u.title,
        })
    }
}

async fn upload(State(s): State<AppState>, actor: Actor, req: Request) -> ApiResult {
    actor.require(super::MEDIA_UPLOAD)?;
    let u = one_file(&s, req).await?;
    let m = svc::upload(
        &s.db,
        &actor,
        UploadInput {
            filename: u.filename,
            bytes: u.bytes,
            alt_text: u.alt_text,
            decorative: u.decorative,
            caption: u.caption,
            credit: u.credit,
            title: u.title.unwrap_or_default(),
            batch: None,
        },
    )
    .await?;
    Ok((StatusCode::CREATED, Json(view(&m))).into_response())
}

async fn replace(
    State(s): State<AppState>,
    actor: Actor,
    Path(id): Path<Uuid>,
    req: Request,
) -> ApiResult {
    actor.require(super::MEDIA_EDIT)?;
    let u = one_file(&s, req).await?;
    if u.title.is_some() {
        // A new file under the same id: a link to it reads as it did.
        return Err(Problem::validation(vec![FieldError::new(
            "title",
            "not_here",
            "Replacing a file keeps its title. Change the title with media.update.",
        )]));
    }
    let m = svc::replace(
        &s.db,
        &actor,
        id,
        ReplaceInput {
            filename: u.filename,
            bytes: u.bytes,
            keep_alt: u.keep_alt.unwrap_or(true),
            alt_text: u.alt_text,
        },
    )
    .await?;
    Ok(Json(view(&m)).into_response())
}
