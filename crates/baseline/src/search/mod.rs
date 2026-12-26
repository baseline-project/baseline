//! Search: content, people, settings and actions from one box (H02), and the content index
//! behind it (T05).
//!
//! # Interface
//!
//! - [`everything`]: what the ⌘K box and `/admin/search` show, grouped: content, people and
//!   agents, settings pages, actions. A few of each.
//! - [`content`]: content only, ranked and paged (the "Search all content" page and the
//!   `search.content` operation).
//! - [`sync`] keeps the [index] current (a job every minute, and after T05 changes);
//!   [`rebuild`] starts again from nothing.
//!
//! # How content is found
//!
//! Postgres full-text search (English stemming, every word as a prefix, so "perm" finds
//! "permit") over each item's title and words, the title weighted above the body; when that
//! finds little, the words typed are swapped for the nearest words in titles (trigram
//! similarity, so "permt" does too) and the search runs again. Synonyms from T05 widen the query
//! ("dump" also finds "transfer station"); pinned results come first. Only a few hundred
//! candidates are ranked, so a common word costs the same as a rare one.
//!
//! # Which revision
//!
//! An item has two documents in the index ([`index`]). A signed-in editor's search reads the
//! latest revision, drafts included. A `published_only` search (the site search, the public API
//! and MCP tools, an agent that asks for it) reads the published revision for everything: the
//! words it matches and ranks by, the title and summary it shows, and the words a typo is
//! corrected to. Nothing of a newer draft reaches it, not even the order of the results. Nor
//! do the words of the revision a publish replaced: a page is matched by its indexed words only
//! while they are of its current published revision.
pub mod index;
#[cfg(all(test, feature = "manage"))]
mod site_tests;
pub mod terms;
#[cfg(all(test, feature = "manage"))]
mod terms_site_tests;

#[cfg(feature = "manage")]
use crate::auth::{CurrentPrincipal, permissions};
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use uuid::Uuid;

#[cfg(feature = "manage")]
pub use index::{SYNC_JOB, handlers, rebuild, sync};

/// What a hit is, for its icon and group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Content,
    Person,
    Agent,
    Setting,
    Action,
}

/// One result line.
#[derive(Clone, Debug)]
pub struct Hit {
    pub kind: Kind,
    pub title: String,
    /// At the right: "Service, Draft", "Agent", "Settings, Email".
    pub meta: String,
    pub href: String,
    /// Lucide icon.
    pub icon: &'static str,
    /// An action that is a form post (creating something), not a link.
    pub post: bool,
    /// Form fields for a post action.
    pub fields: Vec<(String, String)>,
}

/// [`everything`]'s answer.
#[derive(Clone, Debug, Default)]
pub struct Results {
    pub content: Vec<Hit>,
    pub people: Vec<Hit>,
    pub settings: Vec<Hit>,
    pub actions: Vec<Hit>,
}

impl Results {
    pub fn is_empty(&self) -> bool {
        self.content.is_empty()
            && self.people.is_empty()
            && self.settings.is_empty()
            && self.actions.is_empty()
    }
    pub fn len(&self) -> usize {
        self.content.len() + self.people.len() + self.settings.len() + self.actions.len()
    }
}

/// A content result from [`content`].
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct ContentHit {
    pub id: Uuid,
    /// The latest revision's title; the published revision's for `published_only` searches.
    pub title: String,
    pub type_label: String,
    /// The item's status; always `published` for `published_only` searches, which say nothing
    /// of a newer draft.
    pub status: String,
    /// The status as the admin shows it (`fmt::item_status`), which knows of a live page under
    /// a newer version.
    pub status_words: String,
    pub path: String,
    pub pinned: bool,
    pub score: f32,
    /// The published summary (HTML), for `published_only` searches; `None` otherwise.
    pub summary: Option<String>,
}

/// Options for [`content`].
#[derive(Clone, Debug)]
pub struct ContentQuery<'a> {
    pub q: &'a str,
    /// Only what visitors can see (the public site search, agents' `search.content`): live
    /// items, by their published revision alone.
    pub published_only: bool,
    pub limit: i64,
    pub offset: i64,
}

/// `%q%` for ILIKE, with the wildcards in `q` escaped.
fn like(q: &str) -> String {
    let mut s = String::with_capacity(q.len() + 2);
    s.push('%');
    for c in q.chars() {
        if matches!(c, '%' | '_' | '\\') {
            s.push('\\');
        }
        s.push(c);
    }
    s.push('%');
    s
}

