//! What NyPi keeps (decision D77): the stores a long-lived agent thinks with, below the runtime
//! that uses them. Three tiers, apart on purpose:
//!
//! - `episodic`: single facts, preferences, and commitments, ranked by meaning, importance, and
//!   use (`memories.jsonl`);
//! - `vault`, `index`, and `store`: Lucia's own Markdown notes (an inbox, task workspaces,
//!   playbooks, entity pages, an archive), found by meaning and words and by the links between
//!   them; the tools she reads and writes them through are the runtime's (`nypi_core::tools`);
//! - `assets` and `secrets`: a registry of what she looks after that a model may read, and the
//!   secrets themselves, sealed, named only by handle, used through the harness and never shown.
//!
//! `jsonl` is the append-only log and its incremental fold that the stores here, and the
//! runtime's own (ledger, schedules, outbox), are built on; `ranking` the one blend of words and
//! meaning that memory and the index rank by; `embed` what they need of an embedding source.
//! Beneath them is what every process of NyPi's stands on (decision D130): `home`, NyPi's home and
//! where each file is in it; `process_status`, what a long-lived process says of itself in `run/`;
//! and `round_lock`, the lock that keeps two processes from doing the same round.
//! Nothing here knows the runtime, the hub, an interface, or a model (decision D126): no crate of
//! NyPi's is below this one.

pub mod assets;
pub mod atomic;
pub mod embed;
pub mod episodic;
pub mod home;
pub mod index;
pub mod jsonl;
pub mod process_status;
pub mod ranking;
pub mod round_lock;
pub mod secrets;
pub mod shared;
pub mod store;
pub mod vault;
