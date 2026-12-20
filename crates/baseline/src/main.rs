use std::net::SocketAddr;

const USAGE: &str = "\
usage: baseline [command]

commands:
  serve     run the server (default)
  migrate   apply database updates and exit (the server also does this as it starts);
            needs DATABASE_URL
  healthcheck
            ask the server on this machine (BASELINE_BIND's port) for /healthz.json, print
            the answer, and exit 0 only if it is healthy; for container health checks
  routes    print the route manifest as JSON (see docs/performance.md)
  version   print version and git sha
  session-cookie
            print a session cookie (name=value) for the load-test administrator,
            for BASELINE_SESSION_COOKIE in the gates; needs DATABASE_URL
  agent-token
            print a one-day token for the read-only load-test agent, for
            BASELINE_AGENT_TOKEN in the gates (drives /mcp); needs DATABASE_URL
  scim-token
            print a SCIM token for the load-test provider (with a sample user and
            group), for BASELINE_SCIM_TOKEN in the gates (drives /scim/v2); needs DATABASE_URL
  config export <dir> [--site HOST]
            write a site's configuration (T09) into <dir> as TOML files; --site picks
            the site by its address when the install has several; needs DATABASE_URL
  config import <dir> [--site HOST] [--dry-run]
            make a site's configuration match the TOML files in <dir>, in one
            transaction, after printing what changes; needs DATABASE_URL
  form-token [form]
            print a fresh public-form token for a form (machine name, default
            website_feedback), for BASELINE_FORM_TOKEN in the gates; needs DATABASE_URL
  demo load [--site HOST] [--force] [--reset] [--no-derivatives] [--theme DIR]
            load the Cabot Cove demo site (a fictional town) into an installed, empty
            site, as its first administrator; running it again changes nothing. Events and
            news are dated from the day it runs. --force loads beside other pages, --reset
            puts the demo's pages back to their first words and brings their dates up to
            the day it runs, --no-derivatives leaves picture sizes to the server, --theme
            gives the site the stylesheet in DIR (site.css, and woff2 fonts in fonts/)
            instead of the one built in, if any (docs/demo.md); needs DATABASE_URL and the
            server's media settings
  demo theme [--site HOST] [DIR]
            give a site the stylesheet in DIR (site.css, and woff2 fonts in fonts/), or the
            one built in, in place of the one it has, and change nothing else: no page is
            loaded or put back (docs/demo.md); needs DATABASE_URL
  snapshot keygen|export|import|verify|rollback
            signed one-way snapshots of the published content for the public edition
            (`baseline snapshot help`, docs/public-edition-snapshots.md)
  demo routes
            print the demo's public pages as a route manifest, for the gates' --manifest
            option (tools/axe, tools/lhci, baseline-loadtest run) against a site that has
            the demo loaded
";

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    match std::env::args().nth(1).as_deref() {
        None | Some("serve") => serve().await,
        Some("routes") => {
            println!(
                "{}",
                serde_json::to_string_pretty(&baseline::routes::manifest())?
            );
            Ok(())
        }
        Some("version" | "--version" | "-V") => {
            println!(
                "baseline {} ({})",
                baseline::routes::health::VERSION,
                baseline::routes::health::git_sha()
            );
            Ok(())
        }
        Some("migrate") => {
            let config = baseline::Config::from_env()?;
            let db = baseline::db::connect(&config.database_url).await?;
            baseline::db::migrate(&db).await?;
            println!("database is up to date");
            Ok(())
        }
        Some("healthcheck") => healthcheck(),
        Some("session-cookie") => {
            let config = baseline::Config::from_env()?;
            let db = baseline::db::connect(&config.database_url).await?;
            baseline::db::migrate(&db).await?;
            let cookie = baseline::auth::dev::loadtest_cookie(&db, &config.origin).await?;
            baseline::auth::dev::make_loadtest_install_admin(&db).await?;
            println!("{cookie}");
            Ok(())
        }
        Some("agent-token") => {
            let config = baseline::Config::from_env()?;
            let db = baseline::db::connect(&config.database_url).await?;
            baseline::db::migrate(&db).await?;
            println!("{}", baseline::agents::dev::loadtest_token(&db).await?);
            Ok(())
        }
        Some("scim-token") => {
            let config = baseline::Config::from_env()?;
            let db = baseline::db::connect(&config.database_url).await?;
            baseline::db::migrate(&db).await?;
            println!("{}", baseline::scim::dev::loadtest_token(&db).await?);
            Ok(())
        }
        Some("form-token") => {
            let config = baseline::Config::from_env()?;
            let db = baseline::db::connect(&config.database_url).await?;
            baseline::db::migrate(&db).await?;
            let name = std::env::args()
                .nth(2)
                .unwrap_or_else(|| "website_feedback".into());
            println!("{}", baseline::forms::public::cli_token(&db, &name).await?);
            Ok(())
        }
        Some("config") => config_cli().await,
        Some("demo") => demo_cli().await,
        Some("snapshot") => {
            let args: Vec<String> = std::env::args().skip(2).collect();
            std::process::exit(baseline::snapshot::cli::run(&args, false).await?);
        }
        Some("help" | "--help" | "-h") => {
            print!("{USAGE}");
            Ok(())
        }
        Some(other) => {
            eprint!("unknown command {other:?}\n\n{USAGE}");
            std::process::exit(2);
        }
    }
}

