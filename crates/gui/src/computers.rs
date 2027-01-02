//! Other computers as drives: connecting over SSH, the questions about it and
//! the files that have to be downloaded to be shown.

use crate::app::{background, App};
use crate::dialogs::{Dialog, Menu, MenuItem};
use commander_core::drives::{self, DriveKind};
use commander_core::ops::{Exists, Job, Op};
use commander_core::panel::Tab;
use commander_core::ssh::{self, Given, Login, Problem, Server, Status};
use commander_core::{fs, fsutil, tr, vfs, Entry, Location};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::SystemTime;

/// Larger files are not downloaded for the quick view by themselves.
pub const QUICK_LIMIT: u64 = 20 << 20;

/// A downloaded copy of a file as it was then.
pub struct Fetched {
    from: PathBuf,
    size: u64,
    modified: Option<SystemTime>,
    copy: PathBuf,
}

impl Fetched {
    pub fn is_of(&self, path: &Path) -> bool {
        self.from == path
    }

    /// The next time the file is downloaded again.
    pub fn outdate(&mut self) {
        self.size = u64::MAX;
    }
}

/// What the user wants from a computer: where to go when there is a connection.
#[derive(Clone)]
struct Visit {
    side: usize,
    name: String,
    /// The start folder if it is `None`.
    to: Option<Location>,
    given: Given,
    /// The password goes to the key store when it has turned out to be right.
    keep: bool,
}

const LOGINS: [(Login, &str); 3] = [
    (Login::Password, "Password"),
    (Login::Key, "Key file"),
    (Login::Auto, "SSH agent and the usual keys"),
];

/// "user@computer:port" in parts; the port may be missing.
fn parse_address(text: &str) -> Option<(String, String, u16)> {
    let text = text.trim();
    let text = text.strip_prefix("ssh://").unwrap_or(text).trim_end_matches('/');
    let (user, rest) = text.rsplit_once('@')?;
    let (host, port) = match rest.strip_prefix('[') {
        // An address of IPv6 has colons itself.
        Some(v6) => {
            let (host, port) = v6.split_once(']')?;
            (host, port.strip_prefix(':'))
        }
        None if rest.matches(':').count() > 1 => (rest, None),
        None => rest.split_once(':').map_or((rest, None), |(h, p)| (h, Some(p))),
    };
    let port = port.map_or(Some(22), |p| p.parse().ok().filter(|p| *p > 0))?;
    // These are given to the program ssh, too.
    let good = |s: &str| {
        !s.is_empty() && !s.starts_with('-') && !s.contains(|c: char| c.is_whitespace() || c.is_control())
    };
    (good(user) && good(host)).then(|| (user.into(), host.into(), port))
}

fn address(s: &Server) -> String {
    if s.host.contains(':') {
        return format!("{}@[{}]:{}", s.user, s.host, s.port);
    }
    s.address()
}

/// The name of the computer whose files these are.
fn computer(location: &Location) -> Option<String> {
    fs::computer(&location.work_dir())
}

/// See `DriveIcons` in Slint.
pub fn status_sign(name: &str) -> &'static str {
    match ssh::status(name) {
        Status::Offline => "computer",
        Status::Connecting => "connecting",
        Status::Online => "connected",
        Status::Lost => "computer-lost",
    }
}

pub fn status_text(name: &str) -> String {
    tr(match ssh::status(name) {
        Status::Offline => "Not connected",
        Status::Connecting => "Connecting…",
        Status::Online => "Connected",
        Status::Lost => "No connection",
    })
}

impl App {
    /// Puts the computers of the settings among the drives.
    pub fn show_computers(&self) {
        let servers = self.cfg.borrow().servers.clone();
        ssh::set_servers(&servers);
        {
            let mut all = self.drives.borrow_mut();
            *all = drives::with_computers(std::mem::take(&mut *all), &servers);
        }
        for side in 0..2 {
            self.sync_drives(side);
        }
    }

    /// The connection has been made or lost.
    pub fn computer_changed(self: &Rc<Self>, name: &str, status: Status) {
        let old = self.statuses.borrow_mut().insert(name.to_string(), status);
        for side in 0..2 {
            self.sync_drives(side);
            let here = computer(&self.location(side)).as_deref() == Some(name);
            // What is shown may be old by now.
            if here && status == Status::Online && !self.with_tab(side, |t| t.is_loading()) {
                self.refresh(side);
            } else if here {
                self.sync_state(side);
            }
        }
        if old == Some(Status::Online) && status == Status::Lost {
            self.toast(format!("{}: {name}", tr("The connection to the computer is lost")));
        }
    }

