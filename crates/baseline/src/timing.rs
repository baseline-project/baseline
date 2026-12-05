//! `Server-Timing` on every response, so the 15ms origin budget is visible in
//! the browser and in CI.
//!
//! Every response carries one header with three metrics, in milliseconds:
//!
//! ```text
//! Server-Timing: app;dur=1.234, db;dur=0.812;desc="2 queries", tpl;dur=0.105
//! ```
//!
//! - `app`: the whole request inside the server, from the middleware seeing the
//!   request to the response head being ready. This is what the 15ms budget
//!   is measured against.
//! - `db`: the sum of time spent awaiting SQL wrapped in [`db`].
//! - `tpl`: the sum of time spent rendering templates wrapped in [`tpl`] or
//!   [`render`].
//!
//! The counters live in a task-local that the middleware sets up for each
//! request, so the helpers cost a couple of `Instant::now()` calls and two
//! `Cell` writes. Work moved to another task (`tokio::spawn`) is not counted;
//! concurrent queries (`join!`) are summed, so `db` can exceed `app`.
//!
//! ```ignore
//! let row = timing::db(sqlx::query("select 1").fetch_one(&state.db)).await?;
//! let html = timing::render(&page)?;
//! ```
use axum::{extract::Request, http::HeaderValue, middleware::Next, response::Response};
use std::cell::Cell;
use std::fmt::Write as _;
use std::future::IntoFuture;
use std::time::{Duration, Instant};

#[derive(Default)]
struct Counters {
    db_ns: Cell<u64>,
    db_count: Cell<u32>,
    tpl_ns: Cell<u64>,
}

tokio::task_local! {
    static CURRENT: Counters;
}

/// What one request spent, as written to `Server-Timing`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spent {
    pub app: Duration,
    pub db: Duration,
    pub db_queries: u32,
    pub tpl: Duration,
}

impl Spent {
    /// The `Server-Timing` header value.
    pub fn header_value(&self) -> String {
        let mut s = String::with_capacity(72);
        let _ = write!(
            s,
            "app;dur={:.3}, db;dur={:.3};desc=\"{} {}\", tpl;dur={:.3}",
            ms(self.app),
            ms(self.db),
            self.db_queries,
            if self.db_queries == 1 {
                "query"
            } else {
                "queries"
            },
            ms(self.tpl),
        );
        s
    }
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// Middleware: measures the request and appends `Server-Timing`.
pub async fn server_timing(req: Request, next: Next) -> Response {
    let start = Instant::now();
    let (mut res, (db_ns, db_count, tpl_ns)) = CURRENT
        .scope(Counters::default(), async move {
            let res = next.run(req).await;
            let c = CURRENT.with(|c| (c.db_ns.get(), c.db_count.get(), c.tpl_ns.get()));
            (res, c)
        })
        .await;
    let spent = Spent {
        app: start.elapsed(),
        db: Duration::from_nanos(db_ns),
        db_queries: db_count,
        tpl: Duration::from_nanos(tpl_ns),
    };
    if let Ok(v) = HeaderValue::from_str(&spent.header_value()) {
        res.headers_mut().append("server-timing", v);
    }
    res
}

fn add_db(d: Duration) {
    let _ = CURRENT.try_with(|c| {
        c.db_ns.set(c.db_ns.get() + d.as_nanos() as u64);
        c.db_count.set(c.db_count.get() + 1);
    });
}

fn add_tpl(d: Duration) {
    let _ = CURRENT.try_with(|c| c.tpl_ns.set(c.tpl_ns.get() + d.as_nanos() as u64));
}

/// Times one database call and adds it to this request's `db`. Wrap every
/// query: `timing::db(sqlx::query!(..).fetch_all(&state.db)).await`.
/// Outside a request (seeding, tests) it just runs the future.
pub async fn db<F: IntoFuture>(query: F) -> F::Output {
    let start = Instant::now();
    let out = query.await;
    add_db(start.elapsed());
    out
}

/// Times a synchronous template render and adds it to this request's `tpl`.
pub fn tpl<T>(render: impl FnOnce() -> T) -> T {
    let start = Instant::now();
    let out = render();
    add_tpl(start.elapsed());
    out
}

/// Renders an Askama template, timed as `tpl`.
pub fn render<T: askama::Template + ?Sized>(template: &T) -> askama::Result<String> {
    tpl(|| template.render())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{Router, body::Body, http::Request as HttpRequest, middleware, routing::get};
    use tower::ServiceExt;

    #[test]
    fn header_format() {
        let s = Spent {
            app: Duration::from_micros(1234),
            db: Duration::from_micros(812),
            db_queries: 2,
            tpl: Duration::from_micros(105),
        };
        assert_eq!(
            s.header_value(),
            "app;dur=1.234, db;dur=0.812;desc=\"2 queries\", tpl;dur=0.105"
        );
    }

    #[tokio::test]
    async fn counts_db_and_tpl_inside_a_request() {
        async fn handler() -> &'static str {
            db(async { tokio::time::sleep(Duration::from_millis(3)).await }).await;
            db(async {}).await;
            tpl(|| std::thread::sleep(Duration::from_millis(2)));
            "ok"
        }
        let app = Router::new()
            .route("/", get(handler))
            .layer(middleware::from_fn(server_timing));
        let res = app
            .oneshot(HttpRequest::get("/").body(Body::empty()).unwrap())
            .await
            .unwrap();
        let h = res.headers()["server-timing"].to_str().unwrap().to_owned();
        let metric = |name: &str| -> f64 {
            let at = h.find(&format!("{name};dur=")).unwrap() + name.len() + 5;
            h[at..]
                .split([',', ';'])
                .next()
                .unwrap()
                .trim()
                .parse()
                .unwrap()
        };
        assert!(metric("db") >= 3.0, "{h}");
        assert!(metric("tpl") >= 2.0, "{h}");
        assert!(metric("app") >= metric("db") + metric("tpl"), "{h}");
        assert!(h.contains("desc=\"2 queries\""), "{h}");
    }

    #[test]
    fn helpers_work_outside_a_request() {
        assert_eq!(tpl(|| 7), 7);
    }

    #[test]
    fn overhead_is_microseconds() {
        // Header formatting plus the helpers, outside the scope: well under 10µs each.
        let n = 10_000;
        let start = Instant::now();
        for _ in 0..n {
            std::hint::black_box(tpl(|| 1));
            std::hint::black_box(Spent::default().header_value());
        }
        let each = start.elapsed() / n;
        assert!(each < Duration::from_micros(10), "{each:?} per request");
    }
}
