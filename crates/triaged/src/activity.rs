//! Real-time agent activity ring buffer, per-session telemetry state, and incremental JSONL tailer.

use std::collections::{HashMap, VecDeque};
use std::io::{Read, Seek, SeekFrom};
use std::path::PathBuf;

use serde_json::Value;
use triage_core::activity::{
    AgentActivityEvent, AgentActivityKind, AgentHookEventReport, AgentWorkState,
    ListAgentActivityRequest, SessionAgentTelemetry, estimate_model_context_and_cost_micros,
    sanitize_activity_text,
};
use triage_core::agent::{AgentAttachment, AgentKind};
use triage_core::judge::{JudgeDecision, JudgeRequest, JudgeVerdict};
use triage_core::session::SessionId;

pub const MAX_ACTIVITY_EVENTS: usize = 500;
const MAX_POLL_BYTES_PER_SESSION: usize = 512 * 1024;
const MAX_INITIAL_CATCHUP_BYTES: u64 = 16 * 1024 * 1024;
const INITIAL_BACKFILL_EVENTS: usize = 10;
const DEDUP_WINDOW_MS: u64 = 2_000;
const MAX_PENDING_FRAGMENT_BYTES: usize = 1024 * 1024;

#[derive(Debug, Default)]
pub struct ActivityHub {
    next_id: u64,
    events: VecDeque<AgentActivityEvent>,
    telemetry: HashMap<SessionId, SessionAgentTelemetry>,
    tailers: HashMap<SessionId, TranscriptTailer>,
    transcript_targets: HashMap<SessionId, (AgentKind, PathBuf)>,
}

#[derive(Debug)]
struct TranscriptTailer {
    path: PathBuf,
    byte_offset: u64,
    pending_fragment: String,
    initialized: bool,
    model: Option<String>,
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    context_used_tokens: u64,
    context_window_override: Option<u64>,
    last_tool_sig: Option<(String, u64)>,
}

impl TranscriptTailer {
    fn new(path: PathBuf) -> Self {
        Self {
            path,
            byte_offset: 0,
            pending_fragment: String::new(),
            initialized: false,
            model: None,
            input_tokens: 0,
            output_tokens: 0,
            cache_read_tokens: 0,
            cache_creation_tokens: 0,
            context_used_tokens: 0,
            context_window_override: None,
            last_tool_sig: None,
        }
    }

    fn reset_for_truncation(&mut self) {
        self.byte_offset = 0;
        self.pending_fragment.clear();
        self.input_tokens = 0;
        self.output_tokens = 0;
        self.cache_read_tokens = 0;
        self.cache_creation_tokens = 0;
        self.context_used_tokens = 0;
        self.context_window_override = None;
    }

    fn read_new_lines(&mut self) -> (bool, Vec<String>) {
        let was_initial = !self.initialized;
        let Ok(meta) = std::fs::metadata(&self.path) else {
            return (was_initial, Vec::new());
        };
        let len = meta.len();
        if len < self.byte_offset {
            self.reset_for_truncation();
        }
        if len == self.byte_offset {
            self.initialized = true;
            return (was_initial, Vec::new());
        }
        let mut skipped_leading_partial = false;
        if was_initial && self.byte_offset == 0 && len > MAX_INITIAL_CATCHUP_BYTES {
            self.byte_offset = len - MAX_INITIAL_CATCHUP_BYTES;
            skipped_leading_partial = true;
        }
        let Ok(mut file) = std::fs::File::open(&self.path) else {
            return (was_initial, Vec::new());
        };
        if file.seek(SeekFrom::Start(self.byte_offset)).is_err() {
            return (was_initial, Vec::new());
        }
        let remaining = len - self.byte_offset;
        let max_chunk = if was_initial {
            MAX_INITIAL_CATCHUP_BYTES
        } else {
            MAX_POLL_BYTES_PER_SESSION as u64
        };
        let to_read = remaining.min(max_chunk) as usize;
        let mut buf = vec![0u8; to_read];
        let mut read_total = 0;
        while read_total < to_read {
            match file.read(&mut buf[read_total..]) {
                Ok(0) => break,
                Ok(n) => read_total += n,
                Err(_) => break,
            }
        }
        if read_total == 0 {
            self.initialized = true;
            return (was_initial, Vec::new());
        }
        self.byte_offset += read_total as u64;
        if self.byte_offset >= len {
            self.initialized = true;
        }
        let raw_chunk = String::from_utf8_lossy(&buf[..read_total]);
        let chunk: std::borrow::Cow<'_, str> = if skipped_leading_partial {
            match raw_chunk.find('\n') {
                Some(nl) => std::borrow::Cow::Borrowed(&raw_chunk[nl + 1..]),
                None => std::borrow::Cow::Borrowed(""),
            }
        } else {
            raw_chunk
        };
        let combined = if self.pending_fragment.is_empty() {
            chunk.into_owned()
        } else {
            let mut s = std::mem::take(&mut self.pending_fragment);
            s.push_str(&chunk);
            s
        };
        let ends_with_newline = combined.ends_with('\n');
        let mut lines: Vec<String> = combined
            .split('\n')
            .map(|l| l.trim_end_matches('\r').to_string())
            .collect();
        if !ends_with_newline {
            if let Some(tail) = lines.pop()
                && tail.len() <= MAX_PENDING_FRAGMENT_BYTES
            {
                self.pending_fragment = tail;
            }
        } else if lines.last().is_some_and(String::is_empty) {
            lines.pop();
        }
        lines.retain(|l| !l.trim().is_empty());
        (was_initial, lines)
    }
}

struct ParsedLine {
    model: Option<String>,
    usage_delta: Option<(u64, u64, u64, u64)>,
    usage_totals: Option<(u64, u64, u64, u64)>,
    context_used: Option<u64>,
    context_window_override: Option<u64>,
    events: Vec<PendingParsedEvent>,
}

struct PendingParsedEvent {
    kind: AgentActivityKind,
    tool_name: Option<String>,
    summary: String,
    detail: Option<String>,
    subagent_name: Option<String>,
}

impl ActivityHub {
    pub fn list_events(&self, req: &ListAgentActivityRequest) -> Vec<AgentActivityEvent> {
        let limit = req.limit.unwrap_or(200).clamp(1, MAX_ACTIVITY_EVENTS);
        let after_id = req.after_id.unwrap_or(0);
        let mut selected: Vec<AgentActivityEvent> = self
            .events
            .iter()
            .rev()
            .filter(|ev| ev.id > after_id)
            .filter(|ev| {
                req.session_id
                    .as_ref()
                    .is_none_or(|sid| &ev.session_id == sid)
            })
            .take(limit)
            .cloned()
            .collect();
        selected.reverse();
        selected
    }

    pub fn list_telemetry(&self) -> Vec<SessionAgentTelemetry> {
        let mut items: Vec<SessionAgentTelemetry> = self.telemetry.values().cloned().collect();
        items.sort_by(|a, b| {
            b.last_event_ms
                .cmp(&a.last_event_ms)
                .then_with(|| a.session_id.as_str().cmp(b.session_id.as_str()))
        });
        items
    }

    pub fn push_event(&mut self, mut event: AgentActivityEvent) -> AgentActivityEvent {
        self.next_id = self.next_id.saturating_add(1).max(1);
        event.id = self.next_id;
        if self.events.len() >= MAX_ACTIVITY_EVENTS {
            self.events.pop_front();
        }
        self.events.push_back(event.clone());
        event
    }

    fn telemetry_entry_mut(
        &mut self,
        session_id: &SessionId,
        agent_kind: Option<AgentKind>,
        now_ms: u64,
    ) -> &mut SessionAgentTelemetry {
        let entry = self
            .telemetry
            .entry(session_id.clone())
            .or_insert_with(|| SessionAgentTelemetry::new(session_id.clone(), agent_kind, now_ms));
        if entry.agent_kind.is_none() && agent_kind.is_some() {
            entry.agent_kind = agent_kind;
        }
        entry.last_event_ms = entry.last_event_ms.max(now_ms);
        entry
    }

