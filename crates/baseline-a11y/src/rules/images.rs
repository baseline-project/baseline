//! Images: missing, placeholder and duplicated descriptions; decoration;
//! image-only links.

use super::{Rule, Sink, contains_image, has_role, normalize, words};
use crate::Context;
use crate::doc::Doc;

/// Images that need a text alternative: `img`, `input type=image`,
/// `area[href]`, and `role=img`. Skips hidden ones and declared decoration.
fn images(doc: &Doc) -> Vec<usize> {
    let mut v: Vec<usize> = doc.tagged("img").to_vec();
    v.extend(doc.tagged("input").iter().copied().filter(|&i| {
        doc.els[i]
            .attr("type")
            .is_some_and(|t| t.eq_ignore_ascii_case("image"))
    }));
    v.extend(
        doc.tagged("area")
            .iter()
            .copied()
            .filter(|&i| doc.els[i].has("href")),
    );
    v.extend(
        doc.with_role(&["img"])
            .into_iter()
            .filter(|&i| doc.els[i].name != "img"),
    );
    v.sort_unstable();
    v.dedup();
    v.retain(|&i| !doc.els[i].hidden);
    v
}

fn is_presentational(doc: &Doc, i: usize) -> bool {
    has_role(doc, i, &["presentation", "none"])
}

/// The link `i` sits in, if that link has no name at all (reported once, by
/// `img-link-no-text`, instead of once per image).
fn in_nameless_link(doc: &Doc, i: usize) -> bool {
    doc.closest(i, &["a"])
        .is_some_and(|a| doc.els[a].has("href") && doc.accessible_name(a).is_empty())
}

pub(crate) struct AltMissing;
impl Rule for AltMissing {
    fn id(&self) -> &'static str {
        "img-alt-missing"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        let imgs = images(doc);
        out.examined(imgs.len());
        for i in imgs {
            let e = &doc.els[i];
            if e.name == "img" && is_presentational(doc, i) {
                continue;
            }
            let has_alt = matches!(e.name, "img" | "input" | "area") && e.has("alt");
            if has_alt || !doc.accessible_name(i).is_empty() {
                continue;
            }
            if in_nameless_link(doc, i) {
                continue;
            }
            out.at(i, &[]);
        }
    }
}

const FILLER: &[&str] = &[
    "image",
    "img",
    "images",
    "photo",
    "photos",
    "photograph",
    "picture",
    "pic",
    "graphic",
    "logo",
    "icon",
    "spacer",
    "placeholder",
    "blank",
    "untitled",
    "alt",
    "alt text",
    "alternative text",
    "image description",
    "description",
    "banner",
    "thumbnail",
    "thumb",
    "screenshot",
    "null",
    "none",
    "undefined",
    "default",
    "temp",
    "test",
    "featured image",
    "hero image",
    "header image",
    "image placeholder",
    "photo placeholder",
    "insert image",
    "add image",
    "click to enlarge",
    "enlarge",
    "an image",
    "a photo",
    "a picture",
    "the image",
    "image of",
    "photo of",
    "picture of",
];

const IMAGE_EXTENSIONS: &[&str] = &[
    "jpg", "jpeg", "png", "gif", "webp", "svg", "avif", "bmp", "tif", "tiff", "heic", "ico",
];

/// File name stem of a URL (`/a/inspections-counter.jpg?x` → `inspections-counter`).
fn file_stem(src: &str) -> Option<String> {
    let path = src.split(['?', '#']).next()?;
    let file = path.rsplit('/').next()?;
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    (!stem.is_empty()).then(|| stem.to_lowercase())
}

fn looks_like_filename(alt: &str) -> bool {
    let t = alt.trim();
    let l = t.to_lowercase();
    if let Some((_, ext)) = l.rsplit_once('.')
        && IMAGE_EXTENSIONS.contains(&ext)
    {
        return true;
    }
    if l.starts_with("screen shot ") || l.starts_with("screenshot ") {
        return l.chars().any(|c| c.is_ascii_digit());
    }
    if t.contains(' ') {
        return false;
    }
    // Camera and export names: IMG_1234, DSC_0001, DSCN0042, PXL_20240101_…, image001
    const CAMERA: &[&str] = &[
        "img_", "img-", "dsc_", "dsc-", "dscn", "dscf", "pxl_", "mvimg_", "image0", "photo_",
        "gopr",
    ];
    CAMERA.iter().any(|p| l.starts_with(p)) && l.chars().any(|c| c.is_ascii_digit())
}

/// Why an alt text is filler, if it is.
pub(crate) fn filler_reason(alt: &str, src: Option<&str>) -> bool {
    let n = normalize(alt);
    if n.is_empty() {
        // Only punctuation (e.g. "*", "-") is filler; truly empty is decoration.
        return !alt.trim().is_empty();
    }
    if FILLER.contains(&n.as_str()) {
        return true;
    }
    if looks_like_filename(alt) {
        return true;
    }
    let w = words(alt);
    // Only digits ("1", "2024").
    if w.iter().all(|w| w.chars().all(|c| c.is_ascii_digit())) {
        return true;
    }
    // The same word over and over ("photo photo", "image image image").
    if w.len() >= 2 && w.iter().all(|x| x == &w[0]) {
        return true;
    }
    // Filler word plus a number ("image 3", "photo 12").
    if w.len() == 2 && FILLER.contains(&w[0].as_str()) && w[1].chars().all(|c| c.is_ascii_digit()) {
        return true;
    }
    // Alt is just the file name without its extension.
    if let Some(stem) = src.and_then(file_stem) {
        let stem_has_marks = stem.contains(['-', '_']) || stem.chars().any(|c| c.is_ascii_digit());
        if stem_has_marks
            && (alt.trim().to_lowercase() == stem || n == normalize(&stem.replace(['-', '_'], " ")))
        {
            return true;
        }
    }
    false
}

