# Devlog 000191: feat/swarm-coordination-skill

**Agent:** Gemini @ triage branch `feat/swarm-coordination-skill`

## Intent

Update `skills/triage-coordination/SKILL.md` so it follows the coordinator pattern from AGY's `swarm` skill while covering the `triage-mcp` role templates, remote hosts, parent lifecycle tracking, and `wait_for_sessions` tools introduced in the stack.

## Progress

- [x] Write plan (`devlog/plans/000191-01-swarm-coordination-skill.md`)
- [x] Update `skills/triage-coordination/SKILL.md` (and local `~/.gemini/config/skills/triage-coordination/SKILL.md`)
- [x] Commit skill and devlog updates on `feat/swarm-coordination-skill`
- [ ] Push stacked branches, open PRs, and link the stack with `gh stack`

## What Changed

- `2026-11-16T16:44-0800 skills/triage-coordination/SKILL.md`: Refactored around the swarm-style coordinator workflow (delegate rather than doing worker edits inline, disjoint worktree ownership, lean author + independent verifier sizing, self-contained cold-start briefs, role templates via `list_templates`/`start_session`, remote `host` delegation via `list_hosts`, parent cascade lifecycle via `parent_session_id`/`outlive_parent`, multi-worker blocking via `wait_for_sessions`, stall/loop recovery, and integrate-before-shutdown cleanup).
- `2026-12-11T20:15-0800`: Addressed PR #225 review findings (`skills/triage-coordination/SKILL.md`, `skills/triage-coordination/agents/openai.yaml`, `crates/triage-mcp/README.md`, `devlog/plans/000191-01-swarm-coordination-skill.md`): quoted single-line YAML `description`; omitted local `$TRIAGE_SESSION_ID` `parent_session_id` / `for_inbox_session_id` when targeting remote `host`; clarified suppressed `wake: true` on approval prompts and active-only `session_ids` for level-triggered `wait_for_sessions`; noted 5s wake cooldown, non-bystander `$TRIAGE_SESSION_ID` fallback, direct `wait_for_sessions` mail returns, and template `cwd` rules; synced `agents/openai.yaml` and `crates/triage-mcp/README.md`; and removed the personal home path from plan `000191-01`.

## Decisions

- `2026-11-16T16:44-0800 Decision`: Place the skill update on a new top branch `feat/swarm-coordination-skill` stacked on `fix/smooth-resize-and-redraw` rather than rewriting earlier MCP branches whose artifacts and commit hashes are already packaged.

## Commits

- `a38f487`: `feat(skills): adopt swarm-style coordinator workflow in triage-coordination`
- `HEAD`: `fix(skills): address PR #225 coordination skill review findings`
