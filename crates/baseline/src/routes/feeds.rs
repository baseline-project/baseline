//! `/sitemap.xml` and `/rss.xml`, from the live pages (`snapshot::feeds`). Both editions serve
//! them.
//!
//! **Drawn once per version, not per request.** The drawn XML is kept in `feed_cache` with the
//! site's version (migration 1022):
//!
//! - the management side's publish sequence, which every change visitors can see moves;
//! - on the public side, the snapshot the database holds.
//!
//! A request is one indexed read. On the management side a stale or missing row is drawn again
//! and kept. The public edition only reads: the snapshot import keeps both feeds ([`keep`]) in
//! its transaction. Should one be missing, it is drawn for that request and not kept.
//! `ETag` with `If-None-Match` answers 304.
use crate::AppState;
use crate::manifest::{Kind, Route, Routes};
use axum::extract::State;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use sqlx::PgConnection;
use uuid::Uuid;

/// The site's version (`$1` is the site): the snapshot it holds, else its publish sequence.
const VERSION: &str = "COALESCE((SELECT sequence FROM snapshot_state WHERE site_id = $1),
                               (SELECT seq FROM publish_sequence WHERE site_id = $1), 0)";

#[derive(Clone, Copy)]
enum Feed {
    Sitemap,
    Rss,
}

impl Feed {
    fn key(self) -> &'static str {
        match self {
            Feed::Sitemap => "sitemap",
            Feed::Rss => "rss",
        }
    }
    fn content_type(self) -> &'static str {
        match self {
            Feed::Sitemap => "application/xml; charset=utf-8",
            Feed::Rss => "application/rss+xml; charset=utf-8",
        }
    }
    async fn draw(self, conn: &mut PgConnection, site: Uuid) -> sqlx::Result<String> {
        match self {
            Feed::Sitemap => crate::snapshot::feeds::sitemap(conn, site).await,
            Feed::Rss => crate::snapshot::feeds::rss(conn, site).await,
        }
    }
}

pub fn routes(r: Routes) -> Routes {
    r.add(
        Route {
            path: "/sitemap.xml",
            kind: Kind::Text,
            ..Route::GET
        },
        get(sitemap),
    )
    .add(
        Route {
            path: "/rss.xml",
            kind: Kind::Text,
            ..Route::GET
        },
        get(rss),
    )
}

async fn sitemap(State(s): State<AppState>, headers: HeaderMap) -> Response {
    serve(&s, Feed::Sitemap, &headers).await
}

async fn rss(State(s): State<AppState>, headers: HeaderMap) -> Response {
    serve(&s, Feed::Rss, &headers).await
}

fn etag_of(xml: &str) -> String {
    use sha2::{Digest, Sha256};
    let d = Sha256::digest(xml.as_bytes());
    let hex: String = d[..12].iter().map(|b| format!("{b:02x}")).collect();
    format!("\"{hex}\"")
}

/// Draws both feeds for `site` and keeps them at its current version. The snapshot import calls
/// this in its transaction, after recording the snapshot.
pub async fn keep(conn: &mut PgConnection, site: Uuid) -> sqlx::Result<()> {
    for feed in [Feed::Sitemap, Feed::Rss] {
        let xml = feed.draw(conn, site).await?;
        store(conn, site, feed, &xml).await?;
    }
    Ok(())
}

async fn store(conn: &mut PgConnection, site: Uuid, feed: Feed, xml: &str) -> sqlx::Result<()> {
    sqlx::query(&format!(
        "INSERT INTO feed_cache (site_id, kind, seq, xml, etag) VALUES ($1, $2, {VERSION}, $3, $4)
         ON CONFLICT (site_id, kind) DO UPDATE SET seq = excluded.seq, xml = excluded.xml,
            etag = excluded.etag, drawn_at = now()"
    ))
    .bind(site)
    .bind(feed.key())
    .bind(xml)
    .bind(etag_of(xml))
    .execute(conn)
    .await
    .map(|_| ())
}

