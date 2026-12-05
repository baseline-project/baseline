//! Bakes the git sha into the binary for `/healthz.json`.
//! Order: `BASELINE_GIT_SHA`, Woodpecker's `CI_COMMIT_SHA`, `git rev-parse HEAD`.
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
}

fn main() {
    println!("cargo:rerun-if-env-changed=BASELINE_GIT_SHA");
    println!("cargo:rerun-if-env-changed=CI_COMMIT_SHA");
    let sha = std::env::var("BASELINE_GIT_SHA")
        .ok()
        .or_else(|| std::env::var("CI_COMMIT_SHA").ok())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            // Rebuild when HEAD moves (works in worktrees too).
            for path in ["HEAD", "packed-refs"] {
                if let Some(p) = git(&["rev-parse", "--git-path", path]) {
                    println!("cargo:rerun-if-changed={p}");
                }
            }
            if let Some(r) = git(&["symbolic-ref", "-q", "HEAD"])
                && let Some(p) = git(&["rev-parse", "--git-path", &r])
            {
                println!("cargo:rerun-if-changed={p}");
            }
            git(&["rev-parse", "HEAD"])
        })
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=BASELINE_GIT_SHA={sha}");
}