    /// The drive of another computer has been chosen.
    pub fn go_computer(self: &Rc<Self>, side: usize, name: &str) {
        let here = self.location(side);
        let there = computer(&here).as_deref() == Some(name);
        let to = if there {
            Some(here).filter(|_| ssh::status(name) != Status::Online)
        } else {
            let root = fs::root_of(name);
            let last = self.cfg.borrow().dir_history.iter().find(|d| d.starts_with(&root)).cloned();
            last.map(Location::Local)
        };
        self.visit(Visit { side, name: name.into(), to, given: Given::default(), keep: false });
    }

    /// Connects to the computer of a tab whose folder could not be shown.
    pub fn connect_again(self: &Rc<Self>, side: usize) -> bool {
        let here = self.location(side);
        let Some(name) = computer(&here) else { return false };
        self.visit(Visit { side, name, to: Some(here), given: Given::default(), keep: false });
        true
    }

    fn visit(self: &Rc<Self>, visit: Visit) {
        let v = visit.clone();
        let work = move || -> io::Result<Location> {
            ssh::connect(&v.name, &v.given)?;
            if let (true, Some(secret), Some(server)) = (v.keep, &v.given.secret, ssh::server(&v.name)) {
                // Without a key store the password is asked for the next time.
                let _ = ssh::keep_secret(&server, secret);
            }
            match v.to {
                Some(to) => Ok(to),
                None => fs::start_dir(&v.name).map(Location::Local),
            }
        };
        background(work, move |app, res| match res {
            Ok(to) => {
                if visit.keep {
                    let mut cfg = app.cfg.borrow_mut();
                    for s in cfg.servers.iter_mut().filter(|s| s.name == visit.name) {
                        s.remember = true;
                    }
                    ssh::set_servers(&cfg.servers);
                    drop(cfg);
                    app.save();
                }
                app.go(visit.side, to, None);
            }
            Err(e) => match ssh::problem(&e).cloned() {
                Some(p) => app.not_connected(visit, p),
                None => app.io_error(&fs::root_of(&visit.name), &e),
            },
        });
    }

    /// A directory could not be shown because there is no connection.
    pub fn no_connection(self: &Rc<Self>, side: usize, to: Location, problem: Problem) {
        let Some(name) = computer(&to) else { return };
        self.not_connected(Visit { side, name, to: Some(to), given: Given::default(), keep: false }, problem);
    }

    /// Asks the user for what is missing, or tells what is wrong.
    fn not_connected(self: &Rc<Self>, mut visit: Visit, problem: Problem) {
        let Some(server) = ssh::server(&visit.name) else {
            return self.error(format!("{}\n{}", visit.name, fs::explain(&problem)));
        };
        let whose = format!("{}  ({})", server.name, address(&server));
        match problem {
            Problem::NeedSecret { passphrase, wrong } => {
                let title = if passphrase { "The key has a passphrase" } else { "Password required" };
                let mut text = whose;
                if wrong {
                    text += &format!("\n{}", tr("It was wrong, try again"));
                }
                Dialog::new(tr(title))
                    .message(text)
                    .password(&tr(if passphrase { "Passphrase" } else { "Password" }))
                    .check(&tr("Remember in the key store of the system"), server.remember)
                    .buttons(&["Connect", "Cancel"])
                    .accept(self, move |app, r| {
                        visit.given.secret = Some(r.text(0));
                        visit.keep = r.checked(1);
                        if !visit.keep && server.remember {
                            app.do_not_remember(&server);
                        }
                        app.visit(visit);
                    });
            }
            Problem::NewKey { kind, fingerprint } => {
                let text = format!(
                    "{whose}\n\n{}\n\n{kind}\n{fingerprint}",
                    tr("This computer is not known yet. Make sure that this is the fingerprint of its key:")
                );
                Dialog::new(tr("Connect to a new computer?"))
                    .message(text)
                    .width(560.0)
                    .buttons(&["Trust and connect", "Cancel"])
                    .accept(self, move |app, _| {
                        visit.given.trust = Some(fingerprint);
                        app.visit(visit);
                    });
            }
            Problem::ChangedKey { fingerprint, line } => {
                let text = format!(
                    "{whose}\n\n{}\n\n{fingerprint}\n\n{}: {line}",
                    tr("The key of the computer is not the one that is known. Another computer may be pretending to be it, so there is no connection. If the key has really been changed, remove the old one from the file ~/.ssh/known_hosts."),
                    tr("Line")
                );
                Dialog::new(tr("The key of the computer has changed"))
                    .message(text)
                    .width(560.0)
                    .danger(true)
                    .buttons(&["OK"])
                    .show(self, |_, _| {});
            }
            p => self.error(format!("{whose}\n\n{}", fs::explain(&p))),
        }
    }

