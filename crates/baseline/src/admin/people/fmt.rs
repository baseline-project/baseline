//! Words, numbers and times as the People and Agents frames write them, in the site's time
//! zone: "12 min ago", "Dec 4, 09:41", "1,284".
use chrono::{DateTime, Datelike, FixedOffset, NaiveDateTime, Timelike, Utc};

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// The site's time zone, read once per page.
#[derive(Clone, Debug)]
pub struct Clock {
    pub now: DateTime<Utc>,
    /// `America/New_York`; named under tables of times.
    pub zone: String,
    /// The zone's offset now. Tables of exact times get each row's own local time from SQL
    /// instead (`AT TIME ZONE`), so daylight saving is right for old rows too.
    pub offset: FixedOffset,
}

/// SQL for this site's zone name, for `AT TIME ZONE`: a quoted literal (IANA names only).
pub fn zone_sql() -> String {
    let z = crate::admin::content::fmt::site_zone_name();
    if !z.is_empty()
        && z.len() <= 64
        && z.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '-' | '+'))
    {
        format!("'{z}'")
    } else {
        "'UTC'".into()
    }
}

impl Clock {
    pub async fn load(db: &sqlx::PgPool) -> Result<Clock, sqlx::Error> {
        let (zone, secs): (String, f64) = crate::timing::db(
            sqlx::query_as(&format!(
                "SELECT z, EXTRACT(EPOCH FROM (now() AT TIME ZONE z) - (now() AT TIME ZONE 'UTC'))::float8
                   FROM (SELECT {} AS z) s",
                zone_sql()
            ))
            .fetch_one(db),
        )
        .await?;
        Ok(Clock {
            now: Utc::now(),
            zone,
            offset: FixedOffset::east_opt(secs as i32).unwrap_or(FixedOffset::east_opt(0).unwrap()),
        })
    }

    #[cfg(test)]
    pub fn utc(now: DateTime<Utc>) -> Clock {
        Clock {
            now,
            zone: "UTC".into(),
            offset: FixedOffset::east_opt(0).unwrap(),
        }
    }

    fn local(&self, at: DateTime<Utc>) -> NaiveDateTime {
        at.with_timezone(&self.offset).naive_local()
    }

    fn today(&self) -> NaiveDateTime {
        self.local(self.now)
    }

    /// "Dec 1", or "Dec 1, 2025" in another year.
    pub fn day(&self, at: DateTime<Utc>) -> String {
        day_of(self.local(at), self.today())
    }

    /// "Mar 1 2027", as P09 writes token expiry.
    pub fn date(&self, at: DateTime<Utc>) -> String {
        let l = self.local(at);
        format!("{} {} {}", MONTHS[l.month0() as usize], l.day(), l.year())
    }

    /// "Just now", "12 min ago", "3 hr ago", "Yesterday", "Dec 1".
    pub fn ago(&self, at: DateTime<Utc>) -> String {
        let secs = (self.now - at).num_seconds();
        let (l, t) = (self.local(at), self.today());
        if secs < 60 {
            "Just now".into()
        } else if secs < 3600 {
            format!("{} min ago", secs / 60)
        } else if l.date() == t.date() {
            format!("{} hr ago", secs / 3600)
        } else if t.date().pred_opt() == Some(l.date()) {
            "Yesterday".into()
        } else {
            day_of(l, t)
        }
    }

    /// "Today, 8:52 am", "Yesterday, 5:40 pm", "Nov 21, 5:40 pm" (P02, P09).
    pub fn when(&self, at: DateTime<Utc>) -> String {
        let (l, t) = (self.local(at), self.today());
        let hm = clock12(l);
        if l.date() == t.date() {
            format!("Today, {hm}")
        } else if t.date().pred_opt() == Some(l.date()) {
            format!("Yesterday, {hm}")
        } else {
            format!("{}, {hm}", day_of(l, t))
        }
    }

    /// "Dec 4, 9:41 am" from a row's own local time (P11).
    pub fn stamp(&self, local: NaiveDateTime) -> String {
        format!(
            "{} {}, {}",
            MONTHS[local.month0() as usize],
            local.day(),
            clock12(local)
        )
    }

    /// "Today 9:38 am", "Yesterday 4:15 pm", "Dec 2 9:38 am" from a row's local time (R07).
    pub fn call_time(&self, local: NaiveDateTime) -> String {
        let t = self.today();
        let clock = clock12(local);
        if local.date() == t.date() {
            format!("Today {clock}")
        } else if t.date().pred_opt() == Some(local.date()) {
            format!("Yesterday {clock}")
        } else {
            format!("{} {clock}", day_of(local, t))
        }
    }
}

/// "9:41 am", as C10 writes times.
fn clock12(l: NaiveDateTime) -> String {
    let (pm, h) = l.hour12();
    format!("{h}:{:02} {}", l.minute(), if pm { "pm" } else { "am" })
}

fn day_of(l: NaiveDateTime, today: NaiveDateTime) -> String {
    let m = MONTHS[l.month0() as usize];
    if l.year() == today.year() {
        format!("{m} {}", l.day())
    } else {
        format!("{m} {}, {}", l.day(), l.year())
    }
}

/// `1284` → `1,284`.
pub fn num(n: i64) -> String {
    let digits = n.unsigned_abs().to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3 + 1);
    if n < 0 {
        out.push('-');
    }
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(c);
    }
    out
}

/// "1 person", "3 people".
pub fn count(n: i64, one: &str, many: &str) -> String {
    format!("{} {}", num(n), if n == 1 { one } else { many })
}

/// "Public Works, Parks" → "Public Works and Parks" (for sentences).
pub fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// A role as the frames write it: "Editor: Public Works, Parks", or just "Reviewer".
pub fn role_label(name: &str, departments: &[String]) -> String {
    if departments.is_empty() {
        name.to_owned()
    } else {
        format!("{name}: {}", departments.join(", "))
    }
}

/// Percent-encodes a query value.
pub fn q(s: &str) -> String {
    crate::admin::gate::enc(s)
}

/// The two- or three-letter mark in an avatar: "DO".
pub fn initials(name: &str) -> String {
    let i = baseline_ui::initials(name);
    if i.is_empty() { "?".into() } else { i }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn words() {
        assert_eq!(num(1284), "1,284");
        assert_eq!(count(1, "person", "people"), "1 person");
        assert_eq!(count(2, "person", "people"), "2 people");
        assert_eq!(
            and_list(&["A".into(), "B".into(), "C".into()]),
            "A, B and C"
        );
        assert_eq!(role_label("Editor", &["Parks".into()]), "Editor: Parks");
        let now = Utc.with_ymd_and_hms(2026, 12, 4, 14, 0, 0).unwrap();
        let c = Clock::utc(now);
        assert_eq!(c.ago(now - chrono::Duration::minutes(12)), "12 min ago");
        assert_eq!(c.ago(now - chrono::Duration::hours(3)), "3 hr ago");
        assert_eq!(c.ago(now - chrono::Duration::hours(20)), "Yesterday");
        assert_eq!(c.ago(now - chrono::Duration::days(3)), "Dec 1");
        assert_eq!(c.when(now), "Today, 2:00 pm");
        assert_eq!(c.date(now), "Dec 4 2026");
        assert_eq!(c.stamp(now.naive_utc()), "Dec 4, 2:00 pm");
        assert_eq!(c.call_time(now.naive_utc()), "Today 2:00 pm");
    }
}
