//! Every media operation, one function each with a typed input. Each takes an [`Actor`] and
//! checks its permission before anything else, so the JSON API, the admin screens and MCP
//! tools are held to the same rules. Errors are [`Problem`]s (problem+json in the API).

use super::{COLUMNS, Kind, Media, derive, keys, sniff};
use crate::content::error::FieldError;
use crate::content::{Actor, Problem, audit};
use crate::permissions as perm;
use crate::timing;
use axum::body::Bytes;
use axum::http::StatusCode;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub type Result<T, E = Problem> = std::result::Result<T, E>;

// --- Reading ------------------------------------------------------------------------------

/// A use filter for the library.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Usage {
    /// Used by at least one item.
    Used,
    /// "Not used anywhere".
    Unused,
    /// "Missing alt text": images with none, not marked decorative.
    NoAlt,
}

impl Usage {
    pub fn as_str(self) -> &'static str {
        match self {
            Usage::Used => "used",
            Usage::Unused => "unused",
            Usage::NoAlt => "no_alt",
        }
    }
    pub fn parse(s: &str) -> Option<Usage> {
        [Usage::Used, Usage::Unused, Usage::NoAlt]
            .into_iter()
            .find(|u| u.as_str() == s)
    }
}

/// `media.list` input.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
pub struct ListQuery {
    pub kind: Option<Kind>,
    #[serde(rename = "use")]
    pub usage: Option<Usage>,
    /// Matches file names and alt text.
    pub q: String,
    /// Only files in this collection (M05).
    pub collection: Option<Uuid>,
    /// 1-based.
    pub page: u32,
    /// 1 to 100; default 18.
    pub per_page: u32,
}

/// How many files each library filter has.
#[derive(Clone, Debug, Default, Serialize, sqlx::FromRow)]
pub struct Counts {
    pub all: i64,
    pub image: i64,
    pub document: i64,
    pub video: i64,
    pub audio: i64,
    pub unused: i64,
    pub no_alt: i64,
}

