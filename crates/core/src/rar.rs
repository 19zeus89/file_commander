//! Reading of RAR 5 archives, also of those with a password. The format is described
//! in the technical note of its authors; the way to unpack follows the reader of
//! libarchive (BSD). Older archives are left to the library of the system.

use crate::archive::{Item, NeedPassword, Part};
use crate::fs::File;
use crate::tr;
use aes::cipher::{BlockCipherDecrypt, KeyInit};
use sha2::{Digest, Sha256};
use std::io::{self, BufReader, Read, Seek, SeekFrom};
use std::path::Path;
use std::time::{Duration, SystemTime};

pub const SIGNATURE: [u8; 8] = *b"Rar!\x1a\x07\x01\x00";

/// More memory is not taken for one archive.
const MOST: u64 = 4 << 30;

fn bad(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("RAR: {what}"))
}

#[derive(Clone, Debug)]
struct Secret {
    rounds: u8,
    salt: [u8; 16],
    iv: [u8; 16],
    /// Tells whether a password is right.
    check: Option<[u8; 8]>,
    /// The checksum depends on the password, too.
    mixed: bool,
}

#[derive(Clone, Debug)]
pub struct Member {
    pub part: Part,
    /// It has the same contents as this earlier file.
    copy_of: Option<String>,
    secret: Option<Secret>,
    /// Where the packed data are.
    at: u64,
    packed: u64,
    known_size: bool,
    crc: Option<u32>,
    hash: Option<[u8; 32]>,
    method: u8,
    dictionary: u64,
    /// The files before are needed to unpack this one.
    solid: bool,
    /// Distances may be longer.
    wide: bool,
    /// It goes on in another volume.
    split: bool,
}

pub struct Rar {
    file: BufReader<File>,
    pub members: Vec<Member>,
    password: Option<String>,
    keys: Keys,
}

// ---------------------------------------------------------------- Keys

struct Key {
    aes: [u8; 32],
    hash: [u8; 32],
    check: [u8; 8],
}

/// Making a key takes time, and most files of an archive share it.
#[derive(Default)]
struct Keys(Vec<((u8, [u8; 16]), std::rc::Rc<Key>)>);

struct Hmac {
    inner: Sha256,
    outer: Sha256,
}

impl Hmac {
    fn new(key: &[u8]) -> Hmac {
        let mut block = [0u8; 64];
        if key.len() > 64 {
            block[..32].copy_from_slice(&Sha256::digest(key));
        } else {
            block[..key.len()].copy_from_slice(key);
        }
        let start = |x: u8| Sha256::new_with_prefix(block.map(|b| b ^ x));
        Hmac { inner: start(0x36), outer: start(0x5c) }
    }

    fn of(&self, data: &[u8]) -> [u8; 32] {
        let inner = self.inner.clone().chain_update(data).finalize();
        self.outer.clone().chain_update(inner).finalize().into()
    }
}

impl Keys {
    fn get(&mut self, password: &str, rounds: u8, salt: &[u8; 16]) -> io::Result<std::rc::Rc<Key>> {
        if rounds > 24 {
            return Err(bad("the key takes too long to make"));
        }
        if let Some((_, k)) = self.0.iter().find(|(id, _)| *id == (rounds, *salt)) {
            return Ok(k.clone());
        }
        let mac = Hmac::new(password.as_bytes());
        let mut step = mac.of(&[&salt[..], &[0, 0, 0, 1]].concat());
        let mut sum = step;
        let mut run = |times: u32| {
            for _ in 0..times {
                step = mac.of(&step);
                sum.iter_mut().zip(step).for_each(|(a, b)| *a ^= b);
            }
            sum
        };
        let aes = run((1 << rounds) - 1);
        let hash = run(16);
        let mut check = [0; 8];
        run(16).iter().enumerate().for_each(|(i, b)| check[i % 8] ^= b);
        let key = std::rc::Rc::new(Key { aes, hash, check });
        self.0.push(((rounds, *salt), key.clone()));
        Ok(key)
    }
}

/// AES in the mode that adds the block before.
struct Decrypted<R> {
    data: R,
    aes: aes::Aes256,
    before: [u8; 16],
    ready: Vec<u8>,
    at: usize,
    /// How much is read at once.
    step: u64,
}

impl<R: Read> Decrypted<R> {
    fn new(data: R, key: &[u8; 32], iv: [u8; 16], step: u64) -> Self {
        Decrypted { data, aes: aes::Aes256::new(&(*key).into()), before: iv, ready: Vec::new(), at: 0, step }
    }
}

impl<R: Read> Read for Decrypted<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at == self.ready.len() {
            self.ready.clear();
            self.at = 0;
            self.data.by_ref().take(self.step).read_to_end(&mut self.ready)?;
            // What is not a whole block cannot belong to the data.
            self.ready.truncate(self.ready.len() / 16 * 16);
            for block in self.ready.chunks_exact_mut(16) {
                let sealed: [u8; 16] = (&*block).try_into().unwrap();
                let mut b = sealed.into();
                self.aes.decrypt_block(&mut b);
                block.iter_mut().zip(b.iter().zip(self.before)).for_each(|(to, (a, x))| *to = a ^ x);
                self.before = sealed;
            }
        }
        let n = buf.len().min(self.ready.len() - self.at);
        buf[..n].copy_from_slice(&self.ready[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

// ---------------------------------------------------------------- Headers

struct Fields<'a>(&'a [u8]);

impl<'a> Fields<'a> {
    fn take(&mut self, n: usize) -> io::Result<&'a [u8]> {
        let (a, b) = self.0.split_at_checked(n).ok_or_else(|| bad("a header is too short"))?;
        self.0 = b;
        Ok(a)
    }

    fn array<const N: usize>(&mut self) -> io::Result<[u8; N]> {
        Ok(self.take(N)?.try_into().unwrap())
    }

    fn u32(&mut self) -> io::Result<u32> {
        Ok(u32::from_le_bytes(self.array()?))
    }

    /// Seven bits in every byte, the lowest first.
    fn number(&mut self) -> io::Result<u64> {
        let mut n = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.take(1)?[0];
            n |= ((b & 0x7f) as u64).wrapping_shl(shift);
            if b & 0x80 == 0 {
                return Ok(n);
            }
        }
        Err(bad("a number is too long"))
    }

    fn size(&mut self) -> io::Result<usize> {
        usize::try_from(self.number()?).map_err(|_| bad("a size is too large"))
    }

    fn text(&mut self) -> io::Result<String> {
        let n = self.size()?;
        Ok(String::from_utf8_lossy(self.take(n)?).into_owned())
    }
}

