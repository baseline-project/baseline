//! `baseline snapshot export`: the management side.
use super::format::{self, Kind, Manifest, Writer};
use super::tables::{self, Phase, Row, Side};
use super::{Error, Result};
use crate::media::store::Store;
use baseline_ext::signing::SecretKey;
use sqlx::PgPool;
use std::collections::HashSet;
use std::path::Path;
use uuid::Uuid;

#[derive(Debug)]
pub struct Exported {
    pub manifest: Manifest,
    /// Items sent, and items a delta takes off the site.
    pub items: usize,
    pub removals: usize,
    pub files: usize,
    /// Media files the store did not have (left out; the pages that use them show none).
    pub missing_files: Vec<String>,
}

/// Writes a snapshot of `site` to `out`: everything public (`since: None`), or a delta from
/// publish sequence `since`. Each export takes the next sequence number for itself, so every
/// snapshot is newer than the last one made.
pub async fn export(
    db: &PgPool,
    site: Uuid,
    since: Option<i64>,
    out: &Path,
    key: &SecretKey,
    store: &dyn Store,
) -> Result<Exported> {
    let kind = if since.is_some() {
        Kind::Delta
    } else {
        Kind::Full
    };
    let mut tx = db.begin().await?;
    // Takes the site's sequence row and holds it until commit: a publish waits, so what is read
    // below is exactly the site at this sequence.
    sqlx::query(
        "SELECT publish_log_add(ARRAY[$1::uuid], ARRAY['snapshot'], ARRAY[$2::text], ARRAY['snapshot'])",
    )
    .bind(site)
    .bind(kind.as_str())
    .execute(&mut *tx)
    .await?;
    let sequence: i64 = sqlx::query_scalar("SELECT seq FROM publish_sequence WHERE site_id = $1")
        .bind(site)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| Error::Invalid(format!("there is no site {site}")))?;
    let changed: Option<HashSet<Uuid>> = match since {
        None => None,
        Some(base) if base < 0 || base >= sequence => {
            return Err(Error::Invalid(format!(
                "--since {base}: the site's publish sequence is {}",
                sequence - 1
            )));
        }
        Some(base) => Some(changed_since(&mut tx, site, base, sequence).await?),
    };
    let schema: i64 =
        sqlx::query_scalar("SELECT coalesce(max(version), 0)::bigint FROM _sqlx_migrations")
            .fetch_one(&mut *tx)
            .await?;
    let projection = tables::project(&mut tx, site, Side::Manage).await?;
    tx.commit().await?;

    let checksum = projection.checksum();
    let rows = projection.rows.len() as u64;
    let is_item = |r: &Row| tables::table(r.table).is_some_and(|t| t.phase == Phase::Item);
    let site_rows: Vec<&Row> = projection.rows.iter().filter(|r| !is_item(r)).collect();
    let item_rows: Vec<&Row> = projection
        .rows
        .iter()
        .filter(|r| is_item(r))
        .filter(|r| match (&changed, r.item) {
            (None, _) => true,
            (Some(c), Some(i)) => c.contains(&i),
            (Some(_), None) => false,
        })
        .collect();
    let live = projection.items();
    let mut removals: Vec<Uuid> = changed
        .as_ref()
        .map(|c| c.iter().filter(|i| !live.contains(i)).copied().collect())
        .unwrap_or_default();
    removals.sort();
    let items = item_rows
        .iter()
        .filter(|r| r.table == "content_item")
        .count();

    // Files: every published one in a full snapshot; in a delta, those the changed rows use, those
    // whose file or words changed, and those the site's own rows use.
    let media: Vec<&Row> = site_rows
        .iter()
        .filter(|r| r.table == "media")
        .copied()
        .collect();
    let send: HashSet<String> = match &changed {
        None => media.iter().map(|m| m.key.clone()).collect(),
        Some(_) => {
            let logged = logged_media(db, site, since.unwrap_or(0), sequence).await?;
            let texts = item_rows
                .iter()
                .chain(site_rows.iter().filter(|r| r.table != "media"))
                .map(|r| r.json.as_str());
            let mut s = tables::media_referenced(texts, &media);
            s.extend(
                media
                    .iter()
                    .filter(|m| logged.contains(&m.key))
                    .map(|m| m.key.clone()),
            );
            s
        }
    };

    let mut w = Writer::create(out)?;
    w.part(format::SITE_PART, &format::encode_rows(&site_rows)?)?;
    w.part(format::ITEMS_PART, &format::encode_rows(&item_rows)?)?;
    w.part(format::REMOVALS_PART, &format::encode_ids(&removals)?)?;
    let mut files = 0;
    let mut missing_files = Vec::new();
    for m in media.iter().filter(|m| send.contains(&m.key)) {
        for key in media_keys(&m.json) {
            match store.get(&key).await? {
                Some(bytes) => {
                    w.part(&format!("{}{key}", format::FILES), &bytes)?;
                    files += 1;
                }
                None => missing_files.push(key),
            }
        }
    }
    let manifest = w.finish(
        Manifest {
            format: format::FORMAT,
            schema,
            site,
            kind,
            sequence,
            base: since,
            checksum,
            rows,
            key_id: String::new(),
            created_at: chrono::Utc::now(),
            parts: Vec::new(),
        },
        key,
    )?;
    Ok(Exported {
        manifest,
        items,
        removals: removals.len(),
        files,
        missing_files,
    })
}

