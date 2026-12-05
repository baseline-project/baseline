//! Structured compare of two revisions (C12): per field and per section, with word-level
//! changes for text so a client can strike through removed words and underline added ones.

use super::html;
use super::schema::{FieldDef, FieldKind, SectionType};
use super::validate::Section;
use serde::Serialize;
use serde_json::{Map, Value};
use std::collections::HashMap;

#[derive(Debug, Serialize, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Equal,
    Insert,
    Delete,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Piece {
    pub op: Op,
    pub text: String,
}

#[derive(Debug, Serialize)]
pub struct FieldDiff {
    pub name: String,
    pub label: String,
    pub kind: &'static str,
    pub changed: bool,
    /// Separate runs of change ("Text · 2 changes").
    pub changes: usize,
    /// Word-level pieces for text and formatted text (formatted text compares visible text).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub words: Option<Vec<Piece>>,
    /// Old and new values for other kinds, when they differ.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after: Option<Value>,
}

#[derive(Debug, Serialize, PartialEq, Clone, Copy)]
#[serde(rename_all = "snake_case")]
pub enum SectionChange {
    None,
    Changed,
    Moved,
    Added,
    Removed,
}

#[derive(Debug, Serialize)]
pub struct SectionDiff {
    pub id: uuid::Uuid,
    #[serde(rename = "type")]
    pub section_type: String,
    pub label: String,
    pub change: SectionChange,
    pub from_index: Option<usize>,
    pub to_index: Option<usize>,
    pub changes: usize,
    pub fields: Vec<FieldDiff>,
}

#[derive(Debug, Serialize)]
pub struct RevisionDiff {
    pub fields: Vec<FieldDiff>,
    pub sections: Vec<SectionDiff>,
    pub fields_changed: usize,
    pub sections_changed: usize,
}

pub fn compare(
    fields: &[FieldDef],
    section_types: &HashMap<String, SectionType>,
    a_values: &Map<String, Value>,
    a_sections: &[Section],
    b_values: &Map<String, Value>,
    b_sections: &[Section],
) -> RevisionDiff {
    let fields_out = diff_values(fields, a_values, b_values);
    let mut sections = Vec::new();
    let a_pos: HashMap<_, _> = a_sections
        .iter()
        .enumerate()
        .map(|(i, s)| (s.id, i))
        .collect();
    let b_ids: std::collections::HashSet<_> = b_sections.iter().map(|s| s.id).collect();
    // Order: the new revision's order, with removed sections at their old place.
    let mut removed: Vec<(usize, &Section)> = a_sections
        .iter()
        .enumerate()
        .filter(|(_, s)| !b_ids.contains(&s.id))
        .collect();
    removed.reverse();
    let empty = Vec::new();
    let defs = |t: &str| section_types.get(t).map_or(&empty, |s| &s.fields);
    let label = |t: &str| {
        section_types
            .get(t)
            .map_or(t.to_string(), |s| s.label.clone())
    };
    let push_removed =
        |upto: usize, removed: &mut Vec<(usize, &Section)>, out: &mut Vec<SectionDiff>| {
            while removed.last().is_some_and(|(i, _)| *i <= upto) {
                let (i, s) = removed.pop().unwrap();
                let fields = diff_values(defs(&s.section_type), &s.values, &Map::new());
                out.push(SectionDiff {
                    id: s.id,
                    section_type: s.section_type.clone(),
                    label: label(&s.section_type),
                    change: SectionChange::Removed,
                    from_index: Some(i),
                    to_index: None,
                    changes: 1,
                    fields,
                });
            }
        };
    for (j, b) in b_sections.iter().enumerate() {
        match a_pos.get(&b.id) {
            Some(&i) => {
                push_removed(i, &mut removed, &mut sections);
                let fields = diff_values(defs(&b.section_type), &a_sections[i].values, &b.values);
                let changes: usize = fields.iter().map(|f| f.changes).sum();
                // "Moved" when its position among the sections both revisions share changed.
                let moved = relative_index(a_sections, &b_ids, i)
                    != relative_index(b_sections, &a_pos.keys().copied().collect(), j);
                let change = if changes > 0 {
                    SectionChange::Changed
                } else if moved {
                    SectionChange::Moved
                } else {
                    SectionChange::None
                };
                sections.push(SectionDiff {
                    id: b.id,
                    section_type: b.section_type.clone(),
                    label: label(&b.section_type),
                    change,
                    from_index: Some(i),
                    to_index: Some(j),
                    changes,
                    fields,
                });
            }
            None => {
                let fields = diff_values(defs(&b.section_type), &Map::new(), &b.values);
                sections.push(SectionDiff {
                    id: b.id,
                    section_type: b.section_type.clone(),
                    label: label(&b.section_type),
                    change: SectionChange::Added,
                    from_index: None,
                    to_index: Some(j),
                    changes: 1,
                    fields,
                });
            }
        }
    }
    push_removed(usize::MAX, &mut removed, &mut sections);
    RevisionDiff {
        fields_changed: fields_out.iter().filter(|f| f.changed).count(),
        sections_changed: sections
            .iter()
            .filter(|s| s.change != SectionChange::None)
            .count(),
        fields: fields_out,
        sections,
    }
}

