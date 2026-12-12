# Devlog 000192: fix/tui-side-rail

**Agent:** Antigravity @ triage branch `fix/tui-side-rail`

## Intent

Replace noisy, repetitive entries in the Ratatui TUI side rail (`session-NN * running`, `interactive NxM`, `c system32`, and blank placeholder context lines) with useful per-session identity and activity information sourced from `custom_labels`, git `context`, `agent`, `snippet`, `pending_approval`, and `exited` status.

## Progress

- [x] Create branch worktree `fix/tui-side-rail` off `feat/swarm-coordination-skill`, devlog, and plan
- [x] Sync `custom_label` and background session `snippet` updates in `crates/triage/src/lib.rs`
- [x] Redesign TUI side rail card layout and filtering in `crates/triage/src/main.rs`
- [x] Update and expand TUI unit tests and verify fmt/clippy/doc/tests

## What Changed

- `2026-11-16T19:19-0800 crates/triage/src/lib.rs`: Added `custom_label: Option<String>` to `SessionView`, loaded initial `custom_labels` from `get_rail_layout()` in `attach_existing_sessions`, added `spawn_rail_labels_poller` + `LocalSessionApp::refresh_rail_labels()` for non-blocking live custom-label refreshes in IPC mode, preserved `snippet` and `snippet_detail` across actor push snapshots in `merge_push_snapshot`, and added unit tests covering both paths.
- `2026-11-16T19:19-0800 crates/triage/src/main.rs`: Replaced `session_sidebar_rows` and `session_context_rows` with shared `sidebar_card_fields` formatting:
  - Prioritizes human-readable titles (`custom_label` -> distinct git worktree -> non-default branch -> repo -> meaningful non-system cwd leaf -> agent -> `session_id`) instead of `session-NN`.
  - Removes `running`, `interactive`/`observer`, `cols x rows`, empty placeholder context rows, single-letter `r`/`w`/`b`/`c` path prefixes, and emoji judge badges (using ASCII `[auto]` / `[ask]` only when an agent is active or an explicit override is set, avoiding `*` glyph fallback on Windows).
  - Suppresses bare roots and Windows system directories (`System32`, `SysWOW64`) via cross-platform path parsing (`meaningful_cwd_leaf`).
  - Renders deduplicated ` · `-separated meta (agent, repo, branch) and surfaces `pending_approval_reason` or LLM `snippet` lines with marquee horizontal scrolling on selected cards.
- `2026-12-11T20:20-0800 crates/triage/src/{lib.rs,main.rs}`: Addressed PR #227 review findings: preserved `pending_approval` and `pending_approval_reason` in `merge_push_snapshot` and routed `resize_selected_session`/`resize_sessions` through it so resizes and tab switches do not drop overlaid fields or scroll offsets; upgraded the background rail poller to `spawn_rail_metadata_poller` with wake triggers on `create_session`, clean channel-disconnect shutdown on drop, and per-session `snapshot_session` / `session_judge_policy` overlay refreshes so idle sessions receive async snippets and approval blocks; updated `scrolling_value` to measure `UnicodeWidthChar` display cells; stripped Windows verbatim prefixes (`\\?\`, `\\?\UNC\`, `\\.\`) and gated `windows`/`sysnative` filtering to `<Drive>:\Windows`; synced `session_sidebar_overflows` to actual rendered `sidebar_content_width`; deduplicated `meta` case-insensitively without double-allocating `agent_badge_text`; visually distinguished unselected `pending_approval` titles (`LightRed`) from selected cards; and included the card title in the `F5` Settings header.

## Decisions

- `2026-11-16T19:19-0800 Decision`: Lead non-worktree `main` / `master` git sessions with the repository name rather than the branch name when a repo is present, keeping multiple repos visually distinct in the TUI rail while still promoting feature branches above the repo name.

## Commits

- `f7ff706`: fix(triage): replace noisy TUI side rail placeholders with session identity and activity
- `HEAD`: fix(triage): address PR #227 side rail review findings
