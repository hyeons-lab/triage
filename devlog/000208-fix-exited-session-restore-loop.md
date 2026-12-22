# Devlog: Fix Exited Session Auto-Restore Loop

- **Agent:** Antigravity (Gemini 4 Neon) @ triage branch fix/exited-session-restore-loop
- **Intent:** Stop cleanly exited agent sessions (for example running `/exit` inside `agy`) from appearing frozen and silently auto-restoring back into the same agent conversation in `Triage.app` and `triaged`.

## Decisions

- `2026-12-14T14:58-0800` Separate clean child exit handling (`status.success()`) in `triaged` from crash/daemon-kill recovery: keep crash/handover/daemon-restart `AgentAttachment` preservation intact while clearing `agent` when the child exits with status `0`, so manual restore returns to the launch baseline instead of re-resuming an exited agent.
- `2026-12-14T14:58-0800` Distinguish live-exited sessions (`SessionVm.exitedLive`) from post-restart historical sessions in `flutter/triage_client`: keep automatic restore on attach for historical sessions while blocking automatic restore for live-exited sessions until the user clicks `Restart` in an explicit `"Session exited"` workspace banner (with `Close` alongside it).
- `2026-12-14T15:39-0800` Address PR #231 review (`AdoptedChild` handover trade-off): keep `status.success()` clearing `AgentAttachment` even when wrapped in `AdoptedChild` after a daemon handover, because POSIX reparenting prevents inspecting child wait status and suppressing it would break `/exit` cleanup on every post-handover session (while daemon crash/reboot recovery still preserves attachments because it never enters `reap_child`).

## What Changed

- `2026-12-14T15:05-0800` `crates/triaged/src/session.rs`: Added `clean_exit: Arc<AtomicBool>` across `SessionActor` and `ActorState`, updated `ActorState::reap_child` to record clean status-0 exits (`status.success()`) and flush `None` through `agent_update_tx`, guarded `flush_actor_agent_updates`, `agent_for`, `ManagedSession::persisted`, `serialize_active_sessions`, and `demote_dead_live_session` Phase 3 on `actor.clean_exit()`, and added `clean_exit_clears_agent_attachment_and_restores_shell_baseline` and `clean_exit_after_confirmed_agent_clears_attachment_on_restore` unit tests.
- `2026-12-14T15:05-0800` `flutter/triage_client/lib/main.dart`, `flutter/triage_client/test/widget_test.dart`: Added `SessionVm.exitedLive` and `restarting`, marked live exits on `Exited` events and live-to-exited `ResyncRequired` snapshots, gated automatic `restoreSession` in `_loadDaemonSession` and `_refreshSessionSnapshot` behind `!exitedLive` unless `forceRestore: true`, added `_restartExitedSession` and an explicit `"Session exited"` banner (`Restart` and `Close`) in `SessionWorkspace`, and added widget tests.
- `2026-12-14T15:39-0800` `crates/triage-core/`, `crates/triaged/`, `crates/triage/`, `crates/triage-mcp/`, `crates/triage-transport-ws/`: Exposed `exited_live: bool` on `SessionSnapshot` (JSON, FlatBuffers schema + regenerated Dart bindings, HTTP history metadata), applied `actor.clean_exit()` in Phase 1 of `demote_dead_live_session`, added debug tracing for discarded late agent updates, documented the `AdoptedChild` trade-off, and added `non_zero_exit_preserves_agent_attachment_across_snapshot_and_restore`, `serialize_active_sessions_clears_agent_on_clean_exit_and_preserves_on_running`, and `exited_live_distinguishes_live_exited_actor_from_historical_session` tests.
- `2026-12-14T15:39-0800` `flutter/triage_client/lib/services/triage_websocket_client.dart`, `lib/main.dart`, `test/widget_test.dart`: Preserved `forceRestore` across coalesced `_refreshSessionSnapshot` runs via `_refreshForceRestoreFollowUp` and awaited in-flight refreshes via `_refreshCompletions` in `_restartExitedSession`, wired `exited_live` into lazy-load and snapshot apply paths, moved `exitedLive` updates atomically into `_applySnapshotToSession`, surfaced `Restart` failures in the exited banner, gated `Restart` on `session.isRemote`, unified `isExited` checks in `SessionWorkspace`, and added four widget tests.
- `2026-12-21T22:51-0800` `crates/triaged/src/session/workers/tests.rs`, `crates/triaged/src/session.rs`: Added `clean_exit` to `lifecycle_install_fake_actor`'s `SessionActor` initializer and added `instance_id`, `parent_session_id`, and `outlive_parent` to the two `#[cfg(unix)]` `PersistedSession` test initializers missed during the rebase onto PR #240.

## Commits

- `f18384b`: `fix(session): clear agent attachment on clean exit and stop auto-restoring live-exited sessions`
- `e6b8e2d`: `fix(session): address PR #231 review findings for exited session lifecycle`
- `HEAD`: `fix(triaged): populate rebased struct fields in unix tests`

## Progress

- [x] Created `worktrees/exited-session-restore-loop` on `fix/exited-session-restore-loop`, plan `devlog/plans/000208-01-exited-session-restore-loop.md`, and devlog `devlog/000208-fix-exited-session-restore-loop.md`.
- [x] Implement clean-exit agent clearing and tests in `crates/triaged/src/session.rs`
- [x] Implement `exitedLive` restore gate, exited banner, and widget tests in `flutter/triage_client`
- [x] Run full Rust (`./scripts/bump-version.sh --check`, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --locked`, `cargo test --workspace --all-features --locked`: `858` passed, `0` failed, `1` ignored) and Flutter (`dart format --output=none --set-exit-if-changed`, `flutter analyze`: `No issues found!`, `flutter test --no-pub`: `845` passed, `0` failed, `2` skipped) verification suites
- [x] Commit, push, and open PR against `main`
- [x] Address PR #231 review findings and re-run full validation (`./scripts/generate-dart-flatbuffers.sh --check`, Rust `862` passed / `0` failed / `1` ignored, Flutter `849` passed / `0` failed / `2` skipped)
- [x] Populate rebased struct fields in `SessionActor` and `#[cfg(unix)]` `PersistedSession` test initializers to fix Linux CI `Format and Lint`
