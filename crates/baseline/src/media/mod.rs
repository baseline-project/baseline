//! Media: images, documents, video and audio, with image derivatives and where each file is
//! used.
//!
//! - `store`: where bytes live (a local directory or an S3-compatible bucket). Files are
//!   content-addressed by SHA-256, so a key's bytes never change and public URLs are immutable.
//! - `sniff`: what a file really is, from its bytes (never its name). Size and type are checked
//!   before anything is stored.
//! - `service`: every operation (list, get, upload, update, replace, delete, usage, sizes), each
//!   one function with a typed input that takes an [`Actor`] and checks its permission first.
//!   The JSON API (`api`), the admin screens (`admin::media`) and MCP tools all call these.
//! - `ops`: each operation described once (name, permission, input schema) for the MCP registry.
//! - `derive`: image derivatives (named sizes and crops, in AVIF, WebP and the original format),
//!   made by the `media.derive` job on the background queue (`crate::jobs`), never in a request.
//! - `html`: `<picture>`/`<img>` markup with srcset, sizes, width, height and alt, for templates.
//! - `serve`: `GET /media/{*key}`, the files themselves, cached for a year.
//!
//! Until an image's derivatives exist, pages get the original (the browser scales it to fit)
//! and admin thumbnails get a placeholder with the right aspect ratio.
//!
//! Usage (`media_usage`, migration 0402) is kept by triggers on `content_item`: every save,
//! restore, publish, trash and delete recomputes the item's media references from its latest
//! and published revisions, using the content types' `media` fields.
//!
//! | Permission | Allows |
//! |---|---|
//! | `media.view` | the library, one file, where it is used, the picker |
//! | `media.upload` | upload files |
//! | `media.edit` | alt text, caption, credit, focal point, crops; replace the file |
//! | `media.delete` | delete a file |

#[cfg(feature = "manage")]
pub mod api;
pub mod collections;
pub mod derive;
pub mod html;
#[cfg(feature = "manage")]
pub mod ops;
pub mod serve;
pub mod service;
#[cfg(all(test, feature = "manage"))]
mod site_tests;
pub mod sniff;
pub mod store;

#[cfg(all(test, feature = "manage"))]
pub(crate) mod tests;

pub use crate::content::Actor;
pub use service::*;

use serde::{Deserialize, Serialize};
use std::sync::{LazyLock, OnceLock};
use uuid::Uuid;

pub use crate::permissions::{MEDIA_DELETE, MEDIA_EDIT, MEDIA_UPLOAD, MEDIA_VIEW};

/// What kind of file.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Image,
    Document,
    Video,
    Audio,
}

impl Kind {
    pub const ALL: [Kind; 4] = [Kind::Image, Kind::Document, Kind::Video, Kind::Audio];

    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Image => "image",
            Kind::Document => "document",
            Kind::Video => "video",
            Kind::Audio => "audio",
        }
    }
    pub fn parse(s: &str) -> Option<Kind> {
        Kind::ALL.into_iter().find(|k| k.as_str() == s)
    }
    /// "Image"
    pub fn label(self) -> &'static str {
        match self {
            Kind::Image => "Image",
            Kind::Document => "Document",
            Kind::Video => "Video",
            Kind::Audio => "Audio",
        }
    }
    /// "Images" (filter chips).
    pub fn plural(self) -> &'static str {
        match self {
            Kind::Image => "Images",
            Kind::Document => "Documents",
            Kind::Video => "Video",
            Kind::Audio => "Audio",
        }
    }
    /// Lucide icon for a tile without a picture.
    pub fn icon(self) -> &'static str {
        match self {
            Kind::Image => "image",
            Kind::Document => "file-text",
            Kind::Video => "video",
            Kind::Audio => "file",
        }
    }
}

/// One media row.
#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Media {
    pub id: Uuid,
    pub kind: String,
    pub filename: String,
    pub mime: String,
    pub ext: String,
    pub size: i64,
    pub sha256: String,
    pub width: Option<i32>,
    pub height: Option<i32>,
    pub alt_text: String,
    pub decorative: bool,
    pub caption: String,
    pub credit: String,
    /// The words visitors read as the link to a file that is not a picture (`html::file_link`).
    /// Set from the file's name when it is uploaded, and changed like its alt text. Empty for a
    /// picture, whose words are its alt text, and for a file whose title was emptied: read it
    /// through [`Media::title`].
    pub title: String,
    pub focal_x: f32,
    pub focal_y: f32,
    pub crops: serde_json::Value,
    pub derivatives: serde_json::Value,
    pub derive_error: String,
    pub usage_count: i32,
    pub uploaded_by: Uuid,
    pub created_at: chrono::DateTime<chrono::Utc>,
    pub updated_at: chrono::DateTime<chrono::Utc>,
}

