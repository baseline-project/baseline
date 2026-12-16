//! A short-lived cache for the accessibility reports R08 (inaccessible PDFs) and R09 (pages with
//! accessibility issues). Each reads every failing PDF or checked page on the site to sort them
//! by visits, about 3 ms of database time on the reference site, and what they list changes when
//! a check runs, a page is saved or trashed, or the visit counts are imported.
//!
//! A result is kept for 20 seconds, as Site status keeps its checks (`checks::status`), and is
//! dropped sooner when [`forget`] is called by those writers. Keys carry the site, so one site
//! never sees another's rows.

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

const KEEP: Duration = Duration::from_secs(20);

/// Entries per cache before it is emptied: keys include the page number and the filter.
const MOST: usize = 256;

static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Drop every cached report result, on every site. Call it after a write that changes what R08
/// or R09 list: a PDF or page check, a page saved, published or trashed, visits imported.
pub fn forget() {
    GENERATION.fetch_add(1, Ordering::Relaxed);
}

type Key = (Option<uuid::Uuid>, String);

/// When it was loaded, the [`forget`] generation it was loaded in, and the value.
type Entry<T> = (Instant, u64, T);

pub struct Cache<T> {
    map: Mutex<Option<HashMap<Key, Entry<T>>>>,
}

impl<T: Clone> Default for Cache<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: Clone> Cache<T> {
    pub const fn new() -> Self {
        Self {
            map: Mutex::new(None),
        }
    }

    /// The cached value for `key` on the current site, or `load`'s (kept when it succeeds).
    pub async fn get<E, F>(&self, key: String, load: F) -> Result<T, E>
    where
        F: Future<Output = Result<T, E>>,
    {
        let key = (crate::sites::current(), key);
        let generation = GENERATION.load(Ordering::Relaxed);
        if let Ok(m) = self.map.lock()
            && let Some((at, g, v)) = m.as_ref().and_then(|m| m.get(&key))
            && *g == generation
            && at.elapsed() < KEEP
        {
            return Ok(v.clone());
        }
        let v = load.await?;
        if let Ok(mut m) = self.map.lock() {
            let m = m.get_or_insert_with(HashMap::new);
            if m.len() >= MOST {
                m.clear();
            }
            m.insert(key, (Instant::now(), generation, v.clone()));
        }
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn keeps_a_result_until_forget() {
        static C: Cache<u32> = Cache::new();
        let one: Result<u32, ()> = C.get("k".into(), async { Ok(1) }).await;
        let still: Result<u32, ()> = C.get("k".into(), async { Ok(2) }).await;
        assert_eq!((one, still), (Ok(1), Ok(1)));
        forget();
        let fresh: Result<u32, ()> = C.get("k".into(), async { Ok(3) }).await;
        assert_eq!(fresh, Ok(3));
    }

    #[tokio::test]
    async fn does_not_keep_an_error() {
        static C: Cache<u32> = Cache::new();
        let bad: Result<u32, &str> = C.get("e".into(), async { Err("no") }).await;
        let good: Result<u32, &str> = C.get("e".into(), async { Ok(4) }).await;
        assert_eq!((bad, good), (Err("no"), Ok(4)));
    }
}
