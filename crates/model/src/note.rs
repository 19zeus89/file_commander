//! Texts of drawings: short ones with a few signs written in a special way, and
//! long ones that change their look between the words.

use crate::letters::Letters;
use crate::mesh::Ink;

/// A drawing keeps signs that are not on the keyboard as `%%c` or `\U+2205`.
pub fn plain(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut left = text;
    while let Some(c) = left.chars().next() {
        if let Some(rest) = left.strip_prefix("%%") {
            let mut signs = rest.chars();
            let sign = match signs.next().map(|c| c.to_ascii_lowercase()) {
                Some('c') => Some('\u{2300}'),
                Some('d') => Some('°'),
                Some('p') => Some('±'),
                Some('%') => Some('%'),
                // Lines under and over the text begin and end here.
                Some('u' | 'o' | 'k') => None,
                Some('0'..='9') => {
                    let digits = rest.len().min(3);
                    let code = rest.get(..digits).and_then(|d| d.parse::<u8>().ok());
                    left = if code.is_some() { &rest[digits..] } else { rest };
                    out.extend(code.map(char::from));
                    continue;
                }
                _ => {
                    out.push('%');
                    left = &left[1..];
                    continue;
                }
            };
            out.extend(sign);
            left = signs.as_str();
        } else if let Some((sign, rest)) = coded(left) {
            out.push(sign);
            left = rest;
        } else {
            out.push(c);
            left = &left[c.len_utf8()..];
        }
    }
    out
}

/// A sign written by its number in Unicode.
fn coded(text: &str) -> Option<(char, &str)> {
    if let Some(rest) = text.strip_prefix("\\M+") {
        // Two bytes in one of the encodings of the East; they have Greek and
        // Cyrillic letters, too.
        let encoding = match rest.bytes().next()? {
            b'1' => encoding_rs::SHIFT_JIS,
            b'2' => encoding_rs::BIG5,
            b'3' | b'4' => encoding_rs::EUC_KR,
            b'5' => encoding_rs::GBK,
            _ => return None,
        };
        let code = u16::from_str_radix(rest.get(1..5)?, 16).ok()?;
        let sign = encoding.decode_without_bom_handling_and_without_replacement(&code.to_be_bytes())?.chars().next()?;
        return Some((sign, &rest[5..]));
    }
    let digits = text.strip_prefix("\\U+").or_else(|| text.strip_prefix("\\u+"))?;
    let sign = u32::from_str_radix(digits.get(..4)?, 16).ok().and_then(char::from_u32)?;
    Some((sign, &digits[4..]))
}

/// How a part of a text looks.
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub font: String,
    /// The height of a capital letter.
    pub height: f64,
    pub wide: f64,
    pub slant: f64,
    /// Nothing if it is the colour of the whole text.
    pub ink: Option<Ink>,
    pub under: bool,
}

/// A piece of a line that looks the same.
#[derive(Debug)]
pub struct Run {
    pub text: String,
    pub look: Look,
    /// From the beginning of the line, and its own length.
    pub x: f64,
    pub width: f64,
    /// How much higher than the line it stands.
    pub lift: f64,
}

#[derive(Debug, Default)]
pub struct Row {
    pub runs: Vec<Run>,
    pub width: f64,
    pub height: f64,
}

impl Row {
    fn put(&mut self, text: &str, look: &Look, lift: f64, letters: &mut Letters) {
        let width = letters.width(&look.font, text) * look.height * look.wide;
        self.height = self.height.max(look.height);
        match self.runs.last_mut() {
            Some(last) if last.look == *look && last.lift == lift => {
                last.text.push_str(text);
                last.width += width;
            }
            _ => self.runs.push(Run { text: text.into(), look: look.clone(), x: self.width, width, lift }),
        }
        self.width += width;
    }
}

