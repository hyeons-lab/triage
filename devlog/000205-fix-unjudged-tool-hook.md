# 000205 - Fix Unjudged Tool Call Hook Prompts

## Agent
- Gemini (Antigravity) @ triage branch fix/unjudged-tool-hook

## Intent
Stop Antigravity and Claude/agent lifecycle `PreToolUse` hooks from spuriously prompting the user on safe agent planning, lifecycle, coordination, and MCP read/coordination tools (`swarm`, `exit_plan_mode`, `enter_plan_mode`, `StructuredOutput`, `TaskStop`, `Monitor`, `SubagentHandback`, `Agent`, `Workflow`, `mcp__triage__*`) or future unjudged tools, while keeping `triaged` safety rules and model `Ask` gates intact.

## Decisions
- 2026-12-19T16:15-0800 Decision: Branch `fix/unjudged-tool-hook` off `feat/office-3d-engine-ecs` so all recent Virtual Office work stays cleanly stacked under one PR chain.
- 2026-12-19T16:15-0800 Decision: Add `JudgeVerdict::is_unjudged_tool()` as an explicit provenance helper on `JudgeVerdict`, expand `READ_ONLY_TOOLS` in `triage-core::judge_rules` for built-in coordination and Triage MCP tools, defer passively (`{"decision":"allow"}` with no `permissionOverrides`) in `triage-hook` when Antigravity invokes any remaining unjudged tool, and avoid marking unjudged fallback verdicts as blocking approvals in `triaged`.
- 2026-12-19T16:26-0800 Decision: Keep `task_stop` excluded from `READ_ONLY_TOOLS` so existing tests asserting `!is_read_only_tool("task_stop")` hold, while `JudgeVerdict::is_unjudged_tool()` lets Antigravity handle `TaskStop` passively via its own permission policy without granting `permissionOverrides` or forcing a `tool task_stop is not judged` prompt.

## Progress
- [x] Create stacked worktree `worktrees/fix-unjudged-tool-hook` off `feat/office-3d-engine-ecs` and verify no upstream
- [x] Initialize branch devlog and plan `devlog/plans/000205-01-fix-unjudged-tool-hook.md`
- [x] Add `JudgeVerdict::is_unjudged_tool` and expand safe agent tools in `triage-core`
- [x] Update `triage-hook` Antigravity `Ask` deferral for unjudged tools
- [x] Skip blocking approval recording for unjudged tools in `triaged`
- [x] Run `cargo fmt`, `cargo clippy`, and `cargo test`, then build, install, reload `triaged`, and smoke-test `triage-hook`
- [x] Update devlog, commit, push, and open stacked PR

## What Changed
- 2026-12-19T16:15-0800 `devlog/000205-fix-unjudged-tool-hook.md`, `devlog/plans/000205-01-fix-unjudged-tool-hook.md`: Initialized branch devlog and implementation plan.
- 2026-12-19T16:26-0800 `crates/triage-core/src/{judge,judge_rules}.rs`, `crates/triage-hook/src/main.rs`, `crates/triaged/src/{activity,session}.rs`: Added `JudgeVerdict::is_unjudged_tool()`, added safe agent planning/lifecycle/coordination and Triage MCP read/coordination tools (`swarm`, `enter_plan_mode`, `exit_plan_mode`, `StructuredOutput`, `Monitor`, `SubagentHandback`, `Agent`, `Workflow`, `ScheduleWakeup`, `ReadNotifications`, `mcp__triage__*`) to `READ_ONLY_TOOLS` while keeping `task_stop` excluded from `READ_ONLY_TOOLS`, updated Antigravity `encode_response` to emit `{"decision":"allow"}` with no `permissionOverrides` or `reason` on unjudged tools while keeping `ask` for safety rules and model verdicts, and updated `triaged` (`judge_tool_call`, `record_judge_verdict`) not to flag unjudged tools as waiting approvals. Verified `cargo fmt --all -- --check`, `cargo test -p triage-core -p triage-hook -p triaged` (140+2 `triage-core`, 50 `triage-hook`, 624+12+2 `triaged`), `cargo clippy --workspace --all-targets --all-features -- -D warnings`, release install + ad-hoc signing + zero-downtime `triaged reload` (94 live sessions preserved), and stdin smoke tests on `~/.cargo/bin/triage-hook`.

## Commits
- HEAD: fix(judge,hook): allow coordination tools and defer unjudged tools in Antigravity
