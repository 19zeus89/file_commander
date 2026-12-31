//! Shared engine of the file manager: everything that does not depend on
//! whether the program runs in a window or in a terminal.

pub mod archive;
mod busy;
pub mod checksum;
pub mod clip;
pub mod compare;
pub mod config;
pub mod drives;
pub mod detect;
pub mod entry;
pub mod filter;
pub mod format;
pub mod fs;
pub mod fsutil;
pub mod hex;
pub mod highlight;
pub mod i18n;
pub mod journal;
pub mod json;
pub mod keyboard;
pub mod launch;
pub mod lines;
pub mod links;
pub mod listing;
pub mod markdown;
pub mod mask;
pub mod network;
pub mod ops;
pub mod panel;
pub mod phone;
pub mod profile;
pub mod programs;
pub mod question;
pub mod rename;
pub mod replace;
pub mod search;
pub mod sort;
pub mod threads;
pub mod vfs;
pub mod view;
pub mod watch;

pub use commander_ssh as ssh;
pub use entry::{Entry, Kind};
pub use i18n::tr;
pub use vfs::Location;