fn relative_index(
    list: &[Section],
    shared: &std::collections::HashSet<uuid::Uuid>,
    upto: usize,
) -> usize {
    list[..upto]
        .iter()
        .filter(|s| shared.contains(&s.id))
        .count()
}

fn diff_values(
    defs: &[FieldDef],
    a: &Map<String, Value>,
    b: &Map<String, Value>,
) -> Vec<FieldDiff> {
    defs.iter()
        .map(|f| {
            let av = a.get(&f.name).cloned().unwrap_or(Value::Null);
            let bv = b.get(&f.name).cloned().unwrap_or(Value::Null);
            let changed = av != bv;
            let texty = matches!(
                f.kind,
                FieldKind::Text { .. } | FieldKind::FormattedText { .. }
            );
            if texty {
                let words = words(&as_text(&f.kind, &av), &as_text(&f.kind, &bv));
                let changes = count_runs(&words);
                FieldDiff {
                    name: f.name.clone(),
                    label: f.label.clone(),
                    kind: f.kind.name(),
                    changed,
                    changes: if changed { changes.max(1) } else { 0 },
                    words: Some(words),
                    before: None,
                    after: None,
                }
            } else {
                FieldDiff {
                    name: f.name.clone(),
                    label: f.label.clone(),
                    kind: f.kind.name(),
                    changed,
                    changes: usize::from(changed),
                    words: None,
                    before: changed.then_some(av),
                    after: changed.then_some(bv),
                }
            }
        })
        .collect()
}

/// Text for comparing: plain text as is, formatted text as visible text, lists one per line.
fn as_text(kind: &FieldKind, v: &Value) -> String {
    let one = |v: &Value| -> String {
        let s = v.as_str().unwrap_or_default();
        match kind {
            FieldKind::FormattedText { .. } => html::check(s)
                .map(|c| c.text.trim_end().to_string())
                .unwrap_or_else(|_| s.to_string()),
            _ => s.to_string(),
        }
    };
    match v {
        Value::Array(items) => items.iter().map(one).collect::<Vec<_>>().join("\n"),
        v => one(v),
    }
}

