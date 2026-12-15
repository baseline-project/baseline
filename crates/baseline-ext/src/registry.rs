//! The registry: a static, signed JSON index plus package files. A file host, not a service, so
//! anyone may mirror it.
//!
//! ```text
//! <registry>/index.json           the index (below)
//! <registry>/index.json.sig       the root key's signature over index.json, base64
//! <registry>/packages/…           the .bext files, where each release's `url` says
//! ```
//!
//! ```json
//! {
//!   "format": 1,
//!   "generated_at": "2026-12-06T10:00:00Z",
//!   "publishers": [{"id": "baseline", "name": "Baseline project", "key": "<base64 Ed25519>"}],
//!   "core": {"version": "1.8.3", "security": true, "changes": ["Fixes …"], "url": "https://…"},
//!   "extensions": [{
//!     "name": "maps", "title": "Maps", "description": "…", "icon": "map", "publisher": "baseline",
//!     "releases": [{
//!       "version": "2.0.1", "api": "1.2", "sha256": "…", "size": 131072,
//!       "url": "packages/maps-2.0.1.bext", "signature": "<publisher's, over the .bext>",
//!       "security": false, "changes": ["…"], "manifest": "<extension.toml, exactly>"
//!     }]
//!   }]
//! }
//! ```
//!
//! What a site trusts, in order:
//!
//! 1. the index, because the root key signed it ([`Index::verify`]);
//! 2. each publisher's key, because the index lists it;
//! 3. a package, because its sha256 is the one the index gives, its publisher's key signed it,
//!    and its `extension.toml` is the manifest the index shows ([`Release::open`]). So what E03
//!    and E04 show (from the index) is what gets installed.
//!
//! Releases whose `api` this host can't run, or whose manifest it can't read, are left out, so
//! a site never sees a version its core can't run.
use crate::manifest::Manifest;
use crate::package::{Package, PackageError};
use crate::signing::{PublicKey, SignError};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

/// The registry root key Baseline ships: the public half only.
///
/// **A placeholder.** Its private half was thrown away when it was made, so nothing verifies
/// against it until the Baseline project's real root key replaces it here (docs/extensions.md,
/// "Replace the root key"). A server can name another root with `BASELINE_EXT_REGISTRY_KEY`.
pub const ROOT_KEY: &str = "Hzl70eCjh4uOa5NNnMjHhqQ2kAPf+MaU4kiT9ckJ06A=";

/// The placeholder itself, by value. It is never a root of trust: [`Index::verify`] refuses it
/// before looking at any signature, so "its private half was thrown away" is not something a
/// server has to take on faith. It stays here, refused, after the project's real key replaces
/// [`ROOT_KEY`].
pub const PLACEHOLDER_ROOT_KEY: &str = "Hzl70eCjh4uOa5NNnMjHhqQ2kAPf+MaU4kiT9ckJ06A=";

