//! Settings › Stylesheet: whether the site has its own stylesheet, uploading or replacing it
//! and its fonts, and removing it. See `crate::theme::stylesheet`.
//!
//! It works without script: two file inputs (the browser names what was chosen), a tick box
//! for each font the site keeps, and Remove asks first on a page of its own address
//! (`?remove=ask`).
use super::pages::{Frame, check_origin, done_of, frame, param};
use crate::AppState;
use crate::admin::content::fmt;
use crate::admin::gate::{self, SignedIn};
use crate::content::{Actor, Problem};
use crate::media::human_size;
use crate::theme::stylesheet::{self as svc, Bundle, FontInput, Input};
use askama::Template;
use axum::{
    body::Bytes,
    extract::{FromRequest, Multipart, RawQuery, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use baseline_ui::Shell;
use chrono::Utc;

pub const PATH: &str = "/admin/settings/stylesheet";
const PAGE: &str = "Stylesheet";

/// A form post: the largest bundle, and room for the form around it, so one file a little too
/// big is told so by name rather than the whole form being turned away.
pub const UPLOAD_MAX: usize = svc::CSS_MAX + svc::FONTS_MAX * svc::FONT_MAX + 512 * 1024;

/// A font the site has, in the "Fonts to keep" list.
struct FontRow {
    name: String,
    /// "Archivo-Variable.woff2 · 68 KB".
    label: String,
    /// The tick box's id.
    id: String,
    preload: bool,
    kept: bool,
}

/// The bundle the site has now.
struct Now {
    size: String,
    url: String,
    /// "Today, 2:10 pm, by Dana Okafor".
    changed: String,
    fonts: Vec<FontRow>,
}

#[derive(Template)]
#[template(path = "admin/settings/stylesheet.html")]
struct StylesheetPage {
    shell: Shell,
    f: Frame,
    now: Option<Now>,
    /// The first problem with each field, beside it (the summary lists them all).
    css_error: String,
    fonts_error: String,
    confirm_remove: bool,
    css_limit: String,
    font_limit: String,
    fonts_max: usize,
}

impl StylesheetPage {
    fn has_fonts(&self) -> bool {
        self.now.as_ref().is_some_and(|n| !n.fonts.is_empty())
    }

    fn css_help(&self) -> String {
        format!(
            "A .css file, up to {}. It can use the fonts uploaded here, like url(\"fonts/Name.woff2\"), and nothing from other sites: no @import and no other addresses.{}",
            self.css_limit,
            if self.now.is_some() {
                " Leave this empty to keep the stylesheet the site has."
            } else {
                ""
            }
        )
    }

    fn fonts_label(&self) -> &'static str {
        if self.has_fonts() {
            "More fonts"
        } else {
            "Fonts"
        }
    }

    fn fonts_help(&self) -> String {
        format!(
            "woff2 files, up to {} each. A site can have {}.{}",
            self.font_limit,
            self.fonts_max,
            if self.has_fonts() {
                " A file with the name of a font the site has takes its place."
            } else {
                ""
            }
        )
    }

    fn save_label(&self) -> &'static str {
        if self.now.is_some() {
            "Save changes"
        } else {
            "Upload stylesheet"
        }
    }
}

/// What a form sent.
#[derive(Default)]
struct Sent {
    css: Option<Bytes>,
    /// Uploaded fonts: (file name, bytes).
    fonts: Vec<(String, Bytes)>,
    /// The fonts ticked to keep.
    keep: Vec<String>,
    /// The form listed the site's fonts (so an unticked one is to go).
    listed: bool,
}

/// The file's own name, without any folders a browser sent with it.
fn base_name(name: &str) -> String {
    name.rsplit(['/', '\\']).next().unwrap_or("").to_owned()
}

