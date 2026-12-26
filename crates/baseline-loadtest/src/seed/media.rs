//! Media (migrations 0401–0402): the library's rows and where each file is used.
//!
//! Rows, and one file: `id media 0`'s original (`fixtures/harbor-ferry-dock.jpg`) goes into the
//! media store the server uses (`baseline::media::store::from_env`), because its screens, the
//! route manifest's samples, show the original. No other files are written, so derivatives are
//! never made and the other screens show placeholders, as they do for a file whose sizes are
//! still being made. Usage rows are written directly (the content seed's revisions don't name
//! media), as the content triggers would.
//!
//! Fixed rows the route manifest uses as samples:
//! - `id media 0`: `harbor-ferry-dock.jpg`, 2400 × 1600, used on content 0, 1 and 2.
//!
//! And M05's collections (migration 0820): five, as the frame names them, each holding about a
//! seventh of the library; `id media_collection 0` is Harbor.
use super::{BoxFuture, Outcome, SeedCx, Seeder};
use std::collections::BTreeSet;

pub struct Media;

/// `id media 0`'s file: a 2400 × 1600 JPEG.
const FERRY: &[u8] = include_bytes!("../../fixtures/harbor-ferry-dock.jpg");

fn sha256_hex(b: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

const KINDS: &[(&str, &str, &str, &str, u64)] = &[
    // kind, ext, mime, label, weight
    ("image", "jpg", "image/jpeg", "Image", 56),
    ("image", "png", "image/png", "Image", 14),
    ("document", "pdf", "application/pdf", "PDF", 18),
    ("video", "mp4", "video/mp4", "Video", 9),
    ("audio", "mp3", "audio/mpeg", "Audio", 3),
];

fn slug(s: &str) -> String {
    s.to_ascii_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

impl Seeder for Media {
    fn name(&self) -> &'static str {
        "media"
    }

    fn tables(&self) -> &'static [&'static str] {
        &[
            "media",
            "media_usage",
            "media_upload",
            "media_collection",
            "media_collection_item",
            "media_collection_access",
        ]
    }

    fn seed<'a>(&'a self, cx: &'a SeedCx) -> BoxFuture<'a, anyhow::Result<Outcome>> {
        Box::pin(async move {
            if !cx.table_exists("media").await? {
                return Ok(Outcome::Skipped("media tables don't exist".into()));
            }
            let mut rng = cx.rng(self.name());
            let site = cx.id("site", 0);
            let editors = cx.profile.editors.max(1);
            let n_media = cx.profile.media.max(1);
            let items: i64 = sqlx::query_scalar("SELECT count(*) FROM content_item")
                .fetch_one(&cx.db)
                .await?;
            let n_items = items.max(0) as u64;
            let total_weight: u64 = KINDS.iter().map(|k| k.4).sum();

            let mut usage: Vec<(uuid::Uuid, uuid::Uuid)> = Vec::new();
            let mut w = cx
                .copy(
                    "media",
                    &[
                        "id",
                        "site_id",
                        "kind",
                        "filename",
                        "mime",
                        "ext",
                        "size",
                        "sha256",
                        "width",
                        "height",
                        "alt_text",
                        "decorative",
                        "caption",
                        "credit",
                        "title",
                        "focal_x",
                        "focal_y",
                        "usage_count",
                        "uploaded_by",
                        "created_at",
                        "updated_at",
                    ],
                )
                .await?;
            for n in 0..n_media {
                let id = cx.id("media", n);
                let (kind, ext, mime, _label, _) = if n == 0 {
                    KINDS[0]
                } else {
                    let mut roll = rng.below(total_weight);
                    *KINDS
                        .iter()
                        .find(|k| {
                            if roll < k.4 {
                                true
                            } else {
                                roll -= k.4;
                                false
                            }
                        })
                        .unwrap_or(&KINDS[0])
                };
                let words = rng.title(2, 4);
                let filename = if n == 0 {
                    "harbor-ferry-dock.jpg".to_string()
                } else {
                    format!("{}-{n}.{ext}", slug(&words))
                };
                let size: i64 = match kind {
                    "image" => rng.range(60_000, 4_000_000) as i64,
                    "document" => rng.range(80_000, 2_500_000) as i64,
                    "video" => rng.range(5_000_000, 25_000_000) as i64,
                    _ => rng.range(1_000_000, 9_000_000) as i64,
                };
                let sha: String = (0..4).map(|_| format!("{:016x}", rng.next_u64())).collect();
                // Media 0 is a real file (after the draws above, so every other row is unchanged).
                let (size, sha) = if n == 0 {
                    (FERRY.len() as i64, sha256_hex(FERRY))
                } else {
                    (size, sha)
                };
                let (wd, ht) = if n == 0 {
                    (2400, 1600)
                } else {
                    let wd = rng.range(800, 4000) as i64;
                    let ratio = *rng.pick(&[0.5625, 0.6667, 0.75, 1.0, 1.333]);
                    (wd, ((wd as f64) * ratio).round() as i64)
                };
                let alt = if n == 0 {
                    "Ferry tied up at the Port Alder dock".to_string()
                } else if kind == "image" && !rng.chance(0.03) {
                    rng.sentence().trim_end_matches('.').to_string()
                } else {
                    String::new()
                };
                let created = rng.time_before(cx.epoch, 730);
                // Usage: most files are on one to three pages.
                let mut used = BTreeSet::new();
                if n_items > 0 {
                    if n == 0 {
                        used.extend([0, 1, 2].into_iter().filter(|i| *i < n_items));
                    } else if rng.chance(0.75) {
                        for _ in 0..rng.range(1, 3) {
                            used.insert(rng.below(n_items));
                        }
                    }
                }
                for i in &used {
                    usage.push((id, cx.id("content", *i)));
                }
                w.uuid(id)
                    .uuid(site)
                    .text(kind)
                    .text(&filename)
                    .text(mime)
                    .text(ext);
                w.int(size).text(&sha);
                if kind == "image" || kind == "video" {
                    w.int(wd).int(ht);
                } else {
                    w.null().null();
                }
                w.text(&alt).bool(false);
                if n == 0 {
                    w.text("The Wren, the harbor ferry, at the town dock.");
                } else {
                    w.text("");
                }
                w.text("");
                // As an upload sets it: a file that is not a picture is called by its name.
                if kind == "image" {
                    w.text("");
                } else {
                    w.text(&baseline::media::title_from_filename(&filename));
                }
                if n == 0 {
                    w.plain(0.62).plain(0.38);
                } else {
                    w.plain(0.5).plain(0.5);
                }
                w.int(used.len() as i64)
                    .uuid(cx.id("editor", rng.below(editors)))
                    .timestamp(created)
                    .timestamp(created);
                w.end_row().await?;
            }
            let mut rows = w.finish().await?;
            let sha = sha256_hex(FERRY);
            baseline::media::store::from_env()
                .put(
                    &format!("o/{}/{sha}.jpg", &sha[..2]),
                    bytes::Bytes::from_static(FERRY),
                    "image/jpeg",
                )
                .await?;

            let mut u = cx
                .copy("media_usage", &["media_id", "item_id", "section", "field"])
                .await?;
            for (m, i) in &usage {
                u.uuid(*m).uuid(*i).text("").text("lead_image");
                u.end_row().await?;
            }
            rows += u.finish().await?;
            if cx.table_exists("media_collection").await? {
                rows += collections(cx, site, n_media, editors).await?;
            }
            Ok(Outcome::Seeded(rows))
        })
    }
}