/// Lays out a long text; lines longer than `most` are broken.
pub fn rows(text: &str, look: Look, most: f64, letters: &mut Letters, color: impl Fn(&str, bool) -> Option<Ink>) -> Vec<Row> {
    let mut rows = vec![Row { height: look.height, ..Default::default() }];
    let mut stack: Vec<Look> = Vec::new();
    let usual = look.height;
    let mut look = look;
    let mut word = String::new();
    let mut left = text;
    // Words are kept together until something else comes.
    fn end(word: &mut String, look: &Look, most: f64, rows: &mut Vec<Row>, letters: &mut Letters) {
        if word.is_empty() {
            return;
        }
        let width = letters.width(&look.font, word.trim_end()) * look.height * look.wide;
        let row = rows.last().map_or(0.0, |r| r.width);
        if most > 0.0 && row > 0.0 && row + width > most * 1.001 {
            rows.push(Row { height: look.height, ..Default::default() });
        }
        if let Some(row) = rows.last_mut() {
            row.put(word, look, 0.0, letters);
        }
        word.clear();
    }
    macro_rules! end {
        () => {
            end(&mut word, &look, most, &mut rows, letters)
        };
    }
    while let Some(c) = left.chars().next() {
        if let Some((sign, rest)) = coded(left) {
            word.push(sign);
            left = rest;
            continue;
        }
        left = &left[c.len_utf8()..];
        match c {
            '{' => {
                end!();
                stack.push(look.clone());
            }
            '}' => {
                end!();
                look = stack.pop().unwrap_or(look);
            }
            '\n' | '\r' => {}
            '^' => {
                // Signs that control a printer.
                let next = left.chars().next();
                left = &left[next.map_or(0, char::len_utf8)..];
                match next {
                    Some('I') => word.push_str("    "),
                    Some('J') => {
                        end!();
                        rows.push(Row { height: look.height, ..Default::default() });
                    }
                    Some(' ') => word.push('^'),
                    _ => {}
                }
            }
            ' ' => {
                word.push(' ');
                end!();
            }
            '\\' => {
                let Some(sign) = left.chars().next() else { break };
                left = &left[sign.len_utf8()..];
                // What follows some of the signs ends with a semicolon.
                let mut value = || {
                    let (value, rest) = left.split_once(';').unwrap_or((left, ""));
                    left = rest;
                    value
                };
                match sign {
                    'P' | 'X' | 'N' => {
                        end!();
                        rows.push(Row { height: look.height, ..Default::default() });
                    }
                    '~' => word.push('\u{a0}'),
                    '\\' | '{' | '}' => word.push(sign),
                    'L' | 'l' => {
                        end!();
                        look.under = sign == 'L';
                    }
                    'O' | 'o' | 'K' | 'k' => {}
                    'f' | 'F' => {
                        end!();
                        look.font = value().split('|').next().unwrap_or("").into();
                    }
                    'H' => {
                        end!();
                        let value = value();
                        match value.strip_suffix(['x', 'X']) {
                            Some(times) => look.height *= times.parse().unwrap_or(1.0),
                            None => look.height = value.parse().unwrap_or(look.height),
                        }
                        look.height = look.height.clamp(usual * 1e-3, usual * 1e3);
                    }
                    'W' => {
                        end!();
                        look.wide = value().trim_end_matches(['x', 'X']).parse().unwrap_or(look.wide);
                    }
                    'Q' => {
                        end!();
                        look.slant = value().parse().unwrap_or(0.0);
                    }
                    'C' | 'c' => {
                        end!();
                        look.ink = color(value(), sign == 'c');
                    }
                    'T' | 'A' | 'p' => {
                        value();
                    }
                    'S' => {
                        end!();
                        let value = value();
                        let row = rows.last_mut().expect("there is always a line");
                        fraction(value, &look, row, letters);
                    }
                    other => word.push(other),
                }
            }
            _ => word.push(c),
        }
    }
    end!();
    rows
}

/// Something above something else, as the deviations of a size.
fn fraction(text: &str, look: &Look, row: &mut Row, letters: &mut Letters) {
    let (above, below) = text.split_once(['^', '/', '#']).unwrap_or((text, ""));
    let small = Look { height: look.height * 0.7, ..look.clone() };
    let start = row.width;
    row.put(above.trim(), &small, look.height * 0.6, letters);
    let end = std::mem::replace(&mut row.width, start);
    row.put(below.trim(), &small, look.height * -0.3, letters);
    row.width = row.width.max(end);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn signs() {
        assert_eq!(plain("%%c20%%p0.1 %%uа%%u 45%%d 5%%% \\U+0416"), "\u{2300}20±0.1 а 45° 5% Ж");
        assert_eq!(plain("\\M+18452\\M+18441 \\M+5C4E3\\M+9"), "СБ 你\\M+9");
        assert_eq!((plain("100%"), plain("%%065%%%"), plain("%%")), ("100%".into(), "A%".into(), "%%".into()));
    }

    #[test]
    fn long_texts() {
        let look = Look { font: "arial".into(), height: 2.0, wide: 1.0, slant: 0.0, ink: None, under: false };
        let mut letters = Letters::default();
        let color = |v: &str, _: bool| v.parse().ok();
        let text = "{\\fTimes|b0;\\H2x;\\C1;Big} small\\Psecond \\S+0,1^-0,2; \\{x\\}\\~y";
        let all = rows(text, look.clone(), 0.0, &mut letters, color);
        let said = |r: &Row| r.runs.iter().map(|r| r.text.as_str()).collect::<Vec<_>>().join("|");
        assert_eq!((all.len(), said(&all[0]), said(&all[1])), (2, "Big| small".into(), "second |+0,1|-0,2| {x}\u{a0}y".into()));
        let big = &all[0].runs[0].look;
        assert_eq!((big.font.as_str(), big.height, big.ink, all[0].height), ("Times", 4.0, Some(1), 4.0));
        assert_eq!(all[0].runs[1].look, look);
        // Both parts of a fraction begin at the same place.
        assert_eq!(all[1].runs[1].x, all[1].runs[2].x);
        assert!(all[1].runs[1].lift > all[1].runs[2].lift);
        // Words that find no place go to the next line.
        let all = rows("one two three four", look, 12.0, &mut letters, color);
        assert!(all.len() > 1 && all.iter().all(|r| r.width < 14.0), "{all:?}");
    }
}
