//! Background axe-core scans of published pages in headless Chrome.
//!
//! The Rust checker (`baseline-a11y`) checks every page on every save, from its HTML. axe-core
//! adds what needs a browser: computed colour contrast, the accessibility tree, focusable
//! things. This job runs it on published pages and feeds the results into the same tables as
//! the Rust checker, so R04 (grouped by problem) and R09 (pages ranked by issues and visits)
//! show both.
//!
//! How a page is scanned: its stored HTML (`rendered_page`, else rendered now) is written to a
//! temporary file with a `<base href>` pointing at this server (so styles and images load), the
//! axe-core script, and a few lines that run axe and write the violations into the page. Chrome
//! runs it headless (`--dump-dom` with a virtual time budget) and the job reads the result
//! out of the dumped page. One Chrome process per page, at most
//! `BASELINE_AXE_MAX_PAGES` (default 300) pages a night, changed pages first, 15 pages per
//! job so other background work is not held up.
//!
//! Configuration (environment):
//!
//! | Variable | Default |
//! |---|---|
//! | `BASELINE_CHROME_PATH` | Chrome in `/Applications` on a Mac, else `chromium`, `chromium-browser` or `google-chrome` in `/usr/bin` |
//! | `BASELINE_AXE_PATH` | `axe.min.js` from `tools/node_modules/axe-core` or `$AXE_CORE_MODULE` |
//! | `BASELINE_AXE_SCAN` | `on`; `off` turns the scan off |
//! | `BASELINE_AXE_MAX_PAGES` | `300` |
//!
//! When Chrome or axe-core is not found the job does nothing and says so once on the activity
//! log; Site status shows "Not set up" with the reason. See docs/reports.md.
use crate::checks::activity::{self, Level};
use crate::jobs::Handlers;
use serde_json::{Value, json};
use sqlx::PgPool;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use uuid::Uuid;

pub const JOB_ALL: &str = "axe.scan_all";

/// Pages per job; the job queues the next batch itself.
const BATCH: i64 = 15;

/// Where Chrome and axe-core are, or why the scan is off.
#[derive(Clone, Debug)]
pub struct Setup {
    pub chrome: Option<PathBuf>,
    pub axe: Option<PathBuf>,
    pub off: bool,
    pub max_pages: i64,
    /// `http://127.0.0.1:8090/`, for `<base href>`.
    pub base: String,
}

impl Setup {
    pub fn from_env(bind: &str) -> Setup {
        let env = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let chrome = env("BASELINE_CHROME_PATH").map(PathBuf::from).or_else(|| {
            [
                "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
                "/usr/bin/chromium",
                "/usr/bin/chromium-browser",
                "/usr/bin/google-chrome",
            ]
            .iter()
            .map(PathBuf::from)
            .find(|p| p.is_file())
        });
        let axe = env("BASELINE_AXE_PATH").map(PathBuf::from).or_else(|| {
            let mut c = vec![PathBuf::from("tools/node_modules/axe-core/axe.min.js")];
            if let Some(m) = env("AXE_CORE_MODULE") {
                c.insert(0, Path::new(&m).join("axe.min.js"));
            }
            c.into_iter().find(|p| p.is_file())
        });
        let port = bind.rsplit(':').next().unwrap_or("8090");
        Setup {
            chrome: chrome.filter(|p| p.is_file()),
            axe: axe.filter(|p| p.is_file()),
            off: env("BASELINE_AXE_SCAN").is_some_and(|v| v == "off"),
            max_pages: env("BASELINE_AXE_MAX_PAGES")
                .and_then(|v| v.parse().ok())
                .unwrap_or(300),
            base: format!("http://127.0.0.1:{port}/"),
        }
    }

    /// `None` when scans can run, else why not, in words.
    pub fn missing(&self) -> Option<&'static str> {
        if self.off {
            Some("Turned off (BASELINE_AXE_SCAN=off).")
        } else if self.chrome.is_none() {
            Some("Chrome was not found. Set BASELINE_CHROME_PATH.")
        } else if self.axe.is_none() {
            Some("axe-core was not found. Set BASELINE_AXE_PATH.")
        } else {
            None
        }
    }
}

