# 000212 - Fix Virtual Office Live Telemetry and Enrich Activity Visualization

## Agent
- Gemini (Antigravity) @ triage branch fix/office-live-telemetry-and-activity

## Intent
Fix Virtual Office 3D/2D live stats showing uniform zero defaults (`model pending | 0 tok | $0.00 | Context 0 / 200k`) across active sessions, enrich Antigravity/Claude transcript parsing to drive subagents, turn completions, thinking states, and tool errors, seed `ActivityHub` across daemon handover, and keep live stats/bubbles visible in the default 3D view.

## Decisions
- 2026-12-24T22:05-0800 Decision: Forward optional `agent_format`, `conversation_id`, and `transcript_path` from `triage-hook` to `triaged` via `JudgeToolCallWire` (`#[serde(flatten)]`) and `AgentHookEventReport` fields so `triaged` can bind the exact transcript file on the session's `ActivityHub` tailer even when multiple concurrent transcripts prevent unique `agent_detect` correlation.
- 2026-12-24T22:05-0800 Decision: Register resolved hook transcript targets asynchronously in `ActivityHub` and wake `state_signal` for `triage-activity-poller` instead of reading multi-megabyte transcripts inline on the blocking `judge_tool_call` hot path. Increase initial transcript catch-up cap to 16 MB so model, token usage, cost, context fill, and recent events appear immediately on the first poll.
- 2026-12-24T22:05-0800 Decision: Make the default 3D camera overview (`camDist = 14.8`) inside `isMid` (< 15.5) so live Whiteboard metrics, active desk stats/bubbles, and subagents are visible without zooming in, refresh relative timestamps and the 3D clock every 10s when no fixed clock is injected, key `_DeskInspectorCard` by `sessionId`, and label un-tailed sessions honestly as `awaiting transcript` instead of synthetic `0 / 200k`.

## Progress
- [x] Create stacked worktree `worktrees/fix-office-live-telemetry-and-activity` off `origin/feat/web-3d-office` and initialize devlog/plan
- [x] Forward hook transcript metadata (`triage-core`, `triage-hook`, `triaged::ipc`)
- [x] Bind transcripts, increase initial catch-up, enrich transcript parsing, and seed `ActivityHub` on handover
- [x] Update 3D label thresholds, clock refresh timer, inspector key, and awaiting-transcript UI state
- [x] Verify Rust & Flutter tests, clippy, and formatting; commit, push, open PR, and update running binaries/apps

## What Changed
- 2026-12-24T22:05-0800 `devlog/000212-fix-office-live-telemetry-and-activity.md`, `devlog/plans/000212-01-live-telemetry-and-activity.md`: Initialized branch devlog and implementation plan.
- 2026-12-24T22:14-0800 `crates/triage-core/src/activity.rs`, `crates/triage-core/src/judge.rs`, `crates/triage-hook/src/main.rs`, `crates/triaged/src/ipc.rs`: Added `conversation_id` and `transcript_path` to `AgentHookEventReport`; added `JudgeHookContext` and `JudgeToolCallWire` (`#[serde(flatten)]`) preserving legacy wire compatibility; updated `triage-hook` and `triaged::ipc` to forward hook metadata over local IPC.
- 2026-12-24T22:14-0800 `crates/triaged/src/agent_detect.rs`, `crates/triaged/src/activity.rs`, `crates/triaged/src/session.rs`, `crates/triaged/src/main.rs`: Increased initial transcript catch-up to 16 MB; added `transcript_targets` registration, `decay_stale_active_states` (5-minute timeout preserving `WaitingApproval`), and enriched Antigravity/Claude JSONL parsing (subagent spawn, turn completions, thinking state, stripped `<USER_REQUEST>` prompts, tool error results); resolved hook `transcript_path` / `conversation_id` in `judge_tool_call_with_context` and `report_agent_hook_event` and woke `state_signal`; added `seed_activity_from_live_sessions` after daemon handover.
- 2026-12-24T22:14-0800 `flutter/triage_client/lib/widgets/office_3d_texture_view.dart`, `flutter/triage_client/lib/widgets/virtual_office_view.dart`, `flutter/triage_client/test/office_3d_texture_view_test.dart`, `flutter/triage_client/test/virtual_office_view_test.dart`: Brought default 3D distance (`14.8`) inside `isMid` (`< 15.5` desktop / `< 15.2` narrow) so live Whiteboard metrics, active desk stats/bubbles, and subagents appear at default zoom; added 10s periodic clock/age refresh timer when `widget.clock == null`; keyed `_DeskInspectorCard` by `selectedDesk.sessionId`; showed `awaiting transcript` instead of synthetic `0 / 200k` when no transcript data has arrived. Verified `cargo fmt --check`, `triage-core` (142 + 2 passed), `triage-hook` (51 passed), `triaged` targeted lib tests (10 passed), `cargo clippy` (`-D warnings`), `dart format --set-exit-if-changed`, `flutter analyze` (0 issues), and 29/29 Flutter virtual office tests.

## Commits
- HEAD: feat(office): bind hook transcripts and enrich 3D live activity
