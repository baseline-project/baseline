//! Tokens, hashing and encryption at rest.
use aes_gcm::{
    Aes256Gcm, KeyInit, Nonce,
    aead::{Aead, AeadCore, OsRng},
};
use argon2::{Argon2, PasswordHash, PasswordHasher, PasswordVerifier, password_hash::SaltString};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rand::RngCore;
use sha2::{Digest, Sha256};
use std::sync::OnceLock;

/// 256 random bits, base64url. Used for session, invitation, reset and challenge tokens.
pub fn random_token() -> String {
    let mut b = [0u8; 32];
    rand::rng().fill_bytes(&mut b);
    URL_SAFE_NO_PAD.encode(b)
}

/// Tokens are stored as SHA-256. They are 256 random bits, so no salt or
/// slow hash is needed.
pub fn hash_token(token: &str) -> Vec<u8> {
    Sha256::digest(token.as_bytes()).to_vec()
}

pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// AES-256-GCM with the key from `BASELINE_SECRET_KEY`.
/// Output is a 12-byte random nonce followed by the ciphertext and tag.
pub struct SecretBox {
    cipher: Aes256Gcm,
}

impl SecretBox {
    pub fn new(key: &[u8; 32]) -> Self {
        Self {
            cipher: Aes256Gcm::new(key.into()),
        }
    }

    pub fn encrypt(&self, plain: &[u8]) -> Vec<u8> {
        let nonce = Aes256Gcm::generate_nonce(&mut OsRng);
        let mut out = nonce.to_vec();
        out.extend(
            self.cipher
                .encrypt(&nonce, plain)
                .expect("AES-GCM encryption does not fail for small inputs"),
        );
        out
    }

    pub fn decrypt(&self, data: &[u8]) -> anyhow::Result<Vec<u8>> {
        anyhow::ensure!(data.len() > 12, "ciphertext too short");
        let (nonce, ct) = data.split_at(12);
        self.cipher
            .decrypt(Nonce::from_slice(nonce), ct)
            .map_err(|_| {
                anyhow::anyhow!(
                    "could not decrypt a stored secret: was BASELINE_SECRET_KEY changed?"
                )
            })
    }
}

/// Hash a password with Argon2id. CPU-heavy: call from `spawn_blocking`.
pub fn hash_password(params: &argon2::Params, password: &str) -> anyhow::Result<String> {
    let salt = SaltString::generate(&mut OsRng);
    let a = Argon2::new(
        argon2::Algorithm::Argon2id,
        argon2::Version::V0x13,
        params.clone(),
    );
    Ok(a.hash_password(password.as_bytes(), &salt)
        .map_err(|e| anyhow::anyhow!("argon2: {e}"))?
        .to_string())
}

/// Verify a password. With no stored hash, verify against a dummy so a
/// missing account takes as long as a wrong password.
pub fn verify_password(params: &argon2::Params, stored: Option<&str>, password: &str) -> bool {
    static DUMMY: OnceLock<String> = OnceLock::new();
    let (hash, real) = match stored {
        Some(h) => (h.to_string(), true),
        None => (
            DUMMY
                .get_or_init(|| hash_password(params, "not a real password").unwrap_or_default())
                .clone(),
            false,
        ),
    };
    let Ok(parsed) = PasswordHash::new(&hash) else {
        return false;
    };
    // Parameters come from the stored hash, so old hashes keep working.
    let ok = Argon2::default()
        .verify_password(password.as_bytes(), &parsed)
        .is_ok();
    ok && real
}

const CODE_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";

/// A recovery code: 16 characters from a 32-letter alphabet (80 bits),
/// shown as `ABCD-EFGH-JKLM-NPQR`.
pub fn recovery_code() -> String {
    let mut b = [0u8; 16];
    rand::rng().fill_bytes(&mut b);
    let chars: Vec<char> = b
        .iter()
        .map(|x| CODE_ALPHABET[(*x as usize) % 32] as char)
        .collect();
    chars
        .chunks(4)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join("-")
}

/// Normalise what someone typed: case, spaces and dashes do not matter.
pub fn normalize_recovery_code(input: &str) -> String {
    input
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_uppercase())
        .collect()
}

pub fn hash_recovery_code(code: &str) -> Vec<u8> {
    Sha256::digest(normalize_recovery_code(code).as_bytes()).to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secret_box_round_trip() {
        let b = SecretBox::new(&[7u8; 32]);
        let ct = b.encrypt(b"client-secret");
        assert_ne!(&ct[12..], b"client-secret");
        assert_eq!(b.decrypt(&ct).unwrap(), b"client-secret");
        assert!(SecretBox::new(&[8u8; 32]).decrypt(&ct).is_err());
    }

    #[test]
    fn password_round_trip() {
        let p = argon2::Params::new(8, 1, 1, None).unwrap();
        let h = hash_password(&p, "correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$"));
        assert!(verify_password(&p, Some(&h), "correct horse battery"));
        assert!(!verify_password(&p, Some(&h), "wrong"));
        assert!(!verify_password(&p, None, "not a real password"));
    }

    /// `corgi test --release -p baseline argon2_cost -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn argon2_cost() {
        let p = crate::auth::config::default_argon2();
        let t = std::time::Instant::now();
        for _ in 0..5 {
            hash_password(&p, "correct horse battery staple").unwrap();
        }
        println!("argon2id default params: {:?} per hash", t.elapsed() / 5);
    }

    #[test]
    fn recovery_codes_normalise() {
        let c = recovery_code();
        assert_eq!(c.len(), 19);
        assert_eq!(
            hash_recovery_code(&c),
            hash_recovery_code(&c.to_lowercase().replace('-', " "))
        );
    }
}