static SETUP: std::sync::OnceLock<Setup> = std::sync::OnceLock::new();

/// The setup this server found at start-up (for Site status).
pub fn setup() -> Option<&'static Setup> {
    SETUP.get()
}

pub fn handlers(h: Handlers, config: &crate::Config) -> Handlers {
    let setup = Arc::new(SETUP.get_or_init(|| Setup::from_env(&config.bind)).clone());
    h.on(JOB_ALL, move |db, payload| {
        let setup = setup.clone();
        Box::pin(async move {
            let left = payload["left"].as_i64().unwrap_or(setup.max_pages);
            let (scanned, _) = scan_all(&db, &setup, left.min(BATCH)).await?;
            // A batch at a time, so other jobs don't wait behind a night of scanning.
            if scanned as i64 >= BATCH.min(left) && left > BATCH {
                crate::jobs::enqueue(
                    &db,
                    crate::jobs::Job::new(JOB_ALL, json!({"left": left - BATCH})).dedupe(JOB_ALL),
                )
                .await?;
            }
            Ok(())
        })
    })
}

/// The script added to the page: runs axe for WCAG 2.2 A and AA and writes the violations
/// into a `<pre>` that `--dump-dom` carries out.
const RUNNER: &str = r#"<script>
(function(){function out(v){var p=document.createElement("pre");p.id="baseline-axe";p.textContent=JSON.stringify(v);document.body.appendChild(p)}
try{var off={};(window.baselineAxeOff||[]).forEach(function(id){off[id]={enabled:false}});axe.run(document,{runOnly:{type:"tag",values:["wcag2a","wcag2aa","wcag21a","wcag21aa","wcag22aa"]},rules:off,resultTypes:["violations"]}).then(function(r){out({violations:r.violations.map(function(v){return{id:v.id,impact:v.impact,help:v.help,tags:v.tags,nodes:v.nodes.length}})})},function(e){out({error:String(e)})})}catch(e){out({error:String(e)})}})();
</script>"#;

/// The page as Chrome should load it: `<base>`, then axe and the runner before `</body>`, with
/// the rules [`crate::theme::scan_exemptions`] leaves out for this page.
pub fn harness(html: &str, base: &str, axe_js: &str) -> String {
    let mut s = String::with_capacity(html.len() + axe_js.len() + 1024);
    let base_tag = format!("<base href=\"{base}\">");
    match html.find("<head>") {
        Some(i) => {
            s.push_str(&html[..i + 6]);
            s.push_str(&base_tag);
            s.push_str(&html[i + 6..]);
        }
        None => {
            s.push_str(&base_tag);
            s.push_str(html);
        }
    }
    let off: Vec<String> = crate::theme::scan_exemptions(html)
        .iter()
        .map(|r| format!("\"{r}\""))
        .collect();
    let tail = format!(
        "<script>{axe_js}</script><script>window.baselineAxeOff=[{}];</script>{RUNNER}",
        off.join(",")
    );
    match s.rfind("</body>") {
        Some(i) => s.insert_str(i, &tail),
        None => s.push_str(&tail),
    }
    s
}

/// The violations Chrome wrote into the dumped page.
pub fn read_result(dom: &str) -> Result<Vec<Value>, String> {
    let start = dom
        .find("<pre id=\"baseline-axe\">")
        .ok_or("axe did not finish in time")?
        + "<pre id=\"baseline-axe\">".len();
    let end = dom[start..].find("</pre>").ok_or("no end to the result")? + start;
    let text = dom[start..end]
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&nbsp;", "\u{a0}")
        .replace("&amp;", "&");
    let v: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    if let Some(e) = v["error"].as_str() {
        return Err(e.to_string());
    }
    Ok(v["violations"].as_array().cloned().unwrap_or_default())
}

/// The WCAG criterion from axe's tags (`wcag111` → `1.1.1`), or "".
pub fn wcag(tags: &[Value]) -> String {
    tags.iter()
        .filter_map(Value::as_str)
        .filter_map(|t| t.strip_prefix("wcag"))
        .find(|d| d.len() >= 3 && d.chars().all(|c| c.is_ascii_digit()))
        .map(|d| {
            let (a, rest) = d.split_at(1);
            let (b, c) = rest.split_at(1);
            format!("{a}.{b}.{c}")
        })
        .unwrap_or_default()
}

