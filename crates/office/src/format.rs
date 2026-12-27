//! Numbers and dates as Excel writes them.

use crate::draw::Color;
use std::sync::atomic::{AtomicBool, Ordering};

/// Numbers have a comma and months have Russian names.
static RUSSIAN: AtomicBool = AtomicBool::new(false);

/// The language of the program is that of the numbers and dates, too, as far as
/// a format does not name another one.
pub fn set_language(language: &str) {
    RUSSIAN.store(language.starts_with("ru"), Ordering::Relaxed);
}

pub fn is_russian() -> bool {
    RUSSIAN.load(Ordering::Relaxed)
}

const MONTHS: [[&str; 12]; 3] = [
    [
        "January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November",
        "December",
    ],
    [
        "Январь", "Февраль", "Март", "Апрель", "Май", "Июнь", "Июль", "Август", "Сентябрь", "Октябрь", "Ноябрь",
        "Декабрь",
    ],
    // After the number of a day.
    [
        "января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа", "сентября", "октября", "ноября",
        "декабря",
    ],
];
const DAYS: [[&str; 7]; 2] = [
    ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"],
    ["воскресенье", "понедельник", "вторник", "среда", "четверг", "пятница", "суббота"],
];
const SHORT_DAYS: [&str; 7] = ["Вс", "Пн", "Вт", "Ср", "Чт", "Пт", "Сб"];

/// The formats that have only a number in the file.
pub fn built_in(id: u32) -> &'static str {
    let russian = is_russian();
    match id {
        1 => "0",
        2 => "0.00",
        3 => "#,##0",
        4 => "#,##0.00",
        5 | 6 => "#,##0",
        7 | 8 => "#,##0.00",
        9 => "0%",
        10 => "0.00%",
        11 => "0.00E+00",
        12 => "# ?/?",
        13 => "# ??/??",
        14 => if russian { "dd.mm.yyyy" } else { "m/d/yyyy" },
        15 => if russian { "dd.mmm.yy" } else { "d-mmm-yy" },
        16 => if russian { "dd.mmm" } else { "d-mmm" },
        17 => if russian { "mmm.yy" } else { "mmm-yy" },
        18 => "h:mm AM/PM",
        19 => "h:mm:ss AM/PM",
        20 => "h:mm",
        21 => "h:mm:ss",
        22 => if russian { "dd.mm.yyyy h:mm" } else { "m/d/yyyy h:mm" },
        27..=36 | 50..=58 => "dd.mm.yyyy",
        37 | 38 => "#,##0;-#,##0",
        39 | 40 => "#,##0.00;-#,##0.00",
        41 | 42 => "#,##0;-#,##0;\"-\"",
        43 | 44 => "#,##0.00;-#,##0.00;\"-\"??",
        45 => "mm:ss",
        46 => "[h]:mm:ss",
        47 => "mm:ss.0",
        48 => "##0.0E+0",
        49 => "@",
        _ => "General",
    }
}

#[derive(Clone, Debug, PartialEq)]
enum Token {
    Text(String),
    /// `0`, `#` or `?`.
    Digit(char),
    Point,
    Comma,
    Percent,
    /// With the sign that is always written.
    Exponent(bool),
    Slash,
    /// Letters of a date, as `yyyy`.
    Date(char, usize),
    /// Hours, minutes or seconds that are more than a day.
    Elapsed(char, usize),
    /// AM/PM or A/P.
    Half(bool),
    At,
    General,
}

#[derive(Default, Debug)]
struct Section {
    tokens: Vec<Token>,
    color: Option<Color>,
    condition: Option<(String, f64)>,
    language: Option<u32>,
}

fn colour(name: &str) -> Option<Color> {
    let v = match name.to_ascii_lowercase().as_str() {
        "black" | "чёрный" | "черный" => 0x000000,
        "blue" | "синий" => 0x0000ff,
        "cyan" | "голубой" => 0x00ffff,
        "green" | "зелёный" | "зеленый" => 0x00a000,
        "magenta" | "фиолетовый" => 0xff00ff,
        "red" | "красный" => 0xff0000,
        "white" | "белый" => 0xffffff,
        "yellow" | "жёлтый" | "желтый" => 0xe0c000,
        n if n.starts_with("color") => 0x000000,
        _ => return None,
    };
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8, 255])
}

