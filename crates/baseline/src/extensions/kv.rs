//! Each extension's key-value store on a site (API 1.2, `baseline:ext/kv`).
//!
//! - **Per extension, per site.** Rows are keyed by (site, extension, key); removing the
//!   extension removes them. Nothing on another site can see them.
//! - **Quota.** [`QUOTA_BYTES`] of keys and values and [`MAX_KEYS`] keys per extension per site;
//!   keys up to [`MAX_KEY`] characters, values up to [`MAX_VALUE`] bytes. A write over the quota
//!   is refused with the reason; it never half-happens.
//! - **Who writes.** Tools, hooks and jobs (`DbHost`). Drawing a section only reads.
//! - **Pages follow.** A section that reads `k` depends on `ext-data:<ext>:<k>` (and one that
//!   lists keys on `ext-data:<ext>:*`). Writing `k` drops those pages and their fragments and
//!   queues them to be drawn again.
use crate::timing;
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

pub const QUOTA_BYTES: i64 = 1 << 20;
pub const MAX_KEYS: i64 = 10_000;
pub const MAX_KEY: usize = 200;
pub const MAX_VALUE: usize = 64 << 10;

/// The page key a read of `key` adds.
pub fn dep(ext: &str, key: &str) -> String {
    format!("ext-data:{ext}:{key}")
}

/// The page key listing keys adds (any write changes it).
pub fn any_dep(ext: &str) -> String {
    format!("ext-data:{ext}:*")
}

pub async fn get(conn: &mut PgConnection, site: Uuid, ext: &str, key: &str) -> Option<String> {
    timing::db(
        sqlx::query_scalar(
            "SELECT value FROM extension_kv WHERE site_id = $1 AND extension = $2 AND key = $3",
        )
        .bind(site)
        .bind(ext)
        .bind(key)
        .fetch_optional(&mut *conn),
    )
    .await
    .ok()
    .flatten()
}

pub async fn keys(conn: &mut PgConnection, site: Uuid, ext: &str, prefix: &str) -> Vec<String> {
    timing::db(
        sqlx::query_scalar(
            "SELECT key FROM extension_kv
              WHERE site_id = $1 AND extension = $2 AND starts_with(key, $3)
              ORDER BY key LIMIT 1000",
        )
        .bind(site)
        .bind(ext)
        .bind(prefix)
        .fetch_all(&mut *conn),
    )
    .await
    .unwrap_or_default()
}

/// (bytes, keys) the extension stores on the site.
pub async fn usage(conn: &mut PgConnection, site: Uuid, ext: &str) -> sqlx::Result<(i64, i64)> {
    timing::db(
        sqlx::query_as(
            "SELECT COALESCE(sum(octet_length(key) + octet_length(value)), 0)::bigint, count(*)
               FROM extension_kv WHERE site_id = $1 AND extension = $2",
        )
        .bind(site)
        .bind(ext)
        .fetch_one(&mut *conn),
    )
    .await
}

fn check_key(key: &str) -> Result<(), String> {
    if key.is_empty() || key.chars().count() > MAX_KEY || key.chars().any(char::is_control) {
        return Err(format!(
            "A key is 1 to {MAX_KEY} characters, with no control characters."
        ));
    }
    Ok(())
}

/// Stores `value` at `key`, within the quota, and redraws pages that read it.
pub async fn set(db: &PgPool, site: Uuid, ext: &str, key: &str, value: &str) -> Result<(), String> {
    check_key(key)?;
    if value.len() > MAX_VALUE {
        return Err(format!("A value is at most {} KB.", MAX_VALUE >> 10));
    }
    let run = async {
        let mut tx = db.begin().await?;
        // One writer per extension at a time, so two writes can't both fit the quota.
        let here: Option<String> = sqlx::query_scalar(
            "SELECT name FROM extension WHERE site_id = $1 AND name = $2 FOR UPDATE",
        )
        .bind(site)
        .bind(ext)
        .fetch_optional(&mut *tx)
        .await?;
        if here.is_none() {
            return Ok(Err("This extension is not installed here.".to_owned()));
        }
        let (bytes, count, exists): (i64, i64, bool) = sqlx::query_as(
            "SELECT COALESCE(sum(octet_length(key) + octet_length(value))
                             FILTER (WHERE key <> $3), 0)::bigint,
                    count(*) FILTER (WHERE key <> $3),
                    bool_or(key = $3) IS TRUE
               FROM extension_kv WHERE site_id = $1 AND extension = $2",
        )
        .bind(site)
        .bind(ext)
        .bind(key)
        .fetch_one(&mut *tx)
        .await?;
        let _ = exists;
        let after = bytes + (key.len() + value.len()) as i64;
        if after > QUOTA_BYTES {
            return Ok(Err(format!(
                "That would store {} KB; each extension may keep {} KB on a site.",
                (after + 1023) / 1024,
                QUOTA_BYTES >> 10
            )));
        }
        if count + 1 > MAX_KEYS {
            return Ok(Err(format!(
                "Each extension may keep at most {MAX_KEYS} keys on a site."
            )));
        }
        sqlx::query(
            "INSERT INTO extension_kv (site_id, extension, key, value) VALUES ($1, $2, $3, $4)
             ON CONFLICT (site_id, extension, key)
             DO UPDATE SET value = excluded.value, updated_at = now()",
        )
        .bind(site)
        .bind(ext)
        .bind(key)
        .bind(value)
        .execute(&mut *tx)
        .await?;
        let purge = super::rerender(&mut tx, site, &[dep(ext, key), any_dep(ext)]).await?;
        tx.commit().await?;
        purge.send();
        Ok::<_, sqlx::Error>(Ok(()))
    };
    run.await.map_err(|e| e.to_string())?
}

