//! Shows a directory as a computer, only for checks of the program by hand:
//! `serve DIR PORT [--read-only] [--lazy=MB] [SFTP-SERVER]`. The name is "tester", the
//! password "only for tests". Enter breaks all connections, another Enter starts again.
//! A lazy server says at once that it has written something, but writes only so many MB
//! in a second.

use commander_ssh::testing::{Options, TestServer};
use std::path::PathBuf;

fn main() {
    let (flags, args): (Vec<String>, Vec<String>) = std::env::args().skip(1).partition(|a| a.starts_with("--"));
    let mut options = Options::new(&PathBuf::from(&args[0]));
    options.port = args[1].parse().expect("a port");
    options.program = args.get(2).map(PathBuf::from);
    options.read_only = flags.iter().any(|f| f == "--read-only");
    let lazy = flags.iter().find_map(|f| f.strip_prefix("--lazy="));
    options.lazy = lazy.map(|n| n.parse::<u64>().expect("a number") << 20);
    loop {
        let server = TestServer::start(options.clone());
        println!("127.0.0.1:{} {}", server.port, server.fingerprint);
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).unwrap_or(0) == 0 {
            // Without a keyboard it works until it is stopped.
            std::thread::sleep(std::time::Duration::from_secs(600));
            return;
        }
        server.stop();
        println!("stopped");
        let _ = std::io::stdin().read_line(&mut line);
    }
}
