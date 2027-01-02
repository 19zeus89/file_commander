//! Counts the builds. This runs whenever something has changed that the programs are
//! made of, for each profile and target, and when there is nothing built yet. A build
//! in which nothing is compiled does not count.

use std::path::Path;
use std::{env, fs};

/// The number of the last build, beside Cargo.toml. It goes to the repository with the
/// sources. It must not be watched: it is written here.
const COUNTER: &str = "../../build-number.txt";

fn main() {
    watch();
    let number = match env::var("COMMANDER_BUILD") {
        // For several builds that are parts of one program.
        Ok(n) if !n.trim().is_empty() => n.trim().parse().expect("COMMANDER_BUILD is not a number"),
        _ => next(),
    };
    println!("cargo:rustc-env=COMMANDER_VERSION={}.{number}", env::var("CARGO_PKG_VERSION").unwrap());
    println!("cargo:build={number}");
}

fn next() -> u32 {
    let last = match fs::read_to_string(COUNTER) {
        Ok(text) => text.trim().parse().expect("there is no number in build-number.txt"),
        Err(_) => 0,
    };
    let number: u32 = last + 1;
    if let Err(e) = fs::write(COUNTER, format!("{number}\n")) {
        println!("cargo:warning=the number of the build is not kept: {e}");
    }
    number
}

fn watch() {
    println!("cargo:rerun-if-env-changed=COMMANDER_BUILD");
    for path in ["../../Cargo.toml", "../../Cargo.lock", "../../assets", "../../vendor"] {
        println!("cargo:rerun-if-changed={path}");
    }
    let list = |dir: &Path| fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.path()).collect::<Vec<_>>();
    for dir in list(Path::new("..")) {
        // The tests are no part of the programs.
        for path in list(&dir).iter().filter(|p| !p.ends_with("tests")) {
            println!("cargo:rerun-if-changed={}", path.display());
        }
    }
}