impl Counts {
    pub fn of(&self, k: Kind) -> i64 {
        match k {
            Kind::Image => self.image,
            Kind::Document => self.document,
            Kind::Video => self.video,
            Kind::Audio => self.audio,
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct ListPage {
    pub items: Vec<Media>,
    /// Files matching the filters.
    pub total: i64,
    pub page: u32,
    pub per_page: u32,
    pub counts: Counts,
}

async fn site(conn: &mut PgConnection) -> Result<Uuid> {
    crate::content::items::current_site(conn).await
}

/// "This site" for a query that binds [`crate::sites::current`] as `$2`: the request's (or
/// job's) site, or outside any scope the only one. Another site's file is a missing one.
const THIS_SITE: &str = "site_id = COALESCE($2::uuid, site_only())";

/// `media.list`: the library, newest first.
pub async fn list(db: &PgPool, actor: &Actor, q: &ListQuery) -> Result<ListPage> {
    actor.require(perm::MEDIA_VIEW)?;
    let mut conn = db.acquire().await?;
    let site = site(&mut conn).await?;
    let per_page = if q.per_page == 0 {
        18
    } else {
        q.per_page.min(100)
    };
    let page = q.page.max(1);
    // In a collection, the counts are the collection's.
    const IN_COLLECTION: &str =
        " AND id IN (SELECT media_id FROM media_collection_item WHERE collection_id = $2)";
    let counts: Counts = timing::db(
        sqlx::query_as(&format!(
            "SELECT count(*) AS all,
                    count(*) FILTER (WHERE kind = 'image') AS image,
                    count(*) FILTER (WHERE kind = 'document') AS document,
                    count(*) FILTER (WHERE kind = 'video') AS video,
                    count(*) FILTER (WHERE kind = 'audio') AS audio,
                    count(*) FILTER (WHERE usage_count = 0) AS unused,
                    count(*) FILTER (WHERE kind = 'image' AND alt_text = '' AND NOT decorative) AS no_alt
               FROM media WHERE site_id = $1{}",
            if q.collection.is_some() { IN_COLLECTION } else { "" }
        ))
        .bind(site)
        .bind(q.collection)
        .fetch_one(&mut *conn),
    )
    .await?;

    // Fixed fragments only; every value is bound.
    let mut wh = String::from("site_id = $1");
    if q.kind.is_some() {
        wh.push_str(" AND kind = $2");
    }
    match q.usage {
        Some(Usage::Used) => wh.push_str(" AND usage_count > 0"),
        Some(Usage::Unused) => wh.push_str(" AND usage_count = 0"),
        Some(Usage::NoAlt) => {
            wh.push_str(" AND kind = 'image' AND alt_text = '' AND NOT decorative")
        }
        None => {}
    }
    let term = q.q.trim();
    if !term.is_empty() {
        wh.push_str(" AND (filename || ' ' || alt_text) ILIKE $3");
    }
    if q.collection.is_some() {
        wh.push_str(
            " AND id IN (SELECT media_id FROM media_collection_item WHERE collection_id = $4)",
        );
    }
    let like = format!(
        "%{}%",
        term.replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_")
    );
    let kind = q.kind.map(Kind::as_str).unwrap_or("");
    let total = match (q.kind, q.usage, term.is_empty()) {
        (None, None, true) => counts.all,
        (Some(k), None, true) => counts.of(k),
        (None, Some(Usage::Unused), true) => counts.unused,
        (None, Some(Usage::Used), true) => counts.all - counts.unused,
        (None, Some(Usage::NoAlt), true) => counts.no_alt,
        _ => {
            timing::db(
                sqlx::query_scalar::<_, i64>(&format!("SELECT count(*) FROM media WHERE {wh}"))
                    .bind(site)
                    .bind(kind)
                    .bind(&like)
                    .bind(q.collection)
                    .fetch_one(&mut *conn),
            )
            .await?
        }
    };
    let sql = format!(
        "SELECT {COLUMNS} FROM media WHERE {wh} ORDER BY created_at DESC, id DESC LIMIT $5 OFFSET $6"
    );
    let items: Vec<Media> = timing::db(
        sqlx::query_as(&sql)
            .bind(site)
            .bind(kind)
            .bind(&like)
            .bind(q.collection)
            .bind(i64::from(per_page))
            .bind(i64::from(page - 1) * i64::from(per_page))
            .fetch_all(&mut *conn),
    )
    .await?;
    Ok(ListPage {
        items,
        total,
        page,
        per_page,
        counts,
    })
}

async fn load(conn: &mut PgConnection, id: Uuid) -> Result<Media> {
    let sql = format!("SELECT {COLUMNS} FROM media WHERE id = $1 AND {THIS_SITE}");
    timing::db(
        sqlx::query_as(&sql)
            .bind(id)
            .bind(crate::sites::current())
            .fetch_optional(conn),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Media"))
}

/// `media.get`: one file.
pub async fn get(db: &PgPool, actor: &Actor, id: Uuid) -> Result<Media> {
    actor.require(perm::MEDIA_VIEW)?;
    load(&mut *db.acquire().await?, id).await
}

/// Several files by id, in no order (the picker's current choice, content rendering).
pub async fn get_many(db: &PgPool, actor: &Actor, ids: &[Uuid]) -> Result<Vec<Media>> {
    actor.require(perm::MEDIA_VIEW)?;
    let sql = format!("SELECT {COLUMNS} FROM media WHERE id = ANY ($1) AND {THIS_SITE}");
    Ok(timing::db(
        sqlx::query_as(&sql)
            .bind(ids)
            .bind(crate::sites::current())
            .fetch_all(db),
    )
    .await?)
}

/// One place a file is used.
#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct UsageRow {
    pub item_id: Uuid,
    pub title: String,
    pub path: String,
    pub status: String,
    /// The section's id, or "" for the item's own field.
    pub section: String,
    pub field: String,
}

/// `media.usage`: the items (not in the trash) that use a file, by title.
pub async fn usage(db: &PgPool, actor: &Actor, id: Uuid) -> Result<Vec<UsageRow>> {
    actor.require(perm::MEDIA_VIEW)?;
    Ok(timing::db(
        sqlx::query_as(
            "SELECT u.item_id, i.title, i.path, i.status, u.section, u.field
               FROM media_usage u JOIN content_item i ON i.id = u.item_id
              WHERE u.media_id = $1 AND i.site_id = COALESCE($2::uuid, site_only())
              ORDER BY i.title, i.id, u.section, u.field
              LIMIT 500",
        )
        .bind(id)
        .bind(crate::sites::current())
        .fetch_all(db),
    )
    .await?)
}

/// Sizes and crops, for `media.sizes`.
#[derive(Clone, Debug, Serialize)]
pub struct Sizes {
    pub sizes: Vec<derive::Size>,
    pub crops: Vec<derive::CropStyle>,
    pub max_bytes: i64,
    pub accepted: Vec<&'static str>,
}

/// `media.sizes`: the named image sizes and crops, the size limit and the accepted types.
pub async fn sizes(db: &PgPool, actor: &Actor) -> Result<Sizes> {
    actor.require(perm::MEDIA_VIEW)?;
    Ok(Sizes {
        sizes: timing::db(derive::sizes(db)).await?,
        crops: timing::db(derive::crop_styles(db)).await?,
        max_bytes: super::max_bytes(),
        accepted: sniff::ACCEPTED.iter().map(|t| t.mime).collect(),
    })
}

/// The principal's display name (person or agent), for "Uploaded by".
pub async fn principal_name(db: &PgPool, id: Uuid) -> Result<String> {
    Ok(timing::db(
        sqlx::query_scalar::<_, String>(
            "SELECT coalesce((SELECT nullif(name, '') FROM person WHERE id = $1),
                             (SELECT name FROM agent WHERE id = $1), '')",
        )
        .bind(id)
        .fetch_one(db),
    )
    .await?)
}

// --- Checks -------------------------------------------------------------------------------

/// The accessibility checker's image rules on an alt text (filler words, the file name as alt,
/// a description that only repeats the caption). Each problem is a field error on `alt_text`.
pub fn alt_problems(alt: &str, filename: &str, caption: &str) -> Vec<FieldError> {
    use crate::content::html::escape;
    let alt = alt.trim();
    if alt.is_empty() {
        return Vec::new();
    }
    let img = format!(
        "<img src=\"/media/{}\" alt=\"{}\">",
        escape(filename),
        escape(alt)
    );
    let html = if caption.trim().is_empty() {
        img
    } else {
        format!(
            "<figure>{img}<figcaption>{}</figcaption></figure>",
            escape(caption.trim())
        )
    };
    let report = baseline_a11y::check(&html, &baseline_a11y::Context::fragment());
    report
        .issues
        .iter()
        .filter(|i| i.rule.starts_with("img-") && i.severity != baseline_a11y::Severity::Notice)
        .map(|i| {
            FieldError::new(
                "alt_text",
                "a11y",
                format!("{} {}", i.message.trim(), i.fix.trim())
                    .trim()
                    .to_string(),
            )
        })
        .collect()
}

fn check_alt(
    kind: Kind,
    alt: &str,
    decorative: bool,
    filename: &str,
    caption: &str,
) -> Vec<FieldError> {
    let mut errs = Vec::new();
    if alt.chars().count() > 1000 {
        errs.push(FieldError::new(
            "alt_text",
            "too_long",
            "Keep alt text under 1,000 characters. Put a longer description in the caption.",
        ));
    }
    if kind == Kind::Image && !decorative && alt.trim().is_empty() {
        errs.push(FieldError::new(
            "alt_text",
            "required",
            "Describe the image for people who cannot see it, or mark it as decorative.",
        ));
    }
    if !decorative {
        errs.extend(alt_problems(alt, filename, caption));
    }
    errs
}

fn too_large(size: i64) -> Problem {
    Problem::new(
        StatusCode::PAYLOAD_TOO_LARGE,
        "too_large",
        too_large_words(size),
    )
}

/// "Too large: 48 MB, limit 25 MB"
pub fn too_large_words(size: i64) -> String {
    format!(
        "Too large: {}, limit {}",
        super::human_size(size),
        super::human_size(super::max_bytes())
    )
}

/// "JPG, PNG, GIF, … and FLAC"
pub fn accepted_words() -> String {
    let mut seen: Vec<&str> = Vec::new();
    for t in sniff::ACCEPTED {
        let w = if t.label == "JPEG" { "JPG" } else { t.label };
        if !seen.contains(&w) {
            seen.push(w);
        }
    }
    match seen.split_last() {
        Some((last, rest)) if !rest.is_empty() => format!("{} and {last}", rest.join(", ")),
        _ => seen.join(""),
    }
}

fn unsupported() -> Problem {
    Problem::new(
        StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "unsupported_type",
        "This kind of file cannot be uploaded",
    )
    .detail(format!("You can add {} files.", accepted_words()))
}

/// The name to keep: no folders, no control characters, at most 255 bytes, and an extension
/// that matches what the file really is.
pub fn clean_filename(raw: &str, ext: &str) -> String {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let mut name: String = base
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .trim_start_matches('.')
        .to_string();
    let (stem, given) = match name.rsplit_once('.') {
        Some((s, e)) => (s.to_string(), e.to_ascii_lowercase()),
        None => (name.clone(), String::new()),
    };
    let same = given == ext
        || (ext == "jpg" && given == "jpeg")
        || (ext == "mov" && given == "qt")
        || (ext == "m4a" && given == "mp4");
    let stem = if stem.is_empty() {
        "file".to_string()
    } else {
        stem
    };
    name = if same {
        format!("{stem}.{given}")
    } else {
        format!("{stem}.{ext}")
    };
    while name.len() > 255 {
        let cut = name.len() - 255;
        let (s, e) = name.rsplit_once('.').unwrap_or((&name, ""));
        let keep = s.len().saturating_sub(cut);
        let mut s = s.to_string();
        while !s.is_char_boundary(keep.min(s.len())) {
            s.pop();
        }
        s.truncate(keep);
        name = format!("{s}.{e}");
    }
    name
}

/// What the bytes are, their hash and size in pixels; refuses what is too big or not accepted.
pub struct Checked {
    pub sniffed: sniff::Sniffed,
    pub sha256: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
}

pub async fn check_file(bytes: &Bytes) -> Result<Checked> {
    let size = bytes.len() as i64;
    if size > super::max_bytes() {
        return Err(too_large(size));
    }
    if size == 0 {
        return Err(Problem::validation(vec![FieldError::new(
            "file",
            "empty",
            "The file is empty.",
        )]));
    }
    let sniffed = sniff::sniff(&bytes[..bytes.len().min(8192)]).ok_or_else(unsupported)?;
    let b = bytes.clone();
    let (sha, dims) = tokio::task::spawn_blocking(move || {
        let sha = super::store::hex(&Sha256::digest(&b));
        let dims = if sniffed.kind == Kind::Image {
            derive::dimensions(&b)
        } else {
            None
        };
        (sha, dims)
    })
    .await
    .map_err(|e| {
        tracing::error!(error = %e, "checking an upload failed");
        Problem::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "Something went wrong on our side. Try again.",
        )
    })?;
    if let Some((w, h)) = dims
        && !derive::fits(w, h)
    {
        return Err(Problem::validation(vec![FieldError::new(
            "file",
            "too_many_pixels",
            format!(
                "This image is {w} × {h} pixels. The most Baseline takes is {} megapixels: make it smaller and upload it again.",
                derive::MAX_PIXELS / 1_000_000
            ),
        )]));
    }
    Ok(Checked {
        sniffed,
        sha256: sha,
        width: dims.map(|d| d.0 as i32),
        height: dims.map(|d| d.1 as i32),
    })
}

async fn store_original(c: &Checked, bytes: Bytes) -> Result<()> {
    let key = keys::original(&c.sha256, c.sniffed.ext);
    let st = super::store();
    let have = st.exists(&key).await.unwrap_or(false);
    if !have {
        st.put(&key, bytes, c.sniffed.mime).await.map_err(|e| {
            tracing::error!(error = %e, key, "media store write failed");
            Problem::new(
                StatusCode::SERVICE_UNAVAILABLE,
                "store_unavailable",
                "The file could not be saved. Try again in a minute.",
            )
        })?;
    }
    Ok(())
}

// --- Writing ------------------------------------------------------------------------------

/// `media.upload` input.
#[derive(Clone, Debug, Default)]
pub struct UploadInput {
    pub filename: String,
    pub bytes: Bytes,
    pub alt_text: String,
    pub decorative: bool,
    pub caption: String,
    pub credit: String,
    /// For a file that is not a picture: the words visitors read as the link to it. Empty: the
    /// name worked out from the file's name.
    pub title: String,
    /// The upload screen's batch (M02), to list this file in its queue.
    pub batch: Option<Uuid>,
}

/// A title as it is kept: one line, single spaces. `Err` with the field's problem when it is
/// given for a picture or is too long.
fn checked_title(kind: Kind, raw: &str) -> std::result::Result<String, FieldError> {
    let title = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if kind == Kind::Image {
        return if title.is_empty() {
            Ok(title)
        } else {
            Err(FieldError::new(
                "title",
                "not_for_pictures",
                "A picture has no title. Describe it in its alt text.",
            ))
        };
    }
    if title.chars().count() > super::TITLE_MAX {
        return Err(FieldError::new(
            "title",
            "too_long",
            format!(
                "Keep the title to {} characters or fewer.",
                super::TITLE_MAX
            ),
        ));
    }
    Ok(title)
}

#[cfg(feature = "manage")]
/// `media.upload`: store a file and add it to the library. Images get their derivatives from
/// the background queue. Alt text is checked if given; an image without any shows as "Missing
/// alt text" until it gets one. A file that is not a picture gets its title: the one given,
/// else the name worked out from its file name.
pub async fn upload(db: &PgPool, actor: &Actor, input: UploadInput) -> Result<Media> {
    actor.require(perm::MEDIA_UPLOAD)?;
    let c = check_file(&input.bytes).await?;
    let filename = clean_filename(&input.filename, c.sniffed.ext);
    let title = match checked_title(c.sniffed.kind, &input.title) {
        Ok(t) if t.is_empty() && c.sniffed.kind != Kind::Image => {
            super::title_from_filename(&filename)
        }
        Ok(t) => t,
        Err(e) => return Err(Problem::validation(vec![e])),
    };
    let alt = input.alt_text.trim().to_string();
    if !alt.is_empty() || input.decorative {
        let errs: Vec<FieldError> = check_alt(
            c.sniffed.kind,
            &alt,
            input.decorative,
            &filename,
            &input.caption,
        )
        .into_iter()
        .filter(|e| e.code != "required")
        .collect();
        Problem::from_errors(errs)?;
    }
    let size = input.bytes.len() as i64;
    store_original(&c, input.bytes).await?;

    let mut tx = db.begin().await?;
    let site = site(&mut tx).await?;
    let id = Uuid::now_v7();
    let sql = format!(
        "INSERT INTO media (id, site_id, kind, filename, mime, ext, size, sha256, width, height,
                            alt_text, decorative, caption, credit, upload_batch, uploaded_by, title)
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16, $17)
         RETURNING {COLUMNS}"
    );
    let m: Media = timing::db(
        sqlx::query_as(&sql)
            .bind(id)
            .bind(site)
            .bind(c.sniffed.kind.as_str())
            .bind(&filename)
            .bind(c.sniffed.mime)
            .bind(c.sniffed.ext)
            .bind(size)
            .bind(&c.sha256)
            .bind(c.width)
            .bind(c.height)
            .bind(if input.decorative { "" } else { alt.as_str() })
            .bind(input.decorative)
            .bind(input.caption.trim())
            .bind(input.credit.trim())
            .bind(input.batch)
            .bind(actor.id)
            .bind(&title)
            .fetch_one(&mut *tx),
    )
    .await?;
    if let Some(batch) = input.batch {
        record_upload(
            &mut tx,
            batch,
            actor.id,
            &filename,
            size,
            c.sniffed.kind,
            Some(id),
            "",
        )
        .await?;
    }
    if m.is_image() && derive::can_derive(&m.ext) {
        timing::db(derive::queue(&mut *tx, id)).await?;
    }
    audit::record(
        &mut tx,
        actor.id,
        "media.upload",
        "media",
        id,
        None,
        Some(json!({"filename": filename, "kind": m.kind, "size": size})),
    )
    .await?;
    tx.commit().await?;
    Ok(m)
}

