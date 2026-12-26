//! The demo's dates, worked out for the day it is loaded (docs/demo.md, Dates).
//!
//! The town has no "today" of its own: a page is stored as it was drawn, and a demo may be
//! reloaded only once a week. So nothing in `demo/cabot/` holds a date that can go stale. The
//! data names a day, and how to write it:
//!
//! ```text
//! {{weekday:select_board#0}}      Monday, January 11
//! {{date:select_board#-1}}        2026-12-28
//! {{day:ferry}}–{{day:ferry_end}} January 4–March 28
//! {{full:market+14}}              January 23, 2027
//! ```
//!
//! A token is `{{how:name}}`, with `#n` after the name of a board (its nth meeting) and then
//! `+n` or `-n` (days after or before). [`Dates::named`] is the list of names, and the one place
//! to change a rule. [`FORMATS`] is the list of ways to write one. `{{closures}}` alone is the
//! transfer station's holiday closings, a table row for each, and `{{closures_tuesdays}}` the
//! sentence that goes with them in a year when none is a Tuesday.
//!
//! [`keep_times`] keeps "8 a.m.–3 p.m." on one line, so the data can be typed plainly.
//!
//! - **Boards meet by rule** ([`BOARDS`]): the Select Board on the second and fourth Monday, the
//!   Planning Board on the second Thursday, and so on. Meetings are counted from the next one.
//! - **The Select Board's next meeting is at least a week off.** Its hearing is what the home
//!   page, a notice and the calendar point to, so it stays ahead until the next weekly reload,
//!   and its notice always gives a week's warning.
//! - **The ferry's move began on the last Monday** and runs twelve weeks, so it is always going
//!   on. Every page that names the period uses the same two names, `ferry` and `ferry_end`.
//! - **No notice is dated in the future**, and those Town Hall posts are dated on a day it is
//!   open.

use anyhow::{Context, anyhow, bail};
use chrono::{Datelike, Duration, NaiveDate, Weekday};

/// The boards that meet by rule: name, weekday, and which of that weekday in the month.
pub(super) const BOARDS: &[(&str, Weekday, &[u8])] = &[
    ("select_board", Weekday::Mon, &[2, 4]),
    ("planning_board", Weekday::Thu, &[2]),
    ("harbor_committee", Weekday::Thu, &[1]),
    ("school_committee", Weekday::Wed, &[2]),
];

/// How a token writes its day: for a date field, then in words.
pub(super) const FORMATS: &[(&str, &str)] = &[
    ("date", "%Y-%m-%d"),
    ("day", "%B %-d"),
    ("weekday", "%A, %B %-d"),
    ("full", "%B %-d, %Y"),
    ("long", "%A, %B %-d, %Y"),
    ("medium", "%b %-d, %Y"),
    ("short", "%a, %b %-d, %Y"),
    ("year", "%Y"),
];

/// Holidays on a fixed day of the year that close the transfer station when it would be open.
/// The others fall on Mondays, or on Thanksgiving, when it is closed anyway.
const HOLIDAYS: &[(u32, u32)] = &[(1, 1), (6, 19), (7, 4), (11, 11), (12, 25)];

/// The demo's days, for one day of loading.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Dates {
    pub today: NaiveDate,
}

/// The first `weekday` on or after `from`.
fn next(weekday: Weekday, from: NaiveDate) -> NaiveDate {
    let ahead = (7 + weekday.num_days_from_monday() - from.weekday().num_days_from_monday()) % 7;
    from + Duration::days(i64::from(ahead))
}

/// The last day on or before `day` that Town Hall is open: Monday to Thursday.
fn town_hall_day(day: NaiveDate) -> NaiveDate {
    let past = i64::from(day.weekday().num_days_from_monday()) - 3;
    day - Duration::days(past.max(0))
}

impl Dates {
    pub fn on(today: NaiveDate) -> Dates {
        Dates { today }
    }