    pub fn record_judge_verdict(
        &mut self,
        session_id: SessionId,
        agent_kind: Option<AgentKind>,
        req: &JudgeRequest,
        verdict: &JudgeVerdict,
        now_ms: u64,
    ) -> (AgentActivityEvent, SessionAgentTelemetry) {
        let tool = sanitize_activity_text(&req.tool_name, 64);
        let cmd_or_path = req
            .command_line
            .as_deref()
            .or(req.path.as_deref())
            .map(|s| sanitize_activity_text(s, 140))
            .filter(|s| !s.is_empty());
        let is_blocking_ask = verdict.is_blocking_ask();

        let (kind, summary, work_state, pending_reason, current_tool) = match verdict.decision {
            JudgeDecision::Ask if is_blocking_ask => (
                AgentActivityKind::ApprovalRequested,
                match &cmd_or_path {
                    Some(arg) => format!("Approval needed for {tool}: {arg}"),
                    None => format!("Approval needed for {tool}"),
                },
                AgentWorkState::WaitingApproval,
                Some(sanitize_activity_text(&verdict.reason, 160)),
                Some(tool.clone()),
            ),
            JudgeDecision::Deny => (
                AgentActivityKind::ApprovalDecided,
                match &cmd_or_path {
                    Some(arg) => format!("Blocked {tool}: {arg}"),
                    None => format!("Blocked {tool}"),
                },
                AgentWorkState::Thinking,
                None,
                None,
            ),
            JudgeDecision::Allow | JudgeDecision::Ask => (
                AgentActivityKind::ToolUse,
                match &cmd_or_path {
                    Some(arg) => format!("{tool}: {arg}"),
                    None => tool.clone(),
                },
                AgentWorkState::RunningTool,
                None,
                Some(tool.clone()),
            ),
        };

        if let Some(tailer) = self.tailers.get_mut(&session_id) {
            tailer.last_tool_sig = Some((tool.clone(), now_ms));
        }

        let telemetry_out = {
            let entry = self.telemetry_entry_mut(&session_id, agent_kind, now_ms);
            entry.work_state = work_state;
            entry.current_tool = current_tool;
            entry.pending_approval_reason = pending_reason;
            recompute_telemetry_costs(entry, None);
            entry.clone()
        };

        let event = self.push_event(AgentActivityEvent {
            id: 0,
            timestamp_ms: now_ms,
            session_id,
            agent_kind: telemetry_out.agent_kind,
            kind,
            tool_name: Some(tool),
            summary,
            detail: Some(sanitize_activity_text(&verdict.reason, 180)).filter(|s| !s.is_empty()),
            decision: Some(verdict.decision.to_string()),
            subagent_name: None,
        });
        (event, telemetry_out)
    }

    pub fn record_approval_cleared(
        &mut self,
        session_id: &SessionId,
        now_ms: u64,
    ) -> Option<(AgentActivityEvent, SessionAgentTelemetry)> {
        let entry = self.telemetry.get_mut(session_id)?;
        if entry.work_state != AgentWorkState::WaitingApproval
            && entry.pending_approval_reason.is_none()
        {
            return None;
        }
        entry.work_state = AgentWorkState::Thinking;
        entry.pending_approval_reason = None;
        entry.last_event_ms = entry.last_event_ms.max(now_ms);
        let agent_kind = entry.agent_kind;
        let tool_name = entry.current_tool.clone();
        let telemetry_out = entry.clone();
        let event = self.push_event(AgentActivityEvent {
            id: 0,
            timestamp_ms: now_ms,
            session_id: session_id.clone(),
            agent_kind,
            kind: AgentActivityKind::ApprovalDecided,
            tool_name,
            summary: "User responded in terminal".to_string(),
            detail: None,
            decision: Some("responded".to_string()),
            subagent_name: None,
        });
        Some((event, telemetry_out))
    }

    pub fn record_hook_event(
        &mut self,
        session_id: SessionId,
        session_agent_kind: Option<AgentKind>,
        report: &AgentHookEventReport,
        now_ms: u64,
    ) -> Option<(AgentActivityEvent, SessionAgentTelemetry)> {
        let hook = report.hook_event.trim().to_ascii_lowercase();
        let inferred_kind =
            session_agent_kind.or_else(|| AgentKind::parse_str(&report.agent_format));
        let tool = report
            .tool_name
            .as_deref()
            .map(|s| sanitize_activity_text(s, 64))
            .filter(|s| !s.is_empty());
        let subagent = report
            .subagent_name
            .as_deref()
            .map(|s| sanitize_activity_text(s, 64))
            .filter(|s| !s.is_empty());
        let arg = report
            .command_line
            .as_deref()
            .or(report.path.as_deref())
            .map(|s| sanitize_activity_text(s, 140))
            .filter(|s| !s.is_empty());
        let msg = report
            .message
            .as_deref()
            .map(|s| sanitize_activity_text(s, 160))
            .filter(|s| !s.is_empty());

        let (kind, summary, detail) = match hook.as_str() {
            "posttooluse" | "post_tool_use" | "posttoolusefailure" | "post_tool_use_failure" => {
                let verb = if hook.contains("failure") {
                    "Failed"
                } else {
                    "Finished"
                };
                let name = tool.clone().unwrap_or_else(|| "tool".to_string());
                let sum = match &arg {
                    Some(a) => format!("{verb} {name}: {a}"),
                    None => format!("{verb} {name}"),
                };
                if let Some(tailer) = self.tailers.get_mut(&session_id) {
                    tailer.last_tool_sig = Some((name, now_ms));
                }
                let entry = self.telemetry_entry_mut(&session_id, inferred_kind, now_ms);
                entry.work_state = AgentWorkState::Thinking;
                entry.current_tool = None;
                entry.pending_approval_reason = None;
                (AgentActivityKind::ToolResult, sum, msg)
            }
            "userpromptsubmit" | "user_prompt_submit" => {
                let entry = self.telemetry_entry_mut(&session_id, inferred_kind, now_ms);
                entry.work_state = AgentWorkState::Thinking;
                entry.current_tool = None;
                entry.pending_approval_reason = None;
                let sum = msg
                    .clone()
                    .unwrap_or_else(|| "Prompt submitted".to_string());
                (AgentActivityKind::PromptSubmitted, sum, None)
            }
            "subagentstart" | "subagent_start" => {
                let name = subagent
                    .clone()
                    .or_else(|| msg.clone())
                    .unwrap_or_else(|| "subagent".to_string());
                let entry = self.telemetry_entry_mut(&session_id, inferred_kind, now_ms);
                if !entry.active_subagents.contains(&name) && entry.active_subagents.len() < 16 {
                    entry.active_subagents.push(name.clone());
                }
                entry.work_state = AgentWorkState::Thinking;
                (
                    AgentActivityKind::SubagentStarted,
                    format!("Spawned subagent {name}"),
                    msg,
                )
            }
            "subagentstop" | "subagent_stop" => {
                let name = subagent
                    .clone()
                    .or_else(|| msg.clone())
                    .unwrap_or_else(|| "subagent".to_string());
                let entry = self.telemetry_entry_mut(&session_id, inferred_kind, now_ms);
                if let Some(pos) = entry.active_subagents.iter().position(|n| n == &name) {
                    entry.active_subagents.remove(pos);
                } else {
                    entry.active_subagents.pop();
                }
                (
                    AgentActivityKind::SubagentStopped,
                    format!("Subagent finished {name}"),
                    msg,
                )
            }
            "stop" | "turn_completed" => {
                let entry = self.telemetry_entry_mut(&session_id, inferred_kind, now_ms);
                entry.work_state = AgentWorkState::Completed;
                entry.current_tool = None;
                entry.pending_approval_reason = None;
                (
                    AgentActivityKind::TurnCompleted,
                    msg.unwrap_or_else(|| "Turn completed".to_string()),
                    None,
                )
            }
            "notification" => {
                let sum = msg
                    .clone()
                    .unwrap_or_else(|| "Agent notification".to_string());
                let entry = self.telemetry_entry_mut(&session_id, inferred_kind, now_ms);
                recompute_telemetry_costs(entry, None);
                (AgentActivityKind::Notification, sum, arg)
            }
            _ => return None,
        };

        let telemetry_out = {
            let entry = self.telemetry_entry_mut(&session_id, inferred_kind, now_ms);
            recompute_telemetry_costs(entry, None);
            entry.clone()
        };
        let event = self.push_event(AgentActivityEvent {
            id: 0,
            timestamp_ms: now_ms,
            session_id,
            agent_kind: telemetry_out.agent_kind,
            kind,
            tool_name: tool,
            summary,
            detail,
            decision: None,
            subagent_name: subagent,
        });
        Some((event, telemetry_out))
    }

