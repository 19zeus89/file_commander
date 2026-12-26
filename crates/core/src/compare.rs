//! Directory synchronisation and text comparison.

use crate::mask::MaskList;
use crate::ops::SyncStep;
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    ToRight,
    ToLeft,
    Equal,
    /// Different, but it is not clear which one is newer.
    Unknown,
    DeleteLeft,
    DeleteRight,
    Skip,
}

impl Action {
    pub fn symbol(self) -> &'static str {
        match self {
            Action::ToRight => "→",
            Action::ToLeft => "←",
            Action::Equal => "=",
            Action::Unknown => "≠",
            Action::DeleteLeft => "✕←",
            Action::DeleteRight => "→✕",
            Action::Skip => "·",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stat {
    pub size: u64,
    pub modified: SystemTime,
}

#[derive(Clone, Debug)]
pub struct SyncItem {
    /// Path relative to both roots.
    pub rel: PathBuf,
    pub left: Option<Stat>,
    pub right: Option<Stat>,
    pub action: Action,
}

impl SyncItem {
    /// Next sensible action when the user clicks the arrow.
    pub fn cycle(&mut self) {
        use Action::*;
        let options: &[Action] = match (self.left.is_some(), self.right.is_some()) {
            (true, true) => &[ToRight, ToLeft, Skip],
            (true, false) => &[ToRight, DeleteLeft, Skip],
            _ => &[ToLeft, DeleteRight, Skip],
        };
        let next = options.iter().position(|a| *a == self.action).map_or(0, |i| i + 1);
        self.action = options[next % options.len()];
    }
}

#[derive(Clone, Debug)]
pub struct SyncOptions {
    pub subdirs: bool,
    pub by_content: bool,
    pub ignore_date: bool,
    /// Make the right side an exact copy of the left one.
    pub asymmetric: bool,
    pub masks: String,
}

/// FAT stores times with a precision of two seconds.
const TOLERANCE: Duration = Duration::from_secs(2);

pub fn scan(
    left: &Path,
    right: &Path,
    opt: &SyncOptions,
    cancel: &AtomicBool,
) -> io::Result<Vec<SyncItem>> {
    let masks = MaskList::new(&opt.masks, false);
    let mut all: BTreeMap<PathBuf, (Option<Stat>, Option<Stat>)> = BTreeMap::new();
    for (root, is_left) in [(left, true), (right, false)] {
        collect(root, Path::new(""), opt.subdirs, &masks, cancel, &mut |rel, stat| {
            let pair = all.entry(rel).or_default();
            if is_left {
                pair.0 = Some(stat);
            } else {
                pair.1 = Some(stat);
            }
        })?;
    }
    let mut out = Vec::with_capacity(all.len());
    for (rel, (l, r)) in all {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let action = match (l, r) {
            (Some(_), None) => Action::ToRight,
            (None, _) if opt.asymmetric => Action::DeleteRight,
            (None, _) => Action::ToLeft,
            (Some(a), Some(b)) => {
                let gap = match a.modified.duration_since(b.modified) {
                    Ok(d) => d,
                    Err(e) => e.duration(),
                };
                let same_date = opt.ignore_date || gap <= TOLERANCE;
                let equal = a.size == b.size
                    && if opt.by_content {
                        same_content(&left.join(&rel), &right.join(&rel), cancel)?
                    } else {
                        same_date
                    };
                if equal {
                    Action::Equal
                } else if opt.asymmetric {
                    Action::ToRight
                } else if same_date {
                    Action::Unknown
                } else if a.modified > b.modified {
                    Action::ToRight
                } else {
                    Action::ToLeft
                }
            }
        };
        out.push(SyncItem { rel, left: l, right: r, action });
    }
    Ok(out)
}

fn collect(
    root: &Path,
    rel: &Path,
    subdirs: bool,
    masks: &MaskList,
    cancel: &AtomicBool,
    add: &mut dyn FnMut(PathBuf, Stat),
) -> io::Result<()> {
    for item in fs::read_dir(root.join(rel))? {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let item = item?;
        let meta = item.metadata()?;
        let rel = rel.join(item.file_name());
        if meta.file_type().is_symlink() {
            continue;
        }
        if meta.is_dir() {
            if subdirs {
                collect(root, &rel, subdirs, masks, cancel, add)?;
            }
        } else if masks.matches(&item.file_name().to_string_lossy()) {
            let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
            add(rel, Stat { size: meta.len(), modified });
        }
    }
    Ok(())
}

pub fn same_content(a: &Path, b: &Path, cancel: &AtomicBool) -> io::Result<bool> {
    let mut x = BufReader::with_capacity(1 << 17, File::open(a)?);
    let mut y = BufReader::with_capacity(1 << 17, File::open(b)?);
    let (mut p, mut q) = (vec![0; 1 << 16], vec![0; 1 << 16]);
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(io::ErrorKind::Interrupted.into());
        }
        let n = fill(&mut x, &mut p)?;
        let m = fill(&mut y, &mut q)?;
        if p[..n] != q[..m] {
            return Ok(false);
        }
        if n == 0 {
            return Ok(true);
        }
    }
}