/// Signs an image is decoration only.
pub(crate) fn looks_decorative(doc: &Doc, i: usize) -> bool {
    let e = &doc.els[i];
    if e.name != "img" {
        return false;
    }
    if is_presentational(doc, i) {
        return true;
    }
    if let Some(src) = e.attr("src") {
        let stem = file_stem(src).unwrap_or_default();
        const MARKS: &[&str] = &[
            "spacer",
            "blank",
            "pixel",
            "transparent",
            "divider",
            "shim",
            "1x1",
            "clear",
        ];
        if MARKS.iter().any(|m| {
            stem == *m
                || stem.starts_with(&format!("{m}-"))
                || stem.starts_with(&format!("{m}_"))
                || stem.ends_with(&format!("-{m}"))
                || stem.ends_with(&format!("_{m}"))
        }) {
            return true;
        }
    }
    let px = |a: &str| {
        e.attr(a)
            .and_then(|v| v.trim().trim_end_matches("px").parse::<u32>().ok())
    };
    if let (Some(w), Some(h)) = (px("width"), px("height"))
        && (w <= 2 || h <= 2)
    {
        return true;
    }
    if let Some(class) = e.attr("class") {
        let c = class.to_lowercase();
        if ["decorative", "spacer", "divider", "ornament", "flourish"]
            .iter()
            .any(|m| c.split_ascii_whitespace().any(|t| t.contains(m)))
        {
            return true;
        }
    }
    false
}

pub(crate) struct AltFiller;
impl Rule for AltFiller {
    fn id(&self) -> &'static str {
        "img-alt-filler"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        for i in images(doc) {
            let e = &doc.els[i];
            if looks_decorative(doc, i) {
                continue;
            }
            let alt = match e.name {
                "img" | "input" | "area" => e.attr("alt"),
                _ => e.attr("aria-label"),
            };
            let Some(alt) = alt else { continue };
            if filler_reason(alt, e.attr("src")) {
                out.at(i, &[("alt", alt.trim().to_string())]);
            }
        }
    }
}

/// Text of a caption next to image `i`: its figure's figcaption, or a
/// following sibling whose class says it is a caption.
fn nearby_caption(doc: &Doc, i: usize) -> Option<String> {
    if let Some(f) = doc.closest(i, &["figure"])
        && let Some(&c) = doc.els[f]
            .children
            .iter()
            .find(|&&c| doc.els[c].name == "figcaption")
    {
        return Some(doc.text(c));
    }
    // Climb out of a wrapping link or picture.
    let mut node = i;
    while let Some(p) = doc.els[node].parent
        && matches!(doc.els[p].name, "a" | "picture")
    {
        node = p;
    }
    let parent = doc.els[node].parent?;
    let sibs = &doc.els[parent].children;
    let pos = sibs.iter().position(|&s| s == node)?;
    let next = *sibs.get(pos + 1)?;
    let is_caption = doc.els[next]
        .attr("class")
        .is_some_and(|c| c.to_lowercase().contains("caption"));
    is_caption.then(|| doc.text(next))
}

pub(crate) struct AltRepeatsCaption;
impl Rule for AltRepeatsCaption {
    fn id(&self) -> &'static str {
        "img-alt-repeats-caption"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        for i in images(doc) {
            let Some(alt) = doc.els[i].attr("alt") else {
                continue;
            };
            let a = words(alt);
            if a.is_empty() {
                continue;
            }
            let Some(caption) = nearby_caption(doc, i) else {
                continue;
            };
            let c = words(&caption);
            if c.is_empty() {
                continue;
            }
            // Same words, or the alt is the caption's opening and covers most of it.
            let same = a == c || (c.starts_with(&a) && a.len() * 5 >= c.len() * 4);
            if same {
                out.at(i, &[]);
            }
        }
    }
}

pub(crate) struct DecorativeAlt;
impl Rule for DecorativeAlt {
    fn id(&self) -> &'static str {
        "img-decorative-alt"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        for &i in doc.tagged("img") {
            let e = &doc.els[i];
            let Some(alt) = e.attr("alt") else { continue };
            if alt.trim().is_empty() {
                continue;
            }
            // aria-hidden with a description is a contradiction too.
            let aria_hidden = e
                .attr("aria-hidden")
                .is_some_and(|v| v.trim().eq_ignore_ascii_case("true"));
            if aria_hidden || looks_decorative(doc, i) {
                out.at(i, &[("alt", alt.trim().to_string())]);
            }
        }
    }
}

pub(crate) struct LinkNoText;
impl Rule for LinkNoText {
    fn id(&self) -> &'static str {
        "img-link-no-text"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        for a in super::links(doc) {
            if contains_image(doc, a) && doc.accessible_name(a).is_empty() {
                out.at(a, &[]);
            }
        }
    }
}
