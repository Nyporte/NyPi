//! The read model (decision D121): the one way NyPi reads back what its planes keep, shared by
//! everything that reports on them. Lucia's own `inspect_system` (`observe.rs`), the board, the
//! scorecard, and `nypi trace` all read through it, so a trace, a cost, or a cache hit rate is
//! made one way and reads the same everywhere.
//!
//! - `activations`: the Principal's activations, the story and the summary of each, and what their
//!   model calls spent.
//! - `story`: a worker's task told from its records, as the board shows it.
//! - `cache`: `ReadCache`, what is kept between reads, owned by the reader (never the process).
//! - `audit`: the audit log told apart by raw text, and the scan of the workers' calls and the
//!   harness's notes.
//! - `usage`: tokens as the provider bills them, and the one cache hit rate.
//! - `economics`: what each plane spent, and how the harness held up.
//! - `traces`: the causal graph across the planes, keyed by the `trace_id` the planes write.
//! - `pulses`: the chain of pulses behind one pulse.
//!
//! The JSONL logs stay the only record (decision D107): nothing here writes.

pub mod activations;
pub mod audit;
pub mod cache;
pub mod economics;
pub mod pulses;
pub mod story;
pub mod traces;
pub mod usage;

pub use cache::{CacheStats, FileStamp, Inputs, ReadCache};
pub use economics::{Economics, Health, Plane, Spend, Tally};
pub use usage::{Usage, cache_hit_pct};
