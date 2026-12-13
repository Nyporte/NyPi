//! Economics and health (decision D107): what the three planes spent and how reliably they ran
//! over the last days (`/api/telemetry?days=1|7|30`), drawn from what they already log.

use serde::{Deserialize, Serialize};

use crate::Plane;

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Telemetry {
    /// Distinct worker rounds and Principal activations with external harness activity in the window.
    pub external_runs: usize,
    pub days: u32,
    /// Oldest first, one per local day, the days with nothing included.
    pub daily: Vec<DailyBucket>,
    /// `chat`, `principal`, `worker`, in that order.
    pub by_plane: Vec<PlaneMetrics>,
    /// Auxiliary provider calls by purpose, including attempts that returned an error.
    pub by_service: Vec<ServiceMetrics>,
    /// The costliest first.
    pub by_model: Vec<ModelMetrics>,
    /// The most called first.
    pub tools: Vec<ToolMetrics>,
    pub reliability: ReliabilityMetrics,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct DailyBucket {
    /// `YYYY-MM-DD`, local.
    pub day: String,
    pub chat_cost: f64,
    pub principal_cost: f64,
    pub worker_cost: f64,
    /// Cost of auxiliary provider calls on this local day.
    pub service_cost: f64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub cache_hit_pct: Option<f64>,
    pub turns: u32,
    pub tasks_done: u32,
    pub tasks_failed: u32,
    pub errors: u32,
}

/// Purpose of a model call made outside the three conversation planes.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ModelService {
    Reflection,
    Portrait,
    Observer,
    Guardian,
    Compaction,
}

/// Usage recorded for one auxiliary service during the window.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ServiceMetrics {
    pub service: ModelService,
    pub calls: u32,
    pub cost: f64,
}

/// What one plane spent and how its calls went.
#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PlaneMetrics {
    pub plane: Plane,
    /// Model calls (chat's turns, the Principal's turns, the workers' turns).
    pub calls: u32,
    pub cost: f64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub cache_hit_pct: Option<f64>,
    /// Over the calls whose time is known.
    pub avg_latency_ms: Option<u64>,
    pub errors: u32,
    pub timeouts: u32,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ModelMetrics {
    pub model: String,
    pub calls: u32,
    pub cost: f64,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub cache_hit_pct: Option<f64>,
    pub avg_latency_ms: Option<u64>,
    pub errors: u32,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ToolMetrics {
    pub name: String,
    /// The planes that called it.
    pub planes: Vec<Plane>,
    pub calls: u32,
    pub error_pct: f64,
    pub timeout_pct: f64,
    pub p50_ms: u64,
    pub p95_ms: u64,
    pub max_ms: u64,
}

#[cfg_attr(test, derive(ts_rs::TS))]
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ReliabilityMetrics {
    pub retries: u32,
    pub retries_recovered: u32,
    pub recovery_pct: Option<f64>,
    pub compactions: u32,
    /// Activations the harness asked to dispose of what started them (decision D87).
    pub principal_nudges: u32,
    pub reviews: u32,
    /// Reviews that sent the task back.
    pub review_rejections: u32,
    pub unchecked_changes: u32,
    /// Events connected processes could not send because the board fell behind, now.
    pub dropped: u64,
    /// The approval reviewer's decisions (decision D109): let run, or sent to the user.
    pub guardian_reviews: u32,
    pub guardian_auto_approved: u32,
    pub guardian_escalated: u32,
    /// Coding agents' calls through NyPi's fabric (decision D110), and those that failed.
    pub fabric_calls: u32,
    pub fabric_errors: u32,
}
