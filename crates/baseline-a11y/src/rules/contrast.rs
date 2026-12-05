//! Contrast: theme colour pairs, and inline colours when both text and
//! background can be resolved from `style` attributes.

use std::collections::HashSet;

use scraper::Node;

use super::{Rule, Sink};
use crate::color::{Rgb, contrast_ratio, parse_color};
use crate::doc::Doc;
use crate::{Context, Detail};

/// WCAG 1.4.3 minimums.
fn required(large: bool) -> f64 {
    if large { 3.0 } else { 4.5 }
}

/// Show a ratio without rounding a failure up to a pass (4.499 → "4.49").
fn fmt_ratio(r: f64) -> String {
    format!("{:.2}", (r * 100.0).floor() / 100.0)
}

fn fmt_required(r: f64) -> String {
    if r.fract() == 0.0 {
        format!("{r:.0}")
    } else {
        format!("{r}")
    }
}

pub(crate) struct Theme;
impl Rule for Theme {
    fn id(&self) -> &'static str {
        "contrast-theme"
    }
    fn check(&self, _: &Doc, ctx: &Context, out: &mut Sink) {
        let mut n = 0;
        for pair in &ctx.theme {
            let (Some(fg), Some(bg)) =
                (parse_color(&pair.foreground), parse_color(&pair.background))
            else {
                continue;
            };
            n += 1;
            let ratio = contrast_ratio(fg, bg);
            let req = required(pair.large_text);
            if ratio < req {
                out.push(
                    None,
                    &[
                        ("pair", pair.name.clone()),
                        ("ratio", fmt_ratio(ratio)),
                        ("required", fmt_required(req)),
                    ],
                    Some(Detail::Contrast {
                        foreground: fg.hex(),
                        background: bg.hex(),
                        ratio: ratio as f32,
                        required: req as f32,
                        large_text: pair.large_text,
                    }),
                );
            }
        }
        out.examined(n);
    }
}

/// The value of CSS property `prop` in an inline style, if declared.
fn decl<'s>(style: &'s str, prop: &str) -> Option<&'s str> {
    style.split(';').rev().find_map(|d| {
        let (k, v) = d.split_once(':')?;
        k.trim().eq_ignore_ascii_case(prop).then(|| v.trim())
    })
}

enum Declared {
    No,
    Color(Rgb),
    /// Declared but not resolvable (a variable, an image, transparency…).
    Unknown,
}

fn own_fg(doc: &Doc, i: usize) -> Declared {
    match doc.els[i].attr("style").and_then(|s| decl(s, "color")) {
        None => Declared::No,
        Some(v) => parse_color(v).map_or(Declared::Unknown, Declared::Color),
    }
}

fn own_bg(doc: &Doc, i: usize) -> Declared {
    let Some(style) = doc.els[i].attr("style") else {
        return Declared::No;
    };
    if let Some(v) = decl(style, "background-image")
        && !v.trim().eq_ignore_ascii_case("none")
    {
        return Declared::Unknown;
    }
    let v = decl(style, "background").or(decl(style, "background-color"));
    match v {
        None => Declared::No,
        Some(v) => {
            let l = v.to_ascii_lowercase();
            if l.contains("url(") || l.contains("gradient") {
                return Declared::Unknown;
            }
            // `background: #fff no-repeat` → find a colour token.
            parse_color(v)
                .or_else(|| l.split_whitespace().find_map(parse_color))
                .map_or(Declared::Unknown, Declared::Color)
        }
    }
}

/// Nearest declared value on `i` or its ancestors. `None` if unresolvable.
fn resolve(doc: &Doc, i: usize, own: fn(&Doc, usize) -> Declared) -> Option<(Rgb, usize)> {
    for a in std::iter::once(i).chain(doc.ancestors(i)) {
        match own(doc, a) {
            Declared::No => continue,
            Declared::Color(c) => return Some((c, a)),
            Declared::Unknown => return None,
        }
    }
    None
}

fn font_px(doc: &Doc, i: usize) -> f64 {
    for a in std::iter::once(i).chain(doc.ancestors(i)) {
        if let Some(v) = doc.els[a].attr("style").and_then(|s| decl(s, "font-size")) {
            let v = v.trim().to_ascii_lowercase();
            let num = |suffix: &str| {
                v.strip_suffix(suffix)
                    .and_then(|n| n.trim().parse::<f64>().ok())
            };
            if let Some(n) = num("px") {
                return n;
            }
            if let Some(n) = num("pt") {
                return n * 4.0 / 3.0;
            }
            if let Some(n) = num("rem").or_else(|| num("em")) {
                return n * 16.0;
            }
            if let Some(n) = num("%") {
                return n / 100.0 * 16.0;
            }
        }
        let default = match doc.els[a].name {
            "h1" => 32.0,
            "h2" => 24.0,
            "h3" => 18.72,
            _ => continue,
        };
        return default;
    }
    16.0
}

fn bold(doc: &Doc, i: usize) -> bool {
    for a in std::iter::once(i).chain(doc.ancestors(i)) {
        if let Some(v) = doc.els[a]
            .attr("style")
            .and_then(|s| decl(s, "font-weight"))
        {
            let v = v.trim().to_ascii_lowercase();
            return v == "bold" || v == "bolder" || v.parse::<u32>().is_ok_and(|w| w >= 700);
        }
        if matches!(
            doc.els[a].name,
            "b" | "strong" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "th"
        ) {
            return true;
        }
    }
    false
}

fn has_direct_text(doc: &Doc, i: usize) -> bool {
    doc.els[i].el.children().any(|c| match c.value() {
        Node::Text(t) => !t.trim().is_empty(),
        _ => false,
    })
}

pub(crate) struct Inline;
impl Rule for Inline {
    fn id(&self) -> &'static str {
        "contrast-inline"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        let styled = doc.els.iter().any(|e| {
            e.attr("style").is_some_and(|s| {
                let l = s.to_ascii_lowercase();
                l.contains("color") || l.contains("background")
            })
        });
        if !styled {
            return;
        }
        // Report each (colour source, background source) pair once.
        let mut done: HashSet<(usize, usize)> = HashSet::new();
        let mut n = 0;
        for i in 0..doc.els.len() {
            if doc.els[i].hidden || !has_direct_text(doc, i) {
                continue;
            }
            let (Some((fg, fsrc)), Some((bg, bsrc))) =
                (resolve(doc, i, own_fg), resolve(doc, i, own_bg))
            else {
                continue;
            };
            if !done.insert((fsrc, bsrc)) {
                continue;
            }
            n += 1;
            let large = {
                let px = font_px(doc, i);
                px >= 24.0 || (px >= 18.66 && bold(doc, i))
            };
            let ratio = contrast_ratio(fg, bg);
            let req = required(large);
            if ratio < req {
                // Point at whichever declared the colour closest to the text.
                let at = fsrc.max(bsrc);
                out.push(
                    Some(at),
                    &[
                        ("fg", fg.hex()),
                        ("bg", bg.hex()),
                        ("ratio", fmt_ratio(ratio)),
                        ("required", fmt_required(req)),
                    ],
                    Some(Detail::Contrast {
                        foreground: fg.hex(),
                        background: bg.hex(),
                        ratio: ratio as f32,
                        required: req as f32,
                        large_text: large,
                    }),
                );
            }
        }
        out.examined(n);
    }
}
