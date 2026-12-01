//! The hub (decisions D66, D67, and D79): the one place Lucia runs. It holds her conversation
//! (`daemon`), speaking the protocol interfaces use (`shell`, one loop whatever planes are
//! behind it, decision D123; `rpc` is its stdio), carries out the work nobody asked for in a conversation
//! (`jobs`, ordered by the `scheduler` and the `watchdog`), runs her message channels
//! (`channels`, Telegram among them), and tells the user what nobody was there to see (`notify`). `link` is
//! the other end: how an interface, or another process, reaches the conversation. `nodes` is the
//! register of the devices whose nodes carry out her calls.
//!
//! How machines and browsers find, join, and reach the hub, the relay, and the hub's state as it
//! is copied and moves are the mesh's (`nypi-mesh`, decision D130), which knows nothing of the
//! runtime; `mesh` hands it what it uses of this machine's settings.
//!
//! This crate holds no command line and draws nothing: `nypi-cli` is the program, its terminal
//! and full-screen interfaces, and the supervisor; `nypi-board` is the board (decision D122), which
//! the hub hosts in its own process through `board_host` (decision D127).

pub mod board_host;
pub mod bridge;
pub mod channels;
pub mod commands;
pub mod daemon;
pub mod idle_pass;
pub mod jobs;
pub mod link;
pub mod mesh;
pub mod nodes;
pub mod notify;
pub mod output;
pub mod protocol;
pub mod rating;
pub mod records;
pub mod rpc;
pub mod scheduler;
pub mod shell;
pub mod watchdog;
