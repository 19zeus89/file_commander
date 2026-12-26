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
