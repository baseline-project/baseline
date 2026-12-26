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

/// Whether the element is in the list Baseline draws beside a calendar's grid, `ol.cal-list` in
/// `section.listing-calendar`: days, times, names and places, each item with no full stop. It
/// is the grid's table in another shape, not sentences anybody wrote. No other list is left
/// out, whatever is in it.
fn in_calendar(doc: &Doc, i: usize) -> bool {
    let is = |e: usize, name: &str, class: &str| {
        doc.els[e].name == name
            && doc.els[e]
                .attr("class")
                .is_some_and(|c| c.split_ascii_whitespace().any(|c| c == class))
    };
    let mut up = doc.ancestors(i);
    up.by_ref().any(|e| is(e, "ol", "cal-list")) && up.any(|e| is(e, "section", "listing-calendar"))
}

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
            if e.hidden
                || doc.closest(i, BLOCKS).is_some()
                || doc.closest(i, SKIP_IN).is_some()
                || in_calendar(doc, i)
            {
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

#[cfg(test)]
mod tests {
    use crate::{Context, check};

    /// How many problems of reading level, and how many words were read.
    fn graded(html: &str) -> (usize, usize) {
        let r = check(html, &Context::default());
        let n = r.issues.iter().filter(|i| i.rule == "reading-level");
        (n.count(), r.stats.words)
    }

    #[test]
    fn a_calendars_list_is_not_prose_and_any_other_list_is() {
        let meetings: String = [
            ("Monday, January 11", "Zoning Board of Appeals", "Municipal Administration Building, conference room 2"),
            ("Wednesday, January 13", "Conservation Commission", "Community Recreation Center, multipurpose auditorium"),
            ("Thursday, January 14", "Planning and Development Committee", "Municipal Administration Building, second floor"),
            ("Tuesday, January 19", "Historical Preservation Commission", "Memorial Library, genealogy reading room"),
        ]
        .iter()
        .map(|(day, board, place)| {
            format!("<li><div class=\"cal-when\"><time>{day}</time> <span class=\"cal-time\">6:30 p.m.</span></div><div class=\"cal-what\"><a href=\"/m\">{board}</a><p class=\"cal-where\">{place}</p></div></li>")
        })
        .collect();
        let calendar = format!(
            "<section class=\"listing listing-meeting listing-calendar\"><h2>January 2027</h2><ol class=\"cal-list\">{meetings}</ol></section>"
        );
        assert_eq!(graded(&calendar), (0, 0));

        // The same words in a list somebody wrote, and in one that has only half of the names.
        let (problems, words) = graded(&format!("<h2>January 2027</h2><ol>{meetings}</ol>"));
        assert_eq!(problems, 1);
        assert!(words > 40, "{words}");
        for other in [
            format!("<ol class=\"cal-list\">{meetings}</ol>"),
            format!(
                "<section class=\"listing-calendar\"><ul class=\"cal-list\">{meetings}</ul></section>"
            ),
            format!("<section class=\"listing-calendar\"><ol>{meetings}</ol></section>"),
            format!("<div class=\"listing-calendar\"><ol class=\"cal-list\">{meetings}</ol></div>"),
        ] {
            assert_eq!(graded(&other), (1, words), "{other}");
        }
        // Text beside a calendar is judged as it would be without one.
        let text = format!("<ol>{meetings}</ol>");
        assert_eq!(graded(&format!("{text}{calendar}")), graded(&text));
    }

    #[test]
    fn a_directorys_email_addresses_are_not_read_as_words() {
        let list = |address: &dyn Fn(&str) -> String| -> String {
            [
                (
                    "Town clerk",
                    "Come here for a dog tag or to vote.",
                    "administration",
                ),
                (
                    "Harbor",
                    "We look after the docks and the boats.",
                    "harbormaster",
                ),
                (
                    "Parks",
                    "We care for the fields and the trails.",
                    "recreation",
                ),
                ("Roads", "Tell us about a hole in the road.", "publicworks"),
                (
                    "Library",
                    "Read, meet and get help with a form.",
                    "informationdesk",
                ),
            ]
            .iter()
            .map(|(name, what, mail)| {
                format!(
                    "<li><p>{name}</p><p>{what}</p><dl><dt>Email</dt><dd>{}</dd></dl></li>",
                    address(mail)
                )
            })
            .collect()
        };
        let page = |items: String| format!("<main><h1>Town offices</h1><ul>{items}</ul></main>");
        let plain = page(list(&|_| String::new()));
        // As a link that may break before the @, and as an address nobody drew.
        let linked = page(list(&|m| {
            format!("<a href=\"mailto:{m}@cabotcove.example\">{m}<wbr>@cabotcove.example</a>")
        }));
        let web = page(list(&|m| {
            format!("www.cabotcove.example/{m} https://{m}.example")
        }));
        let of = |html: &str| check(html, &Context::default()).stats;
        let (want, words) = (of(&plain).reading_grade, of(&plain).words);
        assert!(
            want.is_some_and(|g| g < 8.0) && words >= 40,
            "{want:?} {words}"
        );
        for html in [&linked, &web] {
            assert_eq!(graded(html), (0, words));
            assert_eq!(of(html).reading_grade, want);
        }
        // Hard words are as hard with an address beside them.
        let hard = "<p>Notwithstanding the aforementioned considerations, applicants must \
                    demonstrate comprehensive documentation substantiating compliance with \
                    applicable municipal regulations. Environmental requirements necessitate \
                    supplementary engineering specifications. Administrative authorization \
                    determinations follow independent professional evaluation of accompanying \
                    documentation, correspondence and certifications submitted before the published application deadline.</p>";
        assert_eq!(graded(hard).0, 1);
        assert_eq!(
            graded(&hard.replace("</p>", " clerk@cabotcove.example</p>")),
            graded(hard)
        );
    }
}
