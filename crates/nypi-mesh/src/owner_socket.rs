//! The owner-only Unix sockets in `~/.nypi/run/` that NyPi's long-lived processes listen on: the
//! hub's own (`hub.sock`, `nodes.sock`), the Telegram bridge's, and the board's (`board.sock`,
//! `board-public.sock`, in `nypi-board`, decision D122). One way to bind them, so each refuses a
//! second listener and replaces only a stale file.

use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use anyhow::{Context as _, bail};
use tokio::net::UnixListener;

/// `sun_path` is 104 bytes on macOS (108 on Linux), including the terminating NUL.
const MAX_SOCKET_PATH: usize = 103;

/// Bind an owner-only Unix socket at `path`, for `what`. Fails when one is already listening
/// there; a stale file is replaced.
pub fn bind(path: &Path, what: &str) -> anyhow::Result<UnixListener> {
    let length = path.as_os_str().len();
    if length > MAX_SOCKET_PATH {
        bail!(
            "the {what} socket path {} is {length} bytes; Unix sockets allow {MAX_SOCKET_PATH}. Use a shorter NYPI_HOME.",
            path.display()
        );
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    if path.exists() {
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            bail!("another {what} is already running ({} is in use)", path.display());
        }
        std::fs::remove_file(path).with_context(|| format!("cannot remove stale socket {}", path.display()))?;
    }
    let listener = UnixListener::bind(path).with_context(|| format!("cannot listen on {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}
