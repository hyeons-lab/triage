# 000207-03 - Fix Jump to Terminal Session Resolution

## Thinking

Clicking "Jump to Terminal" (or "Review Approval" / Whiteboard open-in-new) in the Virtual Office often does nothing because of three compounding issues:

1. `crates/triage-hook/src/main.rs` defines `extract_session_id` to check JSON payload keys (`session_id`, `sessionId`, `conversationId`) before `TRIAGE_SESSION_ID`. Agents running inside real Triage PTY sessions include their own conversation UUID in hook JSON payloads, so judge requests were tagged with conversation UUIDs instead of `TRIAGE_SESSION_ID` (`session-N`), whereas `build_hook_event_report` in the same file already prefers `TRIAGE_SESSION_ID`.
2. `crates/triaged/src/session.rs` passes `request.session_id` straight through in `judge_tool_call` without resolving via `resolve_session_for_hook`, creating desks keyed by conversation UUIDs (and missing per-session judge overrides), whereas `report_agent_hook_event` resolves by ID or unique live `cwd` and previously dropped unresolved external IDs.
3. In Flutter (`main.dart`), `_jumpToChatSession` silently returns when `idx == -1`, `sessionLabelsById` only indexes `remoteSessionId`, and `OfficeDeskNode` does not distinguish Triage-backed sessions from truly external hook sessions (IDE/CLI sessions outside Triage).

Option 1 keeps truly external agents visible in the Virtual Office (with full lifecycle hook updates via `report_agent_hook_event` fallback) while surfacing them clearly in the UI (`External session` disabled button, muted `link_off` icon on Whiteboard, and office focus instead of a dead jump on the Waiting banner), and fixes `TRIAGE_SESSION_ID` + `cwd` resolution so every Triage-backed session jumps cleanly to its terminal.

## Plan

1. Write this plan file in `devlog/plans/000207-03-fix-jump-to-terminal-session-resolution.md`.
2. In `crates/triage-hook/src/main.rs`:
   - Refactor `extract_session_id` to delegate to `extract_session_id_with_env(val, env_session_id)` checking `TRIAGE_SESSION_ID` first, then payload keys, then `SessionId::default()`.
   - Update unit tests to use `extract_session_id_with_env` deterministically and test `TRIAGE_SESSION_ID` precedence.
3. In `crates/triaged/src/session.rs`:
   - In `judge_tool_call`, resolve `request.session_id` and `agent_kind` via `resolve_session_for_hook` before judging overrides, approvals, history, and `activity_hub`, keeping the original `session_id` as fallback for truly external sessions.
   - In `report_agent_hook_event`, fall back to valid `SessionId::new(report.session_id)` when `resolve_session_for_hook` returns `None` so external desks receive `PostToolUse` / `Stop` / `SubagentStart` / `SubagentStop` transitions.
   - Add unit tests verifying `cwd`-based resolution for `judge_tool_call` and lifecycle completion for external sessions.
4. In Flutter (`virtual_office_scene.dart`, `main.dart`, `virtual_office_view.dart`):
   - Add `hasTerminalSession` on `OfficeDeskNode` (`sessionLabelsById.containsKey(item.sessionId)`).
   - Populate `sessionLabelsById` with both `s.remoteSessionId` and non-empty `s.sessionId`.
   - Show a `SnackBar` in `_jumpToChatSession` when `idx == -1`.
   - Render disabled `'External session'` button in `_DeskInspectorCard`, muted `Icons.link_off` in `_WhiteboardBreakdownCard`, and office-focus action in `_WaitingApprovalBanner` when `hasTerminalSession` is `false`.
   - Add scene and widget unit tests.
5. Verify formatting, clippy, Rust tests, Dart formatting, Flutter analyze, and Flutter tests.
6. Update `devlog/000207-fix-office-scaling-and-zfighting.md`, commit, and push to `fix/office-scaling-and-zfighting`.
7. Rebuild and install `triage-hook` and `triaged` (ad-hoc codesign + zero-downtime `triaged reload`), and rebuild/install/relaunch `/Applications/Triage.app` plus refresh `Triage-macos.zip`.
