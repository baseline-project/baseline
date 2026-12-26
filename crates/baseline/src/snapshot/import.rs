//! `snapshot import`, `snapshot verify` and `snapshot rollback`: the public side.
//!
//! The import only ever holds the writer role (`live::Target::url`). In order:
//!
//! 1. the signature, against the pinned public key; then the format and schema;
//! 2. the sequence: any snapshot at or below the one the live database holds is refused, and a
//!    delta's base must be exactly that sequence ("needs a full snapshot" otherwise);
//! 3. every part's SHA-256, before anything is written;
//! 4. the media files, into the store (content-addressed: a file is never replaced by another);
//! 5. a delta: one transaction on the live database ([`apply`]). A full snapshot: the standby
//!    database is emptied, brought to this build's schema, loaded in one transaction,
//!    smoke-checked (the home page, the sitemap, one search) and only then made live.
//!
//! [`apply`] recomputes the content checksum before it commits, and rolls everything back on a
//! mismatch.
use super::format::{self, Kind, Manifest, Opened};
use super::live::{self, Live, Target};
use super::tables::{self, Phase, Projection, Prune, Row, Side, TABLES, Table};
use super::{Error, Result};
use crate::media::store::Store;
use baseline_ext::signing::PublicKey;
use sqlx::postgres::{PgConnectOptions, PgPoolOptions};
use sqlx::{Acquire, PgConnection, PgPool, Postgres, Transaction};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;
use std::str::FromStr;
use uuid::Uuid;

#[derive(Clone, Debug, Default)]
pub struct Options {
    /// Draw every live page into the page store while the import's transaction is open, so the
    /// read-only server answers from it.
    pub warm: bool,
    /// Tests: fail on purpose at this point of [`apply`] ("items", "checksum").
    #[doc(hidden)]
    pub fail_at: Option<&'static str>,
}

#[derive(Debug)]
pub struct Imported {
    pub kind: Kind,
    pub sequence: i64,
    pub checksum: String,
    pub database: String,
    pub items: usize,
    pub removed: usize,
    pub files: usize,
    pub pages: usize,
    /// Not refused, but to be fixed: the serving role can reach databases besides the two.
    pub warnings: Vec<String>,
}

/// Imports the snapshot at `path` into `target`. One import or rollback at a time.
pub async fn import(
    path: &Path,
    key: &PublicKey,
    target: &Target,
    store: &dyn Store,
    opts: &Options,
) -> Result<Imported> {
    let lock = Lock::take(target).await?;
    let res = import_locked(path, key, target, store, opts).await;
    lock.release().await;
    let mut imported = res?;
    imported.warnings = reach_warnings(target, &imported.database).await;
    for w in &imported.warnings {
        tracing::warn!("snapshot import: {w}");
    }
    Ok(imported)
}

/// The serving role's reach beyond blue and green, the finding `baseline-public check` refuses
/// on: only a warning here, since refusing would hold back every takedown (RT-PUB-14).
async fn reach_warnings(target: &Target, database: &str) -> Vec<String> {
    let Some(role) = target.read_role.as_deref() else {
        return Vec::new();
    };
    let Ok(url) = target.url_for(database) else {
        return Vec::new();
    };
    let Ok(db) = connect(&url).await else {
        return Vec::new();
    };
    let found = super::roles::reach(&db, role, &target.databases).await;
    db.close().await;
    match found {
        Ok(f) => f.into_iter().collect(),
        Err(e) => vec![format!(
            "could not check which databases {role} may connect to: {e}"
        )],
    }
}

