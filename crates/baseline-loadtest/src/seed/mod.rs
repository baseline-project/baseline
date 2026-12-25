//! The reference-site seed generator: pluggable seeders, a deterministic RNG
//! and batched `COPY`.
//!
//! The reference profile is the site the performance budget is measured
//! against: 10,000 content items, 5,000 media rows and 50 editors. It must
//! seed in under 60s. Forms add 50,000 answers (`forms.rs`); a second language, Spanish, has a
//! third of the published pages translated (`translations.rs`). The sample extension is
//! installed with its pages and a dozen events (`extensions.rs`). Six items give the review
//! queue something real to show (`review.rs`).
//!
//! # Adding a seeder
//!
//! 1. Write a type implementing [`Seeder`] (see `site.rs`): name it after the
//!    table, list the tables it fills (truncated by `--reset`), and stream
//!    rows with [`SeedCx::copy`].
//! 2. Take randomness only from `cx.rng(self.name())` and ids only from
//!    `cx.id(kind, n)`, so the site is identical on every run and machine and
//!    route manifests can use fixed sample ids (`baseline-loadtest id <kind> <n>`).
//! 3. Size it from `cx.profile`, then replace its [`pending::Pending`] entry in
//!    [`registry`]. Seeders run in registry order, so put it after what it
//!    references.
use anyhow::{Context, bail};
use sqlx::postgres::{PgPool, PgPoolCopyExt, PgPoolOptions};
use std::future::Future;
use std::pin::Pin;
use std::time::{Duration, Instant};

pub mod activity;
pub mod content;
pub mod copy;
pub mod editors;
pub mod extensions;
pub mod forms;
pub mod media;
pub mod ops;
pub mod pending;
pub mod people;
pub mod review;
pub mod rng;
pub mod site;
pub mod sitebuild;
pub mod translations;

use crate::args::Args;
pub use copy::CopyWriter;
pub use rng::Rng;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

pub enum Outcome {
    /// Rows written.
    Seeded(u64),
    /// Nothing written, and why.
    Skipped(String),
}

pub trait Seeder: Send + Sync {
    /// Unique, stable: it seeds this seeder's RNG.
    fn name(&self) -> &'static str;
    /// Tables this seeder fills; `--reset` truncates them.
    fn tables(&self) -> &'static [&'static str];
    fn seed<'a>(&'a self, cx: &'a SeedCx) -> BoxFuture<'a, anyhow::Result<Outcome>>;
}

/// How big a site to build.
#[derive(Clone, Copy, Debug)]
pub struct Profile {
    pub name: &'static str,
    pub sites: u64,
    pub content_items: u64,
    pub media: u64,
    pub editors: u64,
}

pub const REFERENCE: Profile = Profile {
    name: "reference",
    sites: 1,
    content_items: 10_000,
    media: 5_000,
    editors: 50,
};

pub const SMALL: Profile = Profile {
    name: "small",
    sites: 1,
    content_items: 100,
    media: 50,
    editors: 5,
};

/// Every seeder, in the order they run.
pub fn registry() -> Vec<Box<dyn Seeder>> {
    vec![
        Box::new(site::Site),
        Box::new(editors::Editors),
        Box::new(people::People),
        Box::new(content::Content),
        Box::new(media::Media),
        Box::new(activity::Activity),
        Box::new(ops::Ops),
        Box::new(sitebuild::SiteBuild),
        Box::new(review::Review),
        Box::new(forms::Forms),
        Box::new(translations::Translations),
        Box::new(extensions::Extensions),
    ]
}

/// What a seeder gets: the pool, the profile, and deterministic randomness.
pub struct SeedCx {
    pub db: PgPool,
    pub profile: Profile,
    pub seed: u64,
    /// A fixed "now" so timestamps are deterministic too.
    pub epoch: chrono::DateTime<chrono::Utc>,
    /// The real now, for what the screens show as recent (who is active, today's agent calls,
    /// the audit log). Only those seeders use it; their rows are the same apart from the times.
    pub recent: chrono::DateTime<chrono::Utc>,
    /// `--reset` was given: seeders that own append-only tables clear them themselves.
    pub reset: bool,
}

/// The deterministic uuid for the `n`th `kind` under master seed `seed`.
pub fn stable_id(seed: u64, kind: &str, n: u64) -> uuid::Uuid {
    let a = rng::mix(seed, rng::fnv1a(kind));
    let b = rng::mix(a, n);
    let c = rng::mix(b, a);
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&b.to_be_bytes());
    bytes[8..].copy_from_slice(&c.to_be_bytes());
    uuid::Builder::from_custom_bytes(bytes).into_uuid()
}

impl SeedCx {
    /// This seeder's own RNG: adding a seeder never changes another's output.
    pub fn rng(&self, seeder: &str) -> Rng {
        Rng::new(rng::mix(self.seed, rng::fnv1a(seeder)))
    }

