//! What an operation has to ask, and the answers. Both interfaces show the same texts.

use crate::format::{date_full, grouped, human};
use crate::links::Sample;
use crate::{fs, fsutil, tr};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Exists {
    Ask,
    Overwrite,
    Skip,
    OverwriteOlder,
    OverwriteSmaller,
    OverwriteLarger,
    AutoRename,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Answer {
    /// The flag means "for all the following files".
    Exists(Exists, bool),
    Rename(String),
    /// The one that is there gets another name.
    RenameOld(String),
    /// Of two files: tell whether the contents are the same, then ask again.
    Compare,
    /// The one that is there goes, although it is something else.
    Replace,
    /// Of a folder: what is in it goes to the folder that is there.
    Merge,
    MergeAll,
    Append,
    Retry,
    Skip,
    SkipAll,
    /// Of a link: what it leads to instead of the link.
    Contents,
    ContentsAll,
    /// Of a file with several names: this name goes, the contents stay.
    NameOnly,
    NameOnlyAll,
    /// Links inside of copied folders: lead to the copy, or still to the original.
    ToCopy,
    ToOriginal,
    /// In spite of what the question has told.
    Continue,
    Password(String),
    Cancel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Thing {
    File,
    Folder,
    Link,
}

impl Thing {
    pub fn of(meta: &fs::Metadata) -> Thing {
        match () {
            _ if meta.file_type().is_symlink() => Thing::Link,
            _ if meta.is_dir() => Thing::Folder,
            _ => Thing::File,
        }
    }

    pub fn name(self) -> String {
        tr(match self {
            Thing::File => "File",
            Thing::Folder => "Folder",
            Thing::Link => "Link",
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileInfo {
    pub path: PathBuf,
    pub thing: Thing,
    pub size: u64,
    pub modified: Option<SystemTime>,
    /// It is inside of an archive.
    pub packed: bool,
    /// Where a link leads.
    pub target: Option<PathBuf>,
    /// The names (hard links) of the file.
    pub names: u64,
    /// The files in a folder and their size.
    pub inside: Option<(u64, u64)>,
}

impl FileInfo {
    pub fn new(path: &Path, thing: Thing, size: u64, modified: Option<SystemTime>) -> FileInfo {
        FileInfo { path: path.into(), thing, size, modified, packed: false, target: None, names: 1, inside: None }
    }

    pub fn of(path: &Path, meta: &fs::Metadata) -> FileInfo {
        FileInfo::new(path, Thing::of(meta), meta.len(), meta.modified().ok())
    }

    pub fn packed(path: &str, thing: Thing, size: u64, modified: Option<SystemTime>) -> FileInfo {
        FileInfo { packed: true, ..FileInfo::new(Path::new(path), thing, size, modified) }
    }

    /// What is needed only if it is shown.
    pub fn complete(mut self) -> FileInfo {
        if !self.packed {
            match self.thing {
                Thing::Link => self.target = fs::read_link(&self.path).ok(),
                Thing::File => self.names = fsutil::names(&self.path).map_or(1, |n| n.0),
                Thing::Folder => {}
            }
        }
        self
    }

    fn lines(&self, other: &FileInfo) -> Vec<String> {
        let mut kind = self.thing.name();
        match self.thing {
            Thing::File if self.packed && self.size == 0 => {}
            Thing::File => {
                kind += &format!(", {} {}", grouped(self.size), tr("bytes"));
                if other.thing == Thing::File && !other.packed | (other.size > 0) {
                    match self.size.cmp(&other.size) {
                        std::cmp::Ordering::Greater => kind += &format!(" ({})", tr("larger")),
                        std::cmp::Ordering::Less => kind += &format!(" ({})", tr("smaller")),
                        _ => {}
                    }
                }
            }
            Thing::Folder => {
                if let Some((files, bytes)) = self.inside {
                    kind += &format!(", {}: {files}", tr("files"));
                    if bytes > 0 {
                        kind += &format!(", {}", human(bytes));
                    }
                }
            }
            Thing::Link => {
                if let Some(t) = &self.target {
                    kind += &format!(" → {}", fs::show(t));
                }
            }
        }
        let mut out = vec![kind];
        if let Some(t) = self.modified {
            let mut date = date_full(Some(t));
            if let Some(o) = other.modified.filter(|_| self.thing != Thing::Folder) {
                match t.cmp(&o) {
                    std::cmp::Ordering::Greater => date += &format!(" ({})", tr("newer")),
                    std::cmp::Ordering::Less => date += &format!(" ({})", tr("older")),
                    _ => {}
                }
            }
            out.push(date);
        }
        out
    }
}

/// The result of comparing two files.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Verdict {
    Same,
    /// From this byte on.
    Differ(u64),
}

/// Why the user is asked about a file that seemed to be decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Since {
    /// It is not the one that the last answer was about.
    Answer,
    /// It is not the one that was there when two folders were compared.
    Comparison,
    /// There was none at that time.
    Nothing,
}

/// One of the two things that want the same name, as it is shown.
#[derive(Clone, Debug, PartialEq)]
pub struct Side {
    pub title: String,
    pub path: String,
    pub lines: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Question {
    /// Two files, or two links. `free` is a name that nobody has. `many`: there may
    /// be more questions like this. `since`: somebody has changed the target.
    FileExists {
        source: FileInfo,
        target: FileInfo,
        verdict: Option<Verdict>,
        free: String,
        many: bool,
        append: bool,
        since: Option<Since>,
    },
    /// Two folders.
    FolderExists { source: FileInfo, target: FileInfo, free: String, many: bool },
    /// A file, a folder and a link: two of them.
    OtherThing { source: FileInfo, target: FileInfo, free: String, many: bool },
    /// The file system there does not take names of this length.
    LongName { path: PathBuf, limit: usize, free: String },
    Error { path: PathBuf, message: String },
    NoSpace { need: u64, free: u64 },
    Password { text: String },
    /// The link cannot be made there.
    Link { path: PathBuf, target: PathBuf, message: String },
    /// A folder comes to a place where a link to another folder is.
    FolderLink { source: PathBuf, path: PathBuf, target: PathBuf },
    /// The file to wipe has more names. Their number is not known everywhere.
    OtherNames { path: PathBuf, names: Option<u64> },
    /// A link among the files to pack. `outside`: it leads out of them.
    PackLink { path: PathBuf, target: PathBuf, outside: bool },
    /// Links lead to something that is copied with them. `outside`: how many others.
    InnerLinks { count: usize, outside: usize, sample: Sample },
    /// The same when something is moved, but links cannot be made there.
    LinksLost { link: PathBuf, target: PathBuf, message: String },
}

impl Question {
    pub fn title(&self) -> String {
        match self {
            Question::FileExists { since: Some(Since::Answer | Since::Comparison), .. } => tr("The existing file has changed"),
            Question::FileExists { source, .. } if source.thing == Thing::Link => tr("The link already exists"),
            Question::FileExists { .. } => tr("The file already exists"),
            Question::FolderExists { .. } => tr("The folder already exists"),
            Question::OtherThing { target, .. } => tr(match target.thing {
                Thing::File => "There is a file with this name",
                Thing::Folder => "There is a folder with this name",
                Thing::Link => "There is a link with this name",
            }),
            Question::LongName { .. } => tr("The name is too long"),
            Question::Error { .. } => tr("Error"),
            Question::NoSpace { .. } => tr("Not enough free space"),
            Question::Password { .. } => tr("Password required"),
            Question::Link { .. } => tr("The link cannot be created here"),
            Question::FolderLink { .. } => tr("There is a link to another folder"),
            Question::OtherNames { names: Some(_), .. } => tr("The file has other names"),
            Question::OtherNames { names: None, .. } => tr("The file may have other names"),
            Question::PackLink { .. } => tr("Links cannot be kept in the archive"),
            Question::InnerLinks { .. } => tr("Where shall the links lead?"),
            Question::LinksLost { .. } => tr("The links cannot be kept"),
        }
    }

    /// The two things that want the same name: the one that is there, and the new one.
    pub fn sides(&self) -> Option<[Side; 2]> {
        let (Question::FileExists { source, target, .. }
        | Question::FolderExists { source, target, .. }
        | Question::OtherThing { source, target, .. }) = self
        else {
            return None;
        };
        let side = |title: &str, f: &FileInfo, other: &FileInfo| Side {
            title: tr(title),
            path: fs::show(&f.path),
            lines: f.lines(other),
        };
        Some([side("The existing one", target, source), side("The new one", source, target)])
    }

    /// The whole question.
    pub fn text(&self) -> String {
        let Some(sides) = self.sides() else { return self.comment() };
        let mut all: Vec<String> =
            sides.iter().map(|s| format!("{}:\n{}\n{}", s.title, s.path, s.lines.join(", "))).collect();
        all.push(self.comment());
        all.retain(|t| !t.is_empty());
        all.join("\n\n")
    }

    /// The question without what [`Question::sides`] tell.
    pub fn comment(&self) -> String {
        match self {
            Question::FileExists { source, target, verdict, since, .. } => {
                let mut all = Vec::new();
                all.extend(since.map(|s| {
                    tr(match s {
                        Since::Answer => "Somebody has changed it after your last answer. It has not been replaced.",
                        Since::Comparison => "Somebody has changed it since the folders were compared. It has not been replaced.",
                        Since::Nothing => "It was not there when the folders were compared.",
                    })
                }));
                match verdict {
                    Some(Verdict::Same) => all.push(tr("Compared: the contents are the same.")),
                    Some(Verdict::Differ(at)) => {
                        all.push(format!("{} {}.", tr("Compared: the contents differ, the first time at byte"), grouped(*at)))
                    }
                    None if source.thing == Thing::File && !source.packed && source.modified == target.modified => {
                        all.push(tr(if source.size == target.size {
                            "The dates and the sizes are the same, but the contents may be different. Comparing shows it."
                        } else {
                            "The dates are the same, but the sizes are not: these are different files."
                        }))
                    }
                    None => {}
                }
                if target.names > 1 {
                    all.push(format!(
                        "{}: {}. {}",
                        tr("Names of the existing file (hard links)"),
                        target.names,
                        tr("If it is overwritten, only this name gets the new contents, the others keep the old ones.")
                    ));
                }
                all.join("\n")
            }
            Question::FolderExists { .. } => {
                tr("The contents can be merged. Nothing in the existing folder is deleted then, and files with the same names are asked about.")
            }
            Question::OtherThing { target, .. } => tr(match target.thing {
                Thing::File => "If it is replaced, the existing file is deleted. This cannot be undone.",
                Thing::Folder => {
                    "If it is replaced, the existing folder is deleted with everything that is in it. This cannot be undone."
                }
                Thing::Link => "If it is replaced, the existing link is deleted. What it leads to stays as it is.",
            }),
            Question::LongName { path, limit, .. } => {
                let name = path.file_name().map(fs::show_name).unwrap_or_default();
                format!(
                    "{}\n\n{}: {}. {}: {limit}.",
                    fs::show(path),
                    tr("Length of the name"),
                    fsutil::name_length(&name, path),
                    tr("Possible at this place")
                )
            }
            Question::Error { path, message } => format!("{}\n{message}", fs::show(path)),
            Question::NoSpace { need, free } => format!(
                "{}: {}\n{}: {}",
                tr("Required"),
                human(*need),
                tr("Available"),
                human(*free)
            ),
            Question::Password { text } => text.clone(),
            Question::Link { path, target, message } => {
                format!("{}\n→ {}\n\n{message}", fs::show(path), fs::show(target))
            }
            Question::FolderLink { source, path, target } => format!(
                "{}\n→ {}\n\n{}\n{}",
                fs::show(path),
                fs::show(target),
                tr("Everything written there would get into the other folder. It should come from:"),
                fs::show(source)
            ),
            Question::OtherNames { path, names } => {
                let mut text = fs::show(path) + "\n\n";
                text += &match names {
                    Some(n) => format!("{}: {n}\n", tr("Names of this file (hard links)")),
                    None => tr("It is not known how many names the file has, so it is not wiped.") + "\n",
                };
                text + &tr("Wiping would destroy the contents under all names. Without it the contents stay readable under the others.")
            }
            Question::PackLink { path, target, outside } => {
                let text = if *outside {
                    "The link leads out of the packed files. What is there can be packed instead of it."
                } else {
                    "What the link leads to can be packed instead of it."
                };
                format!("{}\n→ {}\n\n{}", fs::show(path), fs::show(target), tr(text))
            }
            Question::InnerLinks { count, outside, sample } => {
                let mut text = format!("{}: {count}\n", tr("Links to something that is copied with them"));
                if *outside > 0 {
                    text += &format!("{}: {outside}\n", tr("Other links, they keep their address"));
                }
                format!(
                    "{text}\n{}\n→ {}\n\n{}\n→ {}\n\n{}",
                    fs::show(&sample.link),
                    fs::show(&sample.target),
                    tr("In an independent copy the link leads to the copied data:"),
                    fs::show(&sample.new_target),
                    tr("Otherwise it leads to the original: what is changed through the link changes there.")
                )
            }
            Question::LinksLost { link, target, message } => format!(
                "{}\n→ {}\n\n{message}\n\n{}",
                fs::show(link),
                fs::show(target),
                tr("The links would go on leading to the old place, where nothing is any more. Nothing has been changed yet.")
            ),
        }
    }

    /// Buttons in display order; the first one is the default.
    pub fn buttons(&self) -> Vec<(String, Answer)> {
        use Answer as A;
        match self {
            Question::FileExists { source, target, many, append, .. } => {
                let files = source.thing == Thing::File;
                let all = [
                    ("Overwrite", A::Exists(Exists::Overwrite, false), true),
                    ("Overwrite all", A::Exists(Exists::Overwrite, true), *many),
                    ("Overwrite all older", A::Exists(Exists::OverwriteOlder, true), *many && files),
                    ("Skip", A::Exists(Exists::Skip, false), true),
                    ("Skip all", A::Exists(Exists::Skip, true), *many),
                    ("Overwrite all smaller", A::Exists(Exists::OverwriteSmaller, true), *many && files),
                    ("Rename the new one", A::Rename(String::new()), true),
                    ("Rename all new ones", A::Exists(Exists::AutoRename, true), *many),
                    ("Overwrite all larger", A::Exists(Exists::OverwriteLarger, true), *many && files),
                    ("Rename the existing one", A::RenameOld(String::new()), true),
                    ("Append", A::Append, files && *append),
                    ("Compare", A::Compare, files && !source.packed && !target.packed),
                    ("Cancel", A::Cancel, true),
                ];
                all.into_iter().filter(|b| b.2).map(|(text, answer, _)| (tr(text), answer)).collect()
            }
            Question::FolderExists { many, .. } => {
                let mut all = vec![
                    (tr("Merge"), A::Merge),
                    (tr("Skip"), A::Skip),
                    (tr("Rename the new one"), A::Rename(String::new())),
                ];
                if *many {
                    all.push((tr("Merge all"), A::MergeAll));
                    all.push((tr("Skip all"), A::SkipAll));
                }
                all.push((tr("Cancel"), A::Cancel));
                all
            }
            // "Overwrite all" does not count here, each one is asked about.
            Question::OtherThing { many, .. } => {
                let mut all = vec![
                    (tr("Skip"), A::Skip),
                    (tr("Rename the new one"), A::Rename(String::new())),
                    (tr("Rename the existing one"), A::RenameOld(String::new())),
                ];
                if *many {
                    all.push((tr("Skip all"), A::SkipAll));
                }
                all.push((tr("Delete and replace"), A::Replace));
                all.push((tr("Cancel"), A::Cancel));
                all
            }
            Question::LongName { .. } => vec![
                (tr("Use the new name"), A::Rename(String::new())),
                (tr("Skip"), A::Skip),
                (tr("Skip all"), A::SkipAll),
                (tr("Cancel"), A::Cancel),
            ],
            Question::Error { .. } => vec![
                (tr("Retry"), A::Retry),
                (tr("Skip"), A::Skip),
                (tr("Skip all"), A::SkipAll),
                (tr("Cancel"), A::Cancel),
            ],
            Question::Link { path, .. } => {
                let mut all = vec![
                    (tr("Retry"), A::Retry),
                    (tr("Copy the contents"), A::Contents),
                    (tr("Skip"), A::Skip),
                    (tr("Skip all"), A::SkipAll),
                    (tr("Cancel"), A::Cancel),
                ];
                all.retain(|b| b.1 != A::Contents || fs::metadata(path).is_ok());
                all
            }
            Question::FolderLink { .. } => vec![
                (tr("Skip"), A::Skip),
                (tr("Use the new name"), A::Rename(String::new())),
                (tr("Write to the other folder"), A::Contents),
                (tr("Skip all"), A::SkipAll),
                (tr("Cancel"), A::Cancel),
            ],
            Question::OtherNames { .. } => vec![
                (tr("Skip"), A::Skip),
                (tr("Delete only this name"), A::NameOnly),
                (tr("Skip all"), A::SkipAll),
                (tr("Delete all such names"), A::NameOnlyAll),
                (tr("Cancel"), A::Cancel),
            ],
            // More than the user has chosen is packed only on purpose.
            Question::PackLink { .. } => vec![
                (tr("Skip"), A::Skip),
                (tr("Pack the contents"), A::Contents),
                (tr("Skip all"), A::SkipAll),
                (tr("Pack the contents of all"), A::ContentsAll),
                (tr("Cancel"), A::Cancel),
            ],
            Question::InnerLinks { .. } => vec![
                (tr("Independent copy"), A::ToCopy),
                (tr("Links to the original"), A::ToOriginal),
                (tr("Cancel"), A::Cancel),
            ],
            Question::LinksLost { .. } => vec![
                (tr("Retry"), A::Retry),
                (tr("Continue anyway"), A::Continue),
                (tr("Cancel"), A::Cancel),
            ],
            Question::NoSpace { .. } => vec![
                (tr("Retry"), A::Retry),
                (tr("Continue anyway"), A::Skip),
                (tr("Cancel"), A::Cancel),
            ],
            Question::Password { .. } => {
                vec![(tr("OK"), A::Password(String::new())), (tr("Cancel"), A::Cancel)]
            }
        }
    }

    /// Text field shown above the buttons, if any.
    pub fn input(&self) -> Option<String> {
        match self {
            Question::FileExists { free, .. }
            | Question::FolderExists { free, .. }
            | Question::OtherThing { free, .. }
            | Question::LongName { free, .. } => Some(free.clone()),
            Question::Password { .. } => Some(String::new()),
            Question::FolderLink { path, .. } => {
                Some(fs::show_name(crate::ops::free_name(path).file_name().unwrap_or_default()))
            }
            _ => None,
        }
    }

    /// Its title.
    pub fn label(&self) -> String {
        tr(match self {
            Question::Password { .. } => "Password",
            Question::FileExists { .. } | Question::OtherThing { .. } => "Name for one of them, if both shall stay",
            _ => "New name",
        })
    }

    /// The answer for a button and the text of the field.
    pub fn decide(&self, button: usize, typed: Option<&str>) -> Answer {
        let answers = self.buttons();
        let answer = answers[button.min(answers.len() - 1)].1.clone();
        let Some(typed) = typed else { return answer };
        match answer {
            Answer::Password(_) => Answer::Password(typed.into()),
            Answer::Rename(_) => Answer::Rename(typed.into()),
            Answer::RenameOld(_) => Answer::RenameOld(typed.into()),
            // Who has entered a name and presses Enter means the name.
            Answer::Exists(Exists::Overwrite, false) if self.input().is_some_and(|old| old != typed) => {
                Answer::Rename(typed.into())
            }
            a => a,
        }
    }
}
