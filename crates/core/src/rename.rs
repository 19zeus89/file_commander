//! Multi-rename tool. The mask language follows the original program:
//! `[N]` name, `[E]` extension, `[N2]` 2nd character, `[N2:5]` characters 2–5,
//! `[N2-5]` the same, `[N2,5]` 5 characters from the 2nd, negative numbers count from the end,
//! `[C]` counter, `[P]` parent directory, `[A]` full path and date parts
//! `[YYYY] [YY] [MM] [DD] [hh] [nn] [ss]`.

use crate::entry::split_ext;
use crate::tr;
use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use crate::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Case {
    Keep,
    Upper,
    Lower,
    First,
    Words,
}

impl Case {
    pub const ALL: [Case; 5] = [Case::Keep, Case::Upper, Case::Lower, Case::First, Case::Words];

    fn apply(self, s: &str) -> String {
        let capital = |w: &str| {
            let mut c = w.chars();
            match c.next() {
                Some(f) => f.to_uppercase().chain(c.flat_map(char::to_lowercase)).collect(),
                None => String::new(),
            }
        };
        match self {
            Case::Keep => s.to_string(),
            Case::Upper => s.to_uppercase(),
            Case::Lower => s.to_lowercase(),
            Case::First => capital(s),
            Case::Words => {
                let mut out = String::new();
                let mut word = String::new();
                for c in s.chars() {
                    if c.is_alphanumeric() || c == '\'' {
                        word.push(c);
                    } else {
                        out += &capital(&word);
                        word.clear();
                        out.push(c);
                    }
                }
                out + &capital(&word)
            }
        }
    }
}

/// Where to look for the text that is replaced.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Area {
    Whole,
    Name,
    Extension,
}

