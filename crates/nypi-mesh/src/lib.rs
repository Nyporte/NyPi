//! The mesh (decision D130): how NyPi's machines find, join, and reach the one hub, and how the
//! hub's state is copied to them and moves to one. It holds no model, session, tool, or
//! conversation, and depends on no NyPi crate but `nypi-node` (the node it links, and the keys and
//! TLS it pins) and `nypi-vault` (the home's files, process records, and locks); the hub
//! (`nypi-hub`) and the program (`nypi-cli`) stand on it.
//!
//! - `instance` says what this machine is (decision D93), and `pairing` is how a machine joins
//!   the hub and stays what it was admitted as: the register of peers, invites, join requests, and
//!   the pinned TLS link a machine opens for a purpose.
//! - `reach`, `direct`, `mdns`, and `ws` are how machines and browsers reach the hub, directly or
//!   through the relay behind the entry (decision D94); `relay` is `nypi relay run`.
//! - `epoch` is what shows that a hub holds an epoch (decision D133): its own key, by a signature or
//!   on a pinned link.
//! - `state` and `standby` are the hub's state as it is copied to personal machines and moves to
//!   one of them (decision D95).
//! - `owner_socket` binds the owner-only sockets in `~/.nypi/run/` that the hub and the bridge
//!   listen on.
//! - `settings` is what the mesh is told of this machine's settings: `nypi-core` reads them, and
//!   the hub hands the mesh only what it uses.

pub mod direct;
pub mod epoch;
pub mod instance;
pub mod mdns;
pub mod owner_socket;
pub mod pairing;
pub mod reach;
pub mod relay;
pub mod settings;
pub mod standby;
pub mod state;
pub mod ws;

pub use settings::MeshSettings;
