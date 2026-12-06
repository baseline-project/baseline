//! Where media bytes live: a local directory or an S3-compatible bucket.
//!
//! Keys are content-addressed paths made by [`super::keys`]: `o/ab/<sha256>.jpg` for an
//! original, `d/cd/<hash>.avif` for a derivative. A key's bytes never change, so a `put` of a
//! key that exists can be skipped and every public URL can be cached for a year.
//!
//! | Variable | Meaning |
//! |---|---|
//! | `BASELINE_MEDIA_DIR` | Local store directory (default `./media`). Used unless the S3 bucket is set. |
//! | `BASELINE_MEDIA_S3_BUCKET` | Use an S3-compatible bucket instead. |
//! | `BASELINE_MEDIA_S3_ENDPOINT` | e.g. `https://s3.us-east-1.amazonaws.com`, `https://<account>.r2.cloudflarestorage.com`, `http://127.0.0.1:9000` (path-style requests). |
//! | `BASELINE_MEDIA_S3_REGION` | Default `us-east-1` (`auto` for R2). |
//! | `BASELINE_MEDIA_S3_ACCESS_KEY`, `BASELINE_MEDIA_S3_SECRET_KEY` | Credentials. |
//! | `BASELINE_MEDIA_PUBLIC_URL` | Optional. Serve files from here (a CDN or public bucket) instead of `/media/…` on this server. |
//!
//! The S3 client is a minimal AWS Signature Version 4 implementation over `reqwest` (PUT, GET,
//! HEAD, DELETE), so no SDK is needed.

use axum::body::Bytes;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// A place to keep media files.
pub trait Store: Send + Sync {
    /// Store `bytes` at `key`. Writing a key that exists replaces it with the same bytes.
    fn put<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        content_type: &'a str,
    ) -> BoxFuture<'a, io::Result<()>>;
    /// The bytes at `key`, or `None`.
    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, io::Result<Option<Bytes>>>;
    fn exists<'a>(&'a self, key: &'a str) -> BoxFuture<'a, io::Result<bool>>;
    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, io::Result<()>>;
    /// A short name for logs and the health of the store: `local:/srv/media`, `s3:bucket`.
    fn describe(&self) -> String;
}

/// A directory on this machine.
pub struct LocalStore {
    root: PathBuf,
}

impl LocalStore {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        LocalStore { root: root.into() }
    }

    fn path(&self, key: &str) -> io::Result<PathBuf> {
        if !super::keys::valid(key) {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad media key"));
        }
        Ok(self.root.join(key))
    }
}

impl Store for LocalStore {
    fn put<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        _content_type: &'a str,
    ) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            let path = self.path(key)?;
            if let Some(dir) = path.parent() {
                tokio::fs::create_dir_all(dir).await?;
            }
            // Write beside it and rename, so a reader never sees half a file.
            let tmp = path.with_extension(format!("tmp-{}", uuid::Uuid::now_v7().simple()));
            tokio::fs::write(&tmp, &bytes).await?;
            tokio::fs::rename(&tmp, &path).await
        })
    }

    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, io::Result<Option<Bytes>>> {
        Box::pin(async move {
            match tokio::fs::read(self.path(key)?).await {
                Ok(b) => Ok(Some(Bytes::from(b))),
                Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e),
            }
        })
    }

    fn exists<'a>(&'a self, key: &'a str) -> BoxFuture<'a, io::Result<bool>> {
        Box::pin(async move { tokio::fs::try_exists(self.path(key)?).await })
    }

    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            match tokio::fs::remove_file(self.path(key)?).await {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            }
        })
    }

    fn describe(&self) -> String {
        format!("local:{}", self.root.display())
    }
}

/// An S3-compatible bucket, path-style (`<endpoint>/<bucket>/<key>`).
pub struct S3Store {
    pub endpoint: String,
    pub bucket: String,
    pub region: String,
    pub access_key: String,
    pub secret_key: String,
    http: reqwest::Client,
    /// Only media keys (`keys::valid`). Off for the backup store (`backups`), whose keys are
    /// `backups/<id>.tar.gz`.
    media_keys: bool,
}

