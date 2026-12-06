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
  config export <dir>
            write the site's configuration (T09) into <dir> as TOML files; needs DATABASE_URL
  config import <dir> [--dry-run]
            make the site's configuration match the TOML files in <dir>, in one
            transaction, after printing what changes; needs DATABASE_URL
  form-token [form]
            print a fresh public-form token for a form (machine name, default
            website_feedback), for BASELINE_FORM_TOKEN in the gates; needs DATABASE_URL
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
            println!(
                "{}",
                baseline::auth::dev::loadtest_cookie(&db, &config.origin).await?
            );
            Ok(())
        }
        Some("agent-token") => {
            let config = baseline::Config::from_env()?;
            let db = baseline::db::connect(&config.database_url).await?;
            baseline::db::migrate(&db).await?;
            println!("{}", baseline::agents::dev::loadtest_token(&db).await?);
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

/// `baseline config export|import <dir> [--dry-run]`.
async fn config_cli() -> anyhow::Result<()> {
    use baseline::configsync;
    let args: Vec<String> = std::env::args().skip(2).collect();
    let dry_run = args.iter().any(|a| a == "--dry-run");
    let rest: Vec<&String> = args.iter().filter(|a| !a.starts_with("--")).collect();
    let (Some(what), Some(dir)) = (rest.first(), rest.get(1)) else {
        eprintln!("usage: baseline config export|import <dir> [--dry-run]");
        std::process::exit(2);
    };
    let dir = std::path::PathBuf::from(dir.as_str());
    let config = baseline::Config::from_env()?;
    let db = baseline::db::connect(&config.database_url).await?;
    baseline::db::migrate(&db).await?;
    let mut c = db.acquire().await?;
    let here = configsync::snapshot(&mut c).await?;
    drop(c);
    match what.as_str() {
        "export" => {
            let n = configsync::export_dir(&here, &dir)?;
            let mut tx = db.begin().await?;
            configsync::set_base(&mut tx, &here).await?;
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
    Ok(())
}