/// Normalises what was typed: trimmed, at most 100 characters.
pub fn clean(q: &str) -> String {
    q.trim().chars().take(100).collect()
}

/// Lower-case words of `s` (letters and digits).
fn tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .take(12)
        .collect()
}

/// The `to_tsquery` text: every word typed, each as a prefix (so "perm" finds "permit"), or
/// any synonym as a phrase. `transfer` and `transfer station`:
/// `(transfer:*) | (transfer <-> station)`.
pub fn tsquery_text(q: &str, also: &[String]) -> String {
    let mut parts = Vec::new();
    let main = tokens(q);
    if !main.is_empty() {
        parts.push(
            main.iter()
                .map(|w| format!("{w}:*"))
                .collect::<Vec<_>>()
                .join(" & "),
        );
    }
    for a in also {
        let t = tokens(a);
        if !t.is_empty() {
            parts.push(t.join(" <-> "));
        }
    }
    parts
        .into_iter()
        .map(|p| format!("({p})"))
        .collect::<Vec<_>>()
        .join(" | ")
}

/// The query widened by synonyms, and the pinned items for it.
async fn widen(db: &PgPool, q: &str) -> sqlx::Result<(String, Vec<Uuid>)> {
    let lower = q.to_lowercase();
    let site = crate::sites::current();
    let (also, pins): (Vec<String>, Vec<Uuid>) = tokio::try_join!(
        crate::timing::db(
            sqlx::query_scalar(
                "SELECT also FROM search_synonym
                  WHERE term = $1 AND site_id = COALESCE($2::uuid, site_only())
                 UNION SELECT term FROM search_synonym
                  WHERE lower(also) = $1 AND site_id = COALESCE($2::uuid, site_only()) LIMIT 10",
            )
            .bind(&lower)
            .bind(site)
            .fetch_all(db),
        ),
        crate::timing::db(
            sqlx::query_scalar(
                "SELECT p.item_id FROM search_pin p JOIN content_item i ON i.id = p.item_id
                  WHERE p.term = $1 AND i.site_id = COALESCE($2::uuid, site_only())",
            )
            .bind(&lower)
            .bind(site)
            .fetch_all(db),
        ),
    )?;
    Ok((tsquery_text(q, &also), pins))
}

/// At most this many candidates from each source are ranked (titles, full text).
const CANDIDATES: i64 = 200;

type Row = (
    Uuid,
    String,
    String,
    String,
    String,
    bool,
    f32,
    i64,
    Option<String>,
    // Whether it is live, and when a scheduled revision goes live.
    bool,
    Option<DateTime<Utc>>,
);

/// Content matching `q`, best first, and how many matched (at most 400: the rest are not
/// ranked).
///
/// Candidates: up to 200 items whose title or words match every word typed, the last as a
/// prefix (full text, GIN-indexed), and the pinned items. Only those are ranked (title matches
/// weigh most), so a word on every page costs the same as a rare one. When that finds fewer
/// than three, the words typed are corrected to the nearest words in titles and it runs again,
/// for typos ("permt").
pub async fn content(db: &PgPool, cq: &ContentQuery<'_>) -> sqlx::Result<(Vec<ContentHit>, i64)> {
    let q = clean(cq.q);
    if q.is_empty() {
        return Ok((Vec::new(), 0));
    }
    let mut rows = ranked(db, &q, cq).await?;
    if rows.len() < 3 && cq.offset == 0 && q.chars().count() >= 3 {
        let more = fuzzy(db, &q, cq, &rows).await?;
        rows.extend(more);
    }
    let total = rows.first().map_or(0, |r| r.7.max(rows.len() as i64));
    let now = Utc::now();
    Ok((
        rows.into_iter()
            .map(
                |(id, title, type_label, status, path, pinned, score, _, summary, live, at)| {
                    ContentHit {
                        id,
                        title,
                        type_label,
                        status_words: crate::fmt::item_status(&status, live, at, now).1,
                        status,
                        path,
                        pinned,
                        score,
                        summary,
                    }
                },
            )
            .collect(),
        total,
    ))
}

