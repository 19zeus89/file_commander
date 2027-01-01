//! Computers that are reached over SSH: their connections and their files. All
//! functions wait for the answer of the network, so they are not for the thread
//! of a window.

mod files;
mod login;
#[cfg(feature = "test-server")]
pub mod testing;

pub use files::*;
pub use login::{forget_secret, keep_secret};

use login::Client;
use russh::client::Handle;
use russh_sftp::client::SftpSession;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Login {
    #[default]
    Password,
    /// The file [`Server::key`].
    Key,
    /// The agent of the system and the usual keys of the user.
    Auto,
}

/// A computer that is remembered as a drive.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Server {
    /// Unique; it is a part of the paths.
    pub name: String,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub login: Login,
    pub key: PathBuf,
    /// Where the drive opens; empty is the home directory.
    pub folder: String,
    /// The password is in the key store of the system.
    pub remember: bool,
}

impl Default for Server {
    fn default() -> Self {
        Server {
            name: String::new(),
            host: String::new(),
            port: 22,
            user: String::new(),
            login: Login::default(),
            key: PathBuf::new(),
            folder: String::new(),
            remember: false,
        }
    }
}

impl Server {
    /// "user@host" or "user@host:port".
    pub fn address(&self) -> String {
        let port = if self.port == 22 { String::new() } else { format!(":{}", self.port) };
        format!("{}@{}{port}", self.user, self.host)
    }

    /// Both lead to the same account in the same way.
    fn is_same(&self, other: &Server) -> bool {
        let place = |s: &Server| (s.host.clone(), s.port, s.user.clone(), s.login, s.key.clone());
        place(self) == place(other)
    }
}

/// Whether a name can be a part of a path on every system.
pub fn is_good_name(name: &str) -> bool {
    !name.is_empty()
        && name.trim() == name
        && !name.starts_with('.')
        && !name.contains(|c: char| c.is_control() || r#"\/:*?"<>|"#.contains(c))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    /// Not connected, and nobody has asked for it.
    #[default]
    Offline,
    Connecting,
    Online,
    /// There was a connection, or there should be one.
    Lost,
}

/// Why there is no connection. It is inside of an [`io::Error`] when a file
/// operation could not connect, see [`problem`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// Such a computer is not remembered.
    Unknown,
    /// The user has to enter the password, or the passphrase of the key.
    NeedSecret { passphrase: bool, wrong: bool },
    /// Nobody has seen this key yet; the user has to compare the fingerprint.
    NewKey { kind: String, fingerprint: String },
    /// The key is another one than before: maybe this is not that computer.
    ChangedKey { fingerprint: String, line: usize },
    Unreachable(String),
    Refused(String),
    /// The key file cannot be used.
    BadKey(String),
    Lost,
}

impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Problem::Unknown => f.write_str("unknown computer"),
            Problem::NeedSecret { .. } => f.write_str("a password is needed"),
            Problem::NewKey { fingerprint, .. } => write!(f, "unknown host key {fingerprint}"),
            Problem::ChangedKey { fingerprint, .. } => write!(f, "changed host key {fingerprint}"),
            Problem::Unreachable(e) | Problem::Refused(e) | Problem::BadKey(e) => f.write_str(e),
            Problem::Lost => f.write_str("the connection is lost"),
        }
    }
}

impl std::error::Error for Problem {}

impl From<Problem> for io::Error {
    fn from(p: Problem) -> Self {
        io::Error::new(io::ErrorKind::NotConnected, p)
    }
}

/// The reason if the error is about the connection.
pub fn problem(e: &io::Error) -> Option<&Problem> {
    e.get_ref()?.downcast_ref()
}

/// What the user has answered.
#[derive(Clone, Default)]
pub struct Given {
    /// Password or passphrase.
    pub secret: Option<String>,
    /// The fingerprint of the new key that the user trusts.
    pub trust: Option<String>,
}

const TIMEOUT: Duration = Duration::from_secs(15);
/// Seconds for the answer to a request. A line that is dead is noticed earlier.
const ANSWER: u64 = 30;
/// The same for the end of a file: the server may have to write a lot before it answers.
const ANSWER_AT_END: u64 = 3600;
/// After a failure the files that wait for the same computer fail at once.
const PAUSE: Duration = Duration::from_secs(4);

pub(crate) struct Live {
    pub handle: Handle<Client>,
    pub sftp: SftpSession,
    /// The home directory.
    pub home: Vec<u8>,
    /// How many files are being closed, see [`File::close`].
    pub closing: Mutex<u32>,
}

/// What has to be put in order when the computer is reached again.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Chore {
    /// Nobody needs this file.
    Remove(Vec<u8>),
    /// The old file is put aside until the new one has its name.
    Aside { old: Vec<u8>, path: Vec<u8> },
}

