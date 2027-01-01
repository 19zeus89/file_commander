//! A small server for the tests. It is reached only from this computer and
//! shows one directory as the whole disk.

use russh::keys::{Algorithm, HashAlg, PrivateKey};
use russh::server::{Auth, Handler, Msg, Session, VerifiedPublicKey};
use russh::{Channel, ChannelId, MethodKind, MethodSet};
use russh_sftp::server::StatusReply;
use russh_sftp::protocol::{
    Attrs, Data, File as Named, FileAttributes, Handle, Name, OpenFlags, SftpHandle, SftpString, Status, StatusCode,
};
use std::collections::HashMap;
use std::fs;
use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::UNIX_EPOCH;
use tokio::runtime::Runtime;

#[derive(Clone)]
pub struct Options {
    pub root: PathBuf,
    /// 0 is any free one.
    pub port: u16,
    pub user: String,
    pub password: String,
    /// "ssh-ed25519 AAAA…" of the user.
    pub public_key: Option<String>,
    /// The password only as an answer to a question.
    pub interactive: bool,
    pub host_key: PrivateKey,
    /// The program `sftp-server` of OpenSSH instead of the own one.
    pub program: Option<PathBuf>,
    /// Says at once that the data is written, but writes only so many bytes in a second.
    /// The file is complete when it is closed.
    pub lazy: Option<u64>,
    /// The server does not answer any more when it comes to this.
    pub hold: Option<Arc<Hold>>,
    /// Nothing may be changed.
    pub read_only: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    Open,
    /// The file is made, but nobody gets to know it.
    Opened,
    Write,
    /// Everything is written, but not closed.
    Close,
    /// The attributes of a closed file.
    Attributes,
    BeforeRename,
    /// It is done, but nobody gets to know it.
    AfterRename,
    /// The same for a file that is deleted.
    Remove,
}

/// Where a server stops to answer.
pub struct Hold {
    stage: Stage,
    /// So many of them pass before.
    left: AtomicU32,
    reached: AtomicBool,
}

impl Hold {
    pub fn new(stage: Stage, left: u32) -> Arc<Hold> {
        Arc::new(Hold { stage, left: AtomicU32::new(left), reached: AtomicBool::new(false) })
    }

    pub fn reached(&self) -> bool {
        self.reached.load(Ordering::SeqCst)
    }
}

impl Options {
    pub fn new(root: &Path) -> Options {
        Options {
            root: root.to_path_buf(),
            port: 0,
            user: "tester".into(),
            password: "only for tests".into(),
            public_key: None,
            interactive: false,
            host_key: new_key(),
            program: None,
            lazy: None,
            hold: None,
            read_only: false,
        }
    }
}

pub fn new_key() -> PrivateKey {
    PrivateKey::random(&mut russh::keys::key::safe_rng(), Algorithm::Ed25519).expect("a key")
}

/// Writes a new key for a user and returns the public half.
pub fn user_key(file: &Path, passphrase: Option<&str>) -> String {
    let key = new_key();
    let public = key.public_key().to_openssh().expect("a public key");
    let key = match passphrase {
        Some(p) => key.encrypt(&mut russh::keys::key::safe_rng(), p).expect("an encrypted key"),
        None => key,
    };
    fs::write(file, key.to_openssh(Default::default()).expect("a private key").as_bytes()).expect("a key file");
    public
}

pub struct TestServer {
    pub port: u16,
    pub fingerprint: String,
    runtime: Option<Runtime>,
}

impl TestServer {
    pub fn start(options: Options) -> TestServer {
        let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(2).enable_all().build().unwrap();
        let fingerprint = options.host_key.public_key().fingerprint(HashAlg::Sha256).to_string();
        let mut config = russh::server::Config::default();
        config.keys = vec![options.host_key.clone()];
        config.auth_rejection_time = std::time::Duration::from_millis(1);
        let config = Arc::new(config);
        let listener = runtime.block_on(tokio::net::TcpListener::bind(("127.0.0.1", options.port))).unwrap();
        let port = listener.local_addr().unwrap().port();
        let links = Arc::new(Mutex::new(HashMap::new()));
        let modes = Modes::default();
        runtime.spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let user = User { options: options.clone(), channels: HashMap::new(), links: links.clone(), modes: modes.clone() };
                let config = config.clone();
                tokio::spawn(async move {
                    if let Ok(session) = russh::server::run_stream(config, stream, user).await {
                        let _ = session.await;
                    }
                });
            }
        });
        TestServer { port, fingerprint, runtime: Some(runtime) }
    }

    /// All connections break.
    pub fn stop(self) {}
}

