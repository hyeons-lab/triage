//! Real-time agent activity events and per-session telemetry types.

use serde::{Deserialize, Serialize};

use crate::agent::AgentKind;
use crate::session::SessionId;

/// Discrete event kinds emitted on the agent observability stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentActivityKind {
    ToolUse,
    ToolResult,
    ApprovalRequested,
    ApprovalDecided,
    PromptSubmitted,
    SubagentStarted,
    SubagentStopped,
    TurnCompleted,
    AgentAttached,
    AgentDetached,
    Notification,
}

impl AgentActivityKind {
    /// Stable snake_case wire representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            AgentActivityKind::ToolUse => "tool_use",
            AgentActivityKind::ToolResult => "tool_result",
            AgentActivityKind::ApprovalRequested => "approval_requested",
            AgentActivityKind::ApprovalDecided => "approval_decided",
            AgentActivityKind::PromptSubmitted => "prompt_submitted",
            AgentActivityKind::SubagentStarted => "subagent_started",
            AgentActivityKind::SubagentStopped => "subagent_stopped",
            AgentActivityKind::TurnCompleted => "turn_completed",
            AgentActivityKind::AgentAttached => "agent_attached",
            AgentActivityKind::AgentDetached => "agent_detached",
            AgentActivityKind::Notification => "notification",
        }
    }

    /// Parses a snake_case activity kind string.
    pub fn parse_str(value: &str) -> Option<Self> {
        match value {
            "tool_use" => Some(AgentActivityKind::ToolUse),
            "tool_result" => Some(AgentActivityKind::ToolResult),
            "approval_requested" => Some(AgentActivityKind::ApprovalRequested),
            "approval_decided" => Some(AgentActivityKind::ApprovalDecided),
            "prompt_submitted" => Some(AgentActivityKind::PromptSubmitted),
            "subagent_started" => Some(AgentActivityKind::SubagentStarted),
            "subagent_stopped" => Some(AgentActivityKind::SubagentStopped),
            "turn_completed" => Some(AgentActivityKind::TurnCompleted),
            "agent_attached" => Some(AgentActivityKind::AgentAttached),
            "agent_detached" => Some(AgentActivityKind::AgentDetached),
            "notification" => Some(AgentActivityKind::Notification),
            _ => None,
        }
    }
}

/// High-level live work state for an agent occupying a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentWorkState {
    #[default]
    Idle,
    Thinking,
    RunningTool,
    WaitingApproval,
    Completed,
}

impl AgentWorkState {
    /// Stable snake_case wire representation.
    pub fn as_str(&self) -> &'static str {
        match self {
            AgentWorkState::Idle => "idle",
            AgentWorkState::Thinking => "thinking",
            AgentWorkState::RunningTool => "running_tool",
            AgentWorkState::WaitingApproval => "waiting_approval",
            AgentWorkState::Completed => "completed",
        }
    }

    /// Parses a snake_case work state string.
    pub fn parse_str(value: &str) -> Option<Self> {
        match value {
            "idle" => Some(AgentWorkState::Idle),
            "thinking" => Some(AgentWorkState::Thinking),
            "running_tool" => Some(AgentWorkState::RunningTool),
            "waiting_approval" => Some(AgentWorkState::WaitingApproval),
            "completed" => Some(AgentWorkState::Completed),
            _ => None,
        }
    }
}

/// One real-time activity event emitted by a hook, judge verdict, tracker, or transcript tailer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentActivityEvent {
    pub id: u64,
    pub timestamp_ms: u64,
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<AgentKind>,
    pub kind: AgentActivityKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub decision: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_name: Option<String>,
}

/// Live per-session agent work state, token totals, context usage, and estimated cost.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionAgentTelemetry {
    pub session_id: SessionId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<AgentKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub work_state: AgentWorkState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_tool: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub active_subagents: Vec<String>,
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_tokens: u64,
    #[serde(default)]
    pub cache_creation_tokens: u64,
    #[serde(default)]
    pub context_used_tokens: u64,
    #[serde(default)]
    pub context_window_tokens: u64,
    #[serde(default)]
    pub estimated_cost_usd_micros: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_approval_reason: Option<String>,
    #[serde(default)]
    pub last_event_ms: u64,
}

impl SessionAgentTelemetry {
    /// Creates an initial idle telemetry record for `session_id`.
    pub fn new(session_id: SessionId, agent_kind: Option<AgentKind>, now_ms: u64) -> Self {
        Self {
            session_id,
            agent_kind,
            model: None,
            work_state: AgentWorkState::Idle,
            current_tool: None,
            active_subagents: Vec::new(),
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            context_used_tokens: 0,
            context_window_tokens: 0,
            estimated_cost_usd_micros: 0,
            pending_approval_reason: None,
            last_event_ms: now_ms,
        }
    }
}

/// Non-blocking lifecycle hook payload reported by `triage-hook` to `triaged`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentHookEventReport {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub hook_event: String,
    pub agent_format: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_line: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub transcript_path: Option<String>,
}