async fn import_locked(
    path: &Path,
    key: &PublicKey,
    target: &Target,
    store: &dyn Store,
    opts: &Options,
) -> Result<Imported> {
    let opened = Opened::open(path)?;
    let m = opened.verify(key)?;
    let have = super::schema_version();
    if m.schema != have {
        return Err(Error::Schema {
            have,
            got: m.schema,
        });
    }
    opened.check_parts(&m)?;
    let current = live::read(&target.state_dir)?;
    // The live database's own record, not the file's, decides what it holds.
    let held = match &current {
        Some(l) => {
            let db = connect(&target.url_for(&l.live)?).await?;
            let s = state(&db).await?;
            db.close().await;
            s
        }
        None => None,
    };
    if let Some(h) = &held {
        if h.site != m.site {
            return Err(Error::OtherSite {
                have: h.site,
                got: m.site,
            });
        }
        if m.sequence <= h.sequence {
            return Err(Error::Replay {
                have: h.sequence,
                got: m.sequence,
            });
        }
    }
    if m.kind == Kind::Delta {
        let Some(h) = &held else {
            return Err(Error::NeedsFull(
                "this site has no snapshot yet to apply a delta to".into(),
            ));
        };
        if m.base != Some(h.sequence) {
            return Err(Error::NeedsFull(format!(
                "the delta goes from sequence {}, this site is at {}",
                m.base.map_or_else(|| "?".into(), |b| b.to_string()),
                h.sequence
            )));
        }
    }
    let site_rows = format::decode_rows(&opened.read(&m, format::SITE_PART)?)?;
    let item_rows = format::decode_rows(&opened.read(&m, format::ITEMS_PART)?)?;
    let removals = format::decode_ids(&opened.read(&m, format::REMOVALS_PART)?)?;
    for p in &m.parts {
        if let Some(key) = p.name.strip_prefix(format::FILES)
            && !crate::media::keys::valid(key)
        {
            return Err(Error::Invalid(format!("bad media key {key:?}")));
        }
    }
    // Files go into the store first (the database rows point at them). Those this import added
    // are taken out again if it is refused (RT-PUB-13); the public server serves only files the
    // live database refers to in any case (RT-PUB-2).
    let mut files = 0;
    let mut added = Vec::new();
    let res = async {
        for p in &m.parts {
            if let Some(key) = p.name.strip_prefix(format::FILES) {
                if !store.exists(key).await? {
                    let bytes = opened.read(&m, &p.name)?;
                    store
                        .put(key, bytes.into(), "application/octet-stream")
                        .await?;
                    added.push(key.to_owned());
                }
                files += 1;
            }
        }
        let rows: Vec<Row> = site_rows.into_iter().chain(item_rows).collect();
        apply_to(target, store, opts, &m, current, rows, &removals, files).await
    }
    .await;
    if res.is_err() && !added.is_empty() {
        let l = live::read(&target.state_dir).ok().flatten();
        let dbs: Vec<String> = l
            .iter()
            .flat_map(|l| std::iter::once(l.live.clone()).chain(l.previous.clone()))
            .collect();
        prune_unused(target, &dbs, store, added).await;
    }
    res
}

#[allow(clippy::too_many_arguments)]
async fn apply_to(
    target: &Target,
    store: &dyn Store,
    opts: &Options,
    m: &Manifest,
    current: Option<Live>,
    rows: Vec<Row>,
    removals: &[Uuid],
    files: usize,
) -> Result<Imported> {
    let m = m.clone();
    match m.kind {
        Kind::Delta => {
            let l = current.expect("checked above");
            let db = connect(&target.url_for(&l.live)?).await?;
            let res = load(&db, &m, rows, removals, store, opts).await;
            db.close().await;
            let (applied, gone) = res?;
            let mut l = l;
            l.sequence = m.sequence;
            l.checksum = m.checksum.clone();
            l.changed_at = chrono::Utc::now();
            live::write(&target.state_dir, &l)?;
            let dbs: Vec<String> = std::iter::once(l.live.clone())
                .chain(l.previous.clone())
                .collect();
            prune_unused(target, &dbs, store, gone).await;
            Ok(Imported {
                kind: m.kind,
                sequence: m.sequence,
                checksum: m.checksum,
                database: l.live,
                files,
                ..applied
            })
        }
        Kind::Full => {
            let standby = target.standby(current.as_ref()).to_owned();
            let db = connect(&target.url_for(&standby)?).await?;
            let mut old_files = Vec::new();
            let res = async {
                // Never empty a database something still reads (RT-PUB-1, RT-PUB-15): after the
                // last flip the server moves off it on SIGHUP.
                standby_unused(&db, &standby, target.read_role.as_deref()).await?;
                // Once emptied, the standby is no longer anything to roll back to (RT-PUB-18):
                // if this import stops halfway, `snapshot rollback` has nothing to go to.
                if let Some(c) = current.as_ref().filter(|c| c.previous.is_some()) {
                    live::write(
                        &target.state_dir,
                        &Live {
                            previous: None,
                            ..c.clone()
                        },
                    )?;
                }
                old_files = media_keys_in(&db).await.unwrap_or_default();
                reset(&db).await?;
                let (applied, _) = load(&db, &m, rows, removals, store, opts).await?;
                smoke(&db, m.site).await?;
                grant(&db, target.read_role.as_deref()).await?;
                Ok::<_, Error>(applied)
            }
            .await;
            db.close().await;
            let applied = res?;
            let l = Live {
                live: standby.clone(),
                previous: current.map(|c| c.live),
                site: m.site,
                sequence: m.sequence,
                checksum: m.checksum.clone(),
                changed_at: chrono::Utc::now(),
            };
            live::write(&target.state_dir, &l)?;
            // Files only the replaced snapshot used (RT-PUB-2).
            let dbs: Vec<String> = std::iter::once(l.live.clone())
                .chain(l.previous.clone())
                .collect();
            prune_unused(target, &dbs, store, old_files).await;
            Ok(Imported {
                kind: m.kind,
                sequence: m.sequence,
                checksum: m.checksum,
                database: standby,
                files,
                ..applied
            })
        }
    }
}

/// The import's connections name themselves, so a full import can tell them from a reader.
const APPLICATION: &str = "baseline-snapshot-import";

/// The advisory lock imports and rollbacks take (in the first public database), so that two
/// never run at once: each reads `live.json`, picks the standby and writes `live.json` again.
pub(crate) const LOCK_KEY: i64 = 0x6261_7365_6c69_6e65;

/// The lock, held on a connection of its own for as long as the import or rollback runs.
struct Lock(sqlx::PgConnection);

