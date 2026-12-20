//! Settings values: one JSON object per page in `site_setting`, read with defaults.
//!
//! Each page's value is a struct with `#[serde(default)]`, so a key that was never saved, or
//! saved before a field existed, reads as the defaults.
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sqlx::PgExecutor;
use uuid::Uuid;

pub trait Setting: Serialize + DeserializeOwned + Default {
    const KEY: &'static str;
    /// The install's, the same on every site (sign-in, email, privacy). Otherwise each site has
    /// its own (`crate::sites`).
    const INSTALL: bool = false;
}

/// The keys [`Setting::INSTALL`] marks (migration 0880 lists the same).
pub const INSTALL_KEYS: &[&str] = &["sign_in", "email", "privacy"];

/// The site a setting is read from and written to: `None` for the install's own.
fn site_of<T: Setting>() -> Option<Uuid> {
    if T::INSTALL {
        None
    } else {
        crate::sites::current()
    }
}

pub async fn get<'e, T: Setting>(db: impl PgExecutor<'e>) -> T {
    let v: Option<serde_json::Value> = crate::timing::db(
        sqlx::query_scalar(
            "SELECT value FROM site_setting
              WHERE key = $1
                AND site_id IS NOT DISTINCT FROM (CASE WHEN $2 THEN NULL ELSE COALESCE($3, site_only()) END)",
        )
        .bind(T::KEY)
        .bind(T::INSTALL)
        .bind(site_of::<T>())
        .fetch_optional(db),
    )
    .await
    .ok()
    .flatten();
    v.and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default()
}

pub async fn put<'e, T: Setting>(db: impl PgExecutor<'e>, value: &T, by: Uuid) -> sqlx::Result<()> {
    let v = serde_json::to_value(value).map_err(|e| sqlx::Error::Encode(Box::new(e)))?;
    // Before install a site's settings wait with no site; the first site claims them.
    let sql = if T::INSTALL {
        "INSERT INTO site_setting (key, value, updated_by, site_id) VALUES ($1, $2, $3, $4)
         ON CONFLICT (key) WHERE site_id IS NULL DO UPDATE SET value = excluded.value,
            updated_by = excluded.updated_by, updated_at = now()"
    } else {
        "WITH here AS (SELECT COALESCE($4, site_only()) AS site),
              upd AS (UPDATE site_setting s SET value = $2, updated_by = $3, updated_at = now()
                        FROM here WHERE s.key = $1 AND s.site_id IS NOT DISTINCT FROM here.site
                      RETURNING 1)
         INSERT INTO site_setting (key, value, updated_by, site_id)
         SELECT $1, $2, $3, here.site FROM here WHERE NOT EXISTS (SELECT 1 FROM upd)"
    };
    crate::timing::db(
        sqlx::query(sql)
            .bind(T::KEY)
            .bind(v)
            .bind(by)
            .bind(site_of::<T>())
            .execute(db),
    )
    .await?;
    Ok(())
}

/// T01: what isn't on the `site` row.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Basics {
    pub language: String,
    pub home_item: Option<Uuid>,
    /// `open` or `signed_in`.
    pub visibility: String,
    /// The picture shown when a page with none of its own is shared (a media id).
    pub share_image: Option<Uuid>,
}

impl Default for Basics {
    fn default() -> Self {
        Basics {
            language: "en".into(),
            home_item: None,
            visibility: "open".into(),
            share_image: None,
        }
    }
}

impl Setting for Basics {
    const KEY: &'static str = "basics";
}

/// T03: which kinds of formatting editors may use in formatted text.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Formats {
    pub headings: bool,
    pub bold: bool,
    pub links: bool,
    pub lists: bool,
    pub quotes: bool,
}

impl Default for Formats {
    fn default() -> Self {
        Formats {
            headings: true,
            bold: true,
            links: true,
            lists: true,
            quotes: true,
        }
    }
}

impl Setting for Formats {
    const KEY: &'static str = "text_formats";
}

/// T05.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SearchSettings {
    /// Content types in the index; `None` means every type.
    pub types: Option<Vec<String>>,
    /// Read PDFs for words. TODO(search): not indexed yet; the box is shown off and disabled.
    pub files: bool,
    pub last_rebuild_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_rebuild_count: i64,
}

impl Setting for SearchSettings {
    const KEY: &'static str = "search";
}

/// T06.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Cache {
    pub enabled: bool,
    /// How long an edge or browser may keep a public page, in seconds.
    pub ttl_secs: i64,
    pub images_auto: bool,
    /// `small`, `balanced` or `sharp`.
    pub quality: String,
    pub last_purge_at: Option<chrono::DateTime<chrono::Utc>>,
    pub purges_24h: Vec<chrono::DateTime<chrono::Utc>>,
}

impl Default for Cache {
    fn default() -> Self {
        Cache {
            enabled: true,
            ttl_secs: 900,
            images_auto: true,
            quality: "balanced".into(),
            last_purge_at: None,
            purges_24h: Vec::new(),
        }
    }
}

impl Setting for Cache {
    const KEY: &'static str = "cache";
}

/// T07.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct EmailSettings {
    pub sender_name: String,
    pub sender_address: String,
    pub last_test_to: String,
    pub last_test_at: Option<chrono::DateTime<chrono::Utc>>,
    pub last_test_ok: bool,
    pub last_test_message: String,
    pub last_sent_at: Option<chrono::DateTime<chrono::Utc>>,
}

impl Setting for EmailSettings {
    const KEY: &'static str = "email";
    const INSTALL: bool = true;
}

/// T08.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Mcp {
    pub enabled: bool,
    /// The policy a new agent starts with: `read_only`, `suggest`, `draft` or `act_alone`.
    pub default_policy: String,
    /// Requests a minute for each agent; 0 is no limit.
    pub rate_limit: i64,
}

impl Default for Mcp {
    fn default() -> Self {
        Mcp {
            enabled: true,
            default_policy: "suggest".into(),
            // No limit until someone sets one: agents' hourly action limits still apply.
            rate_limit: 0,
        }
    }
}

impl Setting for Mcp {
    const KEY: &'static str = "mcp";
}

/// T11.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Privacy {
    pub activity_days: i64,
    pub audit_days: i64,
    pub submissions_days: i64,
    /// Old revisions kept per page (published ones are always kept); 0 keeps all.
    pub revisions_keep: i64,
    pub trash_days: i64,
    pub analytics: bool,
    pub cookie_text: String,
}

impl Default for Privacy {
    fn default() -> Self {
        Privacy {
            activity_days: 90,
            audit_days: 730,
            submissions_days: 365,
            revisions_keep: 50,
            trash_days: 30,
            analytics: false,
            cookie_text: "This site uses only the cookies it needs to work. We do not track you across other sites.".into(),
        }
    }
}

impl Setting for Privacy {
    const KEY: &'static str = "privacy";
    const INSTALL: bool = true;
}

/// T12 sign-in rules that are not about single sign-on.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SignIn {
    /// Every password account must add an authenticator app at sign-in. Off: people may choose
    /// "Set up later" (G02).
    pub require_second_step: bool,
}

impl Setting for SignIn {
    const KEY: &'static str = "sign_in";
    const INSTALL: bool = true;
}
