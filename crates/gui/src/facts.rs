//! The line under the list of files: everything known about the current one.

use commander_core::{drives, format, fs, network, tr, Entry, Kind, Location};
use commander_ui::Facts;
use std::time::SystemTime;

const GAP: &str = "   ";

/// When the file was made and opened. Nobody waits for another computer because
/// of it.
fn times(e: &Entry, location: &Location) -> (Option<SystemTime>, Option<SystemTime>) {
    let far = location.is_archive() || fs::is_remote(&e.path) || network::contains(&e.path) || drives::is_network(&e.path);
    match if far { None } else { std::fs::symlink_metadata(&e.path).ok() } {
        Some(m) => (m.created().ok(), m.accessed().ok()),
        None => (None, None),
    }
}

/// "15 960 bytes (15.6 K)"
fn whole_size(n: u64) -> String {
    let exact = format!("{} {}", format::grouped(n), tr("bytes"));
    if n < 1024 { exact } else { format!("{exact} ({})", format::human(n)) }
}

/// The attributes in words.
fn words(attrs: u32) -> String {
    if !cfg!(windows) || attrs & fs::UNIX_MODE != 0 {
        return format::attrs(attrs);
    }
    let known = [
        ("Read-only", 0x1),
        ("Hidden", 0x2),
        ("System", 0x4),
        ("Archive attribute", 0x20),
        ("Compressed", 0x800),
        ("Encrypted", 0x4000),
        ("Only in the cloud", 0x40_0000),
    ];
    let set = known.iter().filter(|k| attrs & k.1 != 0);
    set.map(|k| tr(k.0)).collect::<Vec<_>>().join(", ")
}

/// Where a link leads. Another computer is not asked for every step of the cursor.
fn target(e: &Entry) -> Option<String> {
    if !e.is_link() || fs::is_remote(&e.path) {
        return None;
    }
    let to = std::fs::read_link(&e.path).ok()?;
    let gone = if e.kind == Kind::LinkBroken { format!("  ({})", tr("no target")) } else { String::new() };
    Some(format!("{}{gone}", to.display()))
}

/// What is said about a file: the shorter lines are for narrow panels.
pub fn of(e: &Entry, location: &Location, short_size: impl Fn(u64) -> String) -> Facts {
    if e.is_parent() {
        let to = location.parent().map(|(to, _)| to.display());
        let name = to.map_or(e.name.clone(), |to| format!("{}  →  {to}", e.name));
        return Facts { tip: name.as_str().into(), name: name.into(), ..Default::default() };
    }
    let kind = match e.kind {
        Kind::Dir => tr("Folder"),
        Kind::LinkDir => tr("Link to a folder"),
        Kind::LinkFile => tr("Link to a file"),
        Kind::LinkBroken => tr("Broken link"),
        Kind::Other => tr("Special file"),
        Kind::Parent | Kind::File => String::new(),
    };
    let size = match e.kind {
        Kind::File | Kind::LinkFile | Kind::Other => Some(e.size),
        _ => e.dir_size,
    };
    let (made, opened) = times(e, location);
    let full = |t| format::date_full(t);
    let attrs = Some(format::attrs(e.attrs)).filter(|a| a.contains(|c| c != '-')).unwrap_or_default();
    let label = |name: &str, value: String| if value.is_empty() { value } else { format!("{}: {value}", tr(name)) };
    let line = |parts: &[String]| {
        let known: Vec<&str> = parts.iter().map(String::as_str).filter(|p| !p.is_empty()).collect();
        known.join(GAP)
    };
    let whole = size.map(whole_size).unwrap_or_default();
    let middle = [kind.clone(), whole.clone(), full(e.modified), attrs.clone()];
    let more = [label("Created", full(made)), label("Opened", full(opened))];
    let long = [&middle[..], &more[..]].concat();
    let short = [size.map(short_size).unwrap_or_else(|| kind.clone()), format::date(e.modified), attrs];

    let to = target(e);
    let name = location.short_label(e);
    let path = if location.is_archive() { name.clone() } else { fs::show(&e.path) };
    let tip = [
        path,
        kind,
        label("Leads to", to.clone().unwrap_or_default()),
        label("Size", whole),
        label("Modified", full(e.modified)),
        more[0].clone(),
        more[1].clone(),
        label("Attributes", words(e.attrs)),
    ];
    Facts {
        name: to.map_or(name.clone(), |to| format!("{name}  →  {to}")).into(),
        long: line(&long).into(),
        middle: line(&middle).into(),
        short: line(&short).into(),
        tip: tip.iter().filter(|t| !t.is_empty()).cloned().collect::<Vec<_>>().join("\n").into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn everything_known_is_told() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a.txt");
        std::fs::write(&file, vec![b'x'; 2048]).unwrap();
        let e = Entry::from_path(&file).unwrap();
        let here = Location::Local(dir.path().into());
        let f = of(&e, &here, |n| n.to_string());
        assert_eq!(f.name, "a.txt");
        assert!(f.short.starts_with("2048   "), "{}", f.short);
        assert!(f.middle.contains("2 048") && f.middle.contains("(2.0 K)"), "{}", f.middle);
        assert!(f.long.starts_with(f.middle.as_str()) && f.long.len() > f.middle.len());
        assert!(f.tip.starts_with(&*file.to_string_lossy()));

        // Nothing is made up for what is not known.
        let folder = Entry { size: 0, modified: None, ..Entry::from_path(dir.path()).unwrap() };
        let f = of(&folder, &here, |n| n.to_string());
        assert!(!f.middle.contains('0'), "{}", f.middle);
        let f = of(&Entry::parent(PathBuf::from("..")), &here, |n| n.to_string());
        assert_eq!(f.name, format!("..  →  {}", dir.path().parent().unwrap().display()));
        assert_eq!(f.long, "");
    }
}
