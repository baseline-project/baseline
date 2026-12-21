//! Signed one-way snapshots: how published content reaches the read-only public edition
//! (docs/public-edition-snapshots.md).
//!
//! - **Management side.** Every change visitors can see bumps the site's publish sequence and is
//!   logged (`publish_log`, kept by triggers: migration 1020). `baseline snapshot export` writes
//!   one file: the site's public rows ([`tables`]), its published media files and a manifest
//!   signed with an Ed25519 key that only the management side holds ([`format`]). With
//!   `--since <seq>` the file is a delta: the items changed since then, the items that came off
//!   the site, and the site's small tables (menus, taxonomy, redirects, settings) whole.
//! - **Public side.** `snapshot import` checks the signature against the pinned public key, then
//!   every part's hash, refuses any sequence it has had, and refuses a delta whose base is not
//!   exactly where it is. A delta is applied in one transaction, checked against the snapshot's
//!   content checksum before it commits. A full snapshot is loaded into the standby database,
//!   smoke-checked, and only then made live ([`live`]); the previous database is kept for
//!   `snapshot rollback`. `snapshot verify` recomputes the checksum and names every row that
//!   drifted.
//!
//! Only the import holds a writer role (`BASELINE_IMPORT_DATABASE_URL`); the serving process
//! reads with a SELECT-only role and never sees the writer's credentials.
pub mod cli;
pub mod export;
pub mod feeds;
pub mod format;
pub mod import;
pub mod live;
pub mod roles;
pub mod tables;
// They drive the manage build's router and seed through its modules.
#[cfg(all(test, feature = "manage"))]
mod tests;

pub use format::{Kind, Manifest};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// A bad signature, or a key this box does not trust.
    #[error("refused: the signature does not check out. {0}")]
    Signature(String),
    /// A part's bytes do not match the signed manifest.
    #[error("refused: the snapshot was changed after it was signed (part {0})")]
    Tampered(String),
    #[error(
        "refused: sequence {got} is not newer than this site's {have} (an old or replayed snapshot)"
    )]
    Replay { have: i64, got: i64 },
    #[error("refused: needs a full snapshot ({0})")]
    NeedsFull(String),
    #[error("refused: the snapshot is for site {got}, this database holds site {have}")]
    OtherSite { have: uuid::Uuid, got: uuid::Uuid },
    #[error(
        "refused: the snapshot was made at schema {got}, this build is at {have}; upgrade both sides to the same release"
    )]
    Schema { have: i64, got: i64 },
    #[error(
        "refused: after applying, the content checksum is {got}, the snapshot says {expected}; nothing was changed"
    )]
    Checksum { expected: String, got: String },
    #[error("refused: the smoke check failed ({0}); the live site was not changed")]
    Smoke(String),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Config(String),
    #[error("{0}")]
    Injected(&'static str),
    #[error("database: {0}")]
    Db(#[from] sqlx::Error),
    #[error("database update: {0}")]
    Migrate(String),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

pub type Result<T, E = Error> = std::result::Result<T, E>;

/// This build's schema version: its last migration.
pub fn schema_version() -> i64 {
    sqlx::migrate!("./migrations")
        .iter()
        .map(|m| m.version)
        .max()
        .unwrap_or(0)
}
