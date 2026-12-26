//! Serving the router on a listener: `baseline serve` and `baseline-public serve`.
//!
//! As `axum::serve` does it: the same connection builder, one task a connection, HTTP/1.1 with
//! connections kept open between requests, the client's address on every request
//! (`ConnectInfo`, which the rate limits read), and a stop that lets each request under way
//! finish. With two time limits of its own on every connection ([`Waits`]):
//!
//! - **Connections have 15 seconds to send a request's headers** ([`HEAD_WAIT`]). Counted from
//!   when the connection opens and, on a connection kept open, from the first byte of the next
//!   request. Past it the connection is closed.
//! - **A connection kept open with no request on it is closed after 3 minutes**
//!   ([`IDLE_WAIT`]). That is longer than a proxy in front keeps its own idle connections to us
//!   (Caddy: 2 minutes), so the proxy lets go of one first and never finds it closed under a
//!   request it has just sent.
//!
//! How long a request's body and its answer may take is not set here (`routes::guard`).

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use hyper_util::rt::{TokioExecutor, TokioIo, TokioTimer};
use hyper_util::server::conn::auto::Builder;
use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, Sleep};

/// How long a connection has to send a request's headers.
pub const HEAD_WAIT: Duration = Duration::from_secs(15);
/// How long a connection may stay open with no request on it.
pub const IDLE_WAIT: Duration = Duration::from_secs(180);

/// A connection's time limits.
#[derive(Clone, Copy, Debug)]
pub struct Waits {
    /// For a request's headers ([`HEAD_WAIT`]).
    pub head: Duration,
    /// Between requests ([`IDLE_WAIT`]).
    pub idle: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        Self {
            head: HEAD_WAIT,
            idle: IDLE_WAIT,
        }
    }
}

/// Serves `app` on `listener` until `shutdown` resolves, then stops taking connections and
/// returns when every request under way has been answered.
pub async fn serve<F>(listener: TcpListener, app: Router, shutdown: F) -> io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    serve_with(listener, app, shutdown, Waits::default()).await
}

/// [`serve`], with these time limits (tests use short ones).
pub async fn serve_with<F>(
    listener: TcpListener,
    app: Router,
    shutdown: F,
    waits: Waits,
) -> io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    // Told to stop: each connection finishes the request it is answering and closes.
    let (stop, stopping) = watch::channel(false);
    // Every connection's task holds one of these; the last to end closes the channel.
    let (open, mut all_closed) = mpsc::channel::<()>(1);
    let mut shutdown = std::pin::pin!(shutdown);
    loop {
        let (stream, remote) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(connection) => connection,
                Err(e) => {
                    // One connection that went away is nothing; anything else (out of file
                    // descriptors, say) gets a moment before the next try.
                    if !matches!(
                        e.kind(),
                        io::ErrorKind::ConnectionRefused
                            | io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::ConnectionReset
                    ) {
                        tracing::error!(error = %e, "serve: could not accept a connection");
                        tokio::time::sleep(Duration::from_secs(1)).await;
                    }
                    continue;
                }
            },
            _ = &mut shutdown => break,
        };
        let app = app.clone();
        let stopping = stopping.clone();
        let open = open.clone();
        tokio::spawn(async move {
            connection(stream, remote, app, waits, stopping).await;
            drop(open);
        });
    }
    drop(listener);
    let _ = stop.send(true);
    drop(open);
    // `None` when the last connection's task has ended.
    let _ = all_closed.recv().await;
    Ok(())
}

/// One connection, to its end: its requests answered in turn, within its time limits.
async fn connection(
    stream: TcpStream,
    remote: SocketAddr,
    app: Router,
    waits: Waits,
    mut stopping: watch::Receiver<bool>,
) {
    let clock = Arc::new(Clock::new());
    let io = TokioIo::new(Timed::new(stream, clock.clone(), waits.head));
    let service =
        hyper::service::service_fn(move |mut req: hyper::Request<hyper::body::Incoming>| {
            // The headers are in: the time for them is over until the next request's begin.
            clock.set(Phase::Answering);
            req.extensions_mut().insert(ConnectInfo(remote));
            let mut app = app.clone();
            let clock = clock.clone();
            async move {
                let res = tower::Service::call(&mut app, req.map(Body::new)).await;
                clock.set(Phase::Waiting);
                res
            }
        });
    let mut builder = Builder::new(TokioExecutor::new());
    // Between requests the connection waits for the next one's headers: this limit, counted
    // from when it began to wait, is the one on an idle connection. `Timed` holds headers that
    // have begun (and a connection's first) to the shorter one.
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(waits.idle);
    let mut served = std::pin::pin!(builder.serve_connection_with_upgrades(io, service));
    let mut told = false;
    loop {
        tokio::select! {
            result = served.as_mut() => {
                if let Err(e) = result {
                    tracing::trace!(%remote, error = %e, "serve: connection ended");
                }
                break;
            }
            _ = stopping.wait_for(|stop| *stop), if !told => {
                told = true;
                served.as_mut().graceful_shutdown();
            }
        }
    }
}

