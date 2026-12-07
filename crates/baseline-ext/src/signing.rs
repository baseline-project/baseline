//! Ed25519 keys and signatures, minisign-style: a key is 32 bytes, a signature 64, both written
//! as base64. A key is known by its id, the first 8 bytes of the sha256 of the key, as hex.
//!
//! Two kinds of key sign things for extensions (docs/extensions.md, "Signing"):
//!
//! - the **registry root key** signs the index, which lists every publisher and its key.
//!   Baseline ships the root's public half ([`crate::registry::ROOT_KEY`]);
//! - each **publisher key** signs that publisher's packages (the `.bext` bytes).
use base64::Engine;
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};

const B64: base64::engine::GeneralPurpose = base64::engine::general_purpose::STANDARD;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum SignError {
    #[error("{0} is not an Ed25519 public key.")]
    BadKey(String),
    #[error("The signature is damaged.")]
    BadSignature,
    #[error("The signature does not match: the file was changed, or someone else signed it.")]
    Mismatch,
}

/// The public half of a key, which checks signatures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicKey(VerifyingKey);

impl PublicKey {
    /// From its base64 text (44 characters).
    pub fn parse(text: &str) -> Result<PublicKey, SignError> {
        let t = text.trim();
        let bytes = B64.decode(t).map_err(|_| SignError::BadKey(short(t)))?;
        let arr: [u8; 32] = bytes.try_into().map_err(|_| SignError::BadKey(short(t)))?;
        VerifyingKey::from_bytes(&arr)
            .map(PublicKey)
            .map_err(|_| SignError::BadKey(short(t)))
    }

    /// Its base64 text.
    pub fn to_text(&self) -> String {
        B64.encode(self.0.to_bytes())
    }

    /// Its id: 16 hex digits.
    pub fn id(&self) -> String {
        crate::sha256_hex(&self.0.to_bytes())[..16].to_owned()
    }

    /// Checks `signature` (base64) over `message`. Strict: no malleable or weak-key forms.
    pub fn verify(&self, message: &[u8], signature: &str) -> Result<(), SignError> {
        let bytes = B64
            .decode(signature.trim())
            .map_err(|_| SignError::BadSignature)?;
        let arr: [u8; 64] = bytes.try_into().map_err(|_| SignError::BadSignature)?;
        let sig = ed25519_dalek::Signature::from_bytes(&arr);
        self.0
            .verify_strict(message, &sig)
            .map_err(|_| SignError::Mismatch)
    }
}

fn short(t: &str) -> String {
    let s: String = t.chars().take(16).collect();
    if t.chars().count() > 16 {
        format!("{s}…")
    } else {
        s
    }
}

/// The private half of a key. Baseline never holds one; this is for the tools that sign
/// registries and packages, and for tests.
pub struct SecretKey(SigningKey);

impl SecretKey {
    /// From 32 bytes of secret. Take them from a cryptographic random source.
    pub fn from_seed(seed: [u8; 32]) -> SecretKey {
        SecretKey(SigningKey::from_bytes(&seed))
    }

    pub fn public(&self) -> PublicKey {
        PublicKey(self.0.verifying_key())
    }

    /// Signs `message`; the signature as base64.
    pub fn sign(&self, message: &[u8]) -> String {
        B64.encode(self.0.sign(message).to_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signature_checks_out_and_a_change_does_not() {
        let k = SecretKey::from_seed([7; 32]);
        let pk = PublicKey::parse(&k.public().to_text()).unwrap();
        assert_eq!(pk.id().len(), 16);
        let sig = k.sign(b"index");
        assert_eq!(pk.verify(b"index", &sig), Ok(()));
        assert_eq!(pk.verify(b"indeX", &sig), Err(SignError::Mismatch));
        let other = SecretKey::from_seed([8; 32]).public();
        assert_eq!(other.verify(b"index", &sig), Err(SignError::Mismatch));
        assert_eq!(pk.verify(b"index", "nope"), Err(SignError::BadSignature));
        assert!(matches!(
            PublicKey::parse("AAAA"),
            Err(SignError::BadKey(_))
        ));
    }

    /// RFC 8032, test 1: plain Ed25519, so `openssl pkeyutl -sign -rawin` signatures check out.
    #[test]
    fn it_is_standard_ed25519() {
        let seed: [u8; 32] = [
            157, 97, 177, 157, 239, 253, 90, 96, 186, 132, 74, 244, 146, 236, 44, 196, 68, 73, 197,
            105, 123, 50, 105, 25, 112, 59, 172, 3, 28, 174, 127, 96,
        ];
        let k = SecretKey::from_seed(seed);
        assert_eq!(
            k.public().to_text(),
            "11qYAYKxCrfVS/7TyWQHOg7hcvPapiMlrwIaaPcHURo="
        );
        let sig = "5VZDAMNgrHKQhuLMgG6CioSHfx645dl02HPgZSJJAVVfuIIVkKM7rMYeOXAc+bRr0lv18FlbviRlUUFDjnoQCw==";
        assert_eq!(k.sign(b""), sig);
        assert_eq!(k.public().verify(b"", sig), Ok(()));
    }
}
