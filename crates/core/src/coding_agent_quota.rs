//! Coding agent quota and usage statistics parsers, formatting helpers, and
//! bounded-timeout CLI/stdio probes.
//!
//! Ported from the reference Go server (`internal/codingagents/quota.go`):
//! - Antigravity: `agy usage --json` (quota groups & remaining-fraction buckets)
//! - OpenCode: `opencode stats --json --days 30` (30-day usage stats)
//! - Codex: `codex app-server --stdio` JSON-RPC `account/rateLimits/read`
//! - Cline: `cline history --json --limit 100` (30-day non-subagent usage stats)

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::acp::client::{resolve_agy_binary, resolve_cline_binary, resolve_opencode_binary};
use crate::codex::client::resolve_codex_binary;
use crate::models::AgentType;
use crate::time_parse::parse_rfc3339_to_millis;

/// Default timeout for a single agent quota/usage probe.
pub const DEFAULT_QUOTA_PROBE_TIMEOUT: Duration = Duration::from_secs(10);

/// Rolling window used for OpenCode and Cline usage statistics.
pub const DEFAULT_USAGE_PERIOD_DAYS: u32 = 30;

const MAX_PROBE_ERR_OUTPUT_BYTES: usize = 512;
const CODEX_WAIT_EXIT_GRACE: Duration = Duration::from_millis(500);
const MS_PER_DAY: i64 = 24 * 60 * 60 * 1000;

/// Kind of quota payload returned by a coding agent probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaKind {
    Quota,
    UsageStats,
    Unavailable,
}

/// Visual severity derived from a remaining quota fraction (`0.0..=1.0`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuotaSeverity {
    Good,
    Warning,
    Critical,
}

/// Single quota bucket within a [`CodingAgentQuotaGroup`] (e.g., 5h or weekly limit).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodingAgentQuotaBucket {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<String>,
    pub remaining_fraction: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Logical group of quota buckets (e.g., `"Gemini Models"`, `"Codex (Pro)"`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodingAgentQuotaGroup {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default)]
    pub buckets: Vec<CodingAgentQuotaBucket>,
}

/// Aggregated historical usage statistics over a rolling period.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodingAgentUsageStats {
    pub period_days: u32,
    pub sessions: u64,
    pub prompts: u64,
    pub steps: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_read_tokens: u64,
    pub cost_usd: f64,
}

/// Quota or usage snapshot for a single coding agent.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodingAgentQuota {
    pub kind: QuotaKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<CodingAgentQuotaGroup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage_stats: Option<CodingAgentUsageStats>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl CodingAgentQuota {
    /// Builds an `unavailable` quota entry with a trimmed error message.
    pub fn unavailable(err_msg: impl Into<String>, now_ms: i64) -> Self {
        let msg = err_msg.into();
        let trimmed = msg.trim();
        let error = if trimmed.is_empty() {
            "quota unavailable".to_string()
        } else {
            trimmed.to_string()
        };
        Self {
            kind: QuotaKind::Unavailable,
            summary: None,
            description: None,
            groups: Vec::new(),
            usage_stats: None,
            updated_at_ms: Some(normalize_now_ms(now_ms)),
            error: Some(error),
        }
    }
}

/// Returns `true` when `agent` has a built-in quota or usage probe.
pub fn agent_supports_quota(agent: &AgentType) -> bool {
    matches!(
        agent,
        AgentType::Antigravity | AgentType::OpenCode | AgentType::Codex | AgentType::Cline
    )
}

/// Agents that support quota/usage probing, in canonical display order.
pub const QUOTA_CAPABLE_AGENTS: [AgentType; 4] = [
    AgentType::Antigravity,
    AgentType::OpenCode,
    AgentType::Codex,
    AgentType::Cline,
];

/// Current UTC epoch time in milliseconds.
pub fn current_time_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn normalize_now_ms(now_ms: i64) -> i64 {
    if now_ms <= 0 {
        current_time_ms()
    } else {
        now_ms
    }
}

/// Clamps a quota fraction into `[0.0, 1.0]`, mapping NaN/negative values to `0.0`.
pub fn clamp_fraction(v: f64) -> f64 {
    if v.is_nan() || v < 0.0 {
        0.0
    } else if v > 1.0 {
        1.0
    } else {
        v
    }
}

/// Classifies a remaining fraction into a visual severity level.
pub fn quota_severity(remaining_fraction: f64) -> QuotaSeverity {
    let f = clamp_fraction(remaining_fraction);
    if f < 0.2 {
        QuotaSeverity::Critical
    } else if f < 0.5 {
        QuotaSeverity::Warning
    } else {
        QuotaSeverity::Good
    }
}

/// Returns the lowest remaining quota fraction across all buckets in `quota`, or `None` when
/// no quota bucket data is present.
pub fn quota_min_remaining_fraction(quota: &CodingAgentQuota) -> Option<f64> {
    quota
        .groups
        .iter()
        .flat_map(|group| group.buckets.iter())
        .map(|bucket| clamp_fraction(bucket.remaining_fraction))
        .fold(None, |min_opt, frac| match min_opt {
            None => Some(frac),
            Some(curr) => Some(curr.min(frac)),
        })
}

/// Formats a remaining fraction as a rounded percentage string (e.g. `"84%"`).
pub fn format_quota_percent(remaining_fraction: f64) -> String {
    let pct = (clamp_fraction(remaining_fraction) * 100.0).round() as i64;
    format!("{pct}%")
}

/// Formats a token count compactly (e.g. `"850"`, `"12.3K"`, `"8.7M"`, `"1.2B"`).
pub fn format_compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000_000 {
        format!("{:.1}B", tokens as f64 / 1_000_000_000.0)
    } else if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}K", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

/// Formats a quota bucket display label from its window or fallback name.
pub fn format_bucket_label(bucket: &CodingAgentQuotaBucket) -> String {
    match bucket
        .window
        .as_deref()
        .map(str::trim)
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("5h") => "5 hours".to_string(),
        Some("weekly") => "Weekly".to_string(),
        Some("monthly") => "Monthly".to_string(),
        _ => bucket.name.clone(),
    }
}

