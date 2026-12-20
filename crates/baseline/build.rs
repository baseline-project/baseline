//! Bakes the git sha into the binary for `/healthz.json`.
//! Order: `BASELINE_GIT_SHA`, Woodpecker's `CI_COMMIT_SHA`, `git rev-parse HEAD`.
//!
//! Also sets `BASELINE_SCHEMA_VERSION`: the newest migration in `migrations/` (its number), which
//! the public edition checks the database against (`public::check_schema`).
//!
//! Also writes `$OUT_DIR/demo_theme.rs` for `src/demo.rs`: the demo site's stylesheet and
//! fonts, when `demo/cabot/theme/` is there at build time, and nothing when it is not.
use std::path::Path;
use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let out = Command::new("git").args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// `demo/cabot/theme/site.css` and `demo/cabot/theme/fonts/*.woff2`, as code that includes
/// them by path. The folder may not be there (the build works without it): then the demo has
/// no stylesheet of its own unless one is named when it is loaded.
fn demo_theme() {
    // The folder above it, which is always there: a path that does not exist would run this
    // script, and build the crate, every time.
    println!("cargo:rerun-if-changed=../../demo/cabot");
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into());
    let theme = Path::new(&manifest).join("../../demo/cabot/theme");
    let mut code = String::from(
        "/// What `demo/cabot/theme/` held when this was built: the stylesheet, and each font's\n\
         /// file name and bytes. Written by build.rs.\n",
    );
    if theme.join("site.css").is_file() {
        let mut fonts: Vec<String> = std::fs::read_dir(theme.join("fonts"))
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().is_file())
            .filter_map(|e| e.file_name().into_string().ok())
            .filter(|name| name.ends_with(".woff2"))
            .collect();
        fonts.sort();
        code.push_str("const BUILT_IN_THEME: Option<BuiltInTheme> = Some((\n");
        code.push_str(
            "    include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../demo/cabot/theme/site.css\")),\n    &[\n",
        );
        for name in fonts {
            code.push_str(&format!(
                "        ({name:?}, include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/../../demo/cabot/theme/fonts/\", {name:?})).as_slice()),\n"
            ));
        }
        code.push_str("    ],\n));\n");
    } else {
        code.push_str("const BUILT_IN_THEME: Option<BuiltInTheme> = None;\n");
    }
    let out = std::env::var("OUT_DIR").expect("cargo sets OUT_DIR for build scripts");
    std::fs::write(Path::new(&out).join("demo_theme.rs"), code).expect("write demo_theme.rs");
}

/// The largest number a `migrations/NNNN_name.sql` file starts with.
fn schema_version() {
    println!("cargo:rerun-if-changed=migrations");
    let manifest = std::env::var("CARGO_MANIFEST_DIR").unwrap_or_else(|_| ".".into());
    let newest = std::fs::read_dir(Path::new(&manifest).join("migrations"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().into_string().ok())
        .filter(|n| n.ends_with(".sql"))
        .filter_map(|n| n.split('_').next()?.parse::<i64>().ok())
        .max()
        .unwrap_or(0);
    println!("cargo:rustc-env=BASELINE_SCHEMA_VERSION={newest}");
}

fn main() {
    demo_theme();
    schema_version();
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