/// Divides a format into its sections and those into tokens.
fn parse(format: &str) -> Vec<Section> {
    let mut out = vec![Section::default()];
    let chars: Vec<char> = format.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        let section = out.last_mut().unwrap();
        let run = chars[i..].iter().take_while(|d| d.eq_ignore_ascii_case(&c)).count();
        let rest: String = chars[i..].iter().take(7).collect::<String>().to_ascii_lowercase();
        let mut long = 1;
        match c {
            ';' => out.push(Section::default()),
            '"' => {
                let text: String = chars[i + 1..].iter().take_while(|c| **c != '"').collect();
                long = text.chars().count() + 2;
                section.tokens.push(Token::Text(text));
            }
            '\\' => {
                section.tokens.extend(chars.get(i + 1).map(|c| Token::Text(c.to_string())));
                long = 2;
            }
            '_' => {
                section.tokens.push(Token::Text(" ".into()));
                long = 2;
            }
            '*' => long = 2,
            '[' => {
                let text: String = chars[i + 1..].iter().take_while(|c| **c != ']').collect();
                long = text.chars().count() + 2;
                let first = text.chars().next().unwrap_or(' ').to_ascii_lowercase();
                if let Some(rest) = text.strip_prefix('$') {
                    let (sign, code) = rest.split_once('-').unwrap_or((rest, ""));
                    section.language = u32::from_str_radix(code, 16).ok().map(|c| c & 0xffff).or(section.language);
                    if !sign.is_empty() {
                        section.tokens.push(Token::Text(sign.into()));
                    }
                } else if matches!(first, 'h' | 'm' | 's') && text.chars().all(|c| c.eq_ignore_ascii_case(&first)) {
                    section.tokens.push(Token::Elapsed(first, text.len()));
                } else if matches!(first, '<' | '>' | '=') {
                    let end = text.find(|c: char| !matches!(c, '<' | '>' | '=')).unwrap_or(text.len());
                    section.condition = text[end..].trim().parse().ok().map(|v| (text[..end].to_string(), v));
                } else {
                    section.color = colour(&text).or(section.color);
                }
            }
            '0' | '#' | '?' => section.tokens.push(Token::Digit(c)),
            '.' => section.tokens.push(Token::Point),
            ',' => section.tokens.push(Token::Comma),
            '%' => section.tokens.push(Token::Percent),
            '@' => section.tokens.push(Token::At),
            '/' => section.tokens.push(Token::Slash),
            'E' | 'e' if matches!(chars.get(i + 1), Some('+' | '-')) => {
                section.tokens.push(Token::Exponent(chars[i + 1] == '+'));
                long = 2;
            }
            _ if rest.starts_with("general") => {
                section.tokens.push(Token::General);
                long = 7;
            }
            _ if rest.starts_with("am/pm") => {
                section.tokens.push(Token::Half(true));
                long = 5;
            }
            _ if rest.starts_with("a/p") => {
                section.tokens.push(Token::Half(false));
                long = 3;
            }
            'y' | 'm' | 'd' | 'h' | 's' | 'Y' | 'M' | 'D' | 'H' | 'S' => {
                section.tokens.push(Token::Date(c.to_ascii_lowercase(), run));
                long = run;
            }
            _ => section.tokens.push(Token::Text(c.to_string())),
        }
        i += long;
    }
    out
}

fn is_date(tokens: &[Token]) -> bool {
    tokens.iter().any(|t| matches!(t, Token::Date(..) | Token::Elapsed(..) | Token::Half(_)))
}

fn point() -> char {
    if is_russian() { ',' } else { '.' }
}

fn between() -> char {
    if is_russian() { '\u{a0}' } else { ',' }
}

/// A number with as many digits as are needed.
pub fn general(v: f64) -> String {
    let size = v.abs();
    if !v.is_finite() {
        return "#NUM!".into();
    }
    if size != 0.0 && !(1e-9..1e11).contains(&size) {
        let text = format!("{v:.5e}");
        let (mantissa, power) = text.split_once('e').unwrap_or((&text, "0"));
        let mantissa = if mantissa.contains('.') { mantissa.trim_end_matches('0').trim_end_matches('.') } else { mantissa };
        let power: i32 = power.parse().unwrap_or(0);
        let sign = if power < 0 { '-' } else { '+' };
        return format!("{}E{sign}{:02}", mantissa.replace('.', &point().to_string()), power.abs());
    }
    let before = if size < 1.0 { 1 } else { size.log10().floor() as i32 + 1 };
    let mut text = format!("{v:.*}", (10 - before).max(0) as usize);
    if text.contains('.') {
        text.truncate(text.trim_end_matches('0').trim_end_matches('.').len());
    }
    if text == "-0" { "0".into() } else { text.replace('.', &point().to_string()) }
}