/// Formats a reset timestamp (RFC3339) relative to `now_ms`.
///
/// Returns `Some("refreshed")` if the reset timestamp is in the past or now,
/// or a compact duration like `"2h 50m"` / `"4d 17h"`.
pub fn format_reset_time_relative(reset_rfc3339: &str, now_ms: i64) -> Option<String> {
    let target_ms = parse_rfc3339_to_millis(reset_rfc3339)?;
    let diff_ms = target_ms.saturating_sub(now_ms);
    if diff_ms <= 0 {
        return Some("refreshed".to_string());
    }
    let total_mins = diff_ms / 60_000;
    let days = total_mins / (60 * 24);
    let hours = (total_mins / 60) % 24;
    let mins = total_mins % 60;
    if days > 0 {
        if hours > 0 {
            Some(format!("{days}d {hours}h"))
        } else {
            Some(format!("{days}d"))
        }
    } else if hours > 0 {
        if mins > 0 {
            Some(format!("{hours}h {mins}m"))
        } else {
            Some(format!("{hours}h"))
        }
    } else if mins > 0 {
        Some(format!("{mins}m"))
    } else {
        Some("<1m".to_string())
    }
}

/// Strips ANSI escape sequences (CSI and OSC) from CLI output.
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                Some(']') => {
                    chars.next();
                    let mut prev_esc = false;
                    for next in chars.by_ref() {
                        if next == '\u{07}' || (prev_esc && next == '\\') {
                            break;
                        }
                        prev_esc = next == '\u{1b}';
                    }
                }
                _ => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn decode_leading_json_object<T: DeserializeOwned>(raw: &str) -> Result<T, String> {
    let cleaned = strip_ansi(raw);
    let trimmed = cleaned.trim();
    let Some(idx) = trimmed.find('{') else {
        return Err("no JSON object found in output".to_string());
    };
    let slice = &trimmed[idx..];
    let mut stream = serde_json::Deserializer::from_str(slice).into_iter::<T>();
    match stream.next() {
        Some(Ok(val)) => Ok(val),
        Some(Err(err)) => Err(format!("invalid JSON output: {err}")),
        None => Err("no JSON object found in output".to_string()),
    }
}

fn decode_leading_json_array<T: DeserializeOwned>(raw: &str) -> Result<T, String> {
    let cleaned = strip_ansi(raw);
    let trimmed = cleaned.trim();
    let Some(idx) = trimmed.find('[') else {
        return Err("no JSON array found in output".to_string());
    };
    let slice = &trimmed[idx..];
    let mut stream = serde_json::Deserializer::from_str(slice).into_iter::<T>();
    match stream.next() {
        Some(Ok(val)) => Ok(val),
        Some(Err(err)) => Err(format!("invalid JSON array output: {err}")),
        None => Err("no JSON array found in output".to_string()),
    }
}

fn non_empty_opt(raw: Option<String>) -> Option<String> {
    raw.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

fn unix_secs_to_rfc3339(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let secs_of_day = secs.rem_euclid(86_400);
    let hour = secs_of_day / 3600;
    let minute = (secs_of_day % 3600) / 60;
    let second = secs_of_day % 60;

    // Howard Hinnant's civil_from_days algorithm.
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}T{hour:02}:{minute:02}:{second:02}Z")
}

// ---------------------------------------------------------------------------
// Antigravity (`agy usage --json`)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct AgyUsagePayload {
    #[serde(default)]
    status: String,
    #[serde(default)]
    error: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    command: AgyUsageCommand,
}

#[derive(Default, Deserialize)]
struct AgyUsageCommand {
    #[serde(default)]
    data: AgyUsageData,
}

#[derive(Default, Deserialize)]
struct AgyUsageData {
    #[serde(default)]
    description: String,
    #[serde(default)]
    groups: Vec<AgyUsageGroup>,
}

#[derive(Default, Deserialize)]
struct AgyUsageGroup {
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    buckets: Vec<AgyUsageBucket>,
}

#[derive(Default, Deserialize)]
struct AgyUsageBucket {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    description: String,
    #[serde(default)]
    window: String,
    #[serde(default)]
    remaining_fraction: f64,
    #[serde(default)]
    reset_time: String,
}

/// Parses the JSON output of `agy usage --json`.
pub fn parse_agy_usage_output(raw: &str, now_ms: i64) -> Result<CodingAgentQuota, String> {
    let payload: AgyUsagePayload = decode_leading_json_object(raw)?;
    let status = payload.status.trim();
    if !status.eq_ignore_ascii_case("SUCCESS") {
        let detail = if !payload.error.trim().is_empty() {
            payload.error.trim()
        } else {
            payload.message.trim()
        };
        if !detail.is_empty() {
            return Err(format!("agy usage returned status \"{status}\": {detail}"));
        }
        return Err(format!("agy usage returned status \"{status}\""));
    }

    let groups = payload
        .command
        .data
        .groups
        .into_iter()
        .map(|g| {
            let buckets = g
                .buckets
                .into_iter()
                .map(|b| {
                    let reset_time = {
                        let ts = b.reset_time.trim();
                        if !ts.is_empty() && parse_rfc3339_to_millis(ts).is_some() {
                            Some(ts.to_string())
                        } else {
                            None
                        }
                    };
                    CodingAgentQuotaBucket {
                        id: b.id,
                        name: b.name,
                        window: non_empty_opt(Some(b.window)),
                        remaining_fraction: clamp_fraction(b.remaining_fraction),
                        reset_time,
                        description: non_empty_opt(Some(b.description)),
                    }
                })
                .collect();
            CodingAgentQuotaGroup {
                name: g.name,
                description: non_empty_opt(Some(g.description)),
                buckets,
            }
        })
        .collect();

    Ok(CodingAgentQuota {
        kind: QuotaKind::Quota,
        summary: None,
        description: non_empty_opt(Some(payload.command.data.description)),
        groups,
        usage_stats: None,
        updated_at_ms: Some(normalize_now_ms(now_ms)),
        error: None,
    })
}

