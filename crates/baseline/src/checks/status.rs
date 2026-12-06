//! The site checks (H01 "Site checks", R01 Site status): one query for every count, then each
//! check as a status, its words and where to fix it.
use crate::admin::content::fmt;
use crate::admin::settings::store::{self, EmailSettings, SearchSettings};
use chrono::{DateTime, Utc};
use sqlx::PgPool;

/// One check's line.
#[derive(Clone, Debug)]
pub struct Check {
    pub group: &'static str,
    pub name: &'static str,
    /// Status mark kind (`passed`, `warning`, `failed`, `off`).
    pub kind: &'static str,
    /// The words beside the mark: "Passing", "Needs attention", "Not set up".
    pub word: &'static str,
    pub detail: String,
    /// For Home: the number to show large ("2"), when the check counts things.
    pub count: Option<i64>,
    pub link_label: &'static str,
    pub href: String,
}

impl Check {
    pub fn needs_attention(&self) -> bool {
        matches!(self.kind, "warning" | "failed")
    }
}

#[derive(sqlx::FromRow)]
struct Counts {
    broken_links: i64,
    missing_alt: i64,
    pages_with_problems: i64,
    pdfs_failing: i64,
    scheduled: i64,
    next_publish: Option<DateTime<Utc>>,
    jobs_failed: i64,
    jobs_late: i64,
    indexed: i64,
    items: i64,
    weak_sign_in: i64,
    origin: Option<String>,
    links_ran: Option<DateTime<Utc>>,
    axe_scanned: i64,
}

type Cached = (std::time::Instant, Vec<Check>);

/// Per site (`crate::sites::current()`; `None` outside any scope).
static CACHE: std::sync::Mutex<Option<std::collections::HashMap<Option<uuid::Uuid>, Cached>>> =
    std::sync::Mutex::new(None);

/// [`fresh`], kept for 20 seconds per site: Home and Site status read it on every load, and
/// what it counts changes on the scale of minutes.
pub async fn checks(db: &PgPool) -> sqlx::Result<Vec<Check>> {
    let site = crate::sites::current();
    if let Ok(c) = CACHE.lock()
        && let Some((at, v)) = c.as_ref().and_then(|m| m.get(&site))
        && at.elapsed() < std::time::Duration::from_secs(20)
    {
        return Ok(v.clone());
    }
    let v = fresh(db).await?;
    if let Ok(mut c) = CACHE.lock() {
        c.get_or_insert_with(Default::default)
            .insert(site, (std::time::Instant::now(), v.clone()));
    }
    Ok(v)
}

/// Forget the cached checks (after something people can see in them changes), on every site.
pub fn forget() {
    if let Ok(mut c) = CACHE.lock() {
        *c = None;
    }
}

