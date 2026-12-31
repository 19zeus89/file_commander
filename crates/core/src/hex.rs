//! Files shown byte by byte: how the bytes stand in the rows, and Intel HEX
//! files, which are texts with the addresses and the bytes of a memory.

use std::ops::Range;

/// Bytes in a row.
pub const ROW: usize = 16;
/// The sizes of the groups that the bytes can stand in.
pub const GROUPS: [usize; 4] = [1, 2, 4, 8];

/// Where everything stands in a row: the address, the groups of bytes and the
/// characters of the same bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look {
    group: usize,
    /// The highest byte of a group comes first, as in the file. Otherwise the
    /// groups are numbers that have their lowest byte first.
    big: bool,
    /// Digits of the address.
    digits: usize,
}

/// The part of a row that a column belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Address,
    Digits,
    Signs,
}

impl Look {
    pub fn new(group: usize, big: bool, last: u64) -> Look {
        let digits = format!("{last:X}").len().max(8);
        Look { group: if GROUPS.contains(&group) { group } else { 1 }, big, digits }
    }

    /// Digits of an address.
    pub fn digits(&self) -> usize {
        self.digits
    }

    /// The column with the first digit of a byte.
    pub fn byte(&self, i: usize) -> usize {
        let (group, place) = (i / self.group, i % self.group);
        let place = if self.big { place } else { self.group - 1 - place };
        let middle = (i >= ROW / 2) as usize;
        self.digits + 2 + group * (2 * self.group + 1) + middle + 2 * place
    }

    /// The column with the character of a byte.
    pub fn sign(&self, i: usize) -> usize {
        self.digits + 2 + ROW / self.group * (2 * self.group + 1) + 2 + i
    }

    /// The bytes that stand together with this one.
    pub fn group(&self, i: usize) -> Range<usize> {
        let first = i / self.group * self.group;
        first..first + self.group
    }

    /// The byte nearest to a column, and what of it is there.
    pub fn at(&self, column: f32) -> (usize, Part) {
        let signs = self.sign(0) as f32;
        if column < self.digits as f32 + 1.0 {
            (0, Part::Address)
        } else if column >= signs - 1.0 {
            (((column - signs).max(0.0) as usize).min(ROW - 1), Part::Signs)
        } else {
            (self.nearest(column), Part::Digits)
        }
    }

    /// The byte whose digits are the nearest to a column.
    pub fn nearest(&self, column: f32) -> usize {
        let far = |i: &usize| (self.byte(*i) as f32 + 1.0 - column).abs();
        (0..ROW).min_by(|a, b| far(a).total_cmp(&far(b))).unwrap_or(0)
    }
}

/// Some rows of a memory have places without a byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Row {
    pub address: u64,
    pub bytes: [Option<u8>; ROW],
    /// The number of the area that a byte belongs to.
    pub areas: [usize; ROW],
}

impl Row {
    /// `sign` tells the character of a byte.
    pub fn text(&self, look: &Look, sign: impl Fn(u8) -> char) -> String {
        let mut out: Vec<char> = format!("{:0w$X}", self.address, w = look.digits).chars().collect();
        out.resize(look.sign(ROW), ' ');
        for (i, b) in self.bytes.iter().enumerate() {
            let Some(b) = *b else { continue };
            let digit = |n: u8| char::from_digit(n as u32, 16).unwrap_or('0').to_ascii_uppercase();
            let at = look.byte(i);
            (out[at], out[at + 1]) = (digit(b >> 4), digit(b & 15));
            out[look.sign(i)] = sign(b);
        }
        // The characters may be spaces, too.
        let last = self.bytes.iter().rposition(Option::is_some).map_or(0, |i| look.sign(i) + 1);
        out.truncate(last.max(look.digits));
        out.into_iter().collect()
    }
}

/// Bytes that follow one another.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Area {
    at: u64,
    data: Vec<u8>,
}

impl Area {
    fn end(&self) -> u64 {
        self.at + self.data.len() as u64
    }
}

/// Rows that follow one another.
#[derive(Debug)]
struct Run {
    /// The number of the first one among all rows.
    number: usize,
    /// The place of the first one in the memory, in rows.
    from: u64,
    to: u64,
}