/// The largest index accepted.
pub const MAX_INDEX: usize = 8 << 20;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum RegistryError {
    #[error("The registry's index is not signed by the registry key. {0}")]
    Unsigned(SignError),
    #[error(
        "This server has no registry key yet: the one built in is a placeholder that nothing is signed with. Set BASELINE_EXT_REGISTRY_KEY to your registry's root key."
    )]
    Placeholder,
    #[error("The registry's index can't be read: {0}")]
    Format(String),
    #[error("This package is not the one the registry lists: {0}")]
    Package(String),
    #[error("{0}")]
    Read(#[from] PackageError),
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Index {
    pub format: u32,
    #[serde(default)]
    pub generated_at: String,
    #[serde(default)]
    pub publishers: Vec<Publisher>,
    #[serde(default)]
    pub core: Option<CoreRelease>,
    #[serde(default)]
    pub extensions: Vec<Entry>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Publisher {
    pub id: String,
    pub name: String,
    /// The publisher's Ed25519 public key, base64.
    pub key: String,
}

/// The newest Baseline release, for the core row on E04.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct CoreRelease {
    pub version: String,
    #[serde(default)]
    pub security: bool,
    #[serde(default)]
    pub changes: Vec<String>,
    /// Its release notes and how to install it.
    #[serde(default)]
    pub url: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Entry {
    pub name: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub icon: String,
    /// A publisher's id.
    pub publisher: String,
    #[serde(default)]
    pub releases: Vec<Release>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Release {
    pub version: String,
    pub api: String,
    pub sha256: String,
    #[serde(default)]
    pub size: u64,
    /// Relative to the index: `packages/maps-2.0.1.bext`.
    pub url: String,
    /// The publisher's signature over the package, base64.
    pub signature: String,
    #[serde(default)]
    pub security: bool,
    #[serde(default)]
    pub changes: Vec<String>,
    /// The package's `extension.toml`, exactly.
    pub manifest: String,
}

/// A release this host can run, with its manifest read.
#[derive(Clone, Debug)]
pub struct Runnable<'a> {
    pub entry: &'a Entry,
    pub release: &'a Release,
    /// Read from the release's `manifest`; borrowed when a caller keeps them read.
    pub manifest: std::borrow::Cow<'a, Manifest>,
    pub publisher: &'a Publisher,
}

fn fmt_err<T>(s: impl Into<String>) -> Result<T, RegistryError> {
    Err(RegistryError::Format(s.into()))
}

impl Index {
    /// Checks the root's `signature` over `bytes` (index.json as served), then reads it.
    pub fn verify(bytes: &[u8], signature: &str, root: &PublicKey) -> Result<Index, RegistryError> {
        let placeholder = PublicKey::parse(PLACEHOLDER_ROOT_KEY).ok();
        Self::verify_unless(bytes, signature, root, placeholder.as_ref())
    }

    /// [`verify`](Self::verify), refusing `never` as a root whatever it signed.
    fn verify_unless(
        bytes: &[u8],
        signature: &str,
        root: &PublicKey,
        never: Option<&PublicKey>,
    ) -> Result<Index, RegistryError> {
        if never == Some(root) {
            return Err(RegistryError::Placeholder);
        }
        if bytes.len() > MAX_INDEX {
            return fmt_err("it is larger than 8 MB");
        }
        root.verify(bytes, signature)
            .map_err(RegistryError::Unsigned)?;
        let ix: Index =
            serde_json::from_slice(bytes).map_err(|e| RegistryError::Format(e.to_string()))?;
        if ix.format != 1 {
            return fmt_err(format!(
                "format {} is newer than this Baseline reads",
                ix.format
            ));
        }
        for p in &ix.publishers {
            PublicKey::parse(&p.key).map_err(|e| RegistryError::Format(e.to_string()))?;
        }
        for e in &ix.extensions {
            if !ix.publishers.iter().any(|p| p.id == e.publisher) {
                return fmt_err(format!("{} names an unknown publisher", e.name));
            }
            for r in &e.releases {
                let hex = r.sha256.len() == 64
                    && r.sha256
                        .bytes()
                        .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
                if !hex {
                    return fmt_err(format!("{} {} has no sha256", e.name, r.version));
                }
                if !relative(&r.url) {
                    return fmt_err(format!(
                        "{} {}: a package must sit beside the index",
                        e.name, r.version
                    ));
                }
            }
        }
        Ok(ix)
    }

    pub fn publisher(&self, id: &str) -> Option<&Publisher> {
        self.publishers.iter().find(|p| p.id == id)
    }

    /// Every release of `name` this host can run, newest first.
    pub fn runnable(&self, name: &str) -> Vec<Runnable<'_>> {
        let Some(entry) = self.extensions.iter().find(|e| e.name == name) else {
            return Vec::new();
        };
        let Some(publisher) = self.publisher(&entry.publisher) else {
            return Vec::new();
        };
        let mut out: Vec<Runnable<'_>> = entry
            .releases
            .iter()
            .filter(|r| api_runs(&r.api))
            .filter_map(|r| {
                let m = Manifest::parse(&r.manifest).ok()?;
                (m.extension.name == entry.name && m.extension.version == r.version).then_some(
                    Runnable {
                        entry,
                        release: r,
                        manifest: std::borrow::Cow::Owned(m),
                        publisher,
                    },
                )
            })
            .collect();
        out.sort_by(|a, b| version_cmp(&b.release.version, &a.release.version));
        out
    }

    /// The newest release of `name` this host can run.
    pub fn latest(&self, name: &str) -> Option<Runnable<'_>> {
        self.runnable(name).into_iter().next()
    }
}

/// A path under the index, with no scheme, host, `..` or leading `/`.
fn relative(url: &str) -> bool {
    !url.is_empty()
        && !url.contains("://")
        && !url.starts_with('/')
        && !url.contains('\\')
        && !url.split('/').any(|p| p == ".." || p.is_empty())
        && url
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'/'))
}

/// Whether this host runs `api` (`1.2`): the same major, and a minor it has.
pub fn api_runs(api: &str) -> bool {
    let mut it = api.trim().split('.');
    let major: Option<u32> = it.next().and_then(|m| m.parse().ok());
    let minor: Option<u32> = match it.next() {
        Some(m) => m.parse().ok(),
        None => Some(0),
    };
    matches!((major, minor), (Some(ma), Some(mi)) if ma == crate::API_MAJOR && mi <= crate::API_MINOR)
}