    // ------------------------------------------------------------ The list

    pub fn add_computer(self: &Rc<Self>) {
        let mut draft = Server::default();
        // The usual key is a good guess.
        let keys = dirs_ssh().into_iter().flat_map(|d| ["id_ed25519", "id_rsa"].map(|n| d.join(n)));
        draft.key = keys.into_iter().find(|k| k.is_file()).unwrap_or_default();
        self.computer_dialog(None, draft, String::new());
    }

    /// `at` is the address as it is typed: a wrong one stays to be corrected.
    fn computer_dialog(self: &Rc<Self>, old: Option<String>, draft: Server, at: String) {
        let logins: Vec<String> = LOGINS.iter().map(|l| tr(l.1)).collect();
        let login = LOGINS.iter().position(|l| l.0 == draft.login).unwrap_or(0);
        Dialog::new(tr("Computer over SSH"))
            .width(520.0)
            .text(&tr("Address: user@computer or user@computer:port"), at)
            .text(&tr("Name of the drive (may be empty)"), draft.name.as_str())
            .combo(&tr("Login"), &logins, login)
            .text(&tr("Key file"), draft.key.display().to_string())
            .password(&tr("Password, or passphrase of the key (may be asked later)"))
            .check(&tr("Remember in the key store of the system"), draft.remember)
            .text(&tr("Folder to open (empty is the home folder)"), draft.folder.as_str())
            .buttons(&["Connect", "Cancel"])
            .accept(self, move |app, r| {
                let mut s = Server {
                    name: r.text(1).trim().to_string(),
                    login: LOGINS[r.index(2)].0,
                    key: r.text(3).trim().trim_matches('"').into(),
                    remember: r.checked(5),
                    folder: r.text(6).trim().to_string(),
                    ..draft
                };
                let address = parse_address(&r.text(0));
                if let Some((user, host, port)) = address.clone() {
                    (s.user, s.host, s.port) = (user, host, port);
                    if s.name.is_empty() {
                        s.name = s.host.replace(':', "-");
                    }
                }
                let same = |x: &Server| x.name.to_lowercase() == s.name.to_lowercase();
                let taken = app.cfg.borrow().servers.iter().any(|x| Some(&x.name) != old.as_ref() && same(x));
                let wrong = if address.is_none() {
                    "The address has to look like user@computer"
                } else if !ssh::is_good_name(&s.name) {
                    "The name of the drive has characters that are not allowed"
                } else if taken {
                    "There is already a drive with this name"
                } else if s.login == Login::Key && !s.key.is_file() {
                    "There is no such key file"
                } else {
                    let secret = Some(r.text(4)).filter(|p| !p.is_empty());
                    return app.keep_computer(old, s, secret);
                };
                app.error(tr(wrong));
                app.computer_dialog(old, s, r.text(0));
            });
    }

    fn keep_computer(self: &Rc<Self>, old: Option<String>, new: Server, secret: Option<String>) {
        let side = self.active.get();
        let name = new.name.clone();
        let before = {
            let mut cfg = self.cfg.borrow_mut();
            match cfg.servers.iter().position(|s| Some(&s.name) == old.as_ref()) {
                Some(i) => Some(std::mem::replace(&mut cfg.servers[i], new.clone())),
                None => {
                    cfg.servers.push(new.clone());
                    None
                }
            }
        };
        if let Some(before) = before {
            let moved = (&before.host, before.port, &before.user) != (&new.host, new.port, &new.user);
            if before.name != name || moved {
                self.leave_computer(&before.name);
            }
            // A password belongs to an account; without the mark it is not kept.
            if before.name != name || moved || !new.remember {
                std::thread::spawn(move || ssh::forget_secret(&before));
            }
        }
        self.show_computers();
        self.save();
        let keep = new.remember && secret.is_some();
        self.visit(Visit { side, name, to: None, given: Given { secret, trust: None }, keep });
    }