impl Lock {
    async fn take(target: &Target) -> Result<Lock> {
        let opts = PgConnectOptions::from_str(&target.url_for(&target.databases[0])?)
            .map_err(|e| Error::Config(format!("the database address: {e}")))?
            .application_name(APPLICATION);
        let mut conn = sqlx::ConnectOptions::connect(&opts).await?;
        let got: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
            .bind(LOCK_KEY)
            .fetch_one(&mut conn)
            .await?;
        if !got {
            let _ = sqlx::Connection::close(conn).await;
            return Err(Error::Config(
                "refused: another snapshot import or rollback is running; try again when it is done"
                    .into(),
            ));
        }
        Ok(Lock(conn))
    }

    /// Closing the connection lets the lock go too, so a failed unlock is no matter.
    async fn release(mut self) {
        let _ = sqlx::query("SELECT pg_advisory_unlock($1)")
            .bind(LOCK_KEY)
            .execute(&mut self.0)
            .await;
        let _ = sqlx::Connection::close(self.0).await;
    }
}

/// Refuses unless nothing but this import is connected to `standby`, the database a full
/// snapshot is about to empty. First the serving role's CONNECT on it is taken away, so no new
/// reader can arrive between the check and the reset (the grant comes back when the database is
/// loaded, or at once if it is refused). Then every session on it counts, whoever it belongs to:
/// a role without pg_read_all_stats sees other roles' sessions with most columns empty, but
/// always their database and user (RT-PUB-15).
async fn standby_unused(db: &PgPool, standby: &str, read_role: Option<&str>) -> Result<()> {
    if !live::valid_name(standby) {
        return Err(Error::Config(format!("{standby:?} is not a database name")));
    }
    if let Some(role) = read_role {
        if !live::valid_name(role) {
            return Err(Error::Config(format!("{role:?} is not a role name")));
        }
        let exists: bool =
            sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)")
                .bind(role)
                .fetch_one(db)
                .await?;
        if !exists {
            return Err(refused(
                role,
                standby,
                &[format!("there is no role {role}")],
            ));
        }
        sqlx::raw_sql(&format!(
            "REVOKE CONNECT ON DATABASE {standby} FROM PUBLIC, {role}"
        ))
        .execute(db)
        .await?;
        let can: bool = sqlx::query_scalar("SELECT has_database_privilege($1, $2, 'CONNECT')")
            .bind(role)
            .bind(standby)
            .fetch_one(db)
            .await?;
        if can {
            return Err(Error::Config(format!(
                "refused: {role} can still connect to {standby}, the database this full \
                 snapshot would replace, so it cannot be kept off it while it is loaded. The \
                 import's role must own {standby}, and {role} must not be a superuser"
            )));
        }
        // A connection that passed its CONNECT check just before the revoke shows up in
        // pg_stat_activity a moment later.
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    let readers: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT coalesce(nullif(application_name, ''), usename::text, '?')
           FROM pg_stat_activity
          WHERE datname = $1 AND pid <> pg_backend_pid() AND usesysid IS NOT NULL
            AND NOT (usename = current_user AND application_name IS NOT DISTINCT FROM $2)",
    )
    .bind(standby)
    .bind(APPLICATION)
    .fetch_all(db)
    .await?;
    if readers.is_empty() {
        return Ok(());
    }
    if let Some(role) = read_role {
        sqlx::raw_sql(&format!("GRANT CONNECT ON DATABASE {standby} TO {role}"))
            .execute(db)
            .await?;
    }
    Err(Error::Config(format!(
        "refused: {standby}, the database this full snapshot would replace, is still in use ({}). \
         Send the public server SIGHUP so it moves to the live database, wait for it to let go, \
         and import again",
        readers.join(", ")
    )))
}

pub(crate) async fn connect(url: &str) -> Result<PgPool> {
    let opts = PgConnectOptions::from_str(url)
        .map_err(|e| Error::Config(format!("the database address: {e}")))?
        .application_name(APPLICATION);
    Ok(PgPoolOptions::new()
        .max_connections(4)
        .connect_with(opts)
        .await?)
}

/// What a public database holds.
#[derive(Clone, Debug)]
pub struct Held {
    pub site: Uuid,
    pub sequence: i64,
    pub checksum: String,
    pub kind: String,
}

pub async fn state(db: &PgPool) -> Result<Option<Held>> {
    // A database that was never loaded may not have the table yet.
    let exists: bool =
        sqlx::query_scalar("SELECT to_regclass('public.snapshot_state') IS NOT NULL")
            .fetch_one(db)
            .await?;
    if !exists {
        return Ok(None);
    }
    let rows: Vec<(Uuid, i64, String, String)> =
        sqlx::query_as("SELECT site_id, sequence, checksum, kind FROM snapshot_state")
            .fetch_all(db)
            .await?;
    match rows.as_slice() {
        [] => Ok(None),
        [(site, sequence, checksum, kind)] => Ok(Some(Held {
            site: *site,
            sequence: *sequence,
            checksum: checksum.clone(),
            kind: kind.clone(),
        })),
        _ => Err(Error::Config(
            "this public database holds more than one site; it should hold one".into(),
        )),
    }
}

