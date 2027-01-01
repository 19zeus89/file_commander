//! Everything over a real connection to a server in the same process.

use commander_ssh::testing::{new_key, user_key, Options, TestServer};
use commander_ssh::*;
use std::path::Path;
use std::sync::{Mutex, MutexGuard, Once};
use std::time::{Duration, Instant, SystemTime};

/// The list of computers belongs to the whole process.
static ONE: Mutex<()> = Mutex::new(());

/// The tests have a home of their own: the known hosts of the user stay as they
/// are.
fn alone() -> MutexGuard<'static, ()> {
    static HOME: Once = Once::new();
    let guard = ONE.lock().unwrap_or_else(|e| e.into_inner());
    HOME.call_once(|| {
        let home = tempfile::tempdir().unwrap().keep();
        std::env::set_var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }, &home);
        std::env::remove_var("SSH_AUTH_SOCK");
        assert_eq!(std::env::home_dir().unwrap(), home);
    });
    guard
}

fn computer(server: &TestServer) -> Server {
    Server {
        name: "test".into(),
        host: "127.0.0.1".into(),
        port: server.port,
        user: "tester".into(),
        ..Default::default()
    }
}

fn given(server: &TestServer) -> Given {
    Given { secret: Some("only for tests".into()), trust: Some(server.fingerprint.clone()) }
}

/// A server, and a connection to it.
fn connected(root: &Path) -> TestServer {
    let server = TestServer::start(Options::new(root));
    set_servers(&[]);
    set_servers(&[computer(&server)]);
    connect("test", &given(&server)).unwrap();
    server
}