/// Editors: the latest revision's words (`search_doc`) and the item's own title and status.
/// `$1` the tsquery text, `$2` pinned ids, `$3` limit, `$4` offset, `$5` candidates, `$6` site.
const LATEST: &str = "WITH tq AS (SELECT CASE WHEN $1 = '' THEN NULL ELSE to_tsquery('english', $1) END AS tq),
         f AS (SELECT d.item_id AS id, (1 + ts_rank(d.tsv, tq.tq))::real AS s
                 FROM (SELECT item_id, tsv FROM search_doc, tq
                        WHERE tsv @@ tq.tq AND site_id = COALESCE($6::uuid, site_only())
                        LIMIT $5) d, tq),
         p AS (SELECT unnest($2::uuid[]) AS id, 100::real AS s),
         c AS (SELECT id, sum(s)::real AS s FROM (SELECT * FROM f UNION ALL SELECT * FROM p) x GROUP BY id)
         SELECT i.id, i.title, coalesce(ct.label, i.type) AS label, i.status, i.path,
                i.id = ANY($2) AS pinned, c.s, count(*) OVER () AS total, NULL::text AS summary,
                i.published_revision_id IS NOT NULL AS live, i.publish_at
           FROM c JOIN content_item i ON i.id = c.id
           LEFT JOIN content_type ct ON ct.machine_name = i.type AND ct.site_id = i.site_id
          WHERE i.site_id = COALESCE($6::uuid, site_only()) AND i.trashed_at IS NULL
          ORDER BY c.s DESC, length(i.title), i.title, i.id
          LIMIT $3 OFFSET $4";

/// Visitors: the published revision's words (`search_published`), and its title and summary
/// read from that revision. Nothing here reads `search_doc`, `content_item.title` or
/// `content_item.status`, which follow the latest revision.
///
/// An indexed document counts only while it is of the item's current published revision. After
/// a publish and until the index job has run (it is queued with the publish,
/// `content::render::item_changed`), the page matches no words at all, rather than the words
/// of the revision it replaced. A pin still shows it, with its published title. Equal scores
/// are ordered by the indexed published title (shortest first, as for editors); a pinned page
/// with no current document comes after those. An unpublished or trashed page is gone at once
/// (the join on `content_item`), whatever the index still holds.
///
/// Same parameters as [`LATEST`], and the same work: one GIN probe, the candidates ranked, and
/// one revision read per result shown (as the summary always needed).
const PUBLISHED: &str =
    "WITH tq AS (SELECT CASE WHEN $1 = '' THEN NULL ELSE to_tsquery('english', $1) END AS tq),
         f AS (SELECT d.item_id AS id, (1 + ts_rank(d.tsv, tq.tq))::real AS s, d.title,
                      d.revision_id AS rev
                 FROM (SELECT item_id, tsv, title, revision_id FROM search_published, tq
                        WHERE tsv @@ tq.tq AND site_id = COALESCE($6::uuid, site_only())
                        LIMIT $5) d, tq),
         p AS (SELECT DISTINCT u.id, d.title, d.revision_id AS rev
                 FROM unnest($2::uuid[]) AS u(id) LEFT JOIN search_published d ON d.item_id = u.id),
         c AS (SELECT coalesce(f.id, p.id) AS id, f.s AS matched, p.id IS NOT NULL AS pinned,
                      coalesce(f.title, p.title) AS title, coalesce(f.rev, p.rev) AS rev
                 FROM f FULL JOIN p ON p.id = f.id),
         found AS (
         SELECT i.id, coalesce(ct.label, i.type) AS label, i.path, c.pinned,
                (CASE WHEN c.pinned THEN 100 ELSE 0 END
                 + CASE WHEN c.rev = i.published_revision_id THEN coalesce(c.matched, 0) ELSE 0 END
                )::real AS s,
                CASE WHEN c.rev = i.published_revision_id THEN c.title END AS indexed,
                i.published_revision_id AS live
           FROM c JOIN content_item i ON i.id = c.id
           LEFT JOIN content_type ct ON ct.machine_name = i.type AND ct.site_id = i.site_id
          WHERE i.site_id = COALESCE($6::uuid, site_only())
            AND i.trashed_at IS NULL AND i.published_revision_id IS NOT NULL
            AND (c.pinned OR c.rev = i.published_revision_id)),
         page AS (
         SELECT found.*, count(*) OVER () AS total FROM found
          ORDER BY s DESC, length(indexed), indexed, id
          LIMIT $3 OFFSET $4)
         SELECT p.id, r.title, p.label, 'published' AS status, p.path, p.pinned, p.s, p.total,
                r.field_values ->> 'summary' AS summary, true AS live,
                NULL::timestamptz AS publish_at
           FROM page p JOIN content_revision r ON r.id = p.live
          ORDER BY p.s DESC, length(p.indexed), p.indexed, p.id";

