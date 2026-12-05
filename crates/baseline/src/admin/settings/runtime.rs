//! Settings other modules read on every request, kept in memory.
//!
//! Loaded at start-up and refreshed once a minute (`checks::spawn`), and at once on this server
//! when a settings page saves. Each read is an atomic load or a read lock.
use super::store::{self, Basics, Cache, Formats, Mcp};
use axum::http::HeaderValue;
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, Ordering::Relaxed};
use std::sync::{LazyLock, Mutex, RwLock};
use std::time::Instant;
use uuid::Uuid;

/// Format groups, as bits in [`FORMATS_OFF`].
pub const HEADINGS: u32 = 1;
pub const BOLD: u32 = 2;
pub const LINKS: u32 = 4;
pub const LISTS: u32 = 8;
pub const QUOTES: u32 = 16;

static FORMATS_OFF: AtomicU32 = AtomicU32::new(0);
static SIGNED_IN_ONLY: AtomicBool = AtomicBool::new(false);
static AGENTS_ON: AtomicBool = AtomicBool::new(true);
static AGENT_RATE: AtomicI64 = AtomicI64::new(0);
/// 0 suggest, 1 draft, 2 act alone.
static AGENT_POLICY: AtomicU32 = AtomicU32::new(0);
/// `None`: the content module's own default.
static PAGE_CACHE: LazyLock<RwLock<Option<HeaderValue>>> = LazyLock::new(|| RwLock::new(None));

/// The bit for a formatted-text element, or 0 for one that is always allowed (`p`, `br`).
pub fn format_bit(element: &str) -> u32 {
    match element {
        "h2" | "h3" | "h4" => HEADINGS,
        "strong" | "em" => BOLD,
        "a" => LINKS,
        "ul" | "ol" | "li" => LISTS,
        "blockquote" => QUOTES,
        _ => 0,
    }
}

/// Whether Settings › Text formats lets editors use `element`. `None` when allowed, else the
/// words for the error.
pub fn format_refused(element: &str) -> Option<&'static str> {
    let bit = format_bit(element);
    if bit == 0 || FORMATS_OFF.load(Relaxed) & bit == 0 {
        return None;
    }
    Some(match bit {
        HEADINGS => "Headings are turned off in Settings › Text formats.",
        BOLD => "Bold and italic are turned off in Settings › Text formats.",
        LINKS => "Links are turned off in Settings › Text formats.",
        LISTS => "Lists are turned off in Settings › Text formats.",
        _ => "Quotes are turned off in Settings › Text formats.",
    })
}

/// `Cache-Control` for public pages, or `None` for the content module's default.
pub fn page_cache_control() -> Option<HeaderValue> {
    PAGE_CACHE.read().ok().and_then(|v| v.clone())
}

/// Settings › Site basics: "Only signed-in people".
pub fn signed_in_only() -> bool {
    SIGNED_IN_ONLY.load(Relaxed)
}

/// Settings › MCP and API: whether agents may connect at all.
pub fn agents_on() -> bool {
    AGENTS_ON.load(Relaxed)
}

static RATE: LazyLock<Mutex<HashMap<Uuid, (Instant, i64)>>> = LazyLock::new(Default::default);

/// The agent gate asks before each agent request. `Err(words)` refuses it: agents are turned
/// off, or this agent has used its requests for this minute (Settings › MCP and API).
pub fn agent_request(agent: Uuid) -> Result<(), &'static str> {
    if !agents_on() {
        return Err("Agents are turned off in Settings › MCP and API.");
    }
    let limit = AGENT_RATE.load(Relaxed);
    if limit <= 0 {
        return Ok(());
    }
    let Ok(mut m) = RATE.lock() else {
        return Ok(());
    };
    let now = Instant::now();
    let e = m.entry(agent).or_insert((now, 0));
    if now.duration_since(e.0).as_secs() >= 60 {
        *e = (now, 0);
    }
    e.1 += 1;
    if e.1 > limit {
        Err("This agent has made too many requests this minute. Try again in a minute.")
    } else {
        Ok(())
    }
}

pub fn apply_formats(f: &Formats) {
    let mut off = 0;
    for (on, bit) in [
        (f.headings, HEADINGS),
        (f.bold, BOLD),
        (f.links, LINKS),
        (f.lists, LISTS),
        (f.quotes, QUOTES),
    ] {
        if !on {
            off |= bit;
        }
    }
    FORMATS_OFF.store(off, Relaxed);
}

pub fn apply_cache(c: &Cache, saved: bool) {
    let v = if !saved {
        None
    } else if c.enabled {
        HeaderValue::from_str(&format!(
            "public, max-age=0, s-maxage={}, must-revalidate",
            c.ttl_secs.clamp(0, 31_536_000)
        ))
        .ok()
    } else {
        Some(HeaderValue::from_static("no-cache"))
    };
    if let Ok(mut w) = PAGE_CACHE.write() {
        *w = v;
    }
}

pub fn apply_basics(b: &Basics) {
    SIGNED_IN_ONLY.store(b.visibility == "signed_in", Relaxed);
}

/// Settings › MCP and API: the policy a new agent starts with.
pub fn default_agent_policy() -> crate::agents::Policy {
    match AGENT_POLICY.load(Relaxed) {
        3 => crate::agents::Policy::ReadOnly,
        2 => crate::agents::Policy::ActAlone,
        1 => crate::agents::Policy::Draft,
        _ => crate::agents::Policy::Suggest,
    }
}

pub fn apply_mcp(m: &Mcp) {
    AGENT_POLICY.store(
        match m.default_policy.as_str() {
            "read_only" => 3,
            "act_alone" => 2,
            "draft" => 1,
            _ => 0,
        },
        Relaxed,
    );
    AGENTS_ON.store(m.enabled, Relaxed);
    AGENT_RATE.store(m.rate_limit.max(0), Relaxed);
}

/// Reads every runtime setting from the database.
pub async fn refresh(db: &PgPool) {
    if let Ok(Some(z)) = sqlx::query_scalar::<_, String>(
        "SELECT time_zone FROM site ORDER BY created_at, id LIMIT 1",
    )
    .fetch_optional(db)
    .await
    {
        crate::admin::content::fmt::set_site_zone(&z);
    }
    apply_formats(&store::get::<Formats>(db).await);
    let cache_saved: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM site_setting WHERE key = 'cache')")
            .fetch_one(db)
            .await
            .unwrap_or(false);
    apply_cache(&store::get::<Cache>(db).await, cache_saved);
    apply_basics(&store::get::<Basics>(db).await);
    apply_mcp(&store::get::<Mcp>(db).await);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_bits() {
        assert_eq!(format_bit("p"), 0);
        assert_eq!(format_bit("li"), LISTS);
        assert_eq!(format_refused("h2"), None);
    }
}
