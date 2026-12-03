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
    let Some(serving) = nypi_board::running(paths).filter(board_of_its_own) else {
        return;
    };
    // That very board, however long it takes to end: never a process that gets its pid meanwhile.
    let Some(board) = nypi_core::process_status::Process::of(serving.pid) else { return };
    board.signal(libc::SIGTERM);
    let began = std::time::Instant::now();
    while began.elapsed() < RETIRE_WAIT && board.alive() {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// Whether `serving` is a board in a process of its own (`nypi board`), the one kind this process
/// may stop. A board a hub hosts names that hub's process: a hub starting beside another (whose
/// `hub.sock` is not bound yet) must never take it for a board and stop it (decision D132).
fn board_of_its_own(serving: &nypi_board::Serving) -> bool {
    !serving.hosted && serving.pid != std::process::id()
}

#[cfg(test)]
mod tests {
    use super::board_of_its_own;

    /// Decision D132: only a board of its own is stopped; a hub's hosted board, written by a hub
    /// still starting, is that hub, and a file written before D132 (no `hosted`) is a board.
    #[test]
    fn a_hosted_board_is_never_taken_for_one_of_its_own() {
        let serving = |text: &str| serde_json::from_str::<nypi_board::Serving>(text).unwrap();
        let other = std::process::id() + 1;
        let old = serving(&format!(r#"{{"pid":{other},"port":7878,"local":true}}"#));
        assert!(board_of_its_own(&old), "a file from before D132 names a board of its own");
        let hosted = serving(&format!(r#"{{"pid":{other},"port":7878,"local":true,"hosted":true}}"#));
        assert!(!board_of_its_own(&hosted), "a hub's board is that hub");
        let own = serving(&format!(r#"{{"pid":{},"port":7878,"local":true}}"#, std::process::id()));
        assert!(!board_of_its_own(&own), "never this process");
    }
}
