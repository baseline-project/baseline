use std::net::SocketAddr;

const USAGE: &str = "\
usage: baseline [command]

commands:
  serve     run the server (default)
  routes    print the route manifest as JSON (see docs/performance.md)
  version   print version and git sha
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
    axum::serve(listener, app)
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    Ok(())
}