#[derive(Default)]
struct State {
    status: Status,
    live: Option<Arc<Live>>,
    /// The one that worked, until the program ends.
    secret: Option<String>,
    failed: Option<(Instant, Problem)>,
    chores: Vec<Chore>,
}

pub(crate) struct Link {
    server: Server,
    state: Mutex<State>,
    /// Only one thread connects, the others wait for it.
    gate: Mutex<()>,
}

static LINKS: Mutex<Vec<Arc<Link>>> = Mutex::new(Vec::new());
type Listener = Arc<dyn Fn(&str, Status) + Send + Sync>;
static LISTENER: Mutex<Option<Listener>> = Mutex::new(None);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn runtime() -> &'static Runtime {
    static RUNTIME: OnceLock<Runtime> = OnceLock::new();
    RUNTIME.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("ssh")
            .enable_all()
            .build()
            .expect("threads for the network")
    })
}

/// The computers of the settings. Connections of those that are gone or have
/// another address now are closed.
pub fn set_servers(servers: &[Server]) {
    let mut links = lock(&LINKS);
    let old = std::mem::take(&mut *links);
    for s in servers {
        let known = old.iter().find(|l| l.server.name == s.name && l.server.is_same(s));
        links.push(match known {
            Some(l) if l.server == *s => l.clone(),
            Some(l) => {
                // The connection stays, only a detail is another one.
                let state = std::mem::take(&mut *lock(&l.state));
                let link = Arc::new(Link { server: s.clone(), state: Mutex::new(state), gate: Mutex::default() });
                if let Some(live) = link.live() {
                    link.watch(&live);
                }
                link
            }
            None => Arc::new(Link { server: s.clone(), state: Mutex::default(), gate: Mutex::default() }),
        });
    }
    for l in old {
        if !links.iter().any(|n| Arc::ptr_eq(n, &l)) {
            l.close(Status::Offline);
        }
    }
}

pub fn servers() -> Vec<Server> {
    lock(&LINKS).iter().map(|l| l.server.clone()).collect()
}

pub fn server(name: &str) -> Option<Server> {
    link(name).ok().map(|l| l.server.clone())
}

/// Called from any thread when the status of a computer has changed.
pub fn listen(f: impl Fn(&str, Status) + Send + Sync + 'static) {
    *lock(&LISTENER) = Some(Arc::new(f));
}

pub(crate) fn link(name: &str) -> Result<Arc<Link>, Problem> {
    lock(&LINKS).iter().find(|l| l.server.name == name).cloned().ok_or(Problem::Unknown)
}

pub fn status(name: &str) -> Status {
    link(name).map(|l| lock(&l.state).status).unwrap_or_default()
}

/// Connects if there is no connection that works. The user is waiting for it,
/// so it is tried even if it has just failed.
pub fn connect(name: &str, given: &Given) -> Result<(), Problem> {
    let link = link(name)?;
    if let Some(live) = link.live() {
        // After a sleep of this computer the connection may only look alive.
        let ping = live.sftp.canonicalize(".");
        if runtime().block_on(async { tokio::time::timeout(Duration::from_secs(5), ping).await }).is_ok_and(|r| r.is_ok()) {
            return Ok(());
        }
        link.lose(&live);
    }
    link.dial(given, true).map(|_| ())
}

/// The user wants another attempt at once: what has just failed is forgotten.
pub fn try_again() {
    for link in lock(&LINKS).iter() {
        lock(&link.state).failed = None;
    }
}

/// Deletes an unfinished file, now or when the computer is reached again. Tells
/// whether it is gone already.
pub fn remove_soon(name: &str, path: &[u8]) -> bool {
    let Ok(link) = link(name) else { return false };
    let chore = Chore::Remove(path.to_vec());
    let first = lock(&link.state).chores.is_empty();
    link.later(chore.clone());
    // The computer may be there again. Nobody waits long for it, and only once for all files.
    if !first {
        return false;
    }
    lock(&link.state).failed = None;
    let (tell, done) = std::sync::mpsc::channel();
    let l = link.clone();
    std::thread::spawn(move || {
        if let Ok(live) = l.reach() {
            l.tidy(&live);
        }
        let _ = tell.send(());
    });
    let _ = done.recv_timeout(Duration::from_secs(3));
    let waits = lock(&link.state).chores.contains(&chore);
    !waits
}

/// Where the old version of a file is, if the connection was lost while it was replaced.
/// It gets its name back when the computer is reached again.
pub fn put_aside(name: &str, file: &[u8]) -> Option<Vec<u8>> {
    let link = link(name).ok()?;
    let find = |state: &State| state.chores.iter().find_map(|c| match c {
        Chore::Aside { old, path } if path == file => Some(old.clone()),
        _ => None,
    });
    find(&lock(&link.state))?;
    // Another file may have found the computer again.
    if let Some(live) = link.live() {
        link.tidy(&live);
    }
    let still = find(&lock(&link.state));
    still
}