async fn ranked(db: &PgPool, q: &str, cq: &ContentQuery<'_>) -> sqlx::Result<Vec<Row>> {
    let (tsq, pins) = widen(db, q).await?;
    crate::timing::db(
        sqlx::query_as(if cq.published_only { PUBLISHED } else { LATEST })
            .bind(&tsq)
            .bind(&pins)
            .bind(cq.limit)
            .bind(cq.offset)
            .bind(CANDIDATES)
            .bind(crate::sites::current())
            .fetch_all(db),
    )
    .await
}

/// For typos: each word typed that no title uses, swapped for the most similar word that one
/// does (`search_word`, trigram-indexed). `None` when nothing changes. For visitors
/// (`published_only`) only words in published titles count, on both sides: a word that is only
/// in a draft's title is neither taken as known nor offered.
async fn corrected(db: &PgPool, q: &str, published_only: bool) -> sqlx::Result<Option<String>> {
    let words = tokens(q);
    if words.is_empty() {
        return Ok(None);
    }
    let best: Vec<(String, Option<String>)> = crate::timing::db(
        sqlx::query_as(
            "WITH here AS (SELECT COALESCE($2::uuid, site_only()) AS site)
             SELECT w, (SELECT s.word FROM search_word s, here
                         WHERE s.site_id = here.site AND s.word % w AND s.word <> w
                           AND (s.published OR NOT $3)
                         ORDER BY similarity(s.word, w) DESC, s.word LIMIT 1)
               FROM unnest($1::text[]) AS u(w), here
              WHERE NOT EXISTS (SELECT 1 FROM search_word s
                                 WHERE s.site_id = here.site AND s.word = u.w
                                   AND (s.published OR NOT $3))",
        )
        .bind(&words)
        .bind(crate::sites::current())
        .bind(published_only)
        .fetch_all(db),
    )
    .await?;
    if best.iter().all(|(_, b)| b.is_none()) {
        return Ok(None);
    }
    let fixed: Vec<String> = words
        .iter()
        .map(|w| {
            best.iter()
                .find(|(x, _)| x == w)
                .and_then(|(_, b)| b.clone())
                .unwrap_or_else(|| w.clone())
        })
        .collect();
    Ok(Some(fixed.join(" ")))
}

/// [`content`] again with the typos corrected, for what the first try did not find.
async fn fuzzy(
    db: &PgPool,
    q: &str,
    cq: &ContentQuery<'_>,
    have: &[Row],
) -> sqlx::Result<Vec<Row>> {
    let Some(fixed) = corrected(db, q, cq.published_only).await? else {
        return Ok(Vec::new());
    };
    let rows = ranked(db, &fixed, cq).await?;
    Ok(rows
        .into_iter()
        .filter(|r| !have.iter().any(|h| h.0 == r.0))
        .take(cq.limit as usize - have.len().min(cq.limit as usize))
        .collect())
}