/// `baseline demo load [--site HOST] [--force] [--reset] [--no-derivatives] [--theme DIR]`,
/// `baseline demo theme [--site HOST] [DIR]` and `baseline demo routes`.
async fn demo_cli() -> anyhow::Result<()> {
    const FLAGS: &[&str] = &["--force", "--reset", "--no-derivatives"];
    // Options that take the next argument as their value.
    const VALUES: &[&str] = &["--site", "--theme"];
    fn usage() -> ! {
        eprintln!(
            "usage: baseline demo load [--site HOST] [--force] [--reset] [--no-derivatives] [--theme DIR]\n       baseline demo theme [--site HOST] [DIR]\n       baseline demo routes"
        );
        std::process::exit(2);
    }
    let args: Vec<String> = std::env::args().skip(2).collect();
    if args.len() == 1 && args[0] == "routes" {
        println!(
            "{}",
            serde_json::to_string_pretty(&baseline::demo::routes()?)?
        );
        return Ok(());
    }
    let value_of = |option: &str| {
        args.iter()
            .position(|a| a == option)
            .and_then(|i| args.get(i + 1).cloned())
    };
    let host = value_of("--site");
    if args.first().map(String::as_str) == Some("theme") {
        // `--site HOST`, and the folder if one is named.
        let mut dirs = Vec::new();
        let mut rest = args.iter().skip(1);
        while let Some(a) = rest.next() {
            match a.as_str() {
                "--site" if rest.next().is_some() => {}
                _ if a.starts_with("--") => usage(),
                _ => dirs.push(a),
            }
        }
        if dirs.len() > 1 {
            usage();
        }
        let theme = match dirs.first() {
            Some(dir) => baseline::demo::Theme::from_dir(std::path::Path::new(dir))?,
            None => baseline::demo::Theme::built_in().ok_or_else(|| {
                anyhow::anyhow!(
                    "this build carries no stylesheet for the demo: name a folder that holds \
                     site.css and fonts/, as in baseline demo theme DIR"
                )
            })?,
        };
        let db = demo_db().await?;
        let site = site_at(&db, host.as_deref()).await?;
        if baseline::demo::set_theme(&db, site, &theme).await? {
            println!("stylesheet set: every page of the site uses it now; nothing else changed");
        } else {
            println!("the site has this stylesheet already: nothing changed");
        }
        return Ok(());
    }
    let theme_dir = value_of("--theme");
    let known = args.iter().enumerate().skip(1).all(|(i, a)| {
        FLAGS.contains(&a.as_str())
            || (VALUES.contains(&a.as_str()) && args.get(i + 1).is_some())
            || VALUES.contains(&args[i - 1].as_str())
    });
    if args.first().map(String::as_str) != Some("load") || !known {
        usage();
    }
    // Read before anything is written: a folder that is not a theme stops the load.
    let theme = match &theme_dir {
        Some(dir) => Some(baseline::demo::Theme::from_dir(std::path::Path::new(dir))?),
        None => baseline::demo::Theme::built_in(),
    };
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let db = demo_db().await?;
    let site = site_at(&db, host.as_deref()).await?;
    let report = baseline::demo::load_with(
        &db,
        site,
        baseline::demo::Options {
            force: has("--force"),
            reset: has("--reset"),
            derivatives: !has("--no-derivatives"),
        },
        theme.as_ref(),
    )
    .await?;
    println!("{report}");
    if !report.problems.is_empty() {
        std::process::exit(1);
    }
    Ok(())
}

/// The database, brought up to date, for `baseline demo`.
async fn demo_db() -> anyhow::Result<sqlx::PgPool> {
    let config = baseline::Config::from_env()?;
    let db = baseline::db::connect(&config.database_url).await?;
    baseline::db::migrate(&db).await?;
    Ok(db)
}

/// The site at `--site HOST`, else the install's one site.
async fn site_at(db: &sqlx::PgPool, host: Option<&str>) -> anyhow::Result<uuid::Uuid> {
    match host {
        Some(h) => sqlx::query_scalar("SELECT site_id FROM site_domain WHERE host = lower($1)")
            .bind(h)
            .fetch_optional(db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("no site answers at {h}")),
        None => baseline::sites::id(db).await.map_err(|e| {
            anyhow::anyhow!("{e}: finish the installer first, or name the site with --site HOST")
        }),
    }
}

