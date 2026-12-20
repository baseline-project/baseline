//! Backups and environments (T10).
//!
//! # Backups
//!
//! A backup is one `.tar.gz` in the backup store:
//!
//! - `manifest.json`: its id, when, the schema version (the last migration) and the site;
//! - `data.sql`: every table's rows as `COPY … FROM stdin;` blocks, the data section of a
//!   `pg_dump` (so `psql` can load it into a database at the same schema), taken in one
//!   repeatable-read transaction and written parents before children;
//! - `media/<key>`: every file in the media library and its ready copies.
//!
//! Backups run as jobs (`backups.run`). `backups.tick` (every five minutes, `checks::TASKS`)
//! starts the scheduled one when it is due (T10's "Run": every day, twice a day or every week,
//! at 2:00 am on the site's clock) and removes backups older than "Keep for", always keeping
//! the newest complete one. Not in a backup: the job queue, the list of backups and the
//! environments (they describe this install, not the site).
//!
//! | Variable | Meaning |
//! |---|---|
//! | `BASELINE_BACKUP_DIR` | Local backup folder (default `./backups`). Used unless a bucket is set. |
//! | `BASELINE_BACKUP_S3_BUCKET` | Keep backups in an S3-compatible bucket instead (`backups/<id>.tar.gz`). |
//! | `BASELINE_BACKUP_S3_ENDPOINT`, `…_REGION`, `…_ACCESS_KEY`, `…_SECRET_KEY` | As the media store's; each falls back to the `BASELINE_MEDIA_S3_…` value. |
//!
//! # Restore
//!
//! Destructive: everything in the site is replaced with the backup. A person types the site's
//! name to confirm, and it runs as a job (`backups.restore`), in one transaction: user triggers
//! off, every table emptied and loaded, sequences moved past the restored ids, triggers back
//! on. It refuses a backup made at another schema version. Media files are put back first
//! (keys are content-addressed, so this never overwrites a different file).
//!
//! # Environments
//!
//! "Copy production to staging" (`environments.copy`, a job) sends this site's configuration
//! in the T09 format to the target's `POST /api/v1/config/import`, then (optionally) its
//! content in batches, with an API token made on the target (an agent with the Site
//! administrator role that may act alone). The token is kept encrypted with
//! `BASELINE_SECRET_KEY` and never shown or exported.
pub mod api;
#[cfg(test)]
pub(crate) mod site_tests;

use crate::configsync::tar;
use crate::jobs::{self, Handlers, Job};
use crate::settings::store::{self, Setting};
use chrono::{DateTime, Utc};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgConnection, PgPool};
use std::collections::{BTreeMap, BTreeSet};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const RUN_JOB: &str = "backups.run";
pub const RESTORE_JOB: &str = "backups.restore";
pub const TICK_JOB: &str = "backups.tick";
pub const COPY_JOB: &str = "environments.copy";

/// Tables a backup leaves out: they describe this install and its work, not the site.
/// The site row and its addresses stay as they are (they say which site this is), and the
/// append-only audit logs keep everything that happened, restores included.
const NOT_BACKED_UP: &[&str] = &[
    "_sqlx_migrations",
    "backup",
    "job",
    "environment",
    "site",
    "site_domain",
    "audit_event",
    "agent_call",
    "extension_update",
    // The publish log and what a public database holds (`snapshot`): this install's history of
    // publishing, not the site's. After a restore the next snapshot's checksum shows the change.
    "publish_log",
    "publish_sequence",
    "snapshot_state",
    "snapshot_row",
    // Drawn again whenever the publish sequence moves (`routes::feeds`).
    "feed_cache",
];

/// T10's "Run" choices.
pub const SCHEDULES: &[(&str, &str)] = &[
    ("daily", "Every day at 2:00 am"),
    ("twice_daily", "Every day at 2:00 am and 2:00 pm"),
    ("weekly", "Every week at 2:00 am"),
    ("off", "Off"),
];

/// T10's "Keep for" choices, in days.
pub const KEEP: &[(i64, &str)] = &[
    (7, "7 days"),
    (14, "14 days"),
    (30, "30 days"),
    (90, "90 days"),
    (365, "1 year"),
];

/// T10's schedule, in `site_setting` (and so in the T09 files).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Schedule {
    pub schedule: String,
    pub keep_days: i64,
}

impl Default for Schedule {
    fn default() -> Self {
        Schedule {
            schedule: "daily".into(),
            keep_days: 30,
        }
    }
}

impl Setting for Schedule {
    const KEY: &'static str = "backups";
}

impl Schedule {
    pub fn check(&self) -> Result<(), &'static str> {
        if !SCHEDULES.iter().any(|(s, _)| *s == self.schedule) {
            return Err("schedule is daily, twice_daily, weekly or off.");
        }
        if !KEEP.iter().any(|(d, _)| *d == self.keep_days) {
            return Err("keep_days is 7, 14, 30, 90 or 365.");
        }
        Ok(())
    }
}

// ---- The store -------------------------------------------------------------------------------

/// Where backups are kept.
pub enum Store {
    Local(PathBuf),
    S3(crate::media::store::S3Store),
}

