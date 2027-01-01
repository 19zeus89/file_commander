//! Workspaces: both panels with their tabs, filters and views under a name. Only
//! paths are kept, so there is nothing in them that opens a computer to others.

use crate::config::{Bookmark, Config, Workspace};
use crate::format;
use crate::fs;
use crate::panel::Panel;
use crate::tr;
use std::path::PathBuf;

impl Workspace {
    pub fn of(name: &str, panels: &[Panel; 2], active: usize) -> Workspace {
        Workspace {
            name: name.into(),
            left: panels[0].save_all(),
            right: panels[1].save_all(),
            active_right: active == 1,
            view_left: Some(panels[0].view),
            view_right: Some(panels[1].view),
        }
    }

    /// The panels; nothing has been read yet. `home` is for a panel without a folder.
    pub fn panels(&self, home: PathBuf) -> [Panel; 2] {
        [
            Panel::restore(&self.left, self.view_left.unwrap_or_default(), home.clone()),
            Panel::restore(&self.right, self.view_right.unwrap_or_default(), home),
        ]
    }

    /// The folders that are seen first, and how many tabs there are.
    pub fn about(&self) -> String {
        let folder = |p: &crate::config::SavedPanel| {
            let tab = p.tabs.get(p.active).or(p.tabs.first());
            tab.map_or(String::new(), |t| format::short_path(&fs::show(&t.path), 30))
        };
        let tabs = self.left.tabs.len() + self.right.tabs.len();
        let more = if tabs > 2 { format!("  ·  {}: {tabs}", tr("Tabs")) } else { String::new() };
        format!("{}  |  {}{more}", folder(&self.left), folder(&self.right))
    }
}

impl Config {
    /// One with the same name is replaced and keeps its place.
    pub fn keep_workspace(&mut self, new: Workspace) {
        match self.workspaces.iter_mut().find(|w| w.name == new.name) {
            Some(old) => *old = new,
            None => self.workspaces.push(new),
        }
    }

    /// Favourites and workspaces that the other program has written meanwhile are taken
    /// over, unless they have been changed here, too.
    pub fn keep_up(&mut self, disk: &Config) {
        let Some((marks, spaces)) = &disk.seen else { return };
        let seen = self.seen.take().unwrap_or_default();
        if self.hotlist == seen.0 {
            self.hotlist = marks.clone();
        }
        if self.workspaces == seen.1 {
            self.workspaces = spaces.clone();
        }
        self.remember_lists();
    }

    pub(crate) fn remember_lists(&mut self) {
        self.seen = Some((self.hotlist.clone(), self.workspaces.clone()));
    }
}

/// The groups of the favourites in their order; "" is for those without a group and
/// comes first.
pub fn groups(list: &[Bookmark]) -> Vec<String> {
    let mut out = vec![String::new()];
    for b in list {
        if !out.contains(&b.group) {
            out.push(b.group.clone());
        }
    }
    out
}

/// The favourites as they are shown: group by group.
pub fn in_groups(list: &[Bookmark]) -> Vec<Bookmark> {
    let order = groups(list);
    let mut list = list.to_vec();
    list.sort_by_key(|b| order.iter().position(|g| *g == b.group));
    list
}

// The next ones want the favourites as `in_groups` gives them.

/// Changes places with the neighbour of the same group; tells where it is now.
pub fn move_favourite(list: &mut [Bookmark], i: usize, by: isize) -> usize {
    match i.checked_add_signed(by).filter(|&to| to < list.len() && list[to].group == list[i].group) {
        Some(to) => {
            list.swap(i, to);
            to
        }
        None => i,
    }
}

/// The favourites without a group stay the first ones.
pub fn move_group(list: &mut [Bookmark], name: &str, by: isize) {
    let mut order = groups(list);
    let Some(at) = order.iter().position(|g| g == name).filter(|&at| at > 0) else { return };
    let to = at.saturating_add_signed(by).clamp(1, order.len() - 1);
    order.swap(at, to);
    list.sort_by_key(|b| order.iter().position(|g| *g == b.group));
}

