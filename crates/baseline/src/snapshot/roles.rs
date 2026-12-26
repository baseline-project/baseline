//! The serving process's role, checked against the database's own catalogs (RT-PUB-3, RT-PUB-4).
//!
//! `baseline-public check` runs [`audit`] on its own role, including every other database on the
//! server it can connect to (RT-PUB-14), and a full snapshot import runs it on
//! `BASELINE_PUBLIC_READ_ROLE` in the standby database before that database goes live. Both
//! refuse on any finding. deploy/public-readonly-role.sql makes a role that passes.
use sqlx::PgPool;

/// Functions the serving role must not be able to run: large objects (they persist whatever the
/// transaction mode), advisory locks, notifications and sleeps.
pub const REVOKED_FUNCTIONS: &str =
    "^(lo_.*|lowrite|loread|pg_advisory.*|pg_try_advisory.*|pg_notify|pg_sleep.*)$";

/// Settings the role must carry. `temp_file_limit` can only be raised by a superuser.
pub const ROLE_SETTINGS: &[&str] = &[
    "default_transaction_read_only",
    "statement_timeout",
    "idle_in_transaction_session_timeout",
    "work_mem",
    "temp_file_limit",
];

/// Every database other than this one and `served` that `role` may connect to (RT-PUB-14): in
/// any of them it could make temporary tables, large objects and locks.
pub async fn other_databases(
    db: &PgPool,
    role: &str,
    served: &[String],
) -> sqlx::Result<Vec<String>> {
    sqlx::query_scalar(
        "SELECT d.datname::text FROM pg_database d
          WHERE d.datallowconn AND d.datname <> current_database()
            AND NOT (d.datname = ANY ($2))
            AND EXISTS (SELECT 1 FROM pg_roles WHERE rolname = $1)
            AND has_database_privilege($1, d.oid, 'CONNECT')
          ORDER BY 1",
    )
    .bind(role)
    .bind(served)
    .fetch_all(db)
    .await
}

/// Everything that lets `role` do more than read this database and, with `served`, reach any
/// database but this one and those. Empty: it can only read.
pub async fn audit(
    db: &PgPool,
    role: &str,
    served: Option<&[String]>,
) -> sqlx::Result<Vec<String>> {
    let mut out = Vec::new();
    type Attrs = (bool, bool, bool, bool, bool, i32, Option<Vec<String>>);
    let attrs: Option<Attrs> = sqlx::query_as(
        "SELECT rolsuper, rolcreaterole, rolcreatedb, rolreplication, rolbypassrls, rolconnlimit,
                rolconfig
           FROM pg_roles WHERE rolname = $1",
    )
    .bind(role)
    .fetch_optional(db)
    .await?;
    let Some((sup, createrole, createdb, repl, bypass, connlimit, config)) = attrs else {
        out.push(format!("there is no role {role}"));
        return Ok(out);
    };
    for (bad, what) in [
        (sup, "is a superuser"),
        (createrole, "may create roles"),
        (createdb, "may create databases"),
        (repl, "may replicate"),
        (bypass, "bypasses row security"),
    ] {
        if bad {
            out.push(format!("{role} {what}"));
        }
    }
    if connlimit < 0 {
        out.push(format!("{role} has no connection limit"));
    }
    let config = config.unwrap_or_default();
    for name in ROLE_SETTINGS {
        let set = config
            .iter()
            .find_map(|c| c.strip_prefix(&format!("{name}=")));
        match (set, *name) {
            (None, _) => out.push(format!("{role} has no {name} of its own")),
            (Some(v), "default_transaction_read_only") if v != "on" => {
                out.push(format!("{role} does not default to read-only transactions"))
            }
            (Some("0"), _) => out.push(format!("{role} has {name} off")),
            _ => {}
        }
    }
    let member_of: Vec<String> = sqlx::query_scalar(
        "SELECT g.rolname::text FROM pg_auth_members m
           JOIN pg_roles g ON g.oid = m.roleid JOIN pg_roles r ON r.oid = m.member
          WHERE r.rolname = $1 ORDER BY 1",
    )
    .bind(role)
    .fetch_all(db)
    .await?;
    for g in member_of {
        out.push(format!("{role} is a member of {g}, and may act as it"));
    }
    let (owns_db, db_create, db_temp, schema_create): (bool, bool, bool, bool) = sqlx::query_as(
        "SELECT d.datdba = (SELECT oid FROM pg_roles WHERE rolname = $1),
                has_database_privilege($1, d.oid, 'CREATE'),
                has_database_privilege($1, d.oid, 'TEMPORARY'),
                coalesce(has_schema_privilege($1, 'public', 'CREATE'), false)
           FROM pg_database d WHERE d.datname = current_database()",
    )
    .bind(role)
    .fetch_one(db)
    .await?;
    for (bad, what) in [
        (owns_db, "owns the database"),
        (db_create, "may create schemas in the database"),
        (db_temp, "may make temporary tables"),
        (schema_create, "may create objects in schema public"),
    ] {
        if bad {
            out.push(format!("{role} {what}"));
        }
    }
    let owned: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
          WHERE n.nspname = 'public' AND c.relowner = (SELECT oid FROM pg_roles WHERE rolname = $1)
          ORDER BY 1 LIMIT 5",
    )
    .bind(role)
    .fetch_all(db)
    .await?;
    if !owned.is_empty() {
        out.push(format!("{role} owns {}", owned.join(", ")));
    }
    let writable: Vec<String> = sqlx::query_scalar(
        "SELECT c.relname::text FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
          WHERE n.nspname = 'public'
            AND ((c.relkind IN ('r', 'p', 'v', 'm')
                  AND has_table_privilege($1, c.oid, 'INSERT, UPDATE, DELETE, TRUNCATE, REFERENCES, TRIGGER'))
              OR (c.relkind = 'S' AND has_sequence_privilege($1, c.oid, 'USAGE, UPDATE')))
          ORDER BY 1",
    )
    .bind(role)
    .fetch_all(db)
    .await?;
    if !writable.is_empty() {
        let shown: Vec<&str> = writable.iter().take(5).map(String::as_str).collect();
        out.push(format!(
            "{role} may write {} table(s) or sequence(s): {}{}",
            writable.len(),
            shown.join(", "),
            if writable.len() > 5 { ", …" } else { "" }
        ));
    }
    let functions: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT p.proname::text FROM pg_proc p
           JOIN pg_namespace n ON n.oid = p.pronamespace AND n.nspname = 'pg_catalog'
          WHERE p.proname ~ $2 AND has_function_privilege($1, p.oid, 'EXECUTE')
          ORDER BY 1",
    )
    .bind(role)
    .bind(REVOKED_FUNCTIONS)
    .fetch_all(db)
    .await?;
    if !functions.is_empty() {
        let shown: Vec<&str> = functions.iter().take(6).map(String::as_str).collect();
        out.push(format!(
            "{role} may run {} function(s) it should not (large objects, advisory locks, \
             notify, sleep): {}{}",
            functions.len(),
            shown.join(", "),
            if functions.len() > 6 { ", …" } else { "" }
        ));
    }
    if let Some(served) = served {
        out.extend(reach(db, role, served).await?);
    }
    Ok(out)
}

