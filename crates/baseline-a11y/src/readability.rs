//! Flesch-Kincaid grade level.
//!
//! English-only heuristics: syllables are counted from vowel groups, and
//! sentences end at `.`, `!` or `?` (not after common abbreviations or inside
//! numbers) or at the end of a text block. Email and web addresses are not
//! counted: nobody reads them as words.

/// Counts for a body of text.
#[derive(Debug, Clone, Default)]
pub(crate) struct TextStats {
    pub words: usize,
    pub syllables: usize,
    /// (sentence text, word count)
    pub sentences: Vec<(String, usize)>,
}

impl TextStats {
    /// Add one text block (a paragraph, a list item). Its end is a sentence end.
    pub fn add_block(&mut self, text: &str) {
        let mut buf = String::with_capacity(32);
        for s in split_sentences(text) {
            let mut w = 0;
            for word in s.split_whitespace() {
                if !word.chars().any(char::is_alphanumeric) || is_address(word) {
                    continue;
                }
                w += 1;
                buf.clear();
                for c in word.chars().filter(|c| c.is_alphabetic()) {
                    buf.extend(c.to_lowercase());
                }
                self.syllables += syllables_lower(&buf);
            }
            if w > 0 {
                self.words += w;
                self.sentences.push((s.to_string(), w));
            }
        }
    }

    pub fn grade(&self) -> Option<f32> {
        if self.words == 0 || self.sentences.is_empty() {
            return None;
        }
        Some(fk(self.words, self.sentences.len(), self.syllables))
    }

    /// The `n` longest sentences, longest first.
    pub fn longest(&self, n: usize) -> Vec<&(String, usize)> {
        let mut v: Vec<&(String, usize)> = self.sentences.iter().collect();
        v.sort_by_key(|a| std::cmp::Reverse(a.1));
        v.truncate(n);
        v
    }
}

/// Whether a word is an email or web address, as it stands in a text: `(clerk@town.example),`,
/// `https://town.example/permits`, `www.town.example`.
fn is_address(word: &str) -> bool {
    let bare = word.trim_start_matches(|c: char| !c.is_alphanumeric());
    word.contains('@')
        || word.contains("://")
        || bare
            .get(..4)
            .is_some_and(|w| w.eq_ignore_ascii_case("www."))
}

fn fk(words: usize, sentences: usize, syllables: usize) -> f32 {
    let w = words as f32;
    0.39 * (w / sentences as f32) + 11.8 * (syllables as f32 / w) - 15.59
}

/// Flesch-Kincaid grade of `text`, treated as one block. `None` if it has no words.
pub fn flesch_kincaid_grade(text: &str) -> Option<f32> {
    let mut s = TextStats::default();
    s.add_block(text);
    s.grade()
}

const ABBREVIATIONS: &[&str] = &[
    "mr", "mrs", "ms", "dr", "st", "no", "vs", "etc", "e.g", "i.e", "jr", "sr", "inc", "ltd", "co",
    "ave", "rd", "blvd", "dept", "approx", "fig", "jan", "feb", "mar", "apr", "jun", "jul", "aug",
    "sep", "sept", "oct", "nov", "dec", "a.m", "p.m", "u.s", "mt", "ft",
];

fn split_sentences(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let b = text.as_bytes();
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if matches!(c, b'.' | b'!' | b'?') {
            // Swallow runs like "?!" or "..." and closing quotes/brackets.
            let mut j = i + 1;
            while j < b.len() && matches!(b[j], b'.' | b'!' | b'?' | b'"' | b'\'' | b')' | b']') {
                j += 1;
            }
            // Must be followed by whitespace (or end) to end a sentence.
            let at_end = j >= b.len();
            let followed_by_space = !at_end && b[j].is_ascii_whitespace();
            if (at_end || followed_by_space) && !(c == b'.' && is_abbreviation(&text[start..i])) {
                let s = text[start..j].trim();
                if !s.is_empty() {
                    out.push(s);
                }
                start = j;
            }
            i = j;
            continue;
        }
        // Advance by one UTF-8 char.
        i += utf8_len(c);
    }
    let tail = text[start..].trim();
    if !tail.is_empty() {
        out.push(tail);
    }
    out
}

fn utf8_len(first: u8) -> usize {
    match first {
        0x00..=0x7f => 1,
        0xc0..=0xdf => 2,
        0xe0..=0xef => 3,
        _ => 4,
    }
}

