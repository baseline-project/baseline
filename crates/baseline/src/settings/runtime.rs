//! Settings other modules read on every request, kept in memory, per site (`crate::sites`).
//!
//! Loaded at start-up and refreshed once a minute (`checks::spawn`), and at once on this server
//! when a settings page saves. Each read is a read lock and a map lookup for the request's site;
//! outside any site's scope, the only site's (or the defaults).
use super::store::{self, Basics, Cache, Formats, Mcp};
use axum::http::HeaderValue;
use sqlx::PgPool;
use std::collections::HashMap;
use std::sync::{Arc, LazyLock, Mutex, RwLock};
use std::time::Instant;
use uuid::Uuid;

/// Format groups, as bits in [`Runtime::formats_off`].
pub const HEADINGS: u32 = 1;
pub const BOLD: u32 = 2;
pub const LINKS: u32 = 4;
pub const LISTS: u32 = 8;
pub const QUOTES: u32 = 16;

/// One site's settings, as the hot paths read them.
#[derive(Clone, Debug)]
struct Runtime {
    formats_off: u32,
    signed_in_only: bool,
    agents_on: bool,
    agent_rate: i64,
    /// 0 suggest, 1 draft, 2 act alone, 3 read only.
    agent_policy: u32,
    /// `None`: the content module's own default.
    page_cache: Option<HeaderValue>,
    zone: Option<String>,
    /// First-party modules turned off in Extend › Extensions (`extensions::builtin::bit`).
    builtins_off: u32,
}

impl Default for Runtime {
    fn default() -> Self {
        Runtime {
            formats_off: 0,
            signed_in_only: false,
            agents_on: true,
            agent_rate: 0,
            agent_policy: 0,
            page_cache: None,
            zone: None,
            builtins_off: 0,
        }
    }
}

#[derive(Default)]
struct Sites {
    by_site: HashMap<Uuid, Arc<Runtime>>,
    /// The install's one site, for reads outside any site's scope.
    only: Option<Uuid>,
}

static SITES: LazyLock<RwLock<Sites>> = LazyLock::new(Default::default);

/// The key for this request's site: its own, else the only one, else the nil site.
fn key() -> Uuid {
    crate::sites::current()
        .or_else(|| SITES.read().ok().and_then(|s| s.only))
        .unwrap_or(crate::sites::INSTALL)
}

fn read() -> Arc<Runtime> {
    let k = key();
    SITES
        .read()
        .ok()
        .and_then(|s| s.by_site.get(&k).cloned())
        .unwrap_or_default()
}

fn write(f: impl FnOnce(&mut Runtime)) {
    let k = key();
    if let Ok(mut s) = SITES.write() {
        let e = s.by_site.entry(k).or_default();
        f(Arc::make_mut(e));
    }
}

/// The site's time zone name, if set (`admin::content::fmt::site_zone_name`).
pub fn zone() -> Option<String> {
    read().zone.clone()
}

/// Sets this site's time zone (Site basics, and the refresh).
pub fn set_zone(name: &str) {
    write(|r| r.zone = Some(name.to_string()));
}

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
    if bit == 0 || read().formats_off & bit == 0 {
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
    read().page_cache.clone()
}

/// Extend › Extensions: the first-party modules turned off (bits of `extensions::builtin::bit`).
pub fn builtins_off() -> u32 {
    read().builtins_off
}

pub fn apply_builtins(off: &crate::extensions::builtin::Off) {
    let bits = off.bits();
    write(|r| r.builtins_off = bits);
}

/// Settings › Site basics: "Only signed-in people".
pub fn signed_in_only() -> bool {
    read().signed_in_only
}

/// Settings › MCP and API: whether agents may connect at all.
pub fn agents_on() -> bool {
    read().agents_on
}

static RATE: LazyLock<Mutex<HashMap<Uuid, (Instant, i64)>>> = LazyLock::new(Default::default);

/// The agent gate asks before each agent request. `Err(words)` refuses it: agents are turned
/// off, or this agent has used its requests for this minute (Settings › MCP and API).
pub fn agent_request(agent: Uuid) -> Result<(), &'static str> {
    if !agents_on() {
        return Err("Agents are turned off in Settings › MCP and API.");
    }
    let limit = read().agent_rate;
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
    write(|r| r.formats_off = off);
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
    write(|r| r.page_cache = v);
}

pub fn apply_basics(b: &Basics) {
    write(|r| r.signed_in_only = b.visibility == "signed_in");
}

/// Settings › MCP and API: the policy a new agent starts with.
#[cfg(feature = "manage")]
pub fn default_agent_policy() -> crate::agents::Policy {
    match read().agent_policy {
        3 => crate::agents::Policy::ReadOnly,
        2 => crate::agents::Policy::ActAlone,
        1 => crate::agents::Policy::Draft,
        _ => crate::agents::Policy::Suggest,
    }
}

pub fn apply_mcp(m: &Mcp) {
    let policy = match m.default_policy.as_str() {
        "read_only" => 3,
        "act_alone" => 2,
        "draft" => 1,
        _ => 0,
    };
    write(|r| {
        r.agent_policy = policy;
        r.agents_on = m.enabled;
        r.agent_rate = m.rate_limit.max(0);
    });
}

/// Reads every site's runtime settings from the database.
pub async fn refresh(db: &PgPool) {
    let Ok(sites) = sqlx::query_as::<_, (Uuid, String)>("SELECT id, time_zone FROM site")
        .fetch_all(db)
        .await
    else {
        return;
    };
    if let Ok(mut s) = SITES.write() {
        s.only = match sites.as_slice() {
            [(id, _)] => Some(*id),
            _ => None,
        };
        // Sites removed since: forget them.
        s.by_site
            .retain(|k, _| *k == crate::sites::INSTALL || sites.iter().any(|(id, _)| id == k));
    }
    for (site, zone) in sites {
        crate::sites::scope(site, refresh_site(db, &zone)).await;
    }
}

async fn refresh_site(db: &PgPool, zone: &str) {
    set_zone(zone);
    apply_formats(&store::get::<Formats>(db).await);
    let cache_saved: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM site_setting WHERE key = 'cache' AND site_id = $1)",
    )
    .bind(crate::sites::current())
    .fetch_one(db)
    .await
    .unwrap_or(false);
    apply_cache(&store::get::<Cache>(db).await, cache_saved);
    apply_basics(&store::get::<Basics>(db).await);
    apply_mcp(&store::get::<Mcp>(db).await);
    apply_builtins(&store::get::<crate::extensions::builtin::Off>(db).await);
    #[cfg(feature = "manage")]
    crate::extensions::tools::refresh_site(db).await;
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