    fn remove_computer(self: &Rc<Self>, name: &str) {
        let name = name.to_string();
        Dialog::new(tr("Remove the drive of this computer?"))
            .message(format!("{name}\n\n{}", tr("Files on the computer stay as they are.")))
            .buttons(&["Remove", "Cancel"])
            .accept(self, move |app, _| {
                app.leave_computer(&name);
                let gone = {
                    let mut cfg = app.cfg.borrow_mut();
                    let i = cfg.servers.iter().position(|s| s.name == name);
                    i.map(|i| cfg.servers.remove(i))
                };
                app.show_computers();
                app.save();
                if let Some(s) = gone {
                    std::thread::spawn(move || ssh::forget_secret(&s));
                }
            });
    }

    fn do_not_remember(&self, server: &Server) {
        {
            let mut cfg = self.cfg.borrow_mut();
            for s in cfg.servers.iter_mut().filter(|s| s.name == server.name) {
                s.remember = false;
            }
            ssh::set_servers(&cfg.servers);
        }
        self.save();
        let server = server.clone();
        std::thread::spawn(move || ssh::forget_secret(&server));
    }

    /// All tabs that show the computer go to the home folder.
    fn leave_computer(self: &Rc<Self>, name: &str) {
        ssh::disconnect(name);
        self.statuses.borrow_mut().remove(name);
        let root = fs::root_of(name);
        self.cfg.borrow_mut().dir_history.retain(|d| !d.starts_with(&root));
        let home = vfs::resolve_input(Path::new("."), "~");
        for side in 0..2 {
            let mut shown = false;
            {
                let mut panels = self.panels.borrow_mut();
                let p = &mut panels[side];
                for (i, t) in p.tabs.iter_mut().enumerate() {
                    if computer(&t.location).as_deref() == Some(name) {
                        let sort = t.sort;
                        *t = Tab::new(Location::Local(home.clone()));
                        t.sort = sort;
                        shown |= i == p.active;
                    }
                }
            }
            if shown {
                self.show_tab(side);
            }
        }
    }

    pub fn drive_menu(self: &Rc<Self>, side: usize, i: usize, x: f32, y: f32) {
        let Some(drive) = self.drives.borrow().get(i).cloned() else { return };
        let mut items = vec![MenuItem::new(tr("Open"), move |app| app.go_drive(side, i))];
        if drive.kind == DriveKind::Remote {
            let name = drive.label;
            if ssh::status(&name) == Status::Online {
                let n = name.clone();
                items.push(MenuItem::new(tr("Disconnect"), move |app| app.leave_computer(&n)));
            }
            items.push(MenuItem::separator());
            let n = name.clone();
            items.push(MenuItem::new(tr("Change…"), move |app| {
                let server = app.cfg.borrow().servers.iter().find(|s| s.name == n).cloned();
                if let Some(s) = server {
                    let at = address(&s);
                    app.computer_dialog(Some(n.clone()), s, at);
                }
            }));
            items.push(MenuItem::new(tr("Remove the drive…"), move |app| app.remove_computer(&name)));
        }
        if drive.kind == DriveKind::Disc {
            items.push(MenuItem::new(tr("Eject"), move |app| app.eject(drive.path.clone())));
        }
        items.push(MenuItem::separator());
        items.push(MenuItem::new(tr("Connect a computer over SSH"), |app| app.add_computer()));
        self.show_menu(Menu { items, width: 280.0, ..Default::default() }, x, y, usize::MAX);
    }

    // ------------------------------------------------------------ Downloading

    fn fetched(&self, e: &Entry) -> Option<PathBuf> {
        let list = self.fetched.borrow();
        let hit = list.iter().find(|f| (&f.from, f.size, f.modified) == (&e.path, e.size, e.modified));
        hit.map(|f| f.copy.clone()).filter(|p| p.is_file())
    }

    /// The file on the other computer if this one is only a copy of it.
    pub fn origin(&self, path: &Path) -> PathBuf {
        let list = self.fetched.borrow();
        list.iter().find(|f| f.copy == path).map_or(path, |f| &f.from).to_path_buf()
    }

    fn remember_fetched(&self, e: &Entry, copy: PathBuf) {
        let (from, size, modified) = (e.path.clone(), e.size, e.modified);
        self.fetched.borrow_mut().push(Fetched { from, size, modified, copy });
    }

