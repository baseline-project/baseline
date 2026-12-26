//! The origin load test: every registered route, one at a time, at a fixed
//! concurrency; fails if any route's p99 server time (`Server-Timing: app`)
//! is over budget, or any request errors.
use crate::args::Args;
use crate::client::{self, Conn, Server, parse_server_timing};
use crate::stats::{Summary, summarise};
use anyhow::Context;
use bytes::Bytes;
use http_body_util::Full;
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// One entry of `baseline routes` (see `baseline::manifest::Route`).
#[derive(Clone, Debug, Deserialize)]
pub struct RouteSpec {
    pub method: String,
    pub path: String,
    pub sample_path: String,
    #[serde(default)]
    pub body: Option<BodySpec>,
    pub auth: String,
    pub kind: String,
    pub load_test: bool,
    pub expect_status: u16,
}

#[derive(Clone, Debug, Deserialize)]
pub struct BodySpec {
    pub content_type: String,
    pub data: String,
}

#[derive(Clone, Debug)]
pub struct Options {
    pub concurrency: usize,
    pub warmup: Duration,
    pub duration: Duration,
    pub budget_ms: f64,
    pub cookie: Option<String>,
    /// For `auth: agent` routes (`/mcp`): an agent token, sent as `Authorization: Bearer`.
    pub agent_token: Option<String>,
    /// For `auth: scim` routes (`/scim/v2`): a provisioning token, sent as `Authorization: Bearer`.
    pub scim_token: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct RouteResult {
    pub method: String,
    pub path: String,
    pub sample_path: String,
    /// pass, fail or skip
    pub status: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    pub requests: usize,
    pub rps: f64,
    pub errors: usize,
    /// Round trip seen by the client, including the body.
    pub client_ms: Summary,
    /// `Server-Timing: app`: the number the budget applies to.
    pub server_ms: Summary,
    pub db_ms: Summary,
    pub tpl_ms: Summary,
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub pass: bool,
    pub budget_ms: f64,
    pub concurrency: usize,
    pub warmup_s: f64,
    pub duration_s: f64,
    pub routes: Vec<RouteResult>,
}

const KNOWN: &[&str] = &[
    "bin",
    "manifest",
    "base-url",
    "database-url",
    "concurrency",
    "duration",
    "warmup",
    "budget-ms",
    "route",
    "cookie",
    "agent-token",
    "scim-token",
    "json",
    "format",
];

pub async fn main(argv: impl Iterator<Item = String>) -> anyhow::Result<i32> {
    let args = Args::parse(argv, &[])?;
    args.only(KNOWN)?;
    let bin = args
        .str("bin")
        .unwrap_or("target/release/baseline")
        .to_owned();
    let opts = Options {
        concurrency: args.get("concurrency", 8usize)?.max(1),
        warmup: Duration::from_secs_f64(args.get("warmup", 1.0)?),
        duration: Duration::from_secs_f64(args.get("duration", 3.0)?),
        budget_ms: args.get("budget-ms", 15.0)?,
        cookie: args.str_or_env("cookie", "BASELINE_SESSION_COOKIE"),
        agent_token: args.str_or_env("agent-token", "BASELINE_AGENT_TOKEN"),
        scim_token: args.str_or_env("scim-token", "BASELINE_SCIM_TOKEN"),
    };
    let format = args.str("format").unwrap_or("table");

    let manifest_json = match args.str("manifest") {
        Some(path) => std::fs::read_to_string(path).with_context(|| format!("read {path}"))?,
        None => {
            let out = std::process::Command::new(&bin)
                .arg("routes")
                .output()
                .with_context(|| format!("run `{bin} routes`"))?;
            anyhow::ensure!(out.status.success(), "`{bin} routes` failed");
            String::from_utf8(out.stdout)?
        }
    };
    let mut routes: Vec<RouteSpec> =
        serde_json::from_str(&manifest_json).context("parse route manifest")?;
    if let Some(filter) = args.str("route") {
        routes.retain(|r| r.path.contains(filter));
    }
    anyhow::ensure!(!routes.is_empty(), "no routes to test");
    let mut opts = opts;
    if opts.agent_token.is_none() && routes.iter().any(|r| r.auth == "agent") {
        // Like `baseline agent-token`: with the database at hand, mint one rather than fail /mcp.
        if let Some(db) = args.str_or_env("database-url", "DATABASE_URL") {
            opts.agent_token = Some(mint_agent_token(&db).await?);
        }
    }
    if opts.scim_token.is_none() && routes.iter().any(|r| r.auth == "scim") {
        // Likewise for /scim/v2: the load-test provider's token, with its sample user and group.
        if let Some(db) = args.str_or_env("database-url", "DATABASE_URL") {
            opts.scim_token = Some(mint_scim_token(&db).await?);
        }
    }

    // Keep `_server` alive for the whole run; dropping it stops the binary.
    let (_server, authority) = match args.str("base-url") {
        Some(url) => {
            let authority = client::authority(url)?;
            client::wait_ready(&authority, Duration::from_secs(60), None).await?;
            (None, authority)
        }
        None => {
            let db = args
                .str_or_env("database-url", "DATABASE_URL")
                .context("--database-url or DATABASE_URL is needed to start the server")?;
            let server = Server::start(&bin, &db).await?;
            let authority = server.authority.clone();
            (Some(server), authority)
        }
    };

    eprintln!(
        "load test: {} routes on {authority}, {} connections, {:?} warmup + {:?} each, budget p99 {}ms",
        routes.len(),
        opts.concurrency,
        opts.warmup,
        opts.duration,
        opts.budget_ms
    );
    // A route with several samples is told apart by them.
    let several = |r: &RouteSpec| {
        let same = |o: &&RouteSpec| o.method == r.method && o.path == r.path;
        routes.iter().filter(same).count() > 1
    };
    let mut results = Vec::with_capacity(routes.len());
    for route in &routes {
        let mut r = drive(&authority, route, &opts).await;
        if several(route) {
            r.path = route.sample_path.clone();
        }
        eprintln!(
            "  {:<4} {:<40} {} (server p99 {:.3}ms)",
            r.method, r.path, r.status, r.server_ms.p99
        );
        results.push(r);
    }
    let report = Report {
        pass: results.iter().all(|r| r.status != "fail"),
        budget_ms: opts.budget_ms,
        concurrency: opts.concurrency,
        warmup_s: opts.warmup.as_secs_f64(),
        duration_s: opts.duration.as_secs_f64(),
        routes: results,
    };
    let json = serde_json::to_string_pretty(&report)?;
    if let Some(path) = args.str("json") {
        std::fs::write(path, &json).with_context(|| format!("write {path}"))?;
    }
    match format {
        "json" => println!("{json}"),
        _ => print!("{}", table(&report)),
    }
    Ok(if report.pass { 0 } else { 1 })
}

/// A one-day token for the read-only load-test agent (`baseline::agents::dev`).
async fn mint_agent_token(database_url: &str) -> anyhow::Result<String> {
    let db = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(database_url)
        .await
        .context("connect to the database to mint an agent token")?;
    let token = baseline::agents::dev::loadtest_token(&db).await?;
    db.close().await;
    Ok(token)
}

async fn mint_scim_token(database_url: &str) -> anyhow::Result<String> {
    let db = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(database_url)
        .await
        .context("connect to the database to mint a SCIM token")?;
    let token = baseline::scim::dev::loadtest_token(&db).await?;
    db.close().await;
    Ok(token)
}

/// How long one request may take before it counts as an error (the budget is 15ms).
const ANSWER_WITHIN: Duration = Duration::from_secs(2);

/// A p99 over fewer answers than this is only the slowest one or two of them. A route that
/// has not given this many in its measured time (a big download) is measured for longer…
const ENOUGH: usize = 300;
/// …by at most this much.
const LONGER: Duration = Duration::from_secs(20);

/// Whether a worker sends another request: until `end`, and past it while the route has given
/// some answers but fewer than [`ENOUGH`], for [`LONGER`] at most. One that has given none by
/// `end` fails as it is; more time would not change that.
fn keep_going(now: Instant, end: Instant, answers: usize) -> bool {
    now < end || ((1..ENOUGH).contains(&answers) && now < end + LONGER)
}

struct Sample {
    client_us: u32,
    app_us: u32,
    db_us: u32,
    tpl_us: u32,
}

#[derive(Default)]
struct WorkerOut {
    samples: Vec<Sample>,
    errors: usize,
    first_error: Option<String>,
}

fn request(
    authority: &str,
    route: &RouteSpec,
    body: &Bytes,
    credential: Option<&(&'static str, String)>,
) -> anyhow::Result<hyper::Request<Full<Bytes>>> {
    let mut b = hyper::Request::builder()
        .method(route.method.as_str())
        .uri(&route.sample_path)
        .header("host", authority)
        .header("accept", "*/*");
    if let Some((name, value)) = credential {
        b = b.header(*name, value);
    }
    if let Some(spec) = &route.body {
        b = b.header("content-type", &spec.content_type);
    }
    Ok(b.body(Full::new(body.clone()))?)
}

/// A sample body with `$BASELINE_FORM_TOKEN` filled in from the environment (a fresh public
/// form token from `baseline form-token`), so the form post measures a real submission.
pub fn fill_body(data: &str) -> String {
    match std::env::var("BASELINE_FORM_TOKEN") {
        Ok(t) if data.contains("$BASELINE_FORM_TOKEN") => {
            data.replace("$BASELINE_FORM_TOKEN", t.trim())
        }
        _ => data.to_owned(),
    }
}

fn us(ms: Option<f64>) -> u32 {
    ms.map(|v| (v * 1000.0).round() as u32).unwrap_or(0)
}

async fn worker(
    authority: String,
    route: RouteSpec,
    credential: Option<(&'static str, String)>,
    measure_from: Instant,
    end: Instant,
    answers: Arc<AtomicUsize>,
) -> WorkerOut {
    let mut out = WorkerOut::default();
    let body = Bytes::from(
        route
            .body
            .as_ref()
            .map(|b| fill_body(&b.data))
            .unwrap_or_default(),
    );
    let fail = |out: &mut WorkerOut, msg: String| {
        out.errors += 1;
        out.first_error.get_or_insert(msg);
    };
    let mut conn = None;
    while keep_going(Instant::now(), end, answers.load(Ordering::Relaxed)) {
        if conn.is_none() {
            match Conn::open(&authority).await {
                Ok(c) => conn = Some(c),
                Err(e) => {
                    fail(&mut out, format!("{e:#}"));
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    continue;
                }
            }
        }
        let req = match request(&authority, &route, &body, credential.as_ref()) {
            Ok(r) => r,
            Err(e) => {
                fail(&mut out, format!("{e:#}"));
                return out;
            }
        };
        let sent_at = Instant::now();
        // A stalled server must show up as errors, not as a route with no requests at all.
        let answer =
            match tokio::time::timeout(ANSWER_WITHIN, conn.as_mut().expect("connected").send(req))
                .await
            {
                Ok(a) => a,
                Err(_) => Err(anyhow::anyhow!("no answer within {ANSWER_WITHIN:?}")),
            };
        let measured = sent_at >= measure_from;
        match answer {
            Err(e) => {
                conn = None;
                if measured {
                    fail(&mut out, format!("{e:#}"));
                }
            }
            Ok(a) if a.status != route.expect_status => {
                if measured {
                    fail(
                        &mut out,
                        format!("status {} (expected {})", a.status, route.expect_status),
                    );
                }
            }
            Ok(a) => {
                let Some(st) = a.server_timing.as_deref() else {
                    fail(&mut out, "no Server-Timing header".into());
                    continue;
                };
                let t = parse_server_timing(st);
                if t.app.is_none() {
                    fail(&mut out, format!("no app;dur in Server-Timing {st:?}"));
                    continue;
                }
                if measured {
                    answers.fetch_add(1, Ordering::Relaxed);
                    out.samples.push(Sample {
                        client_us: a.elapsed.as_micros().min(u32::MAX as u128) as u32,
                        app_us: us(t.app),
                        db_us: us(t.db),
                        tpl_us: us(t.tpl),
                    });
                }
            }
        }
    }
    out
}

pub async fn drive(authority: &str, route: &RouteSpec, opts: &Options) -> RouteResult {
    let mut result = RouteResult {
        method: route.method.clone(),
        path: route.path.clone(),
        sample_path: route.sample_path.clone(),
        status: "pass",
        reason: None,
        requests: 0,
        rps: 0.0,
        errors: 0,
        client_ms: Summary::default(),
        server_ms: Summary::default(),
        db_ms: Summary::default(),
        tpl_ms: Summary::default(),
    };
    if !route.load_test {
        result.status = "skip";
        result.reason = Some("load_test: false in the manifest".into());
        return result;
    }
    let credential = match route.auth.as_str() {
        "public" => None,
        "agent" => match &opts.agent_token {
            Some(t) => Some(("authorization", format!("Bearer {t}"))),
            None => {
                result.status = "fail";
                result.reason = Some(
                    "needs an agent token: pass --agent-token or set BASELINE_AGENT_TOKEN \
                     (`baseline agent-token`)"
                        .into(),
                );
                return result;
            }
        },
        "scim" => match &opts.scim_token {
            Some(t) => Some(("authorization", format!("Bearer {t}"))),
            None => {
                result.status = "fail";
                result.reason = Some(
                    "needs a SCIM token: pass --scim-token or set BASELINE_SCIM_TOKEN \
                     (`baseline scim-token`)"
                        .into(),
                );
                return result;
            }
        },
        _ => match &opts.cookie {
            Some(c) => Some(("cookie", c.clone())),
            None => {
                result.status = "fail";
                result.reason = Some(format!(
                    "needs a {} session: pass --cookie or set BASELINE_SESSION_COOKIE",
                    route.auth
                ));
                return result;
            }
        },
    };
    let measure_from = Instant::now() + opts.warmup;
    let end = measure_from + opts.duration;
    let answers = Arc::new(AtomicUsize::new(0));
    let tasks: Vec<_> = (0..opts.concurrency)
        .map(|_| {
            tokio::spawn(worker(
                authority.to_owned(),
                route.clone(),
                credential.clone(),
                measure_from,
                end,
                answers.clone(),
            ))
        })
        .collect();
    let mut samples = Vec::new();
    let mut first_error = None;
    for t in tasks {
        match t.await {
            Ok(mut w) => {
                samples.append(&mut w.samples);
                result.errors += w.errors;
                if first_error.is_none() {
                    first_error = w.first_error;
                }
            }
            Err(e) => {
                result.errors += 1;
                first_error.get_or_insert(e.to_string());
            }
        }
    }
    result.requests = samples.len();
    let measured = measure_from.elapsed().max(opts.duration);
    result.rps = (samples.len() as f64 / measured.as_secs_f64()).round();
    let col = |f: fn(&Sample) -> u32| summarise(&mut samples.iter().map(f).collect::<Vec<_>>());
    result.client_ms = col(|s| s.client_us);
    result.server_ms = col(|s| s.app_us);
    result.db_ms = col(|s| s.db_us);
    result.tpl_ms = col(|s| s.tpl_us);

    let mut reasons = Vec::new();
    if result.requests == 0 {
        reasons.push("no successful requests".to_owned());
    }
    if result.errors > 0 {
        reasons.push(format!(
            "{} errors, first: {}",
            result.errors,
            first_error.unwrap_or_default()
        ));
    }
    if result.server_ms.p99 > opts.budget_ms {
        reasons.push(format!(
            "server p99 {:.3}ms is over the {}ms budget",
            result.server_ms.p99, opts.budget_ms
        ));
    }
    if !reasons.is_empty() {
        result.status = "fail";
        result.reason = Some(reasons.join("; "));
    }
    result
}

pub fn table(report: &Report) -> String {
    use std::fmt::Write;
    let width = report
        .routes
        .iter()
        .map(|r| r.method.len() + 1 + r.path.len())
        .max()
        .unwrap_or(5)
        .clamp(5, 60);
    let mut s = String::new();
    let _ = writeln!(
        s,
        "{:<width$}  {:>8} {:>7}  {:>23}  {:>23}  {:>7} {:>7}  RESULT",
        "ROUTE",
        "REQS",
        "RPS",
        "CLIENT p50/p95/p99 ms",
        "SERVER p50/p95/p99 ms",
        "DB p99",
        "TPL p99"
    );
    for r in &report.routes {
        let name = format!("{} {}", r.method, r.path);
        let trio = |m: &Summary| format!("{:.3}/{:.3}/{:.3}", m.p50, m.p95, m.p99);
        let _ = writeln!(
            s,
            "{:<width$}  {:>8} {:>7}  {:>23}  {:>23}  {:>7.3} {:>7.3}  {}",
            name,
            r.requests,
            r.rps,
            trio(&r.client_ms),
            trio(&r.server_ms),
            r.db_ms.p99,
            r.tpl_ms.p99,
            r.status.to_uppercase()
        );
        if let Some(reason) = &r.reason {
            let _ = writeln!(s, "{:<width$}    ↳ {reason}", "");
        }
    }
    let failed = report.routes.iter().filter(|r| r.status == "fail").count();
    let _ = writeln!(
        s,
        "\n{} routes, {} failed. Budget: server p99 ≤ {}ms per route. {}",
        report.routes.len(),
        failed,
        report.budget_ms,
        if report.pass { "PASS" } else { "FAIL" }
    );
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_slow_route_is_measured_until_it_has_enough_answers() {
        let end = Instant::now() + Duration::from_secs(60);
        let before = end - Duration::from_millis(1);
        let after = end + Duration::from_millis(1);
        // In its measured time a route always goes on.
        assert!(keep_going(before, end, 0) && keep_going(before, end, 50_000));
        // Past it, only one with some answers and too few of them.
        assert!(keep_going(after, end, 1) && keep_going(after, end, ENOUGH - 1));
        assert!(!keep_going(after, end, ENOUGH) && !keep_going(after, end, 0));
        // And not for ever.
        assert!(!keep_going(end + LONGER, end, 1));
    }
}
