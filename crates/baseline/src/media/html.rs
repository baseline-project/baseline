//! Markup for showing media in templates: `<picture>` with AVIF and WebP sources and an `<img>`
//! that always has `width`, `height` (no layout shift) and `alt`; and, for a file that is not
//! a picture, a link to it ([`file_link`]).
//!
//! ```ignore
//! {{ crate::media::html::picture(m, &Pic::new("(min-width: 64rem) 50vw, 100vw"))|safe }}
//! {{ crate::media::html::picture(m, &Pic::new("100vw").crop("banner").eager())|safe }}
//! ```
//!
//! Until the derivatives are made, the `<img>` points at the original (the browser scales it
//! to fit); nothing waits for the job.

use super::Media;
use super::derive::Derivative;
use crate::content::html::escape;

/// How to show one image.
#[derive(Clone, Debug)]
pub struct Pic<'a> {
    /// The `sizes` attribute: how wide the image is shown at each viewport width.
    pub sizes: &'a str,
    /// A crop style's name, or the whole image.
    pub crop: Option<&'a str>,
    /// `loading="lazy"` unless the image is above the fold.
    pub lazy: bool,
    pub class: &'a str,
}

impl<'a> Pic<'a> {
    pub fn new(sizes: &'a str) -> Self {
        Pic {
            sizes,
            crop: None,
            lazy: true,
            class: "",
        }
    }
    pub fn crop(mut self, name: &'a str) -> Self {
        self.crop = Some(name);
        self
    }
    pub fn eager(mut self) -> Self {
        self.lazy = false;
        self
    }
    pub fn class(mut self, c: &'a str) -> Self {
        self.class = c;
        self
    }
}

