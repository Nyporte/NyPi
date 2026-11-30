//! What this program hands the board (`nypi-board`, decision D122): the page's files, embedded
//! at build time from `assets/board/` (`build.rs`, built by `scripts/build-board.sh` from
//! `crates/nypi-board-ui`), and how to tell whether the supervisor is installed and alive.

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