    /// A board's meeting: 0 is the next one, -1 the one before it. "Next" counts a meeting
    /// today, except for the Select Board, whose next one is a week off at least.
    fn meeting(&self, board: &str, n: i64) -> Option<NaiveDate> {
        let (_, weekday, nth) = BOARDS.iter().find(|b| b.0 == board)?;
        let from = match board {
            "select_board" => self.today + Duration::days(7),
            _ => self.today,
        };
        let first = i64::from(self.today.year()) * 12 + i64::from(self.today.month0()) - 6;
        let all: Vec<NaiveDate> = (first..first + 13)
            .flat_map(|m| {
                nth.iter().filter_map(move |n| {
                    NaiveDate::from_weekday_of_month_opt(
                        i32::try_from(m.div_euclid(12)).ok()?,
                        u32::try_from(m.rem_euclid(12)).ok()? + 1,
                        *weekday,
                        *n,
                    )
                })
            })
            .collect();
        let next = i64::try_from(all.iter().position(|d| *d >= from)?).ok()?;
        all.get(usize::try_from(next + n).ok()?).copied()
    }

    /// The day a name stands for. `n` is what follows `#`.
    fn named(&self, name: &str, n: Option<i64>) -> Option<NaiveDate> {
        let days = Duration::days;
        let today = self.today;
        if let Some(n) = n {
            return match name {
                // Members of the Planning Board are chosen at the town election each June.
                "june" => {
                    let next = today.year() + i32::from(today.month() > 6);
                    NaiveDate::from_ymd_opt(next + i32::try_from(n).ok()?, 6, 1)
                }
                board => self.meeting(board, n),
            };
        }
        Some(match name {
            // The Spruce Island ferry boards at East Landing from the last Monday, for twelve
            // weeks.
            "ferry" => today - days(i64::from(today.weekday().num_days_from_monday())),
            "ferry_end" => self.named("ferry", None)? + days(12 * 7 - 1),
            // The last meeting the Select Board has held: whose minutes are in draft.
            "last_select_board" => (-2..=0)
                .rev()
                .find_map(|n| self.meeting("select_board", n).filter(|d| *d < today))?,
            // The hearing's notice, and the warrant the Select Board signed at its last
            // meeting, posted two days later.
            "hearing_notice" => town_hall_day(today),
            "warrant_notice" => (self.named("last_select_board", None)? + days(2)).min(today),
            // Voters meet on the Tuesday of the week after the Select Board's next meeting.
            "town_meeting" => self.meeting("select_board", 0)? + days(8),
            "lane" => next(Weekday::Tue, today + days(1)),
            "story_hour" => next(Weekday::Thu, today),
            // The first of the community events, a few days off. The others follow it.
            "market" => next(Weekday::Sat, today + days(3)),
            // Mooring applications are due on March 15.
            "moorings" => {
                let due = NaiveDate::from_ymd_opt(today.year(), 3, 15)?;
                if due < today {
                    NaiveDate::from_ymd_opt(today.year() + 1, 3, 15)?
                } else {
                    due
                }
            }
            // When crews would start on Harbor Street, if the Select Board says yes: the first
            // May 1 that leaves two months after the hearing.
            "works" => {
                let ready = self.meeting("select_board", 0)? + days(60);
                let may = NaiveDate::from_ymd_opt(ready.year(), 5, 1)?;
                if may < ready {
                    NaiveDate::from_ymd_opt(ready.year() + 1, 5, 1)?
                } else {
                    may
                }
            }
            // The year of the transfer station's table of closings.
            "closures" => self.closures()?.first()?.0,
            _ => return None,
        })
    }

    /// The holidays of a year that fall on a day the transfer station is open (Tuesday and
    /// Saturday), New Year's Day after it included, and the open day after each: this year's,
    /// or next year's once they are all past.
    pub fn closures(&self) -> Option<Vec<(NaiveDate, NaiveDate)>> {
        let year = |y: i32| -> Vec<(NaiveDate, NaiveDate)> {
            HOLIDAYS
                .iter()
                .map(|(m, d)| (y, *m, *d))
                .chain([(y + 1, 1, 1)])
                .filter_map(|(y, m, d)| NaiveDate::from_ymd_opt(y, m, d))
                .filter_map(|d| match d.weekday() {
                    Weekday::Tue => Some((d, d + Duration::days(4))),
                    Weekday::Sat => Some((d, d + Duration::days(3))),
                    _ => None,
                })
                .collect()
        };
        (self.today.year()..self.today.year() + 8)
            .map(year)
            .find(|days| days.last().is_some_and(|(d, _)| *d >= self.today))
    }