/// Empties the standby database and brings it to this build's schema.
async fn reset(db: &PgPool) -> Result<()> {
    sqlx::raw_sql("DROP SCHEMA IF EXISTS public CASCADE; CREATE SCHEMA public;")
        .execute(db)
        .await?;
    crate::db::migrate(db)
        .await
        .map_err(|e| Error::Migrate(e.to_string()))?;
    Ok(())
}

/// SELECT on every table for the serving process's role, and nothing else.
async fn grant(db: &PgPool, role: Option<&str>) -> Result<()> {
    let Some(role) = role else {
        return Ok(());
    };
    if !live::valid_name(role) {
        return Err(Error::Config(format!("{role:?} is not a role name")));
    }
    let database: String = sqlx::query_scalar("SELECT current_database()")
        .fetch_one(db)
        .await?;
    if !live::valid_name(&database) {
        return Err(Error::Config(format!(
            "{database:?} is not a database name"
        )));
    }
    // No role yet: the grants below would fail on it; refuse the same way as any other gap.
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)")
            .bind(role)
            .fetch_one(db)
            .await?;
    if !exists {
        return Err(refused(
            role,
            &database,
            &[format!("there is no role {role}")],
        ));
    }
    sqlx::raw_sql(&format!(
        "REVOKE ALL ON DATABASE {database} FROM {role};
         REVOKE CONNECT, TEMPORARY, CREATE ON DATABASE {database} FROM PUBLIC;
         GRANT CONNECT ON DATABASE {database} TO {role};
         REVOKE CREATE ON SCHEMA public FROM PUBLIC;
         REVOKE ALL ON SCHEMA public FROM {role};
         GRANT USAGE ON SCHEMA public TO {role};
         REVOKE ALL ON ALL TABLES IN SCHEMA public FROM {role};
         REVOKE ALL ON ALL SEQUENCES IN SCHEMA public FROM {role};
         GRANT SELECT ON ALL TABLES IN SCHEMA public TO {role};
         GRANT SELECT ON ALL SEQUENCES IN SCHEMA public TO {role};"
    ))
    .execute(db)
    .await?;
    // What the role can do, from the catalogs: anything more than reading stops the flip.
    // Only this database: the role's reach to the server's other databases is the same whichever
    // snapshot is live, and `baseline-public check` refuses on it. Refusing here would hold back
    // every takedown until it is fixed.
    let problems = super::roles::audit(db, role, None).await?;
    if !problems.is_empty() {
        return Err(refused(role, &database, &problems));
    }
    Ok(())
}

fn refused(role: &str, database: &str, problems: &[String]) -> Error {
    Error::Config(format!(
        "refused: the serving role {role} can do more than read {database} ({}). Run \
         deploy/public-readonly-role.sql as a superuser in {database}, then import again",
        problems.join("; ")
    ))
}

/// Applies in one transaction and commits; returns the counts and the media files the
/// database no longer has.
async fn load(
    db: &PgPool,
    m: &Manifest,
    rows: Vec<Row>,
    removals: &[Uuid],
    store: &dyn Store,
    opts: &Options,
) -> Result<(Imported, Vec<String>)> {
    let mut tx = db.begin().await?;
    let out = crate::sites::scope(m.site, apply(&mut tx, m, rows, removals, store, opts)).await?;
    tx.commit().await?;
    Ok(out)
}

