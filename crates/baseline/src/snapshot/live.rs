//! Which public database is live (blue/green).
//!
//! The public side has two databases on one Postgres server (`BASELINE_PUBLIC_DATABASES`,
//! default `baseline_public_blue,baseline_public_green`). A full snapshot is loaded into the one
//! that is not live; once it passes its smoke check, `live.json` in the state folder
//! (`BASELINE_PUBLIC_STATE_DIR`) is replaced in one rename to name it, and the one it replaced
//! is kept as `previous` for `snapshot rollback`. Deltas are applied to the live one in place.
//!
//! The serving process reads `live.json` when it starts and again on SIGHUP, and connects to
//! the database it names with its own SELECT-only role ([`serving_url`]). It never holds the
//! import's writer credentials.
use super::{Error, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const FILE: &str = "live.json";
pub const DEFAULT_STATE_DIR: &str = "/var/lib/baseline-public";
pub const DEFAULT_DATABASES: [&str; 2] = ["baseline_public_blue", "baseline_public_green"];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Live {
    /// The database the site is served from.
    pub live: String,
    /// The one it replaced, kept for `snapshot rollback`.
    pub previous: Option<String>,
    pub site: Uuid,
    pub sequence: i64,
    pub checksum: String,
    pub changed_at: DateTime<Utc>,
}

/// Where the import writes, from the environment of the `snapshot import` command.
#[derive(Clone, Debug)]
pub struct Target {
    /// The writer role's connection (`BASELINE_IMPORT_DATABASE_URL`); the database in it is
    /// replaced with the live or standby one.
    pub url: String,
    pub databases: [String; 2],
    pub state_dir: PathBuf,
    /// The serving process's SELECT-only role (`BASELINE_PUBLIC_READ_ROLE`): granted SELECT on
    /// every table of a database before it goes live.
    pub read_role: Option<String>,
}

impl Target {
    pub fn from_env() -> Result<Target> {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
        let url = var("BASELINE_IMPORT_DATABASE_URL").ok_or_else(|| {
            Error::Config(
                "BASELINE_IMPORT_DATABASE_URL is not set: the import's own writer role, \
                 never the serving process's"
                    .into(),
            )
        })?;
        let databases = databases_from_env()?;
        let read_role = var("BASELINE_PUBLIC_READ_ROLE");
        if read_role.as_deref().is_some_and(|r| !valid_name(r)) {
            return Err(Error::Config(
                "BASELINE_PUBLIC_READ_ROLE is a role name (letters, digits, _)".into(),
            ));
        }
        Ok(Target {
            url,
            databases,
            state_dir: var("BASELINE_PUBLIC_STATE_DIR")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(DEFAULT_STATE_DIR)),
            read_role,
        })
    }

    /// The database a full snapshot is loaded into: the one that is not live.
    pub fn standby(&self, live: Option<&Live>) -> &str {
        match live {
            Some(l) if l.live == self.databases[0] => &self.databases[1],
            _ => &self.databases[0],
        }
    }

    pub fn url_for(&self, database: &str) -> Result<String> {
        database_url(&self.url, database)
    }
}

/// The two public databases: `BASELINE_PUBLIC_DATABASES`, or the defaults.
pub fn databases_from_env() -> Result<[String; 2]> {
    let Some(v) = std::env::var("BASELINE_PUBLIC_DATABASES")
        .ok()
        .filter(|v| !v.trim().is_empty())
    else {
        return Ok(DEFAULT_DATABASES.map(str::to_owned));
    };
    let names: Vec<String> = v.split(',').map(|s| s.trim().to_owned()).collect();
    match <[String; 2]>::try_from(names) {
        Ok(n) if n[0] != n[1] && n.iter().all(|s| valid_name(s)) => Ok(n),
        _ => Err(Error::Config(
            "BASELINE_PUBLIC_DATABASES is two different database names, comma-separated".into(),
        )),
    }
}

/// The databases the serving role may connect to: the pair, and whatever `live.json` names.
/// Empty when there is no `live.json` (a box set up by hand serves one database).
pub fn served(state_dir: &Path) -> Result<Vec<String>> {
    let Some(l) = read(state_dir)? else {
        return Ok(Vec::new());
    };
    let mut out: Vec<String> = databases_from_env()?.into();
    for d in std::iter::once(l.live).chain(l.previous) {
        if !out.contains(&d) {
            out.push(d);
        }
    }
    Ok(out)
}

/// Database and role names this module puts into SQL.
pub fn valid_name(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 63
        && s.bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
        && !s.as_bytes()[0].is_ascii_digit()
}

/// `url` with its database replaced by `database`.
pub fn database_url(url: &str, database: &str) -> Result<String> {
    if !valid_name(database) {
        return Err(Error::Config(format!(
            "{database:?} is not a database name"
        )));
    }
    let mut u =
        url::Url::parse(url).map_err(|e| Error::Config(format!("the database address: {e}")))?;
    u.set_path(&format!("/{database}"));
    Ok(u.to_string())
}

/// What `live.json` says, if there is one.
pub fn read(dir: &Path) -> Result<Option<Live>> {
    match std::fs::read(dir.join(FILE)) {
        Ok(b) => serde_json::from_slice(&b)
            .map(Some)
            .map_err(|e| Error::Config(format!("{}: {e}", dir.join(FILE).display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

/// Replaces `live.json` in one rename, so the server never reads half of it.
pub fn write(dir: &Path, live: &Live) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{FILE}.{}", Uuid::now_v7().simple()));
    let bytes = serde_json::to_vec_pretty(live).map_err(|e| Error::Invalid(e.to_string()))?;
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(&bytes)?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp, dir.join(FILE))?;
    if let Ok(d) = std::fs::File::open(dir) {
        let _ = d.sync_all();
    }
    Ok(())
}

/// For the serving process: its own (SELECT-only) `DATABASE_URL`, pointed at the live
/// database. Unchanged when there is no `live.json` yet. Call it at start and on SIGHUP.
pub fn serving_url(url: &str, state_dir: &Path) -> Result<String> {
    match read(state_dir)? {
        Some(l) => database_url(url, &l.live),
        None => Ok(url.to_owned()),
    }
}

/// `snapshot rollback`: the previous database is live again, and the one it replaces becomes
/// the previous (so a second rollback undoes the first).
pub fn rollback(dir: &Path) -> Result<Live> {
    let mut l = read(dir)?.ok_or_else(|| Error::Config("there is no live database yet".into()))?;
    let Some(prev) = l.previous.take() else {
        return Err(Error::Config(
            "there is no previous database to go back to".into(),
        ));
    };
    l.previous = Some(std::mem::replace(&mut l.live, prev));
    l.changed_at = Utc::now();
    write(dir, &l)?;
    Ok(l)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_and_names() {
        assert_eq!(
            database_url(
                "postgres://u:p@h:5432/x?sslmode=require",
                "baseline_public_blue"
            )
            .unwrap(),
            "postgres://u:p@h:5432/baseline_public_blue?sslmode=require"
        );
        assert!(database_url("postgres://h/x", "x; DROP").is_err());
        assert!(!valid_name("1abc") && !valid_name("Abc") && valid_name("reader_1"));
    }
}
