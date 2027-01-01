use crate::config::DateFormat;
use chrono::{DateTime, Local, NaiveDateTime};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

/// 1234567 -> "1 234 567" (narrow no-break groups are avoided: terminals
/// disagree about their width).
pub fn grouped(n: u64) -> String {
    let s = n.to_string();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, c) in s.chars().enumerate() {
        if i > 0 && (s.len() - i) % 3 == 0 {
            out.push(' ');
        }
        out.push(c);
    }
    out
}

pub fn human(n: u64) -> String {
    const UNITS: [&str; 5] = ["K", "M", "G", "T", "P"];
    if n < 1024 {
        return n.to_string();
    }
    let mut v = n as f64;
    let mut unit = "";
    for u in UNITS {
        v /= 1024.0;
        unit = u;
        // 1023.96 would be printed as "1024.0".
        if v < 1023.95 {
            break;
        }
    }
    format!("{v:.1} {unit}")
}

static REGIONAL: AtomicBool = AtomicBool::new(false);

/// How [`date`] and [`date_full`] write from now on.
pub fn set_dates(format: DateFormat) {
    REGIONAL.store(format == DateFormat::Regional, Ordering::Relaxed);
}

pub fn date(t: Option<SystemTime>) -> String {
    t.map_or(String::new(), |t| written(t, false))
}

/// The same with seconds.
pub fn date_full(t: Option<SystemTime>) -> String {
    t.map_or(String::new(), |t| written(t, true))
}

fn written(t: SystemTime, seconds: bool) -> String {
    let t = DateTime::<Local>::from(t).naive_local();
    let regional = REGIONAL.load(Ordering::Relaxed).then(|| regional(t, seconds, None)).flatten();
    regional.unwrap_or_else(|| fixed(t, seconds))
}

fn fixed(t: NaiveDateTime, seconds: bool) -> String {
    t.format(if seconds { "%d.%m.%Y %H:%M:%S" } else { "%d.%m.%Y %H:%M" }).to_string()
}

/// "31.12.2026 21:24:05" whatever is set: for the fields where a date is typed.
pub fn date_to_edit(t: Option<SystemTime>) -> String {
    t.map_or(String::new(), |t| fixed(DateTime::<Local>::from(t).naive_local(), true))
}

/// A long date of the kind that is shown now: what a column has to have room for.
pub fn date_sample() -> String {
    let day = |month, hour| {
        let day = chrono::NaiveDate::from_ymd_opt(2026, month, 28)?.and_hms_opt(hour, 58, 58)?;
        day.and_local_timezone(Local).earliest().map(|t| date(Some(t.into())))
    };
    let all = (1..=12).flat_map(|m| [day(m, 10), day(m, 22)]).flatten();
    all.max_by_key(|t| t.chars().count()).unwrap_or_default()
}

/// As Windows writes it for this user; `place` is another region for the tests.
#[cfg(windows)]
fn regional(t: NaiveDateTime, seconds: bool, place: Option<&str>) -> Option<String> {
    use chrono::{Datelike, Timelike};
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    use windows_sys::Win32::Globalization::{GetDateFormatEx, GetTimeFormatEx, DATE_SHORTDATE, TIME_NOSECONDS};
    let time = SYSTEMTIME {
        wYear: u16::try_from(t.year()).ok()?,
        wMonth: t.month() as u16,
        wDayOfWeek: t.weekday().num_days_from_sunday() as u16,
        wDay: t.day() as u16,
        wHour: t.hour() as u16,
        wMinute: t.minute() as u16,
        wSecond: t.second() as u16,
        wMilliseconds: 0,
    };
    let place: Option<Vec<u16>> = place.map(|p| p.encode_utf16().chain([0]).collect());
    let place = place.as_ref().map_or(std::ptr::null(), |p| p.as_ptr());
    let none = std::ptr::null();
    let flags = if seconds { 0 } else { TIME_NOSECONDS };
    let mut buf = [0u16; 128];
    let size = buf.len() as i32;
    let mut out = String::new();
    for part in 0..2 {
        // SAFETY: the buffer is as long as it is said, and the texts end with a zero.
        let n = unsafe {
            match part {
                0 => GetDateFormatEx(place, DATE_SHORTDATE, &time, none, buf.as_mut_ptr(), size, none),
                _ => GetTimeFormatEx(place, flags, &time, none, buf.as_mut_ptr(), size),
            }
        };
        let text = String::from_utf16_lossy(buf.get(..usize::try_from(n - 1).ok()?)?);
        if part == 1 {
            out.push(' ');
        }
        // Special spaces look bad in a terminal, and nobody can see the other marks.
        out.extend(text.chars().filter(|c| !matches!(c, '\u{200e}' | '\u{200f}')).map(|c| match c {
            '\u{a0}' | '\u{202f}' => ' ',
            c => c,
        }));
    }
    Some(out)
}

