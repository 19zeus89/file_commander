//! Numbers of lists and pages as they are written in different ways.

fn roman(mut n: u32) -> String {
    let digits = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut out = String::new();
    for (value, text) in digits {
        while n >= value {
            out += text;
            n -= value;
        }
    }
    out
}

/// After the last letter they are doubled: y, z, aa, bb.
fn letters(n: u32, alphabet: &str) -> String {
    let all: Vec<char> = alphabet.chars().collect();
    let (n, count) = ((n - 1) as usize, all.len());
    all[n % count].to_string().repeat(n / count + 1)
}

const LATIN: &str = "abcdefghijklmnopqrstuvwxyz";
/// The letters that are not used for numbers are left out.
const RUSSIAN: &str = "абвгдежзиклмнопрстуфхцчшщэюя";

/// Writes a number in one of the ways that Word and PowerPoint know.
pub fn write(n: i32, kind: &str) -> String {
    let n = n.clamp(-99_999, 99_999);
    let Some(positive) = u32::try_from(n).ok().filter(|n| *n > 0 && *n < 5000) else { return n.to_string() };
    match kind {
        "none" | "bullet" => String::new(),
        "lowerRoman" => roman(positive),
        "upperRoman" => roman(positive).to_uppercase(),
        "lowerLetter" => letters(positive, LATIN),
        "upperLetter" => letters(positive, LATIN).to_uppercase(),
        "russianLower" => letters(positive, RUSSIAN),
        "russianUpper" => letters(positive, RUSSIAN).to_uppercase(),
        "decimalZero" => format!("{n:02}"),
        "numberInDash" => format!("- {n} -"),
        "decimalEnclosedCircle" if n <= 20 => char::from_u32(0x245f + positive).map_or(n.to_string(), String::from),
        "ordinal" => match (n % 10, n % 100) {
            (1, m) if m != 11 => format!("{n}st"),
            (2, m) if m != 12 => format!("{n}nd"),
            (3, m) if m != 13 => format!("{n}rd"),
            _ => format!("{n}th"),
        },
        _ => n.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::write;

    #[test]
    fn numbers() {
        let all = |n| ["lowerRoman", "upperLetter", "russianLower", "decimal", "ordinal"].map(|k| write(n, k));
        assert_eq!(all(4), ["iv", "D", "г", "4", "4th"]);
        assert_eq!(all(28), ["xxviii", "BB", "я", "28", "28th"]);
        assert_eq!(all(1999)[0], "mcmxcix");
        assert_eq!((write(0, "lowerRoman"), write(-3, "upperLetter"), write(7, "decimalZero")), ("0".into(), "-3".into(), "07".into()));
        assert_eq!(write(i32::MAX, "lowerLetter"), "99999");
    }
}