/// `baseline config export|import <dir> [--dry-run]`.
async fn config_cli() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(2).collect();
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let host = args
        .iter()
        .position(|a| a == "--site")
        .and_then(|i| args.get(i + 1).cloned());
    let rest: Vec<&String> = args
        .iter()
        .enumerate()
        .filter(|(i, a)| !(a.starts_with("--") || (*i > 0 && args[i - 1] == "--site")))
        .map(|(_, a)| a)
        .collect();
    let (Some(what), Some(dir)) = (rest.first(), rest.get(1)) else {
        eprintln!("usage: baseline config export|import <dir> [--site HOST] [--dry-run]");
        std::process::exit(2);
    };
    let dir = std::path::PathBuf::from(dir.as_str());
    let config = baseline::Config::from_env()?;
    let db = baseline::db::connect(&config.database_url).await?;
    baseline::db::migrate(&db).await?;
    let site: uuid::Uuid = match &host {
        Some(h) => sqlx::query_scalar("SELECT site_id FROM site_domain WHERE host = lower($1)")
            .bind(h)
            .fetch_optional(&db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("no site answers at {h}"))?,
        None => baseline::sites::id(&db)
            .await
            .map_err(|e| anyhow::anyhow!("{e}: name the site with --site HOST"))?,
    };
    baseline::sites::scope(site, config_run(db, site, what.to_string(), dir, dry_run)).await
}

async fn config_run(
    db: sqlx::PgPool,
    site: uuid::Uuid,
    what: String,
    dir: std::path::PathBuf,
    dry_run: bool,
) -> anyhow::Result<()> {
    use baseline::configsync;
    let mut c = db.acquire().await?;
    let here = configsync::snapshot(&mut c, site).await?;
    drop(c);
    match what.as_str() {
        "export" => {
            let n = configsync::export_dir(&here, &dir)?;
            let mut tx = db.begin().await?;
            configsync::set_base(&mut tx, site, &here).await?;
            tx.commit().await?;
            println!("wrote {n} files to {}", dir.display());
        }
        "import" => {
            let files = configsync::read_dir(&dir)?
                .ok_or_else(|| anyhow::anyhow!("{} is not a folder", dir.display()))?;
            let changes = configsync::diff(&here, &files, &configsync::Snapshot::new());
            for d in &changes {
                let word = match (here.contains_key(&d.path), files.contains_key(&d.path)) {
                    (false, true) => "add",
                    (true, false) => "remove",
                    _ => "change",
                };
                println!("{word:<7}{}  ({})", d.path, d.label);
                for f in &d.fields {
                    println!("         {}: {} -> {}", f.path, f.here, f.files);
                }
            }
            if changes.is_empty() {
                println!("nothing to import: the site matches {}", dir.display());
            } else if dry_run {
                println!(
                    "{} changes; --dry-run, so nothing was changed",
                    changes.len()
                );
            } else {
                // The CLI acts as the install itself, not a person.
                let a = configsync::apply(&db, &files, configsync::Scope::All, uuid::Uuid::nil())
                    .await?;
                for n in &a.notes {
                    println!("note: {n}");
                }
                println!(
                    "imported: {} added, {} changed, {} removed",
                    a.added.len(),
                    a.changed.len(),
                    a.removed.len()
                );
            }
        }
        other => {
            eprintln!("unknown config command {other:?}: use export or import");
            std::process::exit(2);
        }
    }
    Ok(())
}

async fn serve() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()),
        )
        .init();
    let config = baseline::Config::from_env()?;
    let addr: SocketAddr = config.bind.parse()?;
    let app = baseline::app(config).await?;
    let listener = tokio::net::TcpListener::bind(addr).await?;
    tracing::info!(%addr, "baseline listening");
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;
    // Counts the public search keeps in memory for a moment (`search::terms::record`).
    baseline::search::terms::flush_all().await;
    Ok(())
}

/// Ctrl-C, or SIGTERM (what `docker stop` and a deploy send): stop taking connections and let
/// the requests in flight finish.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        match signal(SignalKind::terminate()) {
            Ok(mut term) => {
                tokio::select! {
                    _ = tokio::signal::ctrl_c() => {}
                    _ = term.recv() => {}
                }
            }
            Err(_) => {
                let _ = tokio::signal::ctrl_c().await;
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
    tracing::info!("shutting down");
}

/// `baseline healthcheck`: one plain HTTP request to this machine's server, no async runtime
/// work and no extra dependency, so the distroless image (no shell, no curl) can check itself.
fn healthcheck() -> anyhow::Result<()> {
    use std::io::{Read, Write};
    use std::time::Duration;
    let bind = std::env::var("BASELINE_BIND").unwrap_or_else(|_| "127.0.0.1:8090".into());
    let port = bind
        .parse::<SocketAddr>()
        .map_err(|_| anyhow::anyhow!("BASELINE_BIND is not an address"))?
        .port();
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    let mut s = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(2))?;
    s.set_read_timeout(Some(Duration::from_secs(3)))?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    s.write_all(b"GET /healthz.json HTTP/1.0\r\nHost: localhost\r\n\r\n")?;
    let mut answer = String::new();
    s.read_to_string(&mut answer)?;
    let (head, body) = answer.split_once("\r\n\r\n").unwrap_or((&answer, ""));
    println!("{}", body.trim());
    let status = head.split_whitespace().nth(1).unwrap_or("");
    if status != "200" {
        anyhow::bail!("unhealthy: /healthz.json answered {status}");
    }
    Ok(())
}