// ---------------------------------------------------------------------------
// OpenCode (`opencode stats --json --days 30`)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct OpenCodeStatsPayload {
    #[serde(default)]
    error: String,
    #[serde(default)]
    message: String,
    sessions: Option<u64>,
    prompts: Option<u64>,
    steps: Option<u64>,
    #[serde(default)]
    cost: f64,
    tokens: Option<OpenCodeTokens>,
}

#[derive(Deserialize)]
struct OpenCodeTokens {
    #[serde(default)]
    input: u64,
    #[serde(default)]
    output: u64,
    #[serde(default)]
    reasoning: u64,
    #[serde(default)]
    cache: OpenCodeTokenCache,
}

#[derive(Default, Deserialize)]
struct OpenCodeTokenCache {
    #[serde(default)]
    read: u64,
}

/// Parses the JSON output of `opencode stats --json --days <N>`.
pub fn parse_opencode_stats_output(
    raw: &str,
    period_days: u32,
    now_ms: i64,
) -> Result<CodingAgentQuota, String> {
    let payload: OpenCodeStatsPayload = decode_leading_json_object(raw)?;
    let err_msg = payload.error.trim();
    if !err_msg.is_empty() {
        return Err(format!("opencode stats error: {err_msg}"));
    }
    if payload.sessions.is_none()
        && payload.prompts.is_none()
        && payload.steps.is_none()
        && payload.tokens.is_none()
    {
        let msg = payload.message.trim();
        if !msg.is_empty() {
            return Err(format!("opencode stats unavailable: {msg}"));
        }
        return Err("opencode stats JSON missing expected usage fields".to_string());
    }

    let days = if period_days == 0 {
        DEFAULT_USAGE_PERIOD_DAYS
    } else {
        period_days
    };
    let tokens = payload.tokens.as_ref();
    let stats = CodingAgentUsageStats {
        period_days: days,
        sessions: payload.sessions.unwrap_or(0),
        prompts: payload.prompts.unwrap_or(0),
        steps: payload.steps.unwrap_or(0),
        input_tokens: tokens.map_or(0, |t| t.input),
        output_tokens: tokens.map_or(0, |t| t.output),
        reasoning_tokens: tokens.map_or(0, |t| t.reasoning),
        cache_read_tokens: tokens.map_or(0, |t| t.cache.read),
        cost_usd: payload.cost,
    };

    Ok(CodingAgentQuota {
        kind: QuotaKind::UsageStats,
        summary: None,
        description: None,
        groups: Vec::new(),
        usage_stats: Some(stats),
        updated_at_ms: Some(normalize_now_ms(now_ms)),
        error: None,
    })
}