/// Runs Chrome on one page. Returns the violations.
pub async fn scan_html(setup: &Setup, html: &str) -> Result<Vec<Value>, String> {
    let (Some(chrome), Some(axe_path)) = (&setup.chrome, &setup.axe) else {
        return Err(setup.missing().unwrap_or("not set up").into());
    };
    let axe_js = tokio::fs::read_to_string(axe_path)
        .await
        .map_err(|e| format!("axe-core: {e}"))?;
    let dir = std::env::temp_dir().join(format!("baseline-axe-{}", Uuid::now_v7()));
    tokio::fs::create_dir_all(&dir)
        .await
        .map_err(|e| e.to_string())?;
    let file = dir.join("page.html");
    tokio::fs::write(&file, harness(html, &setup.base, &axe_js))
        .await
        .map_err(|e| e.to_string())?;
    let run = tokio::process::Command::new(chrome)
        .args([
            "--headless=new",
            "--disable-gpu",
            "--no-first-run",
            "--no-default-browser-check",
            "--use-mock-keychain",
            "--password-store=basic",
            "--disable-extensions",
            "--allow-file-access-from-files",
            "--window-size=1280,900",
            "--virtual-time-budget=20000",
            "--dump-dom",
        ])
        .arg(format!("--user-data-dir={}", dir.join("profile").display()))
        .arg(format!("file://{}", file.display()))
        .kill_on_drop(true)
        .output();
    let out = tokio::time::timeout(Duration::from_secs(90), run).await;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    let out = out
        .map_err(|_| "Chrome took longer than 90 seconds".to_string())?
        .map_err(|e| format!("Chrome did not start: {e}"))?;
    read_result(&String::from_utf8_lossy(&out.stdout))
}

/// The checker's rule in plain words, for the ones editors meet most; others keep axe-core's
/// own wording. Migration 0631 rewords rows stored before this.
pub fn plain(rule: &str) -> Option<&'static str> {
    Some(match rule {
        "target-size" => "Buttons and links are too small or too close together",
        "color-contrast" => "Text does not stand out enough from its background",
        "image-alt" => "An image has no text alternative",
        "link-name" => "A link has no words that say where it goes",
        "button-name" => "A button has no words that say what it does",
        "label" => "A form field has no label",
        "heading-order" => "A heading skips a level",
        "empty-heading" => "A heading is empty",
        "document-title" => "The page has no title",
        "html-has-lang" => "The page does not say its language",
        "list" => "A list holds something other than list items",
        "listitem" => "A list item is outside a list",
        "duplicate-id-aria" => "Two elements share an id that labels or describes something",
        "frame-title" => "An embedded frame has no title",
        "video-caption" => "A video has no captions",
        "aria-allowed-attr" => "An element has an ARIA attribute it cannot use",
        "link-in-text-block" => "A link in text looks the same as the text around it",
        "meta-viewport" => "The page stops people zooming in",
        _ => return None,
    })
}

type Due = (Uuid, Uuid, String);