fn wait_for(status_: Status) {
    let start = Instant::now();
    while status("test") != status_ {
        assert!(start.elapsed() < Duration::from_secs(10), "{:?}", status("test"));
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn write(path: &str, data: &[u8]) {
    let mode = Mode { write: true, create: true, truncate: true, ..Default::default() };
    let mut f = File::open("test", path.as_bytes(), mode).unwrap();
    let mut rest = data;
    while !rest.is_empty() {
        let n = f.write(rest).unwrap();
        rest = &rest[n..];
    }
    f.flush().unwrap();
}

fn read(path: &str) -> std::io::Result<Vec<u8>> {
    let mut f = File::open("test", path.as_bytes(), Mode { read: true, ..Default::default() })?;
    let (mut out, mut buf) = (Vec::new(), vec![0; 300_000]);
    loop {
        match f.read(&mut buf)? {
            0 => return Ok(out),
            n => out.extend(&buf[..n]),
        }
    }
}

#[test]
fn questions_before_the_first_connection() {
    let _one = alone();
    let dir = tempfile::tempdir().unwrap();
    let mut options = Options::new(dir.path());
    let server = TestServer::start(options.clone());
    set_servers(&[computer(&server)]);
    assert_eq!(status("test"), Status::Offline);
    let new = connect("test", &Given::default()).unwrap_err();
    assert_eq!(new, Problem::NewKey { kind: "ssh-ed25519".into(), fingerprint: server.fingerprint.clone() });
    // It waits for an answer of the user, nothing is broken.
    assert_eq!(status("test"), Status::Offline);
    // Another fingerprint than the one that is shown is not trusted.
    let other = Given { trust: Some("SHA256:other".into()), ..given(&server) };
    assert!(matches!(connect("test", &other), Err(Problem::NewKey { .. })));
    let trust = Given { secret: None, ..given(&server) };
    let need = |wrong| Err(Problem::NeedSecret { passphrase: false, wrong });
    assert_eq!(connect("test", &trust), need(false));
    let wrong = Given { secret: Some("wrong".into()), trust: None };
    assert_eq!(connect("test", &wrong), need(true));
    let right = Given { secret: Some("only for tests".into()), trust: None };
    assert_eq!(connect("test", &right), Ok(()));
    assert_eq!(status("test"), Status::Online);
    assert_eq!(start_folder("test").unwrap(), b"/");

    // The password is forgotten when the user disconnects, not when the line breaks.
    disconnect("test");
    assert_eq!(status("test"), Status::Offline);
    assert_eq!(connect("test", &Given::default()), need(false));
    drop(server);

    // Somebody else at the same address.
    options.host_key = new_key();
    options.interactive = true;
    let other = TestServer::start(Options { port: 0, ..options });
    let mut c = computer(&other);
    set_servers(&[c.clone()]);
    connect("test", &given(&other)).unwrap();
    let known = std::env::home_dir().unwrap().join(".ssh/known_hosts");
    let line = std::fs::read_to_string(&known).unwrap().lines().last().unwrap().to_string();
    let changed = line.split(' ').take(2).collect::<Vec<_>>().join(" ");
    let foreign = new_key().public_key().to_openssh().unwrap();
    let text = std::fs::read_to_string(&known).unwrap();
    std::fs::write(&known, text.replace(&line, &format!("{} {}", changed.split(' ').next().unwrap(), foreign))).unwrap();
    disconnect("test");
    assert!(matches!(connect("test", &given(&other)), Err(Problem::ChangedKey { .. })));

    c.host = "127.0.0.1".into();
    c.port = 1;
    set_servers(&[c]);
    assert!(matches!(connect("test", &Given::default()), Err(Problem::Unreachable(_))));
    assert_eq!(connect("nobody", &Given::default()), Err(Problem::Unknown));
}

#[test]
fn keys_of_the_user() {
    let _one = alone();
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("key");
    let mut last = None;
    for passphrase in [None, Some("a phrase")] {
        let mut options = Options::new(dir.path());
        options.public_key = Some(user_key(&file, passphrase));
        let server = TestServer::start(options);
        let trust = Some(server.fingerprint.clone());
        set_servers(&[Server { login: Login::Key, key: file.clone(), ..computer(&server) }]);
        if passphrase.is_some() {
            let need = |wrong| Err(Problem::NeedSecret { passphrase: true, wrong });
            assert_eq!(connect("test", &Given { secret: None, trust: trust.clone() }), need(false));
            assert_eq!(connect("test", &Given { secret: Some("x".into()), trust: None }), need(true));
        }
        let secret = passphrase.map(str::to_string);
        assert_eq!(connect("test", &Given { secret, trust }), Ok(()));
        assert!(read_dir("test", b"/").unwrap().iter().any(|i| i.name == b"key"));
        last = Some(server);
    }
    // A key that the server does not know.
    user_key(&file, None);
    disconnect("test");
    assert_eq!(connect("test", &Given::default()), Err(Problem::Refused(String::new())));
    let mut s = server("test").unwrap();
    s.key = dir.path().join("no such key");
    set_servers(&[s]);
    assert!(matches!(connect("test", &Given::default()), Err(Problem::BadKey(_))));
    drop(last);
}

#[test]
fn files() {
    let _one = alone();
    let dir = tempfile::tempdir().unwrap();
    let _server = connected(dir.path());
    create_dir("test", b"/a").unwrap();
    let data: Vec<u8> = (0..3_000_000u32).map(|n| (n * 7 / 3) as u8).collect();
    write("/a/big", &data);
    assert!(std::fs::read(dir.path().join("a/big")).unwrap() == data);
    assert!(read("/a/big").unwrap() == data);
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    set_stat("test", b"/a/big", None, Some(time)).unwrap();
    let s = stat("test", b"/a/big").unwrap();
    assert_eq!((s.kind, s.size, s.mode, s.modified), (FileKind::File, 3_000_000, 0o644, Some(time)));

    // Seeking, adding and cutting.
    let mode = Mode { read: true, write: true, append: true, ..Default::default() };
    write("/a/small", b"0123456789");
    let mut f = File::open("test", b"/a/small", mode).unwrap();
    assert_eq!(f.write(b"end").unwrap(), 3);
    f.flush().unwrap();
    assert_eq!(f.stat().unwrap().size, 13);
    f.seek(std::io::SeekFrom::End(-4)).unwrap();
    let mut buf = [0; 10];
    assert_eq!((f.read(&mut buf).unwrap(), &buf[..4]), (4, &b"9end"[..]));
    f.set_len(2).unwrap();
    drop(f);
    assert_eq!(read("/a/small").unwrap(), b"01");
    let new = Mode { write: true, create_new: true, ..Default::default() };
    assert!(File::open("test", b"/a/small", new).is_err());

    // An existing file is replaced.
    write("/a/other", b"other");
    rename("test", b"/a/other", b"/a/small").unwrap();
    assert_eq!(read("/a/small").unwrap(), b"other");
    assert_eq!(std::fs::read_dir(dir.path().join("a")).unwrap().count(), 2);

    symlink("test", b"/a", b"/link").unwrap();
    symlink("test", b"/nothing", b"/broken").unwrap();
    let mut list = read_dir("test", b"/").unwrap();
    list.sort_by(|a, b| a.name.cmp(&b.name));
    let kinds: Vec<_> = list.iter().map(|i| (&i.name[..], i.stat.kind, i.target.map(|t| t.kind))).collect();
    let dir_ = Some(FileKind::Dir);
    let link = FileKind::Link;
    assert_eq!(kinds, [(&b"a"[..], FileKind::Dir, None), (b"broken", link, None), (b"link", link, dir_)]);
    assert_eq!(read_link("test", b"/link").unwrap(), b"/a");
    assert_eq!(lstat("test", b"/link").unwrap().kind, link);
    assert_eq!(real_path("test", b"/a/../a/.").unwrap(), b"/a");
    remove_file("test", b"/link").unwrap();

    let kind = |e: std::io::Error| e.kind();
    assert_eq!(stat("test", b"/none").map_err(kind), Err(std::io::ErrorKind::NotFound));
    assert_eq!(space("test", b"/").unwrap(), None);
    assert!(remove_dir("test", b"/a").is_err());
    remove_file("test", b"/a/big").unwrap();
    remove_file("test", b"/a/small").unwrap();
    remove_dir("test", b"/a").unwrap();
    // A refusal is no broken line.
    assert_eq!(status("test"), Status::Online);
}

#[test]
fn a_broken_line_is_noticed_and_repaired() {
    let _one = alone();
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("f"), vec![1; 2_000_000]).unwrap();
    let mut options = Options::new(dir.path());
    let server = TestServer::start(options.clone());
    set_servers(&[]);
    set_servers(&[computer(&server)]);
    let seen = std::sync::Arc::new(Mutex::new(Vec::new()));
    let s = seen.clone();
    listen(move |name, status| s.lock().unwrap().push((name.to_string(), status)));
    connect("test", &given(&server)).unwrap();
    let mut open = File::open("test", b"/f", Mode { read: true, ..Default::default() }).unwrap();
    assert!(open.read(&mut [0; 10]).unwrap() > 0);

    options.port = server.port;
    server.stop();
    // Nobody has to touch the files for that.
    wait_for(Status::Lost);
    let mut buf = vec![0; 1 << 20];
    let error = loop {
        match open.read(&mut buf) {
            Ok(0) => panic!("the end of the file"),
            Ok(_) => {}
            Err(e) => break e,
        }
    };
    assert_eq!(problem(&error), Some(&Problem::Lost));
    let error = stat("test", b"/f").unwrap_err();
    assert!(matches!(problem(&error), Some(Problem::Unreachable(_))), "{error}");
    // The next ones do not wait for the network again.
    let start = Instant::now();
    assert!((0..50).all(|_| stat("test", b"/f").is_err()));
    assert!(start.elapsed() < Duration::from_secs(1));

    // The same computer is back; the password is still known.
    let server = TestServer::start(options);
    assert!(stat("test", b"/f").is_err());
    // "Retry" does not repeat the old error.
    try_again();
    assert_eq!(stat("test", b"/f").unwrap().size, 2_000_000);
    use Status::*;
    let statuses: Vec<_> = seen.lock().unwrap().iter().map(|s| s.1).collect();
    assert_eq!(statuses, [Connecting, Online, Lost, Connecting, Lost, Connecting, Online]);
    listen(|_, _| {});

    // Another setting of the same computer does not break the line.
    let mut c = computer(&server);
    c.folder = "/f".into();
    set_servers(&[c.clone()]);
    assert_eq!((status("test"), start_folder("test").unwrap()), (Online, b"/f".to_vec()));
    c.user = "other".into();
    set_servers(&[c]);
    assert_eq!(status("test"), Offline);
}

/// With the program of OpenSSH, if there is one on this computer.
#[test]
fn a_real_sftp_server() {
    let places = [
        r"C:\Program Files\Git\usr\lib\ssh\sftp-server.exe",
        "/usr/lib/openssh/sftp-server",
        "/usr/lib/ssh/sftp-server",
        "/usr/libexec/sftp-server",
        "/usr/libexec/openssh/sftp-server",
    ];
    let Some(program) = places.iter().map(Path::new).find(|p| p.is_file()) else { return };
    let _one = alone();
    let dir = tempfile::tempdir().unwrap();
    let mut options = Options::new(dir.path());
    options.program = Some(program.to_path_buf());
    let server = TestServer::start(options);
    set_servers(&[]);
    set_servers(&[computer(&server)]);
    connect("test", &given(&server)).unwrap();
    let home = String::from_utf8(start_folder("test").unwrap()).unwrap();
    assert!(home.starts_with('/') && home.len() > 1, "{home}");
    let at = |name: &str| format!("{home}/{name}");
    let data: Vec<u8> = (0..5_000_000u32).map(|n| (n * 5 / 3) as u8).collect();
    write(&at("big ü"), &data);
    assert!(read(&at("big ü")).unwrap() == data);
    write(&at("b"), b"b");
    rename("test", at("b").as_bytes(), at("big ü").as_bytes()).unwrap();
    assert_eq!(read(&at("big ü")).unwrap(), b"b");
    let names: Vec<_> = read_dir("test", home.as_bytes()).unwrap().into_iter().map(|i| i.name).collect();
    assert_eq!(names, ["big ü".as_bytes(), b".", b".."][..1]);
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_600_000_000);
    set_stat("test", at("big ü").as_bytes(), Some(0o644), Some(time)).unwrap();
    assert_eq!(stat("test", at("big ü").as_bytes()).unwrap().modified, Some(time));
    let (free, total) = space("test", home.as_bytes()).unwrap().unwrap();
    assert!(free > 0 && total >= free);
    // Links cannot be made by everybody on Windows, but if so, then rightly.
    if symlink("test", b"big \xc3\xbc", at("link").as_bytes()).is_ok() && !cfg!(windows) {
        assert_eq!(read_link("test", at("link").as_bytes()).unwrap(), "big ü".as_bytes());
    }
}