// ---------------------------------------------------------------------------
// Cline (`cline history --json --limit 100`)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClineHistoryRecord {
    #[serde(default)]
    id: String,
    #[serde(default)]
    model: String,
    #[serde(default)]
    updated_at: String,
    #[serde(default)]
    is_subagent: bool,
    #[serde(default)]
    usage: Option<ClineUsageFields>,
    #[serde(default)]
    total_cost: Option<f64>,
    #[serde(default)]
    metadata: Option<ClineRecordMetadata>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClineRecordMetadata {
    #[serde(default)]
    usage: Option<ClineUsageFields>,
    #[serde(default)]
    total_cost: Option<f64>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClineUsageFields {
    #[serde(default)]
    input_tokens: u64,
    #[serde(default)]
    output_tokens: u64,
    #[serde(default)]
    cache_read_tokens: u64,
    #[serde(default)]
    total_cost: Option<f64>,
}

/// Extracts exact per-session [`SessionContextUsage`] entries from `cline history --json`,
/// keyed by non-empty task/session `id`.
///
/// Supports both legacy `metadata.usage` and top-level `usage` fields. Skips
/// subagent records, records without a non-empty `id`, and records missing usage.
pub fn parse_cline_history_session_usage(
    raw: &str,
    now_ms: i64,
) -> Result<BTreeMap<String, crate::context_usage::SessionContextUsage>, String> {
    use crate::context_usage::{
        ContextUsageSource, SessionContextUsage, lookup_model_context_window,
    };

    let cleaned = strip_ansi(raw);
    let trimmed = cleaned.trim();
    if trimmed == "null" {
        return Ok(BTreeMap::new());
    }
    let records: Vec<ClineHistoryRecord> = decode_leading_json_array(trimmed)?;
    let now = normalize_now_ms(now_ms);
    let mut result = BTreeMap::new();

    for record in records {
        if record.is_subagent {
            continue;
        }
        let id = record.id.trim();
        if id.is_empty() {
            continue;
        }
        let meta_usage = record.metadata.as_ref().and_then(|m| m.usage.as_ref());
        let Some(u) = meta_usage.or(record.usage.as_ref()) else {
            continue;
        };
        let total_tokens = u.input_tokens.saturating_add(u.output_tokens);
        let model = {
            let m = record.model.trim();
            (!m.is_empty()).then(|| m.to_string())
        };
        let context_window_limit = model.as_deref().and_then(lookup_model_context_window);
        let updated_at_ms = parse_rfc3339_to_millis(&record.updated_at).or(Some(now));

        result.insert(
            id.to_string(),
            SessionContextUsage {
                source: ContextUsageSource::Exact,
                input_tokens: u.input_tokens,
                output_tokens: u.output_tokens,
                reasoning_tokens: 0,
                cache_read_tokens: u.cache_read_tokens,
                total_tokens,
                context_window_limit,
                model,
                updated_at_ms,
            },
        );
    }

    Ok(result)
}

/// Aggregates recent 30-day non-subagent records from `cline history --json`.
///
/// Supports both the older `metadata.usage` / `metadata.totalCost` schema and
/// newer top-level `usage` / `totalCost` fields emitted by the Cline CLI.
pub fn parse_cline_history_usage_output(
    raw: &str,
    now_ms: i64,
) -> Result<CodingAgentQuota, String> {
    let cleaned = strip_ansi(raw);
    let trimmed = cleaned.trim();
    if trimmed == "null" {
        return Ok(CodingAgentQuota {
            kind: QuotaKind::UsageStats,
            summary: None,
            description: None,
            groups: Vec::new(),
            usage_stats: Some(CodingAgentUsageStats {
                period_days: DEFAULT_USAGE_PERIOD_DAYS,
                ..CodingAgentUsageStats::default()
            }),
            updated_at_ms: Some(normalize_now_ms(now_ms)),
            error: None,
        });
    }
    let records: Vec<ClineHistoryRecord> = decode_leading_json_array(trimmed)?;
    let now = normalize_now_ms(now_ms);
    let cutoff = now.saturating_sub(i64::from(DEFAULT_USAGE_PERIOD_DAYS) * MS_PER_DAY);

    let mut stats = CodingAgentUsageStats {
        period_days: DEFAULT_USAGE_PERIOD_DAYS,
        ..CodingAgentUsageStats::default()
    };

    for record in records {
        if record.is_subagent {
            continue;
        }
        let Some(ts_ms) = parse_rfc3339_to_millis(&record.updated_at) else {
            continue;
        };
        if ts_ms < cutoff || ts_ms > now {
            continue;
        }

        let meta_usage = record.metadata.as_ref().and_then(|m| m.usage.as_ref());
        let usage = meta_usage.or(record.usage.as_ref());
        let cost = record
            .metadata
            .as_ref()
            .and_then(|m| m.total_cost)
            .or(record.total_cost)
            .or_else(|| usage.and_then(|u| u.total_cost))
            .unwrap_or(0.0);

        stats.sessions = stats.sessions.saturating_add(1);
        if let Some(u) = usage {
            stats.input_tokens = stats.input_tokens.saturating_add(u.input_tokens);
            stats.output_tokens = stats.output_tokens.saturating_add(u.output_tokens);
            stats.cache_read_tokens = stats.cache_read_tokens.saturating_add(u.cache_read_tokens);
        }
        if cost.is_finite() && cost > 0.0 {
            stats.cost_usd += cost;
        }
    }

    Ok(CodingAgentQuota {
        kind: QuotaKind::UsageStats,
        summary: None,
        description: None,
        groups: Vec::new(),
        usage_stats: Some(stats),
        updated_at_ms: Some(now),
        error: None,
    })
}

// ---------------------------------------------------------------------------
// Codex (`codex app-server --stdio` → `account/rateLimits/read`)
// ---------------------------------------------------------------------------

#[derive(Deserialize)]
struct JsonRpcEnvelope {
    #[serde(default)]
    id: Option<Value>,
    #[serde(default)]
    result: Option<Value>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexRateLimitsPayload {
    #[serde(default)]
    rate_limits: Option<CodexRateLimitEntry>,
    #[serde(default)]
    rate_limits_by_limit_id: BTreeMap<String, CodexRateLimitEntry>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexRateLimitEntry {
    #[serde(default)]
    limit_id: String,
    #[serde(default)]
    limit_name: Option<String>,
    #[serde(default)]
    primary: Option<CodexRateLimitWindow>,
    #[serde(default)]
    secondary: Option<CodexRateLimitWindow>,
    #[serde(default)]
    plan_type: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CodexRateLimitWindow {
    #[serde(default)]
    used_percent: f64,
    #[serde(default)]
    window_duration_mins: Option<i64>,
    #[serde(default)]
    resets_at: Option<i64>,
}

fn extract_codex_rpc_error(err_val: Option<&Value>) -> Option<String> {
    let val = err_val?;
    if val.is_null() {
        return None;
    }
    if let Some(s) = val.as_str() {
        let trimmed = s.trim();
        return if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_string())
        };
    }
    if let Some(obj) = val.as_object() {
        let msg = obj
            .get("message")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(m) = msg {
            return Some(m.to_string());
        }
        if let Some(code) = obj.get("code").and_then(Value::as_i64) {
            return Some(format!("RPC error {code}"));
        }
    }
    Some(format!("RPC error: {val}"))
}

fn json_rpc_id_equals(id: Option<&Value>, want: i64) -> bool {
    let Some(val) = id else {
        return false;
    };
    if let Some(n) = val.as_i64() {
        return n == want;
    }
    if let Some(s) = val.as_str() {
        return s.trim().parse::<i64>().ok() == Some(want);
    }
    false
}

/// Parses a Codex `account/rateLimits/read` JSON-RPC response (or bare result object).
pub fn parse_codex_rate_limits_response(
    raw: &str,
    now_ms: i64,
) -> Result<CodingAgentQuota, String> {
    let env: JsonRpcEnvelope = decode_leading_json_object(raw)?;
    if let Some(err_msg) = extract_codex_rpc_error(env.error.as_ref()) {
        return Err(err_msg);
    }

    let payload: CodexRateLimitsPayload = match env.result {
        Some(res) if !res.is_null() => serde_json::from_value(res)
            .map_err(|err| format!("invalid codex rate limits result: {err}"))?,
        _ => decode_leading_json_object(raw)?,
    };

    let mut groups = Vec::new();
    if !payload.rate_limits_by_limit_id.is_empty() {
        let mut keys: Vec<String> = payload.rate_limits_by_limit_id.keys().cloned().collect();
        keys.sort_by(|a, b| match (a == "codex", b == "codex") {
            (true, false) => std::cmp::Ordering::Less,
            (false, true) => std::cmp::Ordering::Greater,
            _ => a.cmp(b),
        });
        for key in keys {
            if let Some(entry) = payload.rate_limits_by_limit_id.get(&key)
                && let Some(group) = build_codex_quota_group(&key, entry)
            {
                groups.push(group);
            }
        }
    } else if let Some(entry) = payload.rate_limits.as_ref()
        && let Some(group) = build_codex_quota_group(&entry.limit_id, entry)
    {
        groups.push(group);
    }

    if groups.is_empty() {
        return Err("codex rate limits unavailable: no rate limit windows returned".to_string());
    }

    Ok(CodingAgentQuota {
        kind: QuotaKind::Quota,
        summary: None,
        description: None,
        groups,
        usage_stats: None,
        updated_at_ms: Some(normalize_now_ms(now_ms)),
        error: None,
    })
}

fn build_codex_quota_group(
    limit_key: &str,
    entry: &CodexRateLimitEntry,
) -> Option<CodingAgentQuotaGroup> {
    let id_prefix = {
        let a = entry.limit_id.trim();
        let b = limit_key.trim();
        if !a.is_empty() {
            a
        } else if !b.is_empty() {
            b
        } else {
            "codex"
        }
    };

    let mut buckets = Vec::with_capacity(2);
    let mut used_ids = Vec::with_capacity(2);
    if let Some(primary) = entry.primary.as_ref() {
        let bucket = build_codex_quota_bucket(id_prefix, "primary", primary, &used_ids);
        used_ids.push(bucket.id.clone());
        buckets.push(bucket);
    }
    if let Some(secondary) = entry.secondary.as_ref() {
        let bucket = build_codex_quota_bucket(id_prefix, "secondary", secondary, &used_ids);
        used_ids.push(bucket.id.clone());
        buckets.push(bucket);
    }
    if buckets.is_empty() {
        return None;
    }

    Some(CodingAgentQuotaGroup {
        name: format_codex_group_name(limit_key, entry),
        description: None,
        buckets,
    })
}

fn format_codex_group_name(limit_key: &str, entry: &CodexRateLimitEntry) -> String {
    let base = entry
        .limit_name
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            let id = {
                let a = entry.limit_id.trim();
                let b = limit_key.trim();
                if !a.is_empty() { a } else { b }
            };
            if id.is_empty() || id.eq_ignore_ascii_case("codex") {
                "Codex".to_string()
            } else {
                id.to_string()
            }
        });

    if let Some(plan) = entry
        .plan_type
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let mut chars = plan.to_ascii_lowercase().chars().collect::<Vec<_>>();
        if let Some(first) = chars.first_mut() {
            *first = first.to_ascii_uppercase();
        }
        let label: String = chars.into_iter().collect();
        return format!("{base} ({label})");
    }
    base
}