/// Settings pages and other places, with words people might type for them.
const PLACES: &[(&str, &str, &str, &str)] = &[
    // (title, meta, href, extra words)
    (
        "Site basics",
        "Settings",
        "/admin/settings",
        "name address time zone home page language visibility icon",
    ),
    (
        "Stylesheet",
        "Settings",
        "/admin/settings/stylesheet",
        "css fonts theme look design colours colors style",
    ),
    (
        "Text formats",
        "Settings",
        "/admin/settings/text-formats",
        "formatting headings bold italic links lists quotes html",
    ),
    (
        "Image sizes",
        "Settings",
        "/admin/settings/image-sizes",
        "crops thumbnails derivatives pictures",
    ),
    (
        "Search",
        "Settings",
        "/admin/settings/search",
        "synonyms pinned results index rebuild",
    ),
    (
        "Speed and cache",
        "Settings",
        "/admin/settings/speed-and-cache",
        "cdn purge clear cache performance",
    ),
    (
        "Email",
        "Settings",
        "/admin/settings/email",
        "sender smtp mail test templates",
    ),
    (
        "Invitation email",
        "Settings, Email",
        "/admin/settings/email#templates",
        "invite template",
    ),
    (
        "Reset access email",
        "Settings, Email",
        "/admin/settings/email#templates",
        "password passkey template",
    ),
    (
        "Review request email",
        "Settings, Email",
        "/admin/settings/email#templates",
        "review template",
    ),
    (
        "Form submission email",
        "Settings, Email",
        "/admin/settings/email#templates",
        "form template",
    ),
    (
        "Single sign-on",
        "Settings",
        "/admin/settings/single-sign-on",
        "sso oidc saml entra okta google",
    ),
    (
        "MCP and API",
        "Settings",
        "/admin/settings/mcp-and-api",
        "agents tokens tools rate limit model context protocol",
    ),
    (
        "Privacy and retention",
        "Settings",
        "/admin/settings/privacy-and-retention",
        "logs gdpr delete export cookies analytics revisions trash",
    ),
    (
        "Site status",
        "Reports",
        "/admin/reports",
        "health version checks speed ttfb slow",
    ),
    (
        "Activity log",
        "Reports",
        "/admin/reports/activity-log",
        "errors events system log",
    ),
    (
        "Broken links",
        "Reports",
        "/admin/reports/broken-links",
        "links 404 link checker",
    ),
    (
        "Accessibility checks",
        "Reports",
        "/admin/reports/accessibility",
        "a11y wcag alt text",
    ),
    (
        "Inaccessible PDFs",
        "Reports",
        "/admin/reports/inaccessible-pdfs",
        "pdf documents tags",
    ),
    (
        "Pages with accessibility issues",
        "Reports",
        "/admin/reports/pages-with-accessibility-issues",
        "a11y wcag pages",
    ),
    (
        "Not found",
        "Reports",
        "/admin/reports/not-found",
        "404 redirects missing pages",
    ),
    (
        "Notifications",
        "Home",
        "/admin/notifications",
        "inbox mentions reviews",
    ),
    (
        "Addresses and redirects",
        "Structure",
        "/admin/structure/addresses",
        "redirects urls paths",
    ),
    (
        "Content types",
        "Structure",
        "/admin/structure",
        "types fields",
    ),
    (
        "Media library",
        "Media",
        "/admin/media",
        "images files pictures documents",
    ),
    (
        "My account",
        "Account",
        "/admin/account",
        "password passkey profile sign out",
    ),
];

fn matches(hay: &str, q: &str) -> bool {
    let hay = hay.to_lowercase();
    q.to_lowercase().split_whitespace().all(|w| {
        hay.split(|c: char| !c.is_alphanumeric())
            .any(|h| h.starts_with(w))
    })
}

#[cfg(feature = "manage")]
/// Settings pages and other places matching `q`.
pub fn places(q: &str, me: &CurrentPrincipal) -> Vec<Hit> {
    PLACES
        .iter()
        .filter(|(title, meta, _, words)| {
            (!meta.starts_with("Settings") || me.can(permissions::SETTINGS_CHANGE))
                && (!meta.starts_with("Reports") || me.can(permissions::REPORTS_VIEW))
                && matches(&format!("{title} {words}"), q)
        })
        .take(4)
        .map(|(title, meta, href, _)| Hit {
            kind: Kind::Setting,
            title: (*title).into(),
            meta: (*meta).into(),
            href: (*href).into(),
            icon: if meta.contains("Email") {
                "mail"
            } else if meta.starts_with("Reports") {
                "chart-column"
            } else {
                "settings"
            },
            post: false,
            fields: Vec::new(),
        })
        .collect()
}

