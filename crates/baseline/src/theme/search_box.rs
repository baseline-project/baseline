//! The search box: a form that sends visitors to the site search (`/search?q=…`). It is a
//! section an editor adds to a page, a block of the page frame's header, and part of the
//! not-found page. The same form each time; the search page has its own (`search::terms`).
//!
//! It draws nothing while Search is turned off in Extend › Extensions, since there is no page
//! to send anyone to: whatever holds one records [`KEY`], so turning Search on or off draws
//! those pages again.

use super::words;
use crate::content::html::escape;
use crate::content::schema::FieldDef;
use std::collections::BTreeSet;

/// The section type's machine name.
pub const TYPE: &str = "search_box";
/// The dependency key of everything drawn with a search box, or that would have one if Search
/// were on.
pub const KEY: &str = "search_box";
/// The longest search the site search reads (the public edition refuses a longer one).
pub const MAX_QUERY: usize = 200;
/// The longest label and hint, for a section and a header block alike.
pub const LABEL_MAX: usize = 80;
pub const HINT_MAX: usize = 200;

/// Whether a section type is Baseline's own search box, and not one a site made with the name.
pub fn is_search_box(section_type: &str, fields: &[FieldDef]) -> bool {
    section_type == TYPE
        && ["label", "hint"]
            .iter()
            .all(|n| fields.iter().any(|f| f.name == *n))
}

/// The form. `id` is the input's, unique on the page. Without a `label` it is "Search this
/// site" in the page's language; `lang` is the language of the label and hint the site wrote,
/// when that is not the page's (empty otherwise). Nothing while Search is off.
pub fn html(id: &str, label: &str, hint: &str, lang: &str, deps: &mut BTreeSet<String>) -> String {
    form(id, label, hint, lang, false, deps)
}

/// The form in the page's header, where a stylesheet may put the label out of sight for want of
/// room: its words are in the box too, as a placeholder. The label stays, and is what names it.
pub fn in_header(
    id: &str,
    label: &str,
    hint: &str,
    lang: &str,
    deps: &mut BTreeSet<String>,
) -> String {
    form(id, label, hint, lang, true, deps)
}

fn form(
    id: &str,
    label: &str,
    hint: &str,
    lang: &str,
    placeholder: bool,
    deps: &mut BTreeSet<String>,
) -> String {
    deps.insert(KEY.to_owned());
    if !crate::extensions::builtin::on(crate::extensions::builtin::SEARCH) {
        return String::new();
    }
    let (w, page_lang) = words::current();
    let theirs = w.attr(&page_lang);
    let ours = if lang.is_empty() {
        String::new()
    } else {
        format!(" lang=\"{}\"", escape(lang))
    };
    let (label, label_lang) = match label.trim() {
        "" => (w.search_this_site, &theirs),
        l => (l, &ours),
    };
    let label = escape(label);
    let placeholder = if placeholder {
        format!(" placeholder=\"{label}\"")
    } else {
        String::new()
    };
    let (hint, described) = match hint.trim() {
        "" => (String::new(), String::new()),
        h => (
            format!(
                "<p class=\"hint\" id=\"{id}-hint\"{ours}>{}</p>\n",
                escape(h)
            ),
            format!(" aria-describedby=\"{id}-hint\""),
        ),
    };
    format!(
        "<form class=\"search-box\" role=\"search\" action=\"/search\" method=\"get\">\n\
         <label for=\"{id}\"{label_lang}>{label}</label>\n{hint}\
         <div class=\"search-row\"><input id=\"{id}\" name=\"q\" type=\"search\"{described} maxlength=\"{MAX_QUERY}\"{placeholder}>\
         <button type=\"submit\"{theirs}>{}</button></div>\n</form>\n",
        escape(w.search),
    )
}