/// Every check, in R01's order, counted now.
pub async fn fresh(db: &PgPool) -> sqlx::Result<Vec<Check>> {
    let (c, search, email): (Counts, SearchSettings, EmailSettings) = tokio::try_join!(
        crate::timing::db(
            sqlx::query_as::<_, Counts>(
                // This site's (`$1`); jobs the install runs for every site count on each.
                "WITH here AS (SELECT COALESCE($1::uuid, site_only()) AS id)
                SELECT
                (SELECT count(*) FROM link_problem l JOIN content_item i ON i.id = l.item_id
                  WHERE l.fixed_at IS NULL AND l.ignored_at IS NULL
                    AND i.site_id = (SELECT id FROM here)) AS broken_links,
                (SELECT count(*) FROM media WHERE site_id = (SELECT id FROM here) AND kind = 'image'
                    AND alt_text = '' AND NOT decorative AND usage_count > 0) AS missing_alt,
                (SELECT count(*) FROM a11y_page_check WHERE site_id = (SELECT id FROM here)
                    AND problems > 0) AS pages_with_problems,
                (SELECT count(*) FROM pdf_check c JOIN media m ON m.id = c.media_id
                  WHERE m.site_id = (SELECT id FROM here) AND c.result <> 'ok') AS pdfs_failing,
                (SELECT count(*) FROM content_item WHERE status = 'scheduled'
                    AND site_id = (SELECT id FROM here)) AS scheduled,
                (SELECT min(publish_at) FROM content_item WHERE status = 'scheduled'
                    AND site_id = (SELECT id FROM here)) AS next_publish,
                (SELECT count(*) FROM job WHERE failed_at IS NOT NULL
                    AND (site_id = (SELECT id FROM here) OR site_id IS NULL)) AS jobs_failed,
                (SELECT count(*) FROM job WHERE failed_at IS NULL AND locked_at IS NULL
                    AND run_at < now() - interval '10 minutes'
                    AND (site_id = (SELECT id FROM here) OR site_id IS NULL)) AS jobs_late,
                (SELECT count(*) FROM search_doc WHERE site_id = (SELECT id FROM here)) AS indexed,
                (SELECT coalesce(sum(n), 0)::bigint FROM content_status_count
                  WHERE site_id = (SELECT id FROM here) AND bucket = 'all') AS items,
                (SELECT count(*) FROM person p WHERE p.status = 'active' AND p.sso_provider_id IS NULL
                    AND p.email NOT LIKE '%.invalid'
                    AND NOT EXISTS (SELECT 1 FROM passkey k WHERE k.person_id = p.id)
                    AND NOT EXISTS (SELECT 1 FROM totp t WHERE t.person_id = p.id)) AS weak_sign_in,
                (SELECT origin FROM site WHERE id = (SELECT id FROM here)) AS origin,
                (SELECT NULLIF(last_run_at, '-infinity') FROM ops_schedule WHERE task = 'links.check') AS links_ran,
                (SELECT count(*) FROM axe_scan a JOIN content_item i ON i.id = a.item_id
                  WHERE i.site_id = (SELECT id FROM here)) AS axe_scanned",
            )
            .bind(crate::sites::current()).fetch_one(db),
        ),
        async { Ok(store::get::<SearchSettings>(db).await) },
        async { Ok(store::get::<EmailSettings>(db).await) },
    )?;
    let now = Utc::now();
    let mut out = Vec::new();
    let pass = |group, name, detail: String| Check {
        group,
        name,
        kind: "passed",
        word: "Passing",
        detail,
        count: None,
        link_label: "",
        href: String::new(),
    };
    out.push(Check {
        group: "Software",
        name: "Baseline",
        kind: "off",
        word: "Not checked",
        detail: format!(
            "Version {} is installed. Updates are not checked yet.",
            env!("CARGO_PKG_VERSION")
        ),
        count: None,
        link_label: "",
        href: String::new(),
    });
    let https = c.origin.as_deref().unwrap_or("").starts_with("https://");
    out.push(if https {
        pass("Security", "HTTPS", "The site address uses HTTPS.".into())
    } else {
        Check {
            group: "Security",
            name: "HTTPS",
            kind: "warning",
            word: "Needs attention",
            detail: format!(
                "The site address is {}. Visitors' connections are not private.",
                c.origin.as_deref().unwrap_or("not set")
            ),
            count: None,
            link_label: "Change the address",
            href: "/admin/settings".into(),
        }
    });
    out.push(if c.weak_sign_in == 0 {
        pass(
            "Security",
            "Sign-in rules",
            "Passkey, second step or single sign-on for every editor.".into(),
        )
    } else {
        Check {
            group: "Security",
            name: "Sign-in rules",
            kind: "warning",
            word: "Needs attention",
            detail: format!(
                "{} can sign in with a password alone.",
                fmt::count(c.weak_sign_in, "person", "people")
            ),
            count: Some(c.weak_sign_in),
            link_label: "See people",
            href: "/admin/people".into(),
        }
    });
    out.push(Check {
        group: "Security",
        name: "Last backup",
        kind: "off",
        word: "Not checked",
        detail: "Baseline does not make backups; your host does. Nothing here checks them yet."
            .into(),
        count: None,
        link_label: "",
        href: String::new(),
    });
    let attention = |name, n: i64, detail: String, label, href: &str| Check {
        group: "Content health",
        name,
        kind: if n > 0 { "warning" } else { "passed" },
        word: if n > 0 { "Needs attention" } else { "Passing" },
        detail,
        count: Some(n),
        link_label: if n > 0 { label } else { "" },
        href: href.into(),
    };
    out.push(attention(
        "Broken links",
        c.broken_links,
        if c.broken_links > 0 {
            format!(
                "{} on the site {} not work.",
                fmt::count(c.broken_links, "link", "links"),
                if c.broken_links == 1 { "does" } else { "do" }
            )
        } else if c.links_ran.is_some() {
            "Every link worked at the last check.".into()
        } else {
            "No broken links found yet. Links are checked nightly at 2:00 am.".into()
        },
        "See broken links",
        "/admin/reports/broken-links",
    ));
    out.push(attention(
        "Missing alt text",
        c.missing_alt,
        if c.missing_alt > 0 {
            format!(
                "{} on pages {} no description for screen readers.",
                fmt::count(c.missing_alt, "image", "images"),
                if c.missing_alt == 1 { "has" } else { "have" }
            )
        } else {
            "Every image in use has a description.".into()
        },
        "See accessibility checks",
        "/admin/reports/accessibility",
    ));
    out.push(attention(
        "Accessibility",
        c.pages_with_problems,
        if c.pages_with_problems > 0 {
            format!(
                "{} {} accessibility issues.",
                fmt::count(c.pages_with_problems, "page", "pages"),
                if c.pages_with_problems == 1 {
                    "has"
                } else {
                    "have"
                }
            )
        } else {
            "Every checked page passes.".into()
        },
        "See pages",
        "/admin/reports/pages-with-accessibility-issues",
    ));
    out.push(attention(
        "Inaccessible PDFs",
        c.pdfs_failing,
        if c.pdfs_failing > 0 {
            format!(
                "{} cannot be used by everyone.",
                fmt::count(c.pdfs_failing, "PDF", "PDFs")
            )
        } else {
            "Every checked PDF passes.".into()
        },
        "See PDFs",
        "/admin/reports/inaccessible-pdfs",
    ));
    out.push(pass(
        "Jobs",
        "Scheduled publishing",
        match (c.scheduled, c.next_publish) {
            (0, _) | (_, None) => "Nothing is waiting to be published.".into(),
            (n, Some(at)) => format!(
                "{} {} for {}.",
                fmt::count(n, "item", "items"),
                if n == 1 { "waits" } else { "wait" },
                fmt::when(at, now)
            ),
        },
    ));
    let behind = c.items - c.indexed;
    out.push(Check {
        group: "Jobs",
        name: "Search index",
        kind: if behind > 50 { "warning" } else { "passed" },
        word: if behind > 50 {
            "Catching up"
        } else {
            "Passing"
        },
        detail: match search.last_rebuild_at {
            Some(at) if behind <= 50 => format!(
                "Rebuilt {}. {} indexed.",
                fmt::when(at, now).to_lowercase(),
                fmt::count(c.indexed, "page", "pages")
            ),
            _ => format!(
                "{} of {} indexed.",
                fmt::num(c.indexed),
                fmt::count(c.items, "page", "pages")
            ),
        },
        count: None,
        link_label: if behind > 50 { "Search settings" } else { "" },
        href: "/admin/settings/search".into(),
    });
    out.push(match (email.last_test_at, email.last_test_ok) {
        (Some(at), true) => pass(
            "Jobs",
            "Email",
            format!(
                "A test email was sent {}.",
                fmt::ago(at, now).to_lowercase()
            ),
        ),
        (Some(_), false) => Check {
            group: "Jobs",
            name: "Email",
            kind: "failed",
            word: "Failed",
            detail: format!("The last test email failed: {}", email.last_test_message),
            count: None,
            link_label: "Email settings",
            href: "/admin/settings/email".into(),
        },
        (None, _) => Check {
            group: "Jobs",
            name: "Email",
            kind: "off",
            word: "Not tested",
            detail: "No test email has been sent yet.".into(),
            count: None,
            link_label: "Send a test",
            href: "/admin/settings/email".into(),
        },
    });
    out.push(if c.jobs_failed + c.jobs_late == 0 {
        pass(
            "Jobs",
            "Background jobs",
            "Nothing failed and nothing is waiting long.".into(),
        )
    } else {
        Check {
            group: "Jobs",
            name: "Background jobs",
            kind: if c.jobs_failed > 0 {
                "failed"
            } else {
                "warning"
            },
            word: if c.jobs_failed > 0 {
                "Failed"
            } else {
                "Needs attention"
            },
            detail: format!(
                "{} failed; {} waiting more than 10 minutes.",
                fmt::count(c.jobs_failed, "job", "jobs"),
                c.jobs_late
            ),
            count: Some(c.jobs_failed + c.jobs_late),
            link_label: "See the activity log",
            href: "/admin/reports/activity-log?level=failed".into(),
        }
    });
    let axe = crate::checks::axe::setup().and_then(|s| s.missing());
    out.push(match axe {
        None => pass(
            "Jobs",
            "Accessibility scan",
            format!(
                "The accessibility checker, in a browser. {} scanned.",
                fmt::count(c.axe_scanned, "page", "pages")
            ),
        ),
        Some(_) => Check {
            group: "Jobs",
            name: "Accessibility scan",
            kind: "off",
            word: "Not set up",
            detail: "Accessibility checks in a browser are off on this server. Checks on every save still run; your host can turn these on.".into(),
            count: None,
            link_label: "",
            href: String::new(),
        },
    });
    Ok(out)
}
