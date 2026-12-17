# 000199-01 - Agent Activity Stream & Live Telemetry (Phase 1)

## Thinking
The current agent channels UI shows an empty message list unless agents explicitly call `chat_send`, and message cards show raw `+ack`, `+claim`, and `+approved` chips without tooltips or clear toggle state. Meanwhile, `triaged` already runs `triage-hook` on `PreToolUse` (feeding `judge_tool_call`) and tracks foreground agents via `FgAgentTracker`, and local agent transcripts (Claude Code, Codex, and Antigravity CLI under `~/.gemini/antigravity-cli/brain/<conversation_id>/.system_generated/logs/transcript.jsonl`) record model names, token usage, cache hits, prompts, and tool calls.

Delivering Agentopia-style observability in Phase 1 means connecting all three sources (judge verdicts, non-blocking lifecycle hooks, and incremental JSONL transcript tailing) into a bounded `ActivityHub` in `triaged`, streaming append-only `AgentActivityEvent` and `AgentTelemetryUpdated` updates over WebSocket (FlatBuffers + JSON), surfacing `#activity` as the default view in the Flutter workspace with live token/context/cost stats and one-click jump-to-terminal controls, and replacing the cryptic `+ack`/`+claim`/`+approved` buttons with a clear coordination tag menu and readable status pills.

## Plan
Implement Agentopia Phase 1: real-time agent activity stream, live token/context/cost telemetry (from hooks and incremental transcript tailing), a `#activity` Live Feed workspace UI, and cleaned-up chat coordination controls.

### Step 1: Create Dedicated Worktree & Plan-First Devlog/Plan
1. Create `worktrees/agent-activity-telemetry` (`feat/agent-activity-telemetry` off `feat/agent-channels`), unset upstream, and verify `rev-parse --abbrev-ref '@{u}'` reports no upstream.
2. Create branch devlog `devlog/000199-feat-agent-activity-telemetry.md` and plan file `devlog/plans/000199-01-agent-activity-telemetry.md`.

### Step 2: Core Activity & Telemetry Types (`crates/triage-core`)
1. Create `crates/triage-core/src/activity.rs` and export `pub mod activity;` in `crates/triage-core/src/lib.rs`:
   - `AgentActivityKind` (`#[serde(rename_all = "snake_case")]`, `as_str()`, `parse_str()`): `ToolUse`, `ToolResult`, `ApprovalRequested`, `ApprovalDecided`, `PromptSubmitted`, `SubagentStarted`, `SubagentStopped`, `TurnCompleted`, `AgentAttached`, `AgentDetached`, `Notification`.
   - `AgentWorkState` (`#[serde(rename_all = "snake_case")]`, `as_str()`, `parse_str()`): `Idle`, `Thinking`, `RunningTool`, `WaitingApproval`, `Completed`.
   - `AgentActivityEvent`, `SessionAgentTelemetry`, `AgentHookEventReport`, `ListAgentActivityRequest`.
   - `sanitize_activity_text(input: &str, max_bytes: usize) -> String`.
   - `estimate_model_context_and_cost_micros(model: Option<&str>, input: u64, output: u64, cache_read: u64, cache_creation: u64) -> (u64, u64)`.
2. Add `list_agent_activity` and `list_agent_telemetry` default methods to `SessionApi` and forward in `impl<T: SessionApi + ?Sized> SessionApi for Arc<T>`.

### Step 3: FlatBuffers Schema & WebSocket Transport (`triage-core`, `triage-transport-ws`, Dart)
1. Edit `crates/triage-core/schema/triage.fbs` (strictly append-only) with `AgentActivityEvent`, `SessionAgentTelemetry`, `ListAgentActivityParams`, `ListAgentActivityResult`, `ListAgentTelemetryParams`, `ListAgentTelemetryResult`, `AgentActivityEventPayload`, `AgentTelemetryUpdatedPayload`.
2. Regenerate Dart FlatBuffers bindings via `scripts/generate-dart-flatbuffers.sh`.
3. Wire both JSON and FlatBuffers encoding/decoding in `crates/triage-transport-ws/src/lib.rs` and `crates/triage-transport-ws/src/flatbuffers_proto.rs`.

### Step 4: Antigravity Transcript Discovery, ActivityHub & Incremental Transcript Tailer (`crates/triaged`)
1. Update `crates/triaged/src/agent_detect.rs` so `transcript_store_root(AgentKind::Antigravity)` points to `~/.gemini/antigravity-cli/brain` and implements `antigravity_candidates`.
2. Create `crates/triaged/src/activity.rs` with `ActivityHub`, ring buffer (`MAX_ACTIVITY_EVENTS = 500`), telemetry tracking, hook/judge/attachment recording, and incremental JSONL transcript tailing for Claude, Codex, and Antigravity.
3. Wire `ActivityHub`, IPC RPCs (`ReportAgentHookEvent`, `ListAgentActivity`, `ListAgentTelemetry`), and the stoppable background transcript poller thread into `SessionManager` (`crates/triaged/src/session.rs`) and `crates/triaged/src/ipc.rs`.

### Step 5: Lifecycle Hook Support (`crates/triage-hook/src/main.rs` & `scripts/install.sh`)
1. Support `--event <name>` / `--event=<name>` (and payload event fields) in `crates/triage-hook/src/main.rs`, keeping `PreToolUse` synchronous judging unchanged and reporting other lifecycle hooks asynchronously with 500ms timeout and clean exit 0.
2. Update `scripts/install.sh` to register lifecycle hooks idempotently alongside existing hook settings.

### Step 6: Flutter Client Live `#activity` Feed & Chat Signal Cleanup (`flutter/triage_client/`)
1. Create `flutter/triage_client/lib/models/agent_activity.dart`.
2. Update `flutter/triage_client/lib/services/triage_websocket_client.dart` with streams and RPC methods for activity and telemetry.
3. Update `flutter/triage_client/lib/main.dart` to stream activity & telemetry continuously and default to `kActivityFeedChannelId`.
4. Update `flutter/triage_client/lib/widgets/chat_workspace.dart` with `#activity` live feed, aggregate + per-session telemetry bar, category/session filters, Jump-to-Terminal / Review actions, and a clean "Tag" coordination menu replacing cryptic `+ack`/`+claim`/`+approved` buttons.

### Step 7: Tests, Full Verification, Devlog Update, Commit & Stacked PR
1. Add comprehensive Rust unit tests and Flutter widget tests.
2. Run all version, FlatBuffers, formatting, clippy, rustdoc, Rust test, Dart format/analyze, and Flutter test checks.
3. Update devlog, commit, push explicitly to `HEAD:refs/heads/feat/agent-activity-telemetry`, and open stacked PR targeting `feat/agent-channels`.
