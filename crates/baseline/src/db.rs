use sqlx::postgres::{PgPool, PgPoolOptions};

pub async fn connect(url: &str) -> anyhow::Result<PgPool> {
    Ok(PgPoolOptions::new()
        .max_connections(16)
        .connect(url)
        .await?)
}

pub async fn migrate(db: &PgPool) -> anyhow::Result<()> {
    let mut migrator = sqlx::migrate!("./migrations");
    // A database that is ahead of this build is not an error: after a release is rolled back,
    // the earlier build starts against the tables the later one left (docs/upgrade.md).
    migrator.set_ignore_missing(true);
    migrator.run(db).await?;
    crate::theme::stylesheet::read_kept(db).await?;
    Ok(())
}

/// A fresh, migrated database for one test, named uniquely for this run
/// (`bl_test_<unix seconds>_<random>`). Tests use this instead of `#[sqlx::test]`, which names
/// its database after the test's path alone and drops it if it already exists: every checkout
/// shares one Postgres server, so the same test running elsewhere would drop ours mid-run.
/// Databases are left behind; any run drops those more than an hour old.
///
/// Panics when `DATABASE_URL` is unset or the server refuses, as `#[sqlx::test]` does.
#[doc(hidden)]
pub async fn test_database() -> PgPool {
    use sqlx::postgres::PgConnectOptions;
    use std::str::FromStr;
    const PREFIX: &str = "bl_test_";
    let url = std::env::var("DATABASE_URL").expect("DATABASE_URL must be set to run these tests");
    let opts = PgConnectOptions::from_str(&url).expect("DATABASE_URL");
    let admin = PgPoolOptions::new()
        .max_connections(1)
        .connect_with(opts.clone())
        .await
        .expect("connect to DATABASE_URL");
    let now = chrono::Utc::now().timestamp();
    let existing: Vec<String> =
        sqlx::query_scalar("SELECT datname FROM pg_database WHERE starts_with(datname, $1)")
            .bind(PREFIX)
            .fetch_all(&admin)
            .await
            .unwrap_or_default();
    for name in existing {
        let born: Option<i64> = name[PREFIX.len()..]
            .split('_')
            .next()
            .and_then(|t| t.parse().ok());
        if born.is_some_and(|born| now - born > 3600) {
            let _ = sqlx::query(&format!("DROP DATABASE IF EXISTS \"{name}\" WITH (FORCE)"))
                .execute(&admin)
                .await;
        }
    }
    let name = format!("{PREFIX}{now}_{}", uuid::Uuid::now_v7().simple());
    sqlx::query(&format!("CREATE DATABASE \"{name}\""))
        .execute(&admin)
        .await
        .expect("create the test database");
    admin.close().await;
    let db = PgPoolOptions::new()
        .max_connections(10)
        .connect_with(opts.database(&name))
        .await
        .expect("connect to the test database");
    migrate(&db).await.expect("migrate the test database");
    db
}