    /// See [`stable_id`].
    pub fn id(&self, kind: &str, n: u64) -> uuid::Uuid {
        stable_id(self.seed, kind, n)
    }

    /// Starts `COPY table (columns) FROM STDIN`.
    pub async fn copy(&self, table: &str, columns: &[&str]) -> anyhow::Result<CopyWriter> {
        let sql = format!("COPY {table} ({}) FROM STDIN", columns.join(", "));
        Ok(CopyWriter::new(
            self.db
                .copy_in_raw(&sql)
                .await
                .with_context(|| sql.clone())?,
        ))
    }

    pub async fn table_exists(&self, table: &str) -> anyhow::Result<bool> {
        Ok(
            sqlx::query_scalar::<_, bool>("SELECT to_regclass($1) IS NOT NULL")
                .bind(table)
                .fetch_one(&self.db)
                .await?,
        )
    }

    async fn row_count(&self, table: &str) -> anyhow::Result<i64> {
        Ok(
            sqlx::query_scalar::<_, i64>(&format!("SELECT count(*) FROM {table}"))
                .fetch_one(&self.db)
                .await?,
        )
    }
}

async fn connect(url: &str) -> anyhow::Result<PgPool> {
    // Postgres may still be starting in CI.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        match PgPoolOptions::new().max_connections(8).connect(url).await {
            Ok(pool) => return Ok(pool),
            Err(e) if Instant::now() > deadline => return Err(e).context("connect to Postgres"),
            Err(_) => tokio::time::sleep(Duration::from_millis(500)).await,
        }
    }
}

pub async fn main(argv: impl Iterator<Item = String>) -> anyhow::Result<i32> {
    let args = Args::parse(argv, &["reset"])?;
    args.only(&["database-url", "profile", "seed", "reset", "max-secs"])?;
    let url = args
        .str_or_env("database-url", "DATABASE_URL")
        .context("--database-url or DATABASE_URL is needed")?;
    let profile = match args.str("profile").unwrap_or("reference") {
        "reference" => REFERENCE,
        "small" => SMALL,
        other => bail!("unknown profile {other:?} (reference or small)"),
    };
    let max = Duration::from_secs_f64(args.get("max-secs", 60.0)?);
    let start = Instant::now();

    let db = connect(&url).await?;
    baseline::db::migrate(&db).await?;
    let cx = SeedCx {
        db,
        profile,
        seed: args.get("seed", 1u64)?,
        epoch: chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z")?.to_utc(),
        recent: chrono::DateTime::from_timestamp(chrono::Utc::now().timestamp(), 0)
            .unwrap_or_default(),
        reset: args.flag("reset"),
    };
    let seeders = registry();

    let tables: Vec<&str> = seeders.iter().flat_map(|s| s.tables()).copied().collect();
    if args.flag("reset") {
        if !tables.is_empty() {
            sqlx::query(&format!("TRUNCATE {} CASCADE", tables.join(", ")))
                .execute(&cx.db)
                .await?;
        }
    } else {
        for t in &tables {
            if cx.row_count(t).await? > 0 {
                bail!("table {t} already has rows; pass --reset to replace them");
            }
        }
    }

    eprintln!(
        "seeding the {} profile (seed {}): {} content items, {} media, {} editors",
        profile.name, cx.seed, profile.content_items, profile.media, profile.editors
    );
    for s in &seeders {
        let t = Instant::now();
        match s
            .seed(&cx)
            .await
            .with_context(|| format!("seeder {}", s.name()))?
        {
            Outcome::Seeded(rows) => eprintln!(
                "  {:<10} {rows:>8} rows  {:>8.1}ms",
                s.name(),
                t.elapsed().as_secs_f64() * 1000.0
            ),
            Outcome::Skipped(why) => eprintln!("  {:<10} skipped: {why}", s.name()),
        }
    }
    sqlx::query("ANALYZE").execute(&cx.db).await?;
    let took = start.elapsed();
    eprintln!("seeded in {:.2}s (limit {:?})", took.as_secs_f64(), max);
    if took > max {
        eprintln!("FAIL: seeding took longer than {max:?}");
        return Ok(1);
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_ids_are_stable() {
        assert_eq!(stable_id(1, "site", 0), stable_id(1, "site", 0));
        assert_ne!(stable_id(1, "site", 0), stable_id(1, "site", 1));
        assert_ne!(stable_id(1, "site", 0), stable_id(2, "site", 0));
        assert_ne!(stable_id(1, "site", 0), stable_id(1, "content", 0));
        assert_eq!(stable_id(1, "site", 0).get_version_num(), 8);
    }

    #[test]
    fn seeder_names_are_unique() {
        let names: Vec<_> = registry().iter().map(|s| s.name()).collect();
        let mut sorted = names.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(names.len(), sorted.len());
    }
}
