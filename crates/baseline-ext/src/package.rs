//! An extension package (`.bext`): a plain tar of
//!
//! | File | |
//! |---|---|
//! | `extension.toml` | The manifest (required) |
//! | `component.wasm` | The component, or a core module with its `baseline:ext` type section, which the host turns into a component (required) |
//! | `sample.json` | Sample values for each section type, `{"greeting": {"heading": "Hi"}}`. Checked for accessibility at install |
//! | `CHANGELOG.md` | What changed, for people |
//!
//! Anything else in the tar is ignored. A package is known by the sha256 of the whole file.
use crate::manifest::{Manifest, ManifestError};

/// The largest package accepted.
pub const MAX_PACKAGE: usize = 16 << 20;

#[derive(Clone, Debug)]
pub struct Package {
    pub sha256: String,
    pub manifest: Manifest,
    /// `extension.toml` as written.
    pub manifest_text: String,
    pub wasm: Vec<u8>,
    /// Sample values per section name (without the extension's prefix).
    pub samples: serde_json::Map<String, serde_json::Value>,
    pub changelog: String,
}

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum PackageError {
    #[error("The package is larger than 16 MB.")]
    TooLarge,
    #[error("This is not an extension package (a .bext file): {0}")]
    NotATar(&'static str),
    #[error("The package has no {0}.")]
    Missing(&'static str),
    #[error("{0}")]
    Manifest(#[from] ManifestError),
    #[error("sample.json: {0}")]
    Samples(String),
}

impl Package {
    /// Reads and checks a package.
    pub fn read(bytes: &[u8]) -> Result<Package, PackageError> {
        if bytes.len() > MAX_PACKAGE {
            return Err(PackageError::TooLarge);
        }
        let files = untar(bytes)?;
        let get = |name: &str| files.iter().find(|(n, _)| n == name).map(|(_, b)| b);
        let toml = get("extension.toml").ok_or(PackageError::Missing("extension.toml"))?;
        let manifest_text = String::from_utf8(toml.clone()).map_err(|_| {
            PackageError::Manifest(ManifestError("extension.toml is not UTF-8.".into()))
        })?;
        let manifest = Manifest::parse(&manifest_text)?;
        let wasm = get("component.wasm")
            .ok_or(PackageError::Missing("component.wasm"))?
            .clone();
        if !wasm.starts_with(b"\0asm") {
            return Err(PackageError::NotATar("component.wasm is not WebAssembly"));
        }
        let samples = match get("sample.json") {
            None => serde_json::Map::new(),
            Some(b) => match serde_json::from_slice::<serde_json::Value>(b) {
                Ok(serde_json::Value::Object(m)) => m,
                Ok(_) => return Err(PackageError::Samples("must be a JSON object".into())),
                Err(e) => return Err(PackageError::Samples(e.to_string())),
            },
        };
        for (k, v) in &samples {
            if !manifest.sections.iter().any(|s| &s.name == k) {
                return Err(PackageError::Samples(format!(
                    "{k} is not one of its sections"
                )));
            }
            if !v.is_object() {
                return Err(PackageError::Samples(format!(
                    "{k} must be an object of values"
                )));
            }
        }
        let changelog = get("CHANGELOG.md")
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        Ok(Package {
            sha256: crate::sha256_hex(bytes),
            manifest,
            manifest_text,
            wasm,
            samples,
            changelog,
        })
    }
}

/// The top-level regular files of a ustar/pax tar, by name.
fn untar(bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, PackageError> {
    let mut out = Vec::new();
    let mut at = 0;
    loop {
        let Some(h) = bytes.get(at..at + 512) else {
            return Err(PackageError::NotATar("it ends early"));
        };
        if h.iter().all(|b| *b == 0) {
            break;
        }
        let checksum = octal(&h[148..156]).ok_or(PackageError::NotATar("a header is damaged"))?;
        let sum: u64 = h
            .iter()
            .enumerate()
            .map(|(i, b)| {
                if (148..156).contains(&i) {
                    32
                } else {
                    u64::from(*b)
                }
            })
            .sum();
        if sum != checksum {
            return Err(PackageError::NotATar("a header is damaged"));
        }
        let size = octal(&h[124..136]).ok_or(PackageError::NotATar("a size is damaged"))? as usize;
        let start = at + 512;
        let end = start
            .checked_add(size)
            .filter(|e| *e <= bytes.len())
            .ok_or(PackageError::NotATar("a file runs past the end"))?;
        let kind = h[156];
        let mut name = cstr(&h[0..100]);
        if &h[257..262] == b"ustar" {
            let prefix = cstr(&h[345..500]);
            if !prefix.is_empty() {
                name = format!("{prefix}/{name}");
            }
        }
        let name = name.trim_start_matches("./").to_owned();
        let regular = kind == b'0' || kind == 0;
        // Top-level files only; skip directories, pax headers and macOS `._` files.
        if regular && !name.contains('/') && !name.starts_with("._") && !name.is_empty() {
            out.push((name, bytes[start..end].to_vec()));
        }
        at = start + size.div_ceil(512) * 512;
    }
    Ok(out)
}

fn cstr(b: &[u8]) -> String {
    let end = b.iter().position(|c| *c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).into_owned()
}

fn octal(b: &[u8]) -> Option<u64> {
    let s = cstr(b);
    let s = s.trim_matches(|c: char| c == ' ' || c == '\0');
    if s.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(s, 8).ok()
}

/// Writes a package: `files` as a ustar archive. For tools and tests.
pub fn tar(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, data) in files {
        let mut h = [0u8; 512];
        h[..name.len().min(100)].copy_from_slice(&name.as_bytes()[..name.len().min(100)]);
        h[100..107].copy_from_slice(b"0000644");
        h[108..115].copy_from_slice(b"0000000");
        h[116..123].copy_from_slice(b"0000000");
        h[124..135].copy_from_slice(format!("{:011o}", data.len()).as_bytes());
        h[136..147].copy_from_slice(b"00000000000");
        h[156] = b'0';
        h[257..263].copy_from_slice(b"ustar\0");
        h[263..265].copy_from_slice(b"00");
        h[148..156].copy_from_slice(b"        ");
        let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
        h[148..155].copy_from_slice(format!("{sum:06o}\0").as_bytes());
        out.extend_from_slice(&h);
        out.extend_from_slice(data);
        out.resize(out.len().div_ceil(512) * 512, 0);
    }
    out.resize(out.len() + 1024, 0);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const M: &str = "[extension]\nname = \"hello\"\ntitle = \"Hello\"\nversion = \"1.0.0\"\napi = \"1.0\"\n[[section]]\nname = \"greeting\"\nlabel = \"Greeting\"\n";

    #[test]
    fn a_package_round_trips() {
        let bytes = tar(&[
            ("extension.toml", M.as_bytes()),
            ("component.wasm", b"\0asm\x01\0\0\0"),
            ("sample.json", br#"{"greeting": {"heading": "Hi"}}"#),
            ("README.md", b"ignored"),
        ]);
        let p = Package::read(&bytes).unwrap();
        assert_eq!(p.manifest.extension.name, "hello");
        assert_eq!(p.wasm, b"\0asm\x01\0\0\0");
        assert_eq!(p.samples["greeting"]["heading"], "Hi");
        assert_eq!(p.sha256, crate::sha256_hex(&bytes));
    }

    #[test]
    fn broken_packages_are_refused() {
        assert!(matches!(
            Package::read(b"hello"),
            Err(PackageError::NotATar(_))
        ));
        let no_wasm = tar(&[("extension.toml", M.as_bytes())]);
        assert_eq!(
            Package::read(&no_wasm).unwrap_err(),
            PackageError::Missing("component.wasm")
        );
        let bad_sample = tar(&[
            ("extension.toml", M.as_bytes()),
            ("component.wasm", b"\0asm\x01\0\0\0"),
            ("sample.json", br#"{"nope": {}}"#),
        ]);
        assert!(matches!(
            Package::read(&bad_sample),
            Err(PackageError::Samples(_))
        ));
        let mut damaged = tar(&[("extension.toml", M.as_bytes())]);
        damaged[10] ^= 1;
        assert!(matches!(
            Package::read(&damaged),
            Err(PackageError::NotATar(_))
        ));
    }
}