/// The configured store (see the module docs).
pub fn store() -> Store {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let either = |k: &str| {
        var(&format!("BASELINE_BACKUP_S3_{k}")).or_else(|| var(&format!("BASELINE_MEDIA_S3_{k}")))
    };
    if let Some(bucket) = var("BASELINE_BACKUP_S3_BUCKET") {
        return Store::S3(
            crate::media::store::S3Store::new(
                &either("ENDPOINT").unwrap_or_else(|| "https://s3.us-east-1.amazonaws.com".into()),
                &bucket,
                &either("REGION").unwrap_or_else(|| "us-east-1".into()),
                &either("ACCESS_KEY").unwrap_or_default(),
                &either("SECRET_KEY").unwrap_or_default(),
            )
            .any_keys(),
        );
    }
    Store::Local(
        var("BASELINE_BACKUP_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("backups")),
    )
}

fn key_of(id: Uuid) -> String {
    format!("backups/{id}.tar.gz")
}

impl Store {
    pub fn describe(&self) -> String {
        match self {
            Store::Local(d) => format!("local:{}", d.display()),
            Store::S3(s) => format!("s3:{}", s.bucket),
        }
    }

    fn local(dir: &Path, key: &str) -> PathBuf {
        dir.join(key.trim_start_matches("backups/"))
    }

    /// Keeps the file at `from` under `key`.
    pub async fn put_file(&self, key: &str, from: &Path) -> anyhow::Result<()> {
        use crate::media::store::Store as _;
        match self {
            Store::Local(dir) => {
                tokio::fs::create_dir_all(dir).await?;
                let to = Self::local(dir, key);
                let tmp = to.with_extension("partial");
                tokio::fs::copy(from, &tmp).await?;
                tokio::fs::rename(&tmp, &to).await?;
            }
            Store::S3(s) => {
                let bytes = tokio::fs::read(from).await?;
                s.put(key, bytes.into(), "application/gzip").await?;
            }
        }
        Ok(())
    }

    /// Writes the file at `key` to `to`.
    pub async fn get_file(&self, key: &str, to: &Path) -> anyhow::Result<()> {
        use crate::media::store::Store as _;
        match self {
            Store::Local(dir) => {
                tokio::fs::copy(Self::local(dir, key), to).await?;
            }
            Store::S3(s) => {
                let b = s
                    .get(key)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("the backup file is not in the bucket"))?;
                tokio::fs::write(to, &b).await?;
            }
        }
        Ok(())
    }

    /// A local file to stream for a download, or the bytes.
    pub async fn open(&self, key: &str) -> anyhow::Result<Download> {
        use crate::media::store::Store as _;
        match self {
            Store::Local(dir) => Ok(Download::File(Self::local(dir, key))),
            Store::S3(s) => Ok(Download::Bytes(
                s.get(key)
                    .await?
                    .ok_or_else(|| anyhow::anyhow!("the backup file is not in the bucket"))?
                    .to_vec(),
            )),
        }
    }

    pub async fn delete(&self, key: &str) -> anyhow::Result<()> {
        use crate::media::store::Store as _;
        match self {
            Store::Local(dir) => match tokio::fs::remove_file(Self::local(dir, key)).await {
                Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
                _ => Ok(()),
            },
            Store::S3(s) => Ok(s.delete(key).await?),
        }
    }
}

pub enum Download {
    File(PathBuf),
    Bytes(Vec<u8>),
}

// ---- Backups ---------------------------------------------------------------------------------

/// One backup, for T10 and the API.
#[derive(Clone, Debug, Serialize, sqlx::FromRow)]
pub struct Backup {
    pub id: Uuid,
    pub reason: String,
    pub status: String,
    pub error: String,
    pub bytes: i64,
    pub started_at: DateTime<Utc>,
    pub finished_at: Option<DateTime<Utc>>,
}

/// `site`'s backups, newest first.
pub async fn list(db: &PgPool, site: Uuid, limit: i64) -> sqlx::Result<Vec<Backup>> {
    crate::timing::db(
        sqlx::query_as(
            "SELECT id, reason, status, error, bytes, started_at, finished_at FROM backup
              WHERE site_id = $2 ORDER BY started_at DESC, id DESC LIMIT $1",
        )
        .bind(limit)
        .bind(site)
        .fetch_all(db),
    )
    .await
}

