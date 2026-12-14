# Devlog: Fix Exited Session Auto-Restore Loop

- **Agent:** Antigravity (Gemini 4 Neon) @ triage branch fix/exited-session-restore-loop
- **Intent:** Stop cleanly exited agent sessions (for example running `/exit` inside `agy`) from appearing frozen and silently auto-restoring back into the same agent conversation in `Triage.app` and `triaged`.

## Decisions

- `2026-12-14T14:58-0800` Separate clean child exit handling (`status.success()`) in `triaged` from crash/daemon-kill recovery: keep crash/handover/daemon-restart `AgentAttachment` preservation intact while clearing `agent` when the child exits with status `0`, so manual restore returns to the launch baseline instead of re-resuming an exited agent.
- `2026-12-14T14:58-0800` Distinguish live-exited sessions (`SessionVm.exitedLive`) from post-restart historical sessions in `flutter/triage_client`: keep automatic restore on attach for historical sessions while blocking automatic restore for live-exited sessions until the user clicks `Restart` in an explicit `"Session exited"` workspace banner (with `Close` alongside it).

## What Changed

- `2026-12-14T15:05-0800` `crates/triaged/src/session.rs`: Added `clean_exit: Arc<AtomicBool>` across `SessionActor` and `ActorState`, updated `ActorState::reap_child` to record clean status-0 exits (`status.success()`) and flush `None` through `agent_update_tx`, guarded `flush_actor_agent_updates`, `agent_for`, `ManagedSession::persisted`, `serialize_active_sessions`, and `demote_dead_live_session` Phase 3 on `actor.clean_exit()`, and added `clean_exit_clears_agent_attachment_and_restores_shell_baseline` and `clean_exit_after_confirmed_agent_clears_attachment_on_restore` unit tests.
- `2026-12-14T15:05-0800` `flutter/triage_client/lib/main.dart`, `flutter/triage_client/test/widget_test.dart`: Added `SessionVm.exitedLive` and `restarting`, marked live exits on `Exited` events and live-to-exited `ResyncRequired` snapshots, gated automatic `restoreSession` in `_loadDaemonSession` and `_refreshSessionSnapshot` behind `!exitedLive` unless `forceRestore: true`, added `_restartExitedSession` and an explicit `"Session exited"` banner (`Restart` and `Close`) in `SessionWorkspace`, and added widget tests.

## Commits

- `HEAD`: `fix(session): clear agent attachment on clean exit and stop auto-restoring live-exited sessions`

## Progress

- [x] Created `worktrees/exited-session-restore-loop` on `fix/exited-session-restore-loop`, plan `devlog/plans/000198-01-exited-session-restore-loop.md`, and devlog `devlog/000198-fix-exited-session-restore-loop.md`.
- [x] Implement clean-exit agent clearing and tests in `crates/triaged/src/session.rs`
- [x] Implement `exitedLive` restore gate, exited banner, and widget tests in `flutter/triage_client`
- [x] Run full Rust (`./scripts/bump-version.sh --check`, `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets --all-features --locked -- -D warnings`, `RUSTDOCFLAGS="-D warnings" cargo doc --workspace --all-features --no-deps --locked`, `cargo test --workspace --all-features --locked`: `858` passed, `0` failed, `1` ignored) and Flutter (`dart format --output=none --set-exit-if-changed`, `flutter analyze`: `No issues found!`, `flutter test --no-pub`: `845` passed, `0` failed, `2` skipped) verification suites
- [x] Commit, push, and open PR against `main`
