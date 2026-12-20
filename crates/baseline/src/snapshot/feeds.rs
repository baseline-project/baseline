//! The sitemap and the RSS feed, drawn from the live items alone, so what a snapshot takes off the
//! site leaves them with it. The public edition's router serves them (`/sitemap.xml`,
//! `/rss.xml`); the import's smoke check draws the sitemap.
use sqlx::PgConnection;
use uuid::Uuid;

/// How many of the newest pages the feed lists.
pub const FEED_ITEMS: i64 = 50;

fn xml(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\'' => o.push_str("&apos;"),
            c if (c as u32) < 0x20 && !matches!(c, '\n' | '\r' | '\t') => {}
            c => o.push(c),
        }
    }
    o
}

async fn origin(conn: &mut PgConnection, site: Uuid) -> sqlx::Result<String> {
    let o: String = sqlx::query_scalar("SELECT origin FROM site WHERE id = $1")
        .bind(site)
        .fetch_one(conn)
        .await?;
    // The public edition's own address, not the management side's (RT-PUB-7).
    let o = crate::sites::shown_origin(o);
    Ok(o.trim_end_matches('/').to_owned())
}

/// `/sitemap.xml`: every live page, and its address in each live language it is translated
/// into.
pub async fn sitemap(conn: &mut PgConnection, site: Uuid) -> sqlx::Result<String> {
    let base = origin(conn, site).await?;
    let rows: Vec<(String, Option<chrono::DateTime<chrono::Utc>>)> = sqlx::query_as(
        "SELECT i.path, i.published_at FROM content_item i
          WHERE i.site_id = $1 AND i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL
         UNION ALL
         SELECT '/' || t.lang || CASE WHEN i.path = '/' THEN '' ELSE i.path END, t.published_at
           FROM content_translation t
           JOIN content_item i ON i.id = t.item_id
           JOIN site_language l ON l.site_id = t.site_id AND l.code = t.lang
          WHERE i.site_id = $1 AND i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL
            AND t.published_revision_id IS NOT NULL AND l.live AND NOT l.is_default
          ORDER BY 1",
    )
    .bind(site)
    .fetch_all(conn)
    .await?;
    let mut out = String::from(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<urlset xmlns=\"http://www.sitemaps.org/schemas/sitemap/0.9\">\n",
    );
    for (path, at) in rows {
        out.push_str(&format!(
            "<url><loc>{}</loc>",
            xml(&format!("{base}{path}"))
        ));
        if let Some(at) = at {
            out.push_str(&format!("<lastmod>{}</lastmod>", at.format("%Y-%m-%d")));
        }
        out.push_str("</url>\n");
    }
    out.push_str("</urlset>\n");
    Ok(out)
}

/// `/rss.xml`: the newest live pages, newest first, with their summaries as plain text.
pub async fn rss(conn: &mut PgConnection, site: Uuid) -> sqlx::Result<String> {
    let base = origin(conn, site).await?;
    let name: String = sqlx::query_scalar("SELECT name FROM site WHERE id = $1")
        .bind(site)
        .fetch_one(&mut *conn)
        .await?;
    type Entry = (
        Uuid,
        String,
        String,
        Option<String>,
        Option<chrono::DateTime<chrono::Utc>>,
    );
    let rows: Vec<Entry> = sqlx::query_as(
        "SELECT i.id, i.path, r.title, r.field_values ->> 'summary', i.published_at
               FROM content_item i JOIN content_revision r ON r.id = i.published_revision_id
              WHERE i.site_id = $1 AND i.trashed_at IS NULL
              ORDER BY i.published_at DESC NULLS LAST, i.id LIMIT $2",
    )
    .bind(site)
    .bind(FEED_ITEMS)
    .fetch_all(conn)
    .await?;
    let mut out = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<rss version=\"2.0\">\n<channel>\n<title>{}</title>\n<link>{}/</link>\n<description>{}</description>\n",
        xml(&name),
        xml(&base),
        xml(&name)
    );
    for (id, path, title, summary, at) in rows {
        out.push_str(&format!(
            "<item><title>{}</title><link>{}</link><guid isPermaLink=\"false\">{id}</guid>",
            xml(&title),
            xml(&format!("{base}{path}"))
        ));
        if let Some(s) = summary.as_deref().map(plain).filter(|s| !s.is_empty()) {
            out.push_str(&format!("<description>{}</description>", xml(&s)));
        }
        if let Some(at) = at {
            out.push_str(&format!("<pubDate>{}</pubDate>", at.to_rfc2822()));
        }
        out.push_str("</item>\n");
    }
    out.push_str("</channel>\n</rss>\n");
    Ok(out)
}

fn plain(html: &str) -> String {
    let mut s = String::new();
    crate::search::index::words(&serde_json::Value::String(html.to_owned()), &mut s);
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    #[test]
    fn xml_escapes() {
        assert_eq!(
            super::xml("a & <b> \"c\" 'd'\u{1}"),
            "a &amp; &lt;b&gt; &quot;c&quot; &apos;d&apos;"
        );
    }
}