/// 100 ns since 1601.
fn windows_time(t: u64) -> Option<SystemTime> {
    let since = t.checked_sub(116_444_736_000_000_000)?;
    SystemTime::UNIX_EPOCH.checked_add(Duration::new(since / 10_000_000, (since % 10_000_000) as u32 * 100))
}

fn file_header(mut f: Fields, mut extra: Fields, flags: u64, at: u64, packed: u64) -> io::Result<Member> {
    let kind = f.number()?;
    let size = f.number()?;
    let attributes = f.number()?;
    let mut modified = match kind & 2 != 0 {
        true => Some(SystemTime::UNIX_EPOCH + Duration::from_secs(f.u32()?.into())),
        false => None,
    };
    let crc = if kind & 4 != 0 { Some(f.u32()?) } else { None };
    let how = f.number()?;
    let unix = f.number()? == 1;
    let path = crate::archive::norm(&f.text()?);
    let version = how & 0x3f;
    if version > 1 {
        return Err(io::Error::new(io::ErrorKind::Unsupported, tr("The archive was made by a newer version of its program")));
    }
    let power = how >> 10 & if version == 0 { 0xf } else { 0x1f };
    let mut dictionary = (128u64 << 10) << power;
    if version == 1 {
        dictionary += dictionary / 32 * (how >> 15 & 0x1f);
    }
    let mut m = Member {
        part: Part {
            item: Item { path, is_dir: kind & 1 != 0, size, modified: None },
            mode: (unix && kind & 1 == 0).then_some(attributes as u32),
            link: None,
        },
        copy_of: None,
        secret: None,
        at,
        packed,
        known_size: kind & 8 == 0,
        crc,
        hash: None,
        method: if packed == 0 { 0 } else { (how >> 7 & 7) as u8 },
        dictionary,
        solid: how & 0x40 != 0,
        wide: version == 1 && how & 0x100000 == 0,
        split: flags & 0x18 != 0,
    };
    while !extra.0.is_empty() {
        let n = extra.size()?;
        let mut x = Fields(extra.take(n)?);
        match x.number()? {
            1 => {
                if x.number()? != 0 {
                    return Err(bad("unknown encryption"));
                }
                let flags = x.number()?;
                m.secret = Some(Secret {
                    rounds: x.take(1)?[0],
                    salt: x.array()?,
                    iv: x.array()?,
                    check: if flags & 1 != 0 { checked(x.array()?) } else { None },
                    mixed: flags & 2 != 0,
                });
            }
            2 if x.number()? == 0 => m.hash = Some(x.array()?),
            3 => {
                let flags = x.number()?;
                if flags & 2 != 0 {
                    modified = match flags & 1 != 0 {
                        true => Some(SystemTime::UNIX_EPOCH + Duration::from_secs(x.u32()?.into())),
                        false => windows_time(u64::from_le_bytes(x.array()?)),
                    };
                }
            }
            5 => {
                let kind = x.number()?;
                let _ = x.number()?;
                let to = x.text()?;
                match kind {
                    0..4 => m.part.link = Some(to),
                    _ => m.copy_of = Some(crate::archive::norm(&to)),
                }
            }
            _ => {}
        }
    }
    m.part.item.modified = modified;
    Ok(m)
}

/// The value has a checksum of its own. If that is wrong, the value says nothing.
fn checked(value: [u8; 12]) -> Option<[u8; 8]> {
    let check: [u8; 8] = value[..8].try_into().unwrap();
    (Sha256::digest(check)[..4] == value[8..]).then_some(check)
}

fn need_password() -> io::Error {
    io::Error::other(NeedPassword(None))
}

impl Rar {
    pub fn open(path: &Path, password: Option<String>) -> io::Result<Rar> {
        let mut rar = Rar {
            file: BufReader::with_capacity(1 << 16, File::open(path)?),
            members: Vec::new(),
            password: password.filter(|p| !p.is_empty()),
            keys: Keys::default(),
        };
        rar.read_headers()?;
        Ok(rar)
    }

    fn read_headers(&mut self) -> io::Result<()> {
        let end = self.file.seek(SeekFrom::End(0))?;
        self.file.rewind()?;
        let mut start = [0; 8];
        self.file.read_exact(&mut start)?;
        if start != SIGNATURE {
            return Err(bad("this is not such an archive"));
        }
        let mut at = 8u64;
        let mut key: Option<std::rc::Rc<Key>> = None;
        while at < end {
            self.file.seek(SeekFrom::Start(at))?;
            let mut head = Vec::new();
            let length = match &key {
                Some(k) => {
                    let mut iv = [0; 16];
                    self.file.read_exact(&mut iv)?;
                    let mut plain = Decrypted::new(&mut self.file, &k.aes, iv, 256);
                    16 + one_header(&mut plain, &mut head)?.next_multiple_of(16)
                }
                None => one_header(&mut self.file, &mut head)?,
            };
            at += length as u64;
            let mut f = Fields(&head);
            let kind = f.number()?;
            let flags = f.number()?;
            let extra = if flags & 1 != 0 { f.size()? } else { 0 };
            let data = if flags & 2 != 0 { f.number()? } else { 0 };
            let own = f.0.len().checked_sub(extra).ok_or_else(|| bad("a header is too short"))?;
            let (own, extra) = f.0.split_at(own);
            match kind {
                2 => self.members.push(file_header(Fields(own), Fields(extra), flags, at, data)?),
                4 => {
                    let mut f = Fields(own);
                    if f.number()? != 0 {
                        return Err(bad("unknown encryption"));
                    }
                    let flags = f.number()?;
                    let rounds = f.take(1)?[0];
                    let salt = f.array()?;
                    let check = if flags & 1 != 0 { checked(f.array()?) } else { None };
                    let password = self.password.as_deref().ok_or_else(need_password)?;
                    let k = self.keys.get(password, rounds, &salt)?;
                    if check.is_some_and(|c| c != k.check) {
                        return Err(need_password());
                    }
                    key = Some(k);
                }
                5 => {
                    self.name_sizes();
                    return Ok(());
                }
                _ => {}
            }
            at = at.checked_add(data).ok_or_else(|| bad("a size is too large"))?;
        }
        // The last header is missing, so something has been cut off.
        Err(io::ErrorKind::UnexpectedEof.into())
    }

    /// A copy tells only what it is a copy of.
    fn name_sizes(&mut self) {
        for i in 0..self.members.len() {
            let Some(to) = &self.members[i].copy_of else { continue };
            let first = self.members[..i].iter().find(|m| m.part.item.path == *to);
            if let Some(size) = first.map(|m| m.part.item.size) {
                self.members[i].part.item.size = size;
            }
        }
    }