fn srcset(list: &[&Derivative]) -> String {
    list.iter()
        .map(|d| format!("{} {}w", escape(&d.url()), d.width))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The alt attribute's value: empty for a decorative image.
pub fn alt(m: &Media) -> &str {
    if m.decorative { "" } else { &m.alt_text }
}

/// The `alt` attribute as markup, with its leading space.
///
/// An image that needs a description and has none gets no attribute at all. `alt=""` says
/// "decorative": it would hide the picture from screen readers and the gap from every
/// accessibility check, ours first ("Images have descriptions: Passed"). The admin's upload
/// screens insist on a description or the decorative mark, but the API and imports can
/// bring a picture in without either.
fn alt_attr(m: &Media) -> String {
    if m.missing_alt() {
        String::new()
    } else {
        format!(" alt=\"{}\"", escape(alt(m)))
    }
}

/// `<picture>` (or a plain `<img>` while derivatives are on their way) for an image.
pub fn picture(m: &Media, p: &Pic) -> String {
    let ready = m.ready();
    let mut chosen: Vec<&Derivative> = ready
        .iter()
        .filter(|d| match p.crop {
            Some(c) => d.crop && d.name == c,
            None => !d.crop,
        })
        .collect();
    chosen.sort_by_key(|d| d.width);
    chosen.dedup_by(|a, b| a.key == b.key);
    let class = if p.class.is_empty() {
        String::new()
    } else {
        format!(" class=\"{}\"", escape(p.class))
    };
    let loading = if p.lazy {
        " loading=\"lazy\" decoding=\"async\""
    } else {
        " fetchpriority=\"high\""
    };
    let alt = alt_attr(m);
    let fallback_fmt = match m.ext.as_str() {
        "png" => "png",
        "webp" => "webp",
        _ => "jpg",
    };
    let fallbacks: Vec<&Derivative> = chosen
        .iter()
        .copied()
        .filter(|d| d.format == fallback_fmt)
        .collect();
    let Some(largest) = fallbacks.last() else {
        // Not made yet (or not an image we derive): the original, at its own shape.
        let dims = match (m.width, m.height) {
            (Some(w), Some(h)) => format!(" width=\"{w}\" height=\"{h}\""),
            _ => String::new(),
        };
        return format!(
            "<img{class} src=\"{}\"{dims}{alt}{loading}>",
            escape(&m.url())
        );
    };
    let mut out = String::from("<picture>");
    for fmt in ["avif", "webp"] {
        if fmt == fallback_fmt {
            continue;
        }
        let list: Vec<&Derivative> = chosen.iter().copied().filter(|d| d.format == fmt).collect();
        if !list.is_empty() {
            out.push_str(&format!(
                "<source type=\"{}\" srcset=\"{}\" sizes=\"{}\">",
                super::derive::mime_of(fmt),
                srcset(&list),
                escape(p.sizes)
            ));
        }
    }
    out.push_str(&format!(
        "<img{class} src=\"{}\" srcset=\"{}\" sizes=\"{}\" width=\"{}\" height=\"{}\"{alt}{loading}></picture>",
        escape(&largest.url()),
        srcset(&fallbacks),
        escape(p.sizes),
        largest.width,
        largest.height,
    ));
    out
}

/// A link to a file that is not a picture (a PDF, a spreadsheet, a recording), as public pages
/// show one in a file field (docs/theme.md):
///
/// ```html
/// <a class="file" href="/media/o/ab/….pdf" data-media-id="…">Select Board agenda, March 4 (PDF, 240 KB)</a>
/// ```
///
/// The link's words are the file's title ([`Media::title`]: the editor's own words for it,
/// or the name worked out from its file name), then what kind of file it is and how big, in
/// plain words and inside the link, so it says what it opens wherever it is read out, a list of
/// the page's links included (WCAG 2.4.4). The size keeps its number and its unit together
/// with a no-break space, so a narrow column never ends a line on `1.3` and starts the next
/// with `MB`. It opens where the visitor is, and the browser decides whether to show the file
/// or save it: no `target`, no `download`.
pub fn file_link(m: &Media) -> String {
    link(m, &format!(" ({})", file_kind(m)))
}

/// [`file_link`] where the line above it says what kind of file it is and how big (a search
/// result's type): the link says it to a screen reader alone.
pub fn result_link(m: &Media) -> String {
    link(
        m,
        &format!("<span class=\"sr-only\"> ({})</span>", file_kind(m)),
    )
}

/// "PDF, 240 KB": what kind of file it is and how big.
pub fn file_kind(m: &Media) -> String {
    format!(
        "{}, {}",
        m.type_label(),
        super::human_size(m.size).replace(' ', "\u{a0}")
    )
}

fn link(m: &Media, after: &str) -> String {
    format!(
        "<a class=\"file\" href=\"{}\" data-media-id=\"{}\">{}{after}</a>",
        escape(&m.url()),
        m.id,
        escape(&m.title())
    )
}

/// The file to show when a page is shared (`og:image`): the "social" crop (1.9:1) as JPEG or
/// PNG, else the largest whole-image JPEG or PNG, else the original. `(address, width, height)`;
/// the address is absolute only when files are served from elsewhere.
pub fn share(m: &Media) -> Option<(String, u32, u32)> {
    let ready = m.ready();
    let plain = |d: &&Derivative| d.format == "jpg" || d.format == "png";
    if let Some(d) = ready
        .iter()
        .filter(plain)
        .filter(|d| d.crop && d.name == "social")
        .max_by_key(|d| d.width)
    {
        return Some((d.url(), d.width, d.height));
    }
    if let Some(d) = ready
        .iter()
        .filter(plain)
        .filter(|d| !d.crop)
        .max_by_key(|d| d.width)
    {
        return Some((d.url(), d.width, d.height));
    }
    let (w, h) = (m.width?, m.height?);
    Some((m.url(), u32::try_from(w).ok()?, u32::try_from(h).ok()?))
}

/// The smallest ready derivative of the whole image (admin thumbnails), preferring AVIF.
pub fn thumb(m: &Media) -> Option<Derivative> {
    let ready = m.ready();
    let smallest = ready.iter().filter(|d| !d.crop).map(|d| d.width).min()?;
    ["avif", "webp", "jpg", "png"].iter().find_map(|f| {
        ready
            .iter()
            .find(|d| !d.crop && d.width == smallest && d.format == *f)
            .cloned()
    })
}

/// A crop's smallest ready file, for the crop list on M03.
pub fn crop_thumb(m: &Media, name: &str) -> Option<Derivative> {
    let ready = m.ready();
    ["avif", "webp", "jpg", "png"].iter().find_map(|f| {
        ready
            .iter()
            .find(|d| d.crop && d.name == name && d.format == *f)
            .cloned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn media(derivatives: serde_json::Value) -> Media {
        Media {
            id: uuid::Uuid::nil(),
            kind: "image".into(),
            filename: "pier.jpg".into(),
            mime: "image/jpeg".into(),
            ext: "jpg".into(),
            size: 1,
            sha256: "ab".repeat(32),
            width: Some(2400),
            height: Some(1600),
            alt_text: "Sunrise over the pier & harbor".into(),
            decorative: false,
            caption: String::new(),
            credit: String::new(),
            title: String::new(),
            focal_x: 0.5,
            focal_y: 0.5,
            crops: json!({}),
            derivatives,
            derive_error: String::new(),
            usage_count: 0,
            uploaded_by: uuid::Uuid::nil(),
            created_at: chrono::Utc::now(),
            updated_at: chrono::Utc::now(),
        }
    }

    fn d(name: &str, format: &str, w: u32, sha: &str) -> serde_json::Value {
        json!({"name": name, "format": format, "width": w, "height": w * 2 / 3,
               "key": format!("d/cd/cd{name}{format}0000000000000000.{format}"), "bytes": 1, "sha": sha})
    }

    #[test]
    fn falls_back_to_the_original_until_derived() {
        let m = media(json!([]));
        let html = picture(&m, &Pic::new("100vw"));
        assert!(html.starts_with("<img src=\"/media/o/ab/"), "{html}");
        assert!(html.contains("width=\"2400\" height=\"1600\""));
        assert!(html.contains("alt=\"Sunrise over the pier &amp; harbor\""));
        assert!(html.contains("loading=\"lazy\""));
    }

    #[test]
    fn picture_has_sources_srcset_and_dimensions() {
        let sha = "ab".repeat(32);
        let m = media(json!([
            d("thumb", "jpg", 320, &sha),
            d("medium", "jpg", 960, &sha),
            d("thumb", "avif", 320, &sha),
            d("medium", "avif", 960, &sha),
            d("thumb", "webp", 320, "stale"),
        ]));
        let html = picture(&m, &Pic::new("(min-width: 64rem) 50vw, 100vw").eager());
        assert!(
            html.starts_with("<picture><source type=\"image/avif\" srcset=\""),
            "{html}"
        );
        assert!(html.contains(" 320w, "));
        assert!(
            !html.contains("image/webp"),
            "stale derivatives are ignored: {html}"
        );
        assert!(html.contains("width=\"960\" height=\"640\""));
        assert!(html.contains("fetchpriority=\"high\""));
        let mut deco = m.clone();
        deco.decorative = true;
        assert!(picture(&deco, &Pic::new("100vw")).contains("alt=\"\""));
        // No description and not marked decorative: no alt attribute, so the checks can see it.
        let mut bare = m.clone();
        bare.alt_text = "  ".into();
        assert!(bare.missing_alt());
        let html = picture(&bare, &Pic::new("100vw"));
        assert!(!html.contains("alt="), "{html}");
        assert!(
            html.contains("width=\"960\" height=\"640\" loading=\"lazy\""),
            "{html}"
        );
        assert_eq!(thumb(&m).unwrap().format, "avif");
    }
}
