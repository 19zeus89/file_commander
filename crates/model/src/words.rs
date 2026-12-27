//! Words and numbers of simple text formats.

/// The next word of a text and what is left after it.
pub fn word(text: &[u8]) -> Option<(&[u8], &[u8])> {
    let start = text.iter().position(|b| !b.is_ascii_whitespace())?;
    let text = &text[start..];
    let end = text.iter().position(|b| b.is_ascii_whitespace()).unwrap_or(text.len());
    Some(text.split_at(end))
}

pub struct Words<'a>(pub &'a [u8]);

impl<'a> Iterator for Words<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        let (word, left) = word(self.0)?;
        self.0 = left;
        Some(word)
    }
}

impl Words<'_> {
    pub fn number(&mut self) -> Option<f64> {
        number(self.next()?)
    }

    pub fn whole(&mut self) -> Option<i64> {
        whole(self.next()?)
    }

    pub fn three(&mut self) -> Option<[f64; 3]> {
        Some([self.number()?, self.number()?, self.number()?])
    }
}

/// Numbers with few digits, which most of them are, are read at once.
pub fn number(word: &[u8]) -> Option<f64> {
    const TENS: [f64; 19] = [
        1.0, 1e1, 1e2, 1e3, 1e4, 1e5, 1e6, 1e7, 1e8, 1e9, 1e10, 1e11, 1e12, 1e13, 1e14, 1e15, 1e16, 1e17, 1e18,
    ];
    let (minus, digits) = match word.first()? {
        b'-' => (true, &word[1..]),
        b'+' => (false, &word[1..]),
        _ => (false, word),
    };
    let (mut value, mut count, mut after) = (0u64, 0, None);
    for b in digits {
        match b {
            b'0'..=b'9' => {
                value = value.wrapping_mul(10).wrapping_add((b - b'0') as u64);
                count += (value > 0) as usize;
                after = after.map(|n| n + 1);
            }
            b'.' if after.is_none() => after = Some(0usize),
            // An exponent or something unusual.
            _ => return std::str::from_utf8(word).ok()?.parse().ok(),
        }
    }
    let after = after.unwrap_or(0);
    if digits.is_empty() || count > 15 || after > 18 {
        return std::str::from_utf8(word).ok()?.parse().ok();
    }
    let value = value as f64 / TENS[after];
    Some(if minus { -value } else { value })
}

pub fn whole(word: &[u8]) -> Option<i64> {
    let (minus, digits) = match word.first()? {
        b'-' => (true, &word[1..]),
        b'+' => (false, &word[1..]),
        _ => (false, word),
    };
    if digits.is_empty() || digits.len() > 18 {
        return None;
    }
    let value = digits.iter().try_fold(0i64, |n, b| b.is_ascii_digit().then(|| n * 10 + (b - b'0') as i64))?;
    Some(if minus { -value } else { value })
}

pub fn lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split(|b| matches!(b, b'\n' | b'\r'))
}

/// Numbers of a binary file, one after another.
pub struct Bytes<'a> {
    pub data: &'a [u8],
    pub at: usize,
}

impl<'a> Bytes<'a> {
    pub fn new(data: &'a [u8]) -> Bytes<'a> {
        Bytes { data, at: 0 }
    }

    pub fn take(&mut self, count: usize) -> Option<&'a [u8]> {
        let part = self.data.get(self.at..self.at.checked_add(count)?)?;
        self.at += count;
        Some(part)
    }

    pub fn array<const N: usize>(&mut self) -> Option<[u8; N]> {
        self.take(N)?.try_into().ok()
    }

    pub fn u8(&mut self) -> Option<u8> {
        self.array::<1>().map(|b| b[0])
    }

    pub fn u16(&mut self) -> Option<u16> {
        self.array().map(u16::from_le_bytes)
    }

    pub fn u32(&mut self) -> Option<u32> {
        self.array().map(u32::from_le_bytes)
    }

    pub fn u64(&mut self) -> Option<u64> {
        self.array().map(u64::from_le_bytes)
    }

    pub fn f32(&mut self) -> Option<f32> {
        self.array().map(f32::from_le_bytes)
    }

    pub fn three(&mut self) -> Option<[f32; 3]> {
        Some([self.f32()?, self.f32()?, self.f32()?])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        for t in ["0", "-1.5", "+12.25", "1e3", "-1.25E-2", ".5", "5.", "123456789.123456789", "0.000000000000000000001", "-0.0001"] {
            let want: f64 = t.parse().unwrap();
            assert!((number(t.as_bytes()).unwrap() - want).abs() <= want.abs() * 1e-15, "{t}");
        }
        assert!(["", "-", "abc", "1.2.3", "--1"].iter().all(|t| number(t.as_bytes()).is_none()));
        assert_eq!((whole(b"-12"), whole(b"1.5"), whole(b"")), (Some(-12), None, None));
        assert_eq!(Words(b"  a bc\t\nd ").collect::<Vec<_>>(), [&b"a"[..], b"bc", b"d"]);
    }
}
