use std::net::SocketAddr;

const USAGE: &str = "\
usage: baseline [command]

commands:
  serve     run the server (default)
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
  demo load [--site HOST] [--force] [--reset] [--no-derivatives]
            load the Cabot Cove demo site (a fictional town) into an installed, empty
            site, as its first administrator; running it again changes nothing. Events and
            news are dated from the day it runs. --force loads beside other pages, --reset
            puts the demo's pages back to their first words and brings their dates up to
            the day it runs, --no-derivatives leaves picture sizes to the server
            (docs/demo.md); needs DATABASE_URL and the server's media settings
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

/// `baseline demo load [--site HOST] [--force] [--reset] [--no-derivatives]` and
/// `baseline demo routes`.
async fn demo_cli() -> anyhow::Result<()> {
    const FLAGS: &[&str] = &["--force", "--reset", "--no-derivatives"];
    let args: Vec<String> = std::env::args().skip(2).collect();
    if args.len() == 1 && args[0] == "routes" {
        println!(
            "{}",
            serde_json::to_string_pretty(&baseline::demo::routes()?)?
        );
        return Ok(());
    }
    let host = args
        .iter()
        .position(|a| a == "--site")
        .and_then(|i| args.get(i + 1).cloned());
    let known = args.iter().enumerate().skip(1).all(|(i, a)| {
        FLAGS.contains(&a.as_str()) || (a == "--site" && host.is_some()) || args[i - 1] == "--site"
    });
    if args.first().map(String::as_str) != Some("load") || !known {
        eprintln!(
            "usage: baseline demo load [--site HOST] [--force] [--reset] [--no-derivatives]\n       baseline demo routes"
        );
        std::process::exit(2);
    }
    let has = |flag: &str| args.iter().any(|a| a == flag);
    let config = baseline::Config::from_env()?;
    let db = baseline::db::connect(&config.database_url).await?;
    baseline::db::migrate(&db).await?;
    let site: uuid::Uuid = match &host {
        Some(h) => sqlx::query_scalar("SELECT site_id FROM site_domain WHERE host = lower($1)")
            .bind(h)
            .fetch_optional(&db)
            .await?
            .ok_or_else(|| anyhow::anyhow!("no site answers at {h}"))?,
        None => baseline::sites::id(&db).await.map_err(|e| {
            anyhow::anyhow!("{e}: finish the installer first, or name the site with --site HOST")
        })?,
    };
    let report = baseline::demo::load(
        &db,
        site,
        baseline::demo::Options {
            force: has("--force"),
            reset: has("--reset"),
            derivatives: !has("--no-derivatives"),
        },
    )
    .await?;
    println!("{report}");
    if !report.problems.is_empty() {
        std::process::exit(1);
    }
    Ok(())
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
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    // Counts the public search keeps in memory for a moment (`search::terms::record`).
    baseline::search::terms::flush_all().await;
    Ok(())
}