/// Note a file in an upload batch's queue (M02), arrived or refused.
#[allow(clippy::too_many_arguments)]
pub async fn record_upload(
    conn: &mut PgConnection,
    batch: Uuid,
    principal: Uuid,
    filename: &str,
    size: i64,
    kind: Kind,
    media_id: Option<Uuid>,
    error: &str,
) -> Result<()> {
    timing::db(
        sqlx::query(
            "INSERT INTO media_upload (id, batch, principal, filename, size, kind, media_id, error)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $8)",
        )
        .bind(Uuid::now_v7())
        .bind(batch)
        .bind(principal)
        .bind(filename)
        .bind(size)
        .bind(kind.as_str())
        .bind(media_id)
        .bind(error)
        .execute(conn),
    )
    .await?;
    Ok(())
}

/// One file in an upload batch's queue.
#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct QueueRow {
    pub id: Uuid,
    pub filename: String,
    pub size: i64,
    pub kind: String,
    pub media_id: Option<Uuid>,
    pub error: String,
    pub alt_text: Option<String>,
    pub decorative: Option<bool>,
}

/// The queue of an upload batch, oldest first: the uploader's own files only.
pub async fn batch(db: &PgPool, actor: &Actor, batch: Uuid) -> Result<Vec<QueueRow>> {
    actor.require(perm::MEDIA_UPLOAD)?;
    Ok(timing::db(
        sqlx::query_as(
            "SELECT q.id, q.filename, q.size, q.kind, q.media_id, q.error, m.alt_text, m.decorative
               FROM media_upload q
               LEFT JOIN media m ON m.id = q.media_id AND m.site_id = COALESCE($3::uuid, site_only())
              WHERE q.batch = $1 AND q.principal = $2
                AND (q.media_id IS NULL OR m.id IS NOT NULL)
              ORDER BY q.created_at, q.id",
        )
        .bind(batch)
        .bind(actor.id)
        .bind(crate::sites::current())
        .fetch_all(db),
    )
    .await?)
}