    /// Gives the wanted files with their contents one after another until the
    /// function says `false`.
    pub fn each(
        &mut self,
        wanted: &dyn Fn(&Part) -> bool,
        give: &mut dyn FnMut(&Part, &mut dyn Read) -> io::Result<bool>,
    ) -> io::Result<()> {
        let members = std::mem::take(&mut self.members);
        let res = self.run(&members, &|m| wanted(&m.part), give);
        self.members = members;
        res
    }

    fn run(
        &mut self,
        all: &[Member],
        wanted: &dyn Fn(&Member) -> bool,
        give: &mut dyn FnMut(&Part, &mut dyn Read) -> io::Result<bool>,
    ) -> io::Result<()> {
        let mut unpack = Unpack::default();
        for (i, m) in all.iter().enumerate() {
            if m.copy_of.is_some() {
                continue;
            }
            let picked = wanted(m);
            if !picked && !is_needed(all, i, wanted) {
                continue;
            }
            if m.part.item.is_dir || m.part.link.is_some() {
                if !give(&m.part, &mut io::empty())? {
                    return Ok(());
                }
                continue;
            }
            let mut data = self.contents(m, all, i, &mut unpack)?;
            if picked && !give(&m.part, &mut data)? {
                return Ok(());
            }
            // The next one may need what comes at the end of this one.
            if is_needed(all, i, wanted) {
                io::copy(&mut data, &mut io::sink())?;
            }
        }
        // The same contents again under other names.
        for m in all {
            let Some(to) = m.copy_of.as_ref().filter(|_| wanted(m)) else { continue };
            let place = |to: &str| all.iter().position(|o| o.part.item.path == to).ok_or_else(|| bad("a file is missing"));
            let mut i = place(to)?;
            // One copy may stand for another.
            for _ in 0..8 {
                let Some(to) = &all[i].copy_of else { break };
                i = place(to)?;
            }
            let mut unpack = Unpack::default();
            for (k, before) in all[..i].iter().enumerate() {
                if before.method > 0 && is_needed(all, k, &|o| std::ptr::eq(o, &all[i])) {
                    io::copy(&mut self.contents(before, all, k, &mut unpack)?, &mut io::sink())?;
                }
            }
            let mut data = self.contents(&all[i], all, i, &mut unpack)?;
            if !give(&m.part, &mut data)? {
                return Ok(());
            }
        }
        Ok(())
    }

    fn contents<'a>(&'a mut self, m: &Member, all: &[Member], i: usize, unpack: &'a mut Unpack) -> io::Result<Contents<'a>> {
        if m.split {
            return Err(io::Error::new(io::ErrorKind::Unsupported, tr("The archive consists of several files, this is not supported")));
        }
        let mut mix = None;
        self.file.seek(SeekFrom::Start(m.at))?;
        let data = (&mut self.file).take(m.packed);
        let data: Box<dyn Read + 'a> = match &m.secret {
            None => Box::new(data),
            Some(s) => {
                let password = self.password.as_deref().ok_or_else(need_password)?;
                let key = self.keys.get(password, s.rounds, &s.salt)?;
                if s.check.is_some_and(|c| c != key.check) {
                    return Err(need_password());
                }
                mix = s.mixed.then_some(key.hash);
                Box::new(Decrypted::new(data, &key.aes, s.iv, 1 << 16))
            }
        };
        let source = if m.method == 0 {
            Source::Stored(data)
        } else {
            unpack.begin(m.solid, memory(all, i), m.wide)?;
            Source::Packed(data, unpack)
        };
        Ok(Contents {
            source,
            left: m.known_size.then_some(m.part.item.size),
            crc: m.crc.map(|c| (crc32fast::Hasher::new(), c)),
            hash: m.hash.map(|h| (Blake::new(), h)),
            mix,
            unsure: m.secret.as_ref().is_some_and(|s| s.check.is_none()),
            done: false,
        })
    }
}

/// Whether a later file that is wanted goes on with the dictionary of this one.
fn is_needed(all: &[Member], i: usize, wanted: &dyn Fn(&Member) -> bool) -> bool {
    let rest = all[i + 1..].iter().filter(|m| m.method > 0);
    rest.take_while(|m| m.solid).any(|m| m.copy_of.is_none() && wanted(m))
}

/// The size of the window. Nothing can refer to more than all files that belong
/// together, and the largest filter must have room.
fn memory(all: &[Member], i: usize) -> u64 {
    let packed = |m: &&Member| m.method > 0;
    let mut group = vec![&all[i]];
    if all[i].solid {
        for m in all[..i].iter().rev().filter(packed) {
            group.push(m);
            if !m.solid {
                break;
            }
        }
    }
    group.extend(all[i + 1..].iter().filter(packed).take_while(|m| m.solid));
    let size = |m: &&Member| if m.known_size { m.part.item.size } else { u64::MAX };
    let sum = group.iter().map(size).fold(0, u64::saturating_add);
    let most = group.iter().map(|m| m.dictionary).max().unwrap_or(0);
    most.max(2 * FILTERED as u64).min(sum).max(1 << 17)
}

/// Reads one header without its checksum and size; tells how long all of it is.
fn one_header(r: &mut dyn Read, head: &mut Vec<u8>) -> io::Result<usize> {
    let mut crc = [0; 4];
    r.read_exact(&mut crc)?;
    let mut hash = crc32fast::Hasher::new();
    let (mut size, mut n) = (0usize, 0);
    loop {
        let mut b = [0];
        r.read_exact(&mut b)?;
        hash.update(&b);
        size |= ((b[0] & 0x7f) as usize) << (7 * n);
        n += 1;
        if b[0] & 0x80 == 0 {
            break;
        }
        if n == 3 {
            return Err(bad("a header is too long"));
        }
    }
    r.take(size as u64).read_to_end(head)?;
    hash.update(head);
    if head.len() < size {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    if hash.finalize() != u32::from_le_bytes(crc) {
        return Err(bad("the checksum of a header is wrong"));
    }
    Ok(4 + n + size)
}

// ---------------------------------------------------------------- Contents

enum Source<'a> {
    Stored(Box<dyn Read + 'a>),
    Packed(Box<dyn Read + 'a>, &'a mut Unpack),
}

struct Contents<'a> {
    source: Source<'a>,
    left: Option<u64>,
    crc: Option<(crc32fast::Hasher, u32)>,
    hash: Option<(Blake, [u8; 32])>,
    /// The key that the checksums are mixed with.
    mix: Option<[u8; 32]>,
    /// The password may be wrong.
    unsure: bool,
    done: bool,
}

