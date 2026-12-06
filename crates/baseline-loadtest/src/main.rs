//! `baseline-loadtest`: the origin load test and the reference-site seed.
//! See docs/performance.md.
use baseline_loadtest::{args::Args, load, seed};

const USAGE: &str = "\
usage: baseline-loadtest <command> [options]

run     drive every registered route and fail if any p99 server time is over budget
          --bin PATH          baseline binary (default target/release/baseline)
          --manifest FILE     route manifest JSON (default: `<bin> routes`)
          --base-url URL      test a running server instead of starting <bin>
          --database-url URL  for the server it starts (default $DATABASE_URL)
          --concurrency N     connections per route (default 8)
          --duration S        measured seconds per route (default 3)
          --warmup S          unmeasured seconds per route first (default 1)
          --budget-ms MS      p99 server-time budget (default 15)
          --route TEXT        only routes whose path contains TEXT
          --cookie VALUE      Cookie header for auth routes (default $BASELINE_SESSION_COOKIE)
          --agent-token T     Bearer token for agent routes like /mcp (default $BASELINE_AGENT_TOKEN;
                              without either, one is minted when the database URL is known)
          --scim-token T      Bearer token for SCIM routes (/scim/v2) (default $BASELINE_SCIM_TOKEN;
                              minted the same way)
          --json FILE         also write the JSON report to FILE
          --format F          table (default) or json on stdout

seed    generate the reference site (deterministic)
          --database-url URL  (default $DATABASE_URL)
          --profile P         reference (default) or small
          --seed N            master seed (default 1)
          --reset             truncate seeded tables first
          --max-secs S        fail if seeding takes longer (default 60)

id      print the deterministic uuid the seed gives <kind> <n> (for manifest sample params)
          baseline-loadtest id site 0 [--seed N]
";

#[tokio::main]
async fn main() {
    let mut argv = std::env::args().skip(1);
    let cmd = argv.next();
    let result = match cmd.as_deref() {
        Some("run") => load::main(argv).await,
        Some("seed") => seed::main(argv).await,
        Some("id") => id(argv),
        Some("help" | "--help" | "-h") | None => {
            print!("{USAGE}");
            Ok(0)
        }
        Some(other) => Err(anyhow::anyhow!("unknown command {other:?}\n\n{USAGE}")),
    };
    match result {
        Ok(code) => std::process::exit(code),
        Err(e) => {
            eprintln!("error: {e:#}");
            std::process::exit(2);
        }
    }
}

fn id(mut argv: impl Iterator<Item = String>) -> anyhow::Result<i32> {
    let kind = argv
        .next()
        .ok_or_else(|| anyhow::anyhow!("id <kind> <n>"))?;
    let n: u64 = argv
        .next()
        .ok_or_else(|| anyhow::anyhow!("id <kind> <n>"))?
        .parse()?;
    let args = Args::parse(argv, &[])?;
    args.only(&["seed"])?;
    println!("{}", seed::stable_id(args.get("seed", 1)?, &kind, n));
    Ok(0)
}