impl Drop for TestServer {
    fn drop(&mut self) {
        if let Some(r) = self.runtime.take() {
            r.shutdown_timeout(std::time::Duration::from_secs(1));
        }
    }
}

type Links = Arc<Mutex<HashMap<String, String>>>;
type Modes = Arc<Mutex<HashMap<PathBuf, u32>>>;

struct User {
    options: Options,
    channels: HashMap<ChannelId, Channel<Msg>>,
    links: Links,
    modes: Modes,
}

impl Handler for User {
    type Error = russh::Error;

    async fn auth_password(&mut self, user: &str, password: &str) -> Result<Auth, russh::Error> {
        let o = &self.options;
        if o.interactive {
            let methods = MethodSet::from(&[MethodKind::KeyboardInteractive][..]);
            return Ok(Auth::Reject { proceed_with_methods: Some(methods), partial_success: false });
        }
        Ok(if user == o.user && password == o.password { Auth::Accept } else { Auth::reject() })
    }

    async fn auth_publickey(&mut self, user: &str, key: VerifiedPublicKey<'_>) -> Result<Auth, russh::Error> {
        let known = self.options.public_key.as_deref().and_then(|k| russh::keys::PublicKey::from_openssh(k).ok());
        let same = known.is_some_and(|k| k.key_data() == key.public_key.key_data());
        Ok(if user == self.options.user && same { Auth::Accept } else { Auth::reject() })
    }

    async fn auth_keyboard_interactive<'a>(
        &'a mut self,
        user: &str,
        _: &str,
        response: Option<russh::server::Response<'a>>,
    ) -> Result<Auth, russh::Error> {
        let Some(mut response) = response else {
            return Ok(Auth::Partial {
                name: "".into(),
                instructions: "".into(),
                prompts: vec![("Password: ".into(), false)].into(),
            });
        };
        let good = response.next().is_some_and(|r| r[..] == *self.options.password.as_bytes());
        Ok(if good && user == self.options.user { Auth::Accept } else { Auth::reject() })
    }

    async fn channel_open_session(
        &mut self,
        channel: Channel<Msg>,
        reply: russh::server::ChannelOpenHandle,
        _: &mut Session,
    ) -> Result<(), russh::Error> {
        self.channels.insert(channel.id(), channel);
        reply.accept().await;
        Ok(())
    }

    async fn subsystem_request(&mut self, id: ChannelId, name: &str, session: &mut Session) -> Result<(), russh::Error> {
        let Some(channel) = self.channels.remove(&id).filter(|_| name == "sftp") else {
            return session.channel_failure(id);
        };
        session.channel_success(id)?;
        let mut stream = channel.into_stream();
        let Some(program) = &self.options.program else {
            let disk = Disk {
                root: self.options.root.clone(),
                links: self.links.clone(),
                modes: self.modes.clone(),
                open: HashMap::new(),
                count: 0,
                options: self.options.clone(),
            };
            russh_sftp::server::run(stream, disk).await;
            return Ok(());
        };
        let child = tokio::process::Command::new(program)
            .args(self.options.read_only.then_some("-R"))
            .current_dir(&self.options.root)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .kill_on_drop(true)
            .spawn()?;
        tokio::spawn(async move {
            // All of it, not only its pipes: it is killed when it is dropped.
            let mut child = child;
            let mut pipes = tokio::io::join(child.stdout.take().unwrap(), child.stdin.take().unwrap());
            let _ = tokio::io::copy_bidirectional(&mut stream, &mut pipes).await;
        });
        Ok(())
    }
}

enum Open {
    File(fs::File),
    Lazy(Lazy),
    Dir(Option<Vec<Named>>),
}

/// A file that is written later than the server says.
struct Lazy {
    parts: Option<mpsc::Sender<(u64, Vec<u8>)>>,
    done: Option<tokio::sync::oneshot::Receiver<()>>,
    /// The server is gone, and what is not written is lost.
    dead: Arc<AtomicBool>,
}

