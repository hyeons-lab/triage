# 000213-01 - Windows PTY Shim Test Teardown

## Thinking
On `windows-latest` CI runs, `Test (windows-latest)` passes all unit and integration tests, then logs 6 orphaned `triage-pty-shim` and `conhost` processes in `Cleaning up orphan processes`. On PR #244, `Post Cache Rust build artifacts` and `Post Checkout` failed right before that orphan cleanup step ran.

Three bugs combine to leak those processes during tests:
1. Under `#[cfg(all(windows, test))]`, `spawn_pty_runtime` in `crates/triaged/src/session.rs` uses `spawn_windows_shim_runtime` whenever `triage-pty-shim.exe` sits next to `target/debug/deps/`. Because `triage-pty-shim.exe` is launched detached (`CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP`) to survive daemon restarts, it does not die automatically when the test executable exits.
2. `SessionActor::drop` sends `ActorCommand::Shutdown` without waiting for the response channel (`drop(rx)`). Tests that drop `SessionManager` without calling `shutdown_session` often terminate before the actor worker sends `ControlRequest::Kill`.
3. `TRIAGE_SHIM_TEST_ORPHAN_TIMEOUT_MS` is only set in the external integration tests, not unit tests. Worse, in `crates/triaged/src/bin/triage_pty_shim.rs`, `handle_control` exits on pipe EOF without marking the shim detached (`ring.output_attached = false`, `last_detached_at = Some(...)`), while `handle_output` blocks waiting on output from an idle shell and never observes pipe EOF until new bytes are written. Thus even when `orphan_timeout` is enabled, an abrupt disconnect leaves `attached = true` forever.

Waiting up to 2s on `SessionActor::drop` under `#[cfg(windows)]` fixes normal test teardown synchronously. Tracking `active_control_id` and marking the shim detached when the current Control connection drops, plus defaulting `test_orphan_timeout_ms` to 5,000 ms under `#[cfg(test)]`, ensures even leaked `Arc<SessionManager>` handles cannot leave idle shims behind on CI runners.

## Plan
1. `crates/triaged/src/session.rs`: Wait up to 2s in `SessionActor::drop` under `#[cfg(windows)]` for `ActorCommand::Shutdown` completion; add `#[cfg(windows)]` test `dropping_session_manager_terminates_windows_pty_shim`.
2. `crates/triaged/src/bin/triage_pty_shim.rs`: Add `active_control_id: AtomicU64` to `ShimState`, assign a monotonic ID per accepted Control attachment, and on `handle_control` exit for the active generation and control ID mark `output_attached = false`, populate `detached_since` and `last_detached_at`, and notify output waiters.
3. `crates/triaged/src/windows_shim.rs`: Default `test_orphan_timeout_ms` to `Some(5_000)` under `#[cfg(test)]` when `TRIAGE_SHIM_TEST_ORPHAN_TIMEOUT_MS` is unset.
4. `crates/triaged/tests/windows_pty_shim.rs`: Parameterize `spawn_test_shim` with `orphan_timeout_ms` and add `shim_orphan_timeout_exits_when_idle_after_abrupt_control_disconnect`.
5. Run `cargo fmt --check`, `cargo clippy`, and `triaged` tests, commit, push to `fix/windows-shim-test-teardown`, open a stacked PR targeting `fix/office-live-telemetry-and-activity`, and verify CI.
