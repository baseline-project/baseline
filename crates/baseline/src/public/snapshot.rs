//! `baseline-public snapshot …`: loading what the management side published.
//!
//! The slot for the snapshot import (verify, apply, verify again), which is built separately
//! (see the plan: signed full and delta snapshots, blue/green, drift check). It is the one
//! command that writes, and it does so with its own writer role (`BASELINE_SNAPSHOT_DATABASE_URL`),
//! never the server's SELECT-only one.

const USAGE: &str = "\
usage: baseline-public snapshot <command>

commands:
  import <file>   verify and load a snapshot from the management side
  verify          check the live database against its last snapshot's checksum
";

/// `baseline-public snapshot <args>`.
pub async fn main(args: &[String]) -> anyhow::Result<()> {
    match args.first().map(String::as_str) {
        None | Some("help" | "--help" | "-h") => {
            print!("{USAGE}");
            Ok(())
        }
        Some(cmd @ ("import" | "verify")) => {
            eprintln!("baseline-public snapshot {cmd}: not in this build yet");
            std::process::exit(2);
        }
        Some(other) => {
            eprint!("unknown snapshot command {other:?}\n\n{USAGE}");
            std::process::exit(2);
        }
    }
}
