# 000206 - Fix Android Tool-Call Approval Prompt Flicker

## Agent
- Gemini (Antigravity) @ triage branch fix/android-approval-flicker

## Intent
Eliminate the non-stop screen flicker on Android when a tool-call confirmation prompt appears while the soft keyboard is closed.

## Decisions
- 2026-12-19T18:21-0800 Decision: Extend `TerminalPane` PTY row-hold in `_effectiveTerminalRowsForViewport` and `keepKeyboardCursorVisible` to include active mobile approval chips (`_hasActiveApprovalPrompt`), and add a 180ms transient-clear hysteresis timer (`_approvalClearDebounceTimer` + `_retainedApprovalPrompt`) in `_syncLiveApprovalPrompt` so temporary TUI redraw clear frames never unmount and remount `ApprovalChipsBar` or bounce `SIGWINCH`.

## Progress
- [x] Create stacked worktree `worktrees/fix-android-approval-flicker` off `fix/unjudged-tool-hook` and verify no upstream
- [x] Initialize branch devlog and plan `devlog/plans/000206-01-fix-android-approval-flicker.md`
- [x] Update `TerminalPane` mobile approval row-hold and transient-clear hysteresis
- [x] Add Android regression test and run Flutter analyze/tests
- [x] Update devlog, commit, push, open stacked PR, and publish updated Android release APK

## What Changed
- 2026-12-19T18:21-0800 `devlog/000206-fix-android-approval-flicker.md`, `devlog/plans/000206-01-fix-android-approval-flicker.md`: Initialized branch devlog and implementation plan.
- 2026-12-19T18:23-0800 `flutter/triage_client/lib/widgets/terminal_pane.dart`, `flutter/triage_client/test/mobile_composer_and_chips_test.dart`: Added `_hasActiveApprovalPrompt`, `_retainedApprovalPrompt`, and 180ms `_approvalClearDebounceTimer` in `_TerminalPaneState`; extended `_effectiveTerminalRowsForViewport` and `TerminalGridView.keepKeyboardCursorVisible` to hold PTY rows while mobile approval chips are visible (even when the soft keyboard is closed) and survive transient TUI redraw clears without `SIGWINCH` bounce; cleared immediately on explicit chip tap (`_handleApprovalChoice`), session exit/swap, or false `pendingApproval`. Added Android regression test and verified `dart format --output=none --set-exit-if-changed`, `flutter analyze` (0 issues), and `flutter test` (19/19 across `mobile_composer_and_chips_test.dart`, `approval_prompt_parser_test.dart`, `terminal_pane_ime_test.dart`, and `terminal_controller_refit_test.dart`).

## Commits
- HEAD: fix(mobile): prevent Android approval chips from triggering PTY resize flicker
