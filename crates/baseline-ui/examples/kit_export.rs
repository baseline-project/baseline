//! Write the gallery and the assets to a folder, for screenshots and axe without the server.
//!
//! `corgi run -p baseline-ui --example kit_export -- <out dir>`, then serve the folder over HTTP
//! (e.g. `python3 -m http.server -d <out dir> 8765`) and open /_kit/.

use std::{fs, path::PathBuf};

fn main() -> std::io::Result<()> {
    let out = PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| "kit-out".into()));
    for (slug, _) in baseline_ui::gallery::PAGES {
        let dir = out
            .join(baseline_ui::gallery::BASE.trim_start_matches('/'))
            .join(slug);
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("index.html"),
            baseline_ui::gallery::render(slug).unwrap(),
        )?;
    }
    let assets = out.join(baseline_ui::assets::PREFIX.trim_matches('/'));
    for a in baseline_ui::assets::assets() {
        let p = assets.join(&a.path);
        fs::create_dir_all(p.parent().unwrap())?;
        fs::write(p, &a.bytes)?;
    }
    println!("{}", out.display());
    Ok(())
}