    /// Gives a path that every program can open: a file of another computer is
    /// downloaded first.
    pub fn with_file(self: &Rc<Self>, e: &Entry, then: impl FnOnce(&Rc<App>, PathBuf) + 'static) {
        if !fs::is_remote(&e.path) {
            return then(self, e.path.clone());
        }
        if let Some(copy) = self.fetched(e) {
            return then(self, copy);
        }
        let dest = match fsutil::temp_dir() {
            Ok(d) => d,
            Err(e) => return self.error(e.to_string()),
        };
        let copy = dest.join(fs::fitting_name(e.path.file_name().unwrap_or_default(), &dest));
        let job = Job::Copy {
            sources: vec![e.path.clone()],
            dest,
            rename: None,
            exists: Exists::Overwrite,
            moving: false,
            options: Default::default(),
        };
        let e = e.clone();
        self.run_op(Op::spawn(job), Some(Box::new(move |app, p| {
            if !p.cancelled && copy.is_file() {
                app.remember_fetched(&e, copy.clone());
                then(app, copy);
            }
        })));
    }

    /// The file for the quick view, or the text to be shown instead of it.
    pub fn quick_copy(self: &Rc<Self>, e: &Entry) -> Result<PathBuf, String> {
        self.quick_stop.borrow().store(true, Ordering::Relaxed);
        if !fs::is_remote(&e.path) {
            return Ok(e.path.clone());
        }
        if let Some(copy) = self.fetched(e) {
            return Ok(copy);
        }
        if e.size > QUICK_LIMIT {
            return Err(tr("The file is large and not on this computer; F3 downloads it"));
        }
        let stop = Arc::new(AtomicBool::new(false));
        *self.quick_stop.borrow_mut() = stop.clone();
        let (from, e, halt) = (e.path.clone(), e.clone(), stop.clone());
        background(move || download(&from, &halt), move |app, res| {
            if stop.load(Ordering::Relaxed) {
                // Another file is shown by now.
                if let Some(dir) = res.ok().as_deref().and_then(Path::parent) {
                    let _ = std::fs::remove_dir_all(dir);
                }
                return;
            }
            match res {
                Ok(copy) => {
                    app.remember_fetched(&e, copy);
                    app.show_quick_file();
                }
                Err(err) => app.quick_message(&e.name, &commander_core::ops::describe(&err)),
            }
        });
        Err(tr("Downloading…"))
    }

    /// Copies of other people's files do not stay on this computer.
    pub fn forget_fetched(&self) {
        for f in self.fetched.take() {
            if let Some(dir) = f.copy.parent() {
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }
}

fn dirs_ssh() -> Option<PathBuf> {
    Some(std::env::home_dir()?.join(".ssh"))
}

fn download(from: &Path, stop: &AtomicBool) -> io::Result<PathBuf> {
    let dir = fsutil::temp_dir()?;
    let to = dir.join(fs::fitting_name(from.file_name().unwrap_or_default(), &dir));
    let copy = || -> io::Result<()> {
        let mut from = fs::File::open(from)?;
        let mut out = std::fs::File::create(&to)?;
        let mut buf = vec![0; 256 << 10];
        // The file may grow meanwhile.
        let mut left = 2 * QUICK_LIMIT;
        while left > 0 {
            if stop.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let n = from.read(&mut buf)?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n])?;
            left = left.saturating_sub(n as u64);
        }
        Ok(())
    };
    let res = copy();
    if res.is_err() {
        let _ = std::fs::remove_dir_all(&dir);
    }
    res.map(|()| to)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses() {
        let get = |s: &str| parse_address(s).map(|(u, h, p)| format!("{u} {h} {p}"));
        assert_eq!(get("me@nas").unwrap(), "me nas 22");
        assert_eq!(get(" ssh://me@10.0.0.7:2222/ ").unwrap(), "me 10.0.0.7 2222");
        assert_eq!(get("me@domain@nas").unwrap(), "me@domain nas 22");
        assert_eq!(get("me@[fe80::1]:23").unwrap(), "me fe80::1 23");
        assert_eq!(get("me@fe80::1").unwrap(), "me fe80::1 22");
        for bad in ["", "nas", "@nas", "me@", "me@nas:x", "me@nas:0", "me@-oProxy", "-x@nas", "m e@nas", "me@[::1"] {
            assert_eq!(get(bad), None, "{bad}");
        }
        let v6 = Server { user: "me".into(), host: "::1".into(), port: 23, ..Default::default() };
        assert_eq!(get(&address(&v6)).unwrap(), "me ::1 23");
    }
}
