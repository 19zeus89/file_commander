//! Settings that are carried to another computer. Computers, passwords, windows
//! and histories stay at home.

use crate::config::{Bookmark, Config, Program, Settings, Template, Workspace, VERSION};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io;

const FORMAT: &str = "commander-profile";

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub format: String,
    pub version: u32,
    pub settings: Settings,
    pub programs: Vec<Program>,
    pub hotlist: Vec<Bookmark>,
    pub workspaces: Vec<Workspace>,
    pub searches: Vec<Template>,
    pub renames: Vec<crate::rename::Template>,
}

/// A profile that has been read but not used yet.
#[derive(Clone, Debug, Default)]
pub struct Read {
    pub profile: Profile,
    /// Settings that this version does not know, or with values that make no sense.
    pub unknown: Vec<String>,
    /// It comes from a later version of the program.
    pub newer: bool,
}

/// Takes every value that fits and names the others.
pub(crate) fn fill<T: Default + Serialize + DeserializeOwned>(value: Value, unknown: &mut Vec<String>) -> T {
    let Ok(mut whole) = serde_json::to_value(T::default()) else { return T::default() };
    let Value::Object(given) = value else { return T::default() };
    for (name, value) in given {
        let Some(old) = whole.get(&name).cloned() else {
            unknown.push(name);
            continue;
        };
        whole[&name] = value;
        if serde_json::from_value::<T>(whole.clone()).is_err() {
            whole[&name] = old;
            unknown.push(name);
        }
    }
    serde_json::from_value(whole).unwrap_or_default()
}

pub fn write(cfg: &Config) -> io::Result<String> {
    let profile = Profile {
        format: FORMAT.into(),
        version: VERSION,
        settings: cfg.settings.clone(),
        programs: cfg.programs.clone(),
        hotlist: cfg.hotlist.clone(),
        workspaces: cfg.workspaces.clone(),
        searches: cfg.searches.clone(),
        renames: cfg.renames.clone(),
    };
    Ok(serde_json::to_string_pretty(&profile)?)
}

/// Also takes a whole settings file of the program. `None` if it is something else.
pub fn read(text: &str) -> Option<Read> {
    let mut value: Value = serde_json::from_str(text.trim_start_matches('\u{feff}')).ok()?;
    let object = value.as_object_mut()?;
    let own = object.get("format").and_then(Value::as_str) == Some(FORMAT);
    let settings = object.remove("settings").filter(Value::is_object)?;
    let mut unknown = Vec::new();
    let mut profile: Profile = fill(value, &mut unknown);
    if !own {
        // The rest of a settings file is not for others.
        unknown.clear();
    }
    profile.settings = fill(settings, &mut unknown);
    let newer = profile.version > VERSION;
    Some(Read { profile, unknown, newer })
}

/// A name for one more command.
pub fn free_id(programs: &[Program]) -> String {
    (1..).map(|n| format!("User.{n}")).find(|id| !programs.iter().any(|p| p.id == *id)).unwrap()
}

impl Config {
    /// Uses a profile. What it does not speak of stays: the keys of this system if
    /// it comes from another one, own commands and folders that it does not have.
    pub fn adopt(&mut self, new: Profile) {
        let mut settings = new.settings;
        let same = |a: &Program, b: &Program| {
            (&a.title, &a.program, &a.arguments, &a.folder) == (&b.title, &b.program, &b.arguments, &b.folder)
        };
        let mut programs = Vec::<Program>::new();
        for mut p in new.programs {
            p.trusted = self.programs.iter().any(|mine| mine.trusted && same(mine, &p));
            if p.id.is_empty() || programs.iter().any(|q| q.id == p.id) {
                p.id = free_id(&programs);
            }
            programs.push(p);
        }
        // Mine get other names if theirs are taken, and my keys follow them.
        let mut renamed = Vec::new();
        for mine in std::mem::take(&mut self.programs) {
            let old = mine.id.clone();
            let id = match programs.iter().find(|p| same(p, &mine)) {
                Some(p) => p.id.clone(),
                None => {
                    let taken = programs.iter().any(|p| p.id == old);
                    let id = if taken { free_id(&programs) } else { old.clone() };
                    programs.push(Program { id: id.clone(), ..mine });
                    id
                }
            };
            renamed.push((old, id));
        }
        self.programs = programs;
        for (os, mine) in std::mem::take(&mut self.settings.keys) {
            settings.keys.entry(os).or_insert_with(|| {
                let id = |name: String| renamed.iter().find(|r| r.0 == name).map_or(name.clone(), |r| r.1.clone());
                mine.into_iter().map(|(name, keys)| (id(name), keys)).collect()
            });
        }
        if settings.drag_moves.is_none() {
            settings.drag_moves = self.settings.drag_moves;
        }
        self.settings = settings;
        for b in new.hotlist {
            if !self.hotlist.iter().any(|h| h.path == b.path) {
                self.hotlist.push(b);
            }
        }
        for w in new.workspaces {
            if !self.workspaces.iter().any(|t| t.name == w.name) {
                self.workspaces.push(w);
            }
        }
        for s in new.searches {
            if !self.searches.iter().any(|t| t.name == s.name) {
                self.searches.push(s);
            }
        }
        for r in new.renames {
            if !self.renames.iter().any(|t| t.name == r.name) {
                self.renames.push(r);
            }
        }
    }

