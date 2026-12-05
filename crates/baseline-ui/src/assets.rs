//! Static assets (stylesheet, fonts, script) compiled into the binary with content-hashed names.
//!
//! Serve every entry of [`assets()`] at [`PREFIX`]`+ path` with
//! `Cache-Control: public, max-age=31536000, immutable`; the hash in the name changes whenever the bytes do.
//! Templates link them through [`url`].

use std::sync::LazyLock;

/// Where the server mounts the assets. `admin.css` refers to its fonts under this prefix.
pub const PREFIX: &str = "/assets/";

/// The `Cache-Control` value for every asset.
pub const CACHE_CONTROL: &str = "public, max-age=31536000, immutable";

/// One servable file.
#[derive(Debug)]
pub struct Asset {
    /// Logical name, e.g. `admin.css` or `fonts/dm-mono-latin-400-normal.woff2`.
    pub name: &'static str,
    /// Hashed path below [`PREFIX`], e.g. `admin.3f9a2c1e88b4.css`.
    pub path: String,
    pub bytes: Vec<u8>,
    pub content_type: &'static str,
}

struct Source {
    name: &'static str,
    bytes: &'static [u8],
    content_type: &'static str,
}

const FONTS: &[Source] = &[
    Source {
        name: "fonts/schibsted-grotesk-latin-wght-normal.woff2",
        bytes: include_bytes!("../assets/fonts/schibsted-grotesk-latin-wght-normal.woff2"),
        content_type: "font/woff2",
    },
    Source {
        name: "fonts/dm-mono-latin-400-normal.woff2",
        bytes: include_bytes!("../assets/fonts/dm-mono-latin-400-normal.woff2"),
        content_type: "font/woff2",
    },
    Source {
        name: "fonts/dm-mono-latin-500-normal.woff2",
        bytes: include_bytes!("../assets/fonts/dm-mono-latin-500-normal.woff2"),
        content_type: "font/woff2",
    },
];

const OTHER: &[Source] = &[
    Source {
        name: "kit.js",
        bytes: include_bytes!("../assets/kit.js"),
        content_type: "text/javascript; charset=utf-8",
    },
    // The inline editor (C05), built from `editor/` by `editor/build.sh`. Loaded only by the
    // editor page.
    Source {
        name: "editor.js",
        bytes: include_bytes!("../assets/editor.js"),
        content_type: "text/javascript; charset=utf-8",
    },
    // The ⌘K search overlay (H02), on every admin page; the band's search works without it.
    Source {
        name: "search.js",
        bytes: include_bytes!("../assets/search.js"),
        content_type: "text/javascript; charset=utf-8",
    },
    // Drag to reorder, on the screens whose lists have Position selects.
    Source {
        name: "sort.js",
        bytes: include_bytes!("../assets/sort.js"),
        content_type: "text/javascript; charset=utf-8",
    },
    Source {
        name: "media.js",
        bytes: include_bytes!("../assets/media.js"),
        content_type: "text/javascript; charset=utf-8",
    },
    Source {
        name: "favicon.svg",
        bytes: include_bytes!("../assets/favicon.svg"),
        content_type: "image/svg+xml",
    },
];

const CSS: &str = include_str!("../assets/admin.css");

/// FNV-1a, 64 bit: enough to bust caches, no dependency.
fn hash(bytes: &[u8]) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    format!("{:012x}", h >> 16)
}

fn hashed(name: &str, bytes: &[u8]) -> String {
    let h = hash(bytes);
    match name.rsplit_once('.') {
        Some((stem, ext)) => format!("{stem}.{h}.{ext}"),
        None => format!("{name}.{h}"),
    }
}

static ASSETS: LazyLock<Vec<Asset>> = LazyLock::new(|| {
    let mut out = Vec::new();
    let mut css = CSS.to_owned();
    for s in FONTS.iter().chain(OTHER) {
        let path = hashed(s.name, s.bytes);
        // admin.css names its fonts by their plain path; point it at the hashed one.
        css = css.replace(&format!("{PREFIX}{}", s.name), &format!("{PREFIX}{path}"));
        out.push(Asset {
            name: s.name,
            path,
            bytes: s.bytes.to_vec(),
            content_type: s.content_type,
        });
    }
    out.push(Asset {
        name: "admin.css",
        path: hashed("admin.css", css.as_bytes()),
        bytes: css.into_bytes(),
        content_type: "text/css; charset=utf-8",
    });
    out
});

/// Every asset with its hashed path, bytes and content type.
pub fn assets() -> &'static [Asset] {
    &ASSETS
}

/// The asset served at `path` (below [`PREFIX`], no leading slash).
pub fn get(path: &str) -> Option<&'static Asset> {
    ASSETS.iter().find(|a| a.path == path)
}

/// An asset by its logical name (`admin.css`), for tools that cannot know the hash.
pub fn by_name(name: &str) -> Option<&'static Asset> {
    ASSETS.iter().find(|a| a.name == name)
}

/// The full URL of an asset by its logical name, e.g. `url("admin.css")` gives `/assets/admin.<hash>.css`.
///
/// Panics if there is no such asset: names are fixed at compile time.
pub fn url(name: &str) -> String {
    let a = ASSETS
        .iter()
        .find(|a| a.name == name)
        .unwrap_or_else(|| panic!("no asset named {name:?}"));
    format!("{PREFIX}{}", a.path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn css_points_at_hashed_fonts() {
        let css = std::str::from_utf8(&get(&url("admin.css")[PREFIX.len()..]).unwrap().bytes)
            .unwrap()
            .to_owned();
        for f in FONTS {
            assert!(
                !css.contains(&format!("{PREFIX}{}", f.name)),
                "{} not rewritten",
                f.name
            );
            assert!(css.contains(&url(f.name)), "{} missing from css", f.name);
        }
    }

    #[test]
    fn paths_are_unique_and_hashed() {
        let mut paths: Vec<_> = assets().iter().map(|a| a.path.as_str()).collect();
        paths.sort_unstable();
        paths.dedup();
        assert_eq!(paths.len(), assets().len());
        assert!(url("kit.js").starts_with("/assets/kit."));
        assert!(get("admin.css").is_none(), "get takes hashed paths only");
        assert!(by_name("admin.css").is_some());
    }
}
