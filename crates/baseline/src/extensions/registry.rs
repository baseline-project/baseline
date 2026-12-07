//! The registry for this server: where it is, fetching and keeping its signed index, and
//! fetching packages (phase 3). The format and the checks are `baseline_ext::registry`.
//!
//! | Variable | Meaning |
//! |---|---|
//! | `BASELINE_EXT_REGISTRY` | The registry's folder: `https://…/` or, for a mirror on disk, `file:///…/`. Unset: no registry, and Available and Updates say so |
//! | `BASELINE_EXT_REGISTRY_KEY` | The root public key (base64) the index must be signed with. Default: [`baseline_ext::registry::ROOT_KEY`] |
//!
//! - **Fetching** goes through the extensions' SSRF guard ([`super::net`]) with the registry's
//!   host as the only host allowed: https only, every address checked, pinned, redirects
//!   checked hop by hop.
//! - **Keeping.** [`refresh`] (the `extensions.registry` task, every six hours, or at once when
//!   no index is kept yet) checks the root signature and stores the index with its signature in
//!   `extension_registry`. Admin pages never wait on the network: they read the kept index,
//!   checked again when it is first read into memory ([`index`]).
//! - **Packages** are fetched when installed or updated and checked by
//!   `baseline_ext::registry::Release::open` before anything else reads them.
use super::net;
use crate::jobs::{self, Handlers, Job};
use crate::timing;
use baseline_ext::registry::{Index, MAX_INDEX, ROOT_KEY};
use baseline_ext::signing::PublicKey;
use chrono::{DateTime, Utc};
use sqlx::PgPool;
use std::sync::{Arc, Mutex};

pub const REFRESH_JOB: &str = "extensions.registry";

/// Where the registry is and which root key vouches for it.
#[derive(Clone, Debug)]
pub struct Source {
    /// The registry's folder, ending in `/`.
    pub url: String,
    /// The root public key, base64.
    pub root: String,
}

tokio::task_local! {
    static SOURCE: Option<Source>;
}

/// Runs `f` with `source` as the registry (tests: a registry the test made, signed with a key
/// the test made).
pub async fn with<F: std::future::Future>(source: Option<Source>, f: F) -> F::Output {
    SOURCE.scope(source, f).await
}

/// This server's registry, if it has one.
pub fn source() -> Option<Source> {
    if let Ok(s) = SOURCE.try_with(Clone::clone) {
        return s;
    }
    let url = std::env::var("BASELINE_EXT_REGISTRY").ok()?;
    let url = url.trim();
    if url.is_empty() {
        return None;
    }
    let root = std::env::var("BASELINE_EXT_REGISTRY_KEY")
        .ok()
        .filter(|k| !k.trim().is_empty())
        .unwrap_or_else(|| ROOT_KEY.to_owned());
    Some(Source {
        url: folder(url),
        root: root.trim().to_owned(),
    })
}

fn folder(url: &str) -> String {
    if url.ends_with('/') {
        url.to_owned()
    } else {
        format!("{url}/")
    }
}

/// Reads `path` under the registry: from disk for `file://`, else through the SSRF guard.
async fn read(source: &Source, path: &str, max: usize) -> Result<Vec<u8>, String> {
    let base = url::Url::parse(&source.url)
        .map_err(|_| "The registry's address is not an address.".to_owned())?;
    let at = base
        .join(path)
        .map_err(|_| format!("{path} is not a path."))?;
    if !at.as_str().starts_with(base.as_str()) {
        return Err(format!("{path} is outside the registry."));
    }
    if at.scheme() == "file" {
        let p = at
            .to_file_path()
            .map_err(|_| "The registry's folder is not a folder.".to_owned())?;
        let meta = tokio::fs::metadata(&p)
            .await
            .map_err(|_| format!("The registry has no {path}."))?;
        if meta.len() as usize > max {
            return Err(format!("{path} is too large."));
        }
        return tokio::fs::read(&p)
            .await
            .map_err(|_| format!("The registry has no {path}."));
    }
    let host = at
        .host_str()
        .ok_or_else(|| "The registry's address has no host.".to_owned())?
        .to_ascii_lowercase();
    let mut n = net::current();
    n.max_body = max;
    n.timeout = std::time::Duration::from_secs(30);
    let res = net::fetch(
        &n,
        std::slice::from_ref(&host),
        "registry",
        baseline_ext::HttpRequest {
            method: "GET".into(),
            url: at.to_string(),
            headers: Vec::new(),
            body: Vec::new(),
        },
    )
    .await?;
    if res.status != 200 {
        return Err(format!("{host} answered {} for {path}", res.status));
    }
    Ok(res.body)
}

