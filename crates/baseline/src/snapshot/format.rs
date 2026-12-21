//! The snapshot file: one file, a signed manifest followed by its parts.
//!
//! ```text
//! BASELINE-SNAPSHOT 1\n
//! <manifest length in bytes, decimal>\n
//! <manifest: JSON>\n
//! <signature: base64 Ed25519 over "baseline snapshot 1\n" + the manifest bytes>\n
//! <part 1><part 2>…            each exactly the size the manifest gives, in its order
//! ```
//!
//! Parts: `site.tsv.gz` and `items.tsv.gz` (rows: `table \t key \t item \t json`),
//! `removals.txt.gz` (item ids, one a line: a delta's unpublished and deleted items) and
//! `files/<media key>` (published media files, as stored).
//!
//! The signature covers the manifest, and the manifest carries every part's size and SHA-256,
//! so one signature covers every byte. A reader checks the signature before it believes
//! anything in the manifest, then the parts' hashes before anything is written, then each part
//! again as it reads it.
use super::Error;
use super::tables::{Row, hex};
use baseline_ext::signing::{PublicKey, SecretKey};
use chrono::{DateTime, Utc};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use uuid::Uuid;

pub const MAGIC: &str = "BASELINE-SNAPSHOT 1";
/// The manifest's own version: a reader refuses any other.
pub const FORMAT: u32 = 1;
const CONTEXT: &[u8] = b"baseline snapshot 1\n";
const MAX_MANIFEST: usize = 64 << 20;

pub const SITE_PART: &str = "site.tsv.gz";
pub const ITEMS_PART: &str = "items.tsv.gz";
pub const REMOVALS_PART: &str = "removals.txt.gz";
pub const FILES: &str = "files/";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Full,
    Delta,
}

impl Kind {
    pub fn as_str(self) -> &'static str {
        match self {
            Kind::Full => "full",
            Kind::Delta => "delta",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Part {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    /// The last migration of the database it came from; the public side must be at the same.
    pub schema: i64,
    pub site: Uuid,
    pub kind: Kind,
    /// The management site's publish sequence when it was made.
    pub sequence: i64,
    /// A delta's base: the sequence the public site must be at to take it.
    pub base: Option<i64>,
    /// SHA-256 over every public row of the site once this is applied (`tables::checksum_of`).
    pub checksum: String,
    /// How many rows that checksum covers.
    pub rows: u64,
    /// The signing key's id (`PublicKey::id`), to say which key signed it when it is refused.
    pub key_id: String,
    pub created_at: DateTime<Utc>,
    pub parts: Vec<Part>,
}

/// Rows as a gzipped part.
pub fn encode_rows(rows: &[&Row]) -> Result<Vec<u8>, Error> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    for r in rows {
        let item = r.item.map_or_else(|| "-".to_owned(), |i| i.to_string());
        writeln!(gz, "{}\t{}\t{item}\t{}", r.table, r.key, r.json)?;
    }
    Ok(gz.finish()?)
}

/// A part's rows: `(table, key, item, json)`. Tables the build does not know are refused.
pub fn decode_rows(bytes: &[u8]) -> Result<Vec<Row>, Error> {
    let mut out = Vec::new();
    for line in BufReader::new(GzDecoder::new(bytes)).lines() {
        let line = line?;
        if line.is_empty() {
            continue;
        }
        let mut f = line.splitn(4, '\t');
        let (Some(table), Some(key), Some(item), Some(json)) =
            (f.next(), f.next(), f.next(), f.next())
        else {
            return Err(Error::Invalid(
                "a row line is not table, key, item and row".into(),
            ));
        };
        let table = super::tables::table(table)
            .ok_or_else(|| Error::Invalid(format!("unknown table {table:?}")))?
            .name;
        let item = match item {
            "-" => None,
            s => Some(Uuid::parse_str(s).map_err(|_| Error::Invalid("bad item id".into()))?),
        };
        out.push(Row {
            table,
            key: key.to_owned(),
            item,
            json: json.to_owned(),
        });
    }
    Ok(out)
}

pub fn encode_ids(ids: &[Uuid]) -> Result<Vec<u8>, Error> {
    let mut gz = GzEncoder::new(Vec::new(), Compression::default());
    for id in ids {
        writeln!(gz, "{id}")?;
    }
    Ok(gz.finish()?)
}

pub fn decode_ids(bytes: &[u8]) -> Result<Vec<Uuid>, Error> {
    let mut out = Vec::new();
    for line in BufReader::new(GzDecoder::new(bytes)).lines() {
        let line = line?;
        if !line.is_empty() {
            out.push(Uuid::parse_str(&line).map_err(|_| Error::Invalid("bad item id".into()))?);
        }
    }
    Ok(out)
}

/// Writes a snapshot: the parts go to a file beside `out` as they are hashed (media files can be
/// large), then the signed manifest and the parts become `out`.
pub struct Writer {
    out: PathBuf,
    body_path: PathBuf,
    body: File,
    parts: Vec<Part>,
}

impl Writer {
    pub fn create(out: &Path) -> Result<Writer, Error> {
        let body_path = out.with_extension(format!("parts-{}", Uuid::now_v7().simple()));
        let body = File::create(&body_path).map_err(|e| {
            let dir = out.parent().filter(|d| !d.as_os_str().is_empty());
            Error::Config(format!(
                "cannot write the snapshot to {}: {e}{}",
                out.display(),
                match dir {
                    Some(d) if !d.is_dir() => format!(" (there is no folder {})", d.display()),
                    _ => String::new(),
                }
            ))
        })?;
        Ok(Writer {
            out: out.to_owned(),
            body_path,
            body,
            parts: Vec::new(),
        })
    }