impl S3Store {
    pub fn new(
        endpoint: &str,
        bucket: &str,
        region: &str,
        access_key: &str,
        secret_key: &str,
    ) -> Self {
        S3Store {
            endpoint: endpoint.trim_end_matches('/').to_string(),
            bucket: bucket.to_string(),
            region: region.to_string(),
            access_key: access_key.to_string(),
            secret_key: secret_key.to_string(),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(120))
                .build()
                .unwrap_or_default(),
            media_keys: true,
        }
    }

    /// Accepts any key without `..` (for backups), not only media keys.
    pub fn any_keys(mut self) -> Self {
        self.media_keys = false;
        self
    }

    async fn send(
        &self,
        method: reqwest::Method,
        key: &str,
        body: Option<(Bytes, &str)>,
    ) -> io::Result<reqwest::Response> {
        let ok = if self.media_keys {
            super::keys::valid(key)
        } else {
            !key.is_empty()
                && !key
                    .split('/')
                    .any(|p| p.is_empty() || p == "." || p == "..")
                && key
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'/' | b'.' | b'-' | b'_'))
        };
        if !ok {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "bad store key"));
        }
        let url = url::Url::parse(&format!("{}/{}/{}", self.endpoint, self.bucket, key))
            .map_err(io::Error::other)?;
        let host = match url.port() {
            Some(p) => format!("{}:{p}", url.host_str().unwrap_or_default()),
            None => url.host_str().unwrap_or_default().to_string(),
        };
        let now = chrono::Utc::now();
        let payload_hash = hex(&Sha256::digest(
            body.as_ref().map(|(b, _)| b.as_ref()).unwrap_or(b""),
        ));
        let mut headers = vec![
            ("host".to_string(), host),
            ("x-amz-content-sha256".to_string(), payload_hash.clone()),
            (
                "x-amz-date".to_string(),
                now.format("%Y%m%dT%H%M%SZ").to_string(),
            ),
        ];
        if let Some((_, ct)) = &body {
            headers.push(("content-type".to_string(), ct.to_string()));
        }
        let auth = sign_v4(&SignInput {
            method: method.as_str(),
            path: url.path(),
            query: "",
            headers: &headers,
            payload_hash: &payload_hash,
            region: &self.region,
            access_key: &self.access_key,
            secret_key: &self.secret_key,
            now,
        });
        let mut req = self.http.request(method, url);
        for (k, v) in &headers {
            if k != "host" {
                req = req.header(k, v);
            }
        }
        req = req.header("authorization", auth);
        if let Some((b, _)) = body {
            req = req.body(b);
        }
        req.send().await.map_err(io::Error::other)
    }
}

fn s3_error(op: &str, status: reqwest::StatusCode) -> io::Error {
    io::Error::other(format!("S3 {op} answered {status}"))
}

impl Store for S3Store {
    fn put<'a>(
        &'a self,
        key: &'a str,
        bytes: Bytes,
        content_type: &'a str,
    ) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            let res = self
                .send(reqwest::Method::PUT, key, Some((bytes, content_type)))
                .await?;
            if res.status().is_success() {
                Ok(())
            } else {
                Err(s3_error("PUT", res.status()))
            }
        })
    }

    fn get<'a>(&'a self, key: &'a str) -> BoxFuture<'a, io::Result<Option<Bytes>>> {
        Box::pin(async move {
            let res = self.send(reqwest::Method::GET, key, None).await?;
            match res.status() {
                s if s.is_success() => Ok(Some(res.bytes().await.map_err(io::Error::other)?)),
                reqwest::StatusCode::NOT_FOUND => Ok(None),
                s => Err(s3_error("GET", s)),
            }
        })
    }

    fn exists<'a>(&'a self, key: &'a str) -> BoxFuture<'a, io::Result<bool>> {
        Box::pin(async move {
            let res = self.send(reqwest::Method::HEAD, key, None).await?;
            match res.status() {
                s if s.is_success() => Ok(true),
                reqwest::StatusCode::NOT_FOUND => Ok(false),
                s => Err(s3_error("HEAD", s)),
            }
        })
    }

    fn delete<'a>(&'a self, key: &'a str) -> BoxFuture<'a, io::Result<()>> {
        Box::pin(async move {
            let res = self.send(reqwest::Method::DELETE, key, None).await?;
            if res.status().is_success() || res.status() == reqwest::StatusCode::NOT_FOUND {
                Ok(())
            } else {
                Err(s3_error("DELETE", res.status()))
            }
        })
    }

    fn describe(&self) -> String {
        format!("s3:{}", self.bucket)
    }
}

pub(crate) fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(b.len() * 2);
    for x in b {
        let _ = write!(s, "{x:02x}");
    }
    s
}

fn hmac(key: &[u8], msg: &[u8]) -> Vec<u8> {
    let mut m = <Hmac<Sha256> as Mac>::new_from_slice(key).expect("any key length");
    m.update(msg);
    m.finalize().into_bytes().to_vec()
}

/// What a SigV4 signature covers.
pub struct SignInput<'a> {
    pub method: &'a str,
    /// Already URI-encoded, as sent.
    pub path: &'a str,
    /// Canonical query string (sorted, encoded), or "".
    pub query: &'a str,
    /// Lower-case names. Every one is signed.
    pub headers: &'a [(String, String)],
    pub payload_hash: &'a str,
    pub region: &'a str,
    pub access_key: &'a str,
    pub secret_key: &'a str,
    pub now: chrono::DateTime<chrono::Utc>,
}

