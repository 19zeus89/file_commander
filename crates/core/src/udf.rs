//! Reading of disc images with the UDF file system, such as those of Windows and of
//! DVDs. The other file system on the same disc often has only a text that asks for a
//! newer system.

use crate::archive::{norm, unreadable, Item, Part};
use crate::fs::File;
use crate::tr;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::SystemTime;

const SECTOR: u64 = 2048;
/// No disc has more, a damaged one may seem to.
const MOST: usize = 2_000_000;

fn bad(what: &str) -> io::Error {
    unreadable("ISO", format!("UDF: {what}"))
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    b.get(i..i + 2).map_or(0, |b| u16::from_le_bytes(b.try_into().unwrap()))
}

fn u32_at(b: &[u8], i: usize) -> u32 {
    b.get(i..i + 4).map_or(0, |b| u32::from_le_bytes(b.try_into().unwrap()))
}

fn u64_at(b: &[u8], i: usize) -> u64 {
    u32_at(b, i) as u64 | (u32_at(b, i + 4) as u64) << 32
}

/// A run of blocks. Those that were never written are read as zeros.
#[derive(Clone, Debug)]
struct Extent {
    length: u64,
    block: u32,
    part: u16,
    written: bool,
}

#[derive(Clone, Debug)]
enum Contents {
    Inside(Vec<u8>),
    Extents(Vec<Extent>),
}

#[derive(Debug)]
struct Node {
    is_dir: bool,
    is_link: bool,
    size: u64,
    modified: Option<SystemTime>,
    contents: Contents,
}

#[derive(Debug)]
enum Map {
    /// Starts at this sector.
    Plain(u64),
    /// The blocks lie in a file of another part.
    File(Vec<Extent>),
}

pub struct Udf {
    file: File,
    maps: Vec<Map>,
    pub parts: Vec<Part>,
    nodes: Vec<Contents>,
}

/// Whether the disc has this file system.
pub fn is_udf(path: &Path) -> bool {
    let look = || -> io::Result<bool> {
        let mut f = File::open(path)?;
        let mut b = [0; 8];
        for sector in 16..64 {
            f.seek(SeekFrom::Start(sector * SECTOR))?;
            f.read_exact(&mut b)?;
            match &b[1..6] {
                b"NSR02" | b"NSR03" => return Ok(true),
                b"CD001" | b"BEA01" | b"BOOT2" | b"CDW02" | b"TEA01" => {}
                _ => return Ok(false),
            }
        }
        Ok(false)
    };
    look().unwrap_or(false)
}

fn long_ad(b: &[u8], i: usize) -> Extent {
    let length = u32_at(b, i);
    Extent {
        length: (length & 0x3fff_ffff) as u64,
        block: u32_at(b, i + 4),
        part: u16_at(b, i + 8),
        written: length >> 30 == 0,
    }
}

fn time(b: &[u8]) -> Option<SystemTime> {
    use chrono::{FixedOffset, TimeZone};
    let zone = u16_at(b, 0) & 0xfff;
    // Twelve bits with a sign; the lowest value means "not known".
    let minutes = if zone & 0x800 != 0 { zone as i32 - 0x1000 } else { zone as i32 };
    let minutes = if minutes == -2047 { 0 } else { minutes };
    let year = u16_at(b, 2) as i16 as i32;
    let rest = b.get(4..9)?;
    let [month, day, hour, minute, second] = [0, 1, 2, 3, 4].map(|i| rest[i] as u32);
    let t = FixedOffset::east_opt(minutes * 60)?.with_ymd_and_hms(year, month, day, hour, minute, second);
    t.earliest().map(SystemTime::from)
}

/// The first byte tells how wide the characters are.
fn name(b: &[u8]) -> String {
    match b.split_first() {
        Some((16, rest)) => {
            let wide: Vec<u16> = rest.chunks_exact(2).map(|c| u16::from_be_bytes([c[0], c[1]])).collect();
            String::from_utf16_lossy(&wide)
        }
        Some((_, rest)) => rest.iter().map(|b| *b as char).collect(),
        None => String::new(),
    }
}

impl Udf {
    pub fn open(path: &Path) -> io::Result<Udf> {
        let mut u = Udf { file: File::open(path)?, maps: Vec::new(), parts: Vec::new(), nodes: Vec::new() };
        let sectors = u.file.seek(SeekFrom::End(0))? / SECTOR;
        let places = [256, sectors.saturating_sub(1), sectors.saturating_sub(257)];
        let mut anchor = None;
        for at in places {
            let b = u.sectors(at, 1).unwrap_or_default();
            if u16_at(&b, 0) == 2 {
                anchor = Some(b);
                break;
            }
        }
        let anchor = anchor.ok_or_else(|| bad("the anchor is missing"))?;
        let (length, start) = (u32_at(&anchor, 16) as u64, u32_at(&anchor, 20) as u64);
        let mut starts = Vec::new();
        let mut volume = Vec::new();
        for i in 0..(length / SECTOR).min(256) {
            let b = u.sectors(start + i, 1)?;
            match u16_at(&b, 0) {
                5 => starts.push((u16_at(&b, 22), u32_at(&b, 188) as u64)),
                6 => volume = b,
                8 => break,
                _ => {}
            }
        }
        if volume.is_empty() || u32_at(&volume, 212) as u64 != SECTOR {
            return Err(bad("the description of the volume is missing"));
        }
        u.read_maps(&volume, &starts)?;
        let set = u.block(&long_ad(&volume, 248))?;
        if u16_at(&set, 0) != 256 {
            return Err(bad("the file set is missing"));
        }
        u.walk(long_ad(&set, 400))?;
        Ok(u)
    }

