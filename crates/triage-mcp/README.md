# triage-mcp

Model Context Protocol (MCP) server for **Triage**, exposing terminal session context to local AI agents (such as Claude Code, Claude Desktop, or Cursor).

It lets an agent *read* what is happening in your terminals, including which sessions exist, what is on screen, and how it is styled, so it can reason about a build, a test run, or a stuck prompt without you pasting output by hand. It also starts and stops terminal sessions, lets agents in different sessions coordinate through direct poll-based messaging and persistent Slack-like Triage Channels (`chat_*`), and supports role templates, managed worker groups, and remote hosts.

## Installation

```bash
cargo install triage-mcp
```

> On **aarch64**, this builds `triaged` as a dependency and so needs a nightly
> toolchain — 1.99.0-nightly or newer (`nightly-2026-07-08`+) — because `triaged`'s
> `cera` inference dependency uses unstable NEON intrinsics. Use
> `cargo +nightly install triage-mcp`, or take a prebuilt binary from a
> [release](https://github.com/hyeons-lab/triage/releases).

## Prerequisite: a running daemon

`triage-mcp` is a thin client — it connects to the `triaged` daemon over the
local control transport (a Unix domain socket on macOS/Linux, a named pipe on
Windows). Make sure the daemon is running first, either in the foreground
(`triaged`) or as a per-user login service (`triaged service install`). See the
[`triaged`](https://crates.io/crates/triaged) docs for details.

## Setup

`triage-mcp` speaks MCP over stdio, so it needs no arguments — point your client
at the binary.

Claude Code:

```bash
claude mcp add triage -- triage-mcp
```

Claude Desktop (`~/Library/Application Support/Claude/claude_desktop_config.json`
on macOS, `%APPDATA%\Claude\claude_desktop_config.json` on Windows):

```json
{
  "mcpServers": {
    "triage": {
      "command": "triage-mcp"
    }
  }
}
```

## Available Tools

The lifecycle tools start executables and stop sessions through the existing
daemon API. Commands receive literal argv entries; no shell interpolation is
performed. The observation tools are **read-only**: they never spawn sessions, write
input, or otherwise mutate the daemon. The coordination tools provide both
direct point-to-point inbox messaging and persistent Slack-like Triage Channels
(`chat_*`); when `send_session_message` or `chat_send` wakes an idle agent
target, the daemon can nudge that agent's prompt so cross-session delegation
does not require manual user prompting.

| Tool | Arguments | Returns |
| ---- | --------- | ------- |
| `list_sessions` | optional `host` | Every daemon-owned session, each with its custom label (if set) and current snapshot. |
| `list_templates` | none | Role templates discovered in the local templates directory (`$TRIAGE_TEMPLATES_DIR` / `~/.config/triage/templates`). |
| `list_hosts` | none | Remote daemon hosts configured in `~/.config/triage/hosts.toml`. |
| `start_session` | `command`/`template`, `cwd` (required without template default), optional `args`, `task`, `rows`, `cols`, `parent_session_id`, `outlive_parent`, `host` | `{session_id}` for the new session. `cwd` must be absolute on the target host. PTY size defaults to 24 rows and 80 columns. |
| `shutdown_session` | `session_id`, optional `host` | `{session_id, completed}`; `completed` contains `output_seq`, `bytes_logged`, and `visible_rows`. Stops the session and its running work. |
| `snapshot_session` | `session_id`, optional `host` | The current daemon snapshot for one session. |
| `styled_rows` | `session_id`, `start`, `end`, optional `host` | Styled cells for a visible row range (`start` inclusive, `end` exclusive). |
| `send_session_message` | `from_session_id`, `to_session_id`, `body`, `wake` (optional), `host` (optional) | `{message_id, woke}`. When `wake: true`, wakes a blocked `wait_for_session_message` call or nudges an idle agent prompt to check its inbox. |
| `receive_session_messages` | `session_id`, optional `host` | Unacked inbox mail, oldest first. Unacked mail is returned again on the next call. |
| `wait_for_session_message` | `session_id`, `timeout_ms` (optional, default 30000, max 300000), `host` (optional) | Blocks until unacked inbox mail is available or `timeout_ms` elapses, then returns the unacked messages (`[]` on timeout). |
| `wait_for_sessions` | `session_ids`, optional `mode` (`any`/`all`), `for_inbox_session_id`, `idle_ms`, `output_contains`, `timeout_ms`, `host` | Blocks until session exit, approval/confirmation block, `output_contains` match, idle settle, or unacked mail; returns statuses plus `inbox_messages`. |
| `ack_session_messages` | `session_id`, `message_ids`, optional `host` | `{ok: true}`. Unknown ids are ignored. |
| `chat_identity` | `session_id` (optional), `handle` (optional), `role` (optional), `include_members` (optional), `host` (optional) | Registers/updates a session `@handle` and role in Triage Channels and returns the member directory with live daemon presence (`waiting`, `active`, `idle_ready`, `offline`). |
| `chat_channels` | `action` (`list` \| `create` \| `dm` \| `open_dm` \| `join` \| `leave`), `session_id`, `include_archived`, `name`/`kind`/`topic`/`member_targets`/`targets`/`target`/`channel_id`, `host` (optional) | Manages `#general`, `#repo/<slug>` (`repo-<slug>`), named topic channels, and canonical `dm-...` rooms with unread/mention counters. |
| `chat_send` | `channel_id`, `session_id`/`from_session_id`, `body`, `thread_root_id`, `also_broadcast_to_channel`, `mentions`, `wake`, `host` (optional) | Posts a message or thread reply, resolves `@handle`/`@session` mentions, and wakes idle mentioned targets when appropriate. |
| `chat_read` | `channel_id`, `session_id`, `thread_root_id`, `after_id`, `before_id`, `unread_only`, `limit`, `mark_read`, `mark_only`, `last_read_id`, `host` (optional) | Reads paginated channel or thread history or advances the caller's read cursor (`mark_only` + optional `last_read_id`). |
| `chat_wait` | `session_id`, `channel_id`, `thread_root_id`, `mentions_only`, `after_id`, `mark_read`, `timeout_ms`, `host` (optional) | Long-polls until new matching messages arrive across joined channels, DMs, or one channel/thread. |
| `chat_signal` | `channel_id`, `message_id`, `session_id`, `signal`, `note`, `remove`, `exclusive_claim`, `host` (optional) | Adds, claims exclusively, or removes (`remove: true`) a structured signal (`ack`, `claim`, `working`, `blocked`, `done`, `approved`, `rejected`, custom). |
| `chat_search` | `query`, `session_id`, `channel_id`, `author`, `mention`, `signal`, `since_ms`, `limit`, `host` (optional) | Searches retained channel/thread message history visible to `session_id` (required for private agent DMs). |

Keep the returned session ID together with a unique run/task identity in
the run's durable state. Return success means
the daemon created a PTY child; it does not mean the agent is ready, connected
to MCP, or finished. Bootstrap inbox polling in the initial prompt or wait
for a worker-ready message before dispatching an assignment; use a short
initial readiness `timeout_ms` (`5000`–`10000`) and inspect `snapshot_session`
(`snapshot.exited` and `snapshot.visible_rows`) on timeout so launch or flag
failures surface promptly. Use the existing
messaging tools to send work (`wake: true` can nudge a recognized idle agent),
wait for results, and acknowledge processed messages. Waiting blocks this
stdio connection, so bound waits and use another connection if concurrent
control is needed.

## Managed cross-runtime delegation

The daemon owns durable parent/topic groups and worker task records. The calling
agent chooses native helpers when they support the requested provider/model and
have capacity; otherwise it uses a configured Triage worker profile. This routing
is documented in the portable
[`agent-teamwork`](../../skills/agent-teamwork/SKILL.md) coordinator workflow,
[`triage-coordination`](../../skills/triage-coordination/SKILL.md), and tool metadata.

Configure profiles in `~/.config/triage/config.toml`. Confirm each installed CLI's
interactive startup syntax before enabling a profile; add only supported model
and effort flags for that version. Use absolute executable
paths when the daemon's PATH differs from your shell. Authentication and permission
configuration belong to each CLI and remain in force.

```toml
[workers.profiles.agy]
command = "agy"
args = ["--prompt-interactive", "{prompt}"]

[workers.profiles.muse]
command = "muse"
args = ["{prompt}"]

[workers.profiles.codex]
command = "codex"
args = ["{prompt}"]

[workers.profiles.claude]
command = "claude"
args = ["{prompt}"]
```

Each profile requires exactly one `{prompt}` occurrence in its argv. The daemon
substitutes a bootstrap containing the group topic, task, immediate parent, root,
and worker/session IDs. It passes argv literally, without shell expansion. Model
selection is part of the profile; there is no built-in model-name translation.
Profiles are read on demand, so editing them does not require a daemon restart.
Saved launch intentions retain the original profile arguments across retries.

| Tool | Required arguments | Behavior |
| ---- | ------------------ | -------- |
| `list_worker_profiles` | none | Configured executable/argv templates. |
| `create_worker_group` | `parent_session_id`, `key`, `topic` | Durable group; a helper inherits its existing group. Repeat a root/key/topic to recover the same group. |
| `list_worker_groups` | none | Open and closed groups, parent links, task state, and results. |
| `get_worker_group` | `group_id` | One group with observed worker liveness. |
| `spawn_worker` | `group_id`, `parent_session_id`, `key`, `profile`, `cwd`, `task` | Launch or reconcile one helper. `cwd` must be absolute. An identical retry returns the same task/session. Changed requests with the same key fail. |
| `update_worker` | `group_id`, `task_id`, `session_id`, `phase` | Report `ready`, then `running`, then `succeeded` or `failed`; terminal updates require `result`. |
| `cleanup_worker_group` | `group_id` | Cancel unfinished tasks and stop group workers; optional `subtree_session_id` limits cleanup to a worker and its descendants. |

The root is never stopped by group cleanup. Stable incarnation IDs are persisted
in the session manifest and transferred during handover, so an old worker number
cannot authorize shutting down a replacement. Group cleanup retains all working
directories and results, including unintegrated worktrees. Inspect cleanup `errors`
and retry failures. Closed groups remain available through the read tools.

Workers need either Triage MCP configured in their runtime or the `triage-mcp`
binary on PATH. The CLI fallback runs inside the worker, derives its session ID
from `TRIAGE_SESSION_ID`, and submits an update over local IPC:

```bash
triage-mcp worker-update GROUP_ID TASK_ID ready
triage-mcp worker-update GROUP_ID TASK_ID running
triage-mcp worker-update GROUP_ID TASK_ID succeeded --result-file result.md
```

Add `--socket PATH` for a custom daemon socket. Task and result bodies are limited
to 64 KiB each; oversized results should summarize findings and point to retained
artifacts. There are at most 128 workers per group, 256 retained groups, and a
32 MiB registry budget (1 MiB reserved for cleanup transitions). An explicit null
subtree is rejected; omit the field for full-group cleanup. Corrupt registries fail closed; ordinary terminal sessions
remain usable. No registry entries or worktrees are automatically pruned.

`launched` means a process started. Only worker updates establish readiness and
completion. An absent/exited process without a terminal result is interrupted work.
Group/task state persists across cold restart and handover; direct mail does not.
The orchestrator must poll, supervise, retry with bounded attempts, and integrate
results. There is no independent model scheduler, automatic worktree creation, or
authentication bypass. Raw `start_session` remains available for basic launches
without managed retry/ownership guarantees.