    pub fn part(&mut self, name: &str, bytes: &[u8]) -> Result<(), Error> {
        if self.parts.iter().any(|p| p.name == name) {
            return Ok(());
        }
        self.body.write_all(bytes)?;
        self.parts.push(Part {
            name: name.to_owned(),
            size: bytes.len() as u64,
            sha256: hex(&Sha256::digest(bytes)),
        });
        Ok(())
    }

    /// Fills in the parts, signs the manifest and writes the file. Returns the manifest.
    pub fn finish(mut self, mut manifest: Manifest, key: &SecretKey) -> Result<Manifest, Error> {
        manifest.parts = std::mem::take(&mut self.parts);
        manifest.key_id = key.public().id();
        let json = serde_json::to_vec(&manifest).map_err(|e| Error::Invalid(e.to_string()))?;
        let signature = key.sign(&signed(&json));
        self.body.flush()?;
        self.body.sync_all()?;
        let tmp = self
            .out
            .with_extension(format!("tmp-{}", Uuid::now_v7().simple()));
        let res = (|| -> Result<(), Error> {
            let mut f = std::io::BufWriter::new(File::create(&tmp)?);
            write!(f, "{MAGIC}\n{}\n", json.len())?;
            f.write_all(&json)?;
            write!(f, "\n{signature}\n")?;
            std::io::copy(&mut File::open(&self.body_path)?, &mut f)?;
            f.flush()?;
            f.get_ref().sync_all()?;
            Ok(())
        })();
        let _ = std::fs::remove_file(&self.body_path);
        if let Err(e) = res {
            let _ = std::fs::remove_file(&tmp);
            return Err(e);
        }
        std::fs::rename(&tmp, &self.out)?;
        Ok(manifest)
    }
}

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.body_path);
    }
}

fn signed(manifest: &[u8]) -> Vec<u8> {
    let mut m = CONTEXT.to_vec();
    m.extend_from_slice(manifest);
    m
}

/// A snapshot file, opened. Nothing in it is believed until [`Opened::verify`] returns.
pub struct Opened {
    path: PathBuf,
    manifest_bytes: Vec<u8>,
    signature: String,
    body_at: u64,
}

impl Opened {
    pub fn open(path: &Path) -> Result<Opened, Error> {
        let mut r = BufReader::new(File::open(path)?);
        let mut line = String::new();
        r.by_ref().take(64).read_line(&mut line)?;
        if line.trim_end_matches('\n') != MAGIC {
            return Err(Error::Invalid(format!(
                "{} is not a Baseline snapshot",
                path.display()
            )));
        }
        let mut len_line = String::new();
        r.by_ref().take(32).read_line(&mut len_line)?;
        let len: usize = len_line
            .trim_end()
            .parse()
            .map_err(|_| Error::Invalid("the manifest length is damaged".into()))?;
        if len > MAX_MANIFEST {
            return Err(Error::Invalid("the manifest is too large".into()));
        }
        let mut manifest_bytes = vec![0; len];
        r.read_exact(&mut manifest_bytes)?;
        let mut nl = [0u8; 1];
        r.read_exact(&mut nl)?;
        let mut signature = String::new();
        r.by_ref().take(256).read_line(&mut signature)?;
        if nl != *b"\n" || !signature.ends_with('\n') {
            return Err(Error::Invalid("the snapshot header is damaged".into()));
        }
        let body_at = (line.len() + len_line.len() + len + 1 + signature.len()) as u64;
        Ok(Opened {
            path: path.to_owned(),
            manifest_bytes,
            signature: signature.trim_end().to_owned(),
            body_at,
        })
    }

