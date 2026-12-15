//! Identity and sign-in.
//!
//! People and agents are both *principals*; authorship and audit point at a
//! principal. People sign in with a passkey, a password plus a second step
//! (TOTP or a recovery code), or OpenID Connect single sign-on. Sessions live
//! in Postgres; the cookie holds a random token and the table holds its SHA-256.
//!
//! # For other modules
//!
//! ```ignore
//! use crate::auth::{CurrentPrincipal, permissions};
//!
//! async fn handler(me: CurrentPrincipal) -> Result<Json<T>, ApiError> {
//!     me.require(permissions::PEOPLE_VIEW)?;
//!     // me.id is the principal id to store as author.
//! }
//! ```
//!
//! `Option<CurrentPrincipal>` works for pages that are fine signed out.
//!
//! # Environment
//!
//! | Variable | Default | Meaning |
//! |---|---|---|
//! | `BASELINE_SECRET_KEY` | none | 32 bytes, base64. Encrypts OIDC client secrets and TOTP secrets at rest (AES-256-GCM). Make one with `openssl rand -base64 32`. Without it, SSO providers and TOTP cannot be set up. Losing it means re-entering client secrets and re-enrolling TOTP. |
//! | `BASELINE_COOKIE_SECURE` | `true` if `BASELINE_ORIGIN` is https | Set `false` only for http://localhost. |
//! | `BASELINE_SESSION_IDLE_MINUTES` | 480 | Sign out after this long without a request. |
//! | `BASELINE_SESSION_MAX_HOURS` | 336 | Sign out this long after sign-in, whatever happens. |
//! | `BASELINE_TRUST_PROXY` | `false` | Read the client IP from `X-Forwarded-For` (rate limits, session list). |
//! | `BASELINE_SMTP_URL` | none | e.g. `smtps://user:pass@smtp.example.org:465`. Unset: mail is logged to the console. |
//! | `BASELINE_MAIL_FROM` | `Baseline <noreply@localhost>` | Sender for invitations and resets. |
//! | `BASELINE_INSTALL_TOKEN` | none | When set, the installer's first step asks for it ("Install code"). Set it on any server the internet can reach: without it, whoever opens `/install` first becomes the administrator. Make one with `openssl rand -hex 16`. |
//! | `BASELINE_SITE_NAME` | `Baseline` | Shown in passkey prompts, authenticator apps and mail. |
//!
//! # Budgets
//!
//! Every endpoint here runs in under 15ms on the server except the calls that
//! go out to an identity provider, and password hashing: Argon2id with 64 MiB,
//! 2 passes, 1 lane is about 50ms on current hardware, on purpose.
//!
//! # Rate limits
//!
//! Failed sign-ins are counted in Postgres (`auth_throttle`, unlogged) per
//! account and per IP, so the limits hold across several app servers.

pub mod audit;
pub mod config;
pub mod crypto;
pub mod dev;
pub mod error;
pub mod mailer;
pub mod mapping;
pub mod oidc;
pub mod passkey;
pub mod password;
pub mod people;
pub mod principal;
pub mod session;
pub mod templates;
pub mod throttle;
pub mod totp;

pub use config::AuthConfig;
pub use error::{ApiError, ApiJson, ApiResult};
pub use mailer::{ConsoleMailer, Email, Mailer, SmtpMailer};
pub use principal::{CurrentPrincipal, PrincipalKind, require};

use std::sync::Arc;

/// Permission strings defined by this module. Other modules add their own.
pub mod permissions {
    /// Everything.
    pub const ALL: &str = "*";
    pub const PEOPLE_VIEW: &str = "people.view";
    pub const PEOPLE_INVITE: &str = "people.invite";
    /// Change roles and departments, turn accounts off, sign people out.
    pub const PEOPLE_MANAGE: &str = "people.manage";
    pub const AGENTS_CONNECT: &str = "agents.connect";
    /// Site settings, including roles and single sign-on.
    pub const SETTINGS_CHANGE: &str = "settings.change";
    /// See agent requests and activity, and decide on requests (P10, R07).
    pub const AGENTS_REVIEW: &str = "agents.review";
    /// See content, its revisions, the trash and redirects.
    pub const CONTENT_VIEW: &str = "content.view";
    /// Create and change content, send it for review, move it to and from the trash.
    pub const CONTENT_EDIT: &str = "content.edit";
    /// Send content back to its author from review.
    pub const CONTENT_REVIEW: &str = "content.review";
    /// Publish, schedule, unpublish and archive.
    pub const CONTENT_PUBLISH: &str = "content.publish";
    /// Delete for good from the trash.
    pub const CONTENT_DELETE: &str = "content.delete";
    /// Content types, fields, sections, addresses and redirects (the Structure screens).
    pub const STRUCTURE_CHANGE: &str = "structure.change";
    /// See the media library, a file and where it is used.
    pub const MEDIA_VIEW: &str = "media.view";
    /// Upload files.
    pub const MEDIA_UPLOAD: &str = "media.upload";
    /// Change alt text, captions, focal points and crops; replace a file.
    pub const MEDIA_EDIT: &str = "media.edit";
    /// Delete files.
    pub const MEDIA_DELETE: &str = "media.delete";
    /// See the audit log (P11): every change by a person or an agent.
    pub const AUDIT_VIEW: &str = "audit.view";
    /// See the reports: site status, activity, broken links, not found, accessibility (R01–R09).
    pub const REPORTS_VIEW: &str = "reports.view";
    /// Build forms: questions, rules, where answers go (S16).
    pub const FORMS_CHANGE: &str = "forms.change";
    /// Read, export and delete what people send with forms (S15).
    pub const FORMS_SUBMISSIONS_VIEW: &str = "forms.submissions.view";