impl Area {
    pub const ALL: [Area; 3] = [Area::Whole, Area::Name, Area::Extension];
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Rules {
    pub name: String,
    pub ext: String,
    pub find: String,
    pub replace: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub area: Area,
    pub name_case: Case,
    pub ext_case: Case,
    pub start: i64,
    pub step: i64,
    pub width: usize,
}

impl Default for Rules {
    fn default() -> Self {
        Rules {
            name: "[N]".into(),
            ext: "[E]".into(),
            find: String::new(),
            replace: String::new(),
            regex: false,
            case_sensitive: false,
            area: Area::Whole,
            name_case: Case::Keep,
            ext_case: Case::Keep,
            start: 1,
            step: 1,
            width: 1,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Source {
    pub path: PathBuf,
    pub is_dir: bool,
    pub modified: Option<SystemTime>,
    pub size: u64,
}

impl Source {
    pub fn name(&self) -> String {
        fs::show_name(self.path.file_name().unwrap_or_default())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Preview {
    pub old: String,
    pub new: String,
    pub error: Option<String>,
}

/// A set of rules under a name.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Template {
    pub name: String,
    #[serde(default)]
    pub rules: Rules,
}

/// The rules to begin with, and what they do to a name.
pub const EXAMPLES: [(&str, &str); 7] = [
    ("[N]_[C]", "photo_1.jpg"),
    ("[C] [N]", "1 photo.jpg"),
    ("[YYYY]-[MM]-[DD] [N]", "2026-12-31 photo.jpg"),
    ("[P]_[N]", "folder_photo.jpg"),
    ("[N1-3]", "pho.jpg"),
    ("[N-3-]", "oto.jpg"),
    ("[P] [C]", "folder 1.jpg"),
];

/// What looking for and replacing makes of any text.
pub fn trial(text: &str, rules: &Rules) -> Result<String, String> {
    Ok(replaced(text.to_string(), false, rules, finder(rules)?.as_ref()))
}

/// New names for all files with the problems that would prevent renaming.
pub fn preview(files: &[Source], rules: &Rules) -> Result<Vec<Preview>, String> {
    let finder = finder(rules)?;
    let wrong = unknown(&rules.name).or_else(|| unknown(&rules.ext));
    let wrong = wrong.map(|w| format!("{}: {w}", tr("Unknown placeholder")));
    let mut out: Vec<Preview> = files
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let new = new_name(f, i, rules, finder.as_ref());
            let error = wrong.clone().or_else(|| check_name(&new));
            Preview { old: f.name(), new, error }
        })
        .collect();

    // This is called for every typed letter, so other computers are not asked;
    // `apply` never replaces a file anyway.
    // Case-insensitive file systems would merge names that differ in case.
    let key = |dir: &Path, name: &str| {
        let name = if cfg!(target_os = "linux") { name.to_string() } else { name.to_lowercase() };
        fs::child(dir, &name)
    };
    let dir = |f: &Source| f.path.parent().unwrap_or(Path::new("")).to_path_buf();
    let leaving: HashSet<PathBuf> =
        files.iter().map(|f| key(&dir(f), &f.name())).collect();
    let mut taken: HashMap<PathBuf, String> = HashMap::new();
    for (f, p) in files.iter().zip(&mut out) {
        if p.error.is_some() {
            continue;
        }
        let k = key(&dir(f), &p.new);
        if let Some(other) = taken.insert(k.clone(), p.old.clone()) {
            p.error = Some(format!("{}: {other}", tr("Another file gets this name, too")));
        } else if !leaving.contains(&k) && !fs::is_remote(&f.path) && fs::symlink_metadata(fs::child(&dir(f), &p.new)).is_ok() {
            p.error = Some(tr("A file that is not in the list has this name"));
        }
    }
    Ok(out)
}

fn finder(rules: &Rules) -> Result<Option<regex::Regex>, String> {
    if rules.find.is_empty() {
        return Ok(None);
    }
    let pattern =
        if rules.regex { rules.find.clone() } else { regex::escape(&rules.find) };
    regex::RegexBuilder::new(&pattern)
        .case_insensitive(!rules.case_sensitive)
        .build()
        .map(Some)
        .map_err(|e| e.to_string())
}

fn check_name(name: &str) -> Option<String> {
    let bad: &[char] =
        if cfg!(windows) { &['<', '>', ':', '"', '/', '\\', '|', '?', '*'] } else { &['/'] };
    if name.is_empty() || name == "." || name == ".." {
        return Some(tr("The name is empty"));
    }
    if name.contains(bad) || name.contains(|c: char| c < ' ') {
        return Some(tr("Invalid characters in the name"));
    }
    if cfg!(windows) && name.ends_with(['.', ' ']) {
        return Some(tr("The name cannot end with a dot or a space"));
    }
    None
}

fn new_name(f: &Source, index: usize, rules: &Rules, finder: Option<&regex::Regex>) -> String {
    let full = f.name();
    let (stem, ext) = if f.is_dir { (full.as_str(), "") } else { split_ext(&full) };
    let name = expand(&rules.name, f, stem, ext, index, rules);
    let ext = expand(&rules.ext, f, stem, ext, index, rules);
    let joined = if ext.is_empty() { name } else { format!("{name}.{ext}") };
    let replaced = replaced(joined, f.is_dir, rules, finder);
    let (n, e) = if f.is_dir { (replaced.as_str(), "") } else { split_ext(&replaced) };
    let (n, e) = (rules.name_case.apply(n), rules.ext_case.apply(e));
    if e.is_empty() && !replaced.ends_with('.') { n } else { format!("{n}.{e}") }
}

fn replaced(name: String, is_dir: bool, rules: &Rules, finder: Option<&regex::Regex>) -> String {
    let Some(re) = finder else { return name };
    let change = |text: &str| match rules.regex {
        true => re.replace_all(text, rules.replace.as_str()).into_owned(),
        false => re.replace_all(text, regex::NoExpand(&rules.replace)).into_owned(),
    };
    let (stem, ext) = if is_dir { (&*name, "") } else { split_ext(&name) };
    match rules.area {
        Area::Whole => change(&name),
        Area::Name if ext.is_empty() => change(&name),
        Area::Name => format!("{}.{ext}", change(stem)),
        Area::Extension if ext.is_empty() => name,
        Area::Extension => match change(ext) {
            e if e.is_empty() => stem.to_string(),
            e => format!("{stem}.{e}"),
        },
    }
}

fn expand(mask: &str, f: &Source, stem: &str, ext: &str, index: usize, rules: &Rules) -> String {
    let mut out = String::new();
    let mut rest = mask;
    while let Some(open) = rest.find('[') {
        out += &rest[..open];
        let tail = &rest[open + 1..];
        // "[[]" and "[]]" stand for the brackets themselves.
        if let Some(t) = tail.strip_prefix("[]") {
            out.push('[');
            rest = t;
            continue;
        }
        if let Some(t) = tail.strip_prefix("]]") {
            out.push(']');
            rest = t;
            continue;
        }
        let Some(close) = tail.find(']') else {
            out += &rest[open..];
            return out;
        };
        out += &field(&tail[..close], f, stem, ext, index, rules);
        rest = &tail[close + 1..];
    }
    out + rest
}

fn field(code: &str, f: &Source, stem: &str, ext: &str, index: usize, rules: &Rules) -> String {
    let safe = |s: String| s.replace(['/', '\\', ':'], "_");
    let Some(first) = code.chars().next() else { return String::new() };
    let args = &code[first.len_utf8()..];
    match first {
        'N' => slice(stem, args),
        'E' => slice(ext, args),
        'A' => safe(slice(&fs::show(&f.path), args)),
        'P' => {
            let parent = f.path.parent().and_then(Path::file_name).unwrap_or_default();
            slice(&fs::show_name(parent), args)
        }
        'C' => {
            let start = args.parse().unwrap_or(rules.start);
            let n = start.saturating_add(rules.step.saturating_mul(index as i64));
            let digits = format!("{:0width$}", n.unsigned_abs(), width = rules.width);
            if n < 0 { format!("-{digits}") } else { digits }
        }
        _ => {
            let Some(pattern) = date_part(code) else { return format!("[{code}]") };
            let Some(t) = f.modified else { return String::new() };
            let t: DateTime<Local> = t.into();
            t.format(pattern).to_string()
        }
    }
}

/// `args` is what follows the letter: "", "2", "2:5", "2-5", "2,5", "-3:-1".
fn slice(text: &str, args: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let Some((from, to)) = range(args, chars.len() as i64) else { return String::new() };
    let (from, to) = (from.max(1), to.min(chars.len() as i64));
    if from > to {
        return String::new();
    }
    chars[(from - 1) as usize..to as usize].iter().collect()
}

/// The first and the last character, `None` if this cannot be understood.
fn range(args: &str, len: i64) -> Option<(i64, i64)> {
    let from_end = |n: i64| if n < 0 { len + n + 1 } else { n };
    let num = |s: &str, default: i64| match s.trim() {
        "" => Some(default),
        s => s.parse::<i64>().ok(),
    };
    if args.is_empty() {
        return Some((1, len));
    }
    if let Some((a, b)) = args.split_once(':') {
        return Some((from_end(num(a, 1)?), from_end(num(b, i64::MAX)?)));
    }
    if let Some((a, b)) = args.split_once(',') {
        let (a, count) = (num(a, 1)?, num(b, len)?.saturating_abs());
        if a >= 0 {
            return Some((a, a.saturating_add(count).saturating_sub(1)));
        }
        // Counted backwards: the last `count` characters up to position a.
        let to = from_end(a);
        return Some((to - count.min(len) + 1, to));
    }
    // As in Total Commander: "2-5", "2-" up to the end, "2--5" up to the 5th
    // from the end, "-8-5" both from the end. The first minus is a sign.
    let sign = args.len() - args.trim_start().trim_start_matches('-').len();
    if let Some(dash) = args[sign..].find('-').map(|i| sign + i) {
        let (a, b) = (num(&args[..dash], 1)?, num(&args[dash + 1..], i64::MAX)?);
        let b = if a < 0 && b > 0 && b < i64::MAX { -b } else { b };
        return Some((from_end(a), from_end(b)));
    }
    let n = from_end(num(args, 1)?);
    Some((n, n))
}

/// The first placeholder that means nothing. Nothing is renamed then.
fn unknown(mask: &str) -> Option<String> {
    let mut rest = mask;
    while let Some(open) = rest.find('[') {
        let tail = &rest[open + 1..];
        if let Some(t) = tail.strip_prefix("[]").or_else(|| tail.strip_prefix("]]")) {
            rest = t;
            continue;
        }
        let Some(close) = tail.find(']') else { return Some(rest[open..].to_string()) };
        let code = &tail[..close];
        let known = match code.chars().next() {
            Some('N' | 'E' | 'A' | 'P') => range(&code[1..], 0).is_some(),
            Some('C') => code.len() == 1 || code[1..].parse::<i64>().is_ok(),
            _ => date_part(code).is_some(),
        };
        if !known {
            return Some(format!("[{code}]"));
        }
        rest = &tail[close + 1..];
    }
    None
}

fn date_part(code: &str) -> Option<&'static str> {
    Some(match code {
        "YYYY" => "%Y",
        "YY" => "%y",
        "MM" => "%m",
        "DD" => "%d",
        "hh" => "%H",
        "nn" => "%M",
        "ss" => "%S",
        _ => return None,
    })
}

/// Old and new paths for [`all`]; an error if one of the names is not possible.
pub fn pairs(files: &[Source], previews: &[Preview]) -> io::Result<Vec<(PathBuf, PathBuf)>> {
    if let Some(p) = previews.iter().find(|p| p.error.is_some()) {
        let text = format!("{}: {}", p.new, p.error.as_deref().unwrap_or_default());
        return Err(io::Error::new(io::ErrorKind::InvalidInput, text));
    }
    let to = |f: &Source, p: &Preview| fs::child(f.path.parent().unwrap_or(Path::new("")), &p.new);
    Ok(files.iter().zip(previews).map(|(f, p)| (f.path.clone(), to(f, p))).collect())
}

/// Why renaming has stopped.
#[derive(Debug)]
pub struct Failure {
    pub path: PathBuf,
    pub error: io::Error,
    /// Files that could not get their old names back: how they are called now, and
    /// what they were called before.
    pub stuck: Vec<(PathBuf, PathBuf)>,
}

/// Renames everything or nothing. Names may be swapped or shifted: a file waits until
/// its new name is free, and one of a circle gets another name for a moment.
/// Links inside of folders are not looked at, see [`crate::ops::Job::Rename`].
pub fn all(pairs: &[(PathBuf, PathBuf)]) -> Result<(), Failure> {
    // Another computer may tell `a` from `A`.
    let exact = |p: &Path| cfg!(target_os = "linux") || fs::is_remote(p);
    let key = |p: &Path| if exact(p) { p.to_path_buf() } else { p.to_string_lossy().to_lowercase().into() };
    // Where the files are, after each step.
    let mut now: Vec<PathBuf> = pairs.iter().map(|p| p.0.clone()).collect();
    let mut steps: Vec<(usize, PathBuf, PathBuf)> = Vec::new();
    let mut step = |i: usize, to: PathBuf, now: &mut Vec<PathBuf>| {
        rename_new(&now[i], &to).map_err(|e| (pairs[i].0.clone(), e))?;
        steps.push((i, now[i].clone(), to.clone()));
        now[i] = to;
        Ok(())
    };
    let mut wait: HashSet<usize> = (0..pairs.len()).filter(|i| pairs[*i].0 != pairs[*i].1).collect();
    let taken: HashSet<PathBuf> = wait.iter().map(|i| key(&pairs[*i].0)).collect();
    let wants: HashMap<PathBuf, usize> = wait.iter().map(|i| (key(&pairs[*i].1), *i)).collect();
    // Other letters of the same name are possible at once.
    let mut ready: Vec<usize> = (0..pairs.len())
        .filter(|i| wait.contains(i) && (key(&pairs[*i].0) == key(&pairs[*i].1) || !taken.contains(&key(&pairs[*i].1))))
        .collect();
    let res = (|| {
        for first in 0..pairs.len() {
            loop {
                while let Some(i) = ready.pop() {
                    let old = key(&now[i]);
                    wait.remove(&i);
                    step(i, pairs[i].1.clone(), &mut now)?;
                    // Somebody may have waited for the name.
                    ready.extend(wants.get(&old).filter(|n| wait.contains(n) && **n != i));
                }
                if !wait.contains(&first) {
                    break;
                }
                // Only circles are left.
                let old = key(&now[first]);
                step(first, crate::fsutil::aside(&pairs[first].0), &mut now)?;
                ready.extend(wants.get(&old).filter(|n| wait.contains(n)));
            }
        }
        Ok(())
    })();
    let Err((path, error)) = res else { return Ok(()) };
    for (i, from, to) in steps.iter().rev() {
        if now[*i] == *to && rename_new(to, from).is_ok() {
            now[*i] = from.clone();
        }
    }
    let stuck = now.into_iter().zip(pairs).filter(|(n, p)| *n != p.0).map(|(n, p)| (n, p.0.clone())).collect();
    Err(Failure { path, error, stuck })
}

/// `fs::rename` replaces existing files; this one refuses.
pub fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    if fs::symlink_metadata(to).is_ok() && !crate::fsutil::same_file(from, to) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("{}: {}", tr("The file already exists"), fs::show(to)),
        ));
    }
    fs::rename(from, to)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(p: &str) -> Source {
        Source { path: PathBuf::from("dir").join(p), is_dir: false, modified: None, size: 0 }
    }
    fn one(name: &str, rules: Rules) -> String {
        preview(&[src(name)], &rules).unwrap()[0].new.clone()
    }

    #[test]
    fn replacing_in_a_part_of_the_name() {
        let r = |area, find: &str, replace: &str, regex| Rules { area, find: find.into(), replace: replace.into(), regex, ..Default::default() };
        for (area, name) in [(Area::Whole, "bbb.bbb"), (Area::Name, "bbb.aaa"), (Area::Extension, "aaa.bbb")] {
            assert_eq!(one("aaa.aaa", r(area, "a", "b", false)), name);
        }
        assert_eq!(one("a.b.jpg", r(Area::Name, "^", "x", true)), "xa.b.jpg");
        assert_eq!(one("a.b.jpg", r(Area::Name, "$", "x", true)), "a.bx.jpg");
        assert_eq!(one("plain", r(Area::Extension, "plain", "x", false)), "plain");
        assert_eq!(one("a.bak", r(Area::Extension, "bak", "", false)), "a");
        assert_eq!(trial("IMG_12", &r(Area::Whole, r"(\d+)", "<$1>", true)).unwrap(), "IMG_<12>");
        assert!(trial("a", &r(Area::Whole, "(", "", true)).is_err());
        for (mask, name) in EXAMPLES {
            let f = Source { path: PathBuf::from("folder/photo.jpg"), is_dir: false, modified: crate::format::parse_date_seconds("2026-12-31 12:00:00"), size: 0 };
            let rules = Rules { name: mask.into(), ..Default::default() };
            assert_eq!(preview(&[f], &rules).unwrap()[0].new, name, "{mask}");
        }
    }

    /// Chains and circles in any order, and nothing by halves.
    #[test]
    fn names_that_wait_for_each_other() {
        let t = tempfile::tempdir().unwrap();
        let p = |s: &str| t.path().join(s);
        let set = || (0..6).for_each(|i| std::fs::write(p(&i.to_string()), i.to_string()).unwrap());
        let read = || (0..7).map(|i| std::fs::read_to_string(p(&i.to_string())).unwrap_or_else(|_| "-".into())).collect::<String>();
        let list = |l: &[(u32, u32)]| -> Vec<_> { l.iter().map(|(a, b)| (p(&a.to_string()), p(&b.to_string()))).collect() };
        for (pairs, end) in [
            // Everything one further, from both ends.
            (vec![(0, 1), (1, 2), (2, 3), (3, 4), (4, 5), (5, 6)], "-012345"),
            (vec![(5, 6), (4, 5), (3, 4), (2, 3), (1, 2), (0, 1)], "-012345"),
            // Two circles and one that stays.
            (vec![(0, 1), (1, 0), (2, 2), (3, 4), (4, 5), (5, 3)], "102534-"),
        ] {
            set();
            all(&list(&pairs)).unwrap();
            assert_eq!(read(), end);
            let _ = std::fs::remove_file(p("6"));
        }
        set();
        std::fs::write(p("6"), "6").unwrap();
        let f = all(&list(&[(0, 1), (1, 0), (2, 3), (3, 6)])).unwrap_err();
        assert!(f.path == p("3") && f.stuck.is_empty(), "{f:?}");
        assert_eq!((read(), std::fs::read_dir(t.path()).unwrap().count()), ("0123456".into(), 7));
        // Only the letters change.
        std::fs::write(p("name"), "n").unwrap();
        all(&[(p("name"), p("NAME")), (p("6"), p("7"))]).unwrap();
        assert!(std::fs::read_dir(t.path()).unwrap().any(|i| i.unwrap().file_name() == "NAME"));
    }

    #[test]
    fn slices() {
        assert_eq!(slice("abcdef", "2"), "b");
        assert_eq!(slice("abcdef", "2:4"), "bcd");
        assert_eq!(slice("abcdef", "2,2"), "bc");
        assert_eq!(slice("abcdef", "-1"), "f");
        assert_eq!(slice("abcdef", "-3:-1"), "def");
        assert_eq!(slice("abcdef", "3:"), "cdef");
        assert_eq!(slice("abcdef", "9"), "");
        assert_eq!(slice("abcdef", "-2,3"), "cde");
        assert_eq!(slice("имя", "1:2"), "им");
    }

    /// The masks of Total Commander.
    #[test]
    fn ranges_with_a_dash() {
        let r = |n: &str| Rules { name: n.into(), ..Default::default() };
        for mask in ["[N1-3]", "[N1:3]", "[N1,3]"] {
            assert_eq!(one("abcdef.txt", r(mask)), "abc.txt", "{mask}");
        }
        for (mask, name) in [("[N2-]", "bcdef"), ("[N2--2]", "bcde"), ("[N-3-2]", "de"), ("[N-3-]", "def"), ("[N-3--1]", "def"), ("[N3-99]", "cdef")] {
            assert_eq!(one("abcdef.txt", r(mask)), format!("{name}.txt"), "{mask}");
        }
        assert_eq!(one("привет.txt", r("[N1-3]")), "при.txt");
        assert_eq!(one("ab.txt", r("[N1-3]")), "ab.txt");
    }

    #[test]
    fn unknown_placeholders() {
        let error = |n: &str| {
            let r = Rules { name: n.into(), ..Default::default() };
            preview(&[src("abc.txt")], &r).unwrap().remove(0).error
        };
        for mask in ["[YMD]", "[h]", "[N]-[X]", "[N1x]", "[N1-2-3]", "[Cx]", "[]", "[N"] {
            assert!(error(mask).is_some(), "{mask}");
        }
        for mask in ["[N]", "[N2]", "[C]", "[C10]", "[[]YMD[]]", "[N][YYYY]", "a[P]"] {
            assert_eq!(error(mask), None, "{mask}");
        }
    }

    #[test]
    fn masks() {
        let r = |n: &str| Rules { name: n.into(), width: 3, start: 5, step: 10, ..Default::default() };
        let files = [src("a.txt"), src("b.txt")];
        let p = preview(&files, &r("[N]_[C]")).unwrap();
        assert_eq!((p[0].new.as_str(), p[1].new.as_str()), ("a_005.txt", "b_015.txt"));
        assert_eq!(one("x.y.txt", r("[P]-[N]")), "dir-x.y.txt");
        assert_eq!(one("x.txt", r("[[][N][]]")), "[x].txt");
        assert_eq!(one("x.txt", r("[N")), "[N.txt");
    }

    #[test]
    fn search_and_case() {
        let r = Rules { find: ".".into(), replace: "$0_".into(), ..Default::default() };
        assert_eq!(one("a.b.txt", r), "a$0_b$0_txt");
        let r = Rules {
            find: r"(\d+)-(\d+)".into(),
            replace: "$2-$1".into(),
            regex: true,
            ..Default::default()
        };
        assert_eq!(one("10-20.txt", r), "20-10.txt");
        let r = Rules { name_case: Case::Words, ext_case: Case::Lower, ..Default::default() };
        assert_eq!(one("моя ПЕСНЯ.MP3", r), "Моя Песня.mp3");
        let bad = Rules { find: "(".into(), regex: true, ..Default::default() };
        assert!(preview(&[src("a")], &bad).is_err());
    }

    #[test]
    fn conflicts_and_swaps() {
        let t = tempfile::tempdir().unwrap();
        let mk = |n: &str| {
            let p = t.path().join(n);
            fs::write(&p, n).unwrap();
            Source { path: p, is_dir: false, modified: None, size: 0 }
        };
        let files = [mk("1.txt"), mk("2.txt")];
        mk("9.txt");
        let same = Rules { name: "x".into(), ..Default::default() };
        assert!(preview(&files, &same).unwrap()[1].error.is_some());
        let busy = Rules { name: "9".into(), ..Default::default() };
        assert!(preview(&files[..1], &busy).unwrap()[0].error.is_some());

        // 1 -> 2, 2 -> 1.
        let swap = Rules { name: "[C2]".into(), step: -1, ..Default::default() };
        let p = preview(&files, &swap).unwrap();
        assert!(p.iter().all(|p| p.error.is_none()), "{p:?}");
        all(&pairs(&files, &p).unwrap()).unwrap();
        assert_eq!(fs::read_to_string(t.path().join("2.txt")).unwrap(), "1.txt");
        assert_eq!(fs::read_to_string(t.path().join("1.txt")).unwrap(), "2.txt");
    }
}
