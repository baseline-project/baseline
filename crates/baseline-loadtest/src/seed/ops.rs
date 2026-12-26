//! Home, search, notifications and reports (migration 0540): what a site that has been live
//! for a month has, so H01–H03 and R01–R09 are measured with real volumes.
//!
//! | Table | Rows (reference) |
//! |---|---|
//! | `search_doc` | every item not in the trash (the index the sync job would build) |
//! | `search_published` | every live item, from its published revision (what visitors search) |
//! | `search_word` | the words of those titles; `published` for the ones in a published title |
//! | `activity_log` | 20,000 over 60 days |
//! | `notification` | 120 per editor and for the load-test administrator |
//! | `traffic_hour` | 24 hours of server time for 160 routes, and TTFB for 2,000 pages |
//! | `page_visit_day`, `page_visits` | 30 days of visits for 2,000 pages |
//! | `not_found_day` | 30 days for 300 missing addresses |
//! | `link_problem` | 150 broken links on published pages |
//! | `pdf_check` | every PDF; about a third fail |
//! | `a11y_page_check`, `a11y_issue` | 8% of published pages with 1 to 4 problems (R04, R09) |
//! | `search_synonym`, `search_pin` | a few |
//!
//! Everything is derived from rows earlier seeders made (in id order), so it is deterministic;
//! timestamps are relative to when the seed runs, so "today" is today.
use super::{BoxFuture, Outcome, SeedCx, Seeder};

pub struct Ops;

/// The tables this seeder fills (`--reset` truncates them).
const TABLES: &[&str] = &[
    "search_doc",
    "search_published",
    "search_word",
    "activity_log",
    "notification",
    "notification_cursor",
    "traffic_hour",
    "page_visit_day",
    "page_visits",
    "traffic_24h",
    "not_found_day",
    "not_found_30d",
    "link_problem",
    "pdf_check",
    "axe_scan",
    "search_synonym",
    "search_pin",
    "site_setting",
    "ops_schedule",
    "backup",
    "a11y_issue",
    "a11y_page_check",
];

