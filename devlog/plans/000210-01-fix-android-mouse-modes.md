# Plan 000210-01 — Adapted Mouse-Mode and Unjudged-Tool Approval Fixes

## Thinking

`2026-12-21T22:17-0800`: After stacking PR #231 (`fix/exited-session-restore-loop`) and PR #241 (`feat/windows-zero-downtime-handover`) onto PR #240 (`fix/office-scaling-and-zfighting`), the earlier `crates/triage-term` and legacy Dart files modified by PR #242 are superseded by `#212..#240`'s `TerminalModeTracker` + `ModeStack4` and server cell sync. Two daemon gaps remain in `crates/triaged/src/session.rs`, and the Flutter client can also receive stale `"tool exit_plan_mode is not judged"` fallback reasons from daemons predating PR #238.

## Plan

1. Guard `ActorState::write_input` in `crates/triaged/src/session.rs` to drop `is_mouse_report_sequence` whenever `!self.output.is_mouse_grabbed()`, and add `write_input_drops_mouse_reports_when_mouse_tracking_is_inactive`.
2. Replace `is_mouse: bool` in `SessionHistoryCoordinates` and `inject_active_terminal_modes` with exact `(mouse_mode, mouse_report_mode)` from `OutputState::active_mouse_modes()`, and add `inject_active_terminal_modes_emits_only_active_mouse_modes`.
3. Suppress `"tool <name> is not judged"` fallback reasons in `parseApprovalPrompt` when no visible terminal approval phrase matches, and add a regression test in `approval_prompt_parser_test.dart`.
4. Run `cargo fmt --all -- --check`, `cargo clippy --offline --workspace --all-targets --all-features -- -D warnings`, `triaged --lib` tests, and Flutter analyze/test on the touched Dart files.
5. Commit, force-with-lease push, retarget PR #242 onto `feat/windows-zero-downtime-handover`, and update PR #242 title and body.
