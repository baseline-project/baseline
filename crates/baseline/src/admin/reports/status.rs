//! R01 Site status: what needs attention, every check by group, and speed from live traffic:
//! visitors' time to first byte (the beacon) and the slowest routes by server time.
use crate::AppState;
use crate::admin::content::fmt;
use crate::admin::gate::{self, SignedIn};
use crate::checks::{status, traffic};
use askama::Template;
use axum::{extract::State, response::Response};
use baseline_ui::Shell;

pub struct Group {
    pub name: &'static str,
    pub checks: Vec<status::Check>,
}

pub struct SpeedRow {
    pub key: String,
    pub method: String,
    pub n: String,
    pub p50: String,
    pub p95: String,
    pub p99: String,
    pub over: bool,
}

#[derive(Template)]
#[template(path = "admin/reports/status.html")]
struct StatusPage {
    shell: Shell,
    headline: String,
    attention: usize,
    groups: Vec<Group>,
    ttfb: Option<traffic::Line>,
    ttfb_ok: bool,
    ttfb_pages: Vec<SpeedRow>,
    routes: Vec<SpeedRow>,
}

/// The visitors' budget (docs/performance.md): p95 browser TTFB.
pub const TTFB_BUDGET_MS: f64 = 50.0;
/// The origin's budget: p99 server time per route.
pub const SERVER_BUDGET_MS: f64 = 15.0;

pub fn ms(v: f64) -> String {
    if v >= 1000.0 {
        format!("{:.1} s", v / 1000.0)
    } else if v >= 10.0 {
        format!("{v:.0} ms")
    } else {
        format!("{v:.1} ms")
    }
}

fn row(l: traffic::Line, budget_p99: Option<f64>, budget_p95: Option<f64>) -> SpeedRow {
    let (method, key) = match l.key.split_once(' ') {
        Some((m, k)) if m.chars().all(|c| c.is_ascii_uppercase()) => (m.to_string(), k.to_string()),
        _ => (String::new(), l.key.clone()),
    };
    SpeedRow {
        over: budget_p99.is_some_and(|b| l.p99 > b) || budget_p95.is_some_and(|b| l.p95 > b),
        method,
        key,
        n: fmt::num(l.n),
        p50: ms(l.p50),
        p95: ms(l.p95),
        p99: ms(l.p99),
    }
}

pub async fn page(State(s): State<AppState>, SignedIn(me): SignedIn) -> Response {
    let shell = match super::shell(&s, &me, "Site status").await {
        Ok(sh) => sh,
        Err(r) => return r,
    };
    let got = tokio::try_join!(
        status::checks(&s.db),
        traffic::overall(&s.db, "ttfb"),
        traffic::slowest(&s.db, "ttfb", 8, 5),
        traffic::slowest(&s.db, "server", 10, 20),
    );
    let (checks, ttfb, ttfb_pages, routes) = match got {
        Ok(v) => v,
        Err(e) => return gate::internal(e),
    };
    let attention = checks.iter().filter(|c| c.needs_attention()).count();
    let mut groups: Vec<Group> = Vec::new();
    for c in checks {
        match groups.iter_mut().find(|g| g.name == c.group) {
            Some(g) => g.checks.push(c),
            None => groups.push(Group {
                name: c.group,
                checks: vec![c],
            }),
        }
    }
    gate::render(&StatusPage {
        shell,
        headline: match attention {
            0 => "Everything is working.".into(),
            1 => "1 thing needs attention.".into(),
            n => format!("{n} things need attention."),
        },
        attention,
        groups,
        ttfb_ok: ttfb.as_ref().is_none_or(|t| t.p95 <= TTFB_BUDGET_MS),
        ttfb,
        ttfb_pages: ttfb_pages
            .into_iter()
            .map(|l| row(l, None, Some(TTFB_BUDGET_MS)))
            .collect(),
        routes: routes
            .into_iter()
            .map(|l| row(l, Some(SERVER_BUDGET_MS), None))
            .collect(),
    })
}
