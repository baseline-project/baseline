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