fn build_codex_quota_bucket(
    id_prefix: &str,
    slot: &str,
    w: &CodexRateLimitWindow,
    used_ids: &[String],
) -> CodingAgentQuotaBucket {
    let (window, name) = classify_codex_window(slot, w.window_duration_mins);
    let mut bucket_id = format!("{id_prefix}-{slot}");
    if let Some(win) = window.as_deref() {
        let candidate = format!("{id_prefix}-{win}");
        if !used_ids.contains(&candidate) {
            bucket_id = candidate;
        }
    }

    let reset_time = w.resets_at.filter(|ts| *ts > 0).map(unix_secs_to_rfc3339);

    CodingAgentQuotaBucket {
        id: bucket_id,
        name,
        window,
        remaining_fraction: clamp_fraction((100.0 - w.used_percent) / 100.0),
        reset_time,
        description: None,
    }
}

fn classify_codex_window(slot: &str, mins_opt: Option<i64>) -> (Option<String>, String) {
    let Some(mins) = mins_opt.filter(|m| *m > 0) else {
        return if slot == "secondary" {
            (None, "Secondary Limit".to_string())
        } else {
            (None, "Primary Limit".to_string())
        };
    };
    if mins <= 360 {
        if mins != 300 && mins % 60 == 0 {
            (Some("5h".to_string()), format!("{}-Hour Limit", mins / 60))
        } else {
            (Some("5h".to_string()), "5-Hour Limit".to_string())
        }
    } else if mins <= 10_800 {
        (Some("weekly".to_string()), "Weekly Limit".to_string())
    } else {
        (Some("monthly".to_string()), "Monthly Limit".to_string())
    }
}

// ---------------------------------------------------------------------------
// Bounded-timeout subprocess probes
// ---------------------------------------------------------------------------

fn truncate_detail(raw: &str) -> String {
    let cleaned = strip_ansi(raw);
    let trimmed = cleaned.trim();
    if trimmed.chars().count() <= MAX_PROBE_ERR_OUTPUT_BYTES {
        return trimmed.to_string();
    }
    let truncated: String = trimmed.chars().take(MAX_PROBE_ERR_OUTPUT_BYTES).collect();
    format!("{truncated}...")
}

fn run_command_with_timeout(
    binary_path: &Path,
    args: &[&str],
    timeout: Duration,
) -> Result<String, String> {
    let mut child = Command::new(binary_path)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("failed to spawn {}: {err}", binary_path.display()))?;

    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    let stdout_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stdout {
            let _ = s.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });
    let stderr_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut s) = stderr {
            let _ = s.read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break st,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!(
                        "quota probe timed out after {}s",
                        timeout.as_secs()
                    ));
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("failed waiting for probe: {err}"));
            }
        }
    };

    let out = stdout_handle.join().unwrap_or_default();
    let err_out = stderr_handle.join().unwrap_or_default();

    if !status.success() {
        let detail = if !err_out.trim().is_empty() {
            truncate_detail(&err_out)
        } else {
            truncate_detail(&out)
        };
        if detail.is_empty() {
            return Err(format!("exit status {status}"));
        }
        return Err(format!("exit status {status}: {detail}"));
    }

    Ok(out)
}

fn finish_child(mut child: Child, grace: Duration) {
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return,
            Ok(None) if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    }
}

