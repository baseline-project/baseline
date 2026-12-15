use anyhow::Context;
use base64::Engine;
use chrono::Duration;
use url::Url;

/// Sign-in settings. See the `auth` module docs for the environment variables.
#[derive(Clone, Debug)]
pub struct AuthConfig {
    /// Public origin of the admin, e.g. `https://portalder.gov`.
    pub origin: Url,
    /// WebAuthn relying party id: the origin's host.
    pub rp_id: String,
    pub site_name: String,
    pub cookie_secure: bool,
    pub session_idle: Duration,
    pub session_max: Duration,
    pub secret_key: Option<[u8; 32]>,
    pub argon2: argon2::Params,
    pub trust_proxy: bool,
    /// Failed sign-ins allowed per account in one window.
    pub throttle_per_account: i32,
    /// Failed sign-ins allowed per IP in one window.
    pub throttle_per_ip: i32,
    pub throttle_window: Duration,
    pub invitation_ttl: Duration,
    pub reset_ttl: Duration,
    pub smtp_url: Option<String>,
    pub mail_from: String,
    /// `BASELINE_INSTALL_TOKEN`: when set, step 1 of the installer asks for it, so a stranger
    /// who finds a new server first cannot make themselves its administrator.
    pub install_token: Option<String>,
}

/// Argon2id: 64 MiB, 2 passes, 1 lane. About 50ms per hash on a current
/// server core; that cost is the point. Memory per concurrent sign-in is 64 MiB.
pub fn default_argon2() -> argon2::Params {
    argon2::Params::new(64 * 1024, 2, 1, None).expect("valid argon2 params")
}

fn env_bool(name: &str) -> Option<bool> {
    std::env::var(name)
        .ok()
        .map(|v| matches!(v.trim(), "1" | "true" | "yes" | "on"))
}

fn env_i64(name: &str, default: i64) -> anyhow::Result<i64> {
    match std::env::var(name) {
        Ok(v) => v
            .trim()
            .parse()
            .with_context(|| format!("{name} must be a number")),
        Err(_) => Ok(default),
    }
}

impl AuthConfig {
    pub fn from_env(origin: &str) -> anyhow::Result<Self> {
        let mut c = Self::new(origin)?;
        if let Some(secure) = env_bool("BASELINE_COOKIE_SECURE") {
            c.cookie_secure = secure;
        }
        c.session_idle = Duration::minutes(env_i64("BASELINE_SESSION_IDLE_MINUTES", 480)?);
        c.session_max = Duration::hours(env_i64("BASELINE_SESSION_MAX_HOURS", 336)?);
        c.trust_proxy = env_bool("BASELINE_TRUST_PROXY").unwrap_or(false);
        c.smtp_url = std::env::var("BASELINE_SMTP_URL")
            .ok()
            .filter(|s| !s.is_empty());
        if let Ok(from) = std::env::var("BASELINE_MAIL_FROM") {
            c.mail_from = from;
        }
        c.install_token = std::env::var("BASELINE_INSTALL_TOKEN")
            .ok()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty());
        if let Ok(name) = std::env::var("BASELINE_SITE_NAME") {
            c.site_name = name;
        }
        if let Ok(key) = std::env::var("BASELINE_SECRET_KEY") {
            c.secret_key = Some(parse_secret_key(&key)?);
        } else {
            tracing::warn!(
                "BASELINE_SECRET_KEY is not set: single sign-on providers and TOTP cannot be set up"
            );
        }
        Ok(c)
    }

    /// Defaults for an origin, with nothing read from the environment.
    pub fn new(origin: &str) -> anyhow::Result<Self> {
        let origin = Url::parse(origin).context("BASELINE_ORIGIN is not a valid URL")?;
        let rp_id = origin
            .host_str()
            .context("BASELINE_ORIGIN has no host")?
            .to_string();
        Ok(Self {
            cookie_secure: origin.scheme() == "https",
            rp_id,
            origin,
            site_name: "Baseline".into(),
            session_idle: Duration::minutes(480),
            session_max: Duration::hours(336),
            secret_key: None,
            argon2: default_argon2(),
            trust_proxy: false,
            throttle_per_account: 10,
            throttle_per_ip: 100,
            throttle_window: Duration::minutes(15),
            invitation_ttl: Duration::days(7),
            reset_ttl: Duration::minutes(30),
            smtp_url: None,
            mail_from: "Baseline <noreply@localhost>".into(),
            install_token: None,
        })
    }

    /// Whether `given` is the install code. Always true when no `BASELINE_INSTALL_TOKEN` is set.
    pub fn install_code_matches(&self, given: &str) -> bool {
        match &self.install_token {
            None => true,
            Some(expected) => super::crypto::constant_time_eq(
                &super::crypto::hash_token(expected),
                &super::crypto::hash_token(given.trim()),
            ),
        }
    }

    /// Base URL with no trailing slash, for links in mail.
    pub fn base(&self) -> String {
        self.origin.as_str().trim_end_matches('/').to_string()
    }
}

pub fn parse_secret_key(s: &str) -> anyhow::Result<[u8; 32]> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(s.trim())
        .context("BASELINE_SECRET_KEY must be base64 (make one with `openssl rand -base64 32`)")?;
    bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("BASELINE_SECRET_KEY must decode to exactly 32 bytes"))
}