/// Writes a snapshot's rows in the caller's transaction (see the module docs). A delta carries
/// whole items: every row of a changed item is replaced, and `removals` are deleted. The site's
/// own tables are always whole and replace what is there. The content checksum is computed
/// again from the database before this returns, and must match the manifest's.
pub async fn apply(
    tx: &mut Transaction<'static, Postgres>,
    m: &Manifest,
    rows: Vec<Row>,
    removals: &[Uuid],
    store: &dyn Store,
    opts: &Options,
) -> Result<(Imported, Vec<String>)> {
    let site = m.site;
    // Nothing the import writes is logged as a publish on this side.
    sqlx::query("SELECT set_config('baseline.snapshot_import', 'on', true)")
        .execute(&mut **tx)
        .await?;
    let mut by: BTreeMap<&'static str, Vec<Row>> = BTreeMap::new();
    for r in rows {
        by.entry(r.table).or_default().push(r);
    }
    let empty = Vec::new();
    let rows_of = |t: &str| by.get(t).unwrap_or(&empty);
    let keys_of = |t: &str| -> Vec<String> { rows_of(t).iter().map(|r| r.key.clone()).collect() };
    let cols = columns(tx).await?;

    // The site row first: on a fresh database its triggers make the defaults the rest replaces.
    upsert(tx, tables::table("site").unwrap(), &cols, rows_of("site")).await?;

    let incoming: Vec<Uuid> = rows_of("content_item")
        .iter()
        .filter_map(|r| r.item)
        .collect();
    let mut gone: Vec<Uuid> = removals.to_vec();
    if m.kind == Kind::Full {
        // Everything the snapshot does not have goes.
        gone = sqlx::query_scalar(
            "SELECT id FROM content_item WHERE site_id = $1 AND NOT (id = ANY ($2))",
        )
        .bind(site)
        .bind(&incoming)
        .fetch_all(&mut **tx)
        .await?;
    }
    let removed = sqlx::query("DELETE FROM content_item WHERE site_id = $1 AND id = ANY ($2)")
        .bind(site)
        .bind(&gone)
        .execute(&mut **tx)
        .await?
        .rows_affected() as usize;

    // Rows the snapshot does not have, children first.
    for t in TABLES.iter().rev() {
        if t.prune == Prune::Early && t.phase != Phase::Site {
            prune(tx, t, site, &keys_of(t.name)).await?;
        }
    }
    // A workflow name the snapshot gives another id is freed.
    sqlx::query(
        "UPDATE workflow t SET name = left(t.name, 40) || ' ' || t.id
          WHERE t.site_id = $1 AND NOT (t.id::text = ANY ($2))",
    )
    .bind(site)
    .bind(keys_of("workflow"))
    .execute(&mut **tx)
    .await?;
    for t in TABLES.iter().filter(|t| t.phase == Phase::Parent) {
        upsert(tx, t, &cols, rows_of(t.name)).await?;
    }

    // Items: every row of each changed item is replaced. Their addresses step aside first, so
    // two pages that swapped addresses do not collide.
    sqlx::query(
        "UPDATE content_item SET path = '/snapshot-' || id WHERE site_id = $1 AND id = ANY ($2)",
    )
    .bind(site)
    .bind(&incoming)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM content_translation WHERE item_id = ANY ($1)")
        .bind(&incoming)
        .execute(&mut **tx)
        .await?;
    upsert(
        tx,
        tables::table("content_item").unwrap(),
        &cols,
        rows_of("content_item"),
    )
    .await?;
    let revs: Vec<Uuid> = rows_of("content_revision")
        .iter()
        .filter_map(|r| Uuid::parse_str(&r.key).ok())
        .collect();
    sqlx::query("DELETE FROM content_revision WHERE item_id = ANY ($1) AND NOT (id = ANY ($2))")
        .bind(&incoming)
        .bind(&revs)
        .execute(&mut **tx)
        .await?;
    sqlx::query("DELETE FROM search_published WHERE item_id = ANY ($1)")
        .bind(&incoming)
        .execute(&mut **tx)
        .await?;
    for name in [
        "content_revision",
        "content_translation",
        "content_translation_revision",
        "search_published",
    ] {
        upsert(tx, tables::table(name).unwrap(), &cols, rows_of(name)).await?;
    }
    if opts.fail_at == Some("items") {
        return Err(Error::Injected("failure injected after the items"));
    }

    for t in TABLES.iter().filter(|t| t.phase == Phase::Dependent) {
        upsert(tx, t, &cols, rows_of(t.name)).await?;
    }
    let mut gone_files = Vec::new();
    for t in TABLES.iter().rev() {
        if t.prune == Prune::Late {
            if t.name == "media" {
                let gone: Vec<String> = sqlx::query_scalar(
                    "DELETE FROM media t WHERE t.site_id = $1 AND NOT (t.id::text = ANY ($2))
                     RETURNING to_jsonb(t)::text",
                )
                .bind(site)
                .bind(keys_of("media"))
                .fetch_all(&mut **tx)
                .await?;
                for g in gone {
                    gone_files.extend(super::export::media_keys(&g));
                }
            } else {
                prune(tx, t, site, &keys_of(t.name)).await?;
            }
        }
    }

    // What pages were drawn from changed; they are drawn again.
    for sql in [
        "DELETE FROM rendered_page WHERE site_id = $1",
        "DELETE FROM not_found_page WHERE site_id = $1",
        "DELETE FROM calendar_file WHERE site_id = $1",
    ] {
        sqlx::query(sql).bind(site).execute(&mut **tx).await?;
    }
    // Keys and the triggers that keep derived tables, now rather than at commit.
    sqlx::query("SET CONSTRAINTS ALL IMMEDIATE")
        .execute(&mut **tx)
        .await?;

    // Every file the site uses is in the store.
    for r in rows_of("media") {
        if let Some(k) = super::export::media_keys(&r.json)
            .into_iter()
            .find(|k| k.starts_with("o/"))
            && !store.exists(&k).await?
        {
            return Err(Error::NeedsFull(format!(
                "media file {k} is not in this side's store"
            )));
        }
    }

    let p = tables::project(tx, site, Side::Public).await?;
    let got = p.checksum();
    if opts.fail_at == Some("checksum") || got != m.checksum {
        return Err(Error::Checksum {
            expected: m.checksum.clone(),
            got: if opts.fail_at == Some("checksum") {
                "(a mismatch injected by a test)".into()
            } else {
                got
            },
        });
    }
    record(tx, m, &p).await?;
    // The sitemap and feed at this snapshot: the public server only reads them.
    crate::routes::feeds::keep(tx, site).await?;
    // Nothing redraws a public box's pages at midnight.
    let pages = if opts.warm {
        crate::theme::alert::NO_MIDNIGHT
            .scope((), warm(tx, site))
            .await?
    } else {
        0
    };
    Ok((
        Imported {
            kind: m.kind,
            sequence: m.sequence,
            checksum: got,
            database: String::new(),
            items: incoming.len(),
            removed,
            files: 0,
            pages,
            warnings: Vec::new(),
        },
        gone_files,
    ))
}

