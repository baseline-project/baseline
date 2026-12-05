//! Page: a document title.

use super::{Rule, Sink};
use crate::Context;
use crate::doc::Doc;

pub(crate) struct Title;
impl Rule for Title {
    fn id(&self) -> &'static str {
        "document-title"
    }
    fn document_only(&self) -> bool {
        true
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        out.examined(1);
        let titled = doc
            .tagged("title")
            .iter()
            .any(|&t| doc.has_ancestor(t, "head") && !doc.text(t).is_empty());
        if !titled {
            let at = doc
                .tagged("head")
                .first()
                .or(doc.tagged("html").first())
                .copied();
            out.push(at, &[], None);
        }
    }
}
