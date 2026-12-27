//! Tables that are plain text: CSV and TSV. The text is kept as it is, and only
//! the beginnings of the rows are remembered; a row is taken apart when it is
//! shown, so that large files are ready soon and do not need much memory.

use crate::sheet::Shown;

/// Larger files are shown only as text.
pub const LIMIT: u64 = 256 << 20;
/// A quote that is not closed within so many bytes is only a sign.
const LONGEST: usize = 1 << 20;
/// Pixels.
const NARROWEST: f32 = 48.0;
const WIDEST: f32 = 420.0;

#[derive(Default)]
pub(crate) struct Csv {
    text: String,
    /// Where the rows begin.
    rows: Vec<u32>,
    separator: u8,
    columns: usize,
    /// The first row has the names of the columns.
    named: bool,
}

/// The end of the cell that begins at `from`: the place of the separator or of
/// the end of the line.
fn cell_end(text: &[u8], from: usize, separator: u8) -> usize {
    let stop = |b: &u8| *b == separator || *b == b'\n' || *b == b'\r';
    let plain = |from: usize| text[from..].iter().position(stop).map_or(text.len(), |n| from + n);
    if text.get(from) != Some(&b'"') {
        return plain(from);
    }
    let mut at = from + 1;
    let last = text.len().min(from + LONGEST);
    while let Some(n) = text[at..last].iter().position(|b| *b == b'"') {
        at += n + 1;
        // Two quotes mean one that belongs to the text.
        if text.get(at) != Some(&b'"') {
            return plain(at);
        }
        at += 1;
        if at >= last {
            break;
        }
    }
    // The end of a file that was cut off.
    if last == text.len() && text[from..].iter().filter(|b| **b == b'\n').count() < 2 {
        return text.len();
    }
    plain(from + 1)
}

/// The beginning of the next line.
fn next_line(text: &[u8], at: usize) -> usize {
    match text.get(at..) {
        Some([b'\r', b'\n', ..]) => at + 2,
        Some([_, ..]) => at + 1,
        _ => at,
    }
}

/// The cells of the row that begins at `from`, and where the next one begins.
fn split(text: &[u8], from: usize, separator: u8, mut each: impl FnMut(usize, usize)) -> usize {
    let mut at = from;
    loop {
        let end = cell_end(text, at, separator);
        each(at, end);
        if text.get(end) != Some(&separator) {
            return next_line(text, end);
        }
        at = end + 1;
    }
}

/// Without the quotes around it.
fn unquote(cell: &str) -> String {
    let inner = cell.strip_prefix('"').and_then(|c| {
        let c = c.trim_end();
        c.strip_suffix('"').map(|c| c.replace("\"\"", "\""))
    });
    // Every row has one line.
    let text = inner.unwrap_or_else(|| cell.to_string());
    match text.contains(['\n', '\t', '\r']) {
        true => text.replace(['\n', '\t'], " ").replace('\r', ""),
        false => text,
    }
}

/// Numbers stand at the right: `-1 234,50`, `12%`, `1.5e-3`, but no codes that
/// begin with a zero.
fn is_number(text: &str) -> bool {
    let t = text.trim();
    let t = t.strip_prefix(['-', '+', '−']).unwrap_or(t);
    let t = t.strip_suffix('%').unwrap_or(t).trim_end();
    if !t.starts_with(|c: char| c.is_ascii_digit()) || t.len() > 40 {
        return false;
    }
    let zero = t.starts_with('0') && t[1..].starts_with(|c: char| c.is_ascii_digit());
    if zero {
        return false;
    }
    if t.parse::<f64>().is_ok() {
        return true;
    }
    // Groups of three digits and one sign before the fraction.
    let (whole, part) = match t.rfind([',', '.']) {
        Some(i) => (&t[..i], &t[i + 1..]),
        None => (t, ""),
    };
    let digits = |s: &str| s.bytes().all(|b| b.is_ascii_digit());
    let mut groups = whole.split([' ', '\u{a0}', '\u{202f}', '\'', ',', '.']);
    let first = groups.next().is_some_and(|g| !g.is_empty() && digits(g));
    first && digits(part) && groups.all(|g| g.len() == 3 && digits(g))
}