/// Splits into words and the whitespace between them.
fn tokens(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut start = 0;
    let mut in_space = None;
    for (i, c) in s.char_indices() {
        let sp = c.is_whitespace();
        if in_space.is_some_and(|w| w != sp) {
            out.push(&s[start..i]);
            start = i;
        }
        in_space = Some(sp);
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// Word-level diff (longest common subsequence). Very long texts fall back to replace-all.
pub fn words(a: &str, b: &str) -> Vec<Piece> {
    let (ta, tb) = (tokens(a), tokens(b));
    let (n, m) = (ta.len(), tb.len());
    let mut raw: Vec<(Op, &str)> = Vec::new();
    if n.saturating_mul(m) > 4_000_000 {
        raw.extend(ta.iter().map(|t| (Op::Delete, *t)));
        raw.extend(tb.iter().map(|t| (Op::Insert, *t)));
    } else {
        // lcs[i][j] = LCS length of ta[i..] and tb[j..]
        let mut lcs = vec![0u32; (n + 1) * (m + 1)];
        let w = m + 1;
        for i in (0..n).rev() {
            for j in (0..m).rev() {
                lcs[i * w + j] = if ta[i] == tb[j] {
                    lcs[(i + 1) * w + j + 1] + 1
                } else {
                    lcs[(i + 1) * w + j].max(lcs[i * w + j + 1])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < n || j < m {
            if i < n && j < m && ta[i] == tb[j] {
                raw.push((Op::Equal, ta[i]));
                i += 1;
                j += 1;
            } else if j < m && (i == n || lcs[i * w + j + 1] >= lcs[(i + 1) * w + j]) {
                raw.push((Op::Insert, tb[j]));
                j += 1;
            } else {
                raw.push((Op::Delete, ta[i]));
                i += 1;
            }
        }
    }
    let mut out: Vec<Piece> = Vec::new();
    for (op, t) in raw {
        match out.last_mut() {
            Some(p) if p.op == op => p.text.push_str(t),
            _ => out.push(Piece {
                op,
                text: t.to_string(),
            }),
        }
    }
    group(out)
}

/// An unchanged stretch that only glues two changes together: spaces, or one short word.
fn glue(p: &Piece, prev_change: bool, next_change: bool) -> bool {
    let t = p.text.trim();
    prev_change
        && next_change
        && (t.is_empty() || (t.chars().count() <= 3 && !t.contains(char::is_whitespace)))
}

/// Groups each run of changes into one struck block, then one added block (C12): word-by-word
/// alternation can't be read. Unchanged spaces or a short word between changes join the run.
fn group(pieces: Vec<Piece>) -> Vec<Piece> {
    let changed: Vec<bool> = pieces.iter().map(|p| p.op != Op::Equal).collect();
    let mut out: Vec<Piece> = Vec::new();
    let (mut del, mut ins) = (String::new(), String::new());
    let flush = |out: &mut Vec<Piece>, del: &mut String, ins: &mut String| {
        let (d, i) = (del.trim().to_string(), ins.trim().to_string());
        // Spaces at the run's edges stay outside the blocks.
        let lead: String = if d.is_empty() {
            ins.as_str()
        } else {
            del.as_str()
        }
        .chars()
        .take_while(|c| c.is_whitespace())
        .collect();
        let trail: String = if i.is_empty() {
            del.as_str()
        } else {
            ins.as_str()
        }
        .chars()
        .rev()
        .take_while(|c| c.is_whitespace())
        .collect();
        if !lead.is_empty() {
            push(out, Op::Equal, &lead);
        }
        if !d.is_empty() {
            push(out, Op::Delete, &d);
        }
        if !d.is_empty() && !i.is_empty() {
            push(out, Op::Equal, " ");
        }
        if !i.is_empty() {
            push(out, Op::Insert, &i);
        }
        if !trail.is_empty() {
            push(out, Op::Equal, &trail);
        }
        del.clear();
        ins.clear();
    };
    for (k, p) in pieces.iter().enumerate() {
        let in_run = !del.is_empty() || !ins.is_empty();
        match p.op {
            Op::Delete => del.push_str(&p.text),
            Op::Insert => ins.push_str(&p.text),
            Op::Equal
                if in_run
                    && glue(
                        p,
                        k > 0 && changed[k - 1],
                        changed.get(k + 1) == Some(&true),
                    ) =>
            {
                del.push_str(&p.text);
                ins.push_str(&p.text);
            }
            Op::Equal => {
                if in_run {
                    flush(&mut out, &mut del, &mut ins);
                }
                push(&mut out, Op::Equal, &p.text);
            }
        }
    }
    if !del.is_empty() || !ins.is_empty() {
        flush(&mut out, &mut del, &mut ins);
    }
    out
}

fn push(out: &mut Vec<Piece>, op: Op, text: &str) {
    match out.last_mut() {
        Some(p) if p.op == op => p.text.push_str(text),
        _ => out.push(Piece {
            op,
            text: text.to_string(),
        }),
    }
}

/// Runs of change, where a delete next to an insert is one change.
fn count_runs(pieces: &[Piece]) -> usize {
    let mut runs = 0;
    let mut in_run = false;
    for p in pieces {
        let change = p.op != Op::Equal;
        if change && !in_run {
            runs += 1;
        }
        in_run = change || (in_run && p.text.trim().is_empty());
    }
    runs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_diff() {
        let d = words(
            "Most permits are reviewed within 10 business days.",
            "Most permits are reviewed within 5 business days. Large projects can take longer.",
        );
        let ins: Vec<&str> = d
            .iter()
            .filter(|p| p.op == Op::Insert)
            .map(|p| p.text.as_str())
            .collect();
        let del: Vec<&str> = d
            .iter()
            .filter(|p| p.op == Op::Delete)
            .map(|p| p.text.as_str())
            .collect();
        assert_eq!(del, ["10"]);
        assert_eq!(ins, ["5", "Large projects can take longer."]);
        assert_eq!(count_runs(&d), 2);
        assert_eq!(words("same", "same").len(), 1);

        // Word-by-word changes come out as one struck block, then one added block.
        let d = words(
            "Fees are due on the day you apply for it.",
            "Payment is taken on the day we approve it.",
        );
        let ops: Vec<(&Op, &str)> = d.iter().map(|p| (&p.op, p.text.as_str())).collect();
        assert_eq!(
            ops,
            [
                (&Op::Delete, "Fees are due"),
                (&Op::Equal, " "),
                (&Op::Insert, "Payment is taken"),
                (&Op::Equal, " on the day "),
                (&Op::Delete, "you apply for"),
                (&Op::Equal, " "),
                (&Op::Insert, "we approve"),
                (&Op::Equal, " it."),
            ]
        );
    }
}