/// Year, month, day and the day of the week of the number of a day.
fn date(serial: i64, from_1904: bool) -> (i64, u32, u32, usize) {
    let serial = if from_1904 { serial + 1462 } else { serial };
    let week = (serial - 1).rem_euclid(7) as usize;
    // Excel believes that there was a 29th of February in 1900.
    if serial == 60 {
        return (1900, 2, 29, week);
    }
    if serial == 0 {
        return (1900, 1, 0, 6);
    }
    let days = if serial > 60 { serial - 25569 } else { serial - 25568 };
    // Days since 1970, see "chrono-Compatible Low-Level Date Algorithms".
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + (month <= 2) as i64, month as u32, (doy - (153 * mp + 2) / 5 + 1) as u32, week)
}

fn write_date(v: f64, section: &Section, from_1904: bool) -> String {
    let russian = match section.language {
        Some(0x419) => true,
        Some(0x409 | 0x809) => false,
        _ => is_russian(),
    };
    let tokens = &section.tokens;
    // Parts of a second are written only if there is a place for them.
    let fraction = tokens.iter().skip_while(|t| **t != Token::Point).skip(1).take_while(|t| matches!(t, Token::Digit(_))).count();
    let unit = 10f64.powi(fraction.min(3) as i32);
    let ticks = (v * 86400.0 * unit).round();
    let day = (ticks / (86400.0 * unit)).floor();
    let seconds = (ticks - day * 86400.0 * unit) / unit;
    let (hour, minute) = ((seconds / 3600.0).floor() as u32, (seconds / 60.0).floor() as u32 % 60);
    let second = seconds.floor() as u32 % 60;
    let (year, month, number, week) = date(day as i64, from_1904);
    let half = tokens.iter().any(|t| matches!(t, Token::Half(_)));
    let pad = |v: i64, long: usize| if long > 1 { format!("{v:02}") } else { v.to_string() };
    let mut out = String::new();
    let mut last = ' ';
    let mut digits = 0;
    for (i, t) in tokens.iter().enumerate() {
        match t {
            Token::Date('m', long) => {
                let next = tokens[i + 1..].iter().find_map(|t| match t {
                    Token::Date(c, _) | Token::Elapsed(c, _) => Some(*c),
                    _ => None,
                });
                if last == 'h' || next == Some('s') {
                    out += &pad(minute as i64, *long);
                    last = 'n';
                    continue;
                }
                let days = tokens.iter().any(|t| matches!(t, Token::Date('d', 1 | 2)));
                let names = &MONTHS[if russian { 1 + days as usize } else { 0 }];
                let name = names[(month as usize - 1) % 12];
                match long {
                    1 | 2 => out += &pad(month as i64, *long),
                    3 if russian => out.extend(name.to_lowercase().chars().take(3)),
                    3 => out.extend(name.chars().take(3)),
                    5 => out.extend(name.chars().take(1)),
                    _ => out += name,
                }
                last = 'm';
            }
            Token::Date(c, long) => {
                match c {
                    'y' if *long <= 2 => out += &format!("{:02}", year.rem_euclid(100)),
                    'y' => out += &year.to_string(),
                    'd' if *long <= 2 => out += &pad(number as i64, *long),
                    'd' if *long == 3 => match russian {
                        true => out += SHORT_DAYS[week],
                        false => out.extend(DAYS[0][week].chars().take(3)),
                    },
                    'd' => out += DAYS[russian as usize][week],
                    'h' => {
                        let h = if half { (hour + 11) % 12 + 1 } else { hour };
                        out += &pad(h as i64, *long);
                    }
                    _ => out += &pad(second as i64, *long),
                }
                last = *c;
            }
            Token::Elapsed(c, long) => {
                let whole = day * 86400.0 + seconds;
                let n = match c {
                    'h' => whole / 3600.0,
                    'm' => whole / 60.0,
                    _ => whole,
                };
                out += &format!("{:0long$}", n.floor() as i64);
                last = *c;
            }
            Token::Half(long) => {
                let text = if hour < 12 { "AM" } else { "PM" };
                out += if *long { text } else { &text[..1] };
            }
            Token::Point if fraction > 0 => out.push(point()),
            Token::Point => out.push('.'),
            Token::Digit(_) => {
                digits += 1;
                let part = (seconds.fract() * 1000.0).round() as u32 % 1000;
                out.extend(format!("{part:03}").chars().nth(digits - 1));
            }
            Token::Slash => out.push('/'),
            Token::Comma => out.push(','),
            Token::Text(t) => out += t,
            _ => {}
        }
    }
    out
}

