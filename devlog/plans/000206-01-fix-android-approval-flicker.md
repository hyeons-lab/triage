# 000206-01 - Fix Android Tool-Call Approval Prompt Flicker

## Thinking

When a tool-call approval prompt appears in a session on Android while the soft keyboard is closed:
1. `_buildMobileBottomChrome` mounts `ApprovalChipsBar` (~66px) inside the bottom chrome `Column` below `Expanded(child: TerminalGridView(...))`, shrinking the grid viewport height by ~4 rows.
2. `_effectiveTerminalRowsForViewport` only held `_terminal.viewHeight` when `_isSoftKeyboardOrComposerActive` (`_composerOpen || viewInsets.bottom > 0.5`) was true. With the keyboard closed, shrinking the grid viewport triggered `_handleGridMetricsChanged` -> `sendResizeOut(cols, rows - 4)` (`SIGWINCH`).
3. Agent TUIs clear and redraw on `SIGWINCH`. During a clear/redraw frame, `_syncLiveApprovalPrompt()` observed `parseApprovalPrompt(...) == null` and immediately unmounted `ApprovalChipsBar`, restoring the viewport height by +4 rows and sending another `SIGWINCH`. That loop repeated continuously until the user tapped the lower screen to open the soft keyboard (`viewInsets.bottom > 0.5`), which enabled `_isSoftKeyboardOrComposerActive` row-holding and broke the resize loop.

Holding PTY rows while `ApprovalChipsBar` is active (mirroring keyboard/composer occlusion) and debouncing transient clear frames (180ms, while still clearing immediately on tap in `_handleApprovalChoice` or when `pendingApproval` becomes false with no visible prompt) prevents both `SIGWINCH` bounce and visual chip flicker.

## Plan

1. Add `_retainedApprovalPrompt` and `_approvalClearDebounceTimer` to `_TerminalPaneState` in `terminal_pane.dart` (cleaned up on `dispose()`, session swap, exit, and explicit chip tap).
2. Add `_hasActiveApprovalPrompt` and include it in `_effectiveTerminalRowsForViewport` and `TerminalGridView.keepKeyboardCursorVisible`.
3. Update `_activeApprovalPrompt()`, `_syncLiveApprovalPrompt()`, `initState()`, `didUpdateWidget()`, and `_handleApprovalChoice()` with the 180ms transient-clear hysteresis.
4. Add an Android regression test in `test/mobile_composer_and_chips_test.dart` verifying closed-keyboard approval prompts emit zero PTY resizes, survive transient clear frames, and dismiss cleanly when cleared or tapped.
5. Verify `dart format`, `flutter analyze`, and Flutter tests; commit, push, open stacked PR off `fix/unjudged-tool-hook`, and rebuild + publish `app-release.apk`.
