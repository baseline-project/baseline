//! `baseline snapshot …`. The public edition's binary calls [`run`] with `public: true`: it
//! imports, verifies and rolls back, and cannot make keys or snapshots.
use super::{export, format, import, live};
use std::path::PathBuf;

pub const USAGE: &str = "\
usage: baseline snapshot keygen <dir>
       baseline snapshot export [--site HOST] [--since SEQ] [--out FILE]
       baseline snapshot import <file> [--no-warm]
       baseline snapshot verify
       baseline snapshot rollback

  keygen    write a new signing key: <dir>/snapshot.key (secret: the management side only,
            BASELINE_SNAPSHOT_KEY) and <dir>/snapshot.pub (pin it on the public side,
            BASELINE_SNAPSHOT_PUBLIC_KEY)
  export    write the site's published content as one signed file; --since SEQ writes a
            delta from publish sequence SEQ (the sequence `verify` prints on the public side);
            needs DATABASE_URL and BASELINE_SNAPSHOT_KEY
  import    check and apply a snapshot on the public side: a delta in place, a full snapshot
            into the standby database, which goes live once it passes its smoke check;
            needs BASELINE_IMPORT_DATABASE_URL (the import's writer role) and
            BASELINE_SNAPSHOT_PUBLIC_KEY (BASELINE_PUBLIC_DATABASES, BASELINE_PUBLIC_STATE_DIR
            and BASELINE_PUBLIC_READ_ROLE are optional)
  verify    recompute the live database's content checksum and list every row that drifted;
            exits 1 on drift
  rollback  make the previous database live again (after a full import)

See docs/public-edition-snapshots.md.
";

fn usage() -> anyhow::Result<i32> {
    eprint!("{USAGE}");
    Ok(2)
}

/// Runs `snapshot <args>`; the exit status.
pub async fn run(args: &[String], public: bool) -> anyhow::Result<i32> {
    let value_of = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1).cloned())
    };
    let plain: Vec<&String> = args
        .iter()
        .enumerate()
        .filter(|(i, a)| {
            !a.starts_with("--")
                && !(*i > 0 && matches!(args[i - 1].as_str(), "--site" | "--since" | "--out"))
        })
        .map(|(_, a)| a)
        .collect();
    match (plain.first().map(|s| s.as_str()), public) {
        (Some("keygen"), false) => {
            let Some(dir) = plain.get(1) else {
                return usage();
            };
            let (secret, public, key) = format::keygen(std::path::Path::new(dir.as_str()))?;
            println!(
                "wrote {} (secret: keep it on the management side only) and {}",
                secret.display(),
                public.display()
            );
            println!("public key {} (id {})", key.to_text(), key.id());
            Ok(0)
        }
        (Some("export"), false) => {
            let key_path = std::env::var("BASELINE_SNAPSHOT_KEY").map_err(|_| {
                anyhow::anyhow!("BASELINE_SNAPSHOT_KEY is not set: the path of the signing key")
            })?;
            let key = format::read_secret(std::path::Path::new(&key_path))?;
            let since = match value_of("--since") {
                Some(s) => Some(
                    s.parse::<i64>()
                        .map_err(|_| anyhow::anyhow!("--since takes a sequence number"))?,
                ),
                None => None,
            };
            let config = crate::Config::from_env()?;
            let db = crate::db::connect(&config.database_url).await?;
            crate::db::migrate(&db).await?;
            let site = match value_of("--site") {
                Some(h) => {
                    sqlx::query_scalar("SELECT site_id FROM site_domain WHERE host = lower($1)")
                        .bind(&h)
                        .fetch_optional(&db)
                        .await?
                        .ok_or_else(|| anyhow::anyhow!("no site answers at {h}"))?
                }
                None => crate::sites::id(&db)
                    .await
                    .map_err(|e| anyhow::anyhow!("{e}: name the site with --site HOST"))?,
            };
            let out = value_of("--out").map(PathBuf::from).unwrap_or_else(|| {
                PathBuf::from(format!(
                    "snapshot-{}-{}.bls",
                    chrono::Utc::now().format("%Y%m%dT%H%M%SZ"),
                    if since.is_some() { "delta" } else { "full" }
                ))
            });
            let store = crate::media::store::from_env();
            let e = export::export(&db, site, since, &out, &key, store.as_ref()).await?;
            let m = &e.manifest;
            println!(
                "wrote {}: {} snapshot of site {}, sequence {}{}",
                out.display(),
                m.kind.as_str(),
                m.site,
                m.sequence,
                m.base.map_or_else(String::new, |b| format!(" (from {b})"))
            );
            println!(
                "{} pages, {} taken off the site, {} files; content checksum {}",
                e.items, e.removals, e.files, m.checksum
            );
            for k in &e.missing_files {
                eprintln!("warning: media file {k} is not in the store; left out");
            }
            Ok(0)
        }
        (Some("import"), _) => {
            let Some(file) = plain.get(1) else {
                return usage();
            };
            let key = format::read_public(&std::env::var("BASELINE_SNAPSHOT_PUBLIC_KEY").map_err(
                |_| anyhow::anyhow!("BASELINE_SNAPSHOT_PUBLIC_KEY is not set: the pinned public key, or its file"),
            )?)?;
            let target = live::Target::from_env()?;
            let store = crate::media::store::from_env();
            let opts = import::Options {
                warm: !args.iter().any(|a| a == "--no-warm"),
                ..Default::default()
            };
            match import::import(
                std::path::Path::new(file.as_str()),
                &key,
                &target,
                store.as_ref(),
                &opts,
            )
            .await
            {
                Ok(i) => {
                    for w in &i.warnings {
                        eprintln!("warning: {w}");
                    }
                    println!(
                        "imported a {} snapshot: sequence {}, {} pages ({} taken off), {} files, {} pages drawn; content checksum {}",
                        i.kind.as_str(),
                        i.sequence,
                        i.items,
                        i.removed,
                        i.files,
                        i.pages,
                        i.checksum
                    );
                    if i.kind == super::Kind::Full {
                        println!(
                            "{} is live now: send the server SIGHUP so it reconnects",
                            i.database
                        );
                    }
                    Ok(0)
                }
                Err(e) => {
                    eprintln!("{e}");
                    Ok(1)
                }
            }
        }
        (Some("verify"), _) => {
            let target = live::Target::from_env()?;
            let l = live::read(&target.state_dir)?
                .ok_or_else(|| anyhow::anyhow!("no snapshot has been imported yet"))?;
            let db = import::connect(&target.url_for(&l.live)?).await?;
            let d = import::verify(&db).await?;
            println!(
                "live database {}: site {}, sequence {}",
                l.live,
                d.site.map(|s| s.to_string()).unwrap_or_default(),
                d.sequence
            );
            if d.is_clean() {
                println!("no drift: content checksum {}", d.actual);
                return Ok(0);
            }
            println!(
                "DRIFT: the content checksum is {}, the snapshot said {}",
                d.actual, d.expected
            );
            for (what, list) in [
                ("missing", &d.missing),
                ("changed", &d.changed),
                ("not in the snapshot", &d.extra),
            ] {
                for r in list.iter().take(200) {
                    println!("  {what}: {r}");
                }
                if list.len() > 200 {
                    println!("  … and {} more {what}", list.len() - 200);
                }
            }
            println!("send a full snapshot to repair it");
            Ok(1)
        }
        (Some("rollback"), _) => {
            let target = live::Target::from_env()?;
            let l = import::rollback(&target).await?;
            println!(
                "{} is live again (sequence {}); {} is kept as the previous. Send the server SIGHUP.",
                l.live,
                l.sequence,
                l.previous.as_deref().unwrap_or("")
            );
            Ok(0)
        }
        _ => usage(),
    }
}