/// Scans published pages whose visible revision has not been scanned, changed pages first.
pub async fn scan_all(db: &PgPool, setup: &Setup, limit: i64) -> anyhow::Result<(usize, usize)> {
    if let Some(why) = setup.missing() {
        let said: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM activity_log WHERE source = 'Accessibility scan'
                             AND message LIKE 'Skipped:%' AND at > now() - interval '7 days'
                             AND site_id IS NOT DISTINCT FROM $1)",
        )
        .bind(crate::sites::current())
        .fetch_one(db)
        .await?;
        if !said {
            activity::log(
                db,
                Level::Info,
                "Accessibility scan",
                &format!("Skipped: {why}"),
            )
            .await;
        }
        return Ok((0, 0));
    }
    // This site's pages (scheduled once per site, in its scope).
    let site = crate::sites::id(db).await?;
    let due: Vec<Due> = sqlx::query_as(
        "SELECT i.id, i.published_revision_id, i.path FROM content_item i
           LEFT JOIN axe_scan s ON s.item_id = i.id
          WHERE i.site_id = $2 AND i.published_revision_id IS NOT NULL AND i.trashed_at IS NULL
            AND (s.item_id IS NULL OR s.revision_id <> i.published_revision_id)
          ORDER BY s.scanned_at NULLS FIRST, i.published_at DESC NULLS LAST LIMIT $1",
    )
    .bind(limit)
    .bind(site)
    .fetch_all(db)
    .await?;
    let (mut scanned, mut failing) = (0, 0);
    for (item, revision, _path) in due {
        let html = page_html(db, item).await?;
        let Some(html) = html else { continue };
        let (violations, error) = match scan_html(setup, &html).await {
            Ok(v) => (v, String::new()),
            Err(e) => (Vec::new(), e),
        };
        record(db, item, revision, &violations, &error).await?;
        scanned += 1;
        if !violations.is_empty() {
            failing += 1;
        }
    }
    if scanned > 0 {
        activity::log(
            db,
            if failing > 0 {
                Level::Warning
            } else {
                Level::Info
            },
            "Accessibility scan",
            &format!(
                "The accessibility checker scanned {}; {} have problems.",
                crate::admin::content::fmt::count(scanned as i64, "page", "pages"),
                failing
            ),
        )
        .await;
    }
    Ok((scanned, failing))
}

/// The published page's HTML, from the store or rendered now.
async fn page_html(db: &PgPool, item: Uuid) -> anyhow::Result<Option<String>> {
    let stored: Option<String> = sqlx::query_scalar(
        "SELECT r.html FROM rendered_page r JOIN content_item i ON i.site_id = r.site_id AND i.path = r.path
          WHERE i.id = $1",
    )
    .bind(item)
    .fetch_optional(db)
    .await?;
    if stored.is_some() {
        return Ok(stored);
    }
    let mut tx = db.begin().await?;
    let page = crate::content::render::render_item(&mut tx, item)
        .await
        .map_err(|p| anyhow::anyhow!("{p}"))?;
    tx.commit().await?;
    Ok(page.map(|p| p.html))
}

/// Every page of `site` looks different now (its stylesheet was set, replaced or removed, see
/// `crate::theme::stylesheet`): what a browser measured on them, the sizes of links and
/// buttons and the contrast of text, was measured on the old look. Forgets the site's scans, so
/// each published page is due again ([`scan_all`]) and is scanned with the rules its new look
/// calls for ([`crate::theme::scan_exemptions`]). What the last scan found stays listed until
/// the next one replaces it.
pub async fn look_changed(conn: &mut sqlx::PgConnection, site: Uuid) -> sqlx::Result<()> {
    sqlx::query(
        "DELETE FROM axe_scan WHERE item_id IN (SELECT id FROM content_item WHERE site_id = $1)",
    )
    .bind(site)
    .execute(conn)
    .await?;
    Ok(())
}