/// What an Intel HEX file puts into a memory.
#[derive(Debug)]
pub struct Memory {
    areas: Vec<Area>,
    runs: Vec<Run>,
    /// How many bytes an address stands for. In the files that initialize the
    /// memory of an FPGA the addresses are numbers of words.
    pub unit: u64,
    /// Where the program starts.
    pub start: Option<u32>,
    /// The first line that is wrong.
    pub error: Option<usize>,
}

struct Record {
    offset: u64,
    kind: u8,
    data: Vec<u8>,
}

impl Record {
    /// `:LLAAAATT`, the data and the checksum.
    fn parse(line: &[u8]) -> Option<Record> {
        let digits = line.strip_prefix(b":")?;
        if digits.len() % 2 != 0 || digits.len() > 2 * 260 {
            return None;
        }
        let digit = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
        let pair = |p: &[u8]| Some(digit(p[0])? << 4 | digit(p[1])?);
        let bytes: Vec<u8> = digits.chunks_exact(2).map(pair).collect::<Option<_>>()?;
        let sum = bytes.iter().fold(0u8, |a, b| a.wrapping_add(*b));
        if bytes.len() < 5 || bytes.len() != bytes[0] as usize + 5 || sum != 0 {
            return None;
        }
        let offset = u16::from_be_bytes([bytes[1], bytes[2]]) as u64;
        Some(Record { offset, kind: bytes[3], data: bytes[4..bytes.len() - 1].to_vec() })
    }

    /// The data as a number.
    fn value(&self) -> u64 {
        self.data.iter().fold(0, |v, b| v << 8 | *b as u64)
    }
}

fn lines(text: &[u8]) -> impl Iterator<Item = (usize, &[u8])> {
    let all = text.split(|b| *b == b'\n').map(<[u8]>::trim_ascii);
    all.enumerate().filter(|(_, l)| !l.is_empty()).map(|(i, l)| (i + 1, l))
}

/// Whether a file begins like an Intel HEX one.
pub fn is_intel(head: &[u8]) -> bool {
    lines(head).next().is_some_and(|(_, l)| Record::parse(l).is_some_and(|r| r.kind <= 5))
}

impl Memory {
    /// `None` if it is another file. Wrong lines are left out.
    pub fn parse(text: &[u8]) -> Option<Memory> {
        if !is_intel(text) {
            return None;
        }
        // The address of every record and where its bytes are.
        let mut records: Vec<(u64, Range<usize>)> = Vec::new();
        let mut data = Vec::new();
        let (mut base, mut segments) = (0, false);
        let (mut start, mut error, mut ended) = (None, None, false);
        for (number, line) in lines(text) {
            let record = Record::parse(line).filter(|r| {
                let len = r.data.len();
                !ended && matches!((r.kind, len), (0, _) | (1, 0) | (2 | 4, 2) | (3 | 5, 4))
            });
            let Some(r) = record else {
                error = error.or(Some(number));
                continue;
            };
            match r.kind {
                0 => {
                    let from = data.len();
                    data.extend_from_slice(&r.data);
                    // A segment goes on from its beginning.
                    let room = if segments { (0x10000 - r.offset) as usize } else { usize::MAX };
                    let near = from + r.data.len().min(room);
                    records.push((base + r.offset, from..near));
                    if near < data.len() {
                        records.push((base, near..data.len()));
                    }
                }
                1 => ended = true,
                2 => (base, segments) = (r.value() << 4, true),
                4 => (base, segments) = (r.value() << 16, false),
                3 => start = Some(((r.value() >> 16) << 4) as u32 + r.value() as u16 as u32),
                _ => start = Some(r.value() as u32),
            }
        }
        records.retain(|r| !r.1.is_empty());
        let unit = unit(&records);
        records.iter_mut().for_each(|r| r.0 *= unit);
        let areas = areas(&records, &data);
        let mut runs: Vec<Run> = Vec::new();
        for a in &areas {
            let (from, to) = (a.at / ROW as u64, a.end().div_ceil(ROW as u64));
            match runs.last_mut() {
                Some(last) if from <= last.to => last.to = last.to.max(to),
                last => {
                    let number = last.map_or(0, |l| l.number + (l.to - l.from) as usize);
                    runs.push(Run { number, from, to });
                }
            }
        }
        (!areas.is_empty()).then_some(Memory { areas, runs, unit, start, error })
    }

