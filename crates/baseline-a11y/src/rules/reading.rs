//! Reading level: Flesch-Kincaid grade per section (or per page).

use super::{Rule, Sink};
use crate::doc::Doc;
use crate::readability::TextStats;
use crate::{Context, Detail};

const BLOCKS: &[&str] = &["p", "li", "dd", "blockquote", "figcaption"];
/// Text in these is navigation or chrome, not prose.
const SKIP_IN: &[&str] = &[
    "nav", "footer", "form", "table", "button", "select", "pre", "code",
];

/// Below this, a grade is too noisy to act on.
const MIN_WORDS: usize = 40;
const MIN_SENTENCES: usize = 3;

pub(crate) struct Level;
impl Rule for Level {
    fn id(&self) -> &'static str {
        "reading-level"
    }
    fn check(&self, doc: &Doc, ctx: &Context, out: &mut Sink) {
        // Group text blocks by section (None = outside any section).
        let mut groups: Vec<(Option<usize>, TextStats, usize)> = Vec::new();
        let mut page = TextStats::default();
        for i in doc.tagged_any(BLOCKS) {
            let e = &doc.els[i];
            if e.hidden || doc.closest(i, BLOCKS).is_some() || doc.closest(i, SKIP_IN).is_some() {
                continue;
            }
            let text = doc.visible_text(i);
            if text.is_empty() {
                continue;
            }
            page.add_block(&text);
            let key = e.section;
            let g = match groups.iter_mut().find(|(k, _, _)| *k == key) {
                Some(g) => g,
                None => {
                    groups.push((key, TextStats::default(), i));
                    groups.last_mut().unwrap()
                }
            };
            g.1.add_block(&text);
        }

        out.stats.words = page.words;
        out.stats.sentences = page.sentences.len();
        out.stats.reading_grade = (page.words >= MIN_WORDS).then(|| page.grade()).flatten();

        let Some(target) = ctx.reading_level else {
            return;
        };
        out.examined(groups.len());
        for (section, stats, first) in groups {
            if stats.words < MIN_WORDS || stats.sentences.len() < MIN_SENTENCES {
                continue;
            }
            let Some(grade) = stats.grade() else { continue };
            if grade.round() <= target.round() {
                continue;
            }
            let longest = stats.longest(3);
            let at = section.unwrap_or_else(|| {
                doc.tagged("main")
                    .first()
                    .copied()
                    .unwrap_or_else(|| match doc.els[first].parent {
                        Some(p) if !matches!(doc.els[p].name, "html" | "body") => p,
                        _ => first,
                    })
            });
            out.push(
                Some(at),
                &[
                    ("grade", format!("{:.0}", grade)),
                    ("target", format!("{:.0}", target)),
                    ("sentences", stats.sentences.len().to_string()),
                    ("longest", longest.first().map_or(0, |s| s.1).to_string()),
                ],
                Some(Detail::ReadingLevel {
                    grade: (grade * 10.0).round() / 10.0,
                    target,
                    sentences: stats.sentences.len(),
                    words: stats.words,
                    longest: longest.into_iter().map(|s| s.0.clone()).collect(),
                }),
            );
        }
    }
}