/// Removes `key` (a missing key is fine), and redraws pages that read it.
pub async fn delete(db: &PgPool, site: Uuid, ext: &str, key: &str) -> Result<(), String> {
    check_key(key)?;
    let run = async {
        let mut tx = db.begin().await?;
        let n = sqlx::query(
            "DELETE FROM extension_kv WHERE site_id = $1 AND extension = $2 AND key = $3",
        )
        .bind(site)
        .bind(ext)
        .bind(key)
        .execute(&mut *tx)
        .await?
        .rows_affected();
        let purge = if n > 0 {
            super::rerender(&mut tx, site, &[dep(ext, key), any_dep(ext)]).await?
        } else {
            crate::content::render::Purge::default()
        };
        tx.commit().await?;
        purge.send();
        Ok::<_, sqlx::Error>(())
    };
    run.await.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use crate::sites::tests::two;
    use base64::Engine;
    use serde_json::json;

    async fn install(t: &crate::sites::tests::Two, host: &str) {
        let pkg = base64::engine::general_purpose::STANDARD
            .encode(super::super::tests::fixture("hello.bext"));
        let (s, body) = t
            .send(
                "POST",
                host,
                "/api/v1/extensions",
                Some(json!({"package": pkg})),
            )
            .await;
        assert!(s.is_success(), "{body}");
    }

    #[tokio::test]
    async fn the_store_keeps_to_its_quota() {
        let t = two().await;
        install(&t, "portalder.gov").await;
        let (db, a) = (&t.db, t.a);
        super::set(db, a, "hello", "greeting", "Hi").await.unwrap();
        let mut c = db.acquire().await.unwrap();
        assert_eq!(
            super::get(&mut c, a, "hello", "greeting").await.as_deref(),
            Some("Hi")
        );
        // Sizes.
        assert!(
            super::set(db, a, "hello", &"k".repeat(201), "x")
                .await
                .is_err()
        );
        assert!(
            super::set(db, a, "hello", "big", &"x".repeat(65 << 10))
                .await
                .is_err()
        );
        // Fill to just under 1 MB with 60 KB values, then one more is refused.
        let v = "x".repeat(62 << 10);
        for i in 0..16 {
            super::set(db, a, "hello", &format!("chunk{i:02}"), &v)
                .await
                .unwrap();
        }
        let err = super::set(db, a, "hello", "chunk16", &v).await.unwrap_err();
        assert!(err.contains("1024 KB"), "{err}");
        let (bytes, n) = super::usage(&mut c, a, "hello").await.unwrap();
        assert!(bytes <= super::QUOTA_BYTES && n == 17, "{bytes} {n}");
        // Replacing a value counts the new size, not both.
        super::set(db, a, "hello", "chunk00", &v).await.unwrap();
        // Deleting makes room.
        super::delete(db, a, "hello", "chunk00").await.unwrap();
        super::set(db, a, "hello", "chunk16", &v).await.unwrap();
        assert_eq!(super::keys(&mut c, a, "hello", "chunk").await.len(), 16);
        // Not installed: nothing stored.
        assert!(super::set(db, a, "nosuch", "k", "v").await.is_err());
    }

    #[tokio::test]
    async fn the_store_is_per_site_and_goes_with_the_extension() {
        let t = two().await;
        t.admin_of(t.b).await;
        install(&t, "portalder.gov").await;
        install(&t, "parks.portalder.gov").await;
        super::set(&t.db, t.a, "hello", "secret", "A's")
            .await
            .unwrap();
        let mut c = t.db.acquire().await.unwrap();
        assert_eq!(super::get(&mut c, t.b, "hello", "secret").await, None);
        assert!(super::keys(&mut c, t.b, "hello", "").await.is_empty());
        // A page that read the key is drawn again when it changes.
        let (_, page) = t
            .send(
                "POST",
                "portalder.gov",
                "/api/v1/content",
                Some(json!({"type": "page", "path": "/kv", "values": {"title": "KV"}, "sections": []})),
            )
            .await;
        let id = serde_json::from_str::<serde_json::Value>(&page).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        t.send(
            "POST",
            "portalder.gov",
            &format!("/api/v1/content/{id}/transitions"),
            Some(json!({"action": "publish"})),
        )
        .await;
        sqlx::query(
            "UPDATE rendered_page SET dependencies = dependencies || $1::text WHERE path = '/kv'",
        )
        .bind(super::dep("hello", "secret"))
        .execute(&t.db)
        .await
        .unwrap();
        super::set(&t.db, t.a, "hello", "secret", "changed")
            .await
            .unwrap();
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM rendered_page WHERE path = '/kv'")
            .fetch_one(&t.db)
            .await
            .unwrap();
        assert_eq!(left, 0);
        // Removing the extension keeps its store for the 30-day hold; after that the sweep
        // removes it, on its site only.
        super::set(&t.db, t.b, "hello", "mine", "B's")
            .await
            .unwrap();
        let (s, _) = t
            .send("DELETE", "portalder.gov", "/api/v1/extensions/hello", None)
            .await;
        assert!(s.is_success());
        sqlx::query("UPDATE extension SET removed_at = now() - interval '31 days' WHERE removed_at IS NOT NULL")
            .execute(&t.db)
            .await
            .unwrap();
        crate::extensions::sweep(&t.db).await.unwrap();
        let rows: Vec<(uuid::Uuid, String)> =
            sqlx::query_as("SELECT site_id, key FROM extension_kv")
                .fetch_all(&t.db)
                .await
                .unwrap();
        assert_eq!(rows, vec![(t.b, "mine".to_owned())]);
    }
}