/// The finding when `role` may connect to any database but this one and `served`: what
/// `baseline-public check` refuses on, and the import and the server's start warn about.
pub async fn reach(db: &PgPool, role: &str, served: &[String]) -> sqlx::Result<Option<String>> {
    let others = other_databases(db, role, served).await?;
    if others.is_empty() {
        return Ok(None);
    }
    let shown: Vec<&str> = others.iter().take(5).map(String::as_str).collect();
    Ok(Some(format!(
        "{role} may connect to {} other database(s): {}{}",
        others.len(),
        shown.join(", "),
        if others.len() > 5 { ", …" } else { "" }
    )))
}

/// Tests: the role file changes every database's grants and the role, which concurrent runs
/// would trip over; a test that looks at those grants holds this too.
#[cfg(test)]
pub(crate) static ROLE_SCRIPT: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Tests: deploy/public-readonly-role.sql, as `psql -v` would fill it in, one run at a time.
#[cfg(test)]
pub(crate) async fn run_role_script(db: &PgPool, database: &str, import_role: &str) {
    let _one = ROLE_SCRIPT.lock().await;
    run_role_script_held(db, database, import_role).await;
}

/// [`run_role_script`] for a caller that holds [`ROLE_SCRIPT`].
#[cfg(test)]
pub(crate) async fn run_role_script_held(db: &PgPool, database: &str, import_role: &str) {
    let mut dir = std::env::var_os("CARGO_MANIFEST_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::current_dir().unwrap());
    let path = loop {
        let cand = dir.join("deploy/public-readonly-role.sql");
        if cand.is_file() {
            break cand;
        }
        assert!(dir.pop(), "can't find deploy/public-readonly-role.sql");
    };
    let sql = std::fs::read_to_string(path)
        .unwrap()
        .replace(":password", "'role-test-only'")
        .replace(":'import_role'", &format!("'{import_role}'"))
        .replace(":\"DBNAME\"", &format!("\"{database}\""));
    // Other test runs on the same server run it too; it can be run again. Two that start on a
    // server that has no `baseline_public` yet both find the role missing and both create it:
    // the second fails on the role's unique name (`pg_authid_rolname_index`), and finds the
    // role there on its next try.
    for attempt in 1.. {
        match sqlx::raw_sql(&sql).execute(db).await {
            Ok(_) => return,
            Err(e)
                if attempt < 10
                    && (e.to_string().contains("concurrently")
                        || e.to_string().contains("pg_authid_rolname_index")) =>
            {
                tokio::time::sleep(std::time::Duration::from_millis(100 * attempt)).await;
            }
            Err(e) => panic!("deploy/public-readonly-role.sql: {e}"),
        }
    }
}
