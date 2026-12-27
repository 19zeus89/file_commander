//! The way STEP files are written: numbered records with a name and values.
//! Only the places of the records are noted at first; most of them are read
//! when they are needed, and many are never needed.

use crate::mesh::Quick;
use crate::words::number;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq)]
pub enum Value<'a> {
    Ref(u64),
    Number(f64),
    Text(&'a [u8]),
    /// One of several words, without its dots.
    Word(&'a [u8]),
    List(Vec<Value<'a>>),
    /// A value with the name of its type.
    Typed(&'a [u8], Vec<Value<'a>>),
    /// Left out, or known from somewhere else.
    Nothing,
}

impl<'a> Value<'a> {
    pub fn id(&self) -> Option<u64> {
        match self {
            Value::Ref(id) => Some(*id),
            _ => None,
        }
    }

    pub fn number(&self) -> Option<f64> {
        match self {
            Value::Number(n) => Some(*n),
            Value::Typed(_, list) => list.first()?.number(),
            _ => None,
        }
    }

    pub fn list(&self) -> &[Value<'a>] {
        match self {
            Value::List(list) => list,
            _ => &[],
        }
    }

    pub fn ids(&self) -> impl Iterator<Item = u64> + use<'_, 'a> {
        self.list().iter().filter_map(Value::id)
    }

    pub fn numbers(&self) -> Vec<f64> {
        self.list().iter().filter_map(Value::number).collect()
    }

    /// Everything is true that is not said to be false.
    pub fn is_true(&self) -> bool {
        *self != Value::Word(b"F")
    }
}

/// A record; those that are several things at once have several parts.
#[derive(Debug, Default)]
pub struct Entity<'a> {
    pub parts: Vec<(&'a [u8], Vec<Value<'a>>)>,
}

impl<'a> Entity<'a> {
    pub fn name(&self) -> &'a [u8] {
        self.parts.first().map_or(b"", |p| p.0)
    }

    pub fn part(&self, name: &str) -> Option<&[Value<'a>]> {
        self.parts.iter().find(|p| p.0 == name.as_bytes()).map(|p| &p.1[..])
    }

    /// The values of a record that is only one thing.
    pub fn values(&self) -> &[Value<'a>] {
        self.parts.first().map_or(&[], |p| &p.1)
    }
}

pub struct File<'a> {
    data: &'a [u8],
    places: HashMap<u64, usize, Quick>,
    names: HashMap<&'a [u8], Vec<u64>>,
}

