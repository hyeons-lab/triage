# 000213 - Fix Windows PTY Shim Test Teardown

## Agent
- Gemini (Antigravity) @ triage branch fix/windows-shim-test-teardown

## Intent
Prevent `triage-pty-shim.exe` and `conhost.exe` child processes spawned during `triaged` Windows tests from leaking as orphans after the test binary exits, which caused runner cleanup warnings and `Post Cache` / `Post Checkout` failures on `windows-latest`.

## Decisions
- 2026-12-26T11:26-0800 Decision: Wait up to 2 seconds in `SessionActor::drop` on `#[cfg(windows)]` for `ActorCommand::Shutdown` so `ActorState::shutdown` delivers `ControlRequest::Kill` to detached `triage-pty-shim.exe` processes before `Drop` returns.
- 2026-12-26T11:26-0800 Decision: Track `active_control_id` on `ShimState` in `triage_pty_shim.rs` and mark the shim detached (clearing `output_attached` and setting `detached_since` / `last_detached_at` via `get_or_insert` while notifying waiters) when the active Control handler exits, so an abrupt control-pipe close starts the orphan watchdog even while the child shell is idle.
- 2026-12-26T11:26-0800 Decision: Provide a 5-second default `test_orphan_timeout_ms` under `#[cfg(test)]` in `windows_shim.rs` so leaked unit-test shims self-terminate even if a test retains an `Arc<SessionManager>` past exit.

## Progress
- [x] Create stacked worktree `worktrees/fix-windows-shim-test-teardown` off `origin/fix/office-live-telemetry-and-activity`
- [x] Implement Windows shim teardown fixes and regression tests
- [x] Verify formatting, clippy, and tests locally and push stacked PR

## What Changed
- 2026-12-26T11:26-0800 `devlog/000213-fix-windows-shim-test-teardown.md`, `devlog/plans/000213-01-windows-shim-teardown.md`: Initialized branch devlog and implementation plan.
- 2026-12-26T11:30-0800 `crates/triaged/src/session.rs`: Bounded `SessionActor::drop` under `#[cfg(windows)]` with `rx.recv_timeout(Duration::from_secs(2))` after sending `ActorCommand::Shutdown`, and added `#[cfg(windows)]` regression test `dropping_session_manager_terminates_windows_pty_shim`.
- 2026-12-26T11:30-0800 `crates/triaged/src/bin/triage_pty_shim.rs`: Added `active_control_id` tracking on `ShimState` so abrupt `handle_control` exit for the active generation/control connection clears `output_attached`, sets `detached_since` and `last_detached_at`, and wakes `output_notify`.
- 2026-12-26T11:30-0800 `crates/triaged/src/windows_shim.rs`, `crates/triaged/tests/windows_pty_shim.rs`: Added `DEFAULT_TEST_ORPHAN_TIMEOUT_MS` (`Some(5_000)` under `#[cfg(test)]`), parameterized `spawn_test_shim`, and added `shim_orphan_timeout_exits_when_idle_after_abrupt_control_disconnect`. Verified `cargo fmt --all -- --check`, `cargo clippy -p triaged --all-targets --all-features --locked -- -D warnings`, `pty_child_exec` (2 passed), and `inject_active_terminal_modes_emits_only_active_mouse_modes` (1 passed).
- 2026-12-26T11:45-0800 `crates/triaged/tests/windows_pty_shim.rs`: Drained cancelled pipe completions and dropped the `current_thread` Tokio runtime before polling `guard.child.try_wait()`, and added `triage-pty-shim.log` context on timeout panic.

## Issues
- 2026-12-26T11:45-0800 Issue: On PR #245 `Test (windows-latest)`, `dropping_session_manager_terminates_windows_pty_shim` passed and orphaned `triage-pty-shim` / `conhost` processes dropped from 6 to 0, while `shim_orphan_timeout_exits_when_idle_after_abrupt_control_disconnect` timed out because `tokio::runtime::Runtime` was kept alive during the synchronous `try_wait()` poll loop, deferring OS `CloseHandle` on `NamedPipeClient`. Resolution: Wait 50ms for mio completions inside `block_on` and `drop(rt)` before polling `try_wait()`.

## Commits
- 4c31136: fix(windows): tear down orphaned pty shims on actor drop and control disconnect
- HEAD: test(windows): drop tokio runtime before polling shim orphan exit