/// The `Authorization` header value for an S3 request (AWS Signature Version 4).
pub fn sign_v4(i: &SignInput) -> String {
    let amz_date = i.now.format("%Y%m%dT%H%M%SZ").to_string();
    let day = i.now.format("%Y%m%d").to_string();
    let mut hs: Vec<(String, String)> = i
        .headers
        .iter()
        .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    hs.sort();
    let canonical_headers: String = hs.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let signed: Vec<&str> = hs.iter().map(|(k, _)| k.as_str()).collect();
    let signed = signed.join(";");
    let canonical = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        i.method, i.path, i.query, canonical_headers, signed, i.payload_hash
    );
    let scope = format!("{day}/{}/s3/aws4_request", i.region);
    let to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex(&Sha256::digest(canonical.as_bytes()))
    );
    let k = hmac(format!("AWS4{}", i.secret_key).as_bytes(), day.as_bytes());
    let k = hmac(&k, i.region.as_bytes());
    let k = hmac(&k, b"s3");
    let k = hmac(&k, b"aws4_request");
    let sig = hex(&hmac(&k, to_sign.as_bytes()));
    format!(
        "AWS4-HMAC-SHA256 Credential={}/{scope},SignedHeaders={signed},Signature={sig}",
        i.access_key
    )
}

/// The store configured by the environment (see the module docs).
pub fn from_env() -> Box<dyn Store> {
    let var = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    if let Some(bucket) = var("BASELINE_MEDIA_S3_BUCKET") {
        let endpoint = var("BASELINE_MEDIA_S3_ENDPOINT")
            .unwrap_or_else(|| "https://s3.us-east-1.amazonaws.com".into());
        return Box::new(S3Store::new(
            &endpoint,
            &bucket,
            &var("BASELINE_MEDIA_S3_REGION").unwrap_or_else(|| "us-east-1".into()),
            &var("BASELINE_MEDIA_S3_ACCESS_KEY").unwrap_or_default(),
            &var("BASELINE_MEDIA_S3_SECRET_KEY").unwrap_or_default(),
        ));
    }
    let dir = var("BASELINE_MEDIA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(default_dir);
    Box::new(LocalStore::new(dir))
}

#[cfg(not(test))]
fn default_dir() -> PathBuf {
    PathBuf::from("media")
}

/// Tests keep their files out of the working tree.
#[cfg(test)]
fn default_dir() -> PathBuf {
    std::env::temp_dir().join("baseline-media-tests")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// AWS's documented example: GET /test.txt with a Range header (S3 API reference,
    /// "Signature Calculations for the Authorization Header", example 1).
    #[test]
    fn sigv4_matches_the_aws_example() {
        let empty = hex(&Sha256::digest(b""));
        let headers = vec![
            (
                "host".to_string(),
                "examplebucket.s3.amazonaws.com".to_string(),
            ),
            ("range".to_string(), "bytes=0-9".to_string()),
            ("x-amz-content-sha256".to_string(), empty.clone()),
            ("x-amz-date".to_string(), "20130524T000000Z".to_string()),
        ];
        let auth = sign_v4(&SignInput {
            method: "GET",
            path: "/test.txt",
            query: "",
            headers: &headers,
            payload_hash: &empty,
            region: "us-east-1",
            access_key: "AKIAIOSFODNN7EXAMPLE",
            secret_key: "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY",
            now: chrono::DateTime::parse_from_rfc3339("2013-05-24T00:00:00Z")
                .unwrap()
                .to_utc(),
        });
        assert_eq!(
            auth,
            "AWS4-HMAC-SHA256 Credential=AKIAIOSFODNN7EXAMPLE/20130524/us-east-1/s3/aws4_request,\
             SignedHeaders=host;range;x-amz-content-sha256;x-amz-date,\
             Signature=f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41"
        );
    }

    #[tokio::test]
    async fn local_store_round_trip() {
        let dir = std::env::temp_dir().join(format!("bl-store-{}", uuid::Uuid::now_v7()));
        let s = LocalStore::new(&dir);
        let key = "o/ab/abcdef0123456789abcdef.jpg";
        assert!(!s.exists(key).await.unwrap());
        s.put(key, Bytes::from_static(b"hello"), "image/jpeg")
            .await
            .unwrap();
        assert!(s.exists(key).await.unwrap());
        assert_eq!(
            s.get(key).await.unwrap().unwrap(),
            Bytes::from_static(b"hello")
        );
        s.delete(key).await.unwrap();
        assert_eq!(s.get(key).await.unwrap(), None);
        assert!(s.put("../x", Bytes::new(), "").await.is_err());
        let _ = std::fs::remove_dir_all(dir);
    }
}