/// Which snapshot the database now holds, and every row's hash for `verify`.
async fn record(
    tx: &mut Transaction<'static, Postgres>,
    m: &Manifest,
    p: &Projection,
) -> Result<()> {
    sqlx::query(
        "INSERT INTO snapshot_state (site_id, sequence, kind, checksum, key_id, applied_at)
         VALUES ($1, $2, $3, $4, $5, now())
         ON CONFLICT (site_id) DO UPDATE SET sequence = excluded.sequence, kind = excluded.kind,
            checksum = excluded.checksum, key_id = excluded.key_id, applied_at = now()",
    )
    .bind(m.site)
    .bind(m.sequence)
    .bind(m.kind.as_str())
    .bind(&m.checksum)
    .bind(&m.key_id)
    .execute(&mut **tx)
    .await?;
    sqlx::query("DELETE FROM snapshot_row WHERE site_id = $1")
        .bind(m.site)
        .execute(&mut **tx)
        .await?;
    let (mut t, mut k, mut h) = (Vec::new(), Vec::new(), Vec::new());
    for ((table, key), hash) in p.hashes() {
        t.push(table);
        k.push(key);
        h.push(hash);
    }
    for start in (0..t.len()).step_by(5000) {
        let end = (start + 5000).min(t.len());
        sqlx::query(
            "INSERT INTO snapshot_row (site_id, tbl, key, hash)
             SELECT $1, * FROM unnest($2::text[], $3::text[], $4::text[])",
        )
        .bind(m.site)
        .bind(&t[start..end])
        .bind(&k[start..end])
        .bind(&h[start..end])
        .execute(&mut **tx)
        .await?;
    }
    Ok(())
}

/// Every live page, drawn into the page store. A page that fails to draw is left to be drawn
/// on request.
async fn warm(tx: &mut Transaction<'static, Postgres>, site: Uuid) -> Result<usize> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM content_item WHERE site_id = $1 AND published_revision_id IS NOT NULL
            AND trashed_at IS NULL ORDER BY path",
    )
    .bind(site)
    .fetch_all(&mut **tx)
    .await?;
    let mut n = 0;
    for id in ids {
        let mut sp = tx.begin().await?;
        match crate::content::render::render_item(&mut sp, id).await {
            Ok(Some(_)) => {
                sp.commit().await?;
                n += 1;
            }
            Ok(None) => sp.rollback().await?,
            Err(e) => {
                tracing::warn!(item = %id, error = %e, "snapshot: page not drawn at import");
                sp.rollback().await?;
            }
        }
    }
    Ok(n)
}

/// Stored columns of the snapshot's tables (generated ones are left out).
async fn columns(conn: &mut PgConnection) -> Result<HashMap<String, Vec<String>>> {
    let names: Vec<String> = TABLES.iter().map(|t| t.name.to_owned()).collect();
    let rows: Vec<(String, Vec<String>)> = sqlx::query_as(
        "SELECT c.relname::text, array_agg(a.attname::text ORDER BY a.attnum)
           FROM pg_class c
           JOIN pg_namespace n ON n.oid = c.relnamespace AND n.nspname = 'public'
           JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
                               AND a.attgenerated = ''
          WHERE c.relkind = 'r' AND c.relname = ANY ($1)
          GROUP BY c.relname",
    )
    .bind(&names)
    .fetch_all(conn)
    .await?;
    Ok(rows.into_iter().collect())
}

fn quote(ident: &str) -> String {
    format!("\"{}\"", ident.replace('"', "\"\""))
}

async fn upsert(
    tx: &mut Transaction<'static, Postgres>,
    t: &Table,
    cols: &HashMap<String, Vec<String>>,
    rows: &[Row],
) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let cs = cols
        .get(t.name)
        .ok_or_else(|| Error::Invalid(format!("this database has no table {}", t.name)))?;
    let list = cs.iter().map(|c| quote(c)).collect::<Vec<_>>().join(", ");
    let action = if t.update {
        let ex = cs
            .iter()
            .map(|c| format!("excluded.{}", quote(c)))
            .collect::<Vec<_>>()
            .join(", ");
        format!("DO UPDATE SET ({list}) = ROW({ex})")
    } else {
        "DO NOTHING".into()
    };
    let sql = format!(
        "INSERT INTO {name} ({list}) SELECT {list} FROM jsonb_populate_recordset(NULL::{name}, $1::jsonb)
         ON CONFLICT {conflict} {action}",
        name = quote(t.name),
        conflict = t.conflict
    );
    for chunk in rows.chunks(1000) {
        let mut json = String::from("[");
        for (i, r) in chunk.iter().enumerate() {
            if i > 0 {
                json.push(',');
            }
            json.push_str(&r.json);
        }
        json.push(']');
        sqlx::query(&sql)
            .bind(json)
            .execute(&mut **tx)
            .await
            .map_err(|e| Error::Invalid(format!("writing {}: {e}", t.name)))?;
    }
    Ok(())
}

