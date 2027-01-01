use crate::ops::{describe, Cancelled, Ctx, PumpError};
use crate::{fsutil, tr};
use sha2::Digest;
use crate::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Algo {
    Crc32,
    Md5,
    Sha1,
    Sha256,
    Sha512,
}

impl Algo {
    pub const ALL: [Algo; 5] = [Algo::Crc32, Algo::Md5, Algo::Sha1, Algo::Sha256, Algo::Sha512];

    pub fn name(self) -> &'static str {
        match self {
            Algo::Crc32 => "CRC32 (SFV)",
            Algo::Md5 => "MD5",
            Algo::Sha1 => "SHA-1",
            Algo::Sha256 => "SHA-256",
            Algo::Sha512 => "SHA-512",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Algo::Crc32 => "sfv",
            Algo::Md5 => "md5",
            Algo::Sha1 => "sha1",
            Algo::Sha256 => "sha256",
            Algo::Sha512 => "sha512",
        }
    }

    pub fn from_path(p: &Path) -> Option<Algo> {
        let ext = p.extension()?.to_string_lossy().to_lowercase();
        Self::ALL.into_iter().find(|a| a.extension() == ext)
    }
}

enum Hasher {
    Crc(crc32fast::Hasher),
    Md5(md5::Md5),
    Sha1(sha1::Sha1),
    Sha256(sha2::Sha256),
    Sha512(sha2::Sha512),
}

impl Write for Hasher {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Hasher::Crc(h) => h.update(buf),
            Hasher::Md5(h) => h.update(buf),
            Hasher::Sha1(h) => h.update(buf),
            Hasher::Sha256(h) => h.update(buf),
            Hasher::Sha512(h) => h.update(buf),
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn hash_file(ctx: &mut Ctx, path: &Path, algo: Algo) -> Result<String, PumpError> {
    hash(ctx, &mut File::open(path).map_err(PumpError::Io)?, algo)
}

/// Compares a copy, which is read from the disk and not from the memory, with the original.
/// This tells more than a checksum and needs less time.
pub fn check_copy(ctx: &mut Ctx, src: &Path, copy: &Path) -> Result<(), PumpError> {
    const PART: usize = 1 << 20;
    let fill = |f: &mut dyn Read, buf: &mut Vec<u8>| {
        buf.clear();
        f.take(PART as u64).read_to_end(buf)
    };
    ctx.checks_copy();
    let mut original = File::open(src).map_err(PumpError::Io)?;
    let same = std::thread::scope(|s| {
        // Both are read at the same time.
        let (send, parts) = mpsc::sync_channel::<io::Result<Vec<u8>>>(2);
        s.spawn(move || {
            let mut f = match fsutil::open_uncached(copy) {
                Ok(f) => f,
                Err(e) => {
                    let _ = send.send(Err(e));
                    return;
                }
            };
            loop {
                let mut buf = Vec::with_capacity(PART);
                let part = fill(&mut *f, &mut buf).map(|_| buf);
                let last = !matches!(&part, Ok(p) if p.len() == PART);
                if send.send(part).is_err() || last {
                    return;
                }
            }
        });
        let mut buf = Vec::with_capacity(PART);
        loop {
            ctx.check().map_err(|_| PumpError::Cancelled)?;
            fill(&mut original, &mut buf).map_err(PumpError::Io)?;
            let part = parts.recv().map_err(|_| PumpError::Io(io::ErrorKind::UnexpectedEof.into()))?.map_err(PumpError::Io)?;
            if part != buf {
                return Ok(false);
            }
            ctx.add_bytes(2 * part.len() as u64);
            if part.len() < PART {
                return Ok(true);
            }
        }
    })?;
    if same {
        return Ok(());
    }
    let text = tr("The copy differs from the original, so it has been thrown away");
    Err(PumpError::Io(io::Error::new(io::ErrorKind::InvalidData, text)))
}

fn hash(ctx: &mut Ctx, f: &mut dyn io::Read, algo: Algo) -> Result<String, PumpError> {
    let mut h = match algo {
        Algo::Crc32 => Hasher::Crc(crc32fast::Hasher::new()),
        Algo::Md5 => Hasher::Md5(Default::default()),
        Algo::Sha1 => Hasher::Sha1(Default::default()),
        Algo::Sha256 => Hasher::Sha256(Default::default()),
        Algo::Sha512 => Hasher::Sha512(Default::default()),
    };
    ctx.pump(f, &mut h)?;
    Ok(match h {
        Hasher::Crc(h) => format!("{:08X}", h.finalize()),
        Hasher::Md5(h) => hex(&h.finalize()),
        Hasher::Sha1(h) => hex(&h.finalize()),
        Hasher::Sha256(h) => hex(&h.finalize()),
        Hasher::Sha512(h) => hex(&h.finalize()),
    })
}

fn files_of(ctx: &mut Ctx, path: &Path, out: &mut Vec<(PathBuf, u64)>) -> Result<(), Cancelled> {
    ctx.check()?;
    match fs::symlink_metadata(path) {
        Ok(m) if m.is_dir() => match fs::read_dir(path) {
            Ok(items) => {
                let mut items: Vec<_> = items.flatten().map(|i| i.path()).collect();
                items.sort();
                for i in items {
                    files_of(ctx, &i, out)?;
                }
            }
            Err(e) => ctx.fail(path, &e),
        },
        Ok(m) => out.push((path.to_path_buf(), m.len())),
        Err(e) => ctx.fail(path, &e),
    }
    Ok(())
}

/// Writes a checksum file with paths relative to its own directory.
pub fn create(
    ctx: &mut Ctx,
    sources: &[PathBuf],
    algo: Algo,
    output: &Path,
) -> Result<(), Cancelled> {
    let mut files = Vec::new();
    for s in sources {
        files_of(ctx, s, &mut files)?;
    }
    files.retain(|(p, _)| p != output);
    ctx.set_totals(files.len() as u64, files.iter().map(|f| f.1).sum());
    let root = output.parent().unwrap_or(Path::new(""));
    let mut text = String::new();
    for (path, size) in files {
        ctx.start_file(&path, output, size);
        let hash = match hash_file(ctx, &path, algo) {
            Ok(h) => h,
            Err(PumpError::Cancelled) => return Err(Cancelled),
            Err(PumpError::Io(e)) => {
                ctx.fail(&path, &e);
                continue;
            }
        };
        let rel = fs::show_name(path.strip_prefix(root).unwrap_or(&path).as_os_str());
        let rel = rel.replace('\\', "/");
        text += &match algo {
            Algo::Crc32 => format!("{rel} {hash}\n"),
            _ => format!("{hash} *{rel}\n"),
        };
        ctx.finish_file();
    }
    if let Err(e) = crate::fsutil::save(output, text.as_bytes()) {
        ctx.fail(output, &e);
    }
    ctx.report(text);
    Ok(())
}

/// Lines of a checksum file: expected hash and file name.
fn parse(text: &str, algo: Algo) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with([';', '#']) {
            continue;
        }
        let pair = if algo == Algo::Crc32 {
            line.rsplit_once(char::is_whitespace).map(|(n, h)| (h, n.trim()))
        } else {
            line.split_once(char::is_whitespace)
                .map(|(h, n)| (h, n.trim_start().trim_start_matches('*')))
        };
        if let Some((hash, name)) = pair {
            if hash.chars().all(|c| c.is_ascii_hexdigit()) {
                out.push((hash.to_string(), name.to_string()));
            }
        }
    }
    out
}