/// The columns of [`Media`], for `SELECT {COLUMNS} FROM media`.
pub const COLUMNS: &str = "id, kind, filename, mime, ext, size, sha256, width, height, alt_text, \
    decorative, caption, credit, title, focal_x, focal_y, crops, derivatives, derive_error, \
    usage_count, uploaded_by, created_at, updated_at";

/// The longest title a file can have, in characters (the column's own limit).
pub const TITLE_MAX: usize = 255;

impl Media {
    pub fn kind(&self) -> Kind {
        Kind::parse(&self.kind).unwrap_or(Kind::Document)
    }
    pub fn is_image(&self) -> bool {
        self.kind() == Kind::Image
    }
    /// An image that needs alt text and has none.
    pub fn missing_alt(&self) -> bool {
        self.is_image() && !self.decorative && self.alt_text.trim().is_empty()
    }
    /// The original file's key in the store.
    pub fn key(&self) -> String {
        keys::original(&self.sha256, &self.ext)
    }
    /// The original file's public URL.
    pub fn url(&self) -> String {
        keys::url(&self.key())
    }
    /// "JPEG", "PDF".
    pub fn type_label(&self) -> &'static str {
        sniff::for_ext(&self.ext).map_or("File", |t| t.label)
    }
    /// "Image", or the document's type ("PDF"): the line under a tile.
    pub fn short_label(&self) -> &'static str {
        match self.kind() {
            Kind::Document => self.type_label(),
            k => k.label(),
        }
    }
    /// What the file is called: its title, when it has one (any file but a picture gets one
    /// when it is uploaded, and an editor can change it); else the name worked out from its
    /// file name, `harbor-ferry-dock.jpg` → `Harbor ferry dock`.
    pub fn title(&self) -> String {
        match self.title.trim() {
            "" => title_from_filename(&self.filename),
            t => t.to_owned(),
        }
    }
    /// Whether the file has a title of its own to set: any file but a picture, whose words are
    /// its alt text.
    pub fn takes_title(&self) -> bool {
        !self.is_image()
    }
    /// Ready derivatives of the current file.
    pub fn ready(&self) -> Vec<derive::Derivative> {
        derive::ready(self)
    }
}

/// `harbor-ferry-dock.jpg` → `Harbor ferry dock`: what a file's title starts as. The database
/// works out the same name (`media_title_from_filename`, migration 1100), for the files that
/// were there before titles and for snapshots; a test holds the two to each other.
pub fn title_from_filename(name: &str) -> String {
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    let words: Vec<&str> = stem
        .split(['-', '_', ' ', '.'])
        .filter(|w| !w.is_empty())
        .collect();
    let mut out = words.join(" ");
    if let Some(f) = out.get(..1) {
        out = f.to_uppercase() + &out[1..];
    }
    if out.is_empty() {
        name.to_string()
    } else {
        out
    }
}

/// `2457600` → `2.4 MB`.
pub fn human_size(bytes: i64) -> String {
    let b = bytes.max(0) as f64;
    if b < 1000.0 {
        format!("{bytes} bytes")
    } else if b < 1_000_000.0 {
        format!("{:.0} KB", b / 1000.0)
    } else if b < 1_000_000_000.0 {
        let mb = b / 1_000_000.0;
        if mb < 10.0 {
            format!("{mb:.1} MB")
        } else {
            format!("{mb:.0} MB")
        }
    } else {
        format!("{:.1} GB", b / 1_000_000_000.0)
    }
}

/// Store keys and public URLs.
pub mod keys {
    /// `o/ab/<sha>.<ext>`
    pub fn original(sha: &str, ext: &str) -> String {
        format!("o/{}/{sha}.{ext}", &sha[..2.min(sha.len())])
    }
    /// `d/cd/<hash>.<ext>`
    pub fn derivative(hash: &str, ext: &str) -> String {
        format!("d/{}/{hash}.{ext}", &hash[..2.min(hash.len())])
    }
    /// Keys this module makes, and nothing else (no `..`, no other folders).
    pub fn valid(key: &str) -> bool {
        let mut parts = key.split('/');
        let (Some(top), Some(fan), Some(file), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return false;
        };
        let Some((hash, ext)) = file.split_once('.') else {
            return false;
        };
        let hexy = |s: &str| {
            s.bytes()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        };
        matches!(top, "o" | "d")
            && fan.len() == 2
            && hexy(fan)
            && (16..=64).contains(&hash.len())
            && hexy(hash)
            && hash.starts_with(fan)
            && (1..=5).contains(&ext.len())
            && ext
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
    }
    /// Where browsers fetch `key`: `BASELINE_MEDIA_PUBLIC_URL/<key>`, or `/media/<key>`.
    pub fn url(key: &str) -> String {
        match super::public_base() {
            Some(base) => format!("{base}/{key}"),
            None => format!("{}{key}", super::serve::PREFIX),
        }
    }
    /// A grey box with the image's shape, for an image whose thumbnail isn't made yet.
    pub fn placeholder(width: Option<i32>, height: Option<i32>) -> String {
        let (w, h) = match (width, height) {
            (Some(w), Some(h)) if w > 0 && h > 0 => {
                let g = gcd(w as u32, h as u32).max(1);
                ((w as u32 / g).min(4000), (h as u32 / g).min(4000))
            }
            _ => (4, 3),
        };
        format!("{}placeholder/{w}x{h}.svg", super::serve::PREFIX)
    }
    fn gcd(a: u32, b: u32) -> u32 {
        if b == 0 { a } else { gcd(b, a % b) }
    }
}