impl Contents<'_> {
    fn verify(&mut self) -> io::Result<()> {
        let mac = self.mix.map(|k| Hmac::new(&k));
        let crc = self.crc.take().is_none_or(|(h, right)| {
            let sum = h.finalize();
            let Some(mac) = &mac else { return sum == right };
            let mixed = mac.of(&sum.to_le_bytes());
            mixed.chunks_exact(4).fold(0, |x, c| x ^ u32::from_le_bytes(c.try_into().unwrap())) == right
        });
        let hash = self.hash.take().is_none_or(|(h, right)| {
            let sum = h.finish();
            mac.as_ref().map_or(sum, |m| m.of(&sum)) == right
        });
        match crc && hash && self.left.is_none_or(|n| n == 0) {
            true => Ok(()),
            false if self.unsure => Err(need_password()),
            false => Err(bad("the checksum of a file is wrong")),
        }
    }
}

impl Read for Contents<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.done || buf.is_empty() {
            return Ok(0);
        }
        let most = self.left.map_or(buf.len(), |n| n.min(buf.len() as u64) as usize);
        let n = match &mut self.source {
            Source::Stored(r) => r.read(&mut buf[..most]),
            // The next file goes on where this one really ends.
            Source::Packed(r, u) if most == 0 => match u.read(r, &mut [0]) {
                Ok(1..) => Err(bad("a file is longer than it should be")),
                n => n,
            },
            Source::Packed(r, u) => u.read(r, &mut buf[..most]),
        };
        // With a wrong password the data make no sense.
        let n = match n {
            Err(e) if self.unsure && matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof) => {
                return Err(need_password());
            }
            n => n?,
        };
        if n == 0 {
            self.done = true;
            self.verify()?;
            return Ok(0);
        }
        self.left = self.left.map(|l| l - n as u64);
        if let Some((h, _)) = &mut self.crc {
            h.update(&buf[..n]);
        }
        if let Some((h, _)) = &mut self.hash {
            h.update(&buf[..n]);
        }
        Ok(n)
    }
}

// ---------------------------------------------------------------- Unpacking

/// Reads bits of one block, the highest first.
#[derive(Default)]
struct Bits {
    data: Vec<u8>,
    at: usize,
    end: usize,
}

impl Bits {
    /// The next bits at the top of the number; at least 25 of them are right.
    #[inline]
    fn peek(&self) -> u32 {
        let i = self.at >> 3;
        let word = u64::from_be_bytes(self.data[i..i + 8].try_into().unwrap());
        (word << (self.at & 7) >> 32) as u32
    }

    #[inline]
    fn take(&mut self, n: u32) -> u32 {
        if n == 0 {
            return 0;
        }
        let v = self.peek() >> (32 - n);
        self.skip(n);
        v
    }

    #[inline]
    fn skip(&mut self, n: u32) {
        // A damaged block must not lead behind the data.
        self.at = (self.at + n as usize).min(self.data.len() * 8 - 64);
    }

    fn is_over(&self) -> bool {
        self.at >= self.end
    }
}

const QUICK: u32 = 10;

/// Finds the symbol for the next bits.
#[derive(Clone, Default)]
struct Codes {
    /// The first code that is longer than so many bits, in 16 bits.
    limit: [u32; 16],
    first: [u32; 16],
    symbols: Vec<u16>,
    /// Symbol and length by the first bits; 0 if the code is longer.
    quick: Vec<(u16, u8)>,
}

impl Codes {
    fn new(lengths: &[u8]) -> Codes {
        let mut count = [0u32; 16];
        lengths.iter().for_each(|l| count[*l as usize] += 1);
        count[0] = 0;
        let mut c = Codes { symbols: Vec::with_capacity(lengths.len()), quick: vec![(0, 0); 1 << QUICK], ..Default::default() };
        let (mut code, mut at) = (0u32, 0u32);
        for l in 1..16 {
            code <<= 1;
            c.first[l] = at.wrapping_sub(code);
            code += count[l];
            at += count[l];
            c.limit[l] = code << (16 - l);
        }
        for l in 1..16u8 {
            c.symbols.extend((0..lengths.len()).filter(|i| lengths[*i] == l).map(|i| i as u16));
        }
        for i in 0..1u32 << QUICK {
            if let Some((s, l)) = c.slow(i << (16 - QUICK)).filter(|f| f.1 <= QUICK as u8) {
                c.quick[i as usize] = (s, l);
            }
        }
        c
    }

    /// `bits`: the next 16.
    fn slow(&self, bits: u32) -> Option<(u16, u8)> {
        let l = (1..16).find(|l| bits < self.limit[*l])?;
        let i = self.first[l].wrapping_add(bits >> (16 - l));
        self.symbols.get(i as usize).map(|s| (*s, l as u8))
    }

    #[inline]
    fn next(&self, bits: &mut Bits) -> io::Result<usize> {
        let top = bits.peek() >> 16;
        let Some(&(symbol, length)) = self.quick.get((top >> (16 - QUICK)) as usize) else { return Err(bad("there is no table")) };
        if length > 0 {
            bits.skip(length as u32);
            return Ok(symbol as usize);
        }
        let (symbol, length) = self.slow(top).ok_or_else(|| bad("a code is wrong"))?;
        bits.skip(length as u32);
        Ok(symbol as usize)
    }
}

#[derive(Clone, Copy, Debug)]
struct Filter {
    kind: u32,
    channels: usize,
    /// Counted from the beginning of all that has been unpacked.
    from: u64,
    size: usize,
}

const LITERALS: usize = 306;
const LOW: usize = 16;
const REPEAT: usize = 44;
/// The block that a filter needs is not larger.
const FILTERED: usize = 4 << 20;

#[derive(Default)]
struct Unpack {
    window: Vec<u8>,
    /// Bytes that have been unpacked into the window, and those that were given away.
    made: u64,
    given: u64,
    /// Where the current file starts.
    start: u64,
    old: [u64; 4],
    last: usize,
    codes: [Codes; 4],
    has_codes: bool,
    wide: bool,
    bits: Bits,
    /// No block comes after this one.
    is_last: bool,
    finished: bool,
    filters: std::collections::VecDeque<Filter>,
    ready: Vec<u8>,
    at: usize,
}

fn slot_to_length(slot: usize, bits: &mut Bits) -> usize {
    if slot < 8 {
        return 2 + slot;
    }
    let n = (slot / 4 - 1) as u32;
    2 + ((4 | slot & 3) << n) + bits.take(n) as usize
}

fn too_large(size: u64) -> io::Error {
    let text = format!("{}: {}", tr("This archive needs too much memory"), crate::format::human(size));
    io::Error::new(io::ErrorKind::OutOfMemory, text)
}