pub fn verify(ctx: &mut Ctx, file: &Path) -> Result<(), Cancelled> {
    let Some(algo) = Algo::from_path(file) else {
        let e = io::Error::new(io::ErrorKind::Unsupported, tr("Unknown checksum format"));
        ctx.fail(file, &e);
        return Ok(());
    };
    let text = match fs::read(file) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) => {
            ctx.fail(file, &e);
            return Ok(());
        }
    };
    let root = file.parent().unwrap_or(Path::new(""));
    let list = parse(&text, algo);
    let size = |n: &str| fs::metadata(fs::child(root, n)).map(|m| m.len()).unwrap_or(0);
    ctx.set_totals(list.len() as u64, list.iter().map(|(_, n)| size(n)).sum());
    let mut lines = Vec::new();
    let (mut good, mut bad) = (0, 0);
    for (expected, name) in list {
        let path = fs::child(root, &name);
        ctx.start_file(&path, Path::new(""), size(&name));
        let verdict = match hash_file(ctx, &path, algo) {
            Ok(h) if h.eq_ignore_ascii_case(&expected) => {
                good += 1;
                "OK".to_string()
            }
            Ok(_) => {
                bad += 1;
                tr("MISMATCH")
            }
            Err(PumpError::Cancelled) => return Err(Cancelled),
            Err(PumpError::Io(e)) => {
                bad += 1;
                describe(&e)
            }
        };
        lines.push(format!("{verdict}  {name}"));
        ctx.finish_file();
    }
    let head = format!("{}: {good}, {}: {bad}", tr("Correct"), tr("Failed"));
    ctx.report(format!("{head}\n\n{}", lines.join("\n")));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_formats() {
        let md5 = "d41d8cd98f00b204e9800998ecf8427e *a b.txt\n# comment\nzz bad";
        assert_eq!(
            parse(md5, Algo::Md5),
            [("d41d8cd98f00b204e9800998ecf8427e".into(), "a b.txt".into())]
        );
        assert_eq!(
            parse("; sfv\nmy file.bin 0A1B2C3D", Algo::Crc32),
            [("0A1B2C3D".into(), "my file.bin".into())]
        );
    }
}