/// The separator that makes the most even table of the first rows.
fn guess(text: &[u8]) -> u8 {
    let score = |separator: u8| {
        let (mut at, mut counts) = (0, Vec::new());
        while at < text.len() && counts.len() < 50 {
            let mut cells = 0;
            let next = split(text, at, separator, |_, _| cells += 1);
            // Empty lines and the last one of a part tell nothing.
            if next - at > 2 {
                counts.push(cells);
            }
            at = next;
        }
        let most = counts.iter().copied().max_by_key(|c| (counts.iter().filter(|x| *x == c).count(), *c)).unwrap_or(1);
        let same = counts.iter().filter(|c| **c == most).count();
        match most > 1 {
            // How even it is counts more than how many columns there are.
            true => (same * 100 / counts.len(), most),
            false => (0, 0),
        }
    };
    // The first one is taken if there is no difference.
    [b',', b'|', b'\t', b';'].into_iter().rev().map(|s| (score(s), s)).fold(((0, 0), b','), |a, b| if b.0 > a.0 { b } else { a }).1
}

impl Csv {
    /// `None` if the text is too long. `tabs` tells that the name of the file
    /// promises tabs between the cells.
    pub fn new(mut text: String, tabs: bool, stop: &dyn Fn() -> bool) -> Option<Csv> {
        if text.len() > u32::MAX as usize {
            return None;
        }
        let mut separator = None;
        // Excel writes and understands such a first line.
        let line = text.lines().next().unwrap_or("");
        if let Some(&[own]) = line.trim_matches('"').strip_prefix("sep=").map(str::as_bytes) {
            separator = Some(own);
            let at = next_line(text.as_bytes(), line.len());
            text.drain(..at);
        }
        let head = &text.as_bytes()[..text.floor_char_boundary(256 << 10)];
        let separator = separator.unwrap_or_else(|| match tabs && head.contains(&b'\t') {
            true => b'\t',
            false => guess(head),
        });
        let mut csv = Csv { separator, columns: 1, ..Default::default() };
        let (bytes, mut at) = (text.as_bytes(), 0);
        while at < bytes.len() {
            csv.rows.push(at as u32);
            let mut cells = 0;
            at = split(bytes, at, separator, |_, _| cells += 1);
            csv.columns = csv.columns.max(cells);
            if csv.rows.len() & 0xffff == 0 && stop() {
                return None;
            }
        }
        csv.text = text;
        // Names are no numbers, but there are some below them.
        let first = csv.row(0);
        let plain = |r: &[Shown]| !r.is_empty() && r.iter().all(|c| !c.is_number);
        let below = (1..csv.rows.len().min(20)).any(|n| !plain(&csv.row(n)));
        csv.named = csv.rows.len() > 1 && first.len() == csv.columns && plain(&first) && below;
        Some(csv)
    }

    pub fn rows(&self) -> usize {
        self.rows.len()
    }

    #[cfg(test)]
    pub fn columns(&self) -> usize {
        self.columns
    }

    /// The cells of a row that are not empty.
    pub fn row(&self, number: usize) -> Vec<Shown> {
        let Some(from) = self.rows.get(number) else { return Vec::new() };
        let (mut out, mut column) = (Vec::new(), 0);
        split(self.text.as_bytes(), *from as usize, self.separator, |a, b| {
            if a < b {
                let text = unquote(&self.text[a..b]);
                let is_number = is_number(&text);
                if !text.is_empty() {
                    out.push(Shown { column, text, bold: self.named && number == 0, is_number });
                }
            }
            column += 1;
        });
        out
    }