/// Reads the form. `Err` is the words for a form that did not arrive whole or was too big.
async fn read(mut mp: Multipart) -> Result<Sent, (StatusCode, String)> {
    let broken = |e: axum::extract::multipart::MultipartError| {
        if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
            (
                StatusCode::PAYLOAD_TOO_LARGE,
                format!(
                    "That is more than a stylesheet and its fonts can be. The stylesheet can be {}, and each of {} fonts {}.",
                    human_size(svc::CSS_MAX as i64),
                    svc::FONTS_MAX,
                    human_size(svc::FONT_MAX as i64)
                ),
            )
        } else {
            (
                StatusCode::BAD_REQUEST,
                "The upload did not arrive whole. Try again.".to_owned(),
            )
        }
    };
    let mut sent = Sent::default();
    while let Some(field) = mp.next_field().await.map_err(broken)? {
        let name = field.name().unwrap_or("").to_owned();
        match field.file_name().map(base_name) {
            Some(file) => {
                let bytes = field.bytes().await.map_err(broken)?;
                if file.is_empty() && bytes.is_empty() {
                    continue; // the browser's "no file chosen"
                }
                match name.as_str() {
                    "css" => sent.css = Some(bytes),
                    "fonts" => sent.fonts.push((file, bytes)),
                    _ => {}
                }
            }
            None => {
                let text = field.text().await.map_err(broken)?;
                match name.as_str() {
                    "keep" => sent.keep.push(text),
                    "listed" => sent.listed = true,
                    _ => {}
                }
            }
        }
    }
    Ok(sent)
}

fn now_of(b: &Bundle, by: &str, keep: Option<&[String]>) -> Now {
    let at = Utc::now();
    Now {
        size: human_size(b.size),
        url: b.url.clone(),
        changed: if by.is_empty() {
            fmt::when(b.updated_at, at)
        } else {
            format!("{}, by {by}", fmt::when(b.updated_at, at))
        },
        fonts: b
            .fonts
            .iter()
            .enumerate()
            .map(|(i, f)| FontRow {
                label: format!("{} · {}", f.name, human_size(f.size)),
                id: format!("keep-{i}"),
                preload: f.preload,
                kept: keep.is_none_or(|k| k.contains(&f.name)),
                name: f.name.clone(),
            })
            .collect(),
    }
}

/// Draws the page. `keep`: the fonts a form that came back with problems had ticked.
async fn draw(
    s: &AppState,
    f: Frame,
    keep: Option<&[String]>,
    (css_error, fonts_error): (String, String),
    confirm_remove: bool,
    status: StatusCode,
) -> Response {
    let found: Result<_, Problem> = async {
        let mut c = s.db.acquire().await?;
        let site = crate::theme::site_id(&mut c).await?;
        let Some(b) = svc::get(&mut c, site).await? else {
            return Ok(None);
        };
        let by = match b.updated_by {
            Some(id) => crate::admin::editor::name_of(&mut c, id).await,
            None => String::new(),
        };
        Ok(Some(now_of(&b, &by, keep)))
    }
    .await;
    let now = match found {
        Ok(n) => n,
        Err(p) => return gate::internal(p),
    };
    gate::render_status(
        status,
        &StylesheetPage {
            shell: f.shell.clone(),
            confirm_remove: confirm_remove && now.is_some(),
            f,
            now,
            css_error,
            fonts_error,
            css_limit: human_size(svc::CSS_MAX as i64),
            font_limit: human_size(svc::FONT_MAX as i64),
            fonts_max: svc::FONTS_MAX,
        },
    )
}

pub async fn page(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    RawQuery(q): RawQuery,
) -> Response {
    let mut f = match frame(&s, &me, PAGE, "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    f.notice = match done_of(&q).as_str() {
        "saved" => "Saved. Every page of the site uses it now.",
        "removed" => "Removed. Every page of the site is plain HTML again.",
        _ => "",
    }
    .into();
    draw(
        &s,
        f,
        None,
        Default::default(),
        param(&q, "remove") == "ask",
        StatusCode::OK,
    )
    .await
}

/// The form's fields for a problem's path: the stylesheet's input or the fonts'.
fn field_of(path: &str) -> &'static str {
    if path.starts_with("fonts") {
        "fonts"
    } else {
        "css"
    }
}

