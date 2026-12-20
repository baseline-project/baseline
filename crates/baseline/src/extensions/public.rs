//! The public edition's `extensions`: read-only, with no runtime.
//!
//! The WebAssembly host (`baseline-ext`), installing, updating, tools, hooks and jobs are not
//! compiled. A visitor's page shows an extension's section or field only from the fragment the
//! management side drew at publish (`extension_fragment`, copied over in the snapshot). With no
//! fragment, it draws what the manage build draws on a visitor's request: nothing for a
//! section, the plain words for a field. Nothing is queued or stored.
//!
//! Same paths as the manage build's module (`extensions::builtin::on`, `extensions::render_section`,
//! …), so the public render path calls one API in both.
pub mod builtin;
#[path = "request.rs"]
mod request;

pub use request::{
    ALLOWED_SQL, NOT_HELD_TYPE, SECTION_TYPES_SQL, id_prefix, missed, on_request_path, request_path,
};

/// `extensions::hooks`, as far as the public pages need it.
pub mod hooks {
    pub use super::request::groups;
}

use crate::content::error::Result as CResult;
use crate::content::validate::Section;
use crate::timing;
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

/// Lowercase hex SHA-256, as `baseline_ext::sha256_hex` writes it (fragment keys must match).
fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The version of extension `name` on `site`, while it is on.
async fn live_version(conn: &mut PgConnection, site: Uuid, name: &str) -> CResult<Option<String>> {
    Ok(timing::db(
        sqlx::query_scalar(
            "SELECT version FROM extension WHERE site_id = $1 AND name = $2 AND enabled",
        )
        .bind(site)
        .bind(name)
        .fetch_optional(&mut *conn),
    )
    .await?)
}

/// An extension's section (`<ext>.<section>`), from its stored fragment only.
pub async fn render_section(
    conn: &mut PgConnection,
    site_id: Uuid,
    s: &Section,
    deps: &mut BTreeSet<String>,
) -> CResult<String> {
    let Some((ext, local)) = s.section_type.split_once('.') else {
        return Ok(String::new());
    };
    deps.insert(format!("ext:{ext}"));
    let Some(version) = live_version(conn, site_id, ext).await? else {
        return Ok(String::new());
    };
    let lang = crate::theme::page_lang()
        .map(|p| p.lang.clone())
        .unwrap_or_else(crate::content::languages::default_cached);
    let values = serde_json::to_string(&s.values)?;
    let hash = sha256_hex(format!("{local}\n{lang}\n{values}").as_bytes());
    Ok(
        request::fragment(conn, site_id, s.id, ext, &version, &hash, deps)
            .await?
            .unwrap_or_default(),
    )
}

/// An extension field type's value on an item's page: its stored fragment, else plain words.
pub async fn display_group(
    conn: &mut PgConnection,
    site: Uuid,
    item: Uuid,
    group: &crate::content::schema::FieldGroup,
    value: &serde_json::Map<String, Value>,
    deps: &mut BTreeSet<String>,
) -> CResult<String> {
    let plain = || {
        let parts: Vec<String> = value
            .values()
            .filter(|v| !v.is_null())
            .map(|v| match v {
                Value::String(s) => crate::content::html::escape(s),
                other => crate::content::html::escape(&other.to_string()),
            })
            .collect();
        parts.join(", ")
    };
    let Some((ext, local)) = group.field_type.split_once('.') else {
        return Ok(plain());
    };
    deps.insert(format!("ext:{ext}"));
    let Some(version) = live_version(conn, site, ext).await? else {
        return Ok(plain());
    };
    let lang = crate::theme::page_lang()
        .map(|p| p.lang.clone())
        .unwrap_or_else(crate::content::languages::default_cached);
    let json = Value::Object(value.clone()).to_string();
    let hash = sha256_hex(format!("field:{}:{local}\n{lang}\n{json}", group.field).as_bytes());
    Ok(
        request::fragment(conn, site, item, ext, &version, &hash, deps)
            .await?
            .unwrap_or_else(plain),
    )
}

#[cfg(test)]
mod tests {
    #[test]
    fn hash_is_lowercase_hex_sha256() {
        assert_eq!(
            super::sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