const STEPS: &[(&str, &str)] = &[
    (
        "search_doc",
        "INSERT INTO search_doc (item_id, site_id, type, revision_id, title, body, published)
         SELECT i.id, i.site_id, i.type, i.latest_revision_id, r.title,
                left(regexp_replace(r.field_values::text || ' ' || r.sections::text,
                     '<[^>]+>|\"[a-z_]+\":|[{}\\[\\],\"]|[0-9a-f]{8}-[0-9a-f-]{27}', ' ', 'g'), 20000),
                i.published_revision_id IS NOT NULL
           FROM content_item i JOIN content_revision r ON r.id = i.latest_revision_id
          WHERE i.trashed_at IS NULL",
    ),
    (
        // As the sync job would leave it, so a server started on the seed has nothing to index
        // while the load test measures it.
        "search_published",
        "INSERT INTO search_published (item_id, site_id, type, revision_id, title, body)
         SELECT i.id, i.site_id, i.type, i.published_revision_id, r.title,
                left(regexp_replace(r.field_values::text || ' ' || r.sections::text,
                     '<[^>]+>|\"[a-z_]+\":|[{}\\[\\],\"]|[0-9a-f]{8}-[0-9a-f-]{27}', ' ', 'g'), 20000)
           FROM content_item i JOIN content_revision r ON r.id = i.published_revision_id
          WHERE i.trashed_at IS NULL",
    ),
    (
        "search_word",
        "INSERT INTO search_word (word, published)
         SELECT x.w, bool_or(x.live)
           FROM (SELECT regexp_split_to_table(lower(d.title), '[^[:alnum:]]+') AS w, false AS live
                   FROM search_doc d
                 UNION ALL
                 SELECT regexp_split_to_table(lower(p.title), '[^[:alnum:]]+'), true
                   FROM search_published p) x
          WHERE length(x.w) BETWEEN 3 AND 40
          GROUP BY x.w",
    ),
    (
        "activity_log",
        "INSERT INTO activity_log (at, level, source, message)
         SELECT now() - (g * interval '259 seconds'),
                (ARRAY['info','warning','failed','info','warning','warning','warning','failed','info','info','info','info','failed'])[1 + g % 13],
                (ARRAY['Publishing','Sign in','Email','Search','Link checker','PDF check','Accessibility scan',
                       'Media','Agents','Cache','Settings','Retention','Jobs'])[1 + g % 13],
                CASE g % 13
                  WHEN 0 THEN 'Scheduled: \"Item ' || g || '\" is now live.'
                  WHEN 1 THEN 'Sign-in blocked after 5 tries for editor' || (g % 50) || '@reference.test.'
                  WHEN 2 THEN 'Email could not be sent to editor' || (g % 50) || '@reference.test: mailbox is full.'
                  WHEN 3 THEN 'Search index rebuilt. 9,800 pages in 38 seconds.'
                  WHEN 4 THEN 'Link checker found ' || (1 + g % 9) || CASE WHEN g % 9 = 0 THEN ' broken link.' ELSE ' broken links.' END
                  WHEN 5 THEN 'PDF check read 412 files; 38 cannot be used by everyone.'
                  WHEN 6 THEN 'The accessibility checker scanned 300 pages; 12 have problems.'
                  WHEN 7 THEN 'Image \"harbor-' || g || '.tiff\" could not be resized: file is damaged.'
                  WHEN 8 THEN 'Permit Desk agent asked for approval on \"Item ' || g || '\".'
                  WHEN 9 THEN (ARRAY['Maribel Pruitt','Omar Haddad','Aisha Osei','Luis Whitlock','Grace Marsh'])[1 + g % 5] || ' cleared the cache: 1,284 pages.'
                  WHEN 10 THEN (ARRAY['Maribel Pruitt','Omar Haddad','Aisha Osei','Luis Whitlock','Grace Marsh'])[1 + g % 5] || ' changed Site basics.'
                  WHEN 11 THEN 'Removed 120 log lines, 40 old notifications, 0 old revisions and 3 items from the trash.'
                  ELSE 'Making image sizes failed: it took too long.' END
           FROM generate_series(1, 20000) g",
    ),
    (
        "notification",
        "INSERT INTO notification (id, principal_id, kind, title, body, href, action, actor_id, source_key, created_at, read_at)
         SELECT md5(p.id::text || g)::uuid, p.id,
                (ARRAY['review','agent','check','mention'])[1 + g % 4],
                CASE g % 4 WHEN 0 THEN who.name || ' asked you to review ' || i.title
                           WHEN 1 THEN 'Permit Desk agent wants to publish ' || i.title
                           WHEN 2 THEN 'Check failed: Link checker found ' || (1 + g % 5) || CASE WHEN g % 5 = 0 THEN ' broken link' ELSE ' broken links' END
                           ELSE who.name || ' mentioned you in ' || i.title END,
                CASE g % 4 WHEN 2 THEN 'On ' || i.title || '.' ELSE 'Page.' END,
                '/admin/content/' || i.id || '/edit',
                (ARRAY['Review','See changes','See links','Open page'])[1 + g % 4],
                CASE WHEN g % 4 IN (0, 3) THEN who.id END, 'seed:' || g, now() - (g * interval '97 minutes'),
                CASE WHEN g > 6 THEN now() - (g * interval '90 minutes') END
           FROM person p
           CROSS JOIN generate_series(1, 120) g
           JOIN LATERAL (SELECT id, title FROM content_item ORDER BY id OFFSET (g * 37) % 5000 LIMIT 1) i ON true
           -- A colleague who asked or mentioned, named as the live notifications name them.
           JOIN LATERAL (SELECT q.id, q.name FROM person q
                          WHERE q.status = 'active' AND q.id <> p.id AND q.name <> ''
                          ORDER BY md5(q.id::text || g) LIMIT 1) who ON true
          WHERE p.status = 'active'",
    ),
    (
        "traffic_hour (server)",
        "INSERT INTO traffic_hour (kind, hour, key, n, total_us, buckets)
         SELECT 'server', date_trunc('hour', now()) - h * interval '1 hour',
                'GET /seeded/route-' || r || '/{id}', 400, 400 * (800 + r * 40),
                ARRAY(SELECT CASE WHEN b BETWEEN 8 + r % 6 AND 12 + r % 6 THEN 80 ELSE 0 END
                        FROM generate_series(0, 43) b)
           FROM generate_series(0, 23) h, generate_series(1, 160) r",
    ),
    (
        "traffic_hour (ttfb)",
        "INSERT INTO traffic_hour (kind, site_id, hour, key, n, total_us, buckets)
         SELECT 'ttfb', site_only(), date_trunc('hour', now()) - h * interval '1 hour', p.path, 6, 6 * (18000 + (p.n % 30) * 1000),
                ARRAY(SELECT CASE WHEN b BETWEEN 17 + p.n % 4 AND 18 + p.n % 4 THEN 3 ELSE 0 END
                        FROM generate_series(0, 43) b)
           FROM generate_series(0, 23) h,
                (SELECT path, row_number() OVER (ORDER BY id) AS n FROM content_item
                  WHERE published_revision_id IS NOT NULL AND trashed_at IS NULL ORDER BY id LIMIT 2000) p",
    ),
    (
        "traffic_hour (all pages)",
        "INSERT INTO traffic_hour (kind, site_id, hour, key, n, total_us, buckets)
         SELECT 'ttfb', site_only(), hour, '(all)', sum(n), sum(total_us),
                ARRAY(SELECT sum(b)::bigint FROM traffic_hour t2, unnest(t2.buckets) WITH ORDINALITY u(b, i)
                       WHERE t2.kind = 'ttfb' AND t2.hour = t.hour AND t2.key <> '(all)' GROUP BY i ORDER BY i)
           FROM traffic_hour t WHERE kind = 'ttfb' GROUP BY hour",
    ),
    (
        "page_visit_day",
        "INSERT INTO page_visit_day (path, day, visits)
         SELECT p.path, current_date - d, 1 + (p.n * 7 + d * 3) % 60
           FROM generate_series(0, 29) d,
                (SELECT path, row_number() OVER (ORDER BY id) AS n FROM content_item
                  WHERE published_revision_id IS NOT NULL AND trashed_at IS NULL ORDER BY id LIMIT 2000) p",
    ),
    (
        "not_found_day",
        "INSERT INTO not_found_day (path, day, hits, referrer)
         SELECT '/old/missing-page-' || m, current_date - d, 1 + (m * 13 + d) % (400 / m + 2),
                (ARRAY['google.com','facebook.com','portalder.gov/services','','bing.com'])[1 + (m + d) % 5]
           FROM generate_series(1, 300) m, generate_series(0, 29) d",
    ),
    (
        "link_problem",
        "INSERT INTO link_problem (id, item_id, url, link_text, section_id, section_label, problem, detail, first_seen, last_seen)
         SELECT md5('link' || n)::uuid, i.id,
                CASE WHEN n % 3 = 0 THEN 'https://harborcommission.example.org/notices/' || n
                     ELSE '/services/retired-page-' || n END,
                'Old link ' || n, '', 'Text section',
                CASE WHEN n % 3 = 0 THEN 'no_answer' ELSE 'not_found' END, '404',
                now() - (n * interval '7 hours'), now()
           FROM (SELECT id, row_number() OVER (ORDER BY id) AS n FROM content_item
                  WHERE published_revision_id IS NOT NULL AND trashed_at IS NULL ORDER BY id LIMIT 150) i",
    ),
    (
        "pdf_check",
        "INSERT INTO pdf_check (media_id, sha256, pages, tagged, has_title, has_lang, has_text, form_fields,
                                unlabeled_fields, result, problems)
         SELECT m.id, m.sha256, 1 + n % 28, n % 3 <> 0, n % 5 <> 0, n % 4 <> 0, n % 7 <> 0,
                CASE WHEN n % 11 = 0 THEN 4 ELSE 0 END, CASE WHEN n % 11 = 0 THEN 3 ELSE 0 END,
                CASE WHEN n % 7 = 0 THEN 'cannot_read' WHEN n % 11 = 0 THEN 'cannot_fill'
                     WHEN n % 3 = 0 OR n % 5 = 0 OR n % 4 = 0 THEN 'hard_to_follow' ELSE 'ok' END,
                CASE WHEN n % 7 = 0 THEN ARRAY['Scanned image, no readable text']
                     WHEN n % 11 = 0 THEN ARRAY['Form fields have no labels']
                     WHEN n % 3 = 0 THEN ARRAY['No tags. Reading order unclear']
                     WHEN n % 5 = 0 OR n % 4 = 0 THEN ARRAY['No document title or language']
                     ELSE '{}'::text[] END
           FROM (SELECT id, sha256, row_number() OVER (ORDER BY id) AS n FROM media
                  WHERE mime = 'application/pdf') m",
    ),
    (
        "a11y_page_check",
        "INSERT INTO a11y_page_check (item_id, site_id, revision_id, rules_version, problems, notices)
         SELECT i.id, i.site_id, i.published_revision_id, 1, CASE WHEN i.n % 13 = 0 THEN 0 ELSE 1 + i.n % 4 END, i.n % 3
           FROM (SELECT id, site_id, published_revision_id, row_number() OVER (ORDER BY id) AS n FROM content_item
                  WHERE published_revision_id IS NOT NULL AND trashed_at IS NULL ORDER BY id) i
          WHERE i.n % 12 = 0 OR i.n % 13 = 0",
    ),
    (
        "a11y_issue",
        "INSERT INTO a11y_issue (item_id, n, rule, check_id, severity, wcag, title, message)
         SELECT c.item_id, k,
                (ARRAY['img-alt-missing','heading-skip','link-ambiguous','reading-level'])[1 + (k + c.problems) % 4],
                (ARRAY['images','headings','links','reading'])[1 + (k + c.problems) % 4],
                CASE WHEN (k + c.problems) % 4 = 0 THEN 'error' ELSE 'warning' END,
                (ARRAY['1.1.1','1.3.1','2.4.4','3.1.5'])[1 + (k + c.problems) % 4],
                (ARRAY['Image has no alt text','Heading jumps from level 2 to level 4',
                       'Link text says \"click here\"','Reading level is grade 12'])[1 + (k + c.problems) % 4],
                (ARRAY['Describe the image for people who cannot see it.','Use the next heading level down.',
                       'Say where the link goes.','Use shorter sentences and words.'])[1 + (k + c.problems) % 4]
           FROM a11y_page_check c, generate_series(0, 3) k WHERE k < c.problems",
    ),
    (
        "search_synonym",
        "INSERT INTO search_synonym (id, term, also) VALUES
           ('01938a00-0000-7000-8000-0000000005a1', 'dump', 'transfer station'),
           ('01938a00-0000-7000-8000-0000000005a2', 'trash day', 'garbage and recycling pickup'),
           ('01938a00-0000-7000-8000-0000000005a3', 'dog license', 'pet registration')",
    ),
    (
        "search_pin",
        "INSERT INTO search_pin (id, term, item_id)
         SELECT '01938a00-0000-7000-8000-0000000005b1', 'about', id FROM content_item WHERE path = '/about'",
    ),
    (
        "ops_schedule",
        "INSERT INTO ops_schedule (task, last_run_at) VALUES
           ('links.check', now()), ('pdf.check', now()), ('axe.scan', now()), ('retention', now()),
           ('search.sync', now()), ('traffic.rollup', now()), ('backups.tick', now())",
    ),
    (
        // Last night's backup is done, so a server started on the seed doesn't dump the whole
        // site in the background while the load test measures it.
        "backup",
        "INSERT INTO backup (id, site_id, reason, status, started_at, finished_at)
         SELECT '01938a00-0000-7000-8000-0000000005c1', id, 'scheduled', 'complete', now(), now()
           FROM site",
    ),
];

