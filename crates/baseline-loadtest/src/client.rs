//! A bare HTTP/1.1 keep-alive client (one connection per worker) and the
//! server process the load test starts.
use anyhow::{Context, bail};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::client::conn::http1::SendRequest;
use hyper_util::rt::TokioIo;
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio::process::{Child, Command};

/// `http://host:port` → `host:port`. Only plain HTTP: the gate measures the
/// origin, TLS terminates in front of it.
pub fn authority(base_url: &str) -> anyhow::Result<String> {
    let rest = base_url
        .strip_prefix("http://")
        .with_context(|| format!("--base-url {base_url:?} must start with http://"))?;
    let auth = rest.trim_end_matches('/');
    if auth.contains('/') {
        bail!("--base-url {base_url:?} must not have a path");
    }
    Ok(if auth.contains(':') {
        auth.to_owned()
    } else {
        format!("{auth}:80")
    })
}

pub struct Conn {
    sender: SendRequest<Full<Bytes>>,
}

pub struct Answer {
    pub status: u16,
    pub server_timing: Option<String>,
    /// From writing the request to reading the last body byte.
    pub elapsed: Duration,
}

impl Conn {
    pub async fn open(authority: &str) -> anyhow::Result<Self> {
        let stream = TcpStream::connect(authority)
            .await
            .with_context(|| format!("connect {authority}"))?;
        stream.set_nodelay(true)?;
        let (sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(async move {
            let _ = conn.await;
        });
        Ok(Self { sender })
    }

    pub async fn send(&mut self, req: hyper::Request<Full<Bytes>>) -> anyhow::Result<Answer> {
        self.sender.ready().await?;
        let start = Instant::now();
        let res = self.sender.send_request(req).await?;
        let status = res.status().as_u16();
        let server_timing = res
            .headers()
            .get("server-timing")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        res.into_body().collect().await?;
        Ok(Answer {
            status,
            server_timing,
            elapsed: start.elapsed(),
        })
    }
}

pub fn get(authority: &str, path: &str) -> hyper::Request<Full<Bytes>> {
    hyper::Request::get(path)
        .header("host", authority)
        .body(Full::new(Bytes::new()))
        .expect("valid request")
}

/// Waits until `GET /healthz` answers 200.
pub async fn wait_ready(
    authority: &str,
    timeout: Duration,
    child: Option<&mut Child>,
) -> anyhow::Result<()> {
    let deadline = Instant::now() + timeout;
    let mut child = child;
    loop {
        if let Some(c) = child.as_deref_mut()
            && let Some(status) = c.try_wait()?
        {
            bail!("baseline exited before it was ready: {status}");
        }
        if let Ok(mut conn) = Conn::open(authority).await
            && let Ok(a) = conn.send(get(authority, "/healthz")).await
            && a.status == 200
        {
            return Ok(());
        }
        if Instant::now() > deadline {
            bail!("{authority} not ready after {timeout:?}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// The release binary, started on a free port. Killed on drop.
pub struct Server {
    pub authority: String,
    _child: Child,
}

impl Server {
    pub async fn start(bin: &str, database_url: &str) -> anyhow::Result<Self> {
        let port = std::net::TcpListener::bind("127.0.0.1:0")?
            .local_addr()?
            .port();
        let authority = format!("127.0.0.1:{port}");
        let mut child = Command::new(bin)
            .arg("serve")
            .env("BASELINE_BIND", &authority)
            .env("DATABASE_URL", database_url)
            .env("RUST_LOG", "warn")
            .stdout(std::process::Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("start {bin} (build it with a release build first)"))?;
        wait_ready(&authority, Duration::from_secs(60), Some(&mut child)).await?;
        Ok(Self {
            authority,
            _child: child,
        })
    }
}

/// The metrics in a `Server-Timing` header, in milliseconds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ServerTiming {
    pub app: Option<f64>,
    pub db: Option<f64>,
    pub tpl: Option<f64>,
}

pub fn parse_server_timing(header: &str) -> ServerTiming {
    let mut out = ServerTiming::default();
    for metric in header.split(',') {
        let mut parts = metric.split(';').map(str::trim);
        let name = parts.next().unwrap_or("");
        let dur = parts
            .filter_map(|p| p.strip_prefix("dur="))
            .find_map(|v| v.parse::<f64>().ok());
        match name {
            "app" => out.app = dur,
            "db" => out.db = dur,
            "tpl" => out.tpl = dur,
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_server_timing() {
        let t = parse_server_timing("app;dur=1.234, db;dur=0.812;desc=\"2 queries\", tpl;dur=0.1");
        assert_eq!(t.app, Some(1.234));
        assert_eq!(t.db, Some(0.812));
        assert_eq!(t.tpl, Some(0.1));
        assert_eq!(parse_server_timing("cdn;dur=3").app, None);
    }

    #[test]
    fn authority_from_base_url() {
        assert_eq!(authority("http://serve:8090/").unwrap(), "serve:8090");
        assert_eq!(authority("http://serve").unwrap(), "serve:80");
        assert!(authority("https://x").is_err());
    }
}