impl Lazy {
    fn new(mut file: fs::File, speed: u64) -> Lazy {
        let (parts, get) = mpsc::channel::<(u64, Vec<u8>)>();
        let (tell, done) = tokio::sync::oneshot::channel();
        let dead = Arc::new(AtomicBool::new(false));
        let stop = dead.clone();
        std::thread::spawn(move || {
            for (offset, data) in get {
                std::thread::sleep(std::time::Duration::from_secs_f64(data.len() as f64 / speed as f64));
                if stop.load(Ordering::SeqCst) {
                    return;
                }
                let _ = file.seek(SeekFrom::Start(offset)).and_then(|_| file.write_all(&data));
            }
            drop(file);
            let _ = tell.send(());
        });
        Lazy { parts: Some(parts), done: Some(done), dead }
    }
}

impl Drop for Lazy {
    fn drop(&mut self) {
        self.dead.store(true, Ordering::SeqCst);
    }
}

struct Disk {
    root: PathBuf,
    /// Links are only remembered: Windows does not let everybody make them.
    links: Links,
    /// The rights of files, which Windows does not have.
    modes: Modes,
    open: HashMap<Vec<u8>, Open>,
    count: u32,
    options: Options,
}

type Reply<T> = Result<T, StatusReply>;

fn code(e: std::io::Error) -> StatusCode {
    match e.kind() {
        ErrorKind::NotFound => StatusCode::NoSuchFile,
        ErrorKind::PermissionDenied => StatusCode::PermissionDenied,
        _ => StatusCode::Failure,
    }
}

fn ok(id: u32) -> Reply<Status> {
    Ok(Status { id, status_code: StatusCode::Ok, error_message: String::new(), language_tag: String::new() })
}

/// "/a/b" of any path.
fn absolute(path: &SftpString) -> String {
    let mut out: Vec<&str> = Vec::new();
    let text = path.to_str().unwrap_or("?");
    for part in text.split('/') {
        match part {
            "" | "." => {}
            ".." => drop(out.pop()),
            p => out.push(p),
        }
    }
    format!("/{}", out.join("/"))
}

fn attributes(m: &fs::Metadata) -> FileAttributes {
    let time = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|t| t.as_secs() as u32);
    let read_only = m.permissions().readonly();
    FileAttributes {
        size: Some(m.len()),
        permissions: Some(match (m.is_dir(), read_only) {
            (true, _) => 0o040755,
            (_, true) => 0o100444,
            _ => 0o100644,
        }),
        atime: time,
        mtime: time,
        ..FileAttributes::empty()
    }
}

fn change(path: &Path, a: &FileAttributes) -> std::io::Result<()> {
    if let Some(size) = a.size {
        fs::File::options().write(true).open(path)?.set_len(size)?;
    }
    if let (Some(t), false) = (a.mtime, path.is_dir()) {
        let time = UNIX_EPOCH + std::time::Duration::from_secs(t.into());
        fs::File::options().write(true).open(path)?.set_modified(time)?;
    }
    if let (Some(mode), false) = (a.permissions, path.is_dir()) {
        let mut p = fs::metadata(path)?.permissions();
        p.set_readonly(mode & 0o200 == 0);
        fs::set_permissions(path, p)?;
    }
    Ok(())
}

impl Disk {
    fn local(&self, path: &SftpString) -> PathBuf {
        let mut path = absolute(path);
        let links = self.links.lock().unwrap();
        if let Some((link, to)) = links.iter().find(|(l, _)| path == **l || path.starts_with(&format!("{l}/"))) {
            path = format!("{to}{}", &path[link.len()..]);
        }
        self.root.join(path.trim_start_matches('/'))
    }

    fn keep(&mut self, id: u32, o: Open) -> Reply<Handle> {
        self.count += 1;
        let handle = self.count.to_string();
        self.open.insert(handle.clone().into_bytes(), o);
        Ok(Handle { id, handle: handle.into() })
    }

    fn file(&mut self, handle: &SftpHandle) -> Reply<&mut fs::File> {
        match self.open.get_mut(handle.as_bytes()) {
            Some(Open::File(f)) => Ok(f),
            _ => Err(StatusCode::Failure.into()),
        }
    }