fn run_codex_stdio_rate_limits_read(
    binary_path: &Path,
    timeout: Duration,
) -> Result<String, String> {
    let mut child = Command::new(binary_path)
        .args(["app-server", "--stdio"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("failed to start codex app-server: {err}"))?;

    let mut stdin = child
        .stdin
        .take()
        .ok_or_else(|| "codex stdin pipe unavailable".to_string())?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| "codex stdout pipe unavailable".to_string())?;
    let stderr = child.stderr.take();

    let (line_tx, line_rx) = mpsc::channel::<String>();
    thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines().map_while(Result::ok) {
            if line_tx.send(line).is_err() {
                break;
            }
        }
    });

    let stderr_handle = thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(s) = stderr {
            let _ = s
                .take(MAX_PROBE_ERR_OUTPUT_BYTES as u64)
                .read_to_end(&mut buf);
        }
        String::from_utf8_lossy(&buf).into_owned()
    });

    let deadline = Instant::now() + timeout;

    let result = (|| -> Result<String, String> {
        let init_req = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"clientInfo":{"name":"agent-desk","version":"1.0.0"},"capabilities":{"experimentalApi":true}}}"#;
        writeln!(stdin, "{init_req}")
            .and_then(|()| stdin.flush())
            .map_err(|err| format!("codex stdio write failed: {err}"))?;

        let (_init_line, init_env) = read_codex_rpc_response(&line_rx, 1, deadline)?;
        if let Some(rpc_err) = extract_codex_rpc_error(init_env.error.as_ref()) {
            return Err(format!("codex initialize failed: {rpc_err}"));
        }

        let initialized = r#"{"jsonrpc":"2.0","method":"initialized","params":{}}"#;
        writeln!(stdin, "{initialized}")
            .and_then(|()| stdin.flush())
            .map_err(|err| format!("codex stdio write failed: {err}"))?;

        let read_req = r#"{"jsonrpc":"2.0","id":2,"method":"account/rateLimits/read","params":{}}"#;
        writeln!(stdin, "{read_req}")
            .and_then(|()| stdin.flush())
            .map_err(|err| format!("codex stdio write failed: {err}"))?;

        let (resp_line, _) = read_codex_rpc_response(&line_rx, 2, deadline)?;
        Ok(resp_line)
    })();

    drop(stdin);
    finish_child(child, CODEX_WAIT_EXIT_GRACE);

    if let Err(err) = result {
        let stderr_text = stderr_handle.join().unwrap_or_default();
        let detail = truncate_detail(&stderr_text);
        if !detail.is_empty() {
            return Err(format!("{err}: {detail}"));
        }
        return Err(err);
    }
    result
}