pub async fn save(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
    req: Request,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    let mut f = match frame(&s, &me, PAGE, "").await {
        Ok(f) => f,
        Err(r) => return r,
    };
    let multipart = headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.starts_with("multipart/form-data"));
    // Anything else (a script, the route check) is a form with nothing chosen.
    let sent = if multipart {
        let read = match Multipart::from_request(req, &s).await {
            Ok(mp) => read(mp).await,
            Err(e) => Err((e.status(), e.body_text())),
        };
        match read {
            Ok(sent) => sent,
            Err((status, words)) => {
                f.error = "Nothing was saved.".into();
                f.problems = vec![("css".into(), words.clone())];
                return draw(&s, f, None, (words, String::new()), false, status).await;
            }
        }
    } else {
        Sent::default()
    };

    let refused = |mut f: Frame, problems: Vec<(String, String)>| {
        let first = |field: &str| {
            problems
                .iter()
                .find(|(id, _)| id == field)
                .map(|(_, m)| m.clone())
                .unwrap_or_default()
        };
        let beside = (first("css"), first("fonts"));
        f.error = "The stylesheet was not saved. Fix these:".into();
        f.problems = problems;
        (f, beside)
    };

    let changes_fonts = sent.listed || !sent.fonts.is_empty();
    let fonts = changes_fonts.then(|| {
        let mut list: Vec<FontInput> = sent
            .keep
            .iter()
            // A file sent with the name of a kept font takes its place.
            .filter(|k| !sent.fonts.iter().any(|(n, _)| n == *k))
            .map(|k| FontInput {
                name: k.clone(),
                bytes: None,
            })
            .collect();
        list.extend(sent.fonts.iter().map(|(n, b)| FontInput {
            name: n.clone(),
            bytes: Some(b.clone()),
        }));
        list
    });
    let keep = sent.listed.then_some(sent.keep.as_slice());
    let input = Input {
        css: sent.css.clone(),
        fonts,
    };
    let actor = Actor::from_principal(&me);
    let done: Result<bool, Problem> = async {
        let mut tx = s.db.begin().await?;
        let site = crate::theme::site_id(&mut tx).await?;
        // Nothing chosen and nothing unticked: say so, rather than "Saved".
        if input.css.is_none() && sent.fonts.is_empty() {
            let has = svc::get(&mut tx, site).await?;
            let same = has.as_ref().is_some_and(|b| {
                !sent.listed || b.fonts.iter().all(|f| sent.keep.contains(&f.name))
            });
            if same {
                return Ok(false);
            }
        }
        let (_, purge) = svc::set(&mut tx, site, &actor, input).await?;
        tx.commit().await?;
        purge.send();
        Ok(true)
    }
    .await;
    match done {
        Ok(true) => gate::see_other(&format!("{PATH}?done=saved")),
        Ok(false) => {
            let (f, beside) = refused(
                f,
                vec![(
                    "css".into(),
                    "Choose a file first: a stylesheet, a font, or both.".into(),
                )],
            );
            draw(&s, f, keep, beside, false, StatusCode::UNPROCESSABLE_ENTITY).await
        }
        Err(p) if p.status == StatusCode::UNPROCESSABLE_ENTITY => {
            let problems = p
                .errors
                .iter()
                .map(|e| (field_of(&e.path).to_owned(), e.message.clone()))
                .collect();
            let (f, beside) = refused(f, problems);
            draw(&s, f, keep, beside, false, StatusCode::UNPROCESSABLE_ENTITY).await
        }
        Err(p) if p.status == StatusCode::FORBIDDEN => gate::forbidden(&s, &me, "Settings").await,
        Err(p) => gate::internal(p),
    }
}

pub async fn remove(
    State(s): State<AppState>,
    SignedIn(me): SignedIn,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_origin(&headers, &s) {
        return r;
    }
    if let Err(r) = frame(&s, &me, PAGE, "").await {
        return r;
    }
    let actor = Actor::from_principal(&me);
    let done: Result<(), Problem> = async {
        let mut tx = s.db.begin().await?;
        let site = crate::theme::site_id(&mut tx).await?;
        let purge = svc::remove(&mut tx, site, &actor).await?;
        tx.commit().await?;
        purge.send();
        Ok(())
    }
    .await;
    match done {
        Ok(()) => gate::see_other(&format!("{PATH}?done=removed")),
        Err(p) if p.status == StatusCode::FORBIDDEN => gate::forbidden(&s, &me, "Settings").await,
        Err(p) => gate::internal(p),
    }
}
