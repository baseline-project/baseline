//! Byte ranges for elements.
//!
//! html5ever does not report source positions, so we scan the input once with
//! a small tag scanner, recording every start tag in source order and where
//! its element ends. `Doc` then pairs each parsed element with the next
//! source tag of the same name. Elements the parser invented (an implied
//! `<tbody>` or `<body>`) get no range of their own.

/// A start tag in the source.
#[derive(Debug, Clone)]
pub(crate) struct SourceTag {
    /// Lower-case tag name.
    pub name: String,
    /// Offset of `<`.
    pub start: usize,
    /// Offset just past the element's end tag, or past the start tag's `>`
    /// for void and self-closing elements.
    pub end: usize,
}

const VOID: &[&str] = &[
    "area", "base", "br", "col", "embed", "hr", "img", "input", "link", "meta", "source", "track",
    "wbr",
];

const RAW_TEXT: &[&str] = &[
    "script",
    "style",
    "textarea",
    "title",
    "xmp",
    "iframe",
    "noembed",
    "noframes",
    "plaintext",
];

/// Elements whose start closes an open `<p>`.
const CLOSES_P: &[&str] = &[
    "address",
    "article",
    "aside",
    "blockquote",
    "details",
    "div",
    "dl",
    "fieldset",
    "figcaption",
    "figure",
    "footer",
    "form",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "header",
    "hr",
    "main",
    "nav",
    "ol",
    "p",
    "pre",
    "section",
    "table",
    "ul",
];

pub(crate) fn scan(src: &str) -> Vec<SourceTag> {
    let b = src.as_bytes();
    let n = b.len();
    let mut tags: Vec<SourceTag> = Vec::with_capacity(n / 40);
    // Open elements: index into `tags`.
    let mut stack: Vec<usize> = Vec::with_capacity(64);
    let mut i = 0;

    while i < n {
        let Some(off) = memchr(b'<', &b[i..]) else {
            break;
        };
        i += off;
        let lt = i;
        let next = b.get(i + 1).copied().unwrap_or(0);
        if next == b'!' {
            if b[i..].starts_with(b"<!--") {
                i = find(b, i + 4, b"-->").map_or(n, |p| p + 3);
            } else {
                i = memchr(b'>', &b[i..]).map_or(n, |p| i + p + 1);
            }
            continue;
        }
        if next == b'?' {
            i = memchr(b'>', &b[i..]).map_or(n, |p| i + p + 1);
            continue;
        }
        if next == b'/' {
            let name_start = i + 2;
            let mut j = name_start;
            while j < n && b[j].is_ascii_alphanumeric() {
                j += 1;
            }
            let gt = memchr(b'>', &b[j..]).map_or(n, |p| j + p + 1);
            if j > name_start {
                let name = src[name_start..j].to_ascii_lowercase();
                if let Some(pos) = stack.iter().rposition(|&t| tags[t].name == name) {
                    for &t in &stack[pos + 1..] {
                        tags[t].end = lt;
                    }
                    tags[stack[pos]].end = gt;
                    stack.truncate(pos);
                }
            }
            i = gt;
            continue;
        }
        if !next.is_ascii_alphabetic() {
            i += 1;
            continue;
        }
        // Start tag.
        let name_start = i + 1;
        let mut j = name_start;
        while j < n && !matches!(b[j], b' ' | b'\t' | b'\n' | b'\r' | b'\x0c' | b'/' | b'>') {
            j += 1;
        }
        let name = src[name_start..j].to_ascii_lowercase();
        // Find the closing '>' outside quotes.
        let mut quote = 0u8;
        let mut self_closing = false;
        while j < n {
            let c = b[j];
            if quote != 0 {
                if c == quote {
                    quote = 0;
                }
            } else if c == b'"' || c == b'\'' {
                quote = c;
            } else if c == b'>' {
                self_closing = j > 0 && b[j - 1] == b'/';
                break;
            }
            j += 1;
        }
        let gt = (j + 1).min(n);

        implicit_close(&name, &mut stack, &mut tags, lt);

        let idx = tags.len();
        tags.push(SourceTag {
            name,
            start: lt,
            end: gt,
        });
        let name = tags[idx].name.as_str();
        if VOID.contains(&name) || (self_closing && is_foreign_or_void(name)) {
            i = gt;
            continue;
        }
        if RAW_TEXT.contains(&name) {
            // Skip to the matching end tag.
            match find_ci_end_tag(b, gt, name.as_bytes()) {
                Some((_, cend)) => {
                    tags[idx].end = cend;
                    i = cend;
                }
                None => {
                    tags[idx].end = n;
                    i = n;
                }
            }
            continue;
        }
        stack.push(idx);
        i = gt;
    }
    for &t in &stack {
        tags[t].end = n;
    }
    tags
}

