# 000212-01 - Fix Live Telemetry Binding and Enrich Virtual Office Activity

## Thinking

Inspection of `~/.local/state/triage/sessions/sessions.json` showed that while 95 sessions existed and 3 had attached agents (`session-315`, `session-316`, `session-319`), zero had a `transcript_path`. When multiple concurrent conversations exist (especially in `~/.gemini/antigravity-cli/brain/`), `agent_detect::correlate` returns `Correlation::Multiple`, dropping `transcript_path` to `None`. Meanwhile, `triage-hook` already receives exact `conversation_id` and/or `transcript_path` in hook payloads, and discards them after resolving `TRIAGE_SESSION_ID`.

Without a tailed transcript, `ActivityHub` leaves `model: None` and all token counters at 0, while `lookup_model_pricing(None)` fills in `context_window: 200_000`, producing identical `model pending | 0 tok | $0.00 | Context 0 / 200k` numbers across desks. Additionally:
- `TranscriptTailer::read_new_lines` capped initial read at 512 KB per 1.5s poll tick, starving multi-MB transcripts on startup.
- `parse_antigravity_line` and `parse_claude_line` did not emit `SubagentStarted` (for `invoke_subagent`/`swarm`), `TurnCompleted` (from assistant/planner content without tool calls), `Thinking` snippets, stripped prompt text (`<USER_REQUEST>`), or tool failure results.
- Handover restarts (`triaged reload`) cleared `ActivityHub` without re-seeding live attached sessions, and sessions without `Stop` hooks stayed stuck in `RunningTool`.
- In Flutter, `planOffice3dLabelLayout` hid whiteboard metrics and active desk subtext at the default camera distance (`14.8 >= 14.5`), 3D mode lacked a clock refresh timer, and `_DeskInspectorCard` lacked a `ValueKey(selectedDesk.sessionId)`.

## Plan

1. Add `conversation_id` and `transcript_path` to `AgentHookEventReport` (`triage-core/src/activity.rs`), and add `JudgeHookContext` + `JudgeToolCallWire` (`triage-core/src/judge.rs`) with `#[serde(flatten)]` backward compatibility. Update `triage-hook` and `triaged/src/ipc.rs` to forward these fields.
2. In `triaged/src/activity.rs` and `triaged/src/session.rs` (`+ main.rs`):
   - Increase `TranscriptTailer` initial catch-up to `16 MB` (`MAX_INITIAL_CATCHUP_BYTES`) on first read (seeking to a clean `\n` boundary when truncated) while keeping `512 KB` steady-state incremental reads.
   - Track `transcript_targets` on `ActivityHub`, resolve hook `transcript_path` / `conversation_id` in `judge_tool_call_with_context` and `report_agent_hook_event`, and wake `state_signal.notify()`.
   - Enrich Antigravity and Claude JSONL parsing (`invoke_subagent`/`swarm` subagents, `TurnCompleted`, `Thinking`, stripped `<USER_REQUEST>`, tool error `ToolResult`), decay stale active states (`RunningTool`/`Thinking` after 5m idle), and call `manager.seed_activity_from_live_sessions()` after handover.
3. In Flutter (`office_3d_texture_view.dart`, `virtual_office_view.dart`), bring `camDist = 14.8` inside `isMid` (`< 15.5` desktop / `< 15.2` narrow), surface live Whiteboard metrics and active desk subtext/bubbles/subagents at default overview, add a 10s periodic clock timer in `_VirtualOfficeViewState` (when `widget.clock == null`), key `_DeskInspectorCard` by `sessionId`, and render `awaiting transcript` instead of synthetic `0 / 200k` when no transcript data has arrived.
4. Add Rust and Flutter tests, run formatting/clippy/analyze/tests, update devlog, commit, push, open a stacked PR on `feat/web-3d-office`, and rebuild/install/reload daemon, macOS app, and Android APK.
