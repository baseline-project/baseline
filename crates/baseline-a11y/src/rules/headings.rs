//! Headings: order, empty headings, one h1 per page.

use super::{Rule, Sink, has_role};
use crate::doc::Doc;
use crate::{Context, Detail};

/// Visible headings with their levels, in document order.
pub(crate) fn headings(doc: &Doc) -> Vec<(usize, u8)> {
    let mut v = Vec::new();
    for (i, e) in doc.els.iter().enumerate() {
        if e.hidden {
            continue;
        }
        let level = match e.name {
            "h1" => Some(1),
            "h2" => Some(2),
            "h3" => Some(3),
            "h4" => Some(4),
            "h5" => Some(5),
            "h6" => Some(6),
            _ => None,
        };
        let aria_level = e
            .attr("aria-level")
            .and_then(|l| l.trim().parse::<u8>().ok());
        if has_role(doc, i, &["heading"]) {
            v.push((i, aria_level.or(level).unwrap_or(2).clamp(1, 9)));
        } else if let Some(l) = level {
            if e.attr("role").is_some_and(|r| !r.trim().is_empty()) {
                // h2 role="presentation" etc.: not a heading any more.
                continue;
            }
            v.push((i, l));
        }
    }
    v
}

pub(crate) struct Order;
impl Rule for Order {
    fn id(&self) -> &'static str {
        "heading-order"
    }
    fn check(&self, doc: &Doc, ctx: &Context, out: &mut Sink) {
        let hs = headings(doc);
        out.examined(hs.len());
        let mut prev = if doc.is_document() {
            None
        } else {
            ctx.heading_base
        };
        for (i, level) in hs {
            if let Some(p) = prev
                && level > p + 1
            {
                out.push(
                    Some(i),
                    &[
                        ("from", p.to_string()),
                        ("to", level.to_string()),
                        ("expected", (p + 1).to_string()),
                    ],
                    Some(Detail::HeadingSkip { from: p, to: level }),
                );
            }
            prev = Some(level);
        }
    }
}

pub(crate) struct Empty;
impl Rule for Empty {
    fn id(&self) -> &'static str {
        "heading-empty"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        for (i, _) in headings(doc) {
            if doc.accessible_name(i).is_empty() {
                out.at(i, &[]);
            }
        }
    }
}

fn h1s(doc: &Doc) -> Vec<usize> {
    headings(doc)
        .into_iter()
        .filter(|&(_, l)| l == 1)
        .map(|(i, _)| i)
        .collect()
}

pub(crate) struct MultipleH1;
impl Rule for MultipleH1 {
    fn id(&self) -> &'static str {
        "heading-multiple-h1"
    }
    fn document_only(&self) -> bool {
        true
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        let h = h1s(doc);
        if h.len() > 1 {
            out.at(h[1], &[("count", h.len().to_string())]);
        }
    }
}

pub(crate) struct MissingH1;
impl Rule for MissingH1 {
    fn id(&self) -> &'static str {
        "heading-missing-h1"
    }
    fn document_only(&self) -> bool {
        true
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        if h1s(doc).is_empty() {
            let at = doc
                .tagged("main")
                .first()
                .or(doc.tagged("body").first())
                .copied();
            out.push(at, &[], None);
        }
    }
}