impl Seeder for Ops {
    fn name(&self) -> &'static str {
        "ops"
    }

    fn tables(&self) -> &'static [&'static str] {
        TABLES
    }

    fn seed<'a>(&'a self, cx: &'a SeedCx) -> BoxFuture<'a, anyhow::Result<Outcome>> {
        Box::pin(async move {
            if !cx.table_exists("activity_log").await? {
                return Ok(Outcome::Skipped("ops tables don't exist".into()));
            }
            // The load test signs in as this administrator; give it an inbox too.
            baseline::auth::dev::ensure_loadtest_admin(&cx.db).await?;
            // The agent screens and APIs use the load-test agent as their sample id, so it must
            // exist even when the run has no `BASELINE_AGENT_TOKEN` (which would have made it).
            baseline::agents::dev::ensure_loadtest_agent(&cx.db).await?;
            let mut rows = 0u64;
            for (what, sql) in STEPS {
                let r = sqlx::raw_sql(sql)
                    .execute(&cx.db)
                    .await
                    .map_err(|e| anyhow::anyhow!("seeding {what}: {e}"))?;
                rows += r.rows_affected();
            }
            // The roll-ups reports read, as the five-minute job would make them.
            baseline::checks::traffic::rollup(&cx.db).await?;
            Ok(Outcome::Seeded(rows))
        })
    }
}
