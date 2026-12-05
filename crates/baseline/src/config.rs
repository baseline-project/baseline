/// Runtime configuration, read from the environment.
#[derive(Clone, Debug)]
pub struct Config {
    pub bind: String,
    pub database_url: String,
    /// The public origin of the admin, e.g. `https://portalder.gov`.
    pub origin: String,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        Ok(Self {
            bind: std::env::var("BASELINE_BIND").unwrap_or_else(|_| "127.0.0.1:8090".into()),
            database_url: std::env::var("DATABASE_URL")
                .map_err(|_| anyhow::anyhow!("DATABASE_URL is not set"))?,
            origin: std::env::var("BASELINE_ORIGIN")
                .unwrap_or_else(|_| "http://localhost:8090".into()),
        })
    }
}
