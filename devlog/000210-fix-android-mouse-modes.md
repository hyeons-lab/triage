# 000210 — fix/android-mouse-modes

## Agent

Antigravity (2026-12-21T22:17-0800)

## Intent

Stack PR #242 on top of the stacked PR #241 (`feat/windows-zero-downtime-handover`), carry forward the daemon mouse-mode fixes that still apply on top of the server cell-sync architecture (`#212..#240`), and suppress unjudged-tool fallback approval chips on the client side when connected to an older daemon predating PR #238.

## Decisions

- Drop `is_mouse_report_sequence` in `ActorState::write_input` whenever `!self.output.is_mouse_grabbed()` before checking `self.is_root_shell_in_foreground()`, closing the Windows gap where the Unix-only foreground shell check always returns `false`.
- Replace the coarse `is_mouse: bool` parameter in `inject_active_terminal_modes` and `SessionHistoryCoordinates` with exact `(mouse_mode, mouse_report_mode)` sourced from `OutputState::mode_tracker` (falling back to `?1000h\x1b[?1006h` only when `terminal.is_mouse_grabbed()` is true with `mode_tracker.mouse_mode() == 0`), so replay never synthesizes unrequested `?1002h` or `?1003h` modes.
- Skip the old `crates/triage-term`, `triage_term_ffi_native.dart`, and `terminal_pane_web.dart` patches because `#212..#240` already replaced `TriageTermEngine` with `TerminalModeTracker` + `ModeStack4` and removed those two Dart files.
- Treat `"tool <name> is not judged"` fallback reasons as non-blocking in `parseApprovalPrompt` when no visible prompt phrase exists on screen, so an older daemon predating PR #238 cannot surface fake `Yes (y) / Always (a) / No (n)` chips that inject `y\r` into live chat input.

## What Changed

- Updated `crates/triaged/src/session.rs`: guarded `ActorState::write_input` to drop mouse reports whenever `!self.output.is_mouse_grabbed()`, added `OutputState::active_mouse_modes`, switched `SessionHistoryCoordinates` and `inject_active_terminal_modes` to exact `(mouse_mode, mouse_report_mode)` injection, and added regression unit tests.
- Updated `flutter/triage_client/lib/terminal/approval_prompt_parser.dart` and `flutter/triage_client/test/approval_prompt_parser_test.dart`: suppressed unjudged-tool fallback approval reasons when no terminal approval phrase is detected and added a unit test covering `tool exit_plan_mode is not judged`.

## Commits

- HEAD — fix(triaged,client): drop inactive mouse reports, preserve exact mouse modes, and ignore unjudged tool approvals