/// What a connection is doing, for its headers' time limit.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Phase {
    /// A request's headers are arriving, or the connection has just opened.
    Head,
    /// A request is being answered.
    Answering,
    /// Nothing of the next request has come.
    Waiting,
}

/// A connection's phase and when it began. The socket and the service both keep it.
struct Clock(Mutex<(Phase, Instant)>);

impl Clock {
    fn new() -> Self {
        Self(Mutex::new((Phase::Head, Instant::now())))
    }

    fn now(&self) -> (Phase, Instant) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn set(&self, phase: Phase) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = (phase, Instant::now());
    }

    /// Bytes came: after a wait, they are the start of the next request's headers.
    fn arrived(&self) {
        let mut at = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if at.0 == Phase::Waiting {
            *at = (Phase::Head, Instant::now());
        }
    }
}

/// A connection's socket, whose reads fail once a request's headers have had `head` to arrive
/// and have not: the connection is then closed.
struct Timed<S> {
    io: S,
    clock: Arc<Clock>,
    head: Duration,
    limit: Pin<Box<Sleep>>,
}

impl<S> Timed<S> {
    fn new(io: S, clock: Arc<Clock>, head: Duration) -> Self {
        Self {
            io,
            clock,
            head,
            limit: Box::pin(tokio::time::sleep(head)),
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for Timed<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let me = self.get_mut();
        let had = buf.filled().len();
        match Pin::new(&mut me.io).poll_read(cx, buf) {
            Poll::Ready(Ok(())) => {
                if buf.filled().len() > had {
                    me.clock.arrived();
                }
                Poll::Ready(Ok(()))
            }
            Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
            Poll::Pending => {
                let (phase, since) = me.clock.now();
                if phase != Phase::Head {
                    return Poll::Pending;
                }
                let until = since + me.head;
                if me.limit.deadline() != until {
                    me.limit.as_mut().reset(until);
                }
                match me.limit.as_mut().poll(cx) {
                    Poll::Ready(()) => Poll::Ready(Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "the request's headers did not arrive in time",
                    ))),
                    Poll::Pending => Poll::Pending,
                }
            }
        }
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for Timed<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().io).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().io).poll_shutdown(cx)
    }

    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().io).poll_write_vectored(cx, bufs)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }
}