/// Records a backup of `site` to be made by the caller with [`run`], not by a job: an update
/// (extensions) makes it first and goes on only once it is complete. Returns its id.
pub async fn begin(
    conn: &mut PgConnection,
    site: Uuid,
    reason: &str,
    by: Option<Uuid>,
) -> sqlx::Result<Uuid> {
    let id = Uuid::now_v7();
    sqlx::query("INSERT INTO backup (id, site_id, reason, started_by) VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(site)
        .bind(reason)
        .bind(by)
        .execute(&mut *conn)
        .await?;
    Ok(id)
}

/// Starts a backup of `site` in the background. Returns its id.
pub async fn start(db: &PgPool, site: Uuid, reason: &str, by: Option<Uuid>) -> sqlx::Result<Uuid> {
    let id = Uuid::now_v7();
    let mut tx = db.begin().await?;
    sqlx::query("INSERT INTO backup (id, site_id, reason, started_by) VALUES ($1, $2, $3, $4)")
        .bind(id)
        .bind(site)
        .bind(reason)
        .bind(by)
        .execute(&mut *tx)
        .await?;
    jobs::enqueue(
        &mut *tx,
        Job::new(RUN_JOB, json!({"id": id}))
            .attempts(1)
            .site(Some(site)),
    )
    .await?;
    tx.commit().await?;
    Ok(id)
}

async fn schema_version(conn: &mut PgConnection) -> sqlx::Result<i64> {
    sqlx::query_scalar("SELECT coalesce(max(version), 0)::bigint FROM _sqlx_migrations")
        .fetch_one(conn)
        .await
}

fn quote(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

/// One table in a site's backup: its stored columns (not generated ones) and the SQL condition
/// that picks the site's rows.
#[derive(Clone, Debug)]
pub struct Plan {
    pub table: String,
    pub cols: Vec<String>,
    pub rows: String,
}

/// The tables a backup of `site` holds, parents before children (ignoring deferrable keys and a
/// table's keys to itself). A table is the site's when it has `site_id` (rows with this site's
/// id), or a required key to a table that is (rows under the site's rows). The rest is the
/// install's (people, roles, section types, sessions) and is not in a site's backup.
pub async fn tables(conn: &mut PgConnection, site: Uuid) -> sqlx::Result<Vec<Plan>> {
    let not: Vec<String> = NOT_BACKED_UP.iter().map(|s| s.to_string()).collect();
    let cols: Vec<(String, Vec<String>)> = sqlx::query_as(
        "SELECT c.relname::text, array_agg(a.attname::text ORDER BY a.attnum)
           FROM pg_class c
           JOIN pg_namespace n ON n.oid = c.relnamespace
           JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
                               AND a.attgenerated = ''
          WHERE n.nspname = 'public' AND c.relkind = 'r' AND c.relname <> ALL ($1)
          GROUP BY c.relname",
    )
    .bind(&not)
    .fetch_all(&mut *conn)
    .await?;
    // Single-column keys: (child, its column, required, parent, its column, deferrable).
    let keys: Vec<(String, String, bool, String, String, bool)> = sqlx::query_as(
        "SELECT cl.relname::text, ca.attname::text, ca.attnotnull, pl.relname::text,
                pa.attname::text, k.condeferrable
           FROM pg_constraint k
           JOIN pg_class cl ON cl.oid = k.conrelid
           JOIN pg_class pl ON pl.oid = k.confrelid
           JOIN pg_namespace n ON n.oid = cl.relnamespace
           JOIN pg_attribute ca ON ca.attrelid = k.conrelid AND ca.attnum = k.conkey[1]
           JOIN pg_attribute pa ON pa.attrelid = k.confrelid AND pa.attnum = k.confkey[1]
          WHERE k.contype = 'f' AND n.nspname = 'public' AND cl.oid <> pl.oid
            AND array_length(k.conkey, 1) = 1",
    )
    .fetch_all(&mut *conn)
    .await?;
    let cols: BTreeMap<String, Vec<String>> = cols.into_iter().collect();
    let mut rows: BTreeMap<String, String> = cols
        .iter()
        .filter(|(_, c)| c.iter().any(|c| c == "site_id"))
        .map(|(t, _)| (t.clone(), format!("\"site_id\" = '{site}'")))
        .collect();
    loop {
        let mut more = Vec::new();
        for (child, col, required, parent, pcol, _) in &keys {
            if *required
                && cols.contains_key(child)
                && !rows.contains_key(child)
                && let Some(cond) = rows.get(parent)
            {
                {
                    more.push((
                        child.clone(),
                        format!(
                            "{} IN (SELECT {} FROM public.{} WHERE {cond})",
                            quote(col),
                            quote(pcol),
                            quote(parent)
                        ),
                    ));
                }
            }
        }
        if more.is_empty() {
            break;
        }
        for (t, c) in more {
            rows.entry(t).or_insert(c);
        }
    }
    // Order by every immediate key, single-column or not (content_item → content_type is two).
    let edges: Vec<(String, String)> = sqlx::query_as(
        "SELECT cl.relname::text, pl.relname::text FROM pg_constraint k
           JOIN pg_class cl ON cl.oid = k.conrelid
           JOIN pg_class pl ON pl.oid = k.confrelid
           JOIN pg_namespace n ON n.oid = cl.relnamespace
          WHERE k.contype = 'f' AND NOT k.condeferrable AND n.nspname = 'public'
            AND cl.oid <> pl.oid",
    )
    .fetch_all(&mut *conn)
    .await?;
    let order = parents_first(rows.keys().cloned().collect(), &edges);
    Ok(order
        .into_iter()
        .map(|t| Plan {
            cols: cols[&t].clone(),
            rows: rows[&t].clone(),
            table: t,
        })
        .collect())
}

/// Tables ordered so each comes after the tables it refers to (`edges`: child, parent);
/// alphabetical among equals. A cycle keeps its tables alphabetical at the end.
pub fn parents_first(tables: BTreeSet<String>, edges: &[(String, String)]) -> Vec<String> {
    let mut needs: BTreeMap<&str, BTreeSet<&str>> = tables
        .iter()
        .map(|t| (t.as_str(), BTreeSet::new()))
        .collect();
    for (child, parent) in edges {
        if tables.contains(parent)
            && let Some(n) = needs.get_mut(child.as_str())
        {
            n.insert(parent.as_str());
        }
    }
    let mut out: Vec<String> = Vec::with_capacity(tables.len());
    let mut done: BTreeSet<&str> = BTreeSet::new();
    loop {
        let ready: Vec<&str> = needs
            .iter()
            .filter(|(t, n)| !done.contains(*t) && n.iter().all(|p| done.contains(p)))
            .map(|(t, _)| *t)
            .collect();
        if ready.is_empty() {
            break;
        }
        for t in ready {
            done.insert(t);
            out.push(t.to_owned());
        }
    }
    for t in &tables {
        if !done.contains(t.as_str()) {
            out.push(t.clone());
        }
    }
    out
}

/// Writes `site`'s rows of every table to `path` as `COPY … FROM stdin;` blocks. Returns the
/// schema version.
pub async fn dump(db: &PgPool, site: Uuid, path: &Path) -> anyhow::Result<i64> {
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let version = schema_version(&mut tx).await?;
    let tables = tables(&mut tx, site).await?;
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    writeln!(
        f,
        "-- Baseline backup, schema version {version}. The data section of a pg_dump: load it with\n-- psql into a database migrated to the same version.\n\nSET client_encoding = 'UTF8';\n"
    )?;
    for p in &tables {
        let cols = p
            .cols
            .iter()
            .map(|c| quote(c))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(f, "COPY public.{} ({cols}) FROM stdin;", quote(&p.table))?;
        let mut rows = tx
            .copy_out_raw(&format!(
                "COPY (SELECT {cols} FROM public.{} WHERE {}) TO STDOUT",
                quote(&p.table),
                p.rows
            ))
            .await?;
        while let Some(chunk) = rows.next().await {
            f.write_all(&chunk?)?;
        }
        drop(rows);
        f.write_all(b"\\.\n\n")?;
    }
    f.flush()?;
    tx.commit().await?;
    Ok(version)
}

/// Every media key `site`'s library uses: originals and ready copies.
async fn media_keys(db: &PgPool, site: Uuid) -> sqlx::Result<Vec<String>> {
    let sql = format!(
        "SELECT {} FROM media WHERE site_id = $1 ORDER BY id",
        crate::media::COLUMNS
    );
    let rows: Vec<crate::media::Media> = sqlx::query_as(&sql).bind(site).fetch_all(db).await?;
    let mut keys = BTreeSet::new();
    for m in rows {
        keys.insert(m.key());
        for d in m.ready() {
            keys.insert(d.key);
        }
    }
    Ok(keys.into_iter().collect())
}

/// A scratch folder for one backup or restore, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new(what: &str) -> std::io::Result<Self> {
        let p = std::env::temp_dir().join(format!("baseline-{what}-{}", Uuid::now_v7().simple()));
        std::fs::create_dir_all(&p)?;
        Ok(Scratch(p))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Makes the archive for backup `id` and keeps it. Returns (store key, bytes, schema version).
async fn build(db: &PgPool, id: Uuid, site_id: Uuid) -> anyhow::Result<(String, i64, i64)> {
    let scratch = Scratch::new("backup")?;
    let data = scratch.0.join("data.sql");
    let version = dump(db, site_id, &data).await?;
    let archive = scratch.0.join("backup.tar.gz");
    let site: String = sqlx::query_scalar("SELECT name FROM site WHERE id = $1")
        .bind(site_id)
        .fetch_optional(db)
        .await?
        .unwrap_or_default();
    let mut w = tar::Writer::new(std::io::BufWriter::new(std::fs::File::create(&archive)?));
    let manifest = json!({"id": id, "schema_version": version, "made_at": Utc::now(), "site": site,
                          "site_id": site_id,
                          "format": "baseline-backup-1"});
    w.add(
        "manifest.json",
        serde_json::to_vec_pretty(&manifest)?.as_slice(),
    )?;
    let size = std::fs::metadata(&data)?.len();
    w.add_reader("data.sql", size, std::fs::File::open(&data)?)?;
    let media = crate::media::store();
    for key in media_keys(db, site_id).await? {
        if let Some(bytes) = media.get(&key).await? {
            w.add(&format!("media/{key}"), &bytes)?;
        }
    }
    w.finish()?.flush()?;
    let bytes = std::fs::metadata(&archive)?.len() as i64;
    let key = key_of(id);
    store().put_file(&key, &archive).await?;
    Ok((key, bytes, version))
}

/// The `backups.run` job: makes the backup, and records how it went (no retry).
pub async fn run(db: &PgPool, id: Uuid) -> anyhow::Result<()> {
    let running: Option<(String, Uuid)> =
        sqlx::query_as("SELECT status, site_id FROM backup WHERE id = $1")
            .bind(id)
            .fetch_optional(db)
            .await?;
    let Some(("running", site)) = running.as_ref().map(|(s, site)| (s.as_str(), *site)) else {
        return Ok(());
    };
    match build(db, id, site).await {
        Ok((key, bytes, version)) => {
            sqlx::query(
                "UPDATE backup SET status = 'complete', store_key = $2, bytes = $3,
                        schema_version = $4, finished_at = now() WHERE id = $1",
            )
            .bind(id)
            .bind(&key)
            .bind(bytes)
            .bind(version)
            .execute(db)
            .await?;
            crate::checks::activity::log(
                db,
                crate::checks::activity::Level::Info,
                "Backups",
                &format!(
                    "Backup made: {} in {}.",
                    crate::media::human_size(bytes),
                    store().describe()
                ),
            )
            .await;
        }
        Err(e) => {
            let words = failure_words(&e);
            sqlx::query(
                "UPDATE backup SET status = 'failed', error = $2, finished_at = now() WHERE id = $1",
            )
            .bind(id)
            .bind(&words)
            .execute(db)
            .await?;
            crate::checks::activity::log(
                db,
                crate::checks::activity::Level::Failed,
                "Backups",
                &format!("Backup failed: {e}"),
            )
            .await;
        }
    }
    Ok(())
}

/// Short words for a failed backup ("disk full").
fn failure_words(e: &anyhow::Error) -> String {
    let s = e.to_string().to_lowercase();
    if s.contains("no space") || s.contains("disk full") || s.contains("quota") {
        "disk full".into()
    } else if s.contains("s3") || s.contains("bucket") {
        "could not reach the store".into()
    } else if s.contains("permission denied") {
        "no permission to write".into()
    } else {
        "something went wrong".into()
    }
}

// ---- Restore ---------------------------------------------------------------------------------

/// Starts restoring backup `id` in the background, once the site's name was typed.
pub async fn start_restore(db: &PgPool, site: Uuid, id: Uuid, by: Uuid) -> sqlx::Result<()> {
    jobs::enqueue(
        db,
        Job::new(RESTORE_JOB, json!({"id": id, "by": by}))
            .attempts(1)
            .dedupe(RESTORE_JOB)
            .site(Some(site)),
    )
    .await?;
    Ok(())
}

/// A `COPY public."t" ("a", "b") FROM stdin;` line made by [`dump`]: the table, if it is one.
fn copy_table(line: &str) -> Option<&str> {
    let rest = line.strip_prefix("COPY public.\"")?;
    let (table, rest) = rest.split_once('"')?;
    let cols = rest.strip_prefix(" (")?.strip_suffix(") FROM stdin;")?;
    let ident = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_')
    };
    let cols_ok = cols.split(", ").all(|c| {
        c.strip_prefix('"')
            .and_then(|c| c.strip_suffix('"'))
            .is_some_and(ident)
    });
    (ident(table) && cols_ok).then_some(table)
}

/// Replaces `site`'s rows in every table with those in `data` (a [`dump`] of it), in one
/// transaction. Other sites' rows and the install's are not touched: the site's rows are
/// deleted (children first) and the backup's rows go in through a scratch table, keeping only
/// rows that are the site's (a backup of another site, or an altered one, is refused).
pub async fn load(db: &PgPool, site: Uuid, data: &Path) -> anyhow::Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query("SET CONSTRAINTS ALL DEFERRED")
        .execute(&mut *tx)
        .await?;
    let tables = tables(&mut tx, site).await?;
    let names: BTreeSet<String> = tables.iter().map(|p| p.table.clone()).collect();
    let plans: BTreeMap<String, Plan> = tables
        .iter()
        .map(|p| (p.table.clone(), p.clone()))
        .collect();
    for t in &names {
        sqlx::query(&format!(
            "ALTER TABLE public.{} DISABLE TRIGGER USER",
            quote(t)
        ))
        .execute(&mut *tx)
        .await?;
    }
    for p in tables.iter().rev() {
        sqlx::query(&format!(
            "DELETE FROM public.{} WHERE {}",
            quote(&p.table),
            p.rows
        ))
        .execute(&mut *tx)
        .await?;
    }
    let mut r = std::io::BufReader::new(std::fs::File::open(data)?);
    let mut line = Vec::new();
    loop {
        line.clear();
        if r.read_until(b'\n', &mut line)? == 0 {
            break;
        }
        let text = String::from_utf8_lossy(&line).into_owned();
        let Some(table) = copy_table(text.trim_end()).map(str::to_owned) else {
            continue;
        };
        anyhow::ensure!(
            names.contains(&table),
            "the backup has a table this site does not: {table}"
        );
        let plan = &plans[&table];
        let cols = plan
            .cols
            .iter()
            .map(|c| quote(c))
            .collect::<Vec<_>>()
            .join(", ");
        sqlx::query(&format!(
            "CREATE TEMP TABLE restore_rows (LIKE public.{}) ON COMMIT DROP",
            quote(&table)
        ))
        .execute(&mut *tx)
        .await?;
        let stmt = format!(
            "COPY restore_rows {} FROM STDIN",
            text.trim_end()
                .trim_end_matches(" FROM stdin;")
                .split_once(" (")
                .map(|(_, c)| format!("({c}"))
                .unwrap_or_default()
        );
        let mut copy = tx.copy_in_raw(&stmt).await?;
        let mut buf: Vec<u8> = Vec::with_capacity(1 << 20);
        loop {
            line.clear();
            anyhow::ensure!(
                r.read_until(b'\n', &mut line)? > 0,
                "the backup ends inside {table}"
            );
            if line == b"\\.\n" {
                break;
            }
            buf.extend_from_slice(&line);
            if buf.len() >= 1 << 20 {
                copy.send(buf.as_slice()).await?;
                buf.clear();
            }
        }
        if !buf.is_empty() {
            copy.send(buf.as_slice()).await?;
        }
        let sent = copy.finish().await?;
        let kept = sqlx::query(&format!(
            "INSERT INTO public.{} ({cols}) OVERRIDING SYSTEM VALUE SELECT {cols} FROM restore_rows WHERE {}",
            quote(&table),
            plan.rows
        ))
        .execute(&mut *tx)
        .await?
        .rows_affected();
        anyhow::ensure!(
            kept == sent,
            "the backup has rows of {table} that are not this site's: nothing was restored"
        );
        sqlx::query("DROP TABLE restore_rows")
            .execute(&mut *tx)
            .await?;
    }
    // Check the deferred keys now, so the triggers can be turned back on.
    sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
        .execute(&mut *tx)
        .await?;
    for t in &names {
        sqlx::query(&format!(
            "ALTER TABLE public.{} ENABLE TRIGGER USER",
            quote(t)
        ))
        .execute(&mut *tx)
        .await?;
    }
    // Sequences past the restored ids.
    let seqs: Vec<(String, String, String)> = sqlx::query_as(
        "SELECT s.relname::text, t.relname::text, a.attname::text FROM pg_class s
           JOIN pg_depend d ON d.objid = s.oid AND d.deptype IN ('a', 'i')
           JOIN pg_class t ON t.oid = d.refobjid
           JOIN pg_attribute a ON a.attrelid = t.oid AND a.attnum = d.refobjsubid
           JOIN pg_namespace n ON n.oid = s.relnamespace
          WHERE s.relkind = 'S' AND n.nspname = 'public'",
    )
    .fetch_all(&mut *tx)
    .await?;
    for (seq, table, col) in seqs {
        if names.contains(&table) {
            sqlx::query(&format!(
                "SELECT setval('public.{}', coalesce((SELECT max({}) FROM public.{}), 0) + 1, false)",
                quote(&seq).replace('\'', "''"),
                quote(&col),
                quote(&table)
            ))
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await?;
    Ok(())
}

/// The `backups.restore` job.
pub async fn restore(db: &PgPool, id: Uuid, by: Uuid) -> anyhow::Result<()> {
    let site = crate::sites::id(db).await?;
    let row: Option<(String, String, i64)> = sqlx::query_as(
        "SELECT status, store_key, schema_version FROM backup WHERE id = $1 AND site_id = $2",
    )
    .bind(id)
    .bind(site)
    .fetch_optional(db)
    .await?;
    let Some((status, key, version)) = row else {
        anyhow::bail!("there is no such backup");
    };
    anyhow::ensure!(
        status == "complete",
        "only a complete backup can be restored"
    );
    let mut c = db.acquire().await?;
    let now = schema_version(&mut c).await?;
    drop(c);
    anyhow::ensure!(
        now == version,
        "the backup was made by another version of Baseline (schema {version}, this site {now})"
    );
    let scratch = Scratch::new("restore")?;
    let archive = scratch.0.join("backup.tar.gz");
    store().get_file(&key, &archive).await?;
    let data = scratch.0.join("data.sql");
    let mut found = false;
    {
        let media = crate::media::store();
        let mut r = tar::Reader::new(std::io::BufReader::new(std::fs::File::open(&archive)?));
        while let Some((name, _)) = r.next_entry()? {
            if name == "data.sql" {
                r.copy_to(&mut std::fs::File::create(&data)?)?;
                found = true;
            } else if let Some(key) = name.strip_prefix("media/") {
                let bytes = r.read_all()?;
                if crate::media::keys::valid(key) && !media.exists(key).await? {
                    media
                        .put(key, bytes.into(), "application/octet-stream")
                        .await?;
                }
            }
        }
    }
    anyhow::ensure!(found, "the backup has no data.sql");
    load(db, site, &data).await?;
    crate::configsync::after_change(db).await;
    crate::checks::activity::log(
        db,
        crate::checks::activity::Level::Warning,
        "Backups",
        &format!("The site was restored from the backup of {id} (started by {by})."),
    )
    .await;
    Ok(())
}

/// Deletes `site`'s backup files from the store and their rows (when the site is removed).
pub async fn forget_site(db: &PgPool, site: Uuid) -> anyhow::Result<()> {
    let keys: Vec<String> =
        sqlx::query_scalar("SELECT store_key FROM backup WHERE site_id = $1 AND store_key <> ''")
            .bind(site)
            .fetch_all(db)
            .await?;
    let st = store();
    for key in keys {
        st.delete(&key).await?;
    }
    sqlx::query("DELETE FROM backup WHERE site_id = $1")
        .bind(site)
        .execute(db)
        .await?;
    Ok(())
}

// ---- The schedule ----------------------------------------------------------------------------

/// Whether a scheduled backup is due at `now`, given the last one (or when the site was made).
pub fn due(schedule: &str, last: Option<DateTime<Utc>>, now: DateTime<Utc>) -> bool {
    use crate::checks::{When, due as at};
    match schedule {
        "daily" => at(When::Daily(2, 0), last, now),
        "twice_daily" => at(When::Daily(2, 0), last, now) || at(When::Daily(14, 0), last, now),
        "weekly" => {
            at(When::Daily(2, 0), last, now)
                && last.is_none_or(|l| now - l >= chrono::Duration::hours(156))
        }
        _ => false,
    }
}

/// The `backups.tick` job: starts the scheduled backup when due, and removes old ones.
pub async fn tick(db: &PgPool) -> anyhow::Result<()> {
    // Runs once per site, in its scope (`checks::TASKS`).
    let site = crate::sites::id(db).await?;
    let s: Schedule = store::get(db).await;
    let last: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT coalesce((SELECT max(started_at) FROM backup WHERE reason = 'scheduled' AND site_id = $1),
                         (SELECT created_at FROM site WHERE id = $1))",
    )
    .bind(site)
    .fetch_one(db)
    .await?;
    if due(&s.schedule, last, Utc::now()) {
        start(db, site, "scheduled", None).await?;
    }
    let old: Vec<(Uuid, String)> = sqlx::query_as(
        "SELECT id, store_key FROM backup
          WHERE site_id = $2 AND started_at < now() - make_interval(days => $1)
            AND status <> 'running'
            AND id IS DISTINCT FROM (SELECT id FROM backup WHERE status = 'complete' AND site_id = $2
                                      ORDER BY started_at DESC LIMIT 1)",
    )
    .bind(s.keep_days.clamp(1, 3650) as i32)
    .bind(site)
    .fetch_all(db)
    .await?;
    let st = store();
    for (id, key) in old {
        if !key.is_empty() {
            st.delete(&key).await?;
        }
        sqlx::query("DELETE FROM backup WHERE id = $1")
            .bind(id)
            .execute(db)
            .await?;
    }
    Ok(())
}

// ---- Environments ----------------------------------------------------------------------------

/// A copy of this site to push to.
#[derive(Clone, Debug, sqlx::FromRow)]
pub struct Environment {
    pub name: String,
    pub url: String,
    pub has_token: bool,
    pub last_copied_at: Option<DateTime<Utc>>,
    pub last_status: String,
    pub last_error: String,
}

pub async fn environments(db: &PgPool, site: Uuid) -> sqlx::Result<Vec<Environment>> {
    crate::timing::db(
        sqlx::query_as(
            "SELECT name, url, token_enc IS NOT NULL AS has_token, last_copied_at, last_status, last_error
               FROM environment WHERE site_id = $1 ORDER BY name",
        )
        .bind(site)
        .fetch_all(db),
    )
    .await
}

/// A target address: `https://…` (or `http://` for this machine), without a path.
pub fn clean_url(url: &str) -> Option<String> {
    let u = url::Url::parse(url.trim()).ok()?;
    let local = matches!(u.host_str(), Some("localhost" | "127.0.0.1"));
    if !(u.scheme() == "https" || (u.scheme() == "http" && local)) || u.host_str().is_none() {
        return None;
    }
    Some(u.origin().ascii_serialization())
}

/// Sets an environment's address and (when given) its token.
pub async fn set_environment(
    db: &PgPool,
    site: Uuid,
    secret_key: Option<[u8; 32]>,
    name: &str,
    url: &str,
    token: Option<&str>,
) -> Result<(), String> {
    let url = clean_url(url).ok_or_else(|| {
        "Enter the environment's address, like https://staging.example.org.".to_string()
    })?;
    let token_enc = match token.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => {
            let key = secret_key.ok_or_else(|| {
                "Set BASELINE_SECRET_KEY on this server to keep a token.".to_string()
            })?;
            Some(crate::auth::crypto::SecretBox::new(&key).encrypt(t.as_bytes()))
        }
        None => None,
    };
    sqlx::query(
        "INSERT INTO environment (name, url, token_enc, site_id) VALUES ($1, $2, $3, $4)
         ON CONFLICT (site_id, name) DO UPDATE SET url = excluded.url,
            token_enc = coalesce(excluded.token_enc, environment.token_enc), updated_at = now()",
    )
    .bind(name)
    .bind(url)
    .bind(token_enc)
    .bind(site)
    .execute(db)
    .await
    .map_err(|e| e.to_string())?;
    Ok(())
}