fn read_codex_rpc_response(
    line_rx: &mpsc::Receiver<String>,
    want_id: i64,
    deadline: Instant,
) -> Result<(String, JsonRpcEnvelope), String> {
    loop {
        let now = Instant::now();
        if now >= deadline {
            return Err(format!(
                "codex app-server timed out waiting for response {want_id}"
            ));
        }
        match line_rx.recv_timeout(deadline - now) {
            Ok(raw_line) => {
                let cleaned = strip_ansi(&raw_line);
                let trimmed = cleaned.trim();
                if !trimmed.starts_with('{') {
                    continue;
                }
                let Ok(env) = serde_json::from_str::<JsonRpcEnvelope>(trimmed) else {
                    continue;
                };
                if json_rpc_id_equals(env.id.as_ref(), want_id) {
                    return Ok((trimmed.to_string(), env));
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                return Err(format!(
                    "codex app-server timed out waiting for response {want_id}"
                ));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(format!(
                    "codex app-server closed stdout before responding to request {want_id}"
                ));
            }
        }
    }
}

/// Resolves the CLI binary path for a quota-capable agent.
pub fn resolve_quota_binary(
    agent: &AgentType,
    home_dir: Option<&Path>,
    path_env: Option<&OsStr>,
) -> Option<PathBuf> {
    match agent {
        AgentType::Antigravity => resolve_agy_binary(home_dir, path_env),
        AgentType::OpenCode => resolve_opencode_binary(home_dir, path_env),
        AgentType::Codex => resolve_codex_binary(home_dir, path_env),
        AgentType::Cline => resolve_cline_binary(home_dir, path_env),
        _ => None,
    }
}

/// Probes quota or usage statistics for a single agent.
///
/// Returns `None` if `agent` does not support quota probing.
pub fn probe_agent_quota(
    agent: &AgentType,
    binary_path: Option<&Path>,
    now_ms: i64,
    timeout: Duration,
) -> Option<CodingAgentQuota> {
    if !agent_supports_quota(agent) {
        return None;
    }
    let ts = normalize_now_ms(now_ms);
    let Some(bin) = binary_path else {
        return Some(CodingAgentQuota::unavailable(
            "CLI not installed locally",
            ts,
        ));
    };

    let result = match agent {
        AgentType::Antigravity => run_command_with_timeout(bin, &["usage", "--json"], timeout)
            .and_then(|out| parse_agy_usage_output(&out, ts)),
        AgentType::OpenCode => {
            let days = DEFAULT_USAGE_PERIOD_DAYS.to_string();
            run_command_with_timeout(bin, &["stats", "--json", "--days", &days], timeout)
                .and_then(|out| parse_opencode_stats_output(&out, DEFAULT_USAGE_PERIOD_DAYS, ts))
        }
        AgentType::Codex => run_codex_stdio_rate_limits_read(bin, timeout)
            .and_then(|out| parse_codex_rate_limits_response(&out, ts)),
        AgentType::Cline => {
            run_command_with_timeout(bin, &["history", "--json", "--limit", "100"], timeout)
                .and_then(|out| parse_cline_history_usage_output(&out, ts))
        }
        _ => return None,
    };

    Some(match result {
        Ok(quota) => quota,
        Err(err) => CodingAgentQuota::unavailable(err, ts),
    })
}

/// Probes quota/usage statistics for all quota-capable agents (or a single agent).
///
/// Runs independent agents in parallel threads so a slow probe does not delay others.
pub fn probe_coding_agent_quotas(
    home_dir: Option<&Path>,
    path_env: Option<&OsStr>,
    only_agent: Option<&AgentType>,
    now_ms: i64,
) -> BTreeMap<String, CodingAgentQuota> {
    let ts = normalize_now_ms(now_ms);
    let targets: Vec<AgentType> = match only_agent {
        Some(agent) if agent_supports_quota(agent) => vec![agent.clone()],
        Some(_) => return BTreeMap::new(),
        None => QUOTA_CAPABLE_AGENTS.to_vec(),
    };

    let mut handles = Vec::with_capacity(targets.len());
    for agent in targets {
        let bin = resolve_quota_binary(&agent, home_dir, path_env);
        let key = agent.as_str().to_string();
        handles.push((
            key,
            thread::spawn(move || {
                probe_agent_quota(&agent, bin.as_deref(), ts, DEFAULT_QUOTA_PROBE_TIMEOUT)
            }),
        ));
    }

    let mut map = BTreeMap::new();
    for (key, handle) in handles {
        if let Ok(Some(quota)) = handle.join() {
            map.insert(key, quota);
        }
    }
    map
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_NOW_MS: i64 = 1_797_918_300_000; // 2026-12-22T05:45:00Z

    #[test]
    fn parses_agy_usage_output_with_leading_noise_and_clamping() {
        let raw = concat!(
            "\u{1b}[32mwarning:\u{1b}[0m checking quota...\n",
            r#"{"status":"SUCCESS","command":{"name":"usage","data":{"description":"Shared limits","groups":[{"name":"Gemini Models","description":"All Gemini","buckets":[{"id":"gemini-weekly","name":"Weekly Limit Remaining","window":"weekly","remaining_fraction":1.2,"reset_time":"2026-12-26T23:36:46Z"},{"id":"gemini-5h","name":"Five Hour Limit Remaining","window":"5h","remaining_fraction":0.84,"reset_time":"bad-ts"}]}]}}}"#
        );

        let quota = parse_agy_usage_output(raw, TEST_NOW_MS).expect("parse agy usage");
        assert_eq!(quota.kind, QuotaKind::Quota);
        assert_eq!(quota.description.as_deref(), Some("Shared limits"));
        assert_eq!(quota.groups.len(), 1);
        let buckets = &quota.groups[0].buckets;
        assert_eq!(buckets.len(), 2);
        assert_eq!(buckets[0].remaining_fraction, 1.0);
        assert_eq!(buckets[0].window.as_deref(), Some("weekly"));
        assert_eq!(
            buckets[0].reset_time.as_deref(),
            Some("2026-12-26T23:36:46Z")
        );
        assert_eq!(buckets[1].remaining_fraction, 0.84);
        assert!(buckets[1].reset_time.is_none());
    }

    #[test]
    fn agy_usage_rejects_non_success_status() {
        let raw = r#"{"status":"ERROR","error":"not signed in"}"#;
        let err = parse_agy_usage_output(raw, TEST_NOW_MS).expect_err("should fail");
        assert!(err.contains("not signed in"));
    }

    #[test]
    fn parses_opencode_stats_output() {
        let raw = r#"
some warning
{
  "sessions": 25,
  "prompts": 73,
  "steps": 2203,
  "cost": 1.25,
  "tokens": {
    "input": 7049638,
    "output": 658413,
    "reasoning": 975935,
    "cache": { "read": 176432430, "write": 0 }
  }
}"#;

        let quota = parse_opencode_stats_output(raw, 30, TEST_NOW_MS).expect("parse opencode");
        assert_eq!(quota.kind, QuotaKind::UsageStats);
        let stats = quota.usage_stats.expect("usage stats");
        assert_eq!(stats.period_days, 30);
        assert_eq!(stats.sessions, 25);
        assert_eq!(stats.prompts, 73);
        assert_eq!(stats.steps, 2203);
        assert_eq!(stats.input_tokens, 7_049_638);
        assert_eq!(stats.output_tokens, 658_413);
        assert_eq!(stats.reasoning_tokens, 975_935);
        assert_eq!(stats.cache_read_tokens, 176_432_430);
        assert!((stats.cost_usd - 1.25).abs() < f64::EPSILON);
    }

    #[test]
    fn opencode_stats_rejects_missing_fields() {
        let raw = r#"{"message":"no data yet"}"#;
        let err = parse_opencode_stats_output(raw, 30, TEST_NOW_MS).expect_err("should fail");
        assert!(err.contains("no data yet"));
    }

    #[test]
    fn parses_cline_history_both_metadata_and_top_level_schemas() {
        let raw = r#"[
          {
            "updatedAt": "2026-12-20T10:00:00Z",
            "isSubagent": false,
            "metadata": {
              "usage": { "inputTokens": 1000, "outputTokens": 200, "cacheReadTokens": 50 },
              "totalCost": 0.42
            }
          },
          {
            "updatedAt": "2026-12-21T10:00:00Z",
            "isSubagent": false,
            "totalCost": 0.08,
            "usage": { "inputTokens": 500, "outputTokens": 100, "cacheReadTokens": 25 }
          },
          {
            "updatedAt": "2026-12-21T10:00:00Z",
            "isSubagent": true,
            "usage": { "inputTokens": 9999, "outputTokens": 9999, "cacheReadTokens": 0 }
          },
          {
            "updatedAt": "2026-10-01T10:00:00Z",
            "isSubagent": false,
            "usage": { "inputTokens": 8888, "outputTokens": 8888, "cacheReadTokens": 0 }
          }
        ]"#;

        let quota = parse_cline_history_usage_output(raw, TEST_NOW_MS).expect("parse cline");
        assert_eq!(quota.kind, QuotaKind::UsageStats);
        let stats = quota.usage_stats.expect("stats");
        assert_eq!(stats.period_days, 30);
        assert_eq!(stats.sessions, 2);
        assert_eq!(stats.input_tokens, 1500);
        assert_eq!(stats.output_tokens, 300);
        assert_eq!(stats.cache_read_tokens, 75);
        assert!((stats.cost_usd - 0.50).abs() < 1e-9);
    }

    #[test]
    fn parses_codex_rate_limits_json_rpc_envelope() {
        let raw = r#"{"jsonrpc":"2.0","id":2,"result":{"rateLimitsByLimitId":{"other":{"limitId":"other","limitName":"Spark","primary":{"usedPercent":50,"windowDurationMins":300,"resetsAt":1797920000}},"codex":{"limitId":"codex","planType":"pro","primary":{"usedPercent":25,"windowDurationMins":300,"resetsAt":1797920000},"secondary":{"usedPercent":90,"windowDurationMins":10080,"resetsAt":1798000000}}}}}"#;

        let quota = parse_codex_rate_limits_response(raw, TEST_NOW_MS).expect("parse codex");
        assert_eq!(quota.kind, QuotaKind::Quota);
        assert_eq!(quota.groups.len(), 2);
        // "codex" sorts first.
        assert_eq!(quota.groups[0].name, "Codex (Pro)");
        assert_eq!(quota.groups[0].buckets.len(), 2);
        assert_eq!(quota.groups[0].buckets[0].window.as_deref(), Some("5h"));
        assert!((quota.groups[0].buckets[0].remaining_fraction - 0.75).abs() < 1e-9);
        assert_eq!(quota.groups[0].buckets[1].window.as_deref(), Some("weekly"));
        assert!((quota.groups[0].buckets[1].remaining_fraction - 0.10).abs() < 1e-9);
        assert_eq!(quota.groups[1].name, "Spark");
        assert!(quota.groups[0].buckets[0].reset_time.is_some());
    }

    #[test]
    fn codex_rpc_error_is_reported() {
        let raw = r#"{"jsonrpc":"2.0","id":2,"error":{"code":-32000,"message":"auth required"}}"#;
        let err = parse_codex_rate_limits_response(raw, TEST_NOW_MS).expect_err("should fail");
        assert!(err.contains("auth required"));
    }

    #[test]
    fn formatting_helpers_match_expected_outputs() {
        assert_eq!(format_quota_percent(0.844), "84%");
        assert_eq!(format_quota_percent(-0.2), "0%");
        assert_eq!(format_quota_percent(1.5), "100%");
        assert_eq!(quota_severity(0.8), QuotaSeverity::Good);
        assert_eq!(quota_severity(0.35), QuotaSeverity::Warning);
        assert_eq!(quota_severity(0.1), QuotaSeverity::Critical);
        assert_eq!(format_compact_tokens(950), "950");
        assert_eq!(format_compact_tokens(12_340), "12.3K");
        assert_eq!(format_compact_tokens(8_700_000), "8.7M");
        assert_eq!(
            format_reset_time_relative("2026-12-22T08:35:00Z", TEST_NOW_MS).as_deref(),
            Some("2h 50m")
        );
        assert_eq!(
            format_reset_time_relative("2026-12-22T05:00:00Z", TEST_NOW_MS).as_deref(),
            Some("refreshed")
        );
        assert_eq!(unix_secs_to_rfc3339(0), "1970-01-01T00:00:00Z");
        assert_eq!(unix_secs_to_rfc3339(1_797_918_300), "2026-12-22T05:45:00Z");
    }

    #[test]
    fn agent_supports_quota_matches_four_agents() {
        assert!(agent_supports_quota(&AgentType::Antigravity));
        assert!(agent_supports_quota(&AgentType::OpenCode));
        assert!(agent_supports_quota(&AgentType::Codex));
        assert!(agent_supports_quota(&AgentType::Cline));
        assert!(!agent_supports_quota(&AgentType::Cursor));
        assert!(!agent_supports_quota(&AgentType::Devin));
    }

    #[test]
    fn cline_history_session_usage_parses_legacy_and_top_level_and_skips_invalid() {
        use crate::context_usage::ContextUsageSource;

        let raw = r#"[
            {
                "id": "cline-1",
                "model": "claude-sonnet-4",
                "updatedAt": "2026-12-22T05:00:00Z",
                "metadata": {
                    "usage": {
                        "inputTokens": 1200,
                        "outputTokens": 300,
                        "cacheReadTokens": 400
                    }
                }
            },
            {
                "id": "cline-2",
                "updatedAt": "2026-12-22T05:10:00Z",
                "usage": {
                    "inputTokens": 500,
                    "outputTokens": 100,
                    "cacheReadTokens": 0
                }
            },
            {
                "id": "cline-sub",
                "isSubagent": true,
                "updatedAt": "2026-12-22T05:15:00Z",
                "usage": { "inputTokens": 999, "outputTokens": 999 }
            },
            {
                "id": "",
                "updatedAt": "2026-12-22T05:20:00Z",
                "usage": { "inputTokens": 100, "outputTokens": 100 }
            },
            {
                "id": "cline-no-usage",
                "updatedAt": "2026-12-22T05:25:00Z"
            }
        ]"#;

        let map = parse_cline_history_session_usage(raw, TEST_NOW_MS).expect("should parse");
        assert_eq!(map.len(), 2);

        let u1 = map.get("cline-1").expect("cline-1 present");
        assert_eq!(u1.source, ContextUsageSource::Exact);
        assert_eq!(u1.input_tokens, 1200);
        assert_eq!(u1.output_tokens, 300);
        assert_eq!(u1.cache_read_tokens, 400);
        assert_eq!(u1.total_tokens, 1500);
        assert_eq!(u1.model.as_deref(), Some("claude-sonnet-4"));
        assert_eq!(u1.context_window_limit, Some(200_000));

        let u2 = map.get("cline-2").expect("cline-2 present");
        assert_eq!(u2.source, ContextUsageSource::Exact);
        assert_eq!(u2.input_tokens, 500);
        assert_eq!(u2.output_tokens, 100);
        assert_eq!(u2.total_tokens, 600);
        assert_eq!(u2.model, None);
        assert_eq!(u2.context_window_limit, None);

        assert!(
            parse_cline_history_session_usage("null", TEST_NOW_MS)
                .unwrap()
                .is_empty()
        );
    }
}
