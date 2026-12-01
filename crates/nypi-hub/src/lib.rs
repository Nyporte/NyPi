//! The hub (decisions D66, D67, and D79): the one place Lucia runs. It holds her conversation
//! (`daemon`), speaking the protocol interfaces use (`shell`, one loop whatever planes are
//! behind it, decision D123; `rpc` is its stdio), carries out the work nobody asked for in a conversation
//! (`jobs`, ordered by the `scheduler` and the `watchdog`), runs her message channels
//! (`channels`, Telegram among them), and tells the user what nobody was there to see (`notify`). `link` is
//! the other end: how an interface, or another process, reaches the conversation. `nodes` is the
//! register of the devices whose nodes carry out her calls; `instance` says what this machine is,
//! `pairing` is how a machine joins the hub and stays what it was admitted as, and `reach`,
//! `direct`, `mdns`, `ws`, and `relay` are how machines and browsers reach the hub, directly or
//! through the relay behind the entry (decision D94); `state` and `standby` are the hub's state
//! as it is copied to personal machines and moves to one of them (decision D95).
//!
//! `owner_socket` binds the owner-only sockets in `~/.nypi/run/` that the hub and the bridge
//! listen on.
//!
//! This crate holds no command line and draws nothing: `nypi-cli` is the program, its terminal
//! and full-screen interfaces, and the supervisor; `nypi-board` is the board (decision D122), which
//! the hub hosts in its own process through `board_host` (decision D127).

pub mod board_host;
pub mod bridge;
pub mod channels;
pub mod commands;
pub mod daemon;
pub mod direct;
pub mod idle_pass;
pub mod instance;
pub mod jobs;
pub mod link;
pub mod mdns;
pub mod nodes;
pub mod notify;
pub mod output;
pub mod owner_socket;
pub mod pairing;
pub mod protocol;
pub mod rating;
pub mod reach;
pub mod records;
pub mod relay;
pub mod round_lock;
pub mod rpc;
pub mod scheduler;
pub mod shell;
pub mod standby;
pub mod state;
pub mod watchdog;
pub mod ws;