/// The best fraction with a denominator that is not larger than `most`.
fn fraction(v: f64, most: u64) -> (u64, u64) {
    let mut best = (v.round() as u64, 1, (v - v.round()).abs());
    for d in 2..=most {
        let n = (v * d as f64).round();
        let off = (v - n / d as f64).abs();
        if off < best.2 - 1e-12 {
            best = (n as u64, d, off);
        }
    }
    (best.0, best.1)
}

/// Writes a number that is not negative.
fn write_number(mut v: f64, tokens: &[Token]) -> String {
    let digit = |t: &Token| matches!(t, Token::Digit(_));
    let Some(last) = tokens.iter().rposition(digit) else {
        // There is only text, or the number is written as it is.
        let part = |t: &Token| match t {
            Token::Text(t) => t.clone(),
            Token::General | Token::At => general(v),
            Token::Percent => "%".into(),
            Token::Comma => ",".into(),
            Token::Point => ".".into(),
            Token::Slash => "/".into(),
            _ => String::new(),
        };
        return tokens.iter().map(part).collect();
    };
    v *= 100f64.powi(tokens.iter().filter(|t| **t == Token::Percent).count() as i32);
    if let Some(slash) = tokens.iter().position(|t| *t == Token::Slash).filter(|s| *s < last) {
        return write_fraction(v, tokens, slash);
    }
    let point_at = tokens.iter().position(|t| *t == Token::Point);
    let exponent = tokens.iter().position(|t| matches!(t, Token::Exponent(_)));
    let end = exponent.unwrap_or(tokens.len());
    let whole_end = point_at.unwrap_or(end).min(end);
    let first = tokens.iter().position(digit).unwrap_or(0);
    let last_whole = tokens[..whole_end].iter().rposition(digit);
    // Commas between digits divide thousands, those after the last one make
    // the number smaller.
    let grouped = last_whole.is_some_and(|l| tokens[first.min(l)..l].contains(&Token::Comma));
    let after = last_whole.map_or(0, |l| tokens[l..whole_end].iter().filter(|t| **t == Token::Comma).count());
    let behind = if point_at.is_some() { tokens[last..end.max(last)].iter().filter(|t| **t == Token::Comma).count() } else { 0 };
    v /= 1000f64.powi((after + behind) as i32);
    let decimals = tokens[whole_end..end].iter().filter(|t| digit(t)).count();
    let places = tokens[..whole_end].iter().filter(|t| digit(t)).count();
    let mut power = 0;
    if exponent.is_some() && v != 0.0 {
        power = v.log10().floor() as i32;
        let places = places.max(1) as i32;
        power = if places > 1 { power.div_euclid(places) * places } else { power };
        v /= 10f64.powi(power);
        // 9.999 may become 10.00.
        if format!("{v:.decimals$}").parse::<f64>().is_ok_and(|r| r >= 10f64.powi(places)) {
            power += places;
            v /= 10f64.powi(places);
        }
    }
    // What is a half for people may be a little less in the memory.
    let text = format!("{:.*}", decimals, v + v.abs() * 1e-15);
    let (whole, part) = text.split_once('.').unwrap_or((&text, ""));
    let whole = if whole == "0" { "" } else { whole };

    // The digits before the point are placed from the right.
    let mut rest: Vec<char> = whole.chars().collect();
    let mut out: Vec<char> = Vec::new();
    let mut count = 0;
    let push = |c: char, out: &mut Vec<char>, count: &mut usize| {
        if grouped && *count > 0 && *count % 3 == 0 && c != ' ' {
            out.push(between());
        }
        out.push(c);
        *count += 1;
    };
    for i in (0..whole_end).rev() {
        match &tokens[i] {
            Token::Digit(kind) => {
                match (rest.pop(), kind) {
                    (Some(c), _) => push(c, &mut out, &mut count),
                    (None, '0') => push('0', &mut out, &mut count),
                    (None, '?') => push(' ', &mut out, &mut count),
                    _ => {}
                }
                if i == first {
                    while let Some(c) = rest.pop() {
                        push(c, &mut out, &mut count);
                    }
                }
            }
            Token::Text(t) => out.extend(t.chars().rev()),
            Token::Percent => out.push('%'),
            Token::Comma if i < first || last_whole.is_none() => out.push(','),
            _ => {}
        }
    }
    // Without any place before the point the digits are still there.
    let mut out: String = rest.into_iter().chain(out.into_iter().rev()).collect();
    let mut part = part.chars();
    let mut left = decimals;
    for t in &tokens[whole_end..end] {
        match t {
            Token::Point => out.push(point()),
            Token::Digit(kind) => {
                left -= 1;
                let c = part.next().unwrap_or('0');
                let zeros = c == '0' && part.clone().take(left).all(|c| c == '0');
                match kind {
                    '#' if zeros => {}
                    '?' if zeros => out.push(' '),
                    _ => out.push(c),
                }
            }
            Token::Text(t) => out += t,
            Token::Percent => out.push('%'),
            _ => {}
        }
    }
    if let Some(at) = exponent {
        let always = tokens[at] == Token::Exponent(true);
        out += if power < 0 { "E-" } else if always { "E+" } else { "E" };
        let places = tokens[at..].iter().filter(|t| digit(t)).count();
        out += &format!("{:0places$}", power.abs());
        out.extend(tokens[at..].iter().filter_map(|t| if let Token::Text(t) = t { Some(t.as_str()) } else { None }));
    }
    out
}