    pub fn on_agent_attachment_changed(
        &mut self,
        session_id: SessionId,
        agent: Option<&AgentAttachment>,
        now_ms: u64,
    ) -> Option<(AgentActivityEvent, SessionAgentTelemetry)> {
        match agent {
            Some(att) => {
                if let Some(path) = &att.transcript_path {
                    let reset = self
                        .tailers
                        .get(&session_id)
                        .is_none_or(|t| &t.path != path);
                    if reset {
                        self.tailers
                            .insert(session_id.clone(), TranscriptTailer::new(path.clone()));
                    }
                }
                let telemetry_out = {
                    let entry = self.telemetry_entry_mut(&session_id, Some(att.kind), now_ms);
                    entry.agent_kind = Some(att.kind);
                    if entry.work_state == AgentWorkState::Idle {
                        entry.work_state = AgentWorkState::Thinking;
                    }
                    recompute_telemetry_costs(entry, None);
                    entry.clone()
                };
                let summary = format!("{} session active", att.kind.primary_binary());
                let detail = att.conversation_id.clone();
                let event = self.push_event(AgentActivityEvent {
                    id: 0,
                    timestamp_ms: now_ms,
                    session_id,
                    agent_kind: Some(att.kind),
                    kind: AgentActivityKind::AgentAttached,
                    tool_name: None,
                    summary,
                    detail,
                    decision: None,
                    subagent_name: None,
                });
                Some((event, telemetry_out))
            }
            None => {
                self.tailers.remove(&session_id);
                let prev_kind = self.telemetry.get(&session_id).and_then(|t| t.agent_kind);
                let telemetry_out = {
                    let entry = self.telemetry_entry_mut(&session_id, None, now_ms);
                    entry.work_state = AgentWorkState::Idle;
                    entry.current_tool = None;
                    entry.active_subagents.clear();
                    entry.pending_approval_reason = None;
                    entry.clone()
                };
                let event = self.push_event(AgentActivityEvent {
                    id: 0,
                    timestamp_ms: now_ms,
                    session_id,
                    agent_kind: prev_kind,
                    kind: AgentActivityKind::AgentDetached,
                    tool_name: None,
                    summary: "Returned to shell".to_string(),
                    detail: None,
                    decision: None,
                    subagent_name: None,
                });
                Some((event, telemetry_out))
            }
        }
    }

    pub fn has_session_telemetry(&self, session_id: &SessionId) -> bool {
        self.telemetry.contains_key(session_id)
    }

    pub fn register_transcript_target(
        &mut self,
        session_id: SessionId,
        kind: AgentKind,
        path: PathBuf,
    ) -> bool {
        let changed = self
            .transcript_targets
            .get(&session_id)
            .is_none_or(|(k, p)| *k != kind || p != &path);
        if self.tailers.get(&session_id).is_none_or(|t| t.path != path) {
            self.tailers
                .insert(session_id.clone(), TranscriptTailer::new(path.clone()));
        }
        self.transcript_targets.insert(session_id, (kind, path));
        changed
    }

    pub fn registered_transcript_targets(&self) -> Vec<(SessionId, AgentKind, PathBuf)> {
        self.transcript_targets
            .iter()
            .map(|(sid, (kind, path))| (sid.clone(), *kind, path.clone()))
            .collect()
    }

    pub fn decay_stale_active_states(
        &mut self,
        now_ms: u64,
        stale_after_ms: u64,
    ) -> Vec<SessionAgentTelemetry> {
        let mut updated = Vec::new();
        for entry in self.telemetry.values_mut() {
            if matches!(
                entry.work_state,
                AgentWorkState::RunningTool | AgentWorkState::Thinking
            ) && now_ms.saturating_sub(entry.last_event_ms) >= stale_after_ms
            {
                entry.work_state = AgentWorkState::Idle;
                entry.current_tool = None;
                updated.push(entry.clone());
            }
        }
        updated
    }

    pub fn on_session_removed(&mut self, session_id: &SessionId) {
        self.tailers.remove(session_id);
        self.telemetry.remove(session_id);
        self.transcript_targets.remove(session_id);
    }

