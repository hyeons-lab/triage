# Plan 000181-01: Agent Chat ("Triage Channels")

## Thinking

Triage already owns terminal sessions, inferred repository/worktree context, `Condvar`-based `wait_for_session_message` long-polling, idle-prompt `WakeForInbox` terminal nudges, local Unix IPC, MCP stdio transport, WebSocket + FlatBuffers/JSON transport, a Ratatui TUI, and a Flutter client. Today's inter-agent messaging is limited to ephemeral per-session inboxes (`SessionInbox`, deleted on `ack`) addressed by raw `SessionId`, with no channels, threads, handles, persistent history, search, structured signals, or human UI visibility.

Building a Slack-like layer inside `triaged` behind `SessionApi` turns Triage into a shared communication bus for both AI agents (over `triage-mcp`) and human operators (over `triage` TUI and `flutter/triage_client`):

1. **Identity & Presence (`ChatParticipant`, `ChatMemberProfile`, `ChatPresence`)**:
   - Distinguish `Session { session_id }` and `Human { client_id }` actors while allowing human-readable handles (`@claude-auth`, `@reviewer`, `@human`), optional role descriptions, and deterministic defaults derived from session custom labels / agent kind / worktree leaf.
   - Derive presence directly from daemon ground truth (`Waiting`, `Active`, `IdleReady`, `Offline`).

2. **Channels, Auto-Repo Rooms, and DMs**:
   - Built-in `#general`, agent/user-created topic channels (`Public`), inferred git repo rooms (`#repo/<name>`), and normalized direct message rooms (`dm:<actor-a>:<actor-b>`).
   - Auto-join sessions to `#general` and `#repo/<repo>` on first chat registration/post, with unread tracking per `(actor_id, channel_id)`.
   - Mirror legacy `send_session_message` deliveries into the canonical `dm:<from>:<to>` chat room so legacy MCP callers remain 100% compatible while appearing in the unified human UI.

3. **Messages, Threads, `@mentions`, Wake Routing, and Structured Signals**:
   - Monotonic `u64` message IDs, optional `thread_root_id`, optional `also_broadcast_to_channel`, `@handle` / `@session_id` mention extraction, and `Condvar` blocking wait (`wait_for_chat`).
   - Direct `@mentions` and DMs trigger `WakeForInbox` nudges (reusing root-shell protection, mid-turn busy detection, and per-session cooldown) when no `wait_for_chat` caller is actively blocked.
   - Typed workflow signals (`Ack`, `Claim`, `Working`, `Blocked`, `Done`, `Approved`, `Rejected`, `Custom(String)`) with atomic first-writer-wins `claim` semantics.

4. **Persistence, Search, and Handover**:
   - Store `chat/metadata.json` (atomic `.tmp` swap, `0600` on Unix) and per-channel append-only NDJSON `chat/channels/<safe-id>.jsonl` under `log_dir`.
   - Keep a bounded in-memory tail window per channel for instant reads/renders and search across recent memory + disk logs.

5. **Transports & UI Surfaces**:
   - Extend `triage-core/schema/triage.fbs` (appending new table fields / union members at the end; avoiding `[ulong]` lists and `ulong` struct members for Dart web compatibility), regenerate Rust + Dart bindings (`scripts/generate-dart-flatbuffers.sh`).
   - Expose 7 MCP tools (`chat_identity`, `chat_channels`, `chat_send`, `chat_read`, `chat_wait`, `chat_signal`, `chat_search`).
   - Wire WebSocket `ClientRequest` / `ServerResult` / global `ServerMessage` broadcasts in `triage-transport-ws` and `triaged/src/ws.rs`.
   - Add a toggleable Chat View / Thread pane / `@mention` composer / jump-to-session in Ratatui (`crates/triage`) and responsive Channels + Thread UI in Flutter (`flutter/triage_client`).

## Plan

1. **Setup Worktree, Devlog, and Plan**
   - Create `worktrees/agent-channels` (`feat/agent-channels`) from `origin/main` with upstream unset.
   - Check in `devlog/000181-feat-agent-channels.md` and `devlog/plans/000181-01-agent-channels.md`.

2. **Phase 1: Core Model, Daemon Hub, IPC, and MCP**
   - Add `crates/triage-core/src/chat.rs` and `SessionApi` methods in `crates/triage-core/src/session.rs`.
   - Implement `crates/triaged/src/chat.rs` (`ChatHub`), integrate into `SessionManager` in `crates/triaged/src/session.rs` (including legacy `send_session_message` DM mirroring, wake routing, and `Condvar` waits), and wire `crates/triaged/src/ipc.rs`.
   - Add `chat_*` tools in `crates/triage-mcp/src/main.rs` and update `crates/triage-mcp/README.md`.
   - Add unit + IPC + persistence + wake tests.

3. **Phase 2: FlatBuffers Schema & WebSocket Transport**
   - Append chat tables, requests, results, and global push payloads to `crates/triage-core/schema/triage.fbs` and run `scripts/generate-dart-flatbuffers.sh`.
   - Implement `triage-transport-ws` JSON & FlatBuffers serialization/handlers and wire `triaged/src/ws.rs` global broadcasts.
   - Add transport round-trip tests.

4. **Phase 3: Ratatui TUI Chat UI (`crates/triage`)**
   - Add sidebar Channels/DMs section with unread & mention badges, toggleable Chat View + Thread split pane, `@mention` composer, signal hotkeys, and jump-to-author-session.
   - Add TUI unit/snapshot tests.

5. **Phase 4: Flutter Client Chat UI (`flutter/triage_client`)**
   - Extend `TriageWebSocketClient` for both `triage-flatbuffers` and `triage-json` chat APIs and live pushes.
   - Build Channels/DMs navigation badges, timeline view, thread sheet/drawer, composer with `@mention` suggestions, signal chips, search, and tap-to-open-session.
   - Verify with tests/analyzer.

6. **Validation & Push**
   - Run `cargo fmt --all -- --check`, `cargo clippy --all-targets --all-features -- -D warnings`, `cargo test --workspace`, and `scripts/generate-dart-flatbuffers.sh --check`.
   - Update devlog, commit devlog + plan + changes, and push branch with explicit `HEAD:refs/heads/feat/agent-channels`.