/// Starts copying to `name` in the background.
pub async fn start_copy(db: &PgPool, site: Uuid, name: &str, content: bool) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    sqlx::query(
        "UPDATE environment SET last_status = 'running', last_error = '' WHERE name = $1 AND site_id = $2",
    )
    .bind(name)
    .bind(site)
        .execute(&mut *tx)
        .await?;
    jobs::enqueue(
        &mut *tx,
        Job::new(COPY_JOB, json!({"name": name, "content": content}))
            .attempts(1)
            .dedupe(format!("{COPY_JOB}:{name}"))
            .site(Some(site)),
    )
    .await?;
    tx.commit().await
}

async fn push(
    http: &reqwest::Client,
    url: &str,
    token: &str,
    body: &Value,
) -> anyhow::Result<Value> {
    let res = http
        .post(format!("{url}/api/v1/config/import"))
        .bearer_auth(token)
        .json(body)
        .send()
        .await?;
    let status = res.status();
    let v: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let msg = v
            .get("message")
            .or_else(|| v.get("title"))
            .and_then(Value::as_str)
            .unwrap_or("no reason given");
        anyhow::bail!("the environment answered {status}: {msg}");
    }
    Ok(v)
}

async fn copy_to(
    db: &PgPool,
    site: Uuid,
    secret_key: Option<[u8; 32]>,
    name: &str,
    content: bool,
) -> anyhow::Result<usize> {
    let (url, token_enc): (String, Option<Vec<u8>>) =
        sqlx::query_as("SELECT url, token_enc FROM environment WHERE name = $1 AND site_id = $2")
            .bind(name)
            .bind(site)
            .fetch_one(db)
            .await?;
    let key = secret_key.ok_or_else(|| anyhow::anyhow!("BASELINE_SECRET_KEY is not set"))?;
    let token_enc = token_enc.ok_or_else(|| anyhow::anyhow!("no token is set"))?;
    let token = String::from_utf8(crate::auth::crypto::SecretBox::new(&key).decrypt(&token_enc)?)?;
    // To the address an administrator set, and nowhere it redirects to: the request carries
    // the site's configuration and content (`crate::net`).
    let guard = crate::net::Guard::inside();
    guard
        .check_str(&url)
        .map_err(|why| anyhow::anyhow!("{why}"))?;
    let http = guard.client_without_redirects(
        reqwest::Client::builder().timeout(std::time::Duration::from_secs(300)),
    )?;
    let mut c = db.acquire().await?;
    let files = crate::configsync::files_of(&crate::configsync::snapshot(&mut c, site).await?)?;
    drop(c);
    push(&http, &url, &token, &json!({"files": files})).await?;
    let mut sent = 0;
    if content {
        let mut after = None;
        loop {
            let batch = crate::configsync::content::export(db, site, after).await?;
            let Some(last) = batch.last() else { break };
            after = last
                .get("id")
                .and_then(Value::as_str)
                .and_then(|s| s.parse().ok());
            sent += batch.len();
            push(&http, &url, &token, &json!({"content": batch})).await?;
        }
    }
    Ok(sent)
}