fn is_abbreviation(before: &str) -> bool {
    let word = before
        .rsplit(|c: char| c.is_whitespace() || c == '(')
        .next()
        .unwrap_or("");
    let w = word.to_ascii_lowercase();
    // Single initials ("J. Smith") and listed abbreviations.
    (w.len() == 1 && w.chars().all(|c| c.is_ascii_alphabetic()))
        || ABBREVIATIONS.contains(&w.as_str())
}

/// Heuristic English syllable count.
#[cfg(test)]
pub(crate) fn syllables(word: &str) -> usize {
    let w: String = word
        .chars()
        .filter(|c| c.is_alphabetic())
        .flat_map(char::to_lowercase)
        .collect();
    syllables_lower(&w)
}

/// Syllables in a word already reduced to lower-case letters.
fn syllables_lower(w: &str) -> usize {
    if w.is_empty() {
        // Numbers and symbols: count as one.
        return 1;
    }
    if w.len() <= 3 || w.chars().nth(3).is_none() {
        return 1;
    }
    let mut s = w;
    // Silent endings.
    if s.ends_with("es") || s.ends_with("ed") {
        let stem = &s[..s.len() - 2];
        let keeps = ["t", "d", "ss", "c", "g", "s", "x", "z", "ch", "sh"]
            .iter()
            .any(|e| stem.ends_with(e));
        if !keeps {
            s = stem;
        }
    } else if s.ends_with('e') && !s.ends_with("le") && !s.ends_with("ee") {
        s = &s[..s.len() - 1];
    }
    let mut count = 0;
    let mut prev_vowel = false;
    for c in s.chars() {
        let v = matches!(
            c,
            'a' | 'e' | 'i' | 'o' | 'u' | 'y' | 'é' | 'à' | 'è' | 'ü' | 'ö' | 'ä'
        );
        if v && !prev_vowel {
            count += 1;
        }
        prev_vowel = v;
    }
    count.max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn syllable_counts() {
        for (w, n) in [
            ("cat", 1),
            ("table", 2),
            ("permit", 2),
            ("application", 4),
            ("inspections", 3),
            ("make", 1),
            ("wanted", 2),
            ("jumped", 1),
            ("boxes", 2),
            ("documentation", 5),
        ] {
            assert_eq!(syllables(w), n, "{w}");
        }
    }

    #[test]
    fn sentences() {
        let s =
            split_sentences("Dr. Smith lives on Main St. in town. It costs $3.50! Really? Yes.");
        assert_eq!(
            s,
            [
                "Dr. Smith lives on Main St. in town.",
                "It costs $3.50!",
                "Really?",
                "Yes."
            ]
        );
    }

    #[test]
    fn addresses_are_not_words() {
        let with = "Write to the clerk at administrator@cabotcove.example. The form is on \
                    https://www.cabotcove.example/administration/applications today. \
                    You can also look at (www.cabotcove.example), or WWW.cabotcove.example, too.";
        let without = "Write to the clerk at . The form is on today. You can also look at or too.";
        assert_eq!(flesch_kincaid_grade(with), flesch_kincaid_grade(without));
        // Nothing but an address: no words, so no sentence and no grade.
        assert_eq!(
            flesch_kincaid_grade("administrator@cabotcove.example"),
            None
        );
        assert_eq!(flesch_kincaid_grade("Www.cabotcove.example."), None);
        let mut s = TextStats::default();
        s.add_block("clerk@cabotcove.example");
        s.add_block("Call the clerk.");
        assert_eq!((s.words, s.sentences.len()), (3, 1));
        // A word with a dot, or a name that starts with w, still counts.
        assert!(flesch_kincaid_grade("é www wwwé.x").is_some());
    }

    #[test]
    fn grades() {
        let easy =
            flesch_kincaid_grade("The cat sat on the mat. It was a good cat. We fed it.").unwrap();
        assert!(easy < 2.0, "{easy}");
        let hard = flesch_kincaid_grade(
            "Notwithstanding the aforementioned considerations, applicants must demonstrate \
             comprehensive documentation substantiating compliance with applicable municipal \
             regulations, environmental requirements, and structural engineering specifications.",
        )
        .unwrap();
        assert!(hard > 16.0, "{hard}");
    }
}