/// Fetches the index, checks the root's signature and keeps it. `Err` (also kept, with the old
/// index left in place) says in words why not.
pub async fn refresh(db: &PgPool) -> anyhow::Result<Result<(), String>> {
    forget_recent();
    let Some(src) = source() else {
        return Ok(Err("No registry is set up on this server.".into()));
    };
    let got = async {
        let root = PublicKey::parse(&src.root).map_err(|e| e.to_string())?;
        let body = read(&src, "index.json", MAX_INDEX).await?;
        let sig = read(&src, "index.json.sig", 1024).await?;
        let sig = String::from_utf8_lossy(&sig).trim().to_owned();
        Index::verify(&body, &sig, &root).map_err(|e| e.to_string())?;
        Ok::<_, String>((body, sig))
    }
    .await;
    match got {
        Ok((body, sig)) => {
            timing::db(
                sqlx::query(
                    "INSERT INTO extension_registry (id, source, body, signature, sha256, fetched_at,
                                                     checked_at, error)
                     VALUES (true, $1, $2, $3, $4, now(), now(), '')
                     ON CONFLICT (id) DO UPDATE SET source = $1, body = $2, signature = $3,
                         sha256 = $4, fetched_at = now(), checked_at = now(), error = ''",
                )
                .bind(&src.url)
                .bind(&body)
                .bind(&sig)
                .bind(baseline_ext::sha256_hex(&body))
                .execute(db),
            )
            .await?;
            Ok(Ok(()))
        }
        Err(why) => {
            tracing::info!(registry = %src.url, error = %why, "extensions: registry not refreshed");
            timing::db(
                sqlx::query(
                    "INSERT INTO extension_registry (id, source, checked_at, error)
                     VALUES (true, $1, now(), $2)
                     ON CONFLICT (id) DO UPDATE SET checked_at = now(), error = $2",
                )
                .bind(&src.url)
                .bind(&why)
                .execute(db),
            )
            .await?;
            Ok(Err(why))
        }
    }
}

/// A checked index with the newest runnable release of each extension already read, so pages
/// don't parse manifests on every request.
pub struct Catalog {
    pub index: Index,
    latest: std::collections::HashMap<String, (usize, baseline_ext::Manifest)>,
}

impl Catalog {
    pub fn new(index: Index) -> Catalog {
        let latest = index
            .extensions
            .iter()
            .filter_map(|e| {
                let r = index.latest(&e.name)?;
                let at = e.releases.iter().position(|x| std::ptr::eq(x, r.release))?;
                Some((e.name.clone(), (at, r.manifest.into_owned())))
            })
            .collect();
        Catalog { index, latest }
    }

    /// The newest release of `name` this host can run.
    pub fn latest(&self, name: &str) -> Option<baseline_ext::registry::Runnable<'_>> {
        let (at, m) = self.latest.get(name)?;
        let entry = self.index.extensions.iter().find(|e| e.name == name)?;
        Some(baseline_ext::registry::Runnable {
            entry,
            release: entry.releases.get(*at)?,
            manifest: std::borrow::Cow::Borrowed(m),
            publisher: self.index.publisher(&entry.publisher)?,
        })
    }
}

impl std::ops::Deref for Catalog {
    type Target = Index;
    fn deref(&self) -> &Index {
        &self.index
    }
}

/// The kept index, as the admin pages and the API see it.
#[derive(Clone)]
pub struct Kept {
    pub index: Option<Arc<Catalog>>,
    pub fetched_at: Option<DateTime<Utc>>,
    /// Why the last fetch failed; empty when it worked.
    pub error: String,
    /// No registry is set up on this server.
    pub none: bool,
}

type Cache = Option<(String, String, Arc<Catalog>)>;
static CACHE: Mutex<Cache> = Mutex::new(None);

/// The last answer of [`index`] for a source, kept a few seconds so a page that asks more than
/// once (the list and its tab counts) reads the database once. [`refresh`] clears it.
type Recent = Option<(String, String, std::time::Instant, Kept)>;
static RECENT: Mutex<Recent> = Mutex::new(None);
const RECENT_FOR: std::time::Duration = std::time::Duration::from_secs(5);

fn forget_recent() {
    if let Ok(mut r) = RECENT.lock() {
        *r = None;
    }
}

