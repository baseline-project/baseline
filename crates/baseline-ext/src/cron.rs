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

const DAYS: [&str; 7] = [
    "Sunday",
    "Monday",
    "Tuesday",
    "Wednesday",
    "Thursday",
    "Friday",
    "Saturday",
];

fn clock(h: u32, m: u32) -> String {
    let (h12, ampm) = match h {
        0 => (12, "am"),
        1..=11 => (h, "am"),
        12 => (12, "pm"),
        _ => (h - 12, "pm"),
    };
    format!("{h12}:{m:02} {ampm}")
}

fn list_words(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

fn ordinal(n: u32) -> String {
    let suffix = match (n % 10, n % 100) {
        (_, 11..=13) => "th",
        (1, _) => "st",
        (2, _) => "nd",
        (3, _) => "rd",
        _ => "th",
    };
    format!("{n}{suffix}")
}

/// Plain numbers in a comma list (`3` or `3,15`), each within `max`.
fn numbers(field: &str, max: u32) -> Option<Vec<u32>> {
    field
        .split(',')
        .map(|p| p.parse::<u32>().ok().filter(|n| *n <= max))
        .collect()
}

/// A schedule in words for people: "Every day at 3:00 am", "Every 15 minutes",
/// "Every Monday at 9:00 am". Shapes it doesn't know read "On a custom schedule".
pub fn describe(schedule: &str) -> String {
    const CUSTOM: &str = "On a custom schedule";
    let s = match schedule.trim() {
        "@hourly" => "0 * * * *",
        "@daily" | "@midnight" => "0 0 * * *",
        "@weekly" => "0 0 * * 0",
        other => other,
    };
    if Schedule::parse(s).is_err() {
        return CUSTOM.into();
    }
    let f: Vec<&str> = s.split_whitespace().collect();
    let [mi, h, dom, mo, dow] = f.as_slice() else {
        return CUSTOM.into();
    };
    if *mo != "*" {
        return CUSTOM.into();
    }
    // Every N minutes, every hour.
    if let Some(n) = mi.strip_prefix("*/")
        && *h == "*"
        && *dom == "*"
        && *dow == "*"
    {
        return format!("Every {n} minutes");
    }
    let Some(mins) = numbers(mi, 59) else {
        return CUSTOM.into();
    };
    if *h == "*" && *dom == "*" && *dow == "*" {
        return match mins.as_slice() {
            [0] => "Every hour, on the hour".into(),
            [m] => format!("Every hour at {m} minutes past"),
            _ => CUSTOM.into(),
        };
    }
    let Some(hours) = numbers(h, 23) else {
        return CUSTOM.into();
    };
    let [m] = mins.as_slice() else {
        return CUSTOM.into();
    };
    let times = list_words(&hours.iter().map(|h| clock(*h, *m)).collect::<Vec<_>>());
    match (*dom, *dow) {
        ("*", "*") => format!("Every day at {times}"),
        ("*", "1-5") => format!("Every weekday at {times}"),
        ("*", "0,6") | ("*", "6,0") | ("*", "6,7") => {
            format!("On Saturdays and Sundays at {times}")
        }
        ("*", d) => match numbers(d, 7) {
            Some(days) => {
                let mut names: Vec<String> = days
                    .iter()
                    .map(|d| DAYS[(*d % 7) as usize].to_owned())
                    .collect();
                names.dedup();
                format!("Every {} at {times}", list_words(&names))
            }
            None => CUSTOM.into(),
        },
        (d, "*") => match numbers(d, 31) {
            Some(days) if days.iter().all(|d| *d >= 1) => format!(
                "On the {} of every month at {times}",
                list_words(&days.iter().map(|d| ordinal(*d)).collect::<Vec<_>>())
            ),
            _ => CUSTOM.into(),
        },
        _ => CUSTOM.into(),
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
    fn schedules_read_as_words() {
        for (cron, words) in [
            ("0 3 * * *", "Every day at 3:00 am"),
            ("@daily", "Every day at 12:00 am"),
            ("30 14 * * *", "Every day at 2:30 pm"),
            ("0 12 * * *", "Every day at 12:00 pm"),
            ("0 3,15 * * *", "Every day at 3:00 am and 3:00 pm"),
            ("*/15 * * * *", "Every 15 minutes"),
            ("@hourly", "Every hour, on the hour"),
            ("20 * * * *", "Every hour at 20 minutes past"),
            ("0 9 * * 1-5", "Every weekday at 9:00 am"),
            ("0 9 * * 1", "Every Monday at 9:00 am"),
            (
                "0 9 * * 1,3,5",
                "Every Monday, Wednesday and Friday at 9:00 am",
            ),
            ("@weekly", "Every Sunday at 12:00 am"),
            ("0 10 * * 0,6", "On Saturdays and Sundays at 10:00 am"),
            ("0 4 1 * *", "On the 1st of every month at 4:00 am"),
            (
                "0 4 1,15 * *",
                "On the 1st and 15th of every month at 4:00 am",
            ),
            ("0 4 * 6 *", "On a custom schedule"),
            ("*/15 9-17 * * 1-5", "On a custom schedule"),
            ("nonsense", "On a custom schedule"),
        ] {
            assert_eq!(describe(cron), words, "{cron}");
        }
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