/// As it is usual in the language of the program.
#[cfg(not(windows))]
fn regional(t: NaiveDateTime, seconds: bool, _: Option<&str>) -> Option<String> {
    let day = match crate::i18n::formats() {
        Some(f) if !f.date.is_empty() => f.date.replace("dd", "%d").replace("mm", "%m").replace("yyyy", "%Y"),
        _ => "%m/%d/%Y".into(),
    };
    Some(t.format(&format!("{day} {}", if seconds { "%H:%M:%S" } else { "%H:%M" })).to_string())
}

/// The end of a long path is what tells the most.
pub fn short_path(path: &str, max: usize) -> String {
    let n = path.chars().count();
    if n <= max {
        return path.into();
    }
    std::iter::once('…').chain(path.chars().skip(n + 1 - max.max(1))).collect()
}

pub fn date_seconds(t: Option<SystemTime>) -> String {
    match t {
        Some(t) => DateTime::<Local>::from(t).format("%Y-%m-%d %H:%M:%S").to_string(),
        None => String::new(),
    }
}

pub fn parse_date_seconds(s: &str) -> Option<SystemTime> {
    use chrono::TimeZone;
    let s = s.trim();
    let naive = chrono::NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S")
        .or_else(|_| chrono::NaiveDateTime::parse_from_str(&format!("{s}:00"), "%Y-%m-%d %H:%M:%S"))
        .ok()
        // As it is written in the panels, and without a time.
        .or_else(|| crate::search::parse_date(s).ok().map(|d| d.0))?;
    Local.from_local_datetime(&naive).earliest().map(SystemTime::from)
}

pub fn duration(d: Duration) -> String {
    let s = d.as_secs();
    if s >= 3600 {
        format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
    } else {
        format!("{}:{:02}", s / 60, s % 60)
    }
}

/// `rwxr-xr-x` for files of Unix, `r--s` for those of Windows.
pub fn attrs(a: u32) -> String {
    if !cfg!(windows) || a & crate::fs::UNIX_MODE != 0 {
        return mode(a);
    }
    [(0x1, 'r'), (0x20, 'a'), (0x2, 'h'), (0x4, 's')]
        .iter()
        .map(|(bit, c)| if a & bit != 0 { *c } else { '-' })
        .collect()
}

fn mode(a: u32) -> String {
    let ty = match a & 0o170000 {
        0o040000 => 'd',
        0o120000 => 'l',
        _ => '-',
    };
    let mut s = String::from(ty);
    for i in (0..9).rev() {
        s.push(if a & (1 << i) != 0 { ['x', 'w', 'r'][i % 3] } else { '-' });
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(grouped(0), "0");
        assert_eq!(grouped(1234567), "1 234 567");
        assert_eq!(human(1023), "1023");
        assert_eq!(human(1024), "1.0 K");
        assert_eq!(human(1024 * 1024 - 1), "1.0 M");
        assert_eq!(human(u64::MAX), "16384.0 P");
    }

    #[test]
    fn paths_are_cut_at_the_beginning() {
        assert_eq!(short_path("C:\\work", 10), "C:\\work");
        assert_eq!(short_path("C:\\work\\here", 6), "…\\here");
    }

    #[cfg(windows)]
    #[test]
    fn dates_of_other_regions() {
        let t = chrono::NaiveDate::from_ymd_opt(2026, 12, 31).unwrap().and_hms_opt(21, 24, 5).unwrap();
        let of = |place, seconds| regional(t, seconds, Some(place)).unwrap();
        assert_eq!(of("en-US", false), "12/31/2026 9:24 PM");
        assert_eq!(of("en-US", true), "12/31/2026 9:24:05 PM");
        assert_eq!(of("de-DE", false), "31.12.2026 21:24");
        assert_eq!(of("sv-SE", false), "2026-12-31 21:24");
        assert!(regional(t, false, None).unwrap().contains("24"));
        assert_eq!(fixed(t, false), "31.12.2026 21:24");
    }

    #[test]
    fn dates_round_trip() {
        let t = parse_date_seconds("2024-05-06 07:08:09").unwrap();
        assert_eq!(date_seconds(Some(t)), "2024-05-06 07:08:09");
        assert_eq!(date_full(Some(t)), "06.05.2024 07:08:09");
        assert_eq!(parse_date_seconds("06.05.2024 07:08:09"), Some(t));
        assert_eq!(parse_date_seconds("06.05.2024"), parse_date_seconds("2024-05-06"));
        assert!(parse_date_seconds("2024-05-06").is_some());
        assert!(parse_date_seconds("nonsense").is_none());
    }
}