    async fn pass(&self, stage: Stage) {
        let Some(h) = self.options.hold.as_ref().filter(|h| h.stage == stage) else { return };
        if h.left.fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1)).is_err() {
            h.reached.store(true, Ordering::SeqCst);
            std::future::pending::<()>().await;
        }
    }

    fn may_write(&self) -> Reply<()> {
        if self.options.read_only {
            return Err(StatusReply {
                status_code: StatusCode::Failure,
                error_message: Some("Read-only file system".into()),
                language_tag: None,
            });
        }
        Ok(())
    }

    fn link(&self, path: &SftpString) -> Option<String> {
        self.links.lock().unwrap().get(&absolute(path)).cloned()
    }
}

fn link_attributes() -> FileAttributes {
    FileAttributes { size: Some(1), permissions: Some(0o120777), ..FileAttributes::empty() }
}

impl russh_sftp::server::Handler for Disk {
    type Error = StatusReply;

    fn unimplemented(&self) -> StatusReply {
        StatusCode::OpUnsupported.into()
    }

    async fn open(&mut self, id: u32, name: SftpString, flags: OpenFlags, _: FileAttributes) -> Reply<Handle> {
        self.pass(Stage::Open).await;
        if flags.contains(OpenFlags::WRITE) {
            self.may_write()?;
        }
        // Every request tells its place, so nothing has to be added at the end.
        let options: fs::OpenOptions = OpenFlags::from_bits_truncate(flags.bits() & !OpenFlags::APPEND.bits()).into();
        let file = options.open(self.local(&name)).map_err(code)?;
        if flags.contains(OpenFlags::WRITE) {
            self.pass(Stage::Opened).await;
        }
        match self.options.lazy.filter(|_| flags.contains(OpenFlags::WRITE) && !flags.contains(OpenFlags::READ)) {
            Some(speed) => self.keep(id, Open::Lazy(Lazy::new(file, speed))),
            None => self.keep(id, Open::File(file)),
        }
    }

    async fn close(&mut self, id: u32, handle: SftpHandle) -> Reply<Status> {
        if !matches!(self.open.get(handle.as_bytes()), Some(Open::Dir(_))) {
            self.pass(Stage::Close).await;
        }
        let mut file = self.open.remove(handle.as_bytes()).ok_or(StatusCode::Failure)?;
        if let Open::Lazy(l) = &mut file {
            l.parts = None;
            let _ = l.done.take().expect("closed once").await;
        }
        ok(id)
    }

    async fn read(&mut self, id: u32, handle: SftpHandle, offset: u64, len: u32) -> Reply<Data> {
        let f = self.file(&handle)?;
        f.seek(SeekFrom::Start(offset)).map_err(code)?;
        let mut data = Vec::new();
        f.take(len.min(1 << 17).into()).read_to_end(&mut data).map_err(code)?;
        if data.is_empty() { Err(StatusCode::Eof.into()) } else { Ok(Data { id, data }) }
    }

    async fn write(&mut self, id: u32, handle: SftpHandle, offset: u64, data: Vec<u8>) -> Reply<Status> {
        self.pass(Stage::Write).await;
        if let Some(Open::Lazy(l)) = self.open.get(handle.as_bytes()) {
            let _ = l.parts.as_ref().expect("open").send((offset, data));
            return ok(id);
        }
        let f = self.file(&handle)?;
        f.seek(SeekFrom::Start(offset)).map_err(code)?;
        f.write_all(&data).map_err(code)?;
        ok(id)
    }

    async fn lstat(&mut self, id: u32, path: SftpString) -> Reply<Attrs> {
        if self.link(&path).is_some() {
            return Ok(Attrs { id, attrs: link_attributes() });
        }
        self.stat(id, path).await
    }

    async fn stat(&mut self, id: u32, path: SftpString) -> Reply<Attrs> {
        let path = self.local(&path);
        let mut attrs = attributes(&fs::metadata(&path).map_err(code)?);
        if let Some(mode) = self.modes.lock().unwrap().get(&path) {
            attrs.permissions = Some(0o100000 | mode);
        }
        Ok(Attrs { id, attrs })
    }

