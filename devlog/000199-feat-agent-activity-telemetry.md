# 000199 - Agent Activity Stream & Live Telemetry (Phase 1)

## Agent
- Gemini (Antigravity) @ triage branch feat/agent-activity-telemetry

## Intent
Add real-time agent observability, live token/context/cost telemetry, an integrated `#activity` live event feed in the Flutter workspace, and clearer message coordination controls (Agentopia Phase 1). Replace empty/uninformative agent channel views and confusing `+ack`/`+claim`/`+approved` buttons with live agent events and actionable controls.

## Decisions
- 2026-12-16T14:52-0800 Decision: Branch off `feat/agent-channels` (`e32478e`) in `worktrees/agent-activity-telemetry` and number the devlog `000199` to avoid colliding with `000198` on `fix/exited-session-restore-loop`.
- 2026-12-16T14:52-0800 Decision: Deliver Agentopia-inspired functionality in two phases: Phase 1 builds the end-to-end real-time telemetry and event stream pipeline plus the `#activity` live feed and cleaned-up chat coordination controls; Phase 2 will add the 2D illustrated Virtual Office view on top of the Phase 1 telemetry and event stream.
- 2026-12-16T14:52-0800 Decision: Collect telemetry and events from both fast non-blocking `triage-hook` lifecycle hooks (`PostToolUse`, `UserPromptSubmit`, `SubagentStart`, `SubagentStop`, `Stop`, `Notification`) and incremental byte-offset JSONL transcript tailing across Claude Code, Codex, and Antigravity (`~/.gemini/antigravity-cli/brain/<conversation_id>/.system_generated/logs/transcript.jsonl`).
- 2026-12-16T16:47-0800 Decision: Structure Flutter `#activity` feed and telemetry state using MVI (`AgentActivityIntent` -> pure reducer `reduceAgentActivity` -> immutable `AgentActivityState` + `AgentActivityEffect` stream in `AgentActivityStore`), keeping widget rendering declarative and routing one-shot navigation and error notifications cleanly via effects.
- 2026-12-16T16:47-0800 Decision: Classify `update_steps`, `update_plan`, `todo_write`, and `task_boundary` (including `tool:` and `default_api:` prefixes) as read-only tools in `triage-core::judge_rules`, emit tool-level `permissionOverrides` from `triage-hook` so wrapped `tool:update_steps` permissions are approved consistently, and expand `detect_confirmation_prompt` + Flutter's `approval_prompt_parser` to 18 rows to parse Antigravity's wrapped 6-option `Grant requested permission?` menu into quick-reply chips.
- 2026-12-16T16:47-0800 Decision: Add a sticky `alt` toggle modifier key alongside `ctrl` in `TerminalAccessoryBar` / `TerminalPane` for mobile UIs, supporting accessory buttons, CSI arrow modifier sequences (`ESC [ 1 ; 3 A/B/C/D`), hardware keys, soft IME input, and `Ctrl+Alt` chords.

## Progress
- [x] Create worktree `worktrees/agent-activity-telemetry` branched from `feat/agent-channels` and verify no upstream tracking
- [x] Create devlog `000199` and plan `000199-01`
- [x] Core activity and telemetry types and `update_steps` judge rules (`triage-core`)
- [x] FlatBuffers schema and WebSocket transport (`triage.fbs`, `triage-transport-ws`, Dart generated bindings)
- [x] Antigravity transcript discovery, `ActivityHub`, incremental transcript tailer, and 18-row prompt detection (`triaged`)
- [x] Lifecycle hook support and tool-level `permissionOverrides` (`triage-hook`, `scripts/install.sh`)
- [x] Flutter MVI `AgentActivityStore`, `#activity` live feed, `"Tag"` signal menu cleanup, prompt chips, and sticky `alt` key
- [x] Unit/widget tests and full Rust + Flutter verification
- [ ] Commit, push, and open stacked PR targeting `feat/agent-channels`

## What Changed
- 2026-12-16T14:52-0800 `devlog/000199-feat-agent-activity-telemetry.md`, `devlog/plans/000199-01-agent-activity-telemetry.md`: Initialized branch devlog and Phase 1 plan.
- 2026-12-16T16:47-0800 `crates/triage-core/src/{activity.rs,agent.rs,judge_rules.rs,lib.rs,session.rs,flatbuffers_proto.rs}`, `crates/triage-core/schema/triage.fbs`: Added agent activity events, session token/context/cost telemetry models, `SessionApi` methods, append-only FlatBuffers tables/payloads, and `update_steps` / `update_plan` / `todo_write` / `task_boundary` read-only judge rules.
- 2026-12-16T16:47-0800 `crates/triage-transport-ws/src/{lib.rs,flatbuffers_proto.rs}`, `flutter/triage_client/lib/generated/triage_triage.generated_generated.dart`: Regenerated Dart FlatBuffers bindings and wired JSON + binary WS RPCs (`list_agent_activity`, `list_agent_telemetry`) and push streams (`agent_activity_event`, `agent_telemetry_updated`).
- 2026-12-16T16:47-0800 `crates/triaged/src/{activity.rs,agent_detect.rs,ipc.rs,lib.rs,main.rs,service.rs,session.rs}`: Added `ActivityHub` (500-event ring buffer, judge/hook/attachment recording, incremental JSONL transcript tailer for Claude/Codex/Antigravity), stoppable background transcript poller, Antigravity transcript discovery, IPC lifecycle hook handling, and 18-row `Grant requested permission?` prompt detection.
- 2026-12-16T16:47-0800 `crates/triage-hook/src/main.rs`, `scripts/install.sh`: Added non-blocking `--event` lifecycle hook reporting and tool-level `permissionOverrides`, plus updated hook installation script.
- 2026-12-16T16:47-0800 `flutter/triage_client/lib/{models/agent_activity.dart,state/agent_activity_store.dart,services/triage_websocket_client.dart,main.dart,widgets/chat_workspace.dart,widgets/terminal_accessory_bar.dart,widgets/terminal_pane.dart,terminal/approval_prompt_parser.dart}`: Implemented MVI `AgentActivityStore`, WS telemetry/activity RPCs and event streams, `#activity` live feed UI (default channel), `"Tag"` signal menu replacing `+ack`/`+claim`/`+approved`, 18-row confirmation prompt parsing, and sticky `alt` key on mobile accessory bar.
- 2026-12-16T16:47-0800 `flutter/triage_client/test/{agent_activity_store_test.dart,chat_workspace_test.dart,approval_prompt_parser_test.dart,terminal_accessory_bar_test.dart,mobile_composer_and_chips_test.dart,triage_websocket_client_test.dart,widget_test.dart}`: Added unit, FlatBuffers codec, MVI store, sticky `alt`, prompt parser, and widget tests; verified `flutter analyze` (0 issues), `flutter test --no-pub` (812 passed, 2 skipped), `cargo clippy` (-D warnings), `cargo doc` (-D warnings), and `cargo test --workspace`.

## Commits
- HEAD: feat: add real-time agent activity feed, telemetry, update_steps judging, and mobile alt key