    fn sectors(&mut self, at: u64, n: usize) -> io::Result<Vec<u8>> {
        let mut b = vec![0; n * SECTOR as usize];
        self.file.seek(SeekFrom::Start(at * SECTOR))?;
        self.file.read_exact(&mut b)?;
        Ok(b)
    }

    fn read_maps(&mut self, volume: &[u8], starts: &[(u16, u64)]) -> io::Result<()> {
        let start = |number: u16| {
            let found = starts.iter().find(|(n, _)| *n == number);
            found.map(|(_, s)| *s).ok_or_else(|| bad("a partition is missing"))
        };
        let mut at = 440;
        for _ in 0..u32_at(volume, 268).min(16) {
            let m = volume.get(at..).filter(|m| m.len() > 6).ok_or_else(|| bad("a partition is missing"))?;
            let (kind, length) = (m[0], m[1] as usize);
            let new = match kind {
                1 => Map::Plain(start(u16_at(m, 4))?),
                2 if m[5..].starts_with(b"*UDF Sparable") => Map::Plain(start(u16_at(m, 38))?),
                2 if m[5..].starts_with(b"*UDF Metadata") => {
                    let first = start(u16_at(m, 38))?;
                    let node = self.sectors(first + u32_at(m, 40) as u64, 1)?;
                    let here = self.maps.iter().position(|p| matches!(p, Map::Plain(s) if *s == first));
                    let node = self.node(node, here.unwrap_or(0) as u16)?;
                    let Contents::Extents(list) = node.contents else { return Err(bad("the list of blocks is missing")) };
                    Map::File(list)
                }
                _ => {
                    let text = tr("This variant of a disc image is not supported");
                    return Err(io::Error::new(io::ErrorKind::Unsupported, text));
                }
            };
            self.maps.push(new);
            at += length.max(6);
        }
        Ok(())
    }

    /// The sector of a block, and how many more follow it there.
    fn place(&self, part: u16, block: u32) -> io::Result<(u64, u64)> {
        match self.maps.get(part as usize).ok_or_else(|| bad("a partition is missing"))? {
            Map::Plain(start) => Ok((start + block as u64, u64::MAX)),
            Map::File(list) => {
                let mut left = block as u64;
                for e in list {
                    let blocks = e.length.div_ceil(SECTOR);
                    if left < blocks {
                        let (at, _) = self.place_plain(e.part, e.block)?;
                        return Ok((at + left, blocks - left));
                    }
                    left -= blocks;
                }
                Err(bad("a block is missing"))
            }
        }
    }

    fn place_plain(&self, part: u16, block: u32) -> io::Result<(u64, u64)> {
        match self.maps.get(part as usize) {
            Some(Map::Plain(start)) => Ok((start + block as u64, u64::MAX)),
            _ => Err(bad("a partition is missing")),
        }
    }

    fn block(&mut self, e: &Extent) -> io::Result<Vec<u8>> {
        let (at, _) = self.place(e.part, e.block)?;
        self.sectors(at, 1)
    }