    /// How wide the columns have to be. The first rows and some of the others
    /// are enough to tell that.
    pub fn widths(&self) -> Vec<f32> {
        let mut widest = vec![0; self.columns];
        let step = (self.rows.len() / 500).max(1);
        for n in (0..self.rows.len().min(500)).chain((500..self.rows.len()).step_by(step)) {
            for c in self.row(n) {
                widest[c.column] = widest[c.column].max(c.text.chars().take(80).count());
            }
        }
        widest.into_iter().map(|n| (n as f32 * 7.0 + 12.0).clamp(NARROWEST, WIDEST)).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Csv {
        Csv::new(text.into(), false, &|| false).unwrap()
    }

    fn cells(csv: &Csv, n: usize) -> Vec<(usize, String)> {
        csv.row(n).into_iter().map(|c| (c.column, c.text)).collect()
    }

    fn texts(csv: &Csv, n: usize) -> Vec<String> {
        csv.row(n).into_iter().map(|c| c.text).collect()
    }

    #[test]
    fn separators_are_found() {
        for (text, separator, columns) in [
            ("a,b,c\n1,2,3\n", b',', 3),
            ("a;b\n1,5;2,5\n3,5;4,5\n", b';', 2),
            ("a\tb, c\td\n1\t2\t3\n", b'\t', 3),
            ("a|b\r\n1|2\r\n", b'|', 2),
            ("one column\nonly\n", b',', 1),
            ("\"a;b\",\"c;d\"\n\"e;f;g\",h\n", b',', 2),
            ("sep=|\na;b|c\n", b'|', 2),
        ] {
            let csv = read(text);
            assert_eq!((csv.separator as char, csv.columns()), (separator as char, columns), "{text}");
        }
        let csv = Csv::new("a,b\tc,d\n".into(), true, &|| false).unwrap();
        assert_eq!(texts(&csv, 0), ["a,b", "c,d"]);
    }

    #[test]
    fn quotes() {
        let csv = read("name,note\r\n\"Smith, J.\",\"says \"\"hi\"\"\"\r\n\"two\r\nlines\",x\r\n,\"\"\r\nlast,1");
        assert_eq!(csv.rows(), 5);
        assert_eq!(texts(&csv, 1), ["Smith, J.", "says \"hi\""]);
        assert_eq!(texts(&csv, 2), ["two lines", "x"]);
        assert_eq!(texts(&csv, 3), [""; 0]);
        assert_eq!(cells(&csv, 4), [(0, "last".into()), (1, "1".into())]);
        // A sign in the middle is no quote, and one that is never closed neither.
        let csv = read("a,5\" pipe\n\"b,2\nc,3\nd,4\n");
        assert_eq!((csv.rows(), texts(&csv, 0)), (4, vec!["a".into(), "5\" pipe".into()]));
        assert_eq!(texts(&csv, 1), ["\"b", "2"]);
    }

    #[test]
    fn rows_of_different_length() {
        let csv = read("a,b\n1,,,4\n\n5\n");
        assert_eq!((csv.rows(), csv.columns()), (4, 4));
        assert_eq!(cells(&csv, 1), [(0, "1".into()), (3, "4".into())]);
        assert_eq!((csv.row(2).len(), csv.row(3).len(), csv.row(9).len()), (0, 1, 0));
        assert_eq!((read("").rows(), read("").widths().len()), (0, 1));
    }

    #[test]
    fn numbers_and_names() {
        for n in ["1", "-2.5", "1 234,50", "12%", "1.5e-3", "0", "0.5", "1,234,567.8", "+7"] {
            assert!(is_number(n), "{n}");
        }
        for n in ["", "007", "12.05.2024", "1-2", "a1", "1a", "1,,2", "-", "inf", "+7 (495) 1"] {
            assert!(!is_number(n), "{n}");
        }
        assert!(read("name,size\na,1\n").row(0)[0].bold);
        assert!(!read("a,1\nb,2\n").row(0)[0].bold);
        assert!(!read("a,b\nc,d\n").row(0)[0].bold);
    }

    #[test]
    fn many_rows() {
        let text: String = (0..200_000).map(|n| format!("{n};text {n};{}\n", n * 2)).collect();
        let csv = read(&text);
        assert_eq!((csv.rows(), csv.columns()), (200_000, 3));
        assert_eq!(texts(&csv, 199_999), ["199999", "text 199999", "399998"]);
        assert!(csv.widths().iter().all(|w| (NARROWEST..=WIDEST).contains(w)));
    }
}
