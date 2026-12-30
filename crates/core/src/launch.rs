//! Programs that the user has made commands of. The arguments are split first and
//! filled in afterwards, so that a path is always one argument, whatever is in it.

use crate::config::Program;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What the arguments can speak of.
#[derive(Clone, Debug, Default)]
pub struct Place {
    /// The selected files, or the one under the cursor.
    pub files: Vec<PathBuf>,
    /// The one under the cursor.
    pub file: Option<PathBuf>,
    pub folder: PathBuf,
    /// The folder of the second panel.
    pub other: PathBuf,
}

const FILES: &str = "{files}";
const NAMES: [&str; 4] = ["{file}", "{name}", "{folder}", "{other}"];

/// Whether the command makes sense only with a file.
pub fn needs_file(p: &Program) -> bool {
    [FILES, "{file}", "{name}"].iter().any(|n| p.arguments.contains(n) || p.folder.contains(n))
}

/// Spaces separate arguments, except within quotes; two quotes there are one.
pub fn split(text: &str) -> Vec<String> {
    let (mut out, mut cur, mut quoted) = (Vec::new(), None::<String>, false);
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                cur.get_or_insert_default().push('"');
            }
            '"' => {
                quoted = !quoted;
                cur.get_or_insert_default();
            }
            c if c.is_whitespace() && !quoted => out.extend(cur.take()),
            c => cur.get_or_insert_default().push(c),
        }
    }
    out.extend(cur);
    out
}

fn fill(text: &str, file: Option<&Path>, place: &Place) -> OsString {
    let mut out = OsString::new();
    let mut rest = text;
    while let Some(at) = rest.find('{') {
        out.push(&rest[..at]);
        rest = &rest[at..];
        let known = NAMES.iter().chain(&[FILES]).find(|n| rest.starts_with(**n));
        let Some(name) = known else {
            out.push("{");
            rest = &rest[1..];
            continue;
        };
        match *name {
            FILES => out.push(file.unwrap_or(Path::new(""))),
            "{file}" => out.push(place.file.as_deref().unwrap_or(Path::new(""))),
            "{name}" => out.push(place.file.as_deref().and_then(Path::file_name).unwrap_or_default()),
            "{folder}" => out.push(&place.folder),
            _ => out.push(&place.other),
        }
        rest = &rest[name.len()..];
    }
    out.push(rest);
    out
}

/// The arguments for the program. One with `{files}` is repeated for every file.
pub fn arguments(template: &str, place: &Place) -> Vec<OsString> {
    let mut out = Vec::new();
    for part in split(template) {
        match part.contains(FILES) {
            true => out.extend(place.files.iter().map(|f| fill(&part, Some(f), place))),
            false => out.push(fill(&part, None, place)),
        }
    }
    out
}

/// Where the program starts.
pub fn folder(p: &Program, place: &Place) -> PathBuf {
    match p.folder.trim().trim_matches('"') {
        "" => place.folder.clone(),
        text => fill(text, None, place).into(),
    }
}

pub fn run(p: &Program, place: &Place) -> io::Result<()> {
    let program = p.program.trim().trim_matches('"');
    if program.is_empty() {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut c = Command::new(program);
    c.args(arguments(&p.arguments, place)).current_dir(folder(p, place));
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // A program for the console gets one, the others do not care.
        const CREATE_NEW_CONSOLE: u32 = 0x10;
        c.creation_flags(CREATE_NEW_CONSOLE);
    }
    c.spawn().map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place() -> Place {
        let files = ["/a b/one \"x\".txt", "/a b/{name}.txt"].map(PathBuf::from).to_vec();
        Place { file: files.first().cloned(), files, folder: "/a b".into(), other: "/c".into() }
    }

    #[test]
    fn a_path_is_one_argument() {
        let of = |t: &str| -> Vec<String> {
            arguments(t, &place()).into_iter().map(|a| a.into_string().unwrap()).collect()
        };
        assert_eq!(of("-x {files}"), ["-x", "/a b/one \"x\".txt", "/a b/{name}.txt"]);
        assert_eq!(of("--in={files} \"to {other}\""), ["--in=/a b/one \"x\".txt", "--in=/a b/{name}.txt", "to /c"]);
        assert_eq!(of("{name} {folder}/{} {what}"), ["one \"x\".txt", "/a b/{}", "{what}"]);
        assert_eq!(of(r#"a "" "say ""hi""" "#), ["a", "", "say \"hi\""]);
        assert!(of("  ").is_empty());
    }

    #[test]
    fn the_folder_of_the_program() {
        let p = |folder: &str| Program { folder: folder.into(), arguments: "{folder}".into(), ..Default::default() };
        assert_eq!(folder(&p(""), &place()), Path::new("/a b"));
        assert_eq!(folder(&p("\"{other}\""), &place()), Path::new("/c"));
        assert!(!needs_file(&p("")) && needs_file(&p("{file}")));
    }

    #[cfg(windows)]
    #[test]
    fn programs_get_what_was_written() {
        let t = tempfile::tempdir().unwrap();
        let dir = t.path().join("a & b (c)");
        std::fs::create_dir(&dir).unwrap();
        let file = dir.join("it's 100% ^.txt");
        std::fs::write(&file, "1").unwrap();
        // A script tells what has come through all the quoting.
        let script = dir.join("say it.ps1");
        std::fs::write(&script, "[IO.File]::WriteAllLines(\"$PSScriptRoot\\out\", [string[]]($args + $pwd.Path))").unwrap();
        let p = Program {
            program: "powershell.exe".into(),
            arguments: "-NoProfile -ExecutionPolicy Bypass -File \"{folder}\\say it.ps1\" {files} \"two words\"".into(),
            ..Default::default()
        };
        let place = Place { files: vec![file.clone()], file: Some(file.clone()), folder: dir.clone(), ..Default::default() };
        run(&p, &place).unwrap();
        let mut said = String::new();
        for _ in 0..200 {
            std::thread::sleep(std::time::Duration::from_millis(100));
            said = std::fs::read_to_string(dir.join("out")).unwrap_or_default();
            if said.lines().count() == 3 {
                break;
            }
        }
        let want = [file.display().to_string(), "two words".into(), dir.display().to_string()];
        assert_eq!(said.lines().collect::<Vec<_>>(), want);
    }
}