    pub fn poll_transcripts(
        &mut self,
        targets: &[(SessionId, AgentKind, PathBuf)],
        now_ms: u64,
    ) -> (Vec<AgentActivityEvent>, Vec<SessionAgentTelemetry>) {
        let mut emitted_events = Vec::new();
        let mut updated_telemetry = Vec::new();

        for (session_id, kind, path) in targets {
            let needs_insert = self.tailers.get(session_id).is_none_or(|t| &t.path != path);
            if needs_insert {
                self.tailers
                    .insert(session_id.clone(), TranscriptTailer::new(path.clone()));
            }
            let (was_initial, lines) = {
                let tailer = self.tailers.get_mut(session_id).expect("inserted above");
                tailer.read_new_lines()
            };
            if lines.is_empty() {
                continue;
            }

            let before_telemetry = self.telemetry.get(session_id).cloned();
            let mut pending_events: Vec<PendingParsedEvent> = Vec::new();
            let mut had_token_activity = false;

            {
                let tailer = self.tailers.get_mut(session_id).expect("tailer exists");
                for line in &lines {
                    let Some(parsed) = parse_transcript_line(*kind, line) else {
                        continue;
                    };
                    if let Some(model) = parsed.model {
                        tailer.model = Some(model);
                    }
                    if let Some((in_d, out_d, cr_d, cc_d)) = parsed.usage_delta {
                        tailer.input_tokens = tailer.input_tokens.saturating_add(in_d);
                        tailer.output_tokens = tailer.output_tokens.saturating_add(out_d);
                        tailer.cache_read_tokens = tailer.cache_read_tokens.saturating_add(cr_d);
                        tailer.cache_creation_tokens =
                            tailer.cache_creation_tokens.saturating_add(cc_d);
                        had_token_activity = true;
                    }
                    if let Some((in_t, out_t, cr_t, cc_t)) = parsed.usage_totals {
                        tailer.input_tokens = tailer.input_tokens.max(in_t);
                        tailer.output_tokens = tailer.output_tokens.max(out_t);
                        tailer.cache_read_tokens = tailer.cache_read_tokens.max(cr_t);
                        tailer.cache_creation_tokens = tailer.cache_creation_tokens.max(cc_t);
                        had_token_activity = true;
                    }
                    if let Some(ctx) = parsed.context_used
                        && ctx > 0
                    {
                        tailer.context_used_tokens = ctx;
                    }
                    if let Some(cw) = parsed.context_window_override
                        && cw > 0
                    {
                        tailer.context_window_override = Some(cw);
                    }
                    pending_events.extend(parsed.events);
                }
            }

            if was_initial && pending_events.len() > INITIAL_BACKFILL_EVENTS {
                let drop_count = pending_events.len() - INITIAL_BACKFILL_EVENTS;
                pending_events.drain(..drop_count);
            }

            let mut subagent_updates: Vec<(AgentActivityKind, Option<String>)> = Vec::new();
            let mut pushed_for_session = Vec::new();
            for item in pending_events {
                if item.kind == AgentActivityKind::ToolUse
                    && let Some(tool_name) = item.tool_name.as_deref()
                    && let Some(tailer) = self.tailers.get(session_id)
                    && let Some((prev_tool, prev_ms)) = &tailer.last_tool_sig
                    && prev_tool == tool_name
                    && now_ms.saturating_sub(*prev_ms) <= DEDUP_WINDOW_MS
                {
                    continue;
                }
                if item.kind == AgentActivityKind::ToolUse
                    && let Some(tool_name) = item.tool_name.clone()
                    && let Some(tailer) = self.tailers.get_mut(session_id)
                {
                    tailer.last_tool_sig = Some((tool_name, now_ms));
                }
                if matches!(
                    item.kind,
                    AgentActivityKind::SubagentStarted
                        | AgentActivityKind::ToolUse
                        | AgentActivityKind::TurnCompleted
                ) {
                    subagent_updates.push((item.kind, item.subagent_name.clone()));
                }
                let ev = self.push_event(AgentActivityEvent {
                    id: 0,
                    timestamp_ms: now_ms,
                    session_id: session_id.clone(),
                    agent_kind: Some(*kind),
                    kind: item.kind,
                    tool_name: item.tool_name,
                    summary: item.summary,
                    detail: item.detail,
                    decision: None,
                    subagent_name: item.subagent_name,
                });
                pushed_for_session.push(ev);
            }

            let tailer_snapshot = {
                let t = self.tailers.get(session_id).expect("tailer exists");
                (
                    t.model.clone(),
                    t.input_tokens,
                    t.output_tokens,
                    t.cache_read_tokens,
                    t.cache_creation_tokens,
                    t.context_used_tokens,
                    t.context_window_override,
                )
            };

            let last_ev_info = pushed_for_session
                .last()
                .map(|e| (e.kind, e.tool_name.clone(), e.summary.clone()));
            let entry = self.telemetry_entry_mut(session_id, Some(*kind), now_ms);
            if tailer_snapshot.0.is_some() {
                entry.model = tailer_snapshot.0;
            }
            entry.input_tokens = tailer_snapshot.1;
            entry.output_tokens = tailer_snapshot.2;
            entry.cache_read_tokens = tailer_snapshot.3;
            entry.cache_creation_tokens = tailer_snapshot.4;
            entry.context_used_tokens = tailer_snapshot.5;
            recompute_telemetry_costs(entry, tailer_snapshot.6);

            for (ev_kind, sub_opt) in subagent_updates {
                match ev_kind {
                    AgentActivityKind::TurnCompleted => {
                        entry.active_subagents.clear();
                    }
                    AgentActivityKind::SubagentStarted | AgentActivityKind::ToolUse => {
                        if let Some(sub) = sub_opt
                            && !entry.active_subagents.contains(&sub)
                            && entry.active_subagents.len() < 8
                        {
                            entry.active_subagents.push(sub);
                        }
                    }
                    _ => {}
                }
            }

            if entry.work_state != AgentWorkState::WaitingApproval {
                match last_ev_info {
                    Some((AgentActivityKind::TurnCompleted, _, _)) => {
                        entry.work_state = AgentWorkState::Completed;
                        entry.current_tool = None;
                    }
                    Some((AgentActivityKind::ToolUse, Some(t), _)) => {
                        entry.work_state = AgentWorkState::RunningTool;
                        entry.current_tool = Some(t);
                    }
                    Some((AgentActivityKind::SubagentStarted, tool, _)) => {
                        entry.work_state = AgentWorkState::RunningTool;
                        entry.current_tool = tool;
                    }
                    Some((AgentActivityKind::PromptSubmitted, _, _))
                    | Some((AgentActivityKind::ToolResult, _, _)) => {
                        entry.work_state = AgentWorkState::Thinking;
                        entry.current_tool = None;
                    }
                    Some((AgentActivityKind::Notification, _, ref sum))
                        if sum.starts_with("Thinking:") =>
                    {
                        entry.work_state = AgentWorkState::Thinking;
                        entry.current_tool = None;
                    }
                    _ if had_token_activity && entry.work_state == AgentWorkState::Idle => {
                        entry.work_state = AgentWorkState::Thinking;
                    }
                    _ => {}
                }
            }

            if before_telemetry.as_ref() != Some(entry) {
                updated_telemetry.push(entry.clone());
            }
            emitted_events.extend(pushed_for_session);
        }

        (emitted_events, updated_telemetry)
    }
}

fn recompute_telemetry_costs(
    telemetry: &mut SessionAgentTelemetry,
    context_window_override: Option<u64>,
) {
    let (default_ctx, cost_micros) = estimate_model_context_and_cost_micros(
        telemetry.model.as_deref(),
        telemetry.input_tokens,
        telemetry.output_tokens,
        telemetry.cache_read_tokens,
        telemetry.cache_creation_tokens,
    );
    telemetry.context_window_tokens = context_window_override.unwrap_or(default_ctx);
    telemetry.estimated_cost_usd_micros = cost_micros;
}

fn u64_at(val: &Value, key: &str) -> u64 {
    val.get(key).and_then(Value::as_u64).unwrap_or(0)
}

fn any_nonzero_usage(a: u64, b: u64, c: u64, d: u64) -> bool {
    a > 0 || b > 0 || c > 0 || d > 0
}

fn summarize_tool_args(args: Option<&Value>) -> Option<String> {
    let obj = args?.as_object()?;
    for key in [
        "toolSummary",
        "command",
        "CommandLine",
        "cmd",
        "file_path",
        "path",
        "TargetFile",
        "AbsolutePath",
        "pattern",
        "Pattern",
        "query",
        "Query",
        "url",
        "Url",
        "Role",
        "role",
        "Description",
        "description",
        "Message",
        "message",
        "Prompt",
        "prompt",
    ] {
        if let Some(s) = obj.get(key).and_then(Value::as_str) {
            let clean = sanitize_activity_text(s, 120);
            if !clean.is_empty() {
                return Some(clean);
            }
        }
    }
    None
}

fn clean_prompt_text(raw: &str) -> String {
    let without_meta = raw.split("<ADDITIONAL_METADATA>").next().unwrap_or(raw);
    let trimmed = without_meta
        .replace("<USER_REQUEST>", " ")
        .replace("</USER_REQUEST>", " ");
    sanitize_activity_text(&trimmed, 140)
}

fn parse_transcript_line(kind: AgentKind, line: &str) -> Option<ParsedLine> {
    let val: Value = serde_json::from_str(line).ok()?;
    match kind {
        AgentKind::Claude => parse_claude_line(&val),
        AgentKind::Antigravity => parse_antigravity_line(&val),
        AgentKind::Codex => parse_codex_line(&val),
        AgentKind::Muse | AgentKind::Grok => parse_generic_line(&val),
    }
}

