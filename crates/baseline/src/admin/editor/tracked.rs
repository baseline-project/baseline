//! A suggestion drawn as a tracked change in the text (C08, rule 9): removed words struck
//! through, added words in bold underline, inside the page's own markup.
//!
//! Both versions are tokenised into tags and words, diffed word by word, and each run of
//! changes is written as one struck block followed by one added block (the design check asked
//! for grouped runs, not alternating words). The marks carry `data-bl-track` so the editor and
//! the sanitiser know they are not content.

use crate::content::html::escape;

#[derive(Clone, Debug)]
enum Tok<'a> {
    Tag(&'a str),
    Text(&'a str),
}

impl PartialEq for Tok<'_> {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Tok::Tag(a), Tok::Tag(b)) => a == b,
            (Tok::Text(a), Tok::Text(b)) => a.trim_end() == b.trim_end(),
            _ => false,
        }
    }
}

impl Tok<'_> {
    fn as_str(&self) -> &str {
        match self {
            Tok::Tag(s) | Tok::Text(s) => s,
        }
    }
}

fn tokens(html: &str) -> Vec<Tok<'_>> {
    let mut out = Vec::new();
    let mut rest = html;
    while !rest.is_empty() {
        if rest.starts_with('<') {
            let end = rest.find('>').map_or(rest.len(), |i| i + 1);
            out.push(Tok::Tag(&rest[..end]));
            rest = &rest[end..];
            continue;
        }
        let end = rest.find('<').unwrap_or(rest.len());
        let text = &rest[..end];
        rest = &rest[end..];
        // A word with the spaces after it: spaces alone would match everywhere and scatter
        // the diff.
        let mut start = 0;
        let mut in_space = false;
        for (i, c) in text.char_indices() {
            let sp = c.is_whitespace();
            if !sp && in_space {
                out.push(Tok::Text(&text[start..i]));
                start = i;
            }
            in_space = sp;
        }
        if start < text.len() {
            out.push(Tok::Text(&text[start..]));
        }
    }
    out
}

#[derive(Clone, Copy, PartialEq)]
enum Op {
    Eq,
    Del,
    Ins,
}

/// `before` and `after` are formatted text (or escaped plain text). Returns `after`'s markup
/// with `before`'s removed words put back as `<del>` and the new ones wrapped in `<ins>`.
pub fn html(before: &str, after: &str) -> String {
    let (a, b) = (tokens(before), tokens(after));
    let (n, m) = (a.len(), b.len());
    let mut ops: Vec<(Op, &Tok)> = Vec::with_capacity(n + m);
    if n.saturating_mul(m) > 2_000_000 {
        ops.extend(a.iter().map(|t| (Op::Del, t)));
        ops.extend(b.iter().map(|t| (Op::Ins, t)));
    } else {
        let w = m + 1;
        let mut lcs = vec![0u32; (n + 1) * w];
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                lcs[i * w + j] = if a[i] == b[j] {
                    lcs[(i + 1) * w + j + 1] + 1
                } else {
                    lcs[(i + 1) * w + j].max(lcs[i * w + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n || j < m {
            if i < n && j < m && a[i] == b[j] {
                ops.push((Op::Eq, &a[i]));
                i += 1;
                j += 1;
            } else if j < m && (i == n || lcs[i * w + j + 1] >= lcs[(i + 1) * w + j]) {
                ops.push((Op::Ins, &b[j]));
                j += 1;
            } else {
                ops.push((Op::Del, &a[i]));
                i += 1;
            }
        }
    }
    // A space that sits between two changes belongs to both sides of the change, so a run is
    // one struck block and one added block.
    let mut grouped: Vec<(Op, &Tok)> = Vec::with_capacity(ops.len());
    for k in 0..ops.len() {
        let (op, t) = ops[k];
        let between = op == Op::Eq
            && matches!(t, Tok::Text(x) if x.trim().is_empty())
            && k > 0
            && k + 1 < ops.len()
            && ops[k - 1].0 != Op::Eq
            && ops[k + 1].0 != Op::Eq;
        if between {
            grouped.push((Op::Del, t));
            grouped.push((Op::Ins, t));
        } else {
            grouped.push((op, t));
        }
    }
    let ops = grouped;
    let len = ops.len();
    let mut out = String::with_capacity(after.len() + 64);
    let mut k = 0;
    while k < len {
        if ops[k].0 == Op::Eq {
            out.push_str(ops[k].1.as_str());
            k += 1;
            continue;
        }
        let start = k;
        while k < len && ops[k].0 != Op::Eq {
            k += 1;
        }
        let run = &ops[start..k];
        let removed: String = run
            .iter()
            .filter(|(op, t)| *op == Op::Del && matches!(t, Tok::Text(_)))
            .map(|(_, t)| t.as_str())
            .collect();
        if !removed.trim().is_empty() {
            out.push_str("<del data-bl-track=\"\">");
            out.push_str(removed.trim());
            out.push_str("</del> ");
        }
        // Added words in one <ins>, split only where markup is added too; trailing spaces
        // stay outside the underline.
        let mut words = String::new();
        let flush = |words: &mut String, out: &mut String| {
            let t = words.trim_end();
            if !t.trim().is_empty() {
                out.push_str("<ins data-bl-track=\"\">");
                out.push_str(t);
                out.push_str("</ins>");
                out.push_str(&words[t.len()..]);
            } else {
                out.push_str(words);
            }
            words.clear();
        };
        for (_, t) in run.iter().filter(|(op, _)| *op == Op::Ins) {
            match t {
                Tok::Tag(tag) => {
                    flush(&mut words, &mut out);
                    out.push_str(tag);
                }
                Tok::Text(s) => words.push_str(s),
            }
        }
        flush(&mut words, &mut out);
    }
    out
}

/// A tracked change between two plain strings.
pub fn text(before: &str, after: &str) -> String {
    html(&escape(before), &escape(after))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn marks_the_change() {
        assert_eq!(
            html(
                "<p>Reviewed within 30 days.</p>",
                "<p>Reviewed within 21 days.</p>"
            ),
            "<p>Reviewed within <del data-bl-track=\"\">30</del> <ins data-bl-track=\"\">21</ins> days.</p>"
        );
        assert_eq!(html("<p>same</p>", "<p>same</p>"), "<p>same</p>");
    }

    #[test]
    fn groups_runs() {
        let t = text("one two three four", "one five six four");
        assert_eq!(
            t,
            "one <del data-bl-track=\"\">two three</del> <ins data-bl-track=\"\">five six</ins> four"
        );
    }

    #[test]
    fn keeps_new_markup() {
        let t = html("<p>a</p>", "<p>a</p><p>b</p>");
        assert!(t.contains("<p><ins data-bl-track=\"\">b</ins></p>"), "{t}");
    }
}
