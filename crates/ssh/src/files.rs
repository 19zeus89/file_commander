//! Files of the computers. Paths and names are bytes: the other side does not
//! have to use UTF-8.

use crate::{link, lock, runtime, Chore, Link, Live, Problem};
use russh_sftp::client::error::Error;
use russh_sftp::client::fs::File as Inner;
use russh_sftp::client::SftpSession;
use russh_sftp::protocol::{FileAttributes, OpenFlags, StatusCode};
use std::fmt;
use std::future::Future;
use std::io::{self, SeekFrom};
use std::sync::atomic::{AtomicU64, Ordering};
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

/// What the server has said about a refusal, in its own words. It is inside of an
/// [`io::Error`], see [`said`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Said(String);

impl fmt::Display for Said {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Said {}

pub fn said(e: &io::Error) -> Option<&str> {
    e.get_ref()?.downcast_ref::<Said>().map(|s| s.0.as_str())
}

/// The protocol has one code for almost everything; what it is stands only in the text.
fn refusal(text: String) -> io::Error {
    use io::ErrorKind as K;
    let low = text.to_lowercase();
    // "open /a/b: read-only file system"
    let what = low.rsplit(": ").next().unwrap_or_default();
    let known = [
        ("read-only", K::ReadOnlyFilesystem),
        ("read only", K::ReadOnlyFilesystem),
        ("write protect", K::ReadOnlyFilesystem),
        ("no space", K::StorageFull),
        ("not enough space", K::StorageFull),
        ("disk full", K::StorageFull),
        ("quota", K::QuotaExceeded),
        ("permission denied", K::PermissionDenied),
        ("access is denied", K::PermissionDenied),
        ("name too long", K::InvalidFilename),
    ];
    let kind = known.iter().find(|k| what.contains(k.0)).map_or(K::Other, |k| k.1);
    io::Error::new(kind, Said(text))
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
    // The channel is closed, or nobody answers any more.
    if is_lost(&e) {
        link.lose(live);
        return Problem::Lost.into();
    }
    match e {
        Error::Status(s) => match s.status_code {
            StatusCode::NoSuchFile => io::ErrorKind::NotFound.into(),
            StatusCode::PermissionDenied => io::ErrorKind::PermissionDenied.into(),
            StatusCode::OpUnsupported => io::ErrorKind::Unsupported.into(),
            _ => refusal(s.error_message),
        },
        e => io::Error::other(e.to_string()),
    }
}

/// The same for an error of an open file.
fn explain(link: &Arc<Link>, live: &Arc<Live>, e: io::Error) -> io::Error {
    match e.downcast::<Error>() {
        Ok(e) => readable(link, live, e),
        // The library gives only the text then.
        Err(e) if e.kind() == io::ErrorKind::Other && said(&e).is_none() => refusal(e.to_string()),
        Err(e) => e,
    }
}

/// What is there does not have to be what was written.
fn is_special(path: &[u8]) -> bool {
    [&b"/proc/"[..], b"/sys/", b"/dev/"].iter().any(|d| path.starts_with(d))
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
    let link = link(name)?;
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
            Ok(a) if !a.is_dir() && from != to => replace(&link, &l.sftp, from, to).await,
            _ => Err(first),
        }
    })
}

fn same_letters(a: &[u8], b: &[u8]) -> bool {
    String::from_utf8_lossy(a).to_lowercase() == String::from_utf8_lossy(b).to_lowercase()
}

/// The old file is put aside first, so that it is not lost when this fails.
async fn replace(link: &Link, sftp: &SftpSession, from: &[u8], to: &[u8]) -> Result<(), Error> {
    let old = [to, format!(".{}.old", std::process::id()).as_bytes()].concat();
    let res = put_instead(sftp, from, to, &old).await;
    // The connection has ended on the way, so the rest is done by the next one.
    if res.as_ref().is_err_and(is_lost) {
        link.later(Chore::Aside { old, path: to.to_vec() });
    }
    res
}

fn is_lost(e: &Error) -> bool {
    match e {
        Error::Status(s) => matches!(s.status_code, StatusCode::NoConnection | StatusCode::ConnectionLost),
        Error::IO(_) | Error::UnexpectedBehavior(_) | Error::Timeout => true,
        _ => false,
    }
}

/// Whether this does not have to be tried once more.
pub(crate) async fn tidy(sftp: &SftpSession, chore: &Chore) -> bool {
    let gone = |r: Result<(), Error>| match r {
        Ok(()) => true,
        Err(Error::Status(s)) => matches!(s.status_code, StatusCode::NoSuchFile | StatusCode::PermissionDenied),
        Err(_) => false,
    };
    match chore {
        Chore::Remove(path) => gone(sftp.remove_file(path).await),
        Chore::Aside { old, path } => match sftp.symlink_metadata(path).await {
            // The new one has got the name, only nobody has told it.
            Ok(_) => gone(sftp.remove_file(old).await),
            Err(Error::Status(s)) if s.status_code == StatusCode::NoSuchFile => gone(sftp.rename(old, path).await),
            Err(_) => false,
        },
    }
}