    /// The catalogue shown when editing a role (P05).
    pub const CATALOGUE: &[(&str, &str, &str)] = &[
        (
            "Content",
            CONTENT_VIEW,
            "See content, revisions and the trash",
        ),
        (
            "Content",
            CONTENT_EDIT,
            "Create and change content, and send it for review",
        ),
        ("Content", CONTENT_REVIEW, "Send content back to its author"),
        (
            "Content",
            CONTENT_PUBLISH,
            "Publish, schedule, unpublish and archive",
        ),
        ("Content", CONTENT_DELETE, "Delete content for good"),
        ("Media", MEDIA_VIEW, "See the media library"),
        ("Media", MEDIA_UPLOAD, "Upload files"),
        (
            "Media",
            MEDIA_EDIT,
            "Change alt text, captions and crops, and replace files",
        ),
        ("Media", MEDIA_DELETE, "Delete files"),
        ("People", PEOPLE_VIEW, "See the list of people"),
        ("People", PEOPLE_INVITE, "Invite people"),
        ("People", PEOPLE_MANAGE, "Change roles and departments"),
        ("Settings", AGENTS_CONNECT, "Connect agents"),
        ("Settings", SETTINGS_CHANGE, "Change site settings"),
        ("Settings", AGENTS_REVIEW, "Review what agents ask to do"),
        (
            "Reports",
            REPORTS_VIEW,
            "See site status, activity and the reports",
        ),
        (
            "Structure",
            STRUCTURE_CHANGE,
            "Change content types, sections, taxonomies, menus, listings, the page frame and addresses",
        ),
        ("Settings", AUDIT_VIEW, "See the audit log"),
        (
            "Structure",
            FORMS_CHANGE,
            "Build forms and choose where answers go",
        ),
        (
            "Structure",
            FORMS_SUBMISSIONS_VIEW,
            "Read, download and delete what people send with forms",
        ),
    ];
}

/// Everything sign-in needs at runtime. Cheap to clone.
#[derive(Clone)]
pub struct AuthState(Arc<Inner>);

pub struct Inner {
    pub config: AuthConfig,
    pub webauthn: webauthn_rs::Webauthn,
    pub mailer: Arc<dyn Mailer>,
    pub secrets: Option<crypto::SecretBox>,
    /// For outbound OIDC calls. Never follows redirects.
    pub http: reqwest::Client,
    pub oidc_cache: oidc::MetadataCache,
    /// The security headers on every response (`routes::guard`).
    pub headers: crate::routes::guard::Headers,
}

impl std::ops::Deref for AuthState {
    type Target = Inner;
    fn deref(&self) -> &Inner {
        &self.0
    }
}

impl AuthState {
    /// Build from the environment (see the module docs).
    pub fn from_env(core: &crate::Config) -> anyhow::Result<Self> {
        let config = AuthConfig::from_env(&core.origin)?;
        let mailer: Arc<dyn Mailer> = match &config.smtp_url {
            Some(url) => Arc::new(SmtpMailer::new(url, &config.mail_from)?),
            None => Arc::new(ConsoleMailer::default()),
        };
        Self::new(config, mailer)
    }

    pub fn new(config: AuthConfig, mailer: Arc<dyn Mailer>) -> anyhow::Result<Self> {
        let webauthn = webauthn_rs::WebauthnBuilder::new(&config.rp_id, &config.origin)?
            .rp_name(&config.site_name)
            .build()?;
        let secrets = config.secret_key.as_ref().map(crypto::SecretBox::new);
        let headers = crate::routes::guard::Headers::new(config.origin.scheme() == "https");
        // An identity provider is often on a private network, so that is allowed; the
        // link-local range (the cloud metadata service) never is (`crate::net`).
        let http = crate::net::Guard::inside().client_without_redirects(
            reqwest::Client::builder().timeout(std::time::Duration::from_secs(10)),
        )?;
        Ok(Self(Arc::new(Inner {
            config,
            webauthn,
            mailer,
            secrets,
            http,
            oidc_cache: oidc::MetadataCache::default(),
            headers,
        })))
    }

    /// For tests: cheap Argon2, a fixed secret key, cookies without Secure,
    /// and the console mailer.
    pub fn for_tests(origin: &str) -> Self {
        let mut config = AuthConfig::new(origin).expect("valid test origin");
        config.argon2 = argon2::Params::new(8, 1, 1, None).expect("valid argon2 params");
        config.secret_key = Some([7u8; 32]);
        config.cookie_secure = false;
        Self::new(config, Arc::new(ConsoleMailer::default())).expect("test auth state")
    }

    pub fn secrets(&self) -> ApiResult<&crypto::SecretBox> {
        self.secrets.as_ref().ok_or_else(|| {
            ApiError::unavailable(
                "secret_key_missing",
                "BASELINE_SECRET_KEY is not set, so Baseline cannot store secrets. \
                 Make one with `openssl rand -base64 32` and restart.",
            )
        })
    }
}