fn parse_claude_line(val: &Value) -> Option<ParsedLine> {
    let row_type = val.get("type").and_then(Value::as_str).unwrap_or("");
    let msg = val.get("message");
    let model = msg
        .and_then(|m| m.get("model"))
        .or_else(|| val.get("requestedModel"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty() && *s != "<synthetic>")
        .map(str::to_string);

    let (usage_delta, context_used) = if let Some(usage) = msg.and_then(|m| m.get("usage")) {
        let input = u64_at(usage, "input_tokens");
        let output = u64_at(usage, "output_tokens");
        let cache_read = u64_at(usage, "cache_read_input_tokens");
        let cache_create = u64_at(usage, "cache_creation_input_tokens");
        let ctx = input
            .saturating_add(cache_read)
            .saturating_add(cache_create);
        let delta = if any_nonzero_usage(input, output, cache_read, cache_create) {
            Some((input, output, cache_read, cache_create))
        } else {
            None
        };
        (delta, (ctx > 0).then_some(ctx))
    } else {
        (None, None)
    };

    let mut events = Vec::new();
    if row_type == "assistant"
        && let Some(content) = msg.and_then(|m| m.get("content")).and_then(Value::as_array)
    {
        let mut emitted_tool = false;
        let mut text_snippet: Option<String> = None;
        let mut thinking_snippet: Option<String> = None;
        for block in content {
            let btype = block.get("type").and_then(Value::as_str);
            if btype == Some("tool_use")
                && let Some(raw_name) = block.get("name").and_then(Value::as_str)
            {
                let tool = sanitize_activity_text(raw_name, 64);
                let arg = summarize_tool_args(block.get("input"));
                let summary = match &arg {
                    Some(a) => format!("{tool}: {a}"),
                    None => tool.clone(),
                };
                let subagent_name = (tool.eq_ignore_ascii_case("Agent")
                    || tool.eq_ignore_ascii_case("Task"))
                .then(|| {
                    block
                        .get("input")
                        .and_then(|i| {
                            i.get("subagent_type")
                                .or_else(|| i.get("name"))
                                .or_else(|| i.get("description"))
                        })
                        .and_then(Value::as_str)
                        .map(|s| sanitize_activity_text(s, 64))
                        .filter(|s| !s.is_empty())
                })
                .flatten();
                let kind = if subagent_name.is_some() {
                    AgentActivityKind::SubagentStarted
                } else {
                    AgentActivityKind::ToolUse
                };
                events.push(PendingParsedEvent {
                    kind,
                    tool_name: Some(tool),
                    summary,
                    detail: None,
                    subagent_name,
                });
                emitted_tool = true;
            } else if btype == Some("text")
                && text_snippet.is_none()
                && let Some(raw) = block.get("text").and_then(Value::as_str)
            {
                let clean = sanitize_activity_text(raw, 120);
                if !clean.is_empty() {
                    text_snippet = Some(clean);
                }
            } else if btype == Some("thinking")
                && thinking_snippet.is_none()
                && let Some(raw) = block.get("thinking").and_then(Value::as_str)
            {
                let clean = sanitize_activity_text(raw, 120);
                if !clean.is_empty() {
                    thinking_snippet = Some(clean);
                }
            }
        }
        if !emitted_tool {
            if let Some(snippet) = text_snippet {
                events.push(PendingParsedEvent {
                    kind: AgentActivityKind::TurnCompleted,
                    tool_name: None,
                    summary: snippet,
                    detail: None,
                    subagent_name: None,
                });
            } else if let Some(thought) = thinking_snippet {
                events.push(PendingParsedEvent {
                    kind: AgentActivityKind::Notification,
                    tool_name: None,
                    summary: format!("Thinking: {thought}"),
                    detail: None,
                    subagent_name: None,
                });
            }
        }
    } else if row_type == "user"
        && !val.get("isMeta").and_then(Value::as_bool).unwrap_or(false)
        && let Some(content) = msg.and_then(|m| m.get("content"))
    {
        let mut emitted_error = false;
        if let Value::Array(arr) = content {
            for item in arr {
                if item.get("type").and_then(Value::as_str) == Some("tool_result")
                    && item.get("is_error").and_then(Value::as_bool) == Some(true)
                {
                    let err_raw = match item.get("content") {
                        Some(Value::String(s)) => Some(s.as_str()),
                        Some(Value::Array(inner)) => inner
                            .iter()
                            .find_map(|sub| sub.get("text").and_then(Value::as_str)),
                        _ => None,
                    };
                    let snippet = err_raw
                        .map(|s| sanitize_activity_text(s, 110))
                        .filter(|s| !s.is_empty())
                        .unwrap_or_else(|| "Tool returned an error".to_string());
                    events.push(PendingParsedEvent {
                        kind: AgentActivityKind::ToolResult,
                        tool_name: None,
                        summary: format!("Tool error: {snippet}"),
                        detail: None,
                        subagent_name: None,
                    });
                    emitted_error = true;
                }
            }
        }
        if !emitted_error {
            let text = match content {
                Value::String(s) => Some(clean_prompt_text(s)),
                Value::Array(arr) => arr.iter().find_map(|item| {
                    if item.get("type").and_then(Value::as_str) == Some("text") {
                        item.get("text")
                            .and_then(Value::as_str)
                            .map(clean_prompt_text)
                    } else {
                        None
                    }
                }),
                _ => None,
            };
            if let Some(prompt) = text.filter(|s| !s.is_empty()) {
                events.push(PendingParsedEvent {
                    kind: AgentActivityKind::PromptSubmitted,
                    tool_name: None,
                    summary: prompt,
                    detail: None,
                    subagent_name: None,
                });
            }
        }
    }

    Some(ParsedLine {
        model,
        usage_delta,
        usage_totals: None,
        context_used,
        context_window_override: None,
        events,
    })
}

fn parse_antigravity_line(val: &Value) -> Option<ParsedLine> {
    let row_type = val.get("type").and_then(Value::as_str).unwrap_or("");
    let model = val
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let mut events = Vec::new();
    let mut usage_delta = None;
    let mut context_used = None;

    match row_type {
        "PLANNER_RESPONSE" | "CHECKPOINT" => {
            let input = u64_at(val, "input_tokens");
            let output = u64_at(val, "output_tokens");
            let cache_read = u64_at(val, "cache_read_tokens");
            if any_nonzero_usage(input, output, cache_read, 0) {
                usage_delta = Some((input, output, cache_read, 0));
            }
            let ctx = input.saturating_add(cache_read);
            if ctx > 0 {
                context_used = Some(ctx);
            }
            let mut emitted_tools = false;
            if let Some(calls) = val.get("tool_calls").and_then(Value::as_array) {
                for call in calls {
                    let raw_name = call
                        .get("name")
                        .or_else(|| call.get("tool_name"))
                        .or_else(|| call.get("function").and_then(|f| f.get("name")))
                        .and_then(Value::as_str);
                    if let Some(raw_name) = raw_name {
                        let tool = sanitize_activity_text(raw_name, 64);
                        let call_args = call
                            .get("args")
                            .or_else(|| call.get("arguments"))
                            .or_else(|| call.get("input"));
                        let arg = summarize_tool_args(call_args);
                        let is_subagent = tool.eq_ignore_ascii_case("invoke_subagent")
                            || tool.eq_ignore_ascii_case("swarm");
                        let subagent_name = is_subagent
                            .then(|| {
                                call_args
                                    .and_then(|a| {
                                        a.get("Role")
                                            .or_else(|| a.get("role"))
                                            .or_else(|| a.get("TypeName"))
                                            .or_else(|| a.get("name"))
                                            .or_else(|| a.get("subagent_type"))
                                    })
                                    .and_then(Value::as_str)
                                    .map(|s| sanitize_activity_text(s, 64))
                                    .filter(|s| !s.is_empty())
                            })
                            .flatten();
                        let kind = if subagent_name.is_some() {
                            AgentActivityKind::SubagentStarted
                        } else {
                            AgentActivityKind::ToolUse
                        };
                        let summary = if let Some(ref sub) = subagent_name {
                            format!("Subagent: {sub}")
                        } else {
                            match &arg {
                                Some(a) => format!("{tool}: {a}"),
                                None => tool.clone(),
                            }
                        };
                        events.push(PendingParsedEvent {
                            kind,
                            tool_name: Some(tool),
                            summary,
                            detail: None,
                            subagent_name,
                        });
                        emitted_tools = true;
                    }
                }
            }
            if !emitted_tools && row_type == "PLANNER_RESPONSE" {
                if let Some(snippet) = val
                    .get("content")
                    .and_then(Value::as_str)
                    .map(|s| sanitize_activity_text(s, 120))
                    .filter(|s| !s.is_empty())
                {
                    events.push(PendingParsedEvent {
                        kind: AgentActivityKind::TurnCompleted,
                        tool_name: None,
                        summary: snippet,
                        detail: None,
                        subagent_name: None,
                    });
                } else if let Some(thought) = val
                    .get("thinking")
                    .and_then(Value::as_str)
                    .map(|s| sanitize_activity_text(s, 120))
                    .filter(|s| !s.is_empty())
                {
                    events.push(PendingParsedEvent {
                        kind: AgentActivityKind::Notification,
                        tool_name: None,
                        summary: format!("Thinking: {thought}"),
                        detail: None,
                        subagent_name: None,
                    });
                }
            }
        }
        "USER_INPUT" => {
            let raw = val
                .get("text")
                .or_else(|| val.get("content"))
                .or_else(|| val.get("prompt"))
                .or_else(|| val.get("message"))
                .and_then(Value::as_str);
            if let Some(prompt) = raw.map(clean_prompt_text).filter(|s| !s.is_empty()) {
                events.push(PendingParsedEvent {
                    kind: AgentActivityKind::PromptSubmitted,
                    tool_name: None,
                    summary: prompt,
                    detail: None,
                    subagent_name: None,
                });
            }
        }
        "GENERIC" => {
            if let Some(raw_content) = val.get("content").and_then(Value::as_str) {
                let is_exit_err = raw_content
                    .split("Command exited with code ")
                    .nth(1)
                    .and_then(|rest| rest.split(['.', '\n', '\r', ' ']).next())
                    .and_then(|code| code.parse::<i32>().ok())
                    .is_some_and(|code| code != 0);
                let is_tool_err = raw_content.contains("Encountered error in tool execution");
                if is_exit_err || is_tool_err {
                    let snippet = sanitize_activity_text(raw_content, 110);
                    if !snippet.is_empty() {
                        events.push(PendingParsedEvent {
                            kind: AgentActivityKind::ToolResult,
                            tool_name: None,
                            summary: format!("Tool error: {snippet}"),
                            detail: None,
                            subagent_name: None,
                        });
                    }
                }
            }
        }
        "ERROR_MESSAGE" => {
            let raw = val
                .get("message")
                .or_else(|| val.get("error"))
                .and_then(Value::as_str);
            if let Some(err) = raw
                .map(|s| sanitize_activity_text(s, 160))
                .filter(|s| !s.is_empty())
            {
                events.push(PendingParsedEvent {
                    kind: AgentActivityKind::Notification,
                    tool_name: None,
                    summary: format!("Agent error: {err}"),
                    detail: None,
                    subagent_name: None,
                });
            }
        }
        _ => {}
    }

    Some(ParsedLine {
        model,
        usage_delta,
        usage_totals: None,
        context_used,
        context_window_override: None,
        events,
    })
}

fn parse_codex_line(val: &Value) -> Option<ParsedLine> {
    let row_type = val.get("type").and_then(Value::as_str).unwrap_or("");
    let payload = val.get("payload")?;
    let payload_type = payload.get("type").and_then(Value::as_str).unwrap_or("");

    let mut model = None;
    let mut usage_delta = None;
    let mut usage_totals = None;
    let mut context_used = None;
    let mut context_window_override = None;
    let mut events = Vec::new();

    match (row_type, payload_type) {
        ("turn_context", _) => {
            model = payload
                .get("model")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
        }
        ("event_msg", "token_count") => {
            if let Some(info) = payload.get("info") {
                context_window_override = info.get("model_context_window").and_then(Value::as_u64);
                if let Some(total) = info.get("total_token_usage") {
                    let input = u64_at(total, "input_tokens");
                    let cached = u64_at(total, "cached_input_tokens");
                    let output = u64_at(total, "output_tokens");
                    if any_nonzero_usage(input, output, cached, 0) {
                        usage_totals = Some((input, output, cached, 0));
                    }
                } else if let Some(last) = info.get("last_token_usage") {
                    let input = u64_at(last, "input_tokens");
                    let cached = u64_at(last, "cached_input_tokens");
                    let output = u64_at(last, "output_tokens");
                    if any_nonzero_usage(input, output, cached, 0) {
                        usage_delta = Some((input, output, cached, 0));
                    }
                }
                if let Some(last) = info.get("last_token_usage") {
                    let ctx = u64_at(last, "input_tokens")
                        .saturating_add(u64_at(last, "cached_input_tokens"));
                    if ctx > 0 {
                        context_used = Some(ctx);
                    }
                }
            }
        }
        ("response_item", "function_call") => {
            if let Some(raw_name) = payload.get("name").and_then(Value::as_str) {
                let tool = sanitize_activity_text(raw_name, 64);
                let parsed_args = payload
                    .get("arguments")
                    .and_then(Value::as_str)
                    .and_then(|raw| serde_json::from_str::<Value>(raw).ok());
                let arg = summarize_tool_args(parsed_args.as_ref());
                let summary = match &arg {
                    Some(a) => format!("{tool}: {a}"),
                    None => tool.clone(),
                };
                events.push(PendingParsedEvent {
                    kind: AgentActivityKind::ToolUse,
                    tool_name: Some(tool),
                    summary,
                    detail: None,
                    subagent_name: None,
                });
            }
        }
        ("event_msg", "task_complete") => {
            events.push(PendingParsedEvent {
                kind: AgentActivityKind::TurnCompleted,
                tool_name: None,
                summary: "Turn completed".to_string(),
                detail: None,
                subagent_name: None,
            });
        }
        _ => {}
    }

    Some(ParsedLine {
        model,
        usage_delta,
        usage_totals,
        context_used,
        context_window_override,
        events,
    })
}

fn parse_generic_line(val: &Value) -> Option<ParsedLine> {
    let model = val
        .get("model")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let usage_delta = val.get("usage").and_then(|usage| {
        let input = u64_at(usage, "input_tokens");
        let output = u64_at(usage, "output_tokens");
        let cache_read =
            u64_at(usage, "cache_read_input_tokens").max(u64_at(usage, "cache_read_tokens"));
        let cache_create = u64_at(usage, "cache_creation_input_tokens");
        any_nonzero_usage(input, output, cache_read, cache_create).then_some((
            input,
            output,
            cache_read,
            cache_create,
        ))
    });
    let mut events = Vec::new();
    if let Some(raw_tool) = val.get("tool_name").and_then(Value::as_str) {
        let tool = sanitize_activity_text(raw_tool, 64);
        events.push(PendingParsedEvent {
            kind: AgentActivityKind::ToolUse,
            tool_name: Some(tool.clone()),
            summary: tool,
            detail: None,
            subagent_name: None,
        });
    }
    Some(ParsedLine {
        model,
        usage_delta,
        usage_totals: None,
        context_used: None,
        context_window_override: None,
        events,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use triage_core::judge::JudgeSource;

    fn sid(s: &str) -> SessionId {
        SessionId::new(s).unwrap()
    }

    fn unique_tmp_file(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("triage-activity-tests-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join(name)
    }

    #[test]
    fn ring_buffer_caps_at_max_activity_events() {
        let mut hub = ActivityHub::default();
        let session = sid("s1");
        for idx in 0..(MAX_ACTIVITY_EVENTS + 25) {
            hub.push_event(AgentActivityEvent {
                id: 0,
                timestamp_ms: idx as u64,
                session_id: session.clone(),
                agent_kind: Some(AgentKind::Claude),
                kind: AgentActivityKind::Notification,
                tool_name: None,
                summary: format!("event {idx}"),
                detail: None,
                decision: None,
                subagent_name: None,
            });
        }
        let all = hub.list_events(&ListAgentActivityRequest {
            session_id: None,
            limit: Some(MAX_ACTIVITY_EVENTS),
            after_id: None,
        });
        assert_eq!(all.len(), MAX_ACTIVITY_EVENTS);
        assert_eq!(all.first().unwrap().id, 26);
        assert_eq!(all.last().unwrap().id, (MAX_ACTIVITY_EVENTS + 25) as u64);

        let tail = hub.list_events(&ListAgentActivityRequest {
            session_id: None,
            limit: Some(10),
            after_id: Some((MAX_ACTIVITY_EVENTS + 20) as u64),
        });
        assert_eq!(tail.len(), 5);
    }

    #[test]
    fn judge_verdict_and_clear_update_telemetry_and_events() {
        let mut hub = ActivityHub::default();
        let s = sid("s-judge");
        let req = JudgeRequest {
            session_id: s.clone(),
            tool_name: "Bash".to_string(),
            command_line: Some("rm -rf /tmp/x".to_string()),
            path: None,
            cwd: None,
        };
        let ask = JudgeVerdict {
            decision: JudgeDecision::Ask,
            source: JudgeSource::Fallback,
            reason: "requires operator confirmation".to_string(),
            unjudged_tool: false,
        };
        let (ev, tel) =
            hub.record_judge_verdict(s.clone(), Some(AgentKind::Claude), &req, &ask, 1000);
        assert_eq!(ev.kind, AgentActivityKind::ApprovalRequested);
        assert_eq!(tel.work_state, AgentWorkState::WaitingApproval);
        assert_eq!(
            tel.pending_approval_reason.as_deref(),
            Some("requires operator confirmation")
        );

        let (clear_ev, clear_tel) = hub.record_approval_cleared(&s, 2000).expect("cleared");
        assert_eq!(clear_ev.kind, AgentActivityKind::ApprovalDecided);
        assert_eq!(clear_tel.work_state, AgentWorkState::Thinking);
        assert!(clear_tel.pending_approval_reason.is_none());
    }

    #[test]
    fn incremental_tailer_parses_claude_codex_and_antigravity_including_partial_and_rotation() {
        let claude_path = unique_tmp_file("claude.jsonl");
        std::fs::write(
            &claude_path,
            concat!(
                "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":\"Fix the login test\"}}\n",
                "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-sonnet-4-5\",\"usage\":{\"input_tokens\":1000,\"cache_read_input_tokens\":5000,\"cache_creation_input_tokens\":200,\"output_tokens\":250},\"content\":[{\"type\":\"tool_use\",\"name\":\"Bash\",\"input\":{\"command\":\"cargo test\"}}]}}\n",
                "{\"type\":\"assistant\",\"partial\":"
            ),
        )
        .unwrap();

        let mut hub = ActivityHub::default();
        let s_claude = sid("s-claude");
        let (evs, tels) = hub.poll_transcripts(
            &[(s_claude.clone(), AgentKind::Claude, claude_path.clone())],
            1000,
        );
        assert_eq!(evs.len(), 2);
        assert_eq!(evs[0].kind, AgentActivityKind::PromptSubmitted);
        assert_eq!(evs[1].kind, AgentActivityKind::ToolUse);
        assert_eq!(tels.len(), 1);
        assert_eq!(tels[0].model.as_deref(), Some("claude-sonnet-4-5"));
        assert_eq!(tels[0].input_tokens, 1000);
        assert_eq!(tels[0].cache_read_tokens, 5000);
        assert_eq!(tels[0].cache_creation_tokens, 200);
        assert_eq!(tels[0].output_tokens, 250);
        assert_eq!(tels[0].context_used_tokens, 6200);

        // Complete the previously partial line (Wait: invalid JSON from before is dropped once completed?
        // Actually complete the partial JSON line properly to verify fragment assembly!).
        use std::io::Write;
        let mut f = std::fs::OpenOptions::new()
            .append(true)
            .open(&claude_path)
            .unwrap();
        writeln!(f, "false,\"message\":{{\"model\":\"claude-sonnet-4-5\",\"usage\":{{\"input_tokens\":500,\"output_tokens\":100}},\"content\":[]}}}}").unwrap();
        let (_evs2, tels2) = hub.poll_transcripts(
            &[(s_claude.clone(), AgentKind::Claude, claude_path.clone())],
            2000,
        );
        assert_eq!(tels2.len(), 1);
        assert_eq!(tels2[0].input_tokens, 1500);
        assert_eq!(tels2[0].output_tokens, 350);

        // Rotation / truncation resets byte offset & counters cleanly.
        std::fs::write(
            &claude_path,
            "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-sonnet-4-5\",\"usage\":{\"input_tokens\":100,\"output_tokens\":20},\"content\":[]}}\n",
        )
        .unwrap();
        let (_evs3, tels3) =
            hub.poll_transcripts(&[(s_claude, AgentKind::Claude, claude_path.clone())], 3000);
        assert_eq!(tels3[0].input_tokens, 100);
        assert_eq!(tels3[0].output_tokens, 20);
        let _ = std::fs::remove_file(&claude_path);

        // Antigravity JSONL
        let agy_path = unique_tmp_file("agy.jsonl");
        std::fs::write(
            &agy_path,
            concat!(
                "{\"type\":\"USER_INPUT\",\"text\":\"Check telemetry\"}\n",
                "{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-2.5-pro\",\"input_tokens\":2000,\"cache_read_tokens\":8000,\"output_tokens\":400,\"tool_calls\":[{\"name\":\"read_file\",\"args\":{\"AbsolutePath\":\"/repo/lib.rs\"}}]}\n"
            ),
        )
        .unwrap();
        let s_agy = sid("s-agy");
        let (agy_evs, agy_tels) =
            hub.poll_transcripts(&[(s_agy, AgentKind::Antigravity, agy_path.clone())], 4000);
        assert_eq!(agy_evs.len(), 2);
        assert_eq!(agy_evs[1].tool_name.as_deref(), Some("read_file"));
        assert_eq!(agy_tels[0].model.as_deref(), Some("gemini-2.5-pro"));
        assert_eq!(agy_tels[0].context_window_tokens, 1_048_576);
        assert_eq!(agy_tels[0].context_used_tokens, 10_000);
        let _ = std::fs::remove_file(&agy_path);

        // Codex JSONL
        let codex_path = unique_tmp_file("codex.jsonl");
        std::fs::write(
            &codex_path,
            concat!(
                "{\"type\":\"turn_context\",\"payload\":{\"model\":\"gpt-5-codex\"}}\n",
                "{\"type\":\"response_item\",\"payload\":{\"type\":\"function_call\",\"name\":\"shell\",\"arguments\":\"{\\\"command\\\":\\\"ls\\\"}\"}}\n",
                "{\"type\":\"event_msg\",\"payload\":{\"type\":\"token_count\",\"info\":{\"model_context_window\":272000,\"total_token_usage\":{\"input_tokens\":3000,\"cached_input_tokens\":1000,\"output_tokens\":500},\"last_token_usage\":{\"input_tokens\":1200,\"cached_input_tokens\":800,\"output_tokens\":150}}}}\n"
            ),
        )
        .unwrap();
        let s_codex = sid("s-codex");
        let (codex_evs, codex_tels) =
            hub.poll_transcripts(&[(s_codex, AgentKind::Codex, codex_path.clone())], 5000);
        assert_eq!(codex_evs.len(), 1);
        assert_eq!(codex_tels[0].model.as_deref(), Some("gpt-5-codex"));
        assert_eq!(codex_tels[0].context_window_tokens, 272_000);
        assert_eq!(codex_tels[0].input_tokens, 3000);
        assert_eq!(codex_tels[0].cache_read_tokens, 1000);
        assert_eq!(codex_tels[0].output_tokens, 500);
        assert_eq!(codex_tels[0].context_used_tokens, 2000);
        let _ = std::fs::remove_file(&codex_path);
    }

    #[test]
    fn unjudged_tool_fallback_does_not_mark_waiting_approval() {
        let mut hub = ActivityHub::default();
        let req = JudgeRequest {
            session_id: sid("s-unjudged"),
            tool_name: "future_tool".to_string(),
            command_line: None,
            path: None,
            cwd: None,
        };
        let verdict = JudgeVerdict::unjudged_tool("future_tool");
        let (ev, tel) = hub.record_judge_verdict(
            sid("s-unjudged"),
            Some(AgentKind::Antigravity),
            &req,
            &verdict,
            1000,
        );
        assert_eq!(ev.kind, AgentActivityKind::ToolUse);
        assert_eq!(tel.work_state, AgentWorkState::RunningTool);
        assert_eq!(tel.pending_approval_reason, None);
    }

    #[test]
    fn enriched_antigravity_and_claude_parsing_handles_subagents_completions_and_errors() {
        let agy_path = unique_tmp_file("agy-rich.jsonl");
        std::fs::write(
            &agy_path,
            concat!(
                "{\"type\":\"USER_INPUT\",\"text\":\"<USER_REQUEST>\\nbuild fix\\n</USER_REQUEST>\\n<ADDITIONAL_METADATA>secret</ADDITIONAL_METADATA>\"}\n",
                "{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-4-hydrogen-high\",\"input_tokens\":1000,\"cache_read_tokens\":2000,\"output_tokens\":150,\"tool_calls\":[{\"name\":\"invoke_subagent\",\"args\":{\"Role\":\"Codebase Researcher\"}}]}\n",
                "{\"type\":\"GENERIC\",\"content\":\"Command exited with code 1.\\nCommand output:\\nbuild failed\"}\n",
                "{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-4-hydrogen-high\",\"input_tokens\":500,\"cache_read_tokens\":3000,\"output_tokens\":200,\"content\":\"All checks green.\"}\n"
            ),
        )
        .unwrap();

        let mut hub = ActivityHub::default();
        let s_agy = sid("s-agy-rich");
        assert!(hub.register_transcript_target(
            s_agy.clone(),
            AgentKind::Antigravity,
            agy_path.clone(),
        ));
        assert!(!hub.register_transcript_target(
            s_agy.clone(),
            AgentKind::Antigravity,
            agy_path.clone(),
        ));
        let targets = hub.registered_transcript_targets();
        assert_eq!(targets.len(), 1);

        let (evs, tels) = hub.poll_transcripts(&targets, 10_000);
        assert_eq!(evs[0].kind, AgentActivityKind::PromptSubmitted);
        assert_eq!(evs[0].summary, "build fix");
        assert_eq!(evs[1].kind, AgentActivityKind::SubagentStarted);
        assert_eq!(evs[1].subagent_name.as_deref(), Some("Codebase Researcher"));
        assert_eq!(evs[2].kind, AgentActivityKind::ToolResult);
        assert!(evs[2].summary.contains("error"));
        assert_eq!(evs[3].kind, AgentActivityKind::TurnCompleted);
        assert_eq!(tels[0].work_state, AgentWorkState::Completed);
        assert!(tels[0].active_subagents.is_empty());
        let _ = std::fs::remove_file(&agy_path);

        let claude_path = unique_tmp_file("claude-rich.jsonl");
        std::fs::write(
            &claude_path,
            concat!(
                "{\"type\":\"assistant\",\"message\":{\"model\":\"claude-sonnet-4-6\",\"usage\":{\"input_tokens\":400,\"output_tokens\":80},\"content\":[{\"type\":\"thinking\",\"thinking\":\"Inspecting error output\"}]}}\n",
                "{\"type\":\"user\",\"message\":{\"role\":\"user\",\"content\":[{\"type\":\"tool_result\",\"is_error\":true,\"content\":\"test assertion failed\"}]}}\n"
            ),
        )
        .unwrap();
        let s_claude = sid("s-claude-rich");
        let (cevs, ctels) = hub.poll_transcripts(
            &[(s_claude, AgentKind::Claude, claude_path.clone())],
            20_000,
        );
        assert_eq!(cevs[0].kind, AgentActivityKind::Notification);
        assert!(cevs[0].summary.starts_with("Thinking:"));
        assert_eq!(cevs[1].kind, AgentActivityKind::ToolResult);
        assert!(cevs[1].summary.contains("Tool error:"));
        assert_eq!(ctels[0].work_state, AgentWorkState::Thinking);
        let _ = std::fs::remove_file(&claude_path);
    }

    #[test]
    fn initial_catchup_reads_past_512kb_and_decays_stale_active_states() {
        let large_path = unique_tmp_file("large-catchup.jsonl");
        let pad_line = format!(
            "{{\"type\":\"USER_INPUT\",\"text\":\"{}\"}}\n",
            "x".repeat(200)
        );
        let mut content = pad_line.repeat(3200);
        content.push_str(
            "{\"type\":\"PLANNER_RESPONSE\",\"model\":\"gemini-4-hydrogen-high\",\"input_tokens\":12000,\"cache_read_tokens\":48000,\"output_tokens\":900,\"tool_calls\":[{\"name\":\"read_file\",\"args\":{\"Path\":\"/repo/main.rs\"}}]}\n",
        );
        assert!(content.len() > MAX_POLL_BYTES_PER_SESSION);
        std::fs::write(&large_path, &content).unwrap();

        let mut hub = ActivityHub::default();
        let s = sid("s-large");
        let (_evs, tels) = hub.poll_transcripts(
            &[(s.clone(), AgentKind::Antigravity, large_path.clone())],
            1_000,
        );
        assert_eq!(tels.len(), 1);
        assert_eq!(tels[0].model.as_deref(), Some("gemini-4-hydrogen-high"));
        assert_eq!(tels[0].input_tokens, 12_000);
        assert_eq!(tels[0].output_tokens, 900);
        assert_eq!(tels[0].work_state, AgentWorkState::RunningTool);
        let _ = std::fs::remove_file(&large_path);

        // WaitingApproval never decays; RunningTool decays after stale_after_ms.
        let s_wait = sid("s-wait");
        let req = JudgeRequest {
            session_id: s_wait.clone(),
            tool_name: "run_command".to_string(),
            command_line: Some("rm -rf /tmp/z".to_string()),
            path: None,
            cwd: None,
        };
        let ask = JudgeVerdict {
            decision: JudgeDecision::Ask,
            source: JudgeSource::Fallback,
            reason: "confirm delete".to_string(),
            unjudged_tool: false,
        };
        hub.record_judge_verdict(s_wait.clone(), Some(AgentKind::Claude), &req, &ask, 1_000);

        assert!(hub.decay_stale_active_states(200_000, 300_000).is_empty());
        let decayed = hub.decay_stale_active_states(302_000, 300_000);
        assert_eq!(decayed.len(), 1);
        assert_eq!(decayed[0].session_id, s);
        assert_eq!(decayed[0].work_state, AgentWorkState::Idle);
        let wait_entry = hub
            .list_telemetry()
            .into_iter()
            .find(|t| t.session_id == s_wait)
            .unwrap();
        assert_eq!(wait_entry.work_state, AgentWorkState::WaitingApproval);
    }

    #[test]
    fn extreme_u64_token_usage_lines_do_not_overflow() {
        let claude = serde_json::json!({
            "type": "assistant",
            "message": {
                "usage": {
                    "input_tokens": u64::MAX,
                    "output_tokens": 1u64,
                    "cache_read_input_tokens": u64::MAX,
                    "cache_creation_input_tokens": 1u64
                },
                "content": []
            }
        });
        let parsed = parse_claude_line(&claude).expect("parse claude extreme");
        assert!(parsed.usage_delta.is_some());

        let generic = serde_json::json!({
            "usage": {
                "input_tokens": u64::MAX,
                "output_tokens": 1u64
            }
        });
        let parsed_gen = parse_generic_line(&generic).expect("parse generic extreme");
        assert!(parsed_gen.usage_delta.is_some());
    }
}