/// M05: name, and who can add besides administrators (`editor` role, an editor, or nobody).
const COLLECTIONS: &[(&str, &str)] = &[
    ("Harbor", "role"),
    ("Town Hall", "person"),
    ("Parks and recreation", "both"),
    ("Meetings 2026", "role"),
    ("Logos and seals", ""),
];

async fn collections(
    cx: &SeedCx,
    site: uuid::Uuid,
    n_media: u64,
    editors: u64,
) -> anyhow::Result<u64> {
    let mut rng = cx.rng("media_collection");
    let mut rows = 0;
    for (k, (name, who)) in COLLECTIONS.iter().enumerate() {
        let id = cx.id("media_collection", k as u64);
        let by = cx.id("editor", rng.below(editors));
        let at = rng.time_before(cx.epoch, 60);
        sqlx::query(
            "INSERT INTO media_collection (id, site_id, name, created_by, created_at, updated_by, updated_at)
             VALUES ($1, $2, $3, $4, $5, $4, $5)",
        )
        .bind(id)
        .bind(site)
        .bind(name)
        .bind(by)
        .bind(at)
        .execute(&cx.db)
        .await?;
        if *who == "role" || *who == "both" {
            sqlx::query(
                "INSERT INTO media_collection_access (collection_id, role_id)
                 SELECT $1, id FROM role WHERE slug = 'editor'",
            )
            .bind(id)
            .execute(&cx.db)
            .await?;
        }
        if *who == "person" || *who == "both" {
            sqlx::query(
                "INSERT INTO media_collection_access (collection_id, principal_id)
                 SELECT $1, $2 WHERE EXISTS (SELECT 1 FROM principal WHERE id = $2)",
            )
            .bind(id)
            .bind(by)
            .execute(&cx.db)
            .await?;
        }
        rows += 1;
    }
    let mut w = cx
        .copy(
            "media_collection_item",
            &["collection_id", "media_id", "added_at"],
        )
        .await?;
    for n in 0..n_media {
        let k = n % 7;
        if k < COLLECTIONS.len() as u64 {
            w.uuid(cx.id("media_collection", k))
                .uuid(cx.id("media", n))
                .timestamp(cx.epoch);
            w.end_row().await?;
        }
    }
    rows += w.finish().await?;
    Ok(rows)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_ferry_fixture_is_the_jpeg_media_0_describes() {
        // JPEG start-of-image, and the SOF0 frame's height and width (1600, 2400).
        assert_eq!(&super::FERRY[..2], &[0xff, 0xd8]);
        let sof = super::FERRY
            .windows(2)
            .position(|w| w == [0xff, 0xc0])
            .unwrap();
        let h = u16::from_be_bytes([super::FERRY[sof + 5], super::FERRY[sof + 6]]);
        let w = u16::from_be_bytes([super::FERRY[sof + 7], super::FERRY[sof + 8]]);
        assert_eq!((w, h), (2400, 1600));
    }
}