pub fn disconnect(name: &str) {
    if let Ok(link) = link(name) {
        link.close(Status::Offline);
        let mut state = lock(&link.state);
        state.secret = None;
        state.failed = None;
    }
}

/// The home directory, or the folder that the drive opens at.
pub fn start_folder(name: &str) -> io::Result<Vec<u8>> {
    let link = link(name)?;
    let live = link.reach()?;
    Ok(match link.server.folder.trim() {
        "" | "~" => live.home.clone(),
        f if f.starts_with('/') => f.as_bytes().to_vec(),
        f => [&live.home[..], b"/", f.trim_start_matches("~/").as_bytes()].concat(),
    })
}

impl Link {
    fn live(&self) -> Option<Arc<Live>> {
        lock(&self.state).live.clone().filter(|l| !l.handle.is_closed())
    }

    /// The connection; made again if there is none.
    pub(crate) fn reach(self: &Arc<Self>) -> Result<Arc<Live>, Problem> {
        match self.live() {
            Some(l) => Ok(l),
            None => self.dial(&Given::default(), false),
        }
    }

    fn dial(self: &Arc<Self>, given: &Given, by_user: bool) -> Result<Arc<Live>, Problem> {
        let gate = lock(&self.gate);
        if let Some(l) = self.live() {
            return Ok(l);
        }
        let secret = {
            let mut state = lock(&self.state);
            if let Some((_, p)) = state.failed.as_ref().filter(|f| !by_user && f.0.elapsed() < PAUSE) {
                return Err(p.clone());
            }
            state.status = Status::Connecting;
            state.live = None;
            given.secret.clone().or_else(|| state.secret.clone())
        };
        self.tell(Status::Connecting);
        let secret = secret.or_else(|| login::kept_secret(&self.server));
        let result = login::connect(&self.server, secret.as_deref(), given.trust.as_deref());
        if let Ok(live) = &result {
            self.tidy(live);
        }
        let status = {
            let mut state = lock(&self.state);
            match &result {
                Ok(live) => {
                    state.live = Some(live.clone());
                    state.secret = secret;
                    state.failed = None;
                    state.status = Status::Online;
                }
                Err(p) => {
                    if matches!(p, Problem::NeedSecret { .. }) {
                        state.secret = None;
                    }
                    state.failed = Some((Instant::now(), p.clone()));
                    state.status = match p {
                        // The computer is there, it is the user who has to answer.
                        Problem::NeedSecret { .. } | Problem::NewKey { .. } => Status::Offline,
                        _ => Status::Lost,
                    };
                }
            }
            state.status
        };
        drop(gate);
        if let Ok(live) = &result {
            self.watch(live);
        }
        self.tell(status);
        result
    }

    pub(crate) fn later(&self, chore: Chore) {
        let mut state = lock(&self.state);
        if !state.chores.contains(&chore) {
            state.chores.push(chore);
        }
    }

    /// Does what could not be done when the connection was lost.
    fn tidy(&self, live: &Arc<Live>) {
        let chores = lock(&self.state).chores.clone();
        for c in chores {
            if runtime().block_on(files::tidy(&live.sftp, &c)) {
                lock(&self.state).chores.retain(|o| *o != c);
            }
        }
    }

    /// Tells when the connection ends by itself.
    fn watch(self: &Arc<Self>, live: &Arc<Live>) {
        let (link, live) = (Arc::downgrade(self), Arc::downgrade(live));
        runtime().spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(300)).await;
                let (Some(link), Some(live)) = (link.upgrade(), live.upgrade()) else { return };
                if live.handle.is_closed() {
                    return link.lose(&live);
                }
            }
        });
    }

    /// The connection does not work any more.
    pub(crate) fn lose(&self, live: &Arc<Live>) {
        {
            let mut state = lock(&self.state);
            if !state.live.as_ref().is_some_and(|l| Arc::ptr_eq(l, live)) {
                return;
            }
            state.live = None;
            state.status = Status::Lost;
        }
        hang_up(live.clone());
        self.tell(Status::Lost);
    }

    fn close(&self, status: Status) {
        let live = {
            let mut state = lock(&self.state);
            state.status = status;
            state.live.take()
        };
        if let Some(live) = live {
            hang_up(live);
        }
        self.tell(status);
    }

    fn tell(&self, status: Status) {
        let listener = lock(&LISTENER).clone();
        if let Some(f) = listener {
            f(&self.server.name, status);
        }
    }
}

fn hang_up(live: Arc<Live>) {
    runtime().spawn(async move {
        let bye = live.handle.disconnect(russh::Disconnect::ByApplication, "", "");
        let _ = tokio::time::timeout(Duration::from_secs(2), bye).await;
    });
}