fn is_name(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// Reads one value after another.
struct Reader<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    fn skip(&mut self) -> Option<u8> {
        loop {
            match self.data.get(self.at)? {
                b if b.is_ascii_whitespace() => self.at += 1,
                b'/' if self.data.get(self.at + 1) == Some(&b'*') => {
                    let rest = &self.data[self.at + 2..];
                    self.at += 4 + rest.windows(2).position(|w| w == b"*/")?;
                }
                b => return Some(*b),
            }
        }
    }

    fn while_(&mut self, good: impl Fn(u8) -> bool) -> &'a [u8] {
        let start = self.at;
        while self.data.get(self.at).is_some_and(|b| good(*b)) {
            self.at += 1;
        }
        &self.data[start..self.at]
    }

    fn whole(&mut self) -> u64 {
        self.while_(|b| b.is_ascii_digit()).iter().fold(0u64, |n, b| n.wrapping_mul(10).wrapping_add((b - b'0') as u64))
    }

    /// The text from one quotation mark to the other.
    fn text(&mut self) -> &'a [u8] {
        self.at += 1;
        let start = self.at;
        loop {
            self.while_(|b| b != b'\'');
            if self.data.get(self.at + 1) != Some(&b'\'') {
                break;
            }
            self.at += 2;
        }
        let end = self.at;
        self.at += 1;
        &self.data[start..end.max(start)]
    }

    /// The values in brackets.
    fn list(&mut self, depth: usize) -> Option<Vec<Value<'a>>> {
        self.at += 1;
        let mut out = Vec::new();
        loop {
            match self.skip()? {
                b')' => {
                    self.at += 1;
                    return Some(out);
                }
                b',' => self.at += 1,
                b';' => return None,
                _ => out.push(self.value(depth)?),
            }
        }
    }

    fn value(&mut self, depth: usize) -> Option<Value<'a>> {
        Some(match self.skip()? {
            b'#' => {
                self.at += 1;
                Value::Ref(self.whole())
            }
            b'\'' => Value::Text(self.text()),
            b'"' => {
                self.at += 1;
                let text = self.while_(|b| b != b'"');
                self.at += 1;
                Value::Text(text)
            }
            b'(' if depth < 32 => Value::List(self.list(depth + 1)?),
            b'$' | b'*' => {
                self.at += 1;
                Value::Nothing
            }
            b'.' => {
                self.at += 1;
                let word = self.while_(is_name);
                self.at += 1;
                Value::Word(word)
            }
            b if b.is_ascii_digit() || b == b'-' || b == b'+' => {
                Value::Number(number(self.while_(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+')))?)
            }
            b if is_name(b) || b == b'!' => {
                self.at += (b == b'!') as usize;
                let name = self.while_(is_name);
                match self.skip()? {
                    b'(' if depth < 32 => Value::Typed(name, self.list(depth + 1)?),
                    _ => Value::Word(name),
                }
            }
            _ => return None,
        })
    }
}

impl<'a> File<'a> {
    pub fn new(data: &'a [u8]) -> Option<File<'a>> {
        let head = &data[..data.len().min(4096)];
        if !head.windows(9).any(|w| w == b"ISO-10303") && !head.windows(6).any(|w| w == b"HEADER") {
            return None;
        }
        let mut file = File { data, places: HashMap::with_hasher(Quick), names: HashMap::new() };
        let mut r = Reader { data, at: 0 };
        while let Some(b) = r.skip() {
            if b == b'#' {
                r.at += 1;
                let id = r.whole();
                if r.skip() == Some(b'=') {
                    r.at += 1;
                    file.note(id, &mut r);
                }
            }
            // To the end of the record.
            while let Some(b) = r.data.get(r.at) {
                match b {
                    b'\'' => drop(r.text()),
                    b';' => {
                        r.at += 1;
                        break;
                    }
                    b'/' if r.data.get(r.at + 1) == Some(&b'*') => {
                        if r.skip().is_none() {
                            break;
                        }
                    }
                    _ => r.at += 1,
                }
            }
        }
        Some(file)
    }

    fn note(&mut self, id: u64, r: &mut Reader<'a>) {
        let Some(b) = r.skip() else { return };
        self.places.insert(id, r.at);
        if b != b'(' {
            let name = r.while_(is_name);
            self.names.entry(name).or_default().push(id);
            return;
        }
        // Several things at once: every part has its name.
        r.at += 1;
        let mut depth = 1;
        while depth > 0 {
            match r.skip() {
                Some(b'(') => depth += 1,
                Some(b')') => depth -= 1,
                Some(b'\'') => {
                    r.text();
                    continue;
                }
                Some(b';') | None => return,
                Some(b) if depth == 1 && is_name(b) => {
                    let name = r.while_(is_name);
                    self.names.entry(name).or_default().push(id);
                    continue;
                }
                _ => {}
            }
            r.at += 1;
        }
    }

    pub fn is_empty(&self) -> bool {
        self.places.is_empty()
    }

    /// The numbers of all records with a name.
    pub fn all(&self, name: &str) -> &[u64] {
        self.names.get(name.as_bytes()).map_or(&[], |ids| ids)
    }

    pub fn names(&self) -> impl Iterator<Item = (&'a [u8], &[u64])> + use<'_, 'a> {
        self.names.iter().map(|(name, ids)| (*name, &ids[..]))
    }

    /// The name of a record; the first one if it has several.
    pub fn name(&self, id: u64) -> &'a [u8] {
        let Some(at) = self.places.get(&id) else { return b"" };
        let mut r = Reader { data: self.data, at: *at };
        if r.skip() == Some(b'(') {
            r.at += 1;
            r.skip();
        }
        r.while_(is_name)
    }

    pub fn get(&self, id: u64) -> Option<Entity<'a>> {
        let mut r = Reader { data: self.data, at: *self.places.get(&id)? };
        let mut out = Entity::default();
        let several = r.skip()? == b'(';
        r.at += several as usize;
        loop {
            match r.skip()? {
                b')' => return Some(out),
                _ => {
                    let name = r.while_(is_name);
                    if r.skip()? != b'(' {
                        return None;
                    }
                    out.parts.push((name, r.list(0)?));
                }
            }
            if !several {
                return Some(out);
            }
        }
    }

    /// The values of a record if it has the right name.
    pub fn of(&self, id: u64, name: &str) -> Option<Vec<Value<'a>>> {
        self.get(id)?.parts.into_iter().find(|p| p.0 == name.as_bytes()).map(|p| p.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEXT: &[u8] = br"ISO-10303-21;
HEADER;
FILE_NAME('it''s #1=NOT_ONE(); here','');
ENDSEC;
DATA;
#10=CARTESIAN_POINT('',(1.,-2.5E-1,3)); #11 = VERTEX_POINT ( 'a;b' , #10 ) ;
/* #12=OLD(); */
#12=(NAMED_UNIT(*)LENGTH_UNIT()SI_UNIT(.MILLI.,.METRE.));
#13=MEASURE_WITH_UNIT(LENGTH_MEASURE(25.4),
  #12);
#14=ORIENTED_EDGE('',*,$,#13,.F.);
#15=BROKEN(1,2;
#16=LAST((),((1,2),(3)));
ENDSEC;
END-ISO-10303-21;
";

    #[test]
    fn records() {
        let f = File::new(TEXT).unwrap();
        assert_eq!((f.all("CARTESIAN_POINT"), f.all("SI_UNIT"), f.all("OLD").len(), f.all("NOT_ONE").len()), (&[10][..], &[12][..], 0, 0));
        assert_eq!(f.get(10).unwrap().values()[1].numbers(), [1.0, -0.25, 3.0]);
        assert_eq!(f.get(11).unwrap().values(), [Value::Text(b"a;b"), Value::Ref(10)]);
        let unit = f.get(12).unwrap();
        assert_eq!((unit.parts.len(), unit.part("SI_UNIT").unwrap()), (3, &[Value::Word(b"MILLI"), Value::Word(b"METRE")][..]));
        assert_eq!(f.of(13, "MEASURE_WITH_UNIT").unwrap()[0].number(), Some(25.4));
        let edge = f.get(14).unwrap();
        assert!(edge.name() == b"ORIENTED_EDGE" && !edge.values()[4].is_true() && edge.values()[1] == Value::Nothing);
        assert!(f.get(15).is_none() && f.get(99).is_none());
        assert_eq!(f.get(16).unwrap().values()[1].list()[1].numbers(), [3.0]);
        assert!(File::new(b"something else").is_none());
    }
}