async fn put_instead(sftp: &SftpSession, from: &[u8], to: &[u8], aside: &[u8]) -> Result<(), Error> {
    sftp.rename(to, aside).await?;
    match sftp.rename(from, to).await {
        Ok(()) => sftp.remove_file(aside).await,
        Err(e) => {
            let back = sftp.rename(aside, to).await;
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
/// writing may come later. Only [`File::close`] tells that the server has all of it.
pub struct File {
    inner: Inner,
    link: Arc<Link>,
    live: Arc<Live>,
    path: Vec<u8>,
    /// Where the next byte goes.
    at: u64,
    /// How long the file has to be after what was written, at least or exactly.
    size: AtomicU64,
    exact: bool,
}

/// The server gets more time as long as a file is being closed.
struct Patience(Arc<Live>);

impl Patience {
    fn new(live: &Arc<Live>) -> Patience {
        let mut n = lock(&live.closing);
        *n += 1;
        live.sftp.set_timeout(crate::ANSWER_AT_END);
        Patience(live.clone())
    }
}

impl Drop for Patience {
    fn drop(&mut self) {
        let mut n = lock(&self.0.closing);
        *n -= 1;
        if *n == 0 {
            self.0.sftp.set_timeout(crate::ANSWER);
        }
    }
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
            // Not every server minds the flag.
            let at = if mode.append { f.seek(SeekFrom::End(0)).await? } else { 0 };
            Ok((f, at))
        });
        match inner {
            Ok((inner, at)) => Ok(File {
                inner,
                link,
                live,
                path: path.to_vec(),
                at,
                size: AtomicU64::new(at),
                exact: mode.truncate || mode.create_new,
            }),
            Err(e) => Err(readable(&link, &live, e)),
        }
    }

    fn run<T>(&mut self, f: impl AsyncFnOnce(&mut Inner) -> io::Result<T>) -> io::Result<T> {
        let res = runtime().block_on(f(&mut self.inner));
        res.map_err(|e| explain(&self.link, &self.live, e))
    }

    pub fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.run(async |f| f.read(buf).await)?;
        self.at += n as u64;
        Ok(n)
    }

    pub fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let n = self.run(async |f| f.write(buf).await)?;
        self.at += n as u64;
        self.size.fetch_max(self.at, Ordering::Relaxed);
        Ok(n)
    }

    /// Waits until the server says that everything is written. It may still lose it,
    /// see [`File::close`].
    pub fn flush(&mut self) -> io::Result<()> {
        self.run(async |f| f.flush().await)
    }

    /// Waits until the server has closed the file and looks whether all of it is there.
    /// Some servers write much later than they say, and what they have when the
    /// connection ends looks like a whole file. `go_on` is asked again and again; the
    /// waiting ends with an error if it does not want to. The mode and the time are set
    /// at the end, if the server lets it do.
    pub fn close(
        mut self,
        mode: Option<u32>,
        modified: Option<SystemTime>,
        go_on: &mut dyn FnMut() -> bool,
    ) -> io::Result<()> {
        let _patience = Patience::new(&self.live);
        let (live, path) = (self.live.clone(), self.path.clone());
        let (size, exact) = (self.size.load(Ordering::Relaxed), self.exact);
        let inner = &mut self.inner;
        let work = async move {
            inner.flush().await?;
            inner.shutdown().await?;
            // Both at once.
            let change = (mode.is_some() || modified.is_some()).then(|| {
                let (live, path) = (live.clone(), path.clone());
                tokio::spawn(async move { live.sftp.set_metadata(path, changes(mode, modified)).await })
            });
            let now = live.sftp.metadata(path.clone()).await;
            if let Some(c) = change {
                let _ = c.await;
            }
            let now = match now {
                Ok(a) => a.size.filter(|_| !is_special(&path)),
                // It takes files, but does not show them.
                Err(Error::Status(s)) if matches!(s.status_code, StatusCode::PermissionDenied | StatusCode::OpUnsupported) => None,
                Err(e) => return Err(e.into()),
            };
            match now {
                Some(n) if n < size || exact && n != size => {
                    Err(io::Error::new(io::ErrorKind::UnexpectedEof, Said(String::new())))
                }
                _ => Ok(()),
            }
        };
        let res = runtime().block_on(async {
            let mut work = std::pin::pin!(work);
            loop {
                match tokio::time::timeout(Duration::from_millis(100), &mut work).await {
                    Ok(r) => return r,
                    Err(_) if go_on() => {}
                    Err(_) => return Err(io::ErrorKind::Interrupted.into()),
                }
            }
        });
        res.map_err(|e| explain(&self.link, &self.live, e))
    }

    pub fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.at = self.run(async |f| f.seek(to).await)?;
        Ok(self.at)
    }

    pub fn stat(&self) -> io::Result<Stat> {
        let stat = runtime().block_on(self.inner.metadata());
        stat.map(|a| (&a).into()).map_err(|e| readable(&self.link, &self.live, e))
    }

    pub fn set_len(&self, size: u64) -> io::Result<()> {
        self.set(FileAttributes { size: Some(size), ..FileAttributes::empty() })?;
        self.size.store(size, Ordering::Relaxed);
        Ok(())
    }

    pub fn set_stat(&self, mode: Option<u32>, modified: Option<SystemTime>) -> io::Result<()> {
        self.set(changes(mode, modified))
    }

    fn set(&self, a: FileAttributes) -> io::Result<()> {
        runtime().block_on(self.inner.set_metadata(a)).map_err(|e| readable(&self.link, &self.live, e))
    }
}