fn fill(r: &mut impl Read, buf: &mut [u8]) -> io::Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..])? {
            0 => break,
            k => n += k,
        }
    }
    Ok(n)
}

pub fn steps(left: &Path, right: &Path, items: &[SyncItem]) -> Vec<SyncStep> {
    items
        .iter()
        .filter_map(|i| {
            let (l, r) = (left.join(&i.rel), right.join(&i.rel));
            Some(match i.action {
                Action::ToRight => SyncStep::Copy { from: l, to: r },
                Action::ToLeft => SyncStep::Copy { from: r, to: l },
                Action::DeleteLeft => SyncStep::Delete(l),
                Action::DeleteRight => SyncStep::Delete(r),
                Action::Equal | Action::Unknown | Action::Skip => return None,
            })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq)]
pub struct DiffRow {
    /// Line number (from 1) and text; `None` is a gap.
    pub left: Option<(usize, String)>,
    pub right: Option<(usize, String)>,
    pub changed: bool,
}

/// Side-by-side rows of two texts.
pub fn diff(left: &str, right: &str) -> Vec<DiffRow> {
    let a: Vec<&str> = left.lines().collect();
    let b: Vec<&str> = right.lines().collect();
    let ops = similar::capture_diff_slices_deadline(
        similar::Algorithm::Myers,
        &a,
        &b,
        // Very different files would take forever; the rest becomes one block.
        Some(std::time::Instant::now() + Duration::from_secs(3)),
    );
    let mut out = Vec::new();
    for op in ops {
        let (l, r) = (op.old_range(), op.new_range());
        let changed = op.tag() != similar::DiffTag::Equal;
        for i in 0..l.len().max(r.len()) {
            let pick = |range: &std::ops::Range<usize>, text: &[&str]| {
                let n = range.start + i;
                (n < range.end).then(|| (n + 1, text[n].to_string()))
            };
            out.push(DiffRow { left: pick(&l, &a), right: pick(&r, &b), changed });
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_rows() {
        let rows = diff("a\nb\nc\nd", "a\nX\nc\nd\ne");
        let marks: Vec<bool> = rows.iter().map(|r| r.changed).collect();
        assert_eq!(marks, [false, true, false, false, true]);
        assert_eq!(rows[1].right, Some((2, "X".into())));
        assert_eq!(rows[4].left, None);
    }

    #[test]
    fn directories() {
        let t = tempfile::tempdir().unwrap();
        let (l, r) = (t.path().join("l"), t.path().join("r"));
        for d in [&l, &r] {
            fs::create_dir_all(d.join("sub")).unwrap();
        }
        let now = SystemTime::now();
        let old = now - Duration::from_secs(1000);
        let put = |p: PathBuf, text: &str, at: SystemTime| {
            fs::write(&p, text).unwrap();
            File::options().write(true).open(p).unwrap().set_modified(at).unwrap();
        };
        put(l.join("same"), "1", now);
        put(r.join("same"), "1", now);
        put(l.join("newer"), "22", now);
        put(r.join("newer"), "1", old);
        put(l.join("sub/only-left"), "1", now);
        put(r.join("only-right"), "1", now);
        put(l.join("sneaky"), "1", now);
        put(r.join("sneaky"), "2", now);

        let never = AtomicBool::new(false);
        let opt = SyncOptions {
            subdirs: true,
            by_content: false,
            ignore_date: false,
            asymmetric: false,
            masks: String::new(),
        };
        let run = |opt: &SyncOptions| -> BTreeMap<String, Action> {
            scan(&l, &r, opt, &never)
                .unwrap()
                .into_iter()
                .map(|i| (i.rel.file_name().unwrap().to_string_lossy().into_owned(), i.action))
                .collect()
        };
        let m = run(&opt);
        assert_eq!(m["same"], Action::Equal);
        assert_eq!(m["newer"], Action::ToRight);
        assert_eq!(m["only-left"], Action::ToRight);
        assert_eq!(m["only-right"], Action::ToLeft);
        assert_eq!(m["sneaky"], Action::Equal);
        assert_eq!(run(&SyncOptions { by_content: true, ..opt.clone() })["sneaky"], Action::Unknown);
        assert_eq!(
            run(&SyncOptions { asymmetric: true, ..opt })["only-right"],
            Action::DeleteRight
        );
    }
}