    /// The number of rows; empty ones are left out.
    pub fn rows(&self) -> usize {
        self.runs.last().map_or(0, |r| r.number + (r.to - r.from) as usize)
    }

    pub fn row(&self, n: usize) -> Row {
        let mut row = Row { address: 0, bytes: [None; ROW], areas: [0; ROW] };
        let run = self.runs.partition_point(|r| r.number <= n);
        let Some(run) = run.checked_sub(1).map(|i| &self.runs[i]) else { return row };
        let from = (run.from + (n - run.number) as u64) * ROW as u64;
        let to = from + ROW as u64;
        row.address = from / self.unit;
        let first = self.areas.partition_point(|a| a.end() <= from);
        for (k, a) in self.areas.iter().enumerate().skip(first).take_while(|(_, a)| a.at < to) {
            for at in a.at.max(from)..a.end().min(to) {
                let i = (at - from) as usize;
                row.bytes[i] = Some(a.data[(at - a.at) as usize]);
                row.areas[i] = k;
            }
        }
        row
    }

    /// Where a byte of the rows is in the memory. All the places in the rows are
    /// counted, the empty ones too.
    fn place(&self, at: usize) -> u64 {
        let run = self.runs.partition_point(|r| r.number <= at / ROW).saturating_sub(1);
        let Some(run) = self.runs.get(run) else { return 0 };
        run.from * ROW as u64 + (at - run.number * ROW) as u64
    }

    /// The address of the first place in a part of the rows and the number of
    /// bytes in this part.
    pub fn range(&self, part: Range<usize>) -> (u64, u64) {
        let from = self.place(part.start);
        let to = if part.is_empty() { from } else { self.place(part.end - 1) + 1 };
        let common = |a: &Area| a.end().min(to).saturating_sub(a.at.max(from));
        (from / self.unit, self.areas.iter().map(common).sum())
    }

    /// The first and the last address of every area.
    pub fn areas(&self) -> impl ExactSizeIterator<Item = (u64, u64)> + '_ {
        self.areas.iter().map(|a| (a.at / self.unit, (a.end() - 1) / self.unit))
    }

    /// How many bytes there are in the memory.
    pub fn size(&self) -> u64 {
        self.areas.iter().map(|a| a.data.len() as u64).sum()
    }
}

/// How many bytes an address stands for: a record of 4 bytes whose neighbour
/// has the next address is one word.
fn unit(records: &[(u64, Range<usize>)]) -> u64 {
    let mut votes = [0usize; 5];
    for pair in records.windows(2) {
        let (step, len) = (pair[1].0.saturating_sub(pair[0].0), pair[0].1.len() as u64);
        let same = pair[1].1.len() as u64 == len;
        if step > 0 && len % step == 0 && (same || step == len) {
            let unit = len / step;
            if let Some(v) = votes.get_mut(unit.trailing_zeros() as usize).filter(|_| unit.is_power_of_two()) {
                *v += 1;
            }
        }
    }
    let most = (0..votes.len()).rev().max_by_key(|i| votes[*i]).unwrap_or(0);
    if votes[most] > votes[0] { 1 << most } else { 1 }
}