    async fn fstat(&mut self, id: u32, handle: SftpHandle) -> Reply<Attrs> {
        let meta = self.file(&handle)?.metadata().map_err(code)?;
        Ok(Attrs { id, attrs: attributes(&meta) })
    }

    async fn setstat(&mut self, id: u32, path: SftpString, attrs: FileAttributes) -> Reply<Status> {
        self.pass(Stage::Attributes).await;
        self.may_write()?;
        let path = self.local(&path);
        change(&path, &attrs).map_err(code)?;
        if let Some(mode) = attrs.permissions.filter(|_| path.is_file()) {
            self.modes.lock().unwrap().insert(path, mode & 0o7777);
        }
        ok(id)
    }

    async fn fsetstat(&mut self, id: u32, handle: SftpHandle, attrs: FileAttributes) -> Reply<Status> {
        let f = self.file(&handle)?;
        if let Some(size) = attrs.size {
            f.set_len(size).map_err(code)?;
        }
        if let Some(t) = attrs.mtime {
            f.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(t.into())).map_err(code)?;
        }
        ok(id)
    }

    async fn opendir(&mut self, id: u32, path: SftpString) -> Reply<Handle> {
        let mut list = vec![Named::dummy("."), Named::dummy("..")];
        for e in fs::read_dir(self.local(&path)).map_err(code)?.flatten() {
            let meta = e.metadata().map_err(code)?;
            list.push(Named::new(e.file_name().to_string_lossy().into_owned(), attributes(&meta)));
        }
        let here = absolute(&path);
        for link in self.links.lock().unwrap().keys() {
            let (dir, name) = link.rsplit_once('/').unwrap_or_default();
            if dir == here.trim_end_matches('/') {
                list.push(Named::new(name.to_string(), link_attributes()));
            }
        }
        self.keep(id, Open::Dir(Some(list)))
    }

    async fn readdir(&mut self, id: u32, handle: SftpHandle) -> Reply<Name> {
        match self.open.get_mut(handle.as_bytes()) {
            Some(Open::Dir(list)) => Ok(Name { id, files: list.take().ok_or(StatusCode::Eof)? }),
            _ => Err(StatusCode::Failure.into()),
        }
    }

    async fn remove(&mut self, id: u32, path: SftpString) -> Reply<Status> {
        self.may_write()?;
        if self.links.lock().unwrap().remove(&absolute(&path)).is_none() {
            fs::remove_file(self.local(&path)).map_err(code)?;
            self.modes.lock().unwrap().remove(&self.local(&path));
        }
        self.pass(Stage::Remove).await;
        ok(id)
    }

    async fn mkdir(&mut self, id: u32, path: SftpString, _: FileAttributes) -> Reply<Status> {
        self.may_write()?;
        fs::create_dir(self.local(&path)).map_err(code)?;
        ok(id)
    }

    async fn rmdir(&mut self, id: u32, path: SftpString) -> Reply<Status> {
        fs::remove_dir(self.local(&path)).map_err(code)?;
        ok(id)
    }

    async fn realpath(&mut self, id: u32, path: SftpString) -> Reply<Name> {
        Ok(Name { id, files: vec![Named::dummy(absolute(&path))] })
    }

    async fn rename(&mut self, id: u32, from: SftpString, to: SftpString) -> Reply<Status> {
        self.may_write()?;
        let (from, to) = (self.local(&from), self.local(&to));
        // As the old protocol wants it.
        if to.exists() {
            return Err(StatusCode::Failure.into());
        }
        self.pass(Stage::BeforeRename).await;
        fs::rename(&from, &to).map_err(code)?;
        let mode = self.modes.lock().unwrap().remove(&from);
        if let Some(mode) = mode {
            self.modes.lock().unwrap().insert(to, mode);
        }
        self.pass(Stage::AfterRename).await;
        ok(id)
    }

    async fn readlink(&mut self, id: u32, path: SftpString) -> Reply<Name> {
        let to = self.link(&path).ok_or(StatusCode::Failure)?;
        Ok(Name { id, files: vec![Named::dummy(to)] })
    }

    async fn symlink(&mut self, id: u32, target: SftpString, link: SftpString) -> Reply<Status> {
        // The order of OpenSSH.
        self.links.lock().unwrap().insert(absolute(&link), absolute(&target));
        ok(id)
    }
}