    /// Checks the signature with the pinned key, then reads the manifest.
    pub fn verify(&self, key: &PublicKey) -> Result<Manifest, Error> {
        key.verify(&signed(&self.manifest_bytes), &self.signature)
            .map_err(|e| {
                // Only for the message: the claimed key id is not trusted for anything.
                let claimed = serde_json::from_slice::<serde_json::Value>(&self.manifest_bytes)
                    .ok()
                    .and_then(|v| v["key_id"].as_str().map(str::to_owned))
                    .unwrap_or_default();
                Error::Signature(format!(
                    "{e} This box trusts key {}; the snapshot says it was signed by key {}.",
                    key.id(),
                    if claimed.is_empty() {
                        "(none)"
                    } else {
                        &claimed
                    }
                ))
            })?;
        let m: Manifest = serde_json::from_slice(&self.manifest_bytes)
            .map_err(|e| Error::Invalid(format!("the manifest: {e}")))?;
        if m.format != FORMAT {
            return Err(Error::Invalid(format!(
                "snapshot format {} (this build reads {FORMAT})",
                m.format
            )));
        }
        Ok(m)
    }

    /// Reads every part once and checks its size and SHA-256, and that nothing follows them.
    pub fn check_parts(&self, m: &Manifest) -> Result<(), Error> {
        let mut f = BufReader::new(File::open(&self.path)?);
        f.seek(SeekFrom::Start(self.body_at))?;
        for p in &m.parts {
            let mut h = Sha256::new();
            let n = std::io::copy(&mut f.by_ref().take(p.size), &mut HashWriter(&mut h))?;
            if n != p.size || hex(&h.finalize()) != p.sha256 {
                return Err(Error::Tampered(p.name.clone()));
            }
        }
        if f.read(&mut [0u8; 1])? != 0 {
            return Err(Error::Tampered("(bytes after the last part)".into()));
        }
        Ok(())
    }

    /// One part's bytes, checked again as they are read.
    pub fn read(&self, m: &Manifest, name: &str) -> Result<Vec<u8>, Error> {
        let mut at = self.body_at;
        for p in &m.parts {
            if p.name == name {
                let mut f = File::open(&self.path)?;
                f.seek(SeekFrom::Start(at))?;
                let mut bytes = Vec::with_capacity(p.size as usize);
                f.take(p.size).read_to_end(&mut bytes)?;
                if bytes.len() as u64 != p.size || hex(&Sha256::digest(&bytes)) != p.sha256 {
                    return Err(Error::Tampered(p.name.clone()));
                }
                return Ok(bytes);
            }
            at += p.size;
        }
        Err(Error::Invalid(format!("the snapshot has no part {name}")))
    }
}

struct HashWriter<'a>(&'a mut Sha256);

impl Write for HashWriter<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.update(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// A new signing key: `<dir>/snapshot.key` (the secret, base64, mode 0600, for the management
/// side only) and `<dir>/snapshot.pub` (the public key to pin on the public side).
pub fn keygen(dir: &Path) -> Result<(PathBuf, PathBuf, PublicKey), Error> {
    use base64::Engine;
    use rand::RngCore;
    let secret = dir.join("snapshot.key");
    let public = dir.join("snapshot.pub");
    if secret.exists() || public.exists() {
        return Err(Error::Invalid(format!(
            "{} already holds a snapshot key: move it away first",
            dir.display()
        )));
    }
    std::fs::create_dir_all(dir)?;
    let mut seed = [0u8; 32];
    rand::rng().fill_bytes(&mut seed);
    let key = SecretKey::from_seed(seed);
    let text = base64::engine::general_purpose::STANDARD.encode(seed);
    {
        let mut o = std::fs::OpenOptions::new();
        o.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            o.mode(0o600);
        }
        let mut f = o.open(&secret)?;
        writeln!(f, "{text}")?;
        f.sync_all()?;
    }
    let pk = key.public();
    std::fs::write(&public, format!("{}\n", pk.to_text()))?;
    Ok((secret, public, pk))
}

/// The secret key at `path` (as [`keygen`] writes it).
pub fn read_secret(path: &Path) -> Result<SecretKey, Error> {
    use base64::Engine;
    let text = std::fs::read_to_string(path)
        .map_err(|e| Error::Config(format!("the snapshot key {}: {e}", path.display())))?;
    let seed = base64::engine::general_purpose::STANDARD
        .decode(text.trim())
        .ok()
        .and_then(|b| <[u8; 32]>::try_from(b).ok())
        .ok_or_else(|| Error::Config(format!("{} is not a snapshot key", path.display())))?;
    Ok(SecretKey::from_seed(seed))
}

/// The pinned public key: its base64 text, or a file that holds it.
pub fn read_public(value: &str) -> Result<PublicKey, Error> {
    if let Ok(k) = PublicKey::parse(value) {
        return Ok(k);
    }
    let text = std::fs::read_to_string(value)
        .map_err(|e| Error::Config(format!("the snapshot public key {value}: {e}")))?;
    PublicKey::parse(&text).map_err(|e| Error::Config(e.to_string()))
}
