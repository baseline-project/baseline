//! The token in every public form: `<unix seconds>.<signature>`, where the signature is
//! HMAC-SHA256 (first 16 bytes, base64url) over `form id` and the time, with this install's
//! key (`form_secret`, made by the migration; it never leaves the server).
//!
//! **Why not a CSRF token?** A CSRF token is tied to a session, and public pages are cached and
//! shared by every visitor, so they can't carry one. They don't need one: a public form carries
//! no one's authority (no cookie is read), so there is nothing to forge on a visitor's behalf.
//! What the token does instead:
//!
//! - **It was made by us, for this form.** A post without a valid signature is dropped, so a
//!   form can't be posted to with made-up fields, and a token for one form doesn't work for
//!   another.
//! - **Not too fast.** People take seconds to fill in a form; a post under [`MIN_AGE`] after a
//!   freshly rendered page is treated as a robot (thanked, not kept).
//! - **Not too old.** A token is good for [`MAX_AGE`]. Pages with forms are re-rendered after a
//!   week (`work::refresh`), so a live page's token never comes near it; a tab left open for a
//!   month gets "send it again", with the answers kept.
//!
//! The browser's own `Origin` / `Sec-Fetch-Site` are checked too (`admin::gate::same_origin`),
//! and a honeypot field catches the simplest robots.
use base64::Engine;
use hmac::{Hmac, Mac};
use sha2::Sha256;
use std::sync::OnceLock;
use uuid::Uuid;

/// Faster than this after the page was rendered is a robot.
pub const MIN_AGE: i64 = 2;
/// Older than this, the visitor is asked to send again.
pub const MAX_AGE: i64 = 30 * 24 * 3600;
/// A clock a little ahead of ours is fine.
const SKEW: i64 = 300;

static KEY: OnceLock<[u8; 32]> = OnceLock::new();

/// The signing key, read once per process.
pub async fn key<'e>(db: impl sqlx::PgExecutor<'e>) -> sqlx::Result<[u8; 32]> {
    if let Some(k) = KEY.get() {
        return Ok(*k);
    }
    let raw: Vec<u8> =
        crate::timing::db(sqlx::query_scalar("SELECT key FROM form_secret WHERE id").fetch_one(db))
            .await?;
    let mut k = [0u8; 32];
    k.copy_from_slice(&raw[..32.min(raw.len())]);
    Ok(*KEY.get_or_init(|| k))
}

/// The key if it has been read already (rendering pages reads it first through [`key`]).
pub fn cached_key() -> Option<[u8; 32]> {
    KEY.get().copied()
}

fn sign(key: &[u8; 32], form: Uuid, at: i64) -> String {
    let mut mac = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length");
    mac.update(form.as_bytes());
    mac.update(&at.to_be_bytes());
    let out = mac.finalize().into_bytes();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(&out[..16])
}

/// A token for `form`, made at `at` (unix seconds).
pub fn make(key: &[u8; 32], form: Uuid, at: i64) -> String {
    format!("{at}.{}", sign(key, form, at))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    /// Good; this many seconds old.
    Fresh(i64),
    /// Ours, but older than [`MAX_AGE`] (or from the future).
    Stale,
    /// Not ours, or not for this form.
    Bad,
}

/// Checks `token` for `form` at `now`. The comparison takes the same time however much of the
/// signature matches.
pub fn check(key: &[u8; 32], form: Uuid, token: &str, now: i64) -> Check {
    let Some((at, sig)) = token.trim().split_once('.') else {
        return Check::Bad;
    };
    let Ok(at) = at.parse::<i64>() else {
        return Check::Bad;
    };
    let want = sign(key, form, at);
    if want.len() != sig.len()
        || want
            .bytes()
            .zip(sig.bytes())
            .fold(0u8, |acc, (a, b)| acc | (a ^ b))
            != 0
    {
        return Check::Bad;
    }
    let age = now - at;
    if !(-SKEW..=MAX_AGE).contains(&age) {
        return Check::Stale;
    }
    Check::Fresh(age.max(0))
}

/// The issued time of a token that checked out (to keep it when a form comes back with errors).
pub fn issued(token: &str) -> Option<i64> {
    token.split_once('.')?.0.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_are_for_one_form_and_a_while() {
        let k = [3u8; 32];
        let f = Uuid::now_v7();
        let t = make(&k, f, 1_000_000);
        assert_eq!(check(&k, f, &t, 1_000_010), Check::Fresh(10));
        assert_eq!(check(&k, Uuid::now_v7(), &t, 1_000_010), Check::Bad);
        assert_eq!(check(&[4u8; 32], f, &t, 1_000_010), Check::Bad);
        assert_eq!(check(&k, f, &t, 1_000_000 + MAX_AGE + 1), Check::Stale);
        assert_eq!(check(&k, f, &t, 1_000_000 - 3600), Check::Stale);
        assert_eq!(check(&k, f, "nope", 1), Check::Bad);
        assert_eq!(check(&k, f, "", 1), Check::Bad);
        let forged = format!("1000005.{}", t.split_once('.').unwrap().1);
        assert_eq!(check(&k, f, &forged, 1_000_010), Check::Bad);
        assert_eq!(issued(&t), Some(1_000_000));
    }
}