/// The `environments.copy` job.
pub async fn copy(
    db: &PgPool,
    secret_key: Option<[u8; 32]>,
    name: &str,
    content: bool,
) -> anyhow::Result<()> {
    // Runs in the scope of the site that started it.
    let site = crate::sites::id(db).await?;
    match copy_to(db, site, secret_key, name, content).await {
        Ok(n) => {
            sqlx::query(
                "UPDATE environment SET last_status = 'complete', last_error = '', last_copied_at = now()
                  WHERE name = $1 AND site_id = $2",
            )
            .bind(name)
            .bind(site)
            .execute(db)
            .await?;
            crate::checks::activity::log(
                db,
                crate::checks::activity::Level::Info,
                "Environments",
                &format!("Copied the configuration and {n} pages to {name}."),
            )
            .await;
        }
        Err(e) => {
            sqlx::query(
                "UPDATE environment SET last_status = 'failed', last_error = $2
                  WHERE name = $1 AND site_id = $3",
            )
            .bind(name)
            .bind(e.to_string())
            .bind(site)
            .execute(db)
            .await?;
            crate::checks::activity::log(
                db,
                crate::checks::activity::Level::Failed,
                "Environments",
                &format!("Copy to {name} failed: {e}"),
            )
            .await;
        }
    }
    Ok(())
}