fn is_foreign_or_void(name: &str) -> bool {
    // A self-closing tag only closes itself in SVG/MathML; in HTML we treat
    // the common foreign elements that way and leave others open.
    matches!(
        name,
        "path"
            | "circle"
            | "rect"
            | "line"
            | "polyline"
            | "polygon"
            | "ellipse"
            | "use"
            | "stop"
            | "image"
            | "svg"
            | "g"
            | "mi"
            | "mo"
            | "mn"
    ) || VOID.contains(&name)
}

/// Mirror the parser's most common implied end tags so ranges stay tight.
fn implicit_close(name: &str, stack: &mut Vec<usize>, tags: &mut [SourceTag], at: usize) {
    let close_while =
        |stack: &mut Vec<usize>, tags: &mut [SourceTag], what: &[&str], stop: &[&str]| {
            if let Some(pos) = stack.iter().rposition(|&t| {
                let n = tags[t].name.as_str();
                what.contains(&n) || stop.contains(&n)
            }) && what.contains(&tags[stack[pos]].name.as_str())
            {
                for &t in &stack[pos..] {
                    tags[t].end = at;
                }
                stack.truncate(pos);
            }
        };
    match name {
        "li" => close_while(stack, tags, &["li"], &["ul", "ol", "menu"]),
        "dt" | "dd" => close_while(stack, tags, &["dt", "dd"], &["dl"]),
        "tr" => close_while(stack, tags, &["tr"], &["table", "thead", "tbody", "tfoot"]),
        "td" | "th" => close_while(stack, tags, &["td", "th"], &["tr", "table"]),
        "thead" | "tbody" | "tfoot" => {
            close_while(stack, tags, &["thead", "tbody", "tfoot"], &["table"])
        }
        "option" => close_while(stack, tags, &["option"], &["select", "datalist"]),
        _ => {}
    }
    if CLOSES_P.contains(&name) {
        // Only the innermost open p, and only if no block container sits between.
        if let Some(&top) = stack.last()
            && tags[top].name == "p"
        {
            tags[top].end = at;
            stack.pop();
        }
    }
}

fn memchr(needle: u8, hay: &[u8]) -> Option<usize> {
    hay.iter().position(|&c| c == needle)
}

fn find(b: &[u8], from: usize, pat: &[u8]) -> Option<usize> {
    if from >= b.len() {
        return None;
    }
    b[from..]
        .windows(pat.len())
        .position(|w| w == pat)
        .map(|p| from + p)
}

/// Find `</name` (case-insensitive) from `from`; return (start, end past `>`).
fn find_ci_end_tag(b: &[u8], from: usize, name: &[u8]) -> Option<(usize, usize)> {
    let mut i = from;
    while i < b.len() {
        let p = memchr(b'<', &b[i..])? + i;
        if b.get(p + 1) == Some(&b'/')
            && b.len() >= p + 2 + name.len()
            && b[p + 2..p + 2 + name.len()].eq_ignore_ascii_case(name)
        {
            let after = p + 2 + name.len();
            let end = memchr(b'>', &b[after..]).map_or(b.len(), |q| after + q + 1);
            return Some((p, end));
        }
        i = p + 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges() {
        let s = r#"<div a="x>y"><p>one<p>two</div><img src=a><ul><li>a<li>b</ul>"#;
        let t = scan(s);
        let names: Vec<_> = t.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["div", "p", "p", "img", "ul", "li", "li"]);
        assert_eq!(
            &s[t[0].start..t[0].end],
            r#"<div a="x>y"><p>one<p>two</div>"#
        );
        assert_eq!(&s[t[1].start..t[1].end], "<p>one");
        assert_eq!(&s[t[3].start..t[3].end], "<img src=a>");
        assert_eq!(&s[t[5].start..t[5].end], "<li>a");
        assert_eq!(&s[t[6].start..t[6].end], "<li>b");
    }

    #[test]
    fn raw_text_and_comments() {
        let s = "<script>if (a<b) {}</script><!-- <p> --><p>x</p>";
        let t = scan(s);
        let names: Vec<_> = t.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["script", "p"]);
        assert_eq!(&s[t[1].start..t[1].end], "<p>x</p>");
    }
}
