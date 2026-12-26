//! When the alert bar was posted, in words: "Posted 9:40 a.m.", in the page's language and on
//! the site's clock. On a later day it says which day it was: "Posted January 3, 9:40 a.m.".

use chrono::{Datelike, NaiveDateTime, Timelike};

const EN: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];
const ES: [&str; 12] = [
    "enero",
    "febrero",
    "marzo",
    "abril",
    "mayo",
    "junio",
    "julio",
    "agosto",
    "septiembre",
    "octubre",
    "noviembre",
    "diciembre",
];
const PT: [&str; 12] = [
    "janeiro",
    "fevereiro",
    "março",
    "abril",
    "maio",
    "junho",
    "julho",
    "agosto",
    "setembro",
    "outubro",
    "novembro",
    "dezembro",
];
const FR: [&str; 12] = [
    "janvier",
    "février",
    "mars",
    "avril",
    "mai",
    "juin",
    "juillet",
    "août",
    "septembre",
    "octobre",
    "novembre",
    "décembre",
];
const DE: [&str; 12] = [
    "Januar",
    "Februar",
    "März",
    "April",
    "Mai",
    "Juni",
    "Juli",
    "August",
    "September",
    "Oktober",
    "November",
    "Dezember",
];

/// The words for `at`, a time on the site's clock, in the language of `lang`'s own words
/// (`super::words`: the five Baseline has words in, else English). `dated` says the day too. A
/// number and what belongs to it stay on one line (no-break spaces). The year is left out: an
/// alert does not stay up for one.
pub fn words(at: NaiveDateTime, dated: bool, lang: &str) -> String {
    let (h, m, d) = (at.hour(), at.minute(), at.day());
    let month = |names: &[&'static str; 12]| names[at.month0() as usize];
    // One o'clock is singular in Spanish and Portuguese.
    let one = h == 1;
    match lang {
        "es" => {
            let time = format!("a {} {h}:{m:02}", if one { "la" } else { "las" });
            if dated {
                format!("Publicado el {d}\u{a0}de {} {time}", month(&ES))
            } else {
                format!("Publicado {time}")
            }
        }
        "pt" => {
            let time = format!("{} {h}:{m:02}", if one { "à" } else { "às" });
            if dated {
                format!("Publicado em {d}\u{a0}de {} {time}", month(&PT))
            } else {
                format!("Publicado {time}")
            }
        }
        "fr" => {
            let time = if m == 0 {
                format!("à {h}\u{a0}h")
            } else {
                format!("à {h}\u{a0}h\u{a0}{m:02}")
            };
            if dated {
                let d = if d == 1 {
                    "1er".to_owned()
                } else {
                    d.to_string()
                };
                format!("Publié le {d}\u{a0}{} {time}", month(&FR))
            } else {
                format!("Publié {time}")
            }
        }
        "de" => {
            let time = format!("um {h}:{m:02}\u{a0}Uhr");
            if dated {
                format!("Veröffentlicht am {d}.\u{a0}{} {time}", month(&DE))
            } else {
                format!("Veröffentlicht {time}")
            }
        }
        _ => {
            let (pm, h) = at.hour12();
            let half = if pm { "p.m." } else { "a.m." };
            let time = if m == 0 {
                format!("{h}\u{a0}{half}")
            } else {
                format!("{h}:{m:02}\u{a0}{half}")
            };
            if dated {
                format!("Posted {}\u{a0}{d}, {time}", month(&EN))
            } else {
                format!("Posted {time}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_reads_as_each_language_writes_it() {
        let at = |s: &str| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap();
        // With the no-break spaces as plain ones, to read.
        let say =
            |t: &str, dated: bool, lang: &str| words(at(t), dated, lang).replace('\u{a0}', " ");
        let morning = "2027-01-03 09:40";
        for (lang, today, later) in [
            ("en", "Posted 9:40 a.m.", "Posted January 3, 9:40 a.m."),
            (
                "es",
                "Publicado a las 9:40",
                "Publicado el 3 de enero a las 9:40",
            ),
            (
                "pt",
                "Publicado às 9:40",
                "Publicado em 3 de janeiro às 9:40",
            ),
            ("fr", "Publié à 9 h 40", "Publié le 3 janvier à 9 h 40"),
            (
                "de",
                "Veröffentlicht um 9:40 Uhr",
                "Veröffentlicht am 3. Januar um 9:40 Uhr",
            ),
        ] {
            assert_eq!(say(morning, false, lang), today);
            assert_eq!(say(morning, true, lang), later);
        }
        assert_eq!(
            say("2027-08-01 18:00", true, "en"),
            "Posted August 1, 6 p.m."
        );
        assert_eq!(say("2027-08-01 00:05", false, "en"), "Posted 12:05 a.m.");
        assert_eq!(say("2027-08-01 12:00", false, "en"), "Posted 12 p.m.");
        assert_eq!(say("2027-08-01 01:05", false, "es"), "Publicado a la 1:05");
        assert_eq!(say("2027-08-01 01:05", false, "pt"), "Publicado à 1:05");
        assert_eq!(
            say("2027-08-01 18:00", true, "fr"),
            "Publié le 1er août à 18 h"
        );
        assert_eq!(words(at(morning), false, "en"), "Posted 9:40\u{a0}a.m.");
    }
}