#[cfg(feature = "manage")]
/// Content, people, settings and actions for the ⌘K box. Each group's few best.
pub async fn everything(db: &PgPool, q: &str, me: &CurrentPrincipal) -> sqlx::Result<Results> {
    let q = clean(q);
    if q.is_empty() {
        return Ok(Results::default());
    }
    let see_content = me.can(permissions::CONTENT_VIEW);
    let see_people = me.can(permissions::PEOPLE_VIEW);
    let cq = ContentQuery {
        q: &q,
        published_only: false,
        limit: 5,
        offset: 0,
    };
    let lk = like(&q);
    let (content, people, types) = tokio::try_join!(
        async {
            if see_content {
                content(db, &cq).await
            } else {
                Ok((Vec::new(), 0))
            }
        },
        async {
            if !see_people {
                return Ok(Vec::new());
            }
            crate::timing::db(
                sqlx::query_as::<_, (Uuid, String, String, bool)>(
                    "(SELECT id, CASE WHEN name = '' THEN email ELSE name END, email, false
                        FROM person
                       WHERE status <> 'suspended' AND email NOT LIKE '%.invalid'
                         AND ((name || ' ' || email) ILIKE $2 ESCAPE '\\' OR (name || ' ' || email) % $1)
                       ORDER BY word_similarity($1, name || ' ' || email) DESC, name LIMIT 3)
                     UNION ALL
                     (SELECT id, name, '', true FROM agent
                       WHERE status = 'active'
                         AND site_id IS NOT DISTINCT FROM COALESCE($3::uuid, site_only())
                         AND (name ILIKE $2 ESCAPE '\\' OR name % $1)
                       ORDER BY word_similarity($1, name) DESC, name LIMIT 2)",
                )
                .bind(&q)
                .bind(&lk)
                .bind(crate::sites::current())
                .fetch_all(db),
            )
            .await
        },
        async {
            crate::timing::db(
                sqlx::query_as::<_, (String, String)>(
                    "SELECT machine_name, label FROM content_type WHERE site_id IS NOT DISTINCT FROM COALESCE($1::uuid, site_only()) ORDER BY label",
                )
                .bind(crate::sites::current())
                .fetch_all(db),
            )
            .await
        },
    )?;
    let mut r = Results {
        content: content
            .0
            .into_iter()
            .map(|h| Hit {
                kind: Kind::Content,
                meta: format!("{}, {}", h.type_label, h.status_words),
                href: format!("/admin/content/{}", h.id),
                title: if h.title.trim().is_empty() {
                    "Untitled".into()
                } else {
                    h.title
                },
                icon: "file-text",
                post: false,
                fields: Vec::new(),
            })
            .collect(),
        people: people
            .into_iter()
            .map(|(id, name, email, agent)| Hit {
                kind: if agent { Kind::Agent } else { Kind::Person },
                title: name,
                meta: if agent { "Agent".into() } else { email },
                href: if agent {
                    format!("/admin/people/agents/{id}")
                } else {
                    format!("/admin/people/{id}")
                },
                icon: if agent { "bot" } else { "user" },
                post: false,
                fields: Vec::new(),
            })
            .collect(),
        settings: places(&q, me),
        actions: Vec::new(),
    };
    if me.can(permissions::CONTENT_EDIT) && !types.is_empty() {
        // "New service called permit": the type the words name, else the first type.
        let lower = q.to_lowercase();
        let named = types
            .iter()
            .find(|(m, l)| lower.contains(&l.to_lowercase()) || lower.contains(m.as_str()));
        let (machine, label) = named.unwrap_or(&types[0]);
        r.actions.push(Hit {
            kind: Kind::Action,
            title: format!("New {label} titled “{q}”"),
            meta: String::new(),
            href: format!("/admin/content/new/{machine}"),
            icon: "plus",
            post: true,
            fields: vec![("title".into(), q.clone())],
        });
    }
    if see_content {
        r.actions.push(Hit {
            kind: Kind::Action,
            title: format!("Search all content for {q}"),
            meta: String::new(),
            href: format!("/admin/search?in=content&q={}", crate::admin::gate::enc(&q)),
            icon: "search",
            post: false,
            fields: Vec::new(),
        });
    }
    Ok(r)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tsquery_words_are_prefixes_and_synonyms_phrases() {
        assert_eq!(tsquery_text("Perm", &[]), "(perm:*)");
        assert_eq!(
            tsquery_text("dump hours!", &["transfer station".into()]),
            "(dump:* & hours:*) | (transfer <-> station)"
        );
        assert_eq!(tsquery_text("'&|!", &[]), "");
    }

    #[test]
    fn like_escapes_wildcards() {
        assert_eq!(like("50%_off"), "%50\\%\\_off%");
    }

    #[test]
    fn place_words_match_by_prefix() {
        assert!(matches("Email sender smtp", "smt"));
        assert!(!matches("Speed and cache cdn purge", "clear cache"));
        assert!(matches("Speed and cache cdn purge clear", "clear cache"));
        assert!(!matches("Email", "mail"));
    }
}
