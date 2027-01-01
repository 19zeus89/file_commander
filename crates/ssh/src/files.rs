//! Files of the computers. Paths and names are bytes: the other side does not
//! have to use UTF-8.

use crate::{link, runtime, Link, Live, Problem};
use russh_sftp::client::error::Error;
use russh_sftp::client::fs::File as Inner;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags, StatusCode};
use std::future::Future;
use std::io::{self, SeekFrom};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::task::JoinSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileKind {
    File,
    Dir,
    Link,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stat {
    pub kind: FileKind,
    pub size: u64,
    /// Unix mode without the kind.
    pub mode: u32,
    pub modified: Option<SystemTime>,
}

impl From<&FileAttributes> for Stat {
    fn from(a: &FileAttributes) -> Self {
        let bits = a.permissions.unwrap_or(0);
        Stat {
            kind: match bits & 0o170000 {
                0o040000 => FileKind::Dir,
                0o120000 => FileKind::Link,
                0o100000 | 0 => FileKind::File,
                _ => FileKind::Other,
            },
            size: a.size.unwrap_or(0),
            mode: bits & 0o7777,
            modified: a.mtime.map(|t| UNIX_EPOCH + Duration::from_secs(t.into())),
        }
    }
}

pub struct Item {
    pub name: Vec<u8>,
    pub stat: Stat,
    /// Where a link leads; `None` if it is broken or no link.
    pub target: Option<Stat>,
}

/// Runs a request. A connection that is gone is told from a refusal.
fn call<T, F>(name: &str, request: impl FnOnce(Arc<Live>) -> F) -> io::Result<T>
where
    F: Future<Output = Result<T, Error>>,
{
    let link = link(name)?;
    let live = link.reach()?;
    runtime().block_on(request(live.clone())).map_err(|e| readable(&link, &live, e))
}

fn readable(link: &Arc<Link>, live: &Arc<Live>, e: Error) -> io::Error {
    match e {
        Error::Status(s) => match s.status_code {
            StatusCode::NoSuchFile => io::ErrorKind::NotFound.into(),
            StatusCode::PermissionDenied => io::ErrorKind::PermissionDenied.into(),
            StatusCode::OpUnsupported => io::ErrorKind::Unsupported.into(),
            StatusCode::NoConnection | StatusCode::ConnectionLost => {
                link.lose(live);
                Problem::Lost.into()
            }
            _ => io::Error::other(s.error_message),
        },
        // The channel is closed, or nobody answers any more.
        Error::IO(_) | Error::UnexpectedBehavior(_) | Error::Timeout => {
            link.lose(live);
            Problem::Lost.into()
        }
        e => io::Error::other(e.to_string()),
    }
}

pub fn stat(name: &str, path: &[u8]) -> io::Result<Stat> {
    call(name, |l| async move { l.sftp.metadata(path).await.map(|a| (&a).into()) })
}

pub fn lstat(name: &str, path: &[u8]) -> io::Result<Stat> {
    call(name, |l| async move { l.sftp.symlink_metadata(path).await.map(|a| (&a).into()) })
}

/// Everything in a directory. Links are followed, several at once.
pub fn read_dir(name: &str, path: &[u8]) -> io::Result<Vec<Item>> {
    call(name, |l| async move {
        let mut items: Vec<Item> = Vec::new();
        for e in l.sftp.read_dir(path).await? {
            let name = e.file_name().into_bytes();
            // Such a name would lead out of the directory.
            if name.is_empty() || name.contains(&b'/') || name.contains(&0) {
                continue;
            }
            items.push(Item { name, stat: (&e.metadata()).into(), target: None });
        }
        let links: Vec<usize> = (0..items.len()).filter(|i| items[*i].stat.kind == FileKind::Link).collect();
        for part in links.chunks(32) {
            let mut wanted = JoinSet::new();
            for i in part {
                let (l, i) = (l.clone(), *i);
                let target = [path, b"/", &items[i].name].concat();
                wanted.spawn(async move { (i, l.sftp.metadata(target).await) });
            }
            while let Some(done) = wanted.join_next().await {
                if let Ok((i, Ok(a))) = done {
                    items[i].target = Some((&a).into());
                }
            }
        }
        Ok(items)
    })
}

pub fn read_link(name: &str, path: &[u8]) -> io::Result<Vec<u8>> {
    call(name, |l| async move { l.sftp.read_link(path).await.map(|p| p.into_bytes()) })
}

/// The path without links and dots.
pub fn real_path(name: &str, path: &[u8]) -> io::Result<Vec<u8>> {
    call(name, |l| async move { l.sftp.canonicalize(path).await.map(|p| p.into_bytes()) })
}

pub fn create_dir(name: &str, path: &[u8]) -> io::Result<()> {
    call(name, |l| async move { l.sftp.create_dir(path).await })
}

pub fn remove_dir(name: &str, path: &[u8]) -> io::Result<()> {
    call(name, |l| async move { l.sftp.remove_dir(path).await })
}

pub fn remove_file(name: &str, path: &[u8]) -> io::Result<()> {
    call(name, |l| async move { l.sftp.remove_file(path).await })
}

/// Replaces an existing file, as everywhere else in Rust.
pub fn rename(name: &str, from: &[u8], to: &[u8]) -> io::Result<()> {
    call(name, |l| async move {
        if l.sftp.posix_rename(from, to).await? {
            return Ok(());
        }
        let first = match l.sftp.rename(from, to).await {
            Err(e @ Error::Status(_)) => e,
            r => return r,
        };
        // The old protocol refuses if there is such a file.
        match l.sftp.symlink_metadata(to).await {
            Ok(a) if !a.is_dir() && from != to => replace(&l.sftp, from, to).await,
            _ => Err(first),
        }
    })
}

fn same_letters(a: &[u8], b: &[u8]) -> bool {
    String::from_utf8_lossy(a).to_lowercase() == String::from_utf8_lossy(b).to_lowercase()
}

/// The old file is put aside first, so that it is not lost when this fails.
async fn replace(sftp: &SftpSession, from: &[u8], to: &[u8]) -> Result<(), Error> {
    let aside = [to, format!(".{}.old", std::process::id()).as_bytes()].concat();
    sftp.rename(to, &aside).await?;
    match sftp.rename(from, to).await {
        Ok(()) => sftp.remove_file(&aside).await,
        Err(e) => {
            let back = sftp.rename(&aside, to).await;
            // It was gone together with the old one and is there again with it: for a
            // computer that does not tell `a` from `A` they are one file.
            let gone = matches!(&e, Error::Status(s) if s.status_code == StatusCode::NoSuchFile);
            let one = back.is_ok() && gone && same_letters(from, to) && sftp.symlink_metadata(from).await.is_ok();
            if one { Ok(()) } else { Err(e) }
        }
    }
}

pub fn symlink(name: &str, target: &[u8], link: &[u8]) -> io::Result<()> {
    // OpenSSH has the two in another order than the protocol says, and the other
    // servers do as OpenSSH does.
    call(name, |l| async move { l.sftp.symlink(target, link).await })
}

/// Changes only what is given.
pub fn set_stat(name: &str, path: &[u8], mode: Option<u32>, modified: Option<SystemTime>) -> io::Result<()> {
    call(name, |l| async move { l.sftp.set_metadata(path, changes(mode, modified)).await })
}

fn changes(mode: Option<u32>, modified: Option<SystemTime>) -> FileAttributes {
    let time = modified.map(|t| t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs().min(u32::MAX.into()) as u32);
    // The protocol has the time of the last access only together with it.
    FileAttributes { permissions: mode, atime: time, mtime: time, ..FileAttributes::empty() }
}

/// Free and total bytes, if the server tells them.
pub fn space(name: &str, path: &[u8]) -> io::Result<Option<(u64, u64)>> {
    call(name, |l| async move {
        let info = l.sftp.fs_info(path).await?;
        Ok(info.map(|i| (i.blocks_avail.saturating_mul(i.fragment_size), i.blocks.saturating_mul(i.fragment_size))))
    })
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Mode {
    pub read: bool,
    pub write: bool,
    pub append: bool,
    pub truncate: bool,
    pub create: bool,
    pub create_new: bool,
}

/// An open file. Several parts are read and written at once, so the errors of
/// writing may come later: [`File::flush`] tells the last ones.
pub struct File {
    inner: Inner,
    link: Arc<Link>,
    live: Arc<Live>,
}

impl File {
    pub fn open(name: &str, path: &[u8], mode: Mode) -> io::Result<File> {
        let flags = [
            (mode.read, OpenFlags::READ),
            (mode.write || mode.append, OpenFlags::WRITE),
            (mode.append, OpenFlags::APPEND),
            (mode.truncate, OpenFlags::TRUNCATE),
            (mode.create || mode.create_new, OpenFlags::CREATE),
            (mode.create_new, OpenFlags::EXCLUDE),
        ];
        let flags = flags.into_iter().filter(|f| f.0).fold(OpenFlags::empty(), |a, f| a | f.1);
        let link = link(name)?;
        let live = link.reach()?;
        let inner = runtime().block_on(async {
            let mut f = live.sftp.open_with_flags(path, flags).await?;
            if mode.append {
                // Not every server minds the flag.
                f.seek(SeekFrom::End(0)).await?;
            }
            Ok(f)
        });
        match inner {
            Ok(inner) => Ok(File { inner, link, live }),
            Err(e) => Err(readable(&link, &live, e)),
        }
    }

    fn run<T>(&mut self, f: impl AsyncFnOnce(&mut Inner) -> io::Result<T>) -> io::Result<T> {
        runtime().block_on(f(&mut self.inner)).map_err(|e| match e.downcast::<Error>() {
            Ok(e) => readable(&self.link, &self.live, e),
            Err(e) => e,
        })
    }

    pub fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.run(async |f| f.read(buf).await)
    }

    pub fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.run(async |f| f.write(buf).await)
    }

    /// Waits until everything is written.
    pub fn flush(&mut self) -> io::Result<()> {
        self.run(async |f| f.flush().await)
    }

    pub fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.run(async |f| f.seek(to).await)
    }

    pub fn stat(&self) -> io::Result<Stat> {
        let stat = runtime().block_on(self.inner.metadata());
        stat.map(|a| (&a).into()).map_err(|e| readable(&self.link, &self.live, e))
    }

    pub fn set_len(&self, size: u64) -> io::Result<()> {
        self.set(FileAttributes { size: Some(size), ..FileAttributes::empty() })
    }

    pub fn set_stat(&self, mode: Option<u32>, modified: Option<SystemTime>) -> io::Result<()> {
        self.set(changes(mode, modified))
    }

    fn set(&self, a: FileAttributes) -> io::Result<()> {
        runtime().block_on(self.inner.set_metadata(a)).map_err(|e| readable(&self.link, &self.live, e))
    }
}
