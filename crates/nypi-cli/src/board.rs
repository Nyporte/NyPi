//! What this program hands the board (`nypi-board`, decision D122): the page's files, embedded
//! at build time from `assets/board/` (`build.rs`, built by `scripts/build-board.sh` from
//! `crates/nypi-board-ui`), and how to tell whether the supervisor is installed and alive; and the
//! board the hub serves in its own process (decision D127, `in_hub`).

mod assets {
    include!(concat!(env!("OUT_DIR"), "/board_assets.rs"));
}

/// The board as this program runs it.
pub fn host() -> nypi_board::Host {
    nypi_board::Host {
        assets: assets::ASSETS,
        supervisor_installed: crate::supervisor::installed,
        supervisor_alive: crate::supervisor::alive,
    }
}

/// How long a board of its own process (as before decision D127) has to end before the hub
/// takes its port.
const RETIRE_WAIT: std::time::Duration = std::time::Duration::from_secs(5);

/// The board `nypi hub run` serves in its own process (decision D127), when `board.enabled`
/// says so: started before the hub's conversation, so every runtime of the hub reports to it.
/// A board running in a process of its own (started before the hub, or left by an older
/// version) is stopped first, since the hub's takes its port. A board that cannot start is
/// logged, and the hub runs without it.
pub fn in_hub(paths: &nypi_core::config::Paths) -> Option<std::sync::Arc<dyn nypi_hub::board_host::HostedBoard>> {
    let settings = nypi_core::config::Settings::load(paths, &paths.home).unwrap_or_default();
    if !settings.board.enabled {
        return None;
    }
    retire_board_of_its_own(paths);
    match nypi_board::host(paths, host(), settings.board.local, settings.board.port) {
        Ok(hosted) => {
            let port = hosted.port().unwrap_or(settings.board.port);
            nypi_hub::daemon::log(&format!("serving the board on port {port}"));
            Some(hosted)
        }
        Err(error) => {
            nypi_hub::daemon::log(&format!("the board could not start ({error:#}); the hub runs without it"));
            None
        }
    }
}

/// Stop a board that serves from a process of its own, and wait for it to let its port go.
fn retire_board_of_its_own(paths: &nypi_core::config::Paths) {
    let Some(serving) = nypi_board::running(paths).filter(|serving| serving.pid != std::process::id()) else {
        return;
    };
    // SAFETY: kill only sends a signal to the process the board's own file names.
    unsafe { libc::kill(serving.pid as libc::pid_t, libc::SIGTERM) };
    let began = std::time::Instant::now();
    while began.elapsed() < RETIRE_WAIT && nypi_core::ledger::process_alive(serving.pid) {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}