fn write_fraction(v: f64, tokens: &[Token], slash: usize) -> String {
    let digit = |t: &Token| matches!(t, Token::Digit(_));
    // The digits of the numerator stand directly before the line.
    let upper = tokens[..slash].iter().rposition(|t| !digit(t)).map_or(0, |i| i + 1);
    let mixed = tokens[..upper].iter().any(digit);
    let lower: String = tokens[slash + 1..]
        .iter()
        .map_while(|t| match t {
            Token::Digit(c) => Some(c.to_string()),
            Token::Text(t) if t.chars().all(|c| c.is_ascii_digit()) => Some(t.clone()),
            _ => None,
        })
        .collect();
    let (whole, part) = if mixed { (v.floor(), v.fract()) } else { (0.0, v) };
    let fixed = lower.parse::<u64>().ok().filter(|d| *d > 0);
    let most = 10u64.pow(lower.len().clamp(1, 3) as u32) - 1;
    let (mut n, d) = match fixed {
        Some(d) => ((part * d as f64).round() as u64, d),
        None => fraction(part, most),
    };
    let mut whole = whole as u64;
    if mixed && n == d {
        (whole, n) = (whole + 1, 0);
    }
    match (mixed, n) {
        (true, 0) => whole.to_string(),
        (true, _) if whole == 0 => format!("{n}/{d}"),
        (true, _) => format!("{whole} {n}/{d}"),
        _ => format!("{n}/{d}"),
    }
}

/// Writes a number by a format, with the colour that it asks for.
pub fn number(v: f64, format: &str, from_1904: bool) -> (String, Option<Color>) {
    if format.is_empty() || format.eq_ignore_ascii_case("general") {
        return (general(v), None);
    }
    let sections = parse(format);
    let numeric = sections.len().min(3);
    let holds = |s: &Section| {
        let Some((sign, than)) = &s.condition else { return true };
        match sign.as_str() {
            "<" => v < *than,
            ">" => v > *than,
            "<=" => v <= *than,
            ">=" => v >= *than,
            "<>" => v != *than,
            _ => v == *than,
        }
    };
    let conditions = sections[..numeric].iter().any(|s| s.condition.is_some());
    let place = match numeric {
        _ if conditions => sections[..numeric].iter().position(holds).unwrap_or(numeric - 1),
        2 if v < 0.0 => 1,
        3 if v < 0.0 => 1,
        3 if v == 0.0 => 2,
        _ => 0,
    };
    let section = &sections[place];
    if is_date(&section.tokens) {
        // There are no dates before the first one.
        let text = if v < 0.0 || v > 2_958_466.0 { "#######".into() } else { write_date(v, section, from_1904) };
        return (text, section.color);
    }
    if section.tokens.is_empty() {
        return (if sections.len() == 1 { general(v) } else { String::new() }, section.color);
    }
    // The section for negative numbers writes the sign itself.
    let own = place > 0 && !conditions || conditions && place > 0 && section.condition.is_none();
    let text = write_number(v.abs(), &section.tokens);
    let nothing = !text.chars().any(|c| c.is_ascii_digit() && c != '0');
    let sign = if v < 0.0 && !own && !nothing { "-" } else { "" };
    (format!("{sign}{text}"), section.color)
}

