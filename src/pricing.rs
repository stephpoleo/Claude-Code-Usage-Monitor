//! Static per-model pricing used to estimate the API-equivalent cost of local
//! Claude Code usage. All prices are USD per 1,000,000 tokens.
//!
//! Source: Anthropic public pricing, via the `claude-api` reference
//! (cache date 2026-06-24). Cache-write is 1.25x the input price (5-minute
//! TTL) and cache-read is 0.1x the input price. Update these constants when
//! Anthropic changes pricing.

/// Per-token pricing for one model family.
#[derive(Clone, Copy, Debug)]
pub struct ModelPrice {
    pub input: f64,
    pub output: f64,
    pub cache_write: f64,
    pub cache_read: f64,
    /// False when we have no pricing for this model (its cost is treated as 0).
    pub known: bool,
}

const UNKNOWN: ModelPrice = ModelPrice {
    input: 0.0,
    output: 0.0,
    cache_write: 0.0,
    cache_read: 0.0,
    known: false,
};

/// Token counts pulled from a single Claude Code transcript message.
#[derive(Clone, Copy, Debug, Default)]
pub struct TokenUsage {
    pub input: u64,
    pub output: u64,
    pub cache_creation: u64,
    pub cache_read: u64,
}

impl TokenUsage {
    /// Sum of every counted token type.
    pub fn total(&self) -> u64 {
        self.input + self.output + self.cache_creation + self.cache_read
    }
}

/// Resolve pricing for a model id by prefix match. Unknown models return a
/// zero-cost `ModelPrice` with `known == false`.
pub fn price_for(model: &str) -> ModelPrice {
    if model.starts_with("claude-opus") {
        ModelPrice {
            input: 5.0,
            output: 25.0,
            cache_write: 6.25,
            cache_read: 0.5,
            known: true,
        }
    } else if model.starts_with("claude-sonnet") {
        ModelPrice {
            input: 3.0,
            output: 15.0,
            cache_write: 3.75,
            cache_read: 0.3,
            known: true,
        }
    } else if model.starts_with("claude-haiku") {
        ModelPrice {
            input: 1.0,
            output: 5.0,
            cache_write: 1.25,
            cache_read: 0.1,
            known: true,
        }
    } else if model.starts_with("claude-fable") || model.starts_with("claude-mythos") {
        ModelPrice {
            input: 10.0,
            output: 50.0,
            cache_write: 12.5,
            cache_read: 1.0,
            known: true,
        }
    } else {
        UNKNOWN
    }
}

/// Estimated USD cost of a single message's token usage.
pub fn message_cost(usage: &TokenUsage, model: &str) -> f64 {
    let p = price_for(model);
    (usage.input as f64 * p.input
        + usage.output as f64 * p.output
        + usage.cache_creation as f64 * p.cache_write
        + usage.cache_read as f64 * p.cache_read)
        / 1_000_000.0
}