impl Unpack {
    fn begin(&mut self, solid: bool, dictionary: u64, wide: bool) -> io::Result<()> {
        if dictionary > MOST {
            return Err(too_large(dictionary));
        }
        let size = dictionary.next_power_of_two() as usize;
        if !solid || self.window.is_empty() {
            let window = std::mem::take(&mut self.window);
            *self = Unpack { window, ..Default::default() };
            if self.window.len() < size {
                self.window = Vec::new();
                // Without this the program would end if there is no memory.
                self.window.try_reserve_exact(size).map_err(|_| too_large(dictionary))?;
                self.window = Vec::new();
                self.window = vec![0; size];
            }
        } else if self.window.len() < size {
            return Err(bad("the dictionary has grown"));
        }
        self.wide = wide;
        (self.start, self.given) = (self.made, self.made);
        (self.is_last, self.finished) = (false, false);
        self.bits = Bits::default();
        self.filters.clear();
        self.ready.clear();
        self.at = 0;
        Ok(())
    }

    fn read(&mut self, data: &mut dyn Read, buf: &mut [u8]) -> io::Result<usize> {
        while self.at == self.ready.len() {
            self.ready.clear();
            self.at = 0;
            if self.finished {
                return Ok(0);
            }
            self.decode(data)?;
            self.flush()?;
        }
        let n = buf.len().min(self.ready.len() - self.at);
        buf[..n].copy_from_slice(&self.ready[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }

    /// Unpacks until there is something to give away.
    fn decode(&mut self, data: &mut dyn Read) -> io::Result<()> {
        // What waits must not be overwritten.
        let room = (self.window.len() / 2).min(1 << 20) as u64;
        let begun = self.filters.front().filter(|f| f.from <= self.given);
        let waits = begun.map_or(0, |f| (f.from + f.size as u64).saturating_sub(self.given));
        let goal = self.given + room.max(waits);
        while self.made < goal {
            if self.bits.is_over() && !self.next_block(data)? {
                self.finished = true;
                return Ok(());
            }
            if self.bits.is_over() {
                continue;
            }
            self.step()?;
        }
        Ok(())
    }

    fn next_block(&mut self, data: &mut dyn Read) -> io::Result<bool> {
        if self.is_last {
            return Ok(false);
        }
        let mut head = [0u8; 2];
        data.read_exact(&mut head)?;
        let count = (head[0] >> 3 & 3) as usize + 1;
        if count == 4 {
            return Err(bad("the head of a block is wrong"));
        }
        let mut size = [0u8; 4];
        data.read_exact(&mut size[..count])?;
        if size.iter().fold(0x5a ^ head[0], |a, b| a ^ b) != head[1] {
            return Err(bad("the checksum of a block is wrong"));
        }
        let size = u32::from_le_bytes(size) as usize;
        let b = &mut self.bits;
        b.data.clear();
        data.take(size as u64).read_to_end(&mut b.data)?;
        if b.data.len() < size {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        b.data.extend([0; 16]);
        b.at = 0;
        b.end = (size * 8 + (head[0] & 7) as usize + 1).saturating_sub(8);
        self.is_last = head[0] & 0x40 != 0;
        if head[0] & 0x80 != 0 {
            self.read_codes()?;
        } else if !self.has_codes {
            return Err(bad("there is no table"));
        }
        Ok(true)
    }

    fn read_codes(&mut self) -> io::Result<()> {
        let b = &mut self.bits;
        let mut lengths = [0u8; 20];
        let mut i = 0;
        while i < 20 {
            let n = b.take(4) as u8;
            if n == 15 {
                match b.take(4) as usize {
                    0 => lengths[i] = 15,
                    zeros => i += zeros + 1,
                }
            } else {
                lengths[i] = n;
            }
            i += 1;
        }
        let codes = Codes::new(&lengths);
        let distances = if self.wide { 80 } else { 64 };
        let total = LITERALS + distances + LOW + REPEAT;
        let mut table: Vec<u8> = Vec::with_capacity(total);
        while table.len() < total {
            let n = codes.next(b)?;
            let (value, times) = match n {
                0..16 => (n as u8, 1),
                16 | 17 => {
                    let before = *table.last().ok_or_else(|| bad("a table is wrong"))?;
                    (before, if n == 16 { b.take(3) + 3 } else { b.take(7) + 11 })
                }
                18 => (0, b.take(3) + 3),
                _ => (0, b.take(7) + 11),
            };
            let times = (times as usize).min(total - table.len());
            table.resize(table.len() + times, value);
        }
        let (a, rest) = table.split_at(LITERALS);
        let (d, rest) = rest.split_at(distances);
        let (l, r) = rest.split_at(LOW);
        self.codes = [a, d, l, r].map(Codes::new);
        self.has_codes = true;
        Ok(())
    }

    #[inline]
    fn step(&mut self) -> io::Result<()> {
        let mask = self.window.len() - 1;
        let symbol = self.codes[0].next(&mut self.bits)?;
        match symbol {
            0..256 => {
                self.window[self.made as usize & mask] = symbol as u8;
                self.made += 1;
                Ok(())
            }
            256 => self.read_filter(),
            257 => match self.last {
                0 => Ok(()),
                n => self.copy(n, self.old[0]),
            },
            258..262 => {
                let i = symbol - 258;
                self.old[..=i].rotate_right(1);
                let slot = self.codes[3].next(&mut self.bits)?;
                self.last = slot_to_length(slot, &mut self.bits);
                self.copy(self.last, self.old[0])
            }
            _ => {
                let mut length = slot_to_length(symbol - 262, &mut self.bits);
                let slot = self.codes[1].next(&mut self.bits)? as u64;
                let mut distance = 1 + slot;
                if slot >= 4 {
                    let n = (slot / 2 - 1) as u32;
                    distance = 1 + ((2 | slot & 1) << n);
                    if n >= 4 {
                        // The lowest four bits have codes of their own.
                        let high = n - 4;
                        let mut top = 0u64;
                        let first = high.min(20);
                        top |= (self.bits.take(first) as u64) << (high - first);
                        top |= self.bits.take(high - first) as u64;
                        distance += top << 4;
                        distance += self.codes[2].next(&mut self.bits)? as u64;
                    } else {
                        distance += self.bits.take(n) as u64;
                    }
                }
                length += [0x100, 0x2000, 0x40000].iter().filter(|d| distance > **d).count();
                self.old.rotate_right(1);
                self.old[0] = distance;
                self.last = length;
                self.copy(length, distance)
            }
        }
    }

    #[inline]
    fn copy(&mut self, length: usize, distance: u64) -> io::Result<()> {
        if distance == 0 || distance > self.made || distance > self.window.len() as u64 {
            return Err(bad("a distance is wrong"));
        }
        let mask = self.window.len() - 1;
        let to = self.made as usize & mask;
        let from = (self.made - distance) as usize & mask;
        let most = self.window.len() - length;
        if to < most && from < most && distance as usize >= length {
            self.window.copy_within(from..from + length, to);
        } else {
            for i in 0..length {
                self.window[(to + i) & mask] = self.window[(from + i) & mask];
            }
        }
        self.made += length as u64;
        Ok(())
    }

    fn read_filter(&mut self) -> io::Result<()> {
        let b = &mut self.bits;
        let mut number = || {
            let bytes = b.take(2) + 1;
            (0..bytes).fold(0u32, |n, i| n | b.take(8) << (8 * i))
        };
        let from = self.made + number() as u64;
        let size = number() as usize;
        let kind = b.take(3);
        let channels = if kind == 0 { b.take(5) as usize + 1 } else { 0 };
        if size > FILTERED || size > self.window.len() || self.filters.len() > 8192 {
            return Err(bad("a filter is wrong"));
        }
        if self.filters.back().is_some_and(|f| from < f.from + f.size as u64) {
            return Err(bad("filters overlap"));
        }
        if size > 0 {
            self.filters.push_back(Filter { kind, channels, from, size });
        }
        Ok(())
    }

    fn plain(&mut self, until: u64) {
        let mask = self.window.len() - 1;
        while self.given < until {
            let from = self.given as usize & mask;
            let n = ((until - self.given) as usize).min(self.window.len() - from);
            self.ready.extend_from_slice(&self.window[from..from + n]);
            self.given += n as u64;
        }
    }

    /// Gives away what is ready; filters need their whole block.
    fn flush(&mut self) -> io::Result<()> {
        if self.made - self.given > self.window.len() as u64 {
            return Err(bad("a filter is wrong"));
        }
        while let Some(&f) = self.filters.front() {
            if f.from >= self.made {
                break;
            }
            self.plain(f.from);
            let end = f.from + f.size as u64;
            if end > self.made {
                return if self.finished { Err(bad("a filter is wrong")) } else { Ok(()) };
            }
            let before = self.ready.len();
            self.plain(end);
            let place = f.from - self.start;
            apply(f, &mut self.ready[before..], place as u32);
            self.filters.pop_front();
        }
        let next = self.filters.front().map_or(self.made, |f| f.from.min(self.made));
        self.plain(next);
        Ok(())
    }
}

/// Undoes what was done to pack programs and pictures better.
fn apply(f: Filter, data: &mut [u8], place: u32) {
    let get = |d: &[u8], i: usize| u32::from_le_bytes(d[i..i + 4].try_into().unwrap());
    match f.kind {
        0 => {
            let source = data.to_vec();
            let mut bytes = source.iter();
            for channel in 0..f.channels {
                let mut before = 0u8;
                for i in (channel..data.len()).step_by(f.channels) {
                    before = before.wrapping_sub(*bytes.next().unwrap());
                    data[i] = before;
                }
            }
        }
        1 | 2 => {
            const SIZE: u32 = 0x100_0000;
            let mut i = 0;
            while i + 4 < data.len() {
                let b = data[i];
                i += 1;
                if b != 0xe8 && !(f.kind == 2 && b == 0xe9) {
                    continue;
                }
                let offset = place.wrapping_add(i as u32) % SIZE;
                let address = get(data, i);
                if address >> 31 != 0 {
                    if address.wrapping_add(offset) >> 31 == 0 {
                        data[i..i + 4].copy_from_slice(&address.wrapping_add(SIZE).to_le_bytes());
                    }
                } else if address.wrapping_sub(SIZE) >> 31 != 0 {
                    data[i..i + 4].copy_from_slice(&address.wrapping_sub(offset).to_le_bytes());
                }
                i += 4;
            }
        }
        3 => {
            for i in (0..data.len().saturating_sub(3)).step_by(4) {
                if data[i + 3] == 0xeb {
                    let offset = get(data, i) & 0xff_ffff;
                    let new = offset.wrapping_sub(place.wrapping_add(i as u32) / 4);
                    data[i..i + 3].copy_from_slice(&new.to_le_bytes()[..3]);
                }
            }
        }
        _ => {}
    }
}

// ---------------------------------------------------------------- BLAKE2sp

/// One part of the hash: eight of them take the data in turns, a ninth takes theirs.
#[derive(Clone)]
struct Leaf {
    state: [u32; 8],
    block: [u8; 64],
    used: usize,
    count: u64,
    last: bool,
}

const START: [u32; 8] =
    [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19];

const ORDER: [[u8; 16]; 10] = [
    [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
    [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
    [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
    [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
    [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
    [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
    [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
    [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
    [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
    [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];

impl Leaf {
    fn new(depth: u32, number: u32, last: bool) -> Leaf {
        let mut state = START;
        // 32 bytes, eight leaves, two levels.
        state[0] ^= 32 | 8 << 16 | 2 << 24;
        state[2] ^= number;
        state[3] ^= depth << 16 | 32 << 24;
        Leaf { state, block: [0; 64], used: 0, count: 0, last }
    }

    fn update(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            // The last block is treated in another way.
            if self.used == 64 {
                self.compress(false);
            }
            let n = data.len().min(64 - self.used);
            self.block[self.used..self.used + n].copy_from_slice(&data[..n]);
            self.used += n;
            data = &data[n..];
        }
    }

    fn compress(&mut self, end: bool) {
        self.count += self.used as u64;
        self.block[self.used..].fill(0);
        let word = |i: usize| u32::from_le_bytes(self.block[i * 4..i * 4 + 4].try_into().unwrap());
        let m: [u32; 16] = std::array::from_fn(word);
        let mut v = [0; 16];
        v[..8].copy_from_slice(&self.state);
        v[8..].copy_from_slice(&START);
        v[12] ^= self.count as u32;
        v[13] ^= (self.count >> 32) as u32;
        if end {
            v[14] = !v[14];
            if self.last {
                v[15] = !v[15];
            }
        }
        for order in &ORDER {
            for i in 0..8 {
                let (a, b, c, d) = match i {
                    0..4 => (i, i + 4, i + 8, i + 12),
                    _ => (i - 4, 4 + (i - 3) % 4, 8 + (i - 2) % 4, 12 + (i - 1) % 4),
                };
                let [x, y] = [0, 1].map(|k| m[order[i * 2 + k] as usize]);
                v[a] = v[a].wrapping_add(v[b]).wrapping_add(x);
                v[d] = (v[d] ^ v[a]).rotate_right(16);
                v[c] = v[c].wrapping_add(v[d]);
                v[b] = (v[b] ^ v[c]).rotate_right(12);
                v[a] = v[a].wrapping_add(v[b]).wrapping_add(y);
                v[d] = (v[d] ^ v[a]).rotate_right(8);
                v[c] = v[c].wrapping_add(v[d]);
                v[b] = (v[b] ^ v[c]).rotate_right(7);
            }
        }
        for i in 0..8 {
            self.state[i] ^= v[i] ^ v[i + 8];
        }
        self.used = 0;
    }

    fn finish(mut self) -> [u8; 32] {
        self.compress(true);
        let mut out = [0; 32];
        out.chunks_exact_mut(4).zip(self.state).for_each(|(o, s)| o.copy_from_slice(&s.to_le_bytes()));
        out
    }
}

struct Blake {
    leaves: Vec<Leaf>,
    at: usize,
}

impl Blake {
    fn new() -> Blake {
        Blake { leaves: (0..8).map(|i| Leaf::new(0, i, i == 7)).collect(), at: 0 }
    }

    fn update(&mut self, mut data: &[u8]) {
        while !data.is_empty() {
            let n = data.len().min(64 - self.at % 64);
            self.leaves[self.at / 64].update(&data[..n]);
            self.at = (self.at + n) % 512;
            data = &data[n..];
        }
    }

    fn finish(self) -> [u8; 32] {
        let mut root = Leaf::new(1, 0, true);
        for l in self.leaves {
            root.update(&l.finish());
        }
        root.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes() {
        let show = |b: [u8; 32]| b.map(|b| format!("{b:02x}")).concat();
        let empty = "dd0e891776933f43c7d032b08a917e25741f8aa9a12c12e1cac8801500f2ca4f";
        assert_eq!(show(Blake::new().finish()), empty);
        // The parts in which the data come make no difference.
        let data: Vec<u8> = (0..5000u32).map(|i| (i * 7 >> 3) as u8).collect();
        let sum = |n: usize| {
            let mut b = Blake::new();
            data.chunks(n).for_each(|c| b.update(c));
            b.finish()
        };
        assert!([1, 63, 64, 65, 511, 513, 5000].iter().all(|n| sum(*n) == sum(100)));
        let mac = Hmac::new(b"Jefe").of(b"what do ya want for nothing?");
        assert_eq!(show(mac), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
    }

    /// The parts of an archive, for those that no program here can make.
    fn header(kind: u8, flags: u8, own: &[u8], extra: &[u8], data: usize) -> Vec<u8> {
        let mut body = vec![kind, flags | (!extra.is_empty()) as u8];
        if !extra.is_empty() {
            body.extend(number(extra.len()));
        }
        if flags & 2 != 0 {
            body.extend(number(data));
        }
        body.extend(own);
        body.extend(extra);
        let sized = [number(body.len()), body].concat();
        [crc32fast::hash(&sized).to_le_bytes().to_vec(), sized].concat()
    }

    fn number(mut n: usize) -> Vec<u8> {
        let mut out = Vec::new();
        while n > 127 {
            out.push(n as u8 | 0x80);
            n >>= 7;
        }
        out.push(n as u8);
        out
    }

    struct New<'a> {
        name: &'a str,
        plain: &'a [u8],
        packed: Vec<u8>,
        method: usize,
        solid: bool,
        extra: Vec<u8>,
    }

    fn file(f: &New) -> Vec<u8> {
        let how = f.method << 7 | (f.solid as usize) << 6;
        let own = [
            &[4][..], &number(f.plain.len()), &[0], &crc32fast::hash(f.plain).to_le_bytes(), &number(how), &[0],
            &number(f.name.len()), f.name.as_bytes(),
        ];
        [header(2, 2, &own.concat(), &f.extra, f.packed.len()), f.packed.clone()].concat()
    }

    fn archive(files: &[New]) -> tempfile::NamedTempFile {
        let mut all = SIGNATURE.to_vec();
        all.extend(header(1, 0, &[0], &[], 0));
        files.iter().for_each(|f| all.extend(file(f)));
        all.extend(header(5, 0, &[0], &[], 0));
        let to = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(to.path(), all).unwrap();
        to
    }

    fn contents(path: &Path, password: Option<&str>) -> io::Result<Vec<(String, Vec<u8>)>> {
        let mut out = Vec::new();
        Rar::open(path, password.map(String::from))?.each(&|_| true, &mut |p, data| {
            let mut all = Vec::new();
            data.read_to_end(&mut all)?;
            out.push((p.item.path.clone(), all));
            Ok(true)
        })?;
        Ok(out)
    }

    /// Packs in a very simple way: every symbol that may come has a code of nine bits.
    #[derive(Default)]
    struct Pack(Vec<bool>);

    impl Pack {
        fn put(&mut self, value: usize, bits: u32) {
            (0..bits).rev().for_each(|b| self.0.push(value >> b & 1 == 1));
        }

        /// The lengths of all codes: 9 for the first 306, 6 for the next 64, 4 for 16
        /// and 6 for 44. They are written with codes of three bits.
        fn table(&mut self) {
            let used = [4usize, 6, 9, 16, 17];
            (0..20).for_each(|i| self.put(if used.contains(&i) { 3 } else { 0 }, 4));
            let code = |v: usize| used.iter().position(|u| *u == v).unwrap();
            for (length, mut times) in [(9, 306), (6, 64), (4, 16), (6, 44)] {
                self.put(code(length), 3);
                times -= 1;
                while times > 0 {
                    if times >= 11 {
                        let n = times.min(138);
                        self.put(code(17), 3);
                        self.put(n - 11, 7);
                        times -= n;
                    } else if times >= 3 {
                        self.put(code(16), 3);
                        self.put(times - 3, 3);
                        times = 0;
                    } else {
                        self.put(code(length), 3);
                        times -= 1;
                    }
                }
            }
        }

        fn literals(&mut self, data: &[u8]) {
            data.iter().for_each(|b| self.put(*b as usize, 9));
        }

        fn filter(&mut self, from: usize, size: usize, kind: usize, channels: usize) {
            self.put(256, 9);
            for n in [from, size] {
                self.put(3, 2);
                (0..4).for_each(|i| self.put(n >> (8 * i) & 0xff, 8));
            }
            self.put(kind, 3);
            if kind == 0 {
                self.put(channels - 1, 5);
            }
        }

        fn block(mut self, table: bool, last: bool) -> Vec<u8> {
            let bits = self.0.len();
            self.0.resize(bits.next_multiple_of(8), false);
            let data: Vec<u8> = self.0.chunks(8).map(|c| c.iter().fold(0, |n, b| n << 1 | *b as u8)).collect();
            let flags = ((bits + 7) % 8) as u8 | 2 << 3 | (last as u8) << 6 | (table as u8) << 7;
            let size = &(data.len() as u32).to_le_bytes()[..3];
            let sum = size.iter().fold(0x5a ^ flags, |a, b| a ^ b);
            [&[flags, sum][..], size, &data].concat()
        }
    }

    fn new<'a>(name: &'a str, plain: &'a [u8], packed: Vec<u8>, method: usize) -> New<'a> {
        New { name, plain, packed, method, solid: false, extra: vec![] }
    }

    #[test]
    fn unpacks() {
        // Literals, a copy, the same length again and an older distance.
        let mut p = Pack::default();
        p.table();
        p.literals(b"abcdef");
        // Six bytes from six back: length slot 4, distance slot 4 with one more bit.
        p.put(262 + 4, 9);
        p.put(4, 6);
        p.put(1, 1);
        p.literals(b"x");
        p.put(257, 9);
        p.put(258, 9);
        p.put(1, 6);
        let first = p.block(true, false);
        let mut p = Pack::default();
        p.literals(b"end");
        let whole = b"abcdefabcdefxbcdefxdefend";
        let packed = [first, p.block(false, true)].concat();
        let expected: Vec<u8> = {
            let mut o = b"abcdefabcdefx".to_vec();
            for n in [6, 3] {
                for _ in 0..n {
                    o.push(o[o.len() - 6]);
                }
            }
            o.extend(b"end");
            o
        };
        assert_eq!(expected.len(), whole.len());
        // The next file goes on with the same dictionary.
        let mut p = Pack::default();
        p.put(262 + 1, 9);
        p.put(2, 6);
        let more = New { solid: true, ..new("b", b"end", p.block(false, true), 3) };
        let to = archive(&[new("dir/a", &expected, packed, 3), more, new("c", b"stored", b"stored".to_vec(), 0)]);
        let all = contents(to.path(), None).unwrap();
        assert_eq!(all, [("dir/a".into(), expected), ("b".into(), b"end".to_vec()), ("c".into(), b"stored".to_vec())]);
        // Only the second one is wanted, so the first one is read all the same.
        let mut names = Vec::new();
        Rar::open(to.path(), None)
            .unwrap()
            .each(&|p| p.item.path == "b", &mut |p, d| {
                let mut s = String::new();
                d.read_to_string(&mut s)?;
                names.push((p.item.path.clone(), s));
                Ok(true)
            })
            .unwrap();
        assert_eq!(names, [("b".to_string(), "end".to_string())]);
    }

    #[test]
    fn filters() {
        let pack = |head: &[u8], data: &[u8], kind: usize, channels: usize| {
            let mut p = Pack::default();
            p.table();
            p.literals(head);
            p.filter(1, data.len(), kind, channels);
            p.literals(b"-");
            p.literals(data);
            p.literals(b"tail");
            p.block(true, true)
        };
        // Differences of two channels, one after the other.
        let plain = [10u8, 200, 12, 190, 15, 180];
        let packed = [0u8.wrapping_sub(10), 0u8.wrapping_sub(2), 0u8.wrapping_sub(3), 56, 10, 10];
        let whole = [&b"head-"[..], &plain, b"tail"].concat();
        let to = archive(&[new("delta", &whole, pack(b"head", &packed, 0, 2), 3)]);
        assert_eq!(contents(to.path(), None).unwrap()[0].1, whole);
        // The address of a call was made absolute: it is at 6 and leads 0x20 further.
        let mut plain = vec![0xe8, 0x20, 0, 0, 0, 1, 2, 3, 0xe9, 4, 0, 0, 0, 5];
        let mut packed = plain.clone();
        packed[1] = 0x20 + 6;
        let whole = [&b"head-"[..], &plain, b"tail"].concat();
        let to = archive(&[new("x86", &whole, pack(b"head", &packed, 1, 0), 3)]);
        assert_eq!(contents(to.path(), None).unwrap()[0].1, whole);
        // The other kind also takes jumps: that one is at 5 + 9.
        packed[9] = 4 + 14;
        let to = archive(&[new("x86", &whole, pack(b"head", &packed, 2, 0), 3)]);
        assert_eq!(contents(to.path(), None).unwrap()[0].1, whole);
        // ARM counts in words: the filter starts at 5, the call is at 4 of it.
        plain = vec![1, 2, 3, 4, 0x30, 0, 0, 0xeb];
        packed = plain.clone();
        packed[4] = 0x30 + (5 + 4) / 4;
        let whole = [&b"head-"[..], &plain, b"tail"].concat();
        let to = archive(&[new("arm", &whole, pack(b"head", &packed, 3, 0), 3)]);
        assert_eq!(contents(to.path(), None).unwrap()[0].1, whole);
    }

    #[test]
    fn links_and_copies() {
        let refer = |kind: u8, to: &str| {
            let body = [&[5, kind, 0][..], &number(to.len()), to.as_bytes()].concat();
            [number(body.len()), body].concat()
        };
        let one = |name, kind, to| New { extra: refer(kind, to), ..new(name, b"", vec![], 0) };
        let to = archive(&[new("a", b"text", b"text".to_vec(), 0), one("copy", 5, "a"), one("hard", 4, "copy"), one("soft", 1, "../a")]);
        let mut rar = Rar::open(to.path(), None).unwrap();
        let sizes: Vec<u64> = rar.members.iter().map(|m| m.part.item.size).collect();
        assert_eq!(sizes, [4, 4, 4, 0]);
        let mut all = Vec::new();
        rar.each(&|_| true, &mut |p, d| {
            let mut s = String::new();
            // An empty checksum of a link in this test says nothing.
            d.read_to_string(&mut s)?;
            all.push((p.item.path.clone(), s, p.link.clone()));
            Ok(true)
        })
        .unwrap();
        let expected = [("a", "text", None), ("soft", "", Some("../a")), ("copy", "text", None), ("hard", "text", None)];
        assert_eq!(all, expected.map(|(a, b, c)| (a.to_string(), b.to_string(), c.map(String::from))));
    }

    #[test]
    fn damage_is_noticed() {
        let to = archive(&[new("a", b"some text", b"some text".to_vec(), 0)]);
        let good = std::fs::read(to.path()).unwrap();
        for i in 8..good.len() {
            let mut bad = good.clone();
            bad[i] ^= 0x10;
            std::fs::write(to.path(), &bad).unwrap();
            assert!(contents(to.path(), None).is_err(), "byte {i}");
            std::fs::write(to.path(), &good[..i]).unwrap();
            assert!(contents(to.path(), None).is_err(), "cut at {i}");
        }
        // Nonsense in packed data must not stop the program.
        let mut seed = 7u32;
        for _ in 0..300 {
            let mut p = Pack::default();
            p.table();
            for _ in 0..400 {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                p.put((seed >> 16) as usize & 7, 3);
            }
            let to = archive(&[new("a", &[1; 5000], p.block(true, true), 3)]);
            assert!(contents(to.path(), None).is_err());
        }
    }

    /// An archive from the disk: `RAR` is its path, `PASS` the password.
    #[test]
    #[ignore]
    fn looks_at_one() {
        let path = std::env::var("RAR").unwrap();
        for (name, data) in contents(Path::new(&path), std::env::var("PASS").ok().as_deref()).unwrap() {
            println!("{:>10} {name}", data.len());
        }
    }
}