/// Query parameters for listing buffered recent agent activity events.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ListAgentActivityRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_id: Option<u64>,
}

/// Strips ANSI escape sequences and ASCII control characters, normalizes whitespace
/// to single spaces, and truncates safely on a UTF-8 char boundary to at most `max_bytes`.
pub fn sanitize_activity_text(input: &str, max_bytes: usize) -> String {
    let stripped = strip_ansi_escapes(input);
    let mut normalized = String::with_capacity(stripped.len().min(max_bytes));
    let mut last_was_space = true;
    for ch in stripped.chars() {
        if ch.is_control() || ch.is_whitespace() {
            if !last_was_space {
                normalized.push(' ');
                last_was_space = true;
            }
        } else {
            normalized.push(ch);
            last_was_space = false;
        }
    }
    let trimmed = normalized.trim();
    if trimmed.len() <= max_bytes {
        return trimmed.to_string();
    }
    if max_bytes == 0 {
        return String::new();
    }
    if max_bytes <= 3 {
        let mut end = max_bytes;
        while end > 0 && !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        return trimmed[..end].to_string();
    }
    let target = max_bytes - 3;
    let mut end = target;
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = trimmed[..end].trim_end().to_string();
    out.push_str("...");
    out
}

fn strip_ansi_escapes(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\x1b' {
            out.push(ch);
            continue;
        }
        match chars.peek().copied() {
            Some('[') => {
                chars.next();
                // CSI sequence: parameter/intermediate bytes followed by 0x40..=0x7E terminator.
                for next in chars.by_ref() {
                    if ('@'..='~').contains(&next) {
                        break;
                    }
                }
            }
            Some(']') => {
                chars.next();
                // OSC sequence terminated by BEL (\x07) or ST (\x1b\\).
                while let Some(next) = chars.next() {
                    if next == '\x07' {
                        break;
                    }
                    if next == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            Some(_) => {
                chars.next();
            }
            None => {}
        }
    }
    out
}

#[derive(Debug, Clone, Copy)]
struct ModelPricing {
    context_window: u64,
    input_micros_per_mtok: u64,
    output_micros_per_mtok: u64,
    cache_read_micros_per_mtok: u64,
    cache_creation_micros_per_mtok: u64,
}

fn lookup_model_pricing(model: Option<&str>) -> ModelPricing {
    let lower = model.unwrap_or("").trim().to_ascii_lowercase();
    if lower.is_empty() {
        return ModelPricing {
            context_window: 200_000,
            input_micros_per_mtok: 3_000_000,
            output_micros_per_mtok: 15_000_000,
            cache_read_micros_per_mtok: 300_000,
            cache_creation_micros_per_mtok: 3_750_000,
        };
    }
    if lower.contains("opus") {
        let context = if lower.contains("1m") {
            1_000_000
        } else {
            200_000
        };
        if lower.contains("4-5")
            || lower.contains("4.5")
            || lower.contains("4-6")
            || lower.contains("4.6")
        {
            return ModelPricing {
                context_window: context,
                input_micros_per_mtok: 5_000_000,
                output_micros_per_mtok: 25_000_000,
                cache_read_micros_per_mtok: 500_000,
                cache_creation_micros_per_mtok: 6_250_000,
            };
        }
        return ModelPricing {
            context_window: context,
            input_micros_per_mtok: 15_000_000,
            output_micros_per_mtok: 75_000_000,
            cache_read_micros_per_mtok: 1_500_000,
            cache_creation_micros_per_mtok: 18_750_000,
        };
    }
    if lower.contains("sonnet") {
        let context = if lower.contains("1m") {
            1_000_000
        } else {
            200_000
        };
        return ModelPricing {
            context_window: context,
            input_micros_per_mtok: 3_000_000,
            output_micros_per_mtok: 15_000_000,
            cache_read_micros_per_mtok: 300_000,
            cache_creation_micros_per_mtok: 3_750_000,
        };
    }
    if lower.contains("haiku") {
        return ModelPricing {
            context_window: 200_000,
            input_micros_per_mtok: 1_000_000,
            output_micros_per_mtok: 5_000_000,
            cache_read_micros_per_mtok: 100_000,
            cache_creation_micros_per_mtok: 1_250_000,
        };
    }
    if lower.contains("gemini") || lower.contains("hydrogen") || lower.contains("antigravity") {
        if lower.contains("flash-lite") || lower.contains("lite") {
            return ModelPricing {
                context_window: 1_048_576,
                input_micros_per_mtok: 100_000,
                output_micros_per_mtok: 400_000,
                cache_read_micros_per_mtok: 25_000,
                cache_creation_micros_per_mtok: 100_000,
            };
        }
        if lower.contains("flash") {
            return ModelPricing {
                context_window: 1_048_576,
                input_micros_per_mtok: 300_000,
                output_micros_per_mtok: 2_500_000,
                cache_read_micros_per_mtok: 75_000,
                cache_creation_micros_per_mtok: 300_000,
            };
        }
        return ModelPricing {
            context_window: 1_048_576,
            input_micros_per_mtok: 1_250_000,
            output_micros_per_mtok: 10_000_000,
            cache_read_micros_per_mtok: 312_500,
            cache_creation_micros_per_mtok: 1_250_000,
        };
    }
    if lower.contains("gpt-5") || lower.contains("codex") {
        return ModelPricing {
            context_window: 272_000,
            input_micros_per_mtok: 1_500_000,
            output_micros_per_mtok: 10_000_000,
            cache_read_micros_per_mtok: 150_000,
            cache_creation_micros_per_mtok: 1_500_000,
        };
    }
    if lower.contains("o3") || lower.contains("o4") || lower.contains("gpt-4o") {
        return ModelPricing {
            context_window: 200_000,
            input_micros_per_mtok: 2_500_000,
            output_micros_per_mtok: 10_000_000,
            cache_read_micros_per_mtok: 625_000,
            cache_creation_micros_per_mtok: 2_500_000,
        };
    }
    ModelPricing {
        context_window: 200_000,
        input_micros_per_mtok: 3_000_000,
        output_micros_per_mtok: 15_000_000,
        cache_read_micros_per_mtok: 300_000,
        cache_creation_micros_per_mtok: 3_750_000,
    }
}