static STORE: OnceLock<Box<dyn store::Store>> = OnceLock::new();

/// The configured store (`store::from_env`, read once).
pub fn store() -> &'static dyn store::Store {
    STORE.get_or_init(store::from_env).as_ref()
}

/// Use this store instead of the environment's (start-up and tests). `false` if one is set.
pub fn set_store(s: Box<dyn store::Store>) -> bool {
    STORE.set(s).is_ok()
}

static PUBLIC_BASE: LazyLock<Option<String>> = LazyLock::new(|| {
    std::env::var("BASELINE_MEDIA_PUBLIC_URL")
        .ok()
        .map(|v| v.trim().trim_end_matches('/').to_string())
        .filter(|v| !v.is_empty())
});

pub fn public_base() -> Option<&'static str> {
    PUBLIC_BASE.as_deref()
}

static MAX_BYTES: LazyLock<i64> = LazyLock::new(|| {
    std::env::var("BASELINE_MEDIA_MAX_MB")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(25)
        * 1_000_000
});

/// The largest file accepted (`BASELINE_MEDIA_MAX_MB`, default 25).
pub fn max_bytes() -> i64 {
    *MAX_BYTES
}

#[cfg(feature = "manage")]
/// Start the derivative worker with the server.
pub fn handlers(h: crate::jobs::Handlers) -> crate::jobs::Handlers {
    h.on(derive::JOB, |db, payload| {
        Box::pin(async move { derive::run(&db, &payload).await })
    })
}

#[cfg(feature = "manage")]
/// Every media route: the JSON API and the files.
pub fn routes(r: crate::manifest::Routes) -> crate::manifest::Routes {
    let r = api::routes(r);
    serve::routes(r)
}

/// Tests: the files on published pages, twice over. First read from the pages by the meaning
/// itself: a page that is live (published, not in the trash) names the file's id anywhere in
/// its published revision's fields or sections, or has it as its sharing image. Then as
/// `published_media` (migration 1140) holds them, which is what the public media list reads.
/// The two are the same after any change.
#[cfg(test)]
pub(crate) async fn on_published_pages(db: &sqlx::PgPool) -> (Vec<Uuid>, Vec<Uuid>) {
    let read = sqlx::query_scalar(
        "SELECT m.id FROM media m
          WHERE EXISTS (
                SELECT 1 FROM content_item i
                  JOIN content_revision r ON r.id = i.published_revision_id
                 WHERE i.site_id = m.site_id AND i.trashed_at IS NULL
                   AND (i.share_image = m.id
                        OR strpos(r.field_values::text || r.sections::text, m.id::text) > 0))
          ORDER BY m.id",
    )
    .fetch_all(db)
    .await
    .unwrap();
    let kept =
        sqlx::query_scalar("SELECT DISTINCT media_id FROM published_media ORDER BY media_id")
            .fetch_all(db)
            .await
            .unwrap();
    (read, kept)
}

#[cfg(test)]
mod unit {
    use super::*;

    #[test]
    fn titles_and_sizes() {
        assert_eq!(
            title_from_filename("harbor-ferry-dock.jpg"),
            "Harbor ferry dock"
        );
        assert_eq!(title_from_filename("IMG_0042.JPG"), "IMG 0042");
        assert_eq!(human_size(2_400_000), "2.4 MB");
        assert_eq!(human_size(22_000_000), "22 MB");
        assert_eq!(human_size(312_000), "312 KB");
        assert_eq!(human_size(12), "12 bytes");
    }

    #[test]
    fn keys_are_strict() {
        let sha = "ab".repeat(32);
        let k = keys::original(&sha, "jpg");
        assert!(keys::valid(&k), "{k}");
        assert!(keys::valid(&keys::derivative(
            "cd0123456789abcdef0123",
            "avif"
        )));
        for bad in [
            "o/ab/../../etc.jpg",
            "x/ab/abababababababababab.jpg",
            "o/ab/cdcdcdcdcdcdcdcdcdcd.jpg",
            "o/AB/ABABABABABABABABAB.jpg",
            "o/ab/abababababababababab",
            "o/ab/abababababababababab.j/pg",
        ] {
            assert!(!keys::valid(bad), "{bad}");
        }
        assert_eq!(
            keys::placeholder(Some(2400), Some(1600)),
            "/media/placeholder/3x2.svg"
        );
    }
}