/// Stores a scan, and its violations as problems on the page (rule `axe-<id>`) beside the
/// Rust checker's, so R04 and R09 count them.
pub async fn record(
    db: &PgPool,
    item: Uuid,
    revision: Uuid,
    violations: &[Value],
    error: &str,
) -> sqlx::Result<()> {
    let nodes: i64 = violations.iter().filter_map(|v| v["nodes"].as_i64()).sum();
    let short: Vec<Value> = violations
        .iter()
        .map(|v| {
            json!({"id": v["id"], "impact": v["impact"], "help": v["help"],
                   "wcag": wcag(v["tags"].as_array().map(Vec::as_slice).unwrap_or(&[])),
                   "nodes": v["nodes"]})
        })
        .collect();
    let mut tx = db.begin().await?;
    sqlx::query(
        "INSERT INTO axe_scan (item_id, revision_id, violations, nodes, result, error)
         VALUES ($1, $2, $3, $4, $5, $6)
         ON CONFLICT (item_id) DO UPDATE SET revision_id = excluded.revision_id,
            violations = excluded.violations, nodes = excluded.nodes, result = excluded.result,
            error = excluded.error, scanned_at = now()",
    )
    .bind(item)
    .bind(revision)
    .bind(violations.len() as i32)
    .bind(nodes as i32)
    .bind(Value::Array(short.clone()))
    .bind(error)
    .execute(&mut *tx)
    .await?;
    // Only onto a check of the same revision (a newer publish replaces both).
    let checked: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM a11y_page_check WHERE item_id = $1 AND revision_id = $2)",
    )
    .bind(item)
    .bind(revision)
    .fetch_one(&mut *tx)
    .await?;
    if checked {
        sqlx::query("DELETE FROM a11y_issue WHERE item_id = $1 AND rule LIKE 'axe-%'")
            .bind(item)
            .execute(&mut *tx)
            .await?;
        for (i, v) in short.iter().enumerate() {
            let impact = v["impact"].as_str().unwrap_or("serious");
            let help = v["id"]
                .as_str()
                .and_then(plain)
                .or_else(|| v["help"].as_str())
                .unwrap_or("Accessibility problem");
            let n = v["nodes"].as_i64().unwrap_or(1);
            sqlx::query(
                "INSERT INTO a11y_issue (item_id, n, rule, check_id, severity, wcag, title, message)
                 VALUES ($1, $2, $3, 'axe', $4, $5, $6, $7)",
            )
            .bind(item)
            .bind(10_000 + i as i32)
            .bind(format!("axe-{}", v["id"].as_str().unwrap_or("rule")))
            .bind(if matches!(impact, "critical" | "serious") {
                "error"
            } else {
                "warning"
            })
            .bind(v["wcag"].as_str().unwrap_or(""))
            .bind(help)
            .bind(format!(
                "{help}. Found by the accessibility checker on {}.",
                crate::admin::content::fmt::count(n, "element", "elements")
            ))
            .execute(&mut *tx)
            .await?;
        }
        sqlx::query(
            "UPDATE a11y_page_check SET problems = (SELECT count(*) FROM a11y_issue WHERE item_id = $1)
              WHERE item_id = $1",
        )
        .bind(item)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    crate::admin::reports::cache::forget();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_adds_base_and_scripts() {
        let h = harness(
            "<html><head><title>x</title></head><body><p>x</p></body></html>",
            "http://127.0.0.1:8090/",
            "/*axe*/",
        );
        assert!(h.starts_with("<html><head><base href=\"http://127.0.0.1:8090/\">"));
        assert!(h.contains("<script>/*axe*/</script><script>"));
        assert!(h.ends_with("</script></body></html>"));
        // The raw-HTML theme with no CSS: target-size is left out (WCAG 2.5.8 exempts sizes
        // the browser sets) …
        assert!(h.contains("window.baselineAxeOff=[\"target-size\"]"));
        // … and it comes back as soon as the page carries CSS.
        for css in [
            "<link rel=\"stylesheet\" href=\"/site.css\">",
            "<style>a{padding:4px}</style>",
        ] {
            let h = harness(
                &format!("<html><head>{css}</head><body><p>x</p></body></html>"),
                "http://127.0.0.1:8090/",
                "/*axe*/",
            );
            assert!(h.contains("window.baselineAxeOff=[]"), "{css}");
        }
        let h = harness(
            "<html><head></head><body><a style=\"padding:2px\" href=\"/\">x</a></body></html>",
            "http://127.0.0.1:8090/",
            "/*axe*/",
        );
        assert!(
            h.contains("window.baselineAxeOff=[]"),
            "a style attribute is CSS too"
        );
    }

    #[test]
    fn reads_the_dumped_result() {
        let dom = r#"<html><body><pre id="baseline-axe">{"violations":[{"id":"image-alt","help":"Images must have alt &amp; text","tags":["wcag2a","wcag111"],"nodes":2}]}</pre></body></html>"#;
        let v = read_result(dom).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0]["help"], "Images must have alt & text");
        assert_eq!(wcag(v[0]["tags"].as_array().unwrap()), "1.1.1");
        assert!(read_result("<html></html>").is_err());
        assert!(
            read_result(r#"<pre id="baseline-axe">{"error":"boom"}</pre>"#)
                .unwrap_err()
                .contains("boom")
        );
    }

    #[test]
    fn wcag_from_tags() {
        assert_eq!(wcag(&[json!("wcag2aa"), json!("wcag143")]), "1.4.3");
        assert_eq!(wcag(&[json!("best-practice")]), "");
    }
}