/// The kept index, read into memory once per fetch (keyed by its sha256 and the root key), and
/// checked against the root key then. With none kept yet, queues a fetch.
pub async fn index(db: &PgPool) -> sqlx::Result<Kept> {
    if let Some(src) = source()
        && let Some(k) = RECENT
            .lock()
            .ok()
            .and_then(|r| r.clone())
            .filter(|(url, root, at, k)| {
                *url == src.url
                    && *root == src.root
                    && at.elapsed() < RECENT_FOR
                    && k.index.is_some()
            })
            .map(|r| r.3)
    {
        return Ok(k);
    }
    let k = index_now(db).await?;
    if let (Some(src), Ok(mut r)) = (source(), RECENT.lock())
        && k.index.is_some()
    {
        *r = Some((src.url, src.root, std::time::Instant::now(), k.clone()));
    }
    Ok(k)
}

async fn index_now(db: &PgPool) -> sqlx::Result<Kept> {
    let Some(src) = source() else {
        return Ok(Kept {
            index: None,
            fetched_at: None,
            error: String::new(),
            none: true,
        });
    };
    let row: Option<(String, String, Option<DateTime<Utc>>, String)> = timing::db(
        sqlx::query_as("SELECT source, sha256, fetched_at, error FROM extension_registry WHERE id")
            .fetch_optional(db),
    )
    .await?;
    let Some((source, sha, fetched_at, error)) = row.filter(|r| r.0 == src.url) else {
        queue_refresh(db).await?;
        return Ok(Kept {
            index: None,
            fetched_at: None,
            error: String::new(),
            none: false,
        });
    };
    let _ = source;
    if sha.is_empty() {
        return Ok(Kept {
            index: None,
            fetched_at,
            error,
            none: false,
        });
    }
    let cached = CACHE
        .lock()
        .ok()
        .and_then(|c| c.clone())
        .filter(|(s, root, _)| *s == sha && *root == src.root)
        .map(|(_, _, ix)| ix);
    let ix = match cached {
        Some(ix) => Some(ix),
        None => {
            let (body, sig): (Vec<u8>, String) = timing::db(
                sqlx::query_as("SELECT body, signature FROM extension_registry WHERE id")
                    .fetch_one(db),
            )
            .await?;
            let checked = PublicKey::parse(&src.root)
                .ok()
                .and_then(|root| Index::verify(&body, &sig, &root).ok())
                .map(|ix| Arc::new(Catalog::new(ix)));
            if let (Some(ix), Ok(mut c)) = (&checked, CACHE.lock()) {
                *c = Some((sha.clone(), src.root.clone(), ix.clone()));
            }
            checked
        }
    };
    Ok(Kept {
        error: if ix.is_none() && error.is_empty() {
            "The kept index is not signed by this server's registry key.".into()
        } else {
            error
        },
        index: ix,
        fetched_at,
        none: false,
    })
}

/// Queues a fetch of the index, once.
pub async fn queue_refresh(db: &PgPool) -> sqlx::Result<()> {
    let mut conn = db.acquire().await?;
    jobs::enqueue(
        &mut *conn,
        Job::new(REFRESH_JOB, serde_json::json!({}))
            .attempts(1)
            .dedupe(REFRESH_JOB.to_owned()),
    )
    .await
    .map(|_| ())
}

/// Fetches a package of the registry.
pub async fn package(url: &str) -> Result<Vec<u8>, String> {
    let src = source().ok_or_else(|| "No registry is set up on this server.".to_owned())?;
    read(&src, url, baseline_ext::package::MAX_PACKAGE).await
}

pub fn handlers(h: Handlers) -> Handlers {
    h.on(REFRESH_JOB, |db, _| {
        Box::pin(async move {
            if let Err(why) = refresh(&db).await? {
                tracing::info!(error = %why, "extensions: registry check failed");
            }
            Ok(())
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_ends_in_a_slash() {
        assert_eq!(folder("https://r.example/v1"), "https://r.example/v1/");
        assert_eq!(folder("file:///srv/reg/"), "file:///srv/reg/");
    }

    #[tokio::test]
    async fn nothing_outside_the_registry_is_read() {
        let s = Source {
            url: "file:///srv/registry/".into(),
            root: ROOT_KEY.into(),
        };
        for p in ["../etc/passwd", "/etc/passwd", "file:///etc/passwd"] {
            let e = read(&s, p, 100).await.unwrap_err();
            assert!(e.contains("outside") || e.contains("no "), "{p}: {e}");
        }
    }
}
