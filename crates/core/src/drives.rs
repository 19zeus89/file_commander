use std::path::PathBuf;
use sysinfo::{DiskKind, DiskRefreshKind, Disks};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DriveKind {
    Fixed,
    Removable,
    Home,
    /// Another computer, see [`crate::fs`].
    Remote,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Drive {
    pub path: PathBuf,
    /// Short caption for a button: "C:" or the last part of the mount point.
    pub label: String,
    pub volume: String,
    pub total: u64,
    pub free: u64,
    pub kind: DriveKind,
}

/// The drive of another computer. Does not connect to it.
pub fn remote(s: &commander_ssh::Server) -> Drive {
    Drive {
        path: crate::fs::root_of(&s.name),
        label: s.name.clone(),
        volume: s.address(),
        total: 0,
        free: 0,
        kind: DriveKind::Remote,
    }
}

/// May take a while when a network drive does not respond, so call it in the
/// background.
pub fn list() -> Vec<Drive> {
    let disks =
        Disks::new_with_refreshed_list_specifics(DiskRefreshKind::nothing().with_storage());
    let mut out: Vec<Drive> = Vec::new();
    for d in disks.list() {
        let path = d.mount_point().to_path_buf();
        if out.iter().any(|x| x.path == path) || is_service(&path) {
            continue;
        }
        let label = if cfg!(windows) {
            path.display().to_string().trim_end_matches('\\').to_string()
        } else {
            match path.file_name() {
                Some(n) => n.to_string_lossy().into_owned(),
                None => "/".into(),
            }
        };
        out.push(Drive {
            path,
            label,
            volume: d.name().to_string_lossy().into_owned(),
            total: d.total_space(),
            free: d.available_space(),
            kind: match d.kind() {
                DiskKind::HDD | DiskKind::SSD if !d.is_removable() => DriveKind::Fixed,
                _ if d.is_removable() => DriveKind::Removable,
                _ => DriveKind::Fixed,
            },
        });
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    if !cfg!(windows) {
        if let Some(home) = dirs::home_dir() {
            out.insert(
                0,
                Drive {
                    path: home,
                    label: "~".into(),
                    volume: String::new(),
                    total: 0,
                    free: 0,
                    kind: DriveKind::Home,
                },
            );
        }
    }
    out
}

/// Mounts that nobody browses.
fn is_service(p: &std::path::Path) -> bool {
    !cfg!(windows)
        && ["/boot", "/snap", "/var/snap", "/System/Volumes", "/run", "/dev"]
            .iter()
            .any(|s| p.starts_with(s) && !p.starts_with("/run/media"))
}
