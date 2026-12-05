//! Forms: fields without names, placeholder-only labels, nameless buttons.

use super::{Rule, Sink};
use crate::Context;
use crate::doc::Doc;

/// Form fields that need a label, with a plain name for the kind of field.
fn fields(doc: &Doc) -> Vec<(usize, &'static str)> {
    let mut v = Vec::new();
    for i in doc.tagged_any(&["input", "select", "textarea"]) {
        let e = &doc.els[i];
        if e.hidden {
            continue;
        }
        let kind = match e.name {
            "select" => "drop-down list",
            "textarea" => "text box",
            _ => match e
                .attr("type")
                .unwrap_or("text")
                .trim()
                .to_ascii_lowercase()
                .as_str()
            {
                "hidden" | "submit" | "reset" | "button" | "image" => continue,
                "checkbox" => "checkbox",
                "radio" => "radio button",
                "file" => "file upload",
                "range" => "slider",
                "color" => "colour picker",
                "date" | "datetime-local" | "month" | "week" | "time" => "date field",
                _ => "text box",
            },
        };
        v.push((i, kind));
    }
    v
}

pub(crate) struct LabelMissing;
impl Rule for LabelMissing {
    fn id(&self) -> &'static str {
        "form-label-missing"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        let fs = fields(doc);
        out.examined(fs.len());
        for (i, kind) in fs {
            if doc.accessible_name(i).is_empty()
                && doc.els[i]
                    .attr("placeholder")
                    .is_none_or(|p| p.trim().is_empty())
            {
                out.at(i, &[("field", kind.to_string())]);
            }
        }
    }
}

pub(crate) struct PlaceholderOnly;
impl Rule for PlaceholderOnly {
    fn id(&self) -> &'static str {
        "form-placeholder-only"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        for (i, _) in fields(doc) {
            if let Some(p) = doc.els[i].attr("placeholder").map(str::trim)
                && !p.is_empty()
                && doc.accessible_name(i).is_empty()
            {
                out.at(i, &[("placeholder", p.to_string())]);
            }
        }
    }
}

pub(crate) struct ButtonName;
impl Rule for ButtonName {
    fn id(&self) -> &'static str {
        "button-name"
    }
    fn check(&self, doc: &Doc, _: &Context, out: &mut Sink) {
        let mut buttons: Vec<usize> = doc.tagged("button").to_vec();
        buttons.extend(doc.tagged("input").iter().copied().filter(|&i| {
            doc.els[i]
                .attr("type")
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("button"))
        }));
        buttons.extend(
            doc.with_role(&["button"])
                .into_iter()
                .filter(|&i| doc.els[i].name != "button"),
        );
        buttons.sort_unstable();
        buttons.dedup();
        for i in buttons {
            if !doc.els[i].hidden && doc.accessible_name(i).is_empty() {
                out.at(i, &[]);
            }
        }
    }
}
