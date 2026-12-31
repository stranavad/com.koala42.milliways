//! Times, sizes, counts and errors as people say them.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::SharedString;

pub fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    let first = chars.next().map(|c| c.to_uppercase().to_string());
    first.unwrap_or_default() + chars.as_str()
}

pub fn plural(count: usize, one: &str) -> String {
    format!("{count} {one}{}", if count == 1 { "" } else { "s" })
}

/// What went wrong, with the reasons behind it.
pub fn error(error: &anyhow::Error) -> SharedString {
    capitalize(&format!("{error:#}")).into()
}

const MONTHS: [&str; 12] =
    ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/// Local date and time of the parts that are shown.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Local {
    year: i32,
    /// From 0.
    month: usize,
    day: i32,
    /// Of the year.
    year_day: i32,
    hour: i32,
    minute: i32,
}

fn local(time: SystemTime) -> Option<Local> {
    let seconds = match time.duration_since(UNIX_EPOCH) {
        Ok(after) => i64::try_from(after.as_secs()).ok()?,
        Err(before) => -i64::try_from(before.duration().as_secs()).ok()?,
    };
    let seconds = seconds as libc::time_t;
    // SAFETY: all fields of `tm` may be zero, and both pointers are valid for the call, which
    // keeps none of them.
    let parts = unsafe {
        let mut parts: libc::tm = std::mem::zeroed();
        (!libc::localtime_r(&seconds, &mut parts).is_null()).then_some(parts)?
    };
    Some(Local {
        year: parts.tm_year + 1900,
        month: usize::try_from(parts.tm_mon).ok().filter(|month| *month < 12)?,
        day: parts.tm_mday,
        year_day: parts.tm_yday,
        hour: parts.tm_hour,
        minute: parts.tm_min,
    })
}

/// `today 14:52`, `yesterday`, `Dec 20` or `Dec 20, 2024`.
pub fn date(time: SystemTime) -> String {
    let now = SystemTime::now();
    let yesterday = local(now - Duration::from_secs(24 * 60 * 60));
    match (local(time), local(now)) {
        (Some(then), Some(now)) => describe(then, now, yesterday),
        _ => String::new(),
    }
}

fn describe(then: Local, now: Local, yesterday: Option<Local>) -> String {
    let same_day = |a: Local, b: Local| (a.year, a.year_day) == (b.year, b.year_day);
    let Local { year, month, day, hour, minute, .. } = then;
    if same_day(then, now) {
        format!("today {hour:02}:{minute:02}")
    } else if yesterday.is_some_and(|yesterday| same_day(then, yesterday)) {
        "yesterday".into()
    } else if year == now.year {
        format!("{} {day}", MONTHS[month])
    } else {
        format!("{} {day}, {year}", MONTHS[month])
    }
}

/// `just now`, `2 hours ago`, `yesterday` or a date.
pub fn ago(time: SystemTime) -> String {
    let minutes = time.elapsed().unwrap_or_default().as_secs() / 60;
    let count = |n: u64, what: &str| format!("{n} {what}{} ago", if n == 1 { "" } else { "s" });
    match minutes {
        0 => "just now".into(),
        1..60 => count(minutes, "minute"),
        60..720 => count(minutes / 60, "hour"),
        _ => {
            let date = date(time);
            if date.starts_with("today") { count(minutes / 60, "hour") } else { date }
        }
    }
}

/// `40 s`, `5 min` or `2 h`.
pub fn duration(time: Duration) -> String {
    let seconds = time.as_secs().max(1);
    match seconds {
        ..60 => format!("{seconds} s"),
        60..5400 => format!("{} min", seconds.div_ceil(60)),
        _ => format!("{} h", seconds.div_ceil(3600)),
    }
}

/// `812 B`, `2.1 KB` or `90.0 MB`.
pub fn size(bytes: u64) -> String {
    let mut value = bytes as f64;
    let mut unit = 0;
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    // 999.95 would be shown as 1000.0.
    while value >= 999.95 && unit + 1 < UNITS.len() {
        value /= 1000.;
        unit += 1;
    }
    if unit == 0 { format!("{bytes} B") } else { format!("{value:.1} {}", UNITS[unit]) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn puts_errors_and_counts_into_words() {
        let e = anyhow::anyhow!("no such file").context("reading the list");
        assert_eq!(error(&e), "Reading the list: no such file");
        assert_eq!((capitalize("žluť"), capitalize("")), ("Žluť".into(), "".into()));
        assert_eq!((plural(1, "file"), plural(0, "file")), ("1 file".into(), "0 files".into()));
    }

    #[test]
    fn formats_sizes() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(999), "999 B");
        assert_eq!(size(1500), "1.5 KB");
        assert_eq!(size(999_999), "1.0 MB");
        assert_eq!(size(u64::MAX), "18446744.1 TB");
    }

    #[test]
    fn describes_days() {
        let now = Local { year: 2026, month: 0, day: 1, year_day: 0, hour: 9, minute: 5 };
        let before = Local { year: 2025, month: 11, day: 31, year_day: 364, hour: 23, minute: 59 };
        assert_eq!(describe(now, now, Some(before)), "today 09:05");
        assert_eq!(describe(before, now, Some(before)), "yesterday");
        assert_eq!(describe(before, now, None), "Dec 31, 2025");
        let march = Local { month: 2, day: 7, year_day: 65, ..now };
        assert_eq!(describe(march, now, Some(before)), "Mar 7");
        // Whatever the time zone is.
        assert!(date(SystemTime::now()).starts_with("today"));
        assert_eq!(ago(SystemTime::now()), "just now");
        assert_eq!(duration(Duration::from_secs(61)), "2 min");
    }
}
