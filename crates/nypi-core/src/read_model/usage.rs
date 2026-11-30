//! Tokens and cost as the provider bills them, and the one definition of the cache hit rate
//! (decision D121): every reader of NyPi's spending, Lucia's own `inspect_system`, the board's
//! day, telemetry, and traces, takes it from here, so they cannot disagree.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// What one model call, or a sum of them, spent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Usage {
    /// Prompt tokens not read from the provider's cache (and not written to it).
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub output_tokens: u64,
    pub cost: f64,
}

impl Usage {
    /// Usage as a provider message carries it (`input`, `cacheRead`, `cacheWrite`, `output`,
    /// `cost.total`).
    pub fn of_message(usage: &Value) -> Usage {
        Usage {
            input_tokens: usage["input"].as_u64().unwrap_or(0),
            cache_read_tokens: usage["cacheRead"].as_u64().unwrap_or(0),
            cache_write_tokens: usage["cacheWrite"].as_u64().unwrap_or(0),
            output_tokens: usage["output"].as_u64().unwrap_or(0),
            cost: usage["cost"]["total"].as_f64().unwrap_or(0.0),
        }
    }

    pub fn add(&mut self, other: &Usage) {
        self.input_tokens += other.input_tokens;
        self.cache_read_tokens += other.cache_read_tokens;
        self.cache_write_tokens += other.cache_write_tokens;
        self.output_tokens += other.output_tokens;
        self.cost += other.cost;
    }

    /// Every prompt token, however it was billed.
    pub fn prompt_tokens(&self) -> u64 {
        self.input_tokens + self.cache_read_tokens + self.cache_write_tokens
    }

    /// The share of the prompt read from the cache, as a percentage (`cache_hit_pct`).
    pub fn cache_hit_pct(&self) -> Option<f64> {
        cache_hit_pct(self.input_tokens, self.cache_read_tokens, self.cache_write_tokens)
    }
}

/// `cache_read / (input + cache_read + cache_write)`, as a percentage; None when no prompt token
/// was spent (decision D121). Tokens written to the cache were sent whole, so they count against
/// the hit rate: a rate over `input + cache_read` alone reads a cold cache as warm. The board's
/// wire type (`nypi_board_proto::Usage::cache_hit_pct`) and its page (`lib/format.ts`) say the
/// same, and a test holds them to it.
pub fn cache_hit_pct(input: u64, cache_read: u64, cache_write: u64) -> Option<f64> {
    let prompt = input + cache_read + cache_write;
    (prompt > 0).then(|| cache_read as f64 * 100.0 / prompt as f64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_cache_hit_counts_reads_over_every_prompt_token() {
        assert_eq!(cache_hit_pct(100, 300, 0), Some(75.0));
        assert_eq!(cache_hit_pct(100, 300, 400), Some(37.5), "tokens written to the cache were not read from it");
        assert_eq!(cache_hit_pct(0, 0, 0), None);
        let usage = Usage::of_message(&serde_json::json!({
            "input": 10, "cacheRead": 80, "cacheWrite": 10, "output": 5, "cost": { "total": 0.25 }
        }));
        assert_eq!((usage.prompt_tokens(), usage.cache_hit_pct(), usage.cost), (100, Some(80.0), 0.25));
    }
}