/// The job handlers.
pub fn handlers(h: Handlers, secret_key: Option<[u8; 32]>) -> Handlers {
    let id = |p: &Value, k: &str| -> anyhow::Result<Uuid> {
        p.get(k)
            .and_then(Value::as_str)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| anyhow::anyhow!("payload has no {k}"))
    };
    h.on(RUN_JOB, move |db, p| {
        Box::pin(async move { run(&db, id(&p, "id")?).await })
    })
    .on(RESTORE_JOB, move |db, p| {
        Box::pin(async move { restore(&db, id(&p, "id")?, id(&p, "by")?).await })
    })
    .on(TICK_JOB, |db, _| Box::pin(async move { tick(&db).await }))
    .on(COPY_JOB, move |db, p| {
        Box::pin(async move {
            let name = p.get("name").and_then(Value::as_str).unwrap_or("staging");
            let content = p.get("content").and_then(Value::as_bool).unwrap_or(true);
            copy(&db, secret_key, name, content).await
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parents_come_first() {
        let t: BTreeSet<String> = ["a", "b", "c", "d"].iter().map(|s| s.to_string()).collect();
        let e = vec![
            ("a".to_string(), "c".to_string()),
            ("c".to_string(), "d".to_string()),
            ("b".to_string(), "zzz_not_backed_up".to_string()),
        ];
        assert_eq!(parents_first(t, &e), vec!["b", "d", "c", "a"]);
    }

    #[test]
    fn only_our_copy_lines_are_loaded() {
        assert_eq!(
            copy_table("COPY public.\"role\" (\"id\", \"slug\") FROM stdin;"),
            Some("role")
        );
        assert_eq!(
            copy_table("COPY public.\"role\" (\"id\"); DROP TABLE x; --\") FROM stdin;"),
            None
        );
        assert_eq!(copy_table("SET client_encoding = 'UTF8';"), None);
    }

    #[test]
    fn schedules() {
        let now = DateTime::parse_from_rfc3339("2026-12-06T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        assert!(!due("off", None, now));
        assert!(due("daily", Some(now - chrono::Duration::days(2)), now));
        assert!(!due("daily", Some(now - chrono::Duration::minutes(5)), now));
        assert!(!due("weekly", Some(now - chrono::Duration::days(2)), now));
        assert!(due("weekly", Some(now - chrono::Duration::days(8)), now));
    }

    #[test]
    fn environment_addresses() {
        assert_eq!(
            clean_url("https://staging.example.org/admin/x").as_deref(),
            Some("https://staging.example.org")
        );
        assert_eq!(
            clean_url("http://127.0.0.1:18606").as_deref(),
            Some("http://127.0.0.1:18606")
        );
        assert_eq!(clean_url("http://staging.example.org"), None);
        assert_eq!(clean_url("ftp://x"), None);
    }
}