impl Release {
    /// Checks a downloaded package against this release and its publisher's key, then reads
    /// it. Nothing about it is trusted until this passes.
    pub fn open(&self, publisher: &Publisher, bytes: &[u8]) -> Result<Package, RegistryError> {
        let sha = crate::sha256_hex(bytes);
        if sha != self.sha256 {
            return Err(RegistryError::Package(
                "its sha256 is not the one the registry gives".into(),
            ));
        }
        let key =
            PublicKey::parse(&publisher.key).map_err(|e| RegistryError::Package(e.to_string()))?;
        key.verify(bytes, &self.signature)
            .map_err(|e| RegistryError::Package(format!("{} {e}", publisher.name)))?;
        let pkg = Package::read(bytes)?;
        if pkg.manifest_text != self.manifest {
            return Err(RegistryError::Package(
                "its extension.toml is not the manifest the registry shows".into(),
            ));
        }
        Ok(pkg)
    }
}

/// Orders versions: `1.10.0` after `1.9.2`, and `2.0.0-beta.1` before `2.0.0`.
pub fn version_cmp(a: &str, b: &str) -> Ordering {
    fn split(v: &str) -> (Vec<u64>, Option<&str>) {
        let (core, pre) = match v.trim().split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (v.trim(), None),
        };
        (
            core.split('.').map(|p| p.parse().unwrap_or(0)).collect(),
            pre,
        )
    }
    let (ca, pa) = split(a);
    let (cb, pb) = split(b);
    ca.cmp(&cb).then_with(|| match (pa, pb) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(x), Some(y)) => {
            let xs: Vec<&str> = x.split('.').collect();
            let ys: Vec<&str> = y.split('.').collect();
            for (p, q) in xs.iter().zip(&ys) {
                let o = match (p.parse::<u64>(), q.parse::<u64>()) {
                    (Ok(m), Ok(n)) => m.cmp(&n),
                    (Ok(_), Err(_)) => Ordering::Less,
                    (Err(_), Ok(_)) => Ordering::Greater,
                    _ => p.cmp(q),
                };
                if o != Ordering::Equal {
                    return o;
                }
            }
            xs.len().cmp(&ys.len())
        }
    })
}

/// Test and tool support: builds a signed registry in memory.
pub mod build {
    use super::*;
    use crate::signing::SecretKey;

