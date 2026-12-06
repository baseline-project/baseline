//! Schedules for `[[job]]`s: five-field cron (`minute hour day-of-month month day-of-week`) on
//! the site's clock, or `@hourly`, `@daily`, `@weekly`. Fields take `*`, numbers, ranges
//! (`1-5`), steps (`*/15`, `0-30/10`) and lists (`0,30`). Days of the week are 0–6 from Sunday
//! (7 is Sunday too). A job may run at most every five minutes.
use chrono::{Datelike, NaiveDateTime, Timelike};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Schedule {
    minutes: Vec<bool>,
    hours: Vec<bool>,
    days: Vec<bool>,
    months: Vec<bool>,
    weekdays: Vec<bool>,
    /// Both day fields restricted: either matching runs (as in cron).
    either_day: bool,
}

fn field(s: &str, min: u32, max: u32, what: &str) -> Result<Vec<bool>, String> {
    let mut on = vec![false; (max + 1) as usize];
    for part in s.split(',') {
        let (range, step) = match part.split_once('/') {
            Some((r, st)) => (
                r,
                st.parse::<u32>()
                    .ok()
                    .filter(|n| *n > 0)
                    .ok_or_else(|| format!("{what}: {part:?} has a bad step"))?,
            ),
            None => (part, 1),
        };
        let (lo, hi) = if range == "*" {
            (min, max)
        } else if let Some((a, b)) = range.split_once('-') {
            let a = a.parse::<u32>().map_err(|_| format!("{what}: {part:?}"))?;
            let b = b.parse::<u32>().map_err(|_| format!("{what}: {part:?}"))?;
            (a, b)
        } else {
            let a = range
                .parse::<u32>()
                .map_err(|_| format!("{what}: {part:?}"))?;
            (a, if step > 1 { max } else { a })
        };
        if lo < min || hi > max || lo > hi {
            return Err(format!("{what}: {part:?} is outside {min}-{max}"));
        }
        let mut v = lo;
        while v <= hi {
            on[v as usize] = true;
            v += step;
        }
    }
    Ok(on)
}

impl Schedule {
    pub fn parse(s: &str) -> Result<Schedule, String> {
        let s = match s.trim() {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            other => other,
        };
        let f: Vec<&str> = s.split_whitespace().collect();
        let [mi, h, dom, mo, dow] = f.as_slice() else {
            return Err("A schedule has five fields: minute hour day month weekday (or @hourly, @daily, @weekly).".into());
        };
        let mut weekdays = field(dow, 0, 7, "weekday")?;
        if weekdays[7] {
            weekdays[0] = true;
        }
        weekdays.truncate(7);
        let sched = Schedule {
            minutes: field(mi, 0, 59, "minute")?,
            hours: field(h, 0, 23, "hour")?,
            days: field(dom, 1, 31, "day")?,
            months: field(mo, 1, 12, "month")?,
            weekdays,
            either_day: *dom != "*" && *dow != "*",
        };
        let per_hour = sched.minutes.iter().filter(|m| **m).count();
        if per_hour > 12 {
            return Err("A job may run at most every five minutes.".into());
        }
        let mins: Vec<usize> = (0..60).filter(|m| sched.minutes[*m]).collect();
        if mins.windows(2).any(|w| w[1] - w[0] < 5)
            || (mins.len() > 1 && mins[0] + 60 - mins[mins.len() - 1] < 5)
        {
            return Err("A job may run at most every five minutes.".into());
        }
        Ok(sched)
    }

    /// Whether the schedule fires at this minute (seconds ignored).
    pub fn matches(&self, t: NaiveDateTime) -> bool {
        let day = self.days[t.day() as usize];
        let wd = self.weekdays[t.weekday().num_days_from_sunday() as usize];
        let day_ok = if self.either_day {
            day || wd
        } else {
            day && wd
        };
        self.minutes[t.minute() as usize]
            && self.hours[t.hour() as usize]
            && self.months[t.month() as usize]
            && day_ok
    }

    /// The first minute after `t` it fires at (within a year and a day), if any.
    pub fn next_after(&self, t: NaiveDateTime) -> Option<NaiveDateTime> {
        let start = t.with_second(0)?.with_nanosecond(0)? + chrono::Duration::minutes(1);
        let mut at = start;
        let end = start + chrono::Duration::days(367);
        while at < end {
            if !self.months[at.month() as usize] {
                at = (at + chrono::Duration::days(1))
                    .with_hour(0)?
                    .with_minute(0)?;
                continue;
            }
            if !self.hours[at.hour() as usize] {
                at = (at + chrono::Duration::hours(1)).with_minute(0)?;
                continue;
            }
            if self.matches(at) {
                return Some(at);
            }
            at += chrono::Duration::minutes(1);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M").unwrap()
    }

    #[test]
    fn schedules_parse_and_fire() {
        let daily = Schedule::parse("@daily").unwrap();
        assert_eq!(
            daily.next_after(t("2026-12-06 13:10")),
            Some(t("2026-12-07 00:00"))
        );
        let q = Schedule::parse("*/15 9-17 * * 1-5").unwrap();
        assert_eq!(
            q.next_after(t("2026-12-05 18:00")),
            Some(t("2026-12-07 09:00"))
        );
        assert_eq!(
            q.next_after(t("2026-12-07 09:00")),
            Some(t("2026-12-07 09:15"))
        );
        assert!(q.matches(t("2026-12-08 17:45")));
        assert!(!q.matches(t("2026-12-06 10:00")), "Sunday");
        let sun = Schedule::parse("30 2 * * 7").unwrap();
        assert!(sun.matches(t("2026-12-06 02:30")));
    }

    #[test]
    fn bad_or_too_frequent_schedules_are_refused() {
        for bad in [
            "* * * * *",
            "*/2 * * * *",
            "0,3 * * * *",
            "61 * * * *",
            "0 0 * *",
            "x * * * *",
            "0 0 0 * *",
        ] {
            assert!(Schedule::parse(bad).is_err(), "{bad}");
        }
        assert!(Schedule::parse("*/5 * * * *").is_ok());
    }
}