    /// Reads the description of a file.
    fn node(&mut self, b: Vec<u8>, part: u16) -> io::Result<Node> {
        let (modified, lengths, start) = match u16_at(&b, 0) {
            261 => (84, 168, 176),
            266 => (92, 208, 216),
            _ => return Err(bad("the description of a file is missing")),
        };
        let kind = b[27];
        let from = start + u32_at(&b, lengths) as usize;
        let until = from + u32_at(&b, lengths + 4) as usize;
        let list = b.get(from..until).ok_or_else(|| bad("the description of a file is too long"))?;
        let size = u64_at(&b, 56);
        let contents = match b[34] & 7 {
            3 => Contents::Inside(list[..list.len().min(size as usize)].to_vec()),
            way @ (0 | 1) => {
                let mut out = Vec::new();
                let mut list = list.to_vec();
                // The list may go on in other blocks.
                'more: for _ in 0..100_000 {
                    let step = if way == 0 { 8 } else { 16 };
                    for ad in list.chunks_exact(step) {
                        let kind = u32_at(ad, 0) >> 30;
                        let e = match way {
                            0 => Extent { part, ..long_ad(&[ad, &[0; 8]].concat(), 0) },
                            _ => long_ad(ad, 0),
                        };
                        if e.length == 0 {
                            break 'more;
                        }
                        if kind == 3 {
                            let next = self.block(&e)?;
                            let n = u32_at(&next, 20) as usize;
                            list = next.get(24..24 + n).unwrap_or_default().to_vec();
                            continue 'more;
                        }
                        out.push(e);
                    }
                    break;
                }
                Contents::Extents(out)
            }
            _ => return Err(bad("unknown list of blocks")),
        };
        Ok(Node { is_dir: kind == 4, is_link: kind == 12, size, modified: time(&b[modified..modified + 12]), contents })
    }

    fn walk(&mut self, root: Extent) -> io::Result<()> {
        let mut seen = std::collections::HashSet::new();
        let mut open = vec![(root, String::new())];
        while let Some((at, dir)) = open.pop() {
            if !seen.insert((at.part, at.block)) {
                continue;
            }
            let b = self.block(&at)?;
            let node = self.node(b, at.part)?;
            let mut all = Vec::new();
            if node.size > 1 << 30 {
                return Err(bad("a folder is too large"));
            }
            Data::new(self, &node.contents, node.size).read_to_end(&mut all)?;
            let mut i = 0;
            while i + 38 <= all.len() && u16_at(&all, i) == 257 {
                let (flags, length) = (all[i + 18], all[i + 19] as usize);
                let to = long_ad(&all, i + 20);
                let from = i + 38 + u16_at(&all, i + 36) as usize;
                let own = all.get(from..from + length).ok_or_else(|| bad("a name is cut off"))?;
                i = (from + length).next_multiple_of(4);
                // Deleted, or the folder above.
                if flags & 0b1100 != 0 {
                    continue;
                }
                // A name cannot lead to another folder.
                let path = norm(&format!("{dir}/{}", name(own).replace(['/', '\\'], "_")));
                let b = self.block(&to)?;
                let node = self.node(b, to.part)?;
                if self.parts.len() >= MOST {
                    return Err(bad("there are too many files"));
                }
                self.parts.push(Part {
                    item: Item {
                        path: path.clone(),
                        is_dir: node.is_dir,
                        size: if node.is_dir { 0 } else { node.size },
                        modified: node.modified,
                    },
                    mode: None,
                    link: node.is_link.then(String::new),
                });
                self.nodes.push(node.contents);
                if node.is_dir {
                    open.push((to, path));
                }
            }
        }
        Ok(())
    }

    /// Gives the wanted files one after another until the function says `false`.
    pub fn each(
        &mut self,
        wanted: &dyn Fn(&Part) -> bool,
        give: &mut dyn FnMut(&Part, &mut dyn Read) -> io::Result<bool>,
    ) -> io::Result<()> {
        let (parts, nodes) = (std::mem::take(&mut self.parts), std::mem::take(&mut self.nodes));
        for (p, contents) in parts.iter().zip(&nodes) {
            if wanted(p) && !give(p, &mut Data::new(self, contents, p.item.size))? {
                break;
            }
        }
        (self.parts, self.nodes) = (parts, nodes);
        Ok(())
    }
}

struct Data<'a> {
    udf: &'a mut Udf,
    contents: &'a Contents,
    /// The extent, and how much of it has been read.
    extent: usize,
    inner: u64,
    left: u64,
    done: u64,
}

impl<'a> Data<'a> {
    fn new(udf: &'a mut Udf, contents: &'a Contents, size: u64) -> Self {
        Data { udf, contents, extent: 0, inner: 0, left: size, done: 0 }
    }
}

impl Read for Data<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let most = (buf.len() as u64).min(self.left) as usize;
        if most == 0 {
            return Ok(0);
        }
        let n = match self.contents {
            Contents::Inside(b) => {
                let rest = b.get(self.done as usize..).unwrap_or_default();
                let n = rest.len().min(most);
                buf[..n].copy_from_slice(&rest[..n]);
                n
            }
            Contents::Extents(list) => {
                while list.get(self.extent).is_some_and(|e| self.inner >= e.length) {
                    self.extent += 1;
                    self.inner = 0;
                }
                match list.get(self.extent) {
                    None => 0,
                    Some(e) => {
                        let n = ((e.length - self.inner) as usize).min(most);
                        let skip = self.inner % SECTOR;
                        let n = if !e.written {
                            buf[..n].fill(0);
                            n
                        } else {
                            let block = e.block + (self.inner / SECTOR) as u32;
                            let (at, blocks) = self.udf.place(e.part, block)?;
                            let n = (n as u64).min(blocks.saturating_mul(SECTOR) - skip) as usize;
                            self.udf.file.seek(SeekFrom::Start(at * SECTOR + skip))?;
                            self.udf.file.read_exact(&mut buf[..n])?;
                            n
                        };
                        self.inner += n as u64;
                        n
                    }
                }
            }
        };
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.done += n as u64;
        self.left -= n as u64;
        Ok(n)
    }
}
