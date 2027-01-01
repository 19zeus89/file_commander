use crate::entry::Entry;
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SortKey {
    Name,
    Ext,
    Size,
    Date,
    Attr,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sort {
    pub key: SortKey,
    pub desc: bool,
}

impl Default for Sort {
    fn default() -> Self {
        Sort { key: SortKey::Name, desc: false }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SortOptions {
    /// "file2" before "file10".
    pub natural: bool,
    pub case_sensitive: bool,
}

pub fn compare_names(a: &str, b: &str, opt: SortOptions) -> Ordering {
    let mut x = a.chars().peekable();
    let mut y = b.chars().peekable();
    loop {
        match (x.peek().copied(), y.peek().copied()) {
            (None, None) => break,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(p), Some(q)) => {
                if opt.natural && p.is_ascii_digit() && q.is_ascii_digit() {
                    let m = take_number(&mut x);
                    let n = take_number(&mut y);
                    let ord = m.len().cmp(&n.len()).then_with(|| m.cmp(&n));
                    if ord != Ordering::Equal {
                        return ord;
                    }
                    continue;
                }
                let ord = if opt.case_sensitive {
                    p.cmp(&q)
                } else {
                    p.to_lowercase().cmp(q.to_lowercase())
                };
                if ord != Ordering::Equal {
                    return ord;
                }
                x.next();
                y.next();
            }
        }
    }
    // Equal apart from case or leading zeros: keep the order stable.
    a.cmp(b)
}

/// Digits without leading zeros, so numbers of any length can be compared.
fn take_number(it: &mut std::iter::Peekable<std::str::Chars>) -> String {
    let mut s = String::new();
    while let Some(c) = it.peek().copied().filter(char::is_ascii_digit) {
        it.next();
        if !(s.is_empty() && c == '0') {
            s.push(c);
        }
    }
    s
}

/// ".." first, then directories, then files. As in the original, directories
/// are ordered by name when the key makes no sense for them.
pub fn compare(a: &Entry, b: &Entry, sort: Sort, opt: SortOptions) -> Ordering {
    let rank = |e: &Entry| match (e.is_parent(), e.is_dir()) {
        (true, _) => 0,
        (_, true) => 1,
        _ => 2,
    };
    let by_rank = rank(a).cmp(&rank(b));
    if by_rank != Ordering::Equal {
        return by_rank;
    }
    let by_name = || compare_names(&a.name, &b.name, opt);
    let ord = match sort.key {
        SortKey::Name => by_name(),
        SortKey::Ext => compare_names(a.ext(), b.ext(), opt),
        SortKey::Size => a.known_size().cmp(&b.known_size()),
        SortKey::Date => a.modified.cmp(&b.modified),
        SortKey::Attr => a.attrs.cmp(&b.attrs),
    };
    let ord = if sort.desc { ord.reverse() } else { ord };
    ord.then_with(by_name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const NAT: SortOptions = SortOptions { natural: true, case_sensitive: false };

    /// By the values and not by the texts that are shown for them.
    #[test]
    fn dates_and_sizes() {
        use crate::entry::{Entry, Kind};
        use std::time::{Duration, SystemTime};
        let day = |text: &str| crate::format::parse_date_seconds(text);
        let file = |name: &str, size, modified| Entry {
            name: name.into(),
            kind: Kind::File,
            size,
            modified,
            ..Entry::parent(name.into())
        };
        let mut list = [
            // "01.02.2027" comes before "31.12.2026" as a text, "9.0 K" after "10.0 M".
            file("new", 9 * 1024, day("2027-02-01 08:00:00")),
            file("old", 10 << 20, day("2026-12-31 21:24:00")),
            file("same minute", 9 * 1024 + 1, day("2026-12-31 21:24:00").map(|t: SystemTime| t + Duration::from_secs(1))),
            file("none", 5 << 30, None),
        ];
        let mut by = |key, desc| {
            list.sort_by(|a, b| compare(a, b, Sort { key, desc }, NAT));
            list.iter().map(|e| e.name.clone()).collect::<Vec<_>>()
        };
        assert_eq!(by(SortKey::Date, false), ["none", "old", "same minute", "new"]);
        assert_eq!(by(SortKey::Date, true), ["new", "same minute", "old", "none"]);
        assert_eq!(by(SortKey::Size, false), ["new", "same minute", "old", "none"]);
        assert_eq!(by(SortKey::Size, true), ["none", "old", "same minute", "new"]);
    }

    #[test]
    fn natural_and_case() {
        let mut v = vec!["file10", "File2", "file1", "file02", "яблоко", "Арбуз"];
        v.sort_by(|a, b| compare_names(a, b, NAT));
        assert_eq!(v, ["file1", "File2", "file02", "file10", "Арбуз", "яблоко"]);
        let plain = SortOptions { natural: false, case_sensitive: false };
        assert_eq!(compare_names("file10", "file2", plain), Ordering::Less);
        // Longer than any integer type.
        let big = "9".repeat(60);
        assert_eq!(compare_names(&big, "5", NAT), Ordering::Greater);
    }
}