/// Puts the records together. If some of them are for the same place, the last
/// one counts.
fn areas(records: &[(u64, Range<usize>)], data: &[u8]) -> Vec<Area> {
    let mut order: Vec<usize> = (0..records.len()).collect();
    order.sort_by_key(|i| records[*i].0);
    let mut areas: Vec<Area> = Vec::new();
    let mut mixed = false;
    for (at, bytes) in order.into_iter().map(|i| &records[i]) {
        match areas.last_mut().filter(|a| *at <= a.end()) {
            Some(area) => {
                let twice = (area.end() - at) as usize;
                mixed |= twice > 0;
                area.data.extend(data[bytes.clone()].iter().skip(twice));
            }
            None => areas.push(Area { at: *at, data: data[bytes.clone()].to_vec() }),
        }
    }
    for (at, bytes) in records.iter().filter(|_| mixed) {
        let area = areas.partition_point(|a| a.at <= *at) - 1;
        let from = (at - areas[area].at) as usize;
        areas[area].data[from..from + bytes.len()].copy_from_slice(&data[bytes.clone()]);
    }
    areas
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(bytes: &[u8]) -> Row {
        let mut r = Row { address: 0x1A0, bytes: [None; ROW], areas: [0; ROW] };
        bytes.iter().enumerate().for_each(|(i, b)| r.bytes[i] = Some(*b));
        r
    }

    fn sign(b: u8) -> char {
        if b.is_ascii_graphic() { b as char } else { '.' }
    }

    #[test]
    fn groups_of_bytes() {
        let bytes: Vec<u8> = (0x3A..0x4A).collect();
        let text = |group, big| row(&bytes).text(&Look::new(group, big, 0), sign);
        let one = "000001A0  3A 3B 3C 3D 3E 3F 40 41  42 43 44 45 46 47 48 49  :;<=>?@ABCDEFGHI";
        assert_eq!(text(1, true), one);
        assert_eq!(text(1, false), one);
        assert_eq!(text(3, false), one);
        assert_eq!(text(2, true), "000001A0  3A3B 3C3D 3E3F 4041  4243 4445 4647 4849  :;<=>?@ABCDEFGHI");
        assert_eq!(text(2, false), "000001A0  3B3A 3D3C 3F3E 4140  4342 4544 4746 4948  :;<=>?@ABCDEFGHI");
        assert_eq!(text(4, false), "000001A0  3D3C3B3A 41403F3E  45444342 49484746  :;<=>?@ABCDEFGHI");
        assert_eq!(text(8, false), "000001A0  41403F3E3D3C3B3A  4948474645444342  :;<=>?@ABCDEFGHI");
        // What is missing leaves its place empty.
        let few = |big| row(&bytes[..3]).text(&Look::new(4, big, 0), sign);
        assert_eq!(few(true), format!("000001A0  3A3B3C{}:;<", " ".repeat(32)));
        assert_eq!(few(false), format!("000001A0    3C3B3A{}:;<", " ".repeat(30)));
        assert_eq!(Look::new(1, true, 0x12_3456_789A).digits(), 10);
    }

    #[test]
    fn columns_and_bytes() {
        for group in GROUPS {
            for big in [true, false] {
                let look = Look::new(group, big, 0);
                for i in 0..ROW {
                    assert_eq!(look.at(look.byte(i) as f32 + 0.5), (i, Part::Digits), "{group} {big}");
                    assert_eq!(look.at(look.byte(i) as f32 + 1.5), (i, Part::Digits), "{group} {big}");
                    assert_eq!(look.at(look.sign(i) as f32 + 0.5), (i, Part::Signs), "{group} {big}");
                    assert!(look.group(i).contains(&i) && look.group(i).len() == group);
                }
                assert_eq!(look.at(3.0), (0, Part::Address));
                assert_eq!(look.at(500.0), (15, Part::Signs));
            }
        }
    }

    /// A record with its checksum.
    fn record(kind: u8, offset: u16, data: &[u8]) -> String {
        let mut b = vec![data.len() as u8, (offset >> 8) as u8, offset as u8, kind];
        b.extend(data);
        b.push(b.iter().fold(0u8, |a, x| a.wrapping_sub(*x)));
        format!(":{}\r\n", b.iter().map(|b| format!("{b:02X}")).collect::<String>())
    }

    #[test]
    fn addresses_of_areas() {
        let text = [
            record(4, 0, &[0x08, 0x00]),
            record(0, 0x0004, &[1, 2, 3, 4]),
            record(0, 0x0008, &(5..=20).collect::<Vec<u8>>()),
            // The next one is in the same row, the others are far away.
            record(0, 0x001A, &[0xEE]),
            record(0, 0xFFFE, &[0xA1, 0xA2, 0xA3]),
            record(4, 0, &[0x1F, 0xFF]),
            record(0, 0xF000, b"text"),
            record(5, 0, &[0x08, 0, 1, 0x31]),
            record(1, 0, &[]),
        ];
        assert_eq!(text[0], ":020000040800F2\r\n");
        assert_eq!(text[8], ":00000001FF\r\n");
        let m = Memory::parse(text.concat().as_bytes()).unwrap();
        assert_eq!((m.unit, m.start, m.error, m.size()), (1, Some(0x0800_0131), None, 28));
        let areas: Vec<_> = m.areas().collect();
        let far = 0x0800_FFFE;
        assert_eq!(areas, [
            (0x0800_0004, 0x0800_0017), (0x0800_001A, 0x0800_001A), (far, far + 2), (0x1FFF_F000, 0x1FFF_F003),
        ]);
        assert_eq!(m.rows(), 5);
        let rows: Vec<Row> = (0..5).map(|n| m.row(n)).collect();
        let at: Vec<u64> = rows.iter().map(|r| r.address).collect();
        assert_eq!(at, [0x0800_0000, 0x0800_0010, 0x0800_FFF0, 0x0801_0000, 0x1FFF_F000]);
        assert_eq!(rows[0].bytes[3..6], [None, Some(1), Some(2)]);
        assert_eq!((rows[1].bytes[7], rows[1].bytes[8], rows[1].bytes[10]), (Some(20), None, Some(0xEE)));
        assert_eq!((rows[1].areas[7], rows[1].areas[10]), (0, 1));
        assert_eq!((rows[2].bytes[15], rows[3].bytes[0], rows[3].bytes[1]), (Some(0xA2), Some(0xA3), None));
        assert!(rows[4].text(&Look::new(1, true, 0), sign).ends_with("  text"));
        assert_eq!(m.row(99).bytes, [None; ROW]);
        assert_eq!(m.range(0..5 * ROW), (0x0800_0000, 28));
        assert_eq!(m.range(ROW + 7..2 * ROW), (0x0800_0017, 2));
        assert_eq!(m.range(4 * ROW + 1..4 * ROW + 3), (0x1FFF_F001, 2));
        assert_eq!(m.range(3 * ROW..3 * ROW), (0x0801_0000, 0));
    }

    #[test]
    fn segments_and_records_for_the_same_place() {
        let text = [
            record(2, 0, &[0x10, 0x00]),
            record(0, 0xFFFF, &[1, 2]),
            record(0, 0x0010, &[3, 4, 5, 6]),
            record(0, 0x0011, &[9]),
            record(3, 0, &[0x10, 0, 0x01, 0]),
        ];
        let m = Memory::parse(text.concat().as_bytes()).unwrap();
        assert_eq!(m.areas().collect::<Vec<_>>(), [(0x10000, 0x10000), (0x10010, 0x10013), (0x1FFFF, 0x1FFFF)]);
        assert_eq!(m.row(1).bytes[..4], [3, 9, 5, 6].map(Some));
        assert_eq!(m.start, Some(0x10100));
    }

    #[test]
    fn addresses_of_words() {
        let mut text: String = (0..6u16).map(|i| record(0, i, &[0, 0, 0, i as u8])).collect();
        text += &record(0, 0x100, &[1, 2, 3, 4]);
        let m = Memory::parse(text.as_bytes()).unwrap();
        assert_eq!((m.unit, m.rows()), (4, 3));
        assert_eq!([0, 1, 2].map(|n| m.row(n).address), [0, 4, 0x100]);
        assert_eq!(m.areas().collect::<Vec<_>>(), [(0, 5), (0x100, 0x100)]);
        assert_eq!(m.row(1).bytes[4..8], [0, 0, 0, 5].map(Some));
    }

    #[test]
    fn mistakes() {
        let good = record(0, 0, &[1, 2]);
        assert!(is_intel(good.as_bytes()) && is_intel(format!("\n{good}").as_bytes()));
        // Another checksum, half of a record, another text, a missing colon.
        for other in [":0200000001020A", ":02000000", "one: two", "0200000001020B", ":", ""] {
            assert!(Memory::parse(other.as_bytes()).is_none(), "{other}");
        }
        // Nothing for the memory.
        assert!(Memory::parse(b":00000001FF").is_none());
        let m = Memory::parse(format!("{good}:0200020001020A\n{}", record(0, 4, &[7])).as_bytes()).unwrap();
        assert_eq!((m.error, m.size()), (Some(2), 3));
        let m = Memory::parse(format!("{good}{}{good}", record(1, 0, &[])).as_bytes()).unwrap();
        assert_eq!((m.error, m.size()), (Some(3), 2));
    }
}