    /// The table of [`Dates::closures`], a row for each, and what it says about Tuesdays.
    fn closures_words(&self, tuesdays: bool) -> Option<String> {
        let days = self.closures()?;
        let year = days.first()?.0.year();
        if tuesdays {
            let closed = days.iter().any(|(d, _)| d.weekday() == Weekday::Tue);
            return Some(if closed {
                String::new()
            } else {
                format!(" All Tuesdays in {year} follow the regular schedule.")
            });
        }
        let day = |d: NaiveDate| {
            let format = if d.year() == year {
                "%a %b %-d"
            } else {
                "%a %b %-d, %Y"
            };
            d.format(format).to_string()
        };
        Some(
            days.iter()
                .map(|(closed, open)| format!("{} | {}", day(*closed), day(*open)))
                .collect::<Vec<_>>()
                .join("\n"),
        )
    }

    /// One token, without its braces, as the words it stands for.
    fn token(&self, token: &str) -> anyhow::Result<String> {
        if token == "closures" || token == "closures_tuesdays" {
            return self
                .closures_words(token == "closures_tuesdays")
                .context("no holiday closes the transfer station");
        }
        let unknown = || anyhow!("{{{{{token}}}}} is not a date the demo knows");
        let (how, rest) = token.split_once(':').ok_or_else(unknown)?;
        let format = FORMATS.iter().find(|f| f.0 == how).ok_or_else(unknown)?.1;
        let end = rest
            .find(|c: char| !(c.is_ascii_lowercase() || c == '_'))
            .unwrap_or(rest.len());
        let (name, mut rest) = rest.split_at(end);
        // `#-1+8`: which meeting, then days after it.
        let mut n = None;
        if let Some(r) = rest.strip_prefix('#') {
            let sign = usize::from(r.starts_with('-'));
            let end = r[sign..].find(['+', '-']).map_or(r.len(), |i| i + sign);
            n = Some(r[..end].parse::<i64>().map_err(|_| unknown())?);
            rest = &r[end..];
        }
        let days: i64 = match rest {
            "" => 0,
            r if r.starts_with(['+', '-']) => r.parse().map_err(|_| unknown())?,
            _ => return Err(unknown()),
        };
        let day = self.named(name, n).ok_or_else(unknown)? + Duration::days(days);
        Ok(day.format(format).to_string())
    }

    /// `s` with each of its tokens written out. In formatted text a month and its day are kept
    /// on one line (`January&nbsp;11`).
    pub fn fill(&self, s: &str) -> anyhow::Result<String> {
        let html = s.trim_start().starts_with('<');
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        while let Some(start) = rest.find("{{") {
            out.push_str(&rest[..start]);
            let after = &rest[start + 2..];
            let Some(end) = after.find("}}") else {
                bail!("a date in the demo data is not closed with }}}}");
            };
            let words = self.token(&after[..end])?;
            match words.rfind(|c: char| c.is_ascii_alphabetic()) {
                Some(at) if html && words[at + 1..].starts_with(' ') => {
                    out.push_str(&words[..=at]);
                    out.push_str("&nbsp;");
                    out.push_str(&words[at + 2..]);
                }
                _ => out.push_str(&words),
            }
            rest = &after[end + 2..];
        }
        out.push_str(rest);
        Ok(out)
    }
}

