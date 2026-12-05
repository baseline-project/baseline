//! Structure: lists typed as paragraphs, line breaks used for spacing.

use scraper::{ElementRef, Node};

use super::{Rule, Sink};
use crate::Context;
use crate::doc::Doc;

const BULLETS: &[char] = &[
    '•', '·', '◦', '▪', '▫', '■', '□', '●', '○', '►', '▸', '‣', '⁃', '✓', '✔', '→', '➢', '❖',
];
const DASHES: &[char] = &['-', '*', '–', '—', '+'];

/// The list marker `text` starts with, if any.
pub(crate) fn marker(text: &str) -> Option<String> {
    let t = text.trim_start();
    let mut chars = t.chars();
    let first = chars.next()?;
    if BULLETS.contains(&first) {
        return Some(first.to_string());
    }
    let second = chars.next();
    if DASHES.contains(&first) && second.is_some_and(char::is_whitespace) {
        return Some(first.to_string());
    }
    // "1." "12)" "a)"
    let b = t.as_bytes();
    let digits = b.iter().take_while(|c| c.is_ascii_digit()).count();
    if (1..=2).contains(&digits)
        && matches!(b.get(digits), Some(b'.' | b')'))
        && b.get(digits + 1).is_some_and(u8::is_ascii_whitespace)
    {
        return Some(t[..=digits].to_string());
    }
    if b.first().is_some_and(u8::is_ascii_lowercase)
        && b.get(1) == Some(&b')')
        && b.get(2).is_some_and(u8::is_ascii_whitespace)
    {
        return Some(t[..2].to_string());
    }
    None
}

/// Lines of a paragraph split at `<br>`.
fn br_lines(el: ElementRef<'_>) -> Vec<String> {
    let mut lines = vec![String::new()];
    fn walk(el: ElementRef<'_>, lines: &mut Vec<String>) {
        for c in el.children() {
            match c.value() {
                Node::Text(t) => lines.last_mut().unwrap().push_str(t),
                Node::Element(e) if e.name() == "br" => lines.push(String::new()),
                Node::Element(_) => {
                    if let Some(ce) = ElementRef::wrap(c) {
                        walk(ce, lines);
                    }
                }
                _ => {}
            }
        }
    }
    walk(el, &mut lines);
    lines.retain(|l| !l.trim().is_empty());
    lines
}

pub(crate) struct FakeList;
impl Rule for FakeList {
    fn id(&self) -> &'static str {
        "fake-list"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        let paras = doc.tagged("p");
        out.examined(paras.len());
        let mut i = 0;
        // Runs of sibling paragraphs that start with a marker.
        while i < paras.len() {
            let p = paras[i];
            if doc.els[p].hidden {
                i += 1;
                continue;
            }
            let lines = br_lines(doc.els[p].el);
            let marked = lines.iter().filter(|l| marker(l).is_some()).count();
            if lines.len() >= 2 && marked >= 2 && marked * 2 >= lines.len() {
                let m = lines.iter().find_map(|l| marker(l)).unwrap_or_default();
                out.at(p, &[("count", marked.to_string()), ("marker", m)]);
                i += 1;
                continue;
            }
            let Some(m) = marker(&doc.visible_text(p)) else {
                i += 1;
                continue;
            };
            // Extend over following sibling paragraphs.
            let parent = doc.els[p].parent;
            let sibs = parent
                .map(|q| doc.els[q].children.as_slice())
                .unwrap_or(&[]);
            let pos = sibs.iter().position(|&s| s == p).unwrap_or(0);
            let mut run = 1;
            for &s in &sibs[pos + 1..] {
                if doc.els[s].name == "p" && marker(&doc.visible_text(s)).is_some() {
                    run += 1;
                } else {
                    break;
                }
            }
            if run >= 2 {
                out.at(p, &[("count", run.to_string()), ("marker", m)]);
            }
            // Skip the paragraphs in this run.
            let last = sibs.get(pos + run - 1).copied().unwrap_or(p);
            while i < paras.len() && paras[i] <= last {
                i += 1;
            }
        }
    }
}

fn is_empty_para(doc: &Doc, p: usize) -> bool {
    doc.visible_text(p).trim().is_empty()
        && doc
            .descendants(p)
            .all(|d| matches!(doc.els[d].name, "br" | "span" | "strong" | "em" | "b" | "i"))
}

pub(crate) struct BrSpacing;
impl Rule for BrSpacing {
    fn id(&self) -> &'static str {
        "br-spacing"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        // Runs of three or more <br>.
        let mut parents: Vec<usize> = doc
            .tagged("br")
            .iter()
            .filter_map(|&b| doc.els[b].parent)
            .collect();
        parents.dedup();
        for p in parents {
            let mut run = 0usize;
            let mut first: Option<usize> = None;
            let flush = |run: &mut usize, first: &mut Option<usize>, out: &mut Sink| {
                if *run >= 3
                    && let Some(f) = *first
                {
                    out.at(
                        f,
                        &[("count", run.to_string()), ("what", "line breaks".into())],
                    );
                }
                *run = 0;
                *first = None;
            };
            for c in doc.els[p].el.children() {
                match c.value() {
                    Node::Text(t) if t.trim().is_empty() => {}
                    Node::Element(e) if e.name() == "br" => {
                        if run == 0 {
                            first = ElementRef::wrap(c).and_then(|ce| doc.index_of(ce));
                        }
                        run += 1;
                    }
                    Node::Comment(_) => {}
                    _ => flush(&mut run, &mut first, out),
                }
            }
            flush(&mut run, &mut first, out);
        }

        // Runs of two or more empty paragraphs.
        let mut seen_until = 0usize;
        for &p in doc.tagged("p") {
            if p < seen_until || !is_empty_para(doc, p) {
                continue;
            }
            let Some(parent) = doc.els[p].parent else {
                continue;
            };
            let sibs = &doc.els[parent].children;
            let pos = sibs.iter().position(|&s| s == p).unwrap_or(0);
            let run = sibs[pos..]
                .iter()
                .take_while(|&&s| doc.els[s].name == "p" && is_empty_para(doc, s))
                .count();
            if run >= 2 {
                out.at(
                    p,
                    &[
                        ("count", run.to_string()),
                        ("what", "empty paragraphs".into()),
                    ],
                );
            }
            seen_until = sibs[pos + run - 1] + 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::marker;

    #[test]
    fn markers() {
        assert_eq!(marker("• Apples").as_deref(), Some("•"));
        assert_eq!(marker("- Apples").as_deref(), Some("-"));
        assert_eq!(marker("1. Apples").as_deref(), Some("1."));
        assert_eq!(marker("12) Apples").as_deref(), Some("12)"));
        assert_eq!(marker("a) Apples").as_deref(), Some("a)"));
        assert_eq!(marker("-5 degrees"), None);
        assert_eq!(marker("2024. A year."), None);
        assert_eq!(marker("3.5 million"), None);
        assert_eq!(marker("Apples"), None);
    }
}
