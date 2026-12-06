/// Runtime configuration, read from the environment.
#[derive(Clone, Debug)]
pub struct Config {
    pub bind: String,
    pub database_url: String,
    /// The public origin of the admin, e.g. `https://portalder.gov`.
    pub origin: String,
    /// `BASELINE_EXT_ALLOW_UNSIGNED=1`: allow installing extensions that no registry has signed,
    /// such as a package file from disk (sideloading). Off by default; each one so installed is
    /// labelled Unsigned for good (E01, E02).
    pub allow_unsigned_extensions: bool,
}

impl Config {
    pub fn from_env() -> anyhow::Result<Self> {
        Ok(Self {
            bind: std::env::var("BASELINE_BIND").unwrap_or_else(|_| "127.0.0.1:8090".into()),
            database_url: std::env::var("DATABASE_URL")
                .map_err(|_| anyhow::anyhow!("DATABASE_URL is not set"))?,
            origin: std::env::var("BASELINE_ORIGIN")
                .unwrap_or_else(|_| "http://localhost:8090".into()),
            allow_unsigned_extensions: std::env::var("BASELINE_EXT_ALLOW_UNSIGNED")
                .is_ok_and(|v| matches!(v.trim(), "1" | "true" | "yes" | "on")),
        })
    }
}
