# 000214 - Fix Heredoc Substitutions, Stale Approvals, and Stray Input Injection

## Agent
- Gemini (Antigravity) @ triage branch fix/heredoc-subst-and-approval-prompt

## Intent
Fix the three linked bugs causing false `"unmatched shell command substitution"` prompts on heredoc commands, stale `pending_approval` banners remaining latched after tool execution finishes, and unintended `y\r` injection into active terminal inputs when agreeing without a visible `[y/n]` prompt.

## Decisions
- 2026-12-26T16:52-0800 Decision: Make `extract_command_substitutions` and `sanitize_command_substitutions` in `crates/triage-core/src/judge_rules.rs` share a heredoc-aware scanner (`find_command_substitution_spans` + `find_command_substitution_end`) that handles `'DELIM'` / `"DELIM"` / `\DELIM` / unquoted `DELIM`, ignores apostrophes/quotes/parens inside heredoc bodies while continuing to extract unescaped nested `$(...)` inside unquoted heredocs, and respects outer double quotes around apostrophes.
- 2026-12-26T16:52-0800 Decision: Clear `pending_approval` state via `clear_pending_approval_state_only` on `PostToolUse`, `PostToolUseFailure`, `UserPromptSubmit`, `Stop`, and `TurnCompleted` lifecycle hook events in `crates/triaged/src/session.rs` without emitting synthetic `"Approval cleared"` events, and also handle `PostToolUseFailure` in `crates/triaged/src/activity.rs`.
- 2026-12-26T16:52-0800 Decision: Remove the fallback that synthesized `Yes (y)` (`y\r`) in `flutter/triage_client/lib/terminal/approval_prompt_parser.dart` when no `[y/n]` or numbered prompt exists on screen; return `null` when `pendingApproval` is set with no detected confirmation prompt, return `[Confirm ('\r'), Esc ('\x1b')]` when an interactive phrase appears without explicit `[y/n]`, widen tail scanning to 28 non-empty rows, and allow leading box-drawing borders (`│`, `┃`, `|`) on numbered options.

## Progress
- [x] Create stacked worktree `worktrees/fix-heredoc-subst-and-approval-prompt` off `origin/fix/windows-shim-test-teardown` and initialize devlog/plan
- [x] Implement heredoc-aware command substitution parser and tests in `triage-core`
- [x] Clear stale `pending_approval` on lifecycle hooks in `triaged`
- [x] Update Flutter approval prompt parser and `TerminalPane` input guard
- [x] Verify Rust and Flutter tests/lints, commit, push, and open stacked PR

## What Changed
- 2026-12-26T16:52-0800 `devlog/000214-fix-heredoc-subst-and-approval-prompt.md`, `devlog/plans/000214-01-heredoc-subst-and-approval-prompt.md`: Initialized branch devlog and implementation plan.
- 2026-12-26T16:56-0800 `crates/triage-core/src/judge_rules.rs`: Replaced duplicate non-heredoc loops in `extract_command_substitutions` and `sanitize_command_substitutions` with shared heredoc-aware `find_command_substitution_spans` / `find_command_substitution_end` helpers (`parse_heredoc_start`, `match_heredoc_delimiter_line`, bounded recursion depth 32), fixed outer double-quote apostrophe handling, and added `command_substitution_heredoc_handling` tests.
- 2026-12-26T16:56-0800 `crates/triaged/src/session.rs`, `crates/triaged/src/activity.rs`: Added `clear_pending_approval_state_only` and cleared stale `pending_approval` on `PostToolUse`, `PostToolUseFailure`, `UserPromptSubmit`, `Stop`, and `TurnCompleted` hook events in `report_agent_hook_event`; added `PostToolUseFailure` support in `ActivityHub::record_hook_event` and `lifecycle_hook_events_clear_pending_approval` test.
- 2026-12-26T16:56-0800 `flutter/triage_client/lib/terminal/approval_prompt_parser.dart`, `flutter/triage_client/lib/widgets/terminal_pane.dart`, `flutter/triage_client/test/approval_prompt_parser_test.dart`: Removed the blind `y\r` fallback when no confirmation prompt or `[y/n]` cue is present, widened tail scan to 28 rows, supported box-bordered numbered options, guarded empty `choice.bytes` in `TerminalPane._handleApprovalChoice`, and updated Flutter parser unit tests. Verified `cargo fmt --all -- --check`, `triage-core` lib tests (143 passed), targeted `triaged` lib tests (7 passed), `cargo clippy` (`-D warnings`), `dart format --set-exit-if-changed`, `flutter analyze`, and 13/13 Flutter approval/composer tests.

## Commits
- HEAD: fix(judge,client): parse heredocs in substitutions, clear stale approvals, and avoid blind y injection