/// Take a row off an upload batch's queue (M02 "Remove"): the uploader's own rows only. A file
/// that arrived goes too, unless something already uses it (then it stays in the library).
pub async fn remove_from_batch(db: &PgPool, actor: &Actor, batch: Uuid, row: Uuid) -> Result<()> {
    actor.require(perm::MEDIA_UPLOAD)?;
    let mut tx = db.begin().await?;
    let found: Option<(Option<Uuid>, String)> = timing::db(
        sqlx::query_as(
            "DELETE FROM media_upload q WHERE id = $1 AND batch = $2 AND principal = $3
                AND (media_id IS NULL OR EXISTS (
                     SELECT 1 FROM media m
                      WHERE m.id = q.media_id AND m.site_id = COALESCE($4::uuid, site_only())))
             RETURNING media_id, filename",
        )
        .bind(row)
        .bind(batch)
        .bind(actor.id)
        .bind(crate::sites::current())
        .fetch_optional(&mut *tx),
    )
    .await?;
    let Some((media_id, filename)) = found else {
        return Err(Problem::not_found("Upload"));
    };
    if let Some(id) = media_id {
        let gone = timing::db(
            sqlx::query(
                "DELETE FROM media WHERE id = $1 AND usage_count = 0 AND upload_batch = $2
                    AND site_id = COALESCE($3::uuid, site_only())",
            )
            .bind(id)
            .bind(batch)
            .bind(crate::sites::current())
            .execute(&mut *tx),
        )
        .await?
        .rows_affected();
        if gone > 0 {
            audit::record(
                &mut tx,
                actor.id,
                "media.delete",
                "media",
                id,
                Some(json!({ "filename": filename, "from": "upload queue" })),
                None,
            )
            .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// `media.update` input: only what is given changes.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct UpdateInput {
    pub alt_text: Option<String>,
    pub decorative: Option<bool>,
    pub caption: Option<String>,
    pub credit: Option<String>,
    /// 0 (left) to 1 (right).
    pub focal_x: Option<f32>,
    /// 0 (top) to 1 (bottom).
    pub focal_y: Option<f32>,
    /// Editors' rectangles by crop style, as fractions; `null` for a style goes back to the
    /// focal point.
    pub crops: Option<serde_json::Map<String, Value>>,
    pub filename: Option<String>,
    /// For a file that is not a picture: the words visitors read as the link to it. Emptied,
    /// the link reads as the name worked out from the file's name.
    pub title: Option<String>,
}

#[cfg(feature = "manage")]
/// `media.update`: alt text, caption, credit, focal point, crops, file name, and the title of
/// a file that is not a picture. Alt text is required for an image unless it is decorative, and
/// must pass the accessibility checker's image rules (no filler words or file names). The
/// pages that show the file are drawn again (`theme::media_changed`).
pub async fn update(db: &PgPool, actor: &Actor, id: Uuid, input: UpdateInput) -> Result<Media> {
    actor.require(perm::MEDIA_EDIT)?;
    let mut tx = db.begin().await?;
    let sql = format!("SELECT {COLUMNS} FROM media WHERE id = $1 AND {THIS_SITE} FOR UPDATE");
    let before: Media = timing::db(
        sqlx::query_as(&sql)
            .bind(id)
            .bind(crate::sites::current())
            .fetch_optional(&mut *tx),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Media"))?;
    let mut m = before.clone();
    let mut errs = Vec::new();
    if let Some(v) = input.decorative {
        m.decorative = v && m.is_image();
    }
    if let Some(v) = &input.alt_text {
        // One line: the M03 field wraps, but alt text has no line breaks.
        m.alt_text = v.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    if m.decorative {
        m.alt_text.clear();
    }
    if let Some(v) = &input.caption {
        m.caption = v.trim().to_string();
    }
    if let Some(v) = &input.credit {
        m.credit = v.trim().to_string();
    }
    if let Some(v) = &input.title {
        match checked_title(m.kind(), v) {
            Ok(t) => m.title = t,
            Err(e) => errs.push(e),
        }
    }
    if let Some(v) = &input.filename {
        let v = v.trim();
        if v.is_empty() {
            errs.push(FieldError::new(
                "filename",
                "required",
                "Give the file a name.",
            ));
        } else {
            m.filename = clean_filename(v, &m.ext);
        }
    }
    for (name, v, field) in [
        ("focal_x", input.focal_x, &mut m.focal_x),
        ("focal_y", input.focal_y, &mut m.focal_y),
    ] {
        if let Some(v) = v {
            if v.is_finite() && (0.0..=1.0).contains(&v) {
                *field = v;
            } else {
                errs.push(FieldError::new(
                    name,
                    "range",
                    "The focal point is a share of the width or height, from 0 to 1.",
                ));
            }
        }
    }
    if let Some(crops) = &input.crops {
        let mut map = m.crops.as_object().cloned().unwrap_or_default();
        let styles = derive::crop_styles(&mut *tx).await?;
        for (k, v) in crops {
            if !styles.iter().any(|s| &s.name == k) {
                errs.push(FieldError::new(
                    format!("crops.{k}"),
                    "unknown",
                    format!("There is no crop called {k}."),
                ));
            } else if v.is_null() {
                map.remove(k);
            } else if derive::explicit_crop(v, 1000, 1000, 1, 1).is_none() {
                errs.push(FieldError::new(
                    format!("crops.{k}"),
                    "shape",
                    "A crop is {\"x\", \"y\", \"w\", \"h\"}, each a share from 0 to 1.",
                ));
            } else {
                map.insert(k.clone(), v.clone());
            }
        }
        m.crops = Value::Object(map);
    }
    let alt_touched =
        input.alt_text.is_some() || input.decorative.is_some() || input.caption.is_some();
    if alt_touched {
        errs.extend(check_alt(
            m.kind(),
            &m.alt_text,
            m.decorative,
            &m.filename,
            &m.caption,
        ));
    }
    Problem::from_errors(errs)?;
    let rederive =
        m.focal_x != before.focal_x || m.focal_y != before.focal_y || m.crops != before.crops;
    let sql = format!(
        "UPDATE media SET alt_text = $2, decorative = $3, caption = $4, credit = $5, focal_x = $6,
                focal_y = $7, crops = $8, filename = $9, title = $10, updated_at = now()
          WHERE id = $1 RETURNING {COLUMNS}"
    );
    let after: Media = timing::db(
        sqlx::query_as(&sql)
            .bind(id)
            .bind(&m.alt_text)
            .bind(m.decorative)
            .bind(&m.caption)
            .bind(&m.credit)
            .bind(m.focal_x)
            .bind(m.focal_y)
            .bind(&m.crops)
            .bind(&m.filename)
            .bind(&m.title)
            .fetch_one(&mut *tx),
    )
    .await?;
    if rederive && after.is_image() && derive::can_derive(&after.ext) {
        timing::db(derive::queue(&mut *tx, id)).await?;
    }
    audit::record(
        &mut tx,
        actor.id,
        "media.update",
        "media",
        id,
        Some(summary(&before)),
        Some(summary(&after)),
    )
    .await?;
    tx.commit().await?;
    crate::theme::media_changed(db, id).await?;
    Ok(after)
}

fn summary(m: &Media) -> Value {
    json!({
        "filename": m.filename, "title": m.title, "alt_text": m.alt_text, "decorative": m.decorative,
        "caption": m.caption, "credit": m.credit, "focal": [m.focal_x, m.focal_y],
        "sha256": m.sha256,
    })
}

/// `media.replace` input.
#[derive(Clone, Debug, Default)]
pub struct ReplaceInput {
    pub filename: String,
    pub bytes: Bytes,
    /// Keep the alt text (it still describes the new picture). Otherwise it is cleared and the
    /// image shows as "Missing alt text" until it gets a new one.
    pub keep_alt: bool,
    /// New alt text, used when `keep_alt` is false.
    pub alt_text: String,
}

#[cfg(feature = "manage")]
/// `media.replace`: swap the file and keep every use (same id, so every page that shows it
/// shows the new file). The new file must be the same kind. Its own crops are cleared; the
/// focal point is kept, and so is the title: a link to the file reads as it did.
pub async fn replace(db: &PgPool, actor: &Actor, id: Uuid, input: ReplaceInput) -> Result<Media> {
    actor.require(perm::MEDIA_EDIT)?;
    let before = load(&mut *db.acquire().await?, id).await?;
    let c = check_file(&input.bytes).await?;
    if c.sniffed.kind != before.kind() {
        return Err(Problem::validation(vec![FieldError::new(
            "file",
            "kind",
            format!(
                "Choose {} {}: this file is used where {} {} belongs.",
                crate::admin::gate::article(before.kind().label()),
                before.kind().label().to_lowercase(),
                crate::admin::gate::article(before.kind().label()),
                before.kind().label().to_lowercase()
            ),
        )]));
    }
    let filename = clean_filename(
        if input.filename.trim().is_empty() {
            &before.filename
        } else {
            &input.filename
        },
        c.sniffed.ext,
    );
    let alt = if input.keep_alt {
        before.alt_text.clone()
    } else {
        input.alt_text.trim().to_string()
    };
    if !input.keep_alt && !alt.is_empty() {
        Problem::from_errors(alt_problems(&alt, &filename, &before.caption))?;
    }
    let size = input.bytes.len() as i64;
    store_original(&c, input.bytes).await?;
    let mut tx = db.begin().await?;
    let sql = format!(
        "UPDATE media SET filename = $2, mime = $3, ext = $4, size = $5, sha256 = $6, width = $7,
                height = $8, alt_text = $9, decorative = decorative AND $10, crops = '{{}}',
                derivatives = '[]', derive_error = '', updated_at = now()
          WHERE id = $1 AND site_id = COALESCE($11::uuid, site_only()) RETURNING {COLUMNS}"
    );
    let after: Media = timing::db(
        sqlx::query_as(&sql)
            .bind(id)
            .bind(&filename)
            .bind(c.sniffed.mime)
            .bind(c.sniffed.ext)
            .bind(size)
            .bind(&c.sha256)
            .bind(c.width)
            .bind(c.height)
            .bind(&alt)
            .bind(input.keep_alt)
            .bind(crate::sites::current())
            .fetch_optional(&mut *tx),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Media"))?;
    if after.is_image() && derive::can_derive(&after.ext) {
        timing::db(derive::queue(&mut *tx, id)).await?;
    }
    audit::record(
        &mut tx,
        actor.id,
        "media.replace",
        "media",
        id,
        Some(summary(&before)),
        Some(summary(&after)),
    )
    .await?;
    tx.commit().await?;
    crate::theme::media_changed(db, id).await?;
    Ok(after)
}

#[cfg(feature = "manage")]
/// `media.delete`: delete a file. A file in use needs `confirm` (409 `in_use` otherwise); its
/// uses are left pointing at nothing. The stored bytes go too unless another file shares them.
pub async fn delete(db: &PgPool, actor: &Actor, id: Uuid, confirm: bool) -> Result<()> {
    actor.require(perm::MEDIA_DELETE)?;
    let mut tx = db.begin().await?;
    let sql = format!("SELECT {COLUMNS} FROM media WHERE id = $1 AND {THIS_SITE} FOR UPDATE");
    let m: Media = timing::db(
        sqlx::query_as(&sql)
            .bind(id)
            .bind(crate::sites::current())
            .fetch_optional(&mut *tx),
    )
    .await?
    .ok_or_else(|| Problem::not_found("Media"))?;
    if m.usage_count > 0 && !confirm {
        return Err(Problem::conflict(
            "in_use",
            format!(
                "{} is used on {} {}",
                m.filename,
                m.usage_count,
                if m.usage_count == 1 { "page" } else { "pages" }
            ),
        )
        .detail("Send confirm: true to delete it anyway. Those pages will lose it."));
    }
    timing::db(
        sqlx::query("DELETE FROM media WHERE id = $1")
            .bind(id)
            .execute(&mut *tx),
    )
    .await?;
    let shared: bool = timing::db(
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM media WHERE sha256 = $1)")
            .bind(&m.sha256)
            .fetch_one(&mut *tx),
    )
    .await?;
    audit::record(
        &mut tx,
        actor.id,
        "media.delete",
        "media",
        id,
        Some(summary(&m)),
        None,
    )
    .await?;
    tx.commit().await?;
    crate::theme::media_changed(db, id).await?;
    if !shared {
        // After the commit, best effort: a leftover file is harmless (nothing links to it).
        let st = super::store();
        let mut keys = vec![m.key()];
        keys.extend(derive::ready(&m).into_iter().map(|d| d.key));
        keys.sort();
        keys.dedup();
        for k in keys {
            if let Err(e) = st.delete(&k).await {
                tracing::warn!(error = %e, key = k, "media file left behind");
            }
        }
    }
    Ok(())
}

#[cfg(feature = "manage")]
/// `media.derive`: make the image's sizes and crops again (after the sizes change, say).
pub async fn rederive(db: &PgPool, actor: &Actor, id: Uuid) -> Result<()> {
    actor.require(perm::MEDIA_EDIT)?;
    let m = load(&mut *db.acquire().await?, id).await?;
    if !m.is_image() || !derive::can_derive(&m.ext) {
        return Err(Problem::conflict(
            "not_derivable",
            "Only JPEG, PNG and WebP images have sizes and crops",
        ));
    }
    timing::db(derive::queue(db, id)).await?;
    Ok(())
}