    /// The settings of a new installation. Own commands, folders and computers stay.
    pub fn reset(&mut self) {
        self.settings = Settings { drag_moves: Some(false), ..Default::default() };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{SizeFormat, Theme};

    fn program(id: &str, title: &str) -> Program {
        Program { id: id.into(), title: title.into(), program: "x".into(), trusted: true, ..Default::default() }
    }

    fn keys(command: &str, key: &str) -> std::collections::BTreeMap<String, Vec<String>> {
        [(command.to_string(), vec![key.to_string()])].into()
    }

    #[test]
    fn there_and_back() {
        let mut cfg = Config::default();
        cfg.settings.theme = Theme::Dark;
        cfg.settings.keys.insert("windows".into(), keys("View", "F9"));
        cfg.command_history.push("secret".into());
        cfg.servers.push(commander_ssh::Server { host: "secret".into(), ..Default::default() });
        cfg.programs.push(program("User.1", "Pack"));
        cfg.keep_workspace(Workspace { name: "Work".into(), ..Default::default() });
        let text = write(&cfg).unwrap();
        assert!(!text.contains("secret"));
        let read = read(&text).unwrap();
        assert!(read.unknown.is_empty() && !read.newer);
        let mut other = Config::default();
        other.adopt(read.profile);
        assert_eq!(other.settings.theme, Theme::Dark);
        assert_eq!(other.settings.keys, cfg.settings.keys);
        assert_eq!(other.workspaces, cfg.workspaces);
        // It has not been seen on this computer.
        assert!(!other.programs[0].trusted);
    }

    #[test]
    fn what_does_not_fit_is_named() {
        let text = r#"{"format":"commander-profile","version":99,"later":1,
            "settings":{"theme":"Pink","size_format":"Bytes","glow":true}}"#;
        let r = read(text).unwrap();
        assert!(r.newer);
        assert_eq!(r.unknown, ["later", "glow", "theme"]);
        assert_eq!((r.profile.settings.theme, r.profile.settings.size_format), (Theme::System, SizeFormat::Bytes));
        assert!(read("{}").is_none() && read("no").is_none() && read("[1]").is_none());
        // A settings file has more in it, which is not an error.
        assert!(read(&serde_json::to_string(&Config::default()).unwrap()).unwrap().unknown.is_empty());
    }

    #[test]
    fn mine_is_not_lost() {
        let mut cfg = Config { programs: vec![program("User.1", "Mine")], ..Default::default() };
        cfg.settings.keys.insert("windows".into(), keys("User.1", "Ctrl+1"));
        cfg.settings.keys.insert("macos".into(), keys("View", "F3"));
        let mut new = Profile { programs: vec![program("User.1", "Theirs")], ..Default::default() };
        new.settings.keys.insert("macos".into(), keys("View", "F13"));
        cfg.adopt(new);
        let titles: Vec<_> = cfg.programs.iter().map(|p| (&p.id[..], &p.title[..], p.trusted)).collect();
        assert_eq!(titles, [("User.1", "Theirs", false), ("User.2", "Mine", true)]);
        assert_eq!(cfg.settings.keys["windows"], keys("User.2", "Ctrl+1"));
        assert_eq!(cfg.settings.keys["macos"], keys("View", "F13"));
    }
}
