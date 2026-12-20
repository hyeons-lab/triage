# 000205-01 - Fix Unjudged Tool Call Hook Prompts

## Thinking

Reviewing `~/.local/state/triage/triaged.log` showed that the local `triage-hook` and `triaged` binaries already auto-allow `update_steps`, while thousands of recent `PreToolUse` prompts came from unjudged agent runtime and coordination tools returning:
`{"decision":"ask","source":"fallback","reason":"tool <name> is not judged"}`.

Observed unjudged tools include:
- Planning/output: `exit_plan_mode`, `enter_plan_mode`, `StructuredOutput`, `submit_result`, `submit_reminder_decision`, `nothing_to_do`
- Swarm/subagent/task coordination: `swarm`, `Agent`, `Workflow`, `workflow`, `SubagentHandback`, `TaskStop`, `task_stop`, `Monitor`, `monitor`, `ScheduleWakeup`, `ListAgents`, `list_peer_sessions`, `ReadNotifications`
- Triage MCP read/coordination tools: `mcp__triage__chat_send`, `mcp__triage__chat_identity`, `mcp__triage__chat_channels`, `mcp__triage__list_worker_profiles`

For Antigravity (`AgentFormat::Antigravity`), `triage-hook` must always emit a JSON decision (`"allow"` | `"deny"` | `"ask"` | `"force_ask"`). Emitting `"decision": "ask"` for a tool that is outside the judge's domain forces an interactive prompt even when Antigravity itself would have allowed that built-in tool. Returning `{"decision":"allow"}` with no `permissionOverrides` lets Antigravity proceed when its native policy allows it without granting extra permissions or interfering with explicit safety guards (`requires manual approval: ...`), `d1` model `Ask` verdicts, timeouts, or parse errors.

## Plan

1. Add `JudgeVerdict::is_unjudged_tool()` to `crates/triage-core/src/judge.rs` with unit tests.
2. Expand `READ_ONLY_TOOLS` in `crates/triage-core/src/judge_rules.rs` for agent planning, lifecycle, coordination, and Triage MCP read/coordination tools, plus unit tests.
3. Update `encode_response` in `crates/triage-hook/src/main.rs` so `AgentFormat::Antigravity` emits `{"decision":"allow"}` (with no `permissionOverrides` and no `reason`) when `verdict.is_unjudged_tool()` is true, keeping `ask` for safety guards, model verdicts, timeouts, and errors. Add unit tests.
4. Update `judge_tool_call` in `crates/triaged/src/session.rs` and `record_judge_verdict` in `crates/triaged/src/activity.rs` to skip recording blocking approvals when `verdict.is_unjudged_tool()` is true. Add an `activity.rs` unit test.
5. Run `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features -- -D warnings`, and `cargo test -p triage-core -p triage-hook -p triaged`.
6. Build release `triage-hook` and `triaged`, install atomically + `codesign`, run `~/.cargo/bin/triaged reload` (zero-downtime handover), verify handover logs, and smoke-test `~/.cargo/bin/triage-hook` on Antigravity payloads.
7. Update devlog, commit, push, and open stacked PR off `feat/office-3d-engine-ecs`.