/// Items published, unpublished, deleted or changed after `base` (translations count as their
/// item). A change to what Settings › Search indexes changes every item's search entry.
async fn changed_since(
    tx: &mut sqlx::PgConnection,
    site: Uuid,
    base: i64,
    upto: i64,
) -> Result<HashSet<Uuid>> {
    let rows: Vec<(String, String)> = sqlx::query_as(
        "SELECT kind, ref FROM publish_log
          WHERE site_id = $1 AND seq > $2 AND seq <= $3
            AND (kind IN ('item', 'translation') OR (kind = 'site_setting' AND ref = 'search'))",
    )
    .bind(site)
    .bind(base)
    .bind(upto)
    .fetch_all(&mut *tx)
    .await?;
    if rows.iter().any(|(k, _)| k == "site_setting") {
        let all: Vec<Uuid> = sqlx::query_scalar(
            "SELECT id FROM content_item WHERE site_id = $1
             UNION SELECT ref::uuid FROM publish_log
              WHERE site_id = $1 AND seq > $2 AND seq <= $3 AND kind = 'item'",
        )
        .bind(site)
        .bind(base)
        .bind(upto)
        .fetch_all(&mut *tx)
        .await?;
        return Ok(all.into_iter().collect());
    }
    Ok(rows
        .iter()
        .filter_map(|(_, r)| Uuid::parse_str(r.split('/').next().unwrap_or("")).ok())
        .collect())
}

async fn logged_media(db: &PgPool, site: Uuid, base: i64, upto: i64) -> Result<HashSet<String>> {
    let refs: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT ref FROM publish_log
          WHERE site_id = $1 AND seq > $2 AND seq <= $3 AND kind = 'media'",
    )
    .bind(site)
    .bind(base)
    .bind(upto)
    .fetch_all(db)
    .await?;
    Ok(refs.into_iter().collect())
}

/// A media row's files in the store: the original and its ready derivatives.
pub fn media_keys(json: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<serde_json::Value>(json) else {
        return Vec::new();
    };
    let mut keys = Vec::new();
    if let (Some(sha), Some(ext)) = (v["sha256"].as_str(), v["ext"].as_str()) {
        keys.push(crate::media::keys::original(sha, ext));
    }
    if let Some(ds) = v["derivatives"].as_array() {
        for d in ds {
            if let Some(k) = d["key"].as_str() {
                keys.push(k.to_owned());
            }
        }
    }
    keys.retain(|k| crate::media::keys::valid(k));
    keys.sort();
    keys.dedup();
    keys
}