async fn prune(
    tx: &mut Transaction<'static, Postgres>,
    t: &Table,
    site: Uuid,
    keep: &[String],
) -> Result<()> {
    sqlx::query(&format!(
        "DELETE FROM {} t WHERE ({}) AND NOT (({}) = ANY ($2))",
        quote(t.name),
        t.scope,
        t.key
    ))
    .bind(site)
    .bind(keep)
    .execute(&mut **tx)
    .await
    .map_err(|e| Error::Invalid(format!("pruning {}: {e}", t.name)))?;
    Ok(())
}

/// The media keys a database's rows refer to; `None` when it cannot be read.
async fn media_keys_in(db: &PgPool) -> Option<Vec<String>> {
    let exists: bool = sqlx::query_scalar("SELECT to_regclass('public.media') IS NOT NULL")
        .fetch_one(db)
        .await
        .ok()?;
    if !exists {
        return Some(Vec::new());
    }
    let rows: Vec<String> = sqlx::query_scalar("SELECT to_jsonb(t)::text FROM media t")
        .fetch_all(db)
        .await
        .ok()?;
    Some(
        rows.iter()
            .flat_map(|r| super::export::media_keys(r))
            .collect(),
    )
}

/// Removes `candidates` from the store unless one of `dbs` (the live and the previous
/// database) still refers to them. Any database it cannot read keeps them all.
async fn prune_unused(target: &Target, dbs: &[String], store: &dyn Store, candidates: Vec<String>) {
    if candidates.is_empty() {
        return;
    }
    let mut used: HashSet<String> = HashSet::new();
    for name in dbs {
        let Ok(url) = target.url_for(name) else {
            return;
        };
        let Ok(db) = connect(&url).await else {
            return;
        };
        let keys = media_keys_in(&db).await;
        db.close().await;
        let Some(keys) = keys else { return };
        used.extend(keys);
    }
    for k in candidates {
        if !used.contains(&k)
            && let Err(e) = store.delete(&k).await
        {
            tracing::warn!(key = %k, error = %e, "snapshot: could not remove a media file");
        }
    }
}

/// The home page draws, the sitemap lists the site, and a search finds a page.
pub async fn smoke(db: &PgPool, site: Uuid) -> Result<()> {
    crate::sites::scope(site, async {
        let mut tx = db.begin().await?;
        let home: Option<Uuid> = sqlx::query_scalar(
            "SELECT id FROM content_item WHERE site_id = $1 AND path = '/'
                AND published_revision_id IS NOT NULL AND trashed_at IS NULL",
        )
        .bind(site)
        .fetch_optional(&mut *tx)
        .await?;
        match home {
            Some(id) => {
                let page = crate::content::render::render_item(&mut tx, id)
                    .await
                    .map_err(|e| Error::Smoke(format!("the home page: {e}")))?;
                if !page.is_some_and(|p| p.html.contains("</html>")) {
                    return Err(Error::Smoke("the home page did not draw".into()));
                }
            }
            None => {
                let redirect: bool = sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM redirect WHERE site_id = $1 AND from_path = '/')",
                )
                .bind(site)
                .fetch_one(&mut *tx)
                .await?;
                if !redirect {
                    return Err(Error::Smoke("the site has no home page at /".into()));
                }
            }
        }
        let live: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM content_item WHERE site_id = $1
                AND published_revision_id IS NOT NULL AND trashed_at IS NULL",
        )
        .bind(site)
        .fetch_one(&mut *tx)
        .await?;
        let map = super::feeds::sitemap(&mut tx, site).await?;
        if !map.contains("<urlset") || (map.matches("<url>").count() as i64) < live {
            return Err(Error::Smoke("the sitemap does not list every page".into()));
        }
        tx.rollback().await?;
        let title: Option<String> = sqlx::query_scalar(
            "SELECT title FROM search_published WHERE site_id = $1 ORDER BY item_id LIMIT 1",
        )
        .bind(site)
        .fetch_optional(db)
        .await?;
        if let Some(title) = title
            && let Some(word) = title
                .split(|c: char| !c.is_alphanumeric())
                .filter(|w| w.chars().count() >= 3)
                .max_by_key(|w| w.chars().count())
        {
            let (_, found) = crate::search::content(
                db,
                &crate::search::ContentQuery {
                    q: word,
                    type_name: None,
                    published_only: true,
                    limit: 5,
                    offset: 0,
                },
            )
            .await?;
            if found < 1 {
                return Err(Error::Smoke(format!("a search for {word:?} found nothing")));
            }
        }
        Ok(())
    })
    .await
}