pub fn rename_group(list: &mut [Bookmark], old: &str, new: &str) {
    for b in list.iter_mut().filter(|b| b.group == old) {
        b.group = new.into();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{SavedPanel, SavedTab, ViewMode};
    use crate::kinds::FileKind;
    use crate::vfs::Location;

    fn mark(title: &str, group: &str) -> Bookmark {
        Bookmark { title: title.into(), path: title.into(), group: group.into() }
    }

    #[test]
    fn there_and_back() {
        let dir = tempfile::tempdir().unwrap();
        for d in ["a", "b"] {
            std::fs::create_dir(dir.path().join(d)).unwrap();
        }
        let tab = |name: &str| SavedTab { path: dir.path().join(name), ..Default::default() };
        let saved = |names: &[&str]| SavedPanel { tabs: names.iter().map(|n| tab(n)).collect(), ..Default::default() };
        let mut panels = [
            Panel::restore(&saved(&["a", "away", "b"]), ViewMode::Brief, dir.path().into()),
            Panel::restore(&saved(&["b"]), ViewMode::Thumbs, dir.path().into()),
        ];
        panels[0].active = 1;
        panels[0].tabs[0].filter = "*.txt".into();
        panels[0].tabs[2].kind = Some(FileKind::Pictures);
        let text = serde_json::to_string(&Workspace::of("Work", &panels, 1)).unwrap();
        let w: Workspace = serde_json::from_str(&text).unwrap();
        assert!(w.active_right);
        let [left, right] = w.panels(dir.path().into());
        assert_eq!((left.view, right.view, left.active), (ViewMode::Brief, ViewMode::Thumbs, 1));
        // The folder that is not there keeps its place among the others.
        assert!(left.tab().location == Location::Local(dir.path().join("away")));
        assert_eq!((left.tabs[0].filter.as_str(), left.tabs[2].kind), ("*.txt", Some(FileKind::Pictures)));
        assert!(w.about().contains('3') || w.about().contains('4'), "{}", w.about());
        // A usual start of the program has no filters.
        assert!(panels[0].save().tabs.iter().all(|t| t.filter.is_empty() && t.kind.is_none()));
    }

    #[test]
    fn names_are_unique() {
        let mut cfg = Config::default();
        for (name, right) in [("a", false), ("b", false), ("a", true)] {
            cfg.keep_workspace(Workspace { name: name.into(), active_right: right, ..Default::default() });
        }
        let list: Vec<_> = cfg.workspaces.iter().map(|w| (w.name.as_str(), w.active_right)).collect();
        assert_eq!(list, [("a", true), ("b", false)]);
    }

    #[test]
    fn two_programs_at_once() {
        let mut disk = Config { hotlist: vec![mark("old", "")], ..Default::default() };
        disk.remember_lists();
        let (mut one, mut two) = (disk.clone(), disk.clone());
        // One adds a favourite, the other one a workspace; then both save.
        one.hotlist.push(mark("new", ""));
        one.keep_up(&disk);
        disk.hotlist = one.hotlist.clone();
        disk.remember_lists();
        two.keep_workspace(Workspace { name: "w".into(), ..Default::default() });
        two.keep_up(&disk);
        assert_eq!((two.hotlist.len(), two.workspaces.len()), (2, 1));
        // A file that has gone costs nothing.
        two.keep_up(&Config::default());
        assert_eq!((two.hotlist.len(), two.workspaces.len()), (2, 1));
    }

    #[test]
    fn favourites_in_groups() {
        // A list from the time without groups.
        let old: Vec<Bookmark> = serde_json::from_str(r#"[{"title":"a","path":"a"},{"title":"b","path":"b"}]"#).unwrap();
        assert_eq!(in_groups(&old), old);
        assert_eq!(groups(&old), [""]);
        let list = [mark("1", "x"), mark("2", ""), mark("3", "y"), mark("4", "x")];
        let titles: Vec<_> = in_groups(&list).into_iter().map(|b| b.title).collect();
        assert_eq!(titles, ["2", "1", "4", "3"]);
        assert_eq!(groups(&list), ["", "x", "y"]);

        let mut list = in_groups(&list);
        let titles = |list: &[Bookmark]| list.iter().map(|b| b.title.clone()).collect::<String>();
        assert_eq!((move_favourite(&mut list, 1, 1), titles(&list)), (2, "2413".into()));
        // Not out of the group and not over the ends.
        assert_eq!((move_favourite(&mut list, 2, 1), move_favourite(&mut list, 0, -1)), (2, 0));
        move_group(&mut list, "x", 1);
        assert_eq!(titles(&list), "2341");
        move_group(&mut list, "y", -1);
        move_group(&mut list, "", 1);
        assert_eq!(titles(&list), "2341");
        rename_group(&mut list, "y", "");
        assert_eq!(groups(&list), ["", "x"]);
    }
}