    /// One package to list: its bytes, and anything to say about it.
    pub struct Listed<'a> {
        pub bytes: &'a [u8],
        pub security: bool,
        pub changes: Vec<String>,
    }

    /// A release entry for `bytes`, signed by `key`. `url` is where it will sit.
    pub fn release(bytes: &[u8], key: &SecretKey, url: &str, l: &Listed<'_>) -> Release {
        let pkg = Package::read(bytes).expect("a package");
        Release {
            version: pkg.manifest.extension.version.clone(),
            api: pkg.manifest.extension.api.clone(),
            sha256: pkg.sha256.clone(),
            size: bytes.len() as u64,
            url: url.to_owned(),
            signature: key.sign(bytes),
            security: l.security,
            changes: l.changes.clone(),
            manifest: pkg.manifest_text,
        }
    }

    /// `index` as served, and the root's signature over it.
    pub fn sign(index: &Index, root: &SecretKey) -> (Vec<u8>, String) {
        let bytes = serde_json::to_vec_pretty(index).expect("json");
        let sig = root.sign(&bytes);
        (bytes, sig)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::tar;
    use crate::signing::SecretKey;

    fn pkg(version: &str, api: &str) -> Vec<u8> {
        let m = format!(
            "[extension]\nname = \"maps\"\ntitle = \"Maps\"\nversion = \"{version}\"\napi = \"{api}\"\n[[section]]\nname = \"map\"\nlabel = \"Map\"\n"
        );
        tar(&[
            ("extension.toml", m.as_bytes()),
            ("component.wasm", b"\0asm\x01\0\0\0"),
        ])
    }

    fn index(publisher: &SecretKey, pkgs: &[&[u8]]) -> Index {
        Index {
            format: 1,
            generated_at: String::new(),
            publishers: vec![Publisher {
                id: "acme".into(),
                name: "Acme".into(),
                key: publisher.public().to_text(),
            }],
            core: None,
            extensions: vec![Entry {
                name: "maps".into(),
                title: "Maps".into(),
                description: String::new(),
                icon: "map".into(),
                publisher: "acme".into(),
                releases: pkgs
                    .iter()
                    .enumerate()
                    .map(|(i, b)| {
                        build::release(
                            b,
                            publisher,
                            &format!("packages/maps-{i}.bext"),
                            &build::Listed {
                                bytes: b,
                                security: false,
                                changes: vec![],
                            },
                        )
                    })
                    .collect(),
            }],
        }
    }

    #[test]
    fn versions_order_like_semver() {
        assert_eq!(version_cmp("1.10.0", "1.9.2"), Ordering::Greater);
        assert_eq!(version_cmp("2.0.0-beta.1", "2.0.0"), Ordering::Less);
        assert_eq!(version_cmp("2.0.0-beta.2", "2.0.0-beta.10"), Ordering::Less);
        assert_eq!(version_cmp("1.2.3", "1.2.3"), Ordering::Equal);
    }

    #[test]
    fn only_the_root_key_vouches_for_an_index() {
        let root = SecretKey::from_seed([1; 32]);
        let acme = SecretKey::from_seed([2; 32]);
        let a = pkg("2.0.1", "1.2");
        let (bytes, sig) = build::sign(&index(&acme, &[&a]), &root);
        let ix = Index::verify(&bytes, &sig, &root.public()).unwrap();
        assert_eq!(ix.latest("maps").unwrap().release.version, "2.0.1");

        // Another key, or one changed byte, and nothing is trusted.
        let mallory = SecretKey::from_seed([3; 32]);
        assert!(matches!(
            Index::verify(&bytes, &mallory.sign(&bytes), &root.public()),
            Err(RegistryError::Unsigned(_))
        ));
        let mut changed = bytes.clone();
        let at = changed.iter().position(|b| *b == b'2').unwrap();
        changed[at] = b'9';
        assert!(matches!(
            Index::verify(&changed, &sig, &root.public()),
            Err(RegistryError::Unsigned(_))
        ));
        // The placeholder root shipped in the source verifies nothing it didn't sign.
        let shipped = PublicKey::parse(ROOT_KEY).unwrap();
        assert!(Index::verify(&bytes, &sig, &shipped).is_err());
        // And nothing it did sign either: it is refused as a root before any signature is
        // looked at. (Shown with a key we hold: an index it really signed is still refused
        // when that key is the one named as never to be trusted.)
        assert_eq!(
            Index::verify(
                &bytes,
                &sig,
                &PublicKey::parse(PLACEHOLDER_ROOT_KEY).unwrap()
            ),
            Err(RegistryError::Placeholder)
        );
        assert_eq!(
            Index::verify_unless(&bytes, &sig, &root.public(), Some(&root.public())),
            Err(RegistryError::Placeholder)
        );
        assert!(Index::verify_unless(&bytes, &sig, &root.public(), None).is_ok());
    }

    #[test]
    fn a_package_must_be_the_listed_one_signed_by_its_publisher() {
        let root = SecretKey::from_seed([1; 32]);
        let acme = SecretKey::from_seed([2; 32]);
        let a = pkg("2.0.1", "1.2");
        let (bytes, sig) = build::sign(&index(&acme, &[&a]), &root);
        let ix = Index::verify(&bytes, &sig, &root.public()).unwrap();
        let r = ix.latest("maps").unwrap();
        assert!(r.release.open(r.publisher, &a).is_ok());
        // Someone else's build of the same version.
        let b = pkg("2.0.1", "1.1");
        assert!(matches!(
            r.release.open(r.publisher, &b),
            Err(RegistryError::Package(_))
        ));
        // The right bytes, signed by another key.
        let mut forged = r.release.clone();
        forged.signature = SecretKey::from_seed([9; 32]).sign(&a);
        assert!(matches!(
            forged.open(r.publisher, &a),
            Err(RegistryError::Package(_))
        ));
    }

    #[test]
    fn versions_this_core_cant_run_are_hidden() {
        let root = SecretKey::from_seed([1; 32]);
        let acme = SecretKey::from_seed([2; 32]);
        let old = pkg("1.0.0", "1.0");
        let mut ix = index(&acme, &[&old]);
        // A release for an API this host doesn't have (it couldn't even read its manifest).
        let mut new = ix.extensions[0].releases[0].clone();
        new.version = "3.0.0".into();
        new.api = "1.99".into();
        ix.extensions[0].releases.push(new);
        let (bytes, sig) = build::sign(&ix, &root);
        let ix = Index::verify(&bytes, &sig, &root.public()).unwrap();
        assert_eq!(ix.latest("maps").unwrap().release.version, "1.0.0");
        assert!(!api_runs("2.0"));
        assert!(api_runs("1.0") && api_runs("1"));
    }

    #[test]
    fn packages_must_sit_beside_the_index() {
        assert!(relative("packages/maps-2.0.1.bext"));
        for bad in [
            "https://evil.example/x.bext",
            "/etc/passwd",
            "../x.bext",
            "a//b",
            "",
        ] {
            assert!(!relative(bad), "{bad}");
        }
    }
}