/// Writes a text by a format.
pub fn text(value: &str, format: &str) -> String {
    let sections = parse(format);
    let section = match sections.len() {
        4.. => &sections[3],
        1 if sections[0].tokens.contains(&Token::At) => &sections[0],
        _ => return value.into(),
    };
    let part = |t: &Token| match t {
        Token::At | Token::General => value.to_string(),
        Token::Text(t) => t.clone(),
        _ => String::new(),
    };
    section.tokens.iter().map(part).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(cases: &[(f64, &str, &str)]) {
        for (v, format, right) in cases {
            assert_eq!(number(*v, format, false).0, *right, "{v} {format}");
        }
    }

    #[test]
    fn numbers() {
        all(&[
            (1234.5, "General", "1234.5"),
            (0.1 + 0.2, "General", "0.3"),
            (1e15, "General", "1E+15"),
            (-0.00000000012, "General", "-1.2E-10"),
            (1234567.891, "#,##0.00", "1,234,567.89"),
            (0.5, "#,##0", "1"),
            (0.0, "#,##0", "0"),
            (0.0, "#,###", ""),
            (0.256, "0%", "26%"),
            (0.0125, "0.00%", "1.25%"),
            (1.005, "0.00", "1.01"),
            (-5.0, "0.00", "-5.00"),
            (-5.0, "0.0;(0.0)", "(5.0)"),
            (0.0, "0;-0;\"none\"", "none"),
            (1234567.0, "#,##0,", "1,235"),
            (12345.678, "0.00E+00", "1.23E+04"),
            (0.00012, "0.0E-0", "1.2E-4"),
            (1.5, "0.##", "1.5"),
            (3.0, "0.##", "3."),
            (79261234567.0, "0 (000) 000-00-00", "7 (926) 123-45-67"),
            (42.0, "\"No. \"0", "No. 42"),
            (1500.0, "#,##0.00\\ [$₽-419]", "1,500.00 ₽"),
            (3.0, "000", "003"),
            (2.25, "# ?/?", "2 1/4"),
            (0.5, "# ??/??", "1/2"),
            (5.0, "[>=10]0.0;0.00", "5.00"),
            (-0.001, "0.0", "0.0"),
        ]);
        assert_eq!(number(-1.0, "0;[Red]-0", false), ("-1".into(), Some([255, 0, 0, 255])));
    }

    #[test]
    fn dates() {
        all(&[
            (45658.0, "yyyy-mm-dd", "2025-01-01"),
            (45658.0, "dddd, mmmm d", "Wednesday, January 1"),
            (45658.75, "d/m/yy h:mm", "1/1/25 18:00"),
            (45658.75, "h:mm AM/PM", "6:00 PM"),
            (0.5, "h:mm:ss", "12:00:00"),
            (1.5, "[h]:mm", "36:00"),
            (60.0, "d.m.yyyy", "29.2.1900"),
            (1.0, "d.m.yyyy", "1.1.1900"),
            (0.000011574, "mm:ss.0", "00:01.0"),
            (45658.0, "[$-419]d mmmm yyyy", "1 января 2025"),
            (45658.0, "[$-419]mmmm yyyy;@", "Январь 2025"),
            (-1.0, "d.m.yyyy", "#######"),
        ]);
        assert_eq!(number(0.0, "yyyy", true).0, "1904");
    }

    #[test]
    fn texts() {
        assert_eq!(text("a", "0;0;0;\"<\"@\">\""), "<a>");
        assert_eq!((text("a", "@"), text("a", "0.00")), ("a".into(), "a".into()));
    }

    #[test]
    fn nothing_breaks() {
        for format in ["", ";", ";;;", "[", "\"", "\\", "_", "*", "[$", "0.0.0", "/", "E+", "0E+", "?/", "[h", ",,,", "0,.0", "mmmmmmmm"] {
            for v in [0.0, -1.5, 1e300, f64::NAN, f64::INFINITY, 45000.5] {
                number(v, format, false);
                text("x", format);
            }
        }
    }
}
