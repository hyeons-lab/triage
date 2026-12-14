# 000208-01 Exited Session Auto-Restore Loop

## Thinking

`2026-12-14T14:58-0800`: When running `/exit` inside an `agy` session managed by `Triage.app`, `triaged` logged `session child is gone` (`status.success()`), yet kept `agent: Some(AgentAttachment)` on the live/demoted session because `ActorState::poll_foreground_agent` deliberately skips emitting a `None` detach once `output_closed` / `exited` is true. Meanwhile, in `flutter/triage_client/lib/main.dart`, receiving `SessionEvent::Exited` marked `session.isExited = true` without preventing subsequent `_loadDaemonSession` or `_refreshSessionSnapshot` paths (such as re-selecting a tile or reconnecting) from calling `restoreSession`, and `SessionWorkspace` rendered no exited banner or Restart/Close actions. As a result, reselecting or refreshing the exited session called `restore_session` -> `demote_dead_live_session`, preserved the stale `agent` attachment, and relaunched `agy --continue`.

Splitting the fix cleanly across daemon and client:
1. Daemon (`crates/triaged/src/session.rs`): Distinguish clean child exits (`status.success()`) from abnormal kills/crashes (`clean_exit: Arc<AtomicBool>`), notify `agent_update_tx` with `None` immediately on clean exit, and guard all live `agent` readers/writers (`flush_actor_agent_updates`, `agent_for`, `ManagedSession::persisted`, `serialize_active_sessions`, and `demote_dead_live_session` Phase 3) so a clean exit never re-resumes the exited agent on manual restore.
2. Client (`flutter/triage_client/lib/main.dart`): Track `exitedLive` on `SessionVm`, set it on live `Exited` / live-to-exited `ResyncRequired` transitions (preserving automatic restore for post-restart `Historical` sessions), gate automatic `restoreSession` behind `!exitedLive` unless `forceRestore: true` (triggered explicitly by a `"Session exited"` banner's `Restart` button), and expose `Close` directly from that banner.

## Plan

1. **Daemon (`crates/triaged/src/session.rs`)**:
   - Add `clean_exit: Arc<AtomicBool>` to `SessionActor` and `ActorState`, initialize in `SessionActor::spawn_from_parts`, expose `SessionActor::clean_exit(&self) -> bool`.
   - In `ActorState::reap_child`: return early if `self.exited`, and on `Ok(Some(status))` where `status.success()`, store `clean_exit = true` before setting `self.exited = true` and enqueue `(session_id, (last_activity_ms, None))` on `agent_update_tx`.
   - Guard `flush_actor_agent_updates`, `agent_for`, `ManagedSession::persisted`, `serialize_active_sessions`, and `demote_dead_live_session` Phase 3 with `actor.clean_exit()` (leaving Phase 1's `persisted.agent = live_agent` gate intact).
   - Add `clean_exit_clears_agent_attachment_and_restores_shell_baseline` and `clean_exit_after_confirmed_agent_clears_attachment_on_restore` unit tests (`#[cfg(unix)]`).

2. **Flutter Client (`flutter/triage_client/lib/main.dart`)**:
   - Add `exitedLive` and `restarting` flags on `SessionVm`.
   - Set `exitedLive = true` on `Exited` events and live-to-exited `ResyncRequired` snapshots.
   - Gate auto-restore in `_loadDaemonSession` and `_refreshSessionSnapshot` behind `!exitedLive` (or `forceRestore: true`), keeping `_PendingInput` clear and preventing exited sessions from falling through to `resizeSession`.
   - Add `_restartExitedSession` and render the `"Session exited"` banner with `Restart` and `Close` actions in `SessionWorkspace`.
   - Add widget tests verifying live `Exited` banner visibility, auto-restore suppression on rail reselection, `Restart` action, and `Close` dialog launch.

3. **Verification & Delivery**:
   - Run `./scripts/bump-version.sh --check`, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --locked`, `cargo test --workspace --all-features --locked`.
   - Run `dart format` / `--set-exit-if-changed` on modified Dart files, `flutter analyze`, `flutter test --no-pub`, and em-dash check.
   - Update devlog, commit, push to `origin HEAD:refs/heads/fix/exited-session-restore-loop`, and open a PR against `main`.
