//! Reads Claude Code's local session transcripts
//! (`~/.claude/projects/**/*.jsonl`) to compute the usage KPIs that the
//! usage-percentage endpoint cannot provide: token burn rate, cost rate,
//! per-model distribution, and daily activity for the heatmap.
//!
//! The percentage endpoint (see `poller.rs`) only reports a utilization
//! percentage and reset time. Token counts and models live only in these
//! transcripts, so cost is derived here as tokens x per-model pricing
//! (see `pricing.rs`), the same approach ccusage uses.

use std::collections::HashMap;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

use serde::Deserialize;

use crate::poller::parse_iso8601;
use crate::pricing::{message_cost, TokenUsage};

/// One assistant message with its model and token usage.
#[derive(Clone, Debug)]
pub struct MessageRecord {
    pub timestamp: SystemTime,
    pub model: String,
    pub usage: TokenUsage,
}

#[derive(Deserialize)]
struct RawLine {
    #[serde(rename = "type")]
    kind: Option<String>,
    timestamp: Option<String>,
    message: Option<RawMessage>,
}

#[derive(Deserialize)]
struct RawMessage {
    model: Option<String>,
    usage: Option<RawUsage>,
}

#[derive(Deserialize)]
struct RawUsage {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_creation_input_tokens: u64,
    #[serde(default)]
    cache_read_input_tokens: u64,
}

/// Location of Claude Code's per-project session transcripts.
pub fn claude_projects_dir() -> Option<PathBuf> {
    Some(dirs::home_dir()?.join(".claude").join("projects"))
}

/// Parse a single transcript line into a `MessageRecord`, or `None` if it is
/// not a usage-bearing assistant message (file snapshots, user turns, and
/// `<synthetic>` no-op turns are all skipped).
fn parse_line(line: &str) -> Option<MessageRecord> {
    let raw: RawLine = serde_json::from_str(line).ok()?;
    if raw.kind.as_deref() != Some("assistant") {
        return None;
    }
    let message = raw.message?;
    let model = message.model?;
    if model == "<synthetic>" {
        return None;
    }
    let usage = message.usage?;
    let timestamp = parse_iso8601(raw.timestamp.as_deref())?;
    Some(MessageRecord {
        timestamp,
        model,
        usage: TokenUsage {
            input: usage.input_tokens,
            output: usage.output_tokens,
            cache_creation: usage.cache_creation_input_tokens,
            cache_read: usage.cache_read_input_tokens,
        },
    })
}

/// Collect assistant messages whose timestamp is at or after `since`, scanning
/// every `*.jsonl` transcript under the projects directory. Files whose
/// modification time predates `since` are skipped as an optimization.
pub fn recent_messages(since: SystemTime) -> Vec<MessageRecord> {
    let mut out = Vec::new();
    let Some(root) = claude_projects_dir() else {
        return out;
    };
    let Ok(projects) = fs::read_dir(&root) else {
        return out;
    };
    for project in projects.flatten() {
        let Ok(files) = fs::read_dir(project.path()) else {
            continue;
        };
        for file in files.flatten() {
            let path = file.path();
            if path.extension().and_then(|e| e.to_str()) != Some("jsonl") {
                continue;
            }
            // Skip transcripts untouched since the window start.
            if let Ok(meta) = file.metadata() {
                if let Ok(modified) = meta.modified() {
                    if modified < since {
                        continue;
                    }
                }
            }
            let Ok(content) = fs::read_to_string(&path) else {
                continue;
            };
            for line in content.lines() {
                if let Some(record) = parse_line(line) {
                    if record.timestamp >= since {
                        out.push(record);
                    }
                }
            }
        }
    }
    out
}

/// Per-model token/cost totals for the distribution view.
#[derive(Clone, Debug)]
pub struct ModelUsage {
    pub model: String,
    pub tokens: u64,
    pub cost: f64,
    /// Fraction of total tokens in the window, 0.0..=1.0.
    pub share: f64,
}

/// Aggregated KPIs over a time window (defaults: the last hour).
#[derive(Clone, Debug, Default)]
pub struct UsageStats {
    pub burn_rate_tokens_per_min: f64,
    pub cost_rate_usd_per_min: f64,
    pub cost_window: f64,
    pub model_distribution: Vec<ModelUsage>,
}

/// Compute burn rate, cost rate, and model distribution over the hour ending
/// at `now` (the same window the reference monitor uses for velocity).
pub fn compute_stats(now: SystemTime) -> UsageStats {
    let window = Duration::from_secs(3600);
    let since = now.checked_sub(window).unwrap_or(now);
    aggregate(&recent_messages(since), window)
}

fn aggregate(messages: &[MessageRecord], window: Duration) -> UsageStats {
    let mut total_tokens: u64 = 0;
    let mut total_cost = 0.0;
    let mut by_model: HashMap<String, (u64, f64)> = HashMap::new();

    for m in messages {
        let tokens = m.usage.total();
        let cost = message_cost(&m.usage, &m.model);
        total_tokens += tokens;
        total_cost += cost;
        let entry = by_model.entry(m.model.clone()).or_insert((0, 0.0));
        entry.0 += tokens;
        entry.1 += cost;
    }

    let minutes = (window.as_secs_f64() / 60.0).max(1.0);
    let mut model_distribution: Vec<ModelUsage> = by_model
        .into_iter()
        .map(|(model, (tokens, cost))| ModelUsage {
            model,
            tokens,
            cost,
            share: if total_tokens > 0 {
                tokens as f64 / total_tokens as f64
            } else {
                0.0
            },
        })
        .collect();
    model_distribution.sort_by(|a, b| b.tokens.cmp(&a.tokens));

    UsageStats {
        burn_rate_tokens_per_min: total_tokens as f64 / minutes,
        cost_rate_usd_per_min: total_cost / minutes,
        cost_window: total_cost,
        model_distribution,
    }
}

/// Total estimated USD cost of all usage at or after `since` (used for the
/// month-to-date ROI figure).
pub fn cost_since(since: SystemTime) -> f64 {
    recent_messages(since)
        .iter()
        .map(|m| message_cost(&m.usage, &m.model))
        .sum()
}

/// One day's activity count for the GitHub-style heatmap.
#[derive(Clone, Debug)]
pub struct DayActivity {
    pub date: String, // "YYYY-MM-DD"
    pub message_count: u64,
}

#[derive(Deserialize)]
struct StatsCache {
    #[serde(rename = "dailyActivity", default)]
    daily_activity: Vec<StatsDay>,
}

#[derive(Deserialize)]
struct StatsDay {
    date: String,
    #[serde(rename = "messageCount", default)]
    message_count: u64,
}

/// Daily activity for the heatmap, bootstrapped from Claude Code's
/// pre-aggregated `~/.claude/stats-cache.json`. This cache lags real time by
/// up to a day; live burn-rate stats come from `compute_stats` instead.
pub fn daily_activity() -> Vec<DayActivity> {
    let Some(home) = dirs::home_dir() else {
        return Vec::new();
    };
    let path = home.join(".claude").join("stats-cache.json");
    let Ok(content) = fs::read_to_string(&path) else {
        return Vec::new();
    };
    let cache: StatsCache = match serde_json::from_str(&content) {
        Ok(c) => c,
        Err(_) => return Vec::new(),
    };
    cache
        .daily_activity
        .into_iter()
        .map(|d| DayActivity {
            date: d.date,
            message_count: d.message_count,
        })
        .collect()
}
