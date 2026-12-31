use chrono::{DateTime, Local};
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

pub fn date(t: Option<SystemTime>) -> String {
    match t {
        Some(t) => DateTime::<Local>::from(t).format("%d.%m.%Y %H:%M").to_string(),
        None => String::new(),
    }
}

/// The same with seconds.
pub fn date_full(t: Option<SystemTime>) -> String {
    match t {
        Some(t) => DateTime::<Local>::from(t).format("%d.%m.%Y %H:%M:%S").to_string(),
        None => String::new(),
    }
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