/// Tests (the public edition's, over real connections): one request on a connection of its
/// own (`head` is its request line and headers, with no blank line), and the answer's status
/// and body.
#[cfg(all(test, not(feature = "manage")))]
pub(crate) async fn ask(addr: SocketAddr, head: &str) -> (u16, String) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut conn = TcpStream::connect(addr).await.unwrap();
    conn.write_all(format!("{head}\r\nConnection: close\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let mut got = Vec::new();
    conn.read_to_end(&mut got).await.unwrap();
    let text = String::from_utf8_lossy(&got).into_owned();
    let status = text
        .split(' ')
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let body = text.split_once("\r\n\r\n").map_or("", |(_, b)| b);
    (status, body.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::routing::{get, post};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Short limits, far enough apart to tell which one closed a connection.
    const WAITS: Waits = Waits {
        head: Duration::from_millis(400),
        idle: Duration::from_millis(1500),
    };

    /// A server of a few routes on a port of its own: its address, the handle that stops it,
    /// and its task.
    async fn start() -> (
        SocketAddr,
        tokio::sync::oneshot::Sender<()>,
        tokio::task::JoinHandle<io::Result<()>>,
    ) {
        let app = Router::new()
            .route("/", get(|| async { "hello" }))
            .route(
                "/who",
                get(|ConnectInfo(from): ConnectInfo<SocketAddr>| async move { from.to_string() }),
            )
            .route(
                "/slow",
                get(|| async {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    "done"
                }),
            )
            .route("/echo", post(|body: String| async move { body }));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
        let task = tokio::spawn(serve_with(
            listener,
            app,
            async move {
                let _ = stopped.await;
            },
            WAITS,
        ));
        (addr, stop, task)
    }

    /// One answer off the connection: its status and its body.
    async fn answer(conn: &mut TcpStream) -> (u16, String) {
        let mut got = Vec::new();
        let head_end = loop {
            if let Some(i) = got.windows(4).position(|w| w == b"\r\n\r\n") {
                break i + 4;
            }
            let mut chunk = [0u8; 1024];
            let n = conn.read(&mut chunk).await.unwrap();
            assert!(
                n > 0,
                "closed before an answer: {:?}",
                String::from_utf8_lossy(&got)
            );
            got.extend_from_slice(&chunk[..n]);
        };
        let head = String::from_utf8_lossy(&got[..head_end]).to_ascii_lowercase();
        let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
        let length: usize = head
            .lines()
            .find_map(|l| l.strip_prefix("content-length:"))
            .map_or(0, |v| v.trim().parse().unwrap());
        while got.len() < head_end + length {
            let mut chunk = [0u8; 1024];
            let n = conn.read(&mut chunk).await.unwrap();
            assert!(n > 0, "closed in the middle of an answer");
            got.extend_from_slice(&chunk[..n]);
        }
        (
            status,
            String::from_utf8_lossy(&got[head_end..head_end + length]).into_owned(),
        )
    }

    /// How long until the server closes the connection, reading whatever it says first.
    async fn closed_after(conn: &mut (impl AsyncRead + Unpin)) -> Duration {
        let began = Instant::now();
        let mut chunk = [0u8; 1024];
        loop {
            match tokio::time::timeout(Duration::from_secs(20), conn.read(&mut chunk)).await {
                Ok(Ok(0)) | Ok(Err(_)) => return began.elapsed(),
                Ok(Ok(_)) => {}
                Err(_) => panic!("still open after 20 seconds"),
            }
        }
    }

    /// Within `limit` of it, give or take what a busy machine adds.
    fn about(took: Duration, limit: Duration) -> bool {
        took + Duration::from_millis(100) >= limit && took < limit + Duration::from_secs(3)
    }

    /// Connections have a limited time to send a request's headers: one that sends half of
    /// them, or nothing at all, is closed at the limit.
    #[tokio::test]
    async fn a_connection_that_sends_half_its_headers_is_closed_at_the_limit() {
        let (addr, _stop, _task) = start().await;
        let mut half = TcpStream::connect(addr).await.unwrap();
        half.write_all(b"GET / HTTP/1.1\r\nHost: test\r\n")
            .await
            .unwrap();
        let took = closed_after(&mut half).await;
        assert!(about(took, WAITS.head), "half its headers: {took:?}");

        let mut silent = TcpStream::connect(addr).await.unwrap();
        let took = closed_after(&mut silent).await;
        assert!(about(took, WAITS.head), "nothing sent: {took:?}");

        // Headers that keep coming a line at a time and never end get no more time for it:
        // the limit counts from the connection's start, not from the last piece.
        let (mut reading, mut writing) = TcpStream::connect(addr).await.unwrap().into_split();
        let lines = tokio::spawn(async move {
            let mut sent = writing.write_all(b"GET / HTTP/1.1\r\nHost: test\r\n").await;
            while sent.is_ok() {
                tokio::time::sleep(Duration::from_millis(100)).await;
                sent = writing.write_all(b"X-More: yes\r\n").await;
            }
        });
        let took = closed_after(&mut reading).await;
        assert!(about(took, WAITS.head), "a line at a time: {took:?}");
        lines.abort();
    }

    /// A client that is slow and steady is served: headers that arrive in pieces within their
    /// time, a body that takes longer than the headers' limit to send, and an answer read
    /// late.
    #[tokio::test]
    async fn a_slow_and_steady_client_is_served() {
        let (addr, _stop, _task) = start().await;
        // The headers in five pieces, all within the limit.
        let mut conn = TcpStream::connect(addr).await.unwrap();
        for part in ["GET / HT", "TP/1.1\r\n", "Host: te", "st\r\n", "\r\n"] {
            conn.write_all(part.as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(answer(&mut conn).await, (200, "hello".to_owned()));

        // A body sent over twice the headers' limit: the limit is not the body's.
        let mut conn = TcpStream::connect(addr).await.unwrap();
        let body = "slow and steady wins";
        conn.write_all(
            format!(
                "POST /echo HTTP/1.1\r\nHost: test\r\nContent-Length: {}\r\n\r\n",
                body.len()
            )
            .as_bytes(),
        )
        .await
        .unwrap();
        for part in body.as_bytes().chunks(4) {
            tokio::time::sleep(WAITS.head / 2).await;
            conn.write_all(part).await.unwrap();
        }
        assert_eq!(answer(&mut conn).await, (200, body.to_owned()));

        // An answer read later than the headers' limit is all there.
        let mut conn = TcpStream::connect(addr).await.unwrap();
        conn.write_all(b"GET / HTTP/1.1\r\nHost: test\r\nConnection: close\r\n\r\n")
            .await
            .unwrap();
        tokio::time::sleep(WAITS.head * 2).await;
        assert_eq!(answer(&mut conn).await, (200, "hello".to_owned()));
    }

    /// A connection is kept open between requests: a second request after a pause longer than
    /// the headers' limit is answered on it, a request begun then has the headers' limit from
    /// its first byte, and a connection with no request on it is closed at the longer limit.
    #[tokio::test]
    async fn a_connection_kept_open_waits_longer_between_requests() {
        let (addr, _stop, _task) = start().await;
        let request = b"GET / HTTP/1.1\r\nHost: test\r\n\r\n";
        let mut conn = TcpStream::connect(addr).await.unwrap();
        conn.write_all(request).await.unwrap();
        assert_eq!(answer(&mut conn).await.0, 200);
        // A pause longer than the headers' limit, shorter than the idle one.
        tokio::time::sleep(WAITS.head * 2).await;
        conn.write_all(request).await.unwrap();
        assert_eq!(answer(&mut conn).await, (200, "hello".to_owned()));
        // And again, then nothing: closed at the idle limit, counted from the last answer.
        tokio::time::sleep(WAITS.head * 2).await;
        conn.write_all(request).await.unwrap();
        assert_eq!(answer(&mut conn).await.0, 200);
        let took = closed_after(&mut conn).await;
        assert!(about(took, WAITS.idle), "idle: {took:?}");

        // After a pause, half a request's headers: closed at the headers' limit from their
        // first byte, well before the idle limit would have.
        let mut conn = TcpStream::connect(addr).await.unwrap();
        conn.write_all(request).await.unwrap();
        assert_eq!(answer(&mut conn).await.0, 200);
        tokio::time::sleep(WAITS.head * 2).await;
        conn.write_all(b"GET / HTTP/1.1\r\nHost: te").await.unwrap();
        let took = closed_after(&mut conn).await;
        assert!(
            about(took, WAITS.head),
            "half the next request's headers: {took:?}"
        );
    }

    /// Told to stop, the server finishes the request it is answering, closes the connections
    /// that have none, takes no new ones, and then returns.
    #[tokio::test]
    async fn a_stop_lets_a_request_under_way_finish() {
        let (addr, stop, task) = start().await;
        // One request under way, and one connection open with none.
        let mut busy = TcpStream::connect(addr).await.unwrap();
        busy.write_all(b"GET /slow HTTP/1.1\r\nHost: test\r\n\r\n")
            .await
            .unwrap();
        let mut resting = TcpStream::connect(addr).await.unwrap();
        resting
            .write_all(b"GET / HTTP/1.1\r\nHost: test\r\n\r\n")
            .await
            .unwrap();
        assert_eq!(answer(&mut resting).await.0, 200);
        tokio::time::sleep(Duration::from_millis(100)).await;
        stop.send(()).unwrap();

        assert_eq!(answer(&mut busy).await, (200, "done".to_owned()));
        assert!(closed_after(&mut busy).await < Duration::from_secs(2));
        assert!(closed_after(&mut resting).await < Duration::from_secs(2));
        tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the server returns once its requests are answered")
            .unwrap()
            .unwrap();
        assert!(
            TcpStream::connect(addr).await.is_err(),
            "no new connections after the stop"
        );
    }

    /// Every request carries the address its connection came from, each connection its own.
    #[tokio::test]
    async fn a_request_carries_its_connections_address() {
        let (addr, _stop, _task) = start().await;
        for _ in 0..2 {
            let mut conn = TcpStream::connect(addr).await.unwrap();
            let me = conn.local_addr().unwrap();
            // Twice on the one connection: the same address both times.
            for _ in 0..2 {
                conn.write_all(b"GET /who HTTP/1.1\r\nHost: test\r\n\r\n")
                    .await
                    .unwrap();
                assert_eq!(answer(&mut conn).await, (200, me.to_string()));
            }
        }
    }
}
