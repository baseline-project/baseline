//! G06 checks: what Baseline needs before people use it, each with a fix in
//! plain words.
use crate::AppState;

/// `passed`, `warning` (go on, but fix it soon) or `failed` (fix it first).
pub struct Check {
    pub kind: &'static str,
    pub text: String,
    pub fix: String,
}

impl Check {
    fn pass(text: impl Into<String>) -> Self {
        Check {
            kind: "passed",
            text: text.into(),
            fix: String::new(),
        }
    }
    fn warn(text: impl Into<String>, fix: impl Into<String>) -> Self {
        Check {
            kind: "warning",
            text: text.into(),
            fix: fix.into(),
        }
    }
    fn fail(text: impl Into<String>, fix: impl Into<String>) -> Self {
        Check {
            kind: "failed",
            text: text.into(),
            fix: fix.into(),
        }
    }
}

/// The media folder: `BASELINE_MEDIA_DIR`, or `media` beside the server.
pub fn media_dir() -> std::path::PathBuf {
    std::env::var_os("BASELINE_MEDIA_DIR")
        .map(Into::into)
        .unwrap_or_else(|| "media".into())
}

pub async fn run(state: &AppState) -> Vec<Check> {
    let mut out = Vec::new();

    // Postgres version.
    let version: Result<(String, String), _> = crate::timing::db(
        sqlx::query_as(
            "SELECT current_setting('server_version_num'), current_setting('server_version')",
        )
        .fetch_one(&state.db),
    )
    .await;
    match version {
        Ok((num, shown)) if num.parse::<u32>().unwrap_or(0) >= 170000 => out.push(Check::pass(
            format!("Database connection works (PostgreSQL {})", shown.split_whitespace().next().unwrap_or(&shown)),
        )),
        Ok((_, shown)) => out.push(Check::fail(
            format!("PostgreSQL {shown} is too old"),
            "Baseline needs PostgreSQL 17 or later. Upgrade the database server, or point DATABASE_URL at a newer one, then restart Baseline.",
        )),
        Err(e) => out.push(Check::fail(
            "Baseline cannot read from the database",
            format!("Check DATABASE_URL and that the database server is running. The database said: {e}"),
        )),
    }

    // Migrations.
    let applied: Vec<i64> = crate::timing::db(
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success")
            .fetch_all(&state.db),
    )
    .await
    .unwrap_or_default();
    let missing: Vec<String> = sqlx::migrate!("./migrations")
        .iter()
        .filter(|m| !applied.contains(&m.version))
        .map(|m| format!("{:04} {}", m.version, m.description))
        .collect();
    if missing.is_empty() {
        out.push(Check::pass("Database tables are up to date"));
    } else {
        out.push(Check::fail(
            format!("{} database update{} not applied", missing.len(), if missing.len() == 1 { " is" } else { "s are" }),
            format!(
                "Restart Baseline: it applies updates when it starts. If that fails, run `sqlx migrate run` and read its message. Missing: {}.",
                missing.join(", ")
            ),
        ));
    }

    // Media folder.
    let dir = media_dir();
    let probe = dir.join(".baseline-write-check");
    let writable = std::fs::create_dir_all(&dir)
        .and_then(|_| std::fs::write(&probe, b"ok"))
        .and_then(|_| std::fs::remove_file(&probe));
    match writable {
        Ok(()) => out.push(Check::pass("Storage folder can be written to")),
        Err(e) => out.push(Check::fail(
            "Baseline cannot write to the storage folder",
            format!(
                "Give the user Baseline runs as write access to {} (for example with chown), or set BASELINE_MEDIA_DIR to a folder it can write. ({e})",
                dir.display()
            ),
        )),
    }

    // Secret key.
    if state.auth.secrets.is_some() {
        out.push(Check::pass("Secret key is set"));
    } else {
        out.push(Check::warn(
            "BASELINE_SECRET_KEY is not set",
            "Without it, authenticator apps and single sign-on cannot be set up. Make one with `openssl rand -base64 32`, set BASELINE_SECRET_KEY to it, and restart Baseline. Keep it safe: losing it means setting those up again.",
        ));
    }

    // Email.
    if state.auth.config.smtp_url.is_some() {
        out.push(Check::pass("Email is set up"));
    } else {
        out.push(Check::warn(
            "Email is not set up yet",
            "Baseline cannot send invitations or reset links: it writes them to its log instead. Set BASELINE_SMTP_URL, or ask your host for SMTP details.",
        ));
    }

    // The origin, from outside.
    let origin = state.auth.config.base();
    let reachable = state
        .auth
        .http
        .get(format!("{origin}/healthz"))
        .timeout(std::time::Duration::from_secs(2))
        .send()
        .await;
    match reachable {
        Ok(r) if r.status().is_success() => {
            out.push(Check::pass(format!("{origin} reaches this server")))
        }
        Ok(r) => out.push(Check::warn(
            format!("{origin} answers, but not from this server"),
            format!(
                "It answered {}. Check that BASELINE_ORIGIN is the address people use, and that the proxy in front sends it here.",
                r.status()
            ),
        )),
        Err(_) => out.push(Check::warn(
            format!("Baseline could not reach itself at {origin}"),
            "Check that BASELINE_ORIGIN is the address people use, and that DNS and any proxy point at this server. Passkeys and single sign-on only work at that address.",
        )),
    }

    // HTTPS.
    if state.auth.config.origin.scheme() == "https" {
        out.push(Check::pass("Secure connection (HTTPS) is on"));
    } else {
        out.push(Check::warn(
            "Secure connection (HTTPS) is off",
            "Fine for trying Baseline on this computer. Before anyone else signs in, put it behind HTTPS and set BASELINE_ORIGIN to the https:// address.",
        ));
    }
    out
}

/// DATABASE_URL, split for display, with the password hidden.
pub struct DbInfo {
    pub host: String,
    pub port: String,
    pub name: String,
    pub user: String,
    pub has_password: bool,
}

pub fn db_info(database_url: &str) -> DbInfo {
    let u = url::Url::parse(database_url).ok();
    DbInfo {
        host: u
            .as_ref()
            .and_then(|u| u.host_str().map(str::to_string))
            .unwrap_or_else(|| "localhost".into()),
        port: u
            .as_ref()
            .and_then(|u| u.port())
            .unwrap_or(5432)
            .to_string(),
        name: u
            .as_ref()
            .map(|u| u.path().trim_start_matches('/').to_string())
            .unwrap_or_default(),
        user: u
            .as_ref()
            .map(|u| u.username().to_string())
            .unwrap_or_default(),
        has_password: u.as_ref().is_some_and(|u| u.password().is_some()),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn database_url_is_split_without_the_password() {
        let d = super::db_info("postgres://baseline:secret@db.internal:6543/portalder");
        assert_eq!(
            (
                d.host.as_str(),
                d.port.as_str(),
                d.name.as_str(),
                d.user.as_str()
            ),
            ("db.internal", "6543", "portalder", "baseline")
        );
        assert!(d.has_password);
    }
}