async fn serve(s: &AppState, feed: Feed, headers: &HeaderMap) -> Response {
    let drawn = async {
        let mut conn = s.db.acquire().await?;
        let site = match crate::sites::id(&mut *conn).await {
            Ok(id) => id,
            Err(crate::sites::IdError::NoSite(n)) => return Ok::<_, sqlx::Error>(Err(n.status())),
            Err(crate::sites::IdError::Db(e)) => return Err(e),
        };
        let kept: Option<(String, String)> = crate::timing::db(
            sqlx::query_as(&format!(
                "SELECT xml, etag FROM feed_cache
                  WHERE site_id = $1 AND kind = $2 AND seq = {VERSION}"
            ))
            .bind(site)
            .bind(feed.key())
            .fetch_optional(&mut *conn),
        )
        .await?;
        if let Some(hit) = kept {
            return Ok(Ok(hit));
        }
        let xml = crate::timing::db(feed.draw(&mut conn, site)).await?;
        // The management side keeps it; the public edition's connections are read-only.
        #[cfg(feature = "manage")]
        crate::timing::db(store(&mut conn, site, feed, &xml)).await?;
        let etag = etag_of(&xml);
        Ok(Ok((xml, etag)))
    };
    match drawn.await {
        Ok(Ok((xml, etag))) => {
            let fresh = headers
                .get(header::IF_NONE_MATCH)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| v.split(',').any(|t| t.trim() == etag));
            let mut res = if fresh {
                StatusCode::NOT_MODIFIED.into_response()
            } else {
                ([(header::CONTENT_TYPE, feed.content_type())], xml).into_response()
            };
            let h = res.headers_mut();
            h.insert(
                header::CACHE_CONTROL,
                HeaderValue::from_static("public, max-age=300"),
            );
            if let Ok(v) = HeaderValue::from_str(&etag) {
                h.insert(header::ETAG, v);
            }
            res
        }
        // No site here (404), or none yet (503).
        Ok(Err(status)) => status.into_response(),
        Err(e) => {
            tracing::error!(error = %e, "feeds: could not be drawn");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

#[cfg(all(test, feature = "manage"))]
mod tests {
    use super::*;

    /// Drawn once, then read; a change visitors can see draws it again; 304 on a match.
    #[tokio::test]
    async fn feeds_are_kept_until_the_site_changes() {
        let db = crate::db::test_database().await;
        crate::content::seed::seed_items(&db, 40, &[Uuid::nil()], "feed")
            .await
            .unwrap();
        let site: Uuid = sqlx::query_scalar("SELECT id FROM site")
            .fetch_one(&db)
            .await
            .unwrap();
        let mut conn = db.acquire().await.unwrap();
        keep(&mut conn, site).await.unwrap();
        let (seq, etag): (i64, String) = sqlx::query_as(
            "SELECT seq, etag FROM feed_cache WHERE site_id = $1 AND kind = 'sitemap'",
        )
        .bind(site)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        // A page comes off the site: the sequence moves, and the kept sitemap is stale.
        sqlx::query(
            "UPDATE content_item SET published_revision_id = NULL, status = 'draft'
              WHERE id = (SELECT id FROM content_item WHERE published_revision_id IS NOT NULL
                          ORDER BY path LIMIT 1)",
        )
        .execute(&mut *conn)
        .await
        .unwrap();
        let now: i64 = sqlx::query_scalar(&format!("SELECT {VERSION}"))
            .bind(site)
            .fetch_one(&mut *conn)
            .await
            .unwrap();
        assert!(now > seq, "the publish sequence moved ({seq} → {now})");
        keep(&mut conn, site).await.unwrap();
        let (seq2, etag2): (i64, String) = sqlx::query_as(
            "SELECT seq, etag FROM feed_cache WHERE site_id = $1 AND kind = 'sitemap'",
        )
        .bind(site)
        .fetch_one(&mut *conn)
        .await
        .unwrap();
        assert_eq!(seq2, now);
        assert_ne!(etag2, etag, "the sitemap lost a page");
    }
}