/// Estimates the default model context window size and cumulative API cost in USD micros.
pub fn estimate_model_context_and_cost_micros(
    model: Option<&str>,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
) -> (u64, u64) {
    let pricing = lookup_model_pricing(model);
    let total_scaled: u128 = (input_tokens as u128)
        .saturating_mul(pricing.input_micros_per_mtok as u128)
        .saturating_add(
            (output_tokens as u128).saturating_mul(pricing.output_micros_per_mtok as u128),
        )
        .saturating_add(
            (cache_read_tokens as u128).saturating_mul(pricing.cache_read_micros_per_mtok as u128),
        )
        .saturating_add(
            (cache_creation_tokens as u128)
                .saturating_mul(pricing.cache_creation_micros_per_mtok as u128),
        );
    let cost_micros = (total_scaled / 1_000_000).min(u64::MAX as u128) as u64;
    (pricing.context_window, cost_micros)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_kind_round_trip() {
        let all = [
            AgentActivityKind::ToolUse,
            AgentActivityKind::ToolResult,
            AgentActivityKind::ApprovalRequested,
            AgentActivityKind::ApprovalDecided,
            AgentActivityKind::PromptSubmitted,
            AgentActivityKind::SubagentStarted,
            AgentActivityKind::SubagentStopped,
            AgentActivityKind::TurnCompleted,
            AgentActivityKind::AgentAttached,
            AgentActivityKind::AgentDetached,
            AgentActivityKind::Notification,
        ];
        for kind in all {
            assert_eq!(AgentActivityKind::parse_str(kind.as_str()), Some(kind));
        }
        assert_eq!(AgentActivityKind::parse_str("unknown"), None);
    }

    #[test]
    fn work_state_round_trip() {
        let all = [
            AgentWorkState::Idle,
            AgentWorkState::Thinking,
            AgentWorkState::RunningTool,
            AgentWorkState::WaitingApproval,
            AgentWorkState::Completed,
        ];
        for state in all {
            assert_eq!(AgentWorkState::parse_str(state.as_str()), Some(state));
        }
        assert_eq!(AgentWorkState::parse_str("bogus"), None);
    }

    #[test]
    fn sanitize_strips_ansi_control_and_truncates_utf8() {
        let raw = "\x1b[31mhello\x1b[0m\n\tworld\x07  😀😁😂";
        let full = sanitize_activity_text(raw, 128);
        assert_eq!(full, "hello world 😀😁😂");

        let short = sanitize_activity_text("abcdefg", 6);
        assert_eq!(short, "abc...");
        assert!(short.len() <= 6);

        let utf8_safe = sanitize_activity_text("😀😁😂", 9);
        assert!(utf8_safe.len() <= 9);
        assert!(utf8_safe.is_char_boundary(utf8_safe.len()));
    }

    #[test]
    fn estimate_model_cost_matches_per_mtok_rates() {
        // 1M input + 1M output at Sonnet ($3 / $15) => $18.00 = 18_000_000 micros.
        let (ctx, cost) = estimate_model_context_and_cost_micros(
            Some("claude-sonnet-4-5"),
            1_000_000,
            1_000_000,
            0,
            0,
        );
        assert_eq!(ctx, 200_000);
        assert_eq!(cost, 18_000_000);

        // Gemini Pro defaults to 1M context window.
        let (gem_ctx, gem_cost) = estimate_model_context_and_cost_micros(
            Some("gemini-2.5-pro"),
            1_000_000,
            0,
            1_000_000,
            0,
        );
        assert_eq!(gem_ctx, 1_048_576);
        assert_eq!(gem_cost, 1_562_500);
    }
}
