//! Language: the page's lang, and lang on passages.

use super::{Rule, Sink};
use crate::Context;
use crate::doc::Doc;
use crate::lang::{is_valid, primary};

fn html_el(doc: &Doc) -> Option<usize> {
    doc.tagged("html").first().copied()
}

fn page_lang<'a>(doc: &Doc<'a>) -> Option<&'a str> {
    let h = html_el(doc)?;
    let e = &doc.els[h];
    e.attr("lang")
        .or(e.attr("xml:lang"))
        .map(str::trim)
        .filter(|l| !l.is_empty())
}

pub(crate) struct Missing;
impl Rule for Missing {
    fn id(&self) -> &'static str {
        "lang-missing"
    }
    fn document_only(&self) -> bool {
        true
    }
    fn check(&self, doc: &Doc, ctx: &Context, out: &mut Sink) {
        out.examined(1);
        if page_lang(doc).is_none() {
            let suggested = ctx
                .language
                .clone()
                .filter(|l| is_valid(l))
                .unwrap_or_else(|| "en".to_string());
            out.push(html_el(doc), &[("suggested", suggested)], None);
        }
    }
}

pub(crate) struct Invalid;
impl Rule for Invalid {
    fn id(&self) -> &'static str {
        "lang-invalid"
    }
    fn document_only(&self) -> bool {
        true
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        if let Some(l) = page_lang(doc)
            && !is_valid(l)
        {
            out.push(html_el(doc), &[("lang", l.to_string())], None);
        }
    }
}

pub(crate) struct PartInvalid;
impl Rule for PartInvalid {
    fn id(&self) -> &'static str {
        "lang-part-invalid"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        for (i, e) in doc.els.iter().enumerate() {
            if e.name == "html" {
                continue;
            }
            // lang="" means "unknown", which is allowed.
            if let Some(l) = e.attr("lang").map(str::trim)
                && !l.is_empty()
                && !is_valid(l)
            {
                out.at(i, &[("lang", l.to_string())]);
            }
        }
    }
}

pub(crate) struct Mismatch;
impl Rule for Mismatch {
    fn id(&self) -> &'static str {
        "lang-mismatch"
    }
    fn document_only(&self) -> bool {
        true
    }
    fn check(&self, doc: &Doc, ctx: &Context, out: &mut Sink) {
        let (Some(l), Some(expected)) = (page_lang(doc), ctx.language.as_deref()) else {
            return;
        };
        if is_valid(l) && is_valid(expected) && primary(l) != primary(expected) {
            out.push(
                html_el(doc),
                &[("lang", l.to_string()), ("expected", expected.to_string())],
                None,
            );
        }
    }
}