/// `s` with its times kept on one line: a no-break space before "a.m." and "p.m.", and a word
/// joiner after the dash of a range, which browsers otherwise take as a place to break
/// ("7 a.m.–" at the end of one line, "3 p.m." on the next). The "·" between a day and
/// its time stays with the day, so no line starts with one. Neither is a character anyone sees,
/// and search and the calendar read the time the same (`keep_times_...` in the tests).
pub(super) fn keep_times(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    // At each space or dash: what is before it is written already, what is after it is ahead.
    while let Some(at) = rest.find([' ', '–']) {
        let (before, after) = rest.split_at(at);
        out.push_str(before);
        let mark = if after.starts_with(' ') { ' ' } else { '–' };
        rest = &after[mark.len_utf8()..];
        let time = |s: &str| s.starts_with("a.m.") || s.starts_with("p.m.");
        let ends_a_time = out.ends_with(|c: char| c.is_ascii_digit())
            || out.ends_with("a.m.")
            || out.ends_with("p.m.");
        match mark {
            ' ' if rest
                .strip_prefix("· ")
                .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
                || (out.ends_with(|c: char| c.is_ascii_digit()) && time(rest)) =>
            {
                out.push('\u{a0}');
            }
            '–' if ends_a_time
                && (rest.starts_with(|c: char| c.is_ascii_digit()) || rest.starts_with("noon")) =>
            {
                out.push_str("–\u{2060}");
            }
            mark => out.push(mark),
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn day(s: &str) -> NaiveDate {
        NaiveDate::parse_from_str(s, "%Y-%m-%d").unwrap()
    }

    fn at(d: &Dates, token: &str) -> NaiveDate {
        day(&d.fill(&format!("{{{{date:{token}}}}}")).unwrap())
    }

    /// Loaded on the design's own day, Monday, January 4, 2027, every date is the design's.
    #[test]
    fn on_the_designs_day_every_date_is_the_designs() {
        let d = Dates::on(day("2027-01-04"));
        for (token, words) in [
            ("day:ferry", "January 4"),
            ("full:ferry_end", "March 28, 2027"),
            ("full:ferry-13", "December 22, 2026"),
            ("full:hearing_notice", "January 4, 2027"),
            ("full:warrant_notice", "December 30, 2026"),
            ("full:lane-8", "December 28, 2026"),
            ("day:lane", "January 5"),
            ("weekday:harbor_committee#0", "Thursday, January 7"),
            ("weekday:story_hour", "Thursday, January 7"),
            ("long:select_board#0", "Monday, January 11, 2027"),
            ("day:last_select_board", "December 28"),
            ("weekday:school_committee#0", "Wednesday, January 13"),
            ("long:planning_board#0", "Thursday, January 14, 2027"),
            ("weekday:town_meeting", "Tuesday, January 19"),
            ("weekday:select_board#1", "Monday, January 25"),
            ("full:planning_board#-1", "December 10, 2026"),
            ("full:planning_board#-2", "November 12, 2026"),
            ("long:moorings", "Monday, March 15, 2027"),
            ("year:june#1", "2028"),
            ("year:june#0", "2027"),
            ("year:june#2", "2029"),
            ("year:closures", "2027"),
            ("weekday:select_board#0-4", "Thursday, January 7"),
            ("short:select_board#0", "Mon, Jan 11, 2027"),
            ("day:planning_board#1", "February 11"),
            ("weekday:planning_board#1-14", "Thursday, January 28"),
            ("full:ferry-14", "December 21, 2026"),
            ("full:ferry-24", "December 11, 2026"),
            ("year:works", "2027"),
        ] {
            assert_eq!(
                d.fill(&format!("{{{{{token}}}}}")).unwrap(),
                words,
                "{token}"
            );
        }
        assert_eq!(
            d.fill("{{closures}}").unwrap(),
            "Sat Jun 19 | Tue Jun 22\nSat Dec 25 | Tue Dec 28\nSat Jan 1, 2028 | Tue Jan 4, 2028"
        );
        assert_eq!(
            d.fill("Open.{{closures_tuesdays}}").unwrap(),
            "Open. All Tuesdays in 2027 follow the regular schedule."
        );
        // Every meeting in the design's month, and no other.
        let mut january: Vec<NaiveDate> = BOARDS
            .iter()
            .flat_map(|b| (-4..=5).filter_map(|n| d.meeting(b.0, n)))
            .chain([at(&d, "town_meeting")])
            .filter(|m| (m.year(), m.month()) == (2027, 1))
            .collect();
        january.sort();
        assert_eq!(
            january,
            [7, 11, 13, 14, 19, 25].map(|n| NaiveDate::from_ymd_opt(2027, 1, n).unwrap())
        );
    }

    /// Whatever day it is loaded, for more than two years.
    #[test]
    fn dates_hold_on_any_day_of_loading() {
        let mut today = day("2026-01-01");
        for _ in 0..800 {
            let d = Dates::on(today);
            let is = |token: &str| at(&d, token);
            let days = |a: NaiveDate, b: NaiveDate| (a - b).num_days();

            // The ferry's period has begun within the week, and has weeks to run.
            assert_eq!(is("ferry").weekday(), Weekday::Mon, "{today}");
            assert!((0..7).contains(&days(today, is("ferry"))), "{today}");
            assert!(days(is("ferry_end"), today) > 70, "{today}");
            assert_eq!(is("ferry_end").weekday(), Weekday::Sun);

            // Each board meets by its rule, and the pages the demo keeps for it hold every
            // meeting of last month, this month and the two after.
            for (board, weekday, nth) in BOARDS {
                let slots = if *board == "select_board" {
                    -4..=5
                } else {
                    -2..=2
                };
                let held: BTreeSet<NaiveDate> = slots
                    .clone()
                    .map(|n| d.meeting(board, n).unwrap())
                    .collect();
                assert_eq!(held.len(), slots.count(), "{today}: {board} twice on a day");
                for m in &held {
                    assert_eq!(m.weekday(), *weekday, "{today}");
                    assert!(
                        nth.contains(&u8::try_from(m.day0() / 7 + 1).unwrap()),
                        "{today}: {m}"
                    );
                }
                let month = |k: i32| {
                    let m = today.year() * 12 + today.month0() as i32 + k;
                    (m.div_euclid(12), m.rem_euclid(12) as u32 + 1)
                };
                for (year, month) in (-1..=2).map(month) {
                    for n in *nth {
                        let m = NaiveDate::from_weekday_of_month_opt(year, month, *weekday, *n);
                        assert!(held.contains(&m.unwrap()), "{today}: {board} {m:?}");
                    }
                }
            }
            for board in ["planning_board", "harbor_committee", "school_committee"] {
                assert!(d.meeting(board, 0).unwrap() >= today, "{today}");
                assert!(d.meeting(board, -1).unwrap() < today, "{today}");
            }

            // The hearing stays ahead for a week, with a week's notice; the town meeting
            // follows it, with its warrant posted a week before at least.
            let hearing = is("select_board#0");
            assert!(
                (7..=27).contains(&days(hearing, today)),
                "{today}: {hearing}"
            );
            assert!(days(hearing, is("hearing_notice")) >= 7, "{today}");
            assert_eq!(is("town_meeting").weekday(), Weekday::Tue, "{today}");
            assert_eq!(days(is("town_meeting"), hearing), 8, "{today}");
            assert!(
                days(is("town_meeting"), is("warrant_notice")) >= 7,
                "{today}"
            );
            let last = is("last_select_board");
            assert!(last < today && is("warrant_notice") > last, "{today}");
            assert!(
                (-2..0).any(|n| d.meeting("select_board", n) == Some(last)),
                "{today}"
            );

            // Nothing is posted in the future, and what the Select Board posts is posted on a day
            // Town Hall is open.
            for back in [0, 3, 6, 13, 14, 17, 18, 19, 21, 24, 28, 35] {
                assert!(is(&format!("ferry-{back}")) <= today, "{today}: {back}");
            }
            for posted in ["hearing_notice", "warrant_notice", "lane-8"] {
                assert!(is(posted) <= today, "{today}: {posted}");
                assert!(
                    is(posted).weekday().num_days_from_monday() < 4,
                    "{today}: {posted}"
                );
            }
            // Crews start in May, with time to plan after the hearing; a plan for the Planning
            // Board's meeting after next is not yet due.
            assert_eq!((is("works").month(), is("works").day()), (5, 1));
            assert!(days(is("works"), hearing) >= 60, "{today}");
            assert!(is("planning_board#1-14") >= today, "{today}");
            // The road work and the events are still to come, on their weekdays.
            assert!((1..=7).contains(&days(is("lane"), today)), "{today}");
            assert_eq!(is("lane").weekday(), Weekday::Tue);
            assert!((0..=6).contains(&days(is("story_hour"), today)), "{today}");
            assert_eq!(is("story_hour").weekday(), Weekday::Thu);
            assert!((3..=9).contains(&days(is("market"), today)), "{today}");
            assert_eq!(is("market").weekday(), Weekday::Sat);

            assert!((0..366).contains(&days(is("moorings"), today)), "{today}");
            assert_eq!((is("moorings").month(), is("moorings").day()), (3, 15));
            assert!(is("june#0").year() >= today.year(), "{today}");

            // The table of closings has a row, one of them still to come, and sends no one to a
            // closed station.
            let closed = d.closures().unwrap();
            assert!(closed.iter().any(|(c, _)| *c >= today), "{today}");
            let tuesdays = d.fill("{{closures_tuesdays}}").unwrap();
            assert_eq!(
                tuesdays.is_empty(),
                closed.iter().any(|(c, _)| c.weekday() == Weekday::Tue),
                "{today}"
            );
            for (c, open) in &closed {
                assert!(matches!(c.weekday(), Weekday::Tue | Weekday::Sat));
                assert!(matches!(open.weekday(), Weekday::Tue | Weekday::Sat));
                assert!(open > c && !HOLIDAYS.contains(&(open.month(), open.day())));
            }
            today = today.succ_opt().unwrap();
        }
    }

    #[test]
    fn keep_times_marks_times_and_nothing_else() {
        for (plain, kept) in [
            (
                "Mon–Fri, 7 a.m.–3 p.m.",
                "Mon–Fri, 7\u{a0}a.m.–\u{2060}3\u{a0}p.m.",
            ),
            ("6 p.m.–7:30 p.m.", "6\u{a0}p.m.–\u{2060}7:30\u{a0}p.m."),
            ("10 a.m.–noon", "10\u{a0}a.m.–\u{2060}noon"),
            ("<p>at 5:50 p.m. on</p>", "<p>at 5:50\u{a0}p.m. on</p>"),
            ("20–30 ft", "20–\u{2060}30 ft"),
            ("January 14 · 6:30 p.m.", "January 14\u{a0}· 6:30\u{a0}p.m."),
            ("Daily crossings · January 4", "Daily crossings · January 4"),
            ("Monday–Thursday", "Monday–Thursday"),
            ("January 4–March 28", "January 4–March 28"),
            ("ask a.m. staff – or not", "ask a.m. staff – or not"),
        ] {
            assert_eq!(keep_times(plain), kept);
            // Twice is once.
            assert_eq!(keep_times(kept), kept);
        }
    }

    #[test]
    fn a_date_is_written_out_and_a_token_it_does_not_know_is_refused() {
        let d = Dates::on(day("2027-01-04"));
        assert_eq!(
            d.fill("Daily crossings · {{day:ferry}}–{{day:ferry_end}}")
                .unwrap(),
            "Daily crossings · January 4–March 28"
        );
        // In formatted text the day stays with its month.
        assert_eq!(
            d.fill("<p>{{weekday:select_board#0}}, {{full:market+14}}, {{year:moorings}}</p>")
                .unwrap(),
            "<p>Monday, January&nbsp;11, January&nbsp;23, 2027, 2027</p>"
        );
        for bad in [
            "{{date:select_board#0",
            "{{date:tomorrow}}",
            "{{date:ferry*2}}",
            "{{date:select_board#x}}",
            "{{week:ferry}}",
            "{{ferry}}",
            "{{date:2027-01-04}}",
        ] {
            assert!(d.fill(bad).is_err(), "{bad}");
        }
    }
}
