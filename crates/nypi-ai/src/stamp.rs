//! How this crate tells a file it has read: by the path as it is really reached, and by the stamp
//! it had then. The one definition for the env files and `auth.json` (`auth`) and the user's
//! model file (`models`), decision D134.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// A file read for what it holds, with the modification time and size it had then.
pub(crate) type Stamp = (Option<SystemTime>, u64);

pub(crate) fn stamp_of(path: &Path) -> Option<Stamp> {
    std::fs::metadata(path).ok().map(|meta| (meta.modified().ok(), meta.len()))
}

/// The key a home or a file is kept under: the path as it is really reached, symlinks followed,
/// so `~/.nypi` named through a link and by its target is one entry. This is the meaning of
/// `nypi_vault::home::real_path`, which every other table keyed by a path uses; `nypi-ai` sits
/// below `nypi-vault` and cannot call it, so each part that exists is resolved by the system, one
/// that does not is kept as spelled, and `..` climbs out of either (`gone/../link` is `link`).
pub(crate) fn path_key(path: &Path) -> PathBuf {
    let absolute = if path.is_relative() {
        std::env::current_dir().map(|dir| dir.join(path)).unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    if let Ok(resolved) = std::fs::canonicalize(&absolute) {
        return resolved;
    }
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                resolved.pop();
            }
            part => {
                resolved.push(part);
                if let Ok(real) = std::fs::canonicalize(&resolved) {
                    resolved = real;
                }
            }
        }
    }
    resolved
}
