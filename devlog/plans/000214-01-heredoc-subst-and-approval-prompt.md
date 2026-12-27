# 000214-01 - Heredoc Substitutions, Stale Approvals, and Stray Input Injection

## Thinking
Three bugs chain together to produce spurious `"unmatched shell command substitution"` prompts, force the user to dismiss an approval bar even when nothing is prompting on screen, and inject `y\r` into an active shell or chat input when tapping Yes:
1. `extract_command_substitutions` and `sanitize_command_substitutions` in `crates/triage-core/src/judge_rules.rs` scan inside `$(...)` for quotes and parens without understanding heredocs (`<<'EOF' ... EOF`). Markdown or code inside `gh pr create --body "$(cat <<'EOF' ... ' ... EOF)"` with an odd apostrophe flips `inner_in_single = true`, skips the real closing `)`, and short-circuits to `"unmatched shell command substitution"`.
2. `report_agent_hook_event` in `crates/triaged/src/session.rs` never clears `pending_approvals` when `PostToolUse`, `PostToolUseFailure`, `UserPromptSubmit`, or `Stop` arrives, leaving `pending_approval = true` on `SessionSnapshot` until manual input or another allow/deny verdict. `activity.rs` also didn't recognize `PostToolUseFailure`.
3. `parseApprovalPrompt` in `flutter/triage_client/lib/terminal/approval_prompt_parser.dart` synthesizes `Yes (y)` (`y\r`) as a fallback whenever `pendingApproval == true` even when no `[y/n]` prompt or numbered menu is visible on the terminal screen.

## Plan
1. Unify `extract_command_substitutions` and `sanitize_command_substitutions` in `crates/triage-core/src/judge_rules.rs` around heredoc-aware span scanning (`parse_heredoc_start`, `match_heredoc_delimiter_line`, `find_command_substitution_end`, `find_command_substitution_spans`) with unit tests covering single-quoted heredocs with apostrophes/unclosed parens, unquoted vs quoted nested `$(rm -rf /)`, outer double-quoted apostrophes, and real unmatched `$(`.
2. Add `clear_pending_approval_state_only` in `crates/triaged/src/session.rs`, invoke it on tool completion / prompt / stop lifecycle hooks in `report_agent_hook_event`, handle `posttoolusefailure` in `crates/triaged/src/activity.rs`, and add a regression test.
3. Update `flutter/triage_client/lib/terminal/approval_prompt_parser.dart` to remove blind `y\r` fallback, require a visible confirmation prompt or `[y/n]`/`[y/n/a]`/`press enter` cues in `pendingApprovalReason`, support box borders and 28-row tail windows, guard empty bytes in `terminal_pane.dart`, and update Flutter tests.
4. Run Rust and Flutter formatters, analyzers, clippy, and tests, update devlog, commit, push, and open stacked PR.