/// Drift between what the live database holds and what its last snapshot said.
#[derive(Debug, Default)]
pub struct Drift {
    pub site: Option<Uuid>,
    pub sequence: i64,
    pub expected: String,
    pub actual: String,
    /// `table key` of rows that are missing, changed, or there but not in the snapshot.
    pub missing: Vec<String>,
    pub changed: Vec<String>,
    pub extra: Vec<String>,
}

impl Drift {
    pub fn is_clean(&self) -> bool {
        self.expected == self.actual
            && self.missing.is_empty()
            && self.changed.is_empty()
            && self.extra.is_empty()
    }
}

/// `snapshot verify`: the content checksum of the live database, recomputed.
pub async fn verify(db: &PgPool) -> Result<Drift> {
    let held = state(db)
        .await?
        .ok_or_else(|| Error::Config("this database holds no snapshot".into()))?;
    let mut tx = db.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let p = tables::project(&mut tx, held.site, Side::Public).await?;
    let expected: Vec<(String, String, String)> =
        sqlx::query_as("SELECT tbl, key, hash FROM snapshot_row WHERE site_id = $1")
            .bind(held.site)
            .fetch_all(&mut *tx)
            .await?;
    tx.rollback().await?;
    let now = p.hashes();
    let was: BTreeMap<(String, String), String> =
        expected.into_iter().map(|(t, k, h)| ((t, k), h)).collect();
    let mut d = Drift {
        site: Some(held.site),
        sequence: held.sequence,
        expected: held.checksum.clone(),
        actual: p.checksum(),
        ..Drift::default()
    };
    if tables::checksum_of(&was) != held.checksum {
        d.changed
            .push("snapshot_row (the record of the snapshot itself)".into());
    }
    for (k, h) in &was {
        match now.get(k) {
            None => d.missing.push(format!("{} {}", k.0, k.1)),
            Some(h2) if h2 != h => d.changed.push(format!("{} {}", k.0, k.1)),
            _ => {}
        }
    }
    for k in now.keys() {
        if !was.contains_key(k) {
            d.extra.push(format!("{} {}", k.0, k.1));
        }
    }
    Ok(d)
}

/// `snapshot rollback`: the previous database is live again.
pub async fn rollback(target: &Target) -> Result<Live> {
    let lock = Lock::take(target).await?;
    let res = rollback_locked(target).await;
    lock.release().await;
    res
}

async fn rollback_locked(target: &Target) -> Result<Live> {
    let l = live::read(&target.state_dir)?
        .ok_or_else(|| Error::Config("there is no live database yet".into()))?;
    let Some(prev) = l.previous.clone() else {
        return Err(Error::Config(
            "there is no previous database to go back to".into(),
        ));
    };
    // Only to a database that can serve (RT-PUB-18): it holds a whole snapshot of this site, at
    // this build's schema, and the serving role may connect to it and only read it.
    let db = connect(&target.url_for(&prev)?).await?;
    let ok = servable(&db, &prev, l.site, target.read_role.as_deref()).await;
    db.close().await;
    let held = ok.map_err(|why| {
        Error::Config(format!(
            "refused: {prev} cannot be served ({why}); nothing was changed. Import a full \
             snapshot instead"
        ))
    })?;
    let mut l = live::rollback(&target.state_dir)?;
    l.sequence = held.sequence;
    l.checksum = held.checksum;
    live::write(&target.state_dir, &l)?;
    Ok(l)
}

/// What `database` holds, if the public server could serve it; else why not.
async fn servable(
    db: &PgPool,
    database: &str,
    site: Uuid,
    read_role: Option<&str>,
) -> std::result::Result<Held, String> {
    let held = match state(db).await {
        Ok(Some(h)) if h.site == site => h,
        Ok(Some(h)) => return Err(format!("it holds site {}, not {site}", h.site)),
        Ok(None) => return Err("it holds no complete snapshot".into()),
        Err(e) => return Err(e.to_string()),
    };
    let schema: std::result::Result<(Option<bool>, Option<i64>), sqlx::Error> =
        sqlx::query_as("SELECT bool_and(success), max(version) FROM _sqlx_migrations")
            .fetch_one(db)
            .await;
    match schema {
        Ok((Some(true), Some(v))) if v == super::schema_version() => {}
        Ok((_, v)) => {
            return Err(format!(
                "its schema is {}, this build's is {}",
                v.map_or_else(|| "none".into(), |v| v.to_string()),
                super::schema_version()
            ));
        }
        Err(e) => return Err(format!("its schema: {e}")),
    }
    if let Some(role) = read_role {
        let can: bool = sqlx::query_scalar(
            "SELECT coalesce((SELECT has_database_privilege($1, $2, 'CONNECT')
                                FROM pg_roles WHERE rolname = $1), false)",
        )
        .bind(role)
        .bind(database)
        .fetch_one(db)
        .await
        .map_err(|e| e.to_string())?;
        if !can {
            return Err(format!("{role} may not connect to it"));
        }
        let problems = super::roles::audit(db, role, None)
            .await
            .map_err(|e| e.to_string())?;
        if !problems.is_empty() {
            return Err(format!(
                "{role} can do more than read it: {}",
                problems.join("; ")
            ));
        }
    }
    Ok(held)
}
