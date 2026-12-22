# 000209 — feat/windows-zero-downtime-handover

## Agent

Antigravity (2026-12-21T12:50-0800)

## Intent

Implement zero-downtime daemon handover on Windows so `triaged reload` and daemon upgrades preserve live ConPTY sessions without losing shell state or dropping output, plus zero-gap TCP listener transfer (`WSADuplicateSocketW`), crash-reattach via an owner-only live-shim registry, and Windows console shutdown rescue.

## Decisions

- **Per-session out-of-process PTY shim (`triage-pty-shim.exe`)** declared as a second `[[bin]]` inside `crates/triaged` with `default-run = "triaged"`. On Windows, ConPTY `HPCON` is a user-mode pointer holding internal kernel handles and cannot be transferred via `DuplicateHandle`. Moving `HPCON` ownership into a lightweight shim binary decouples session lifetimes from `triaged.exe` without reverse-engineering undocumented `HPCON_INTERNAL` structs. The shim does not import the `triaged` library crate so heavy deps (`cera`, `hyper`, `tattoy-wezterm-term`, embedded web assets) are not pulled in.
- **Async Windows named pipes (`tokio::net::windows::named_pipe`)** replacing `interprocess` in `triaged`. Win32 synchronous named pipes have no read/write timeouts (`set_read_timeout` was a no-op), which would let a stalled successor wedge `begin_handover()` indefinitely. Tokio overlapped named pipes give real `tokio::time::timeout` deadlines, clean cancellation, and `reject_remote_clients(true)`.
- **Single tightly-scoped `unsafe` Win32 module (`crates/triaged/src/windows_security.rs`)** using `windows-sys` for owner-only named-pipe/file DACLs, Job Objects (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), `GetProcessTimes` birth identity, `GetNamedPipeClientProcessId`, `WSADuplicateSocketW`/`WSASocketW`, and `SetConsoleCtrlHandler`.
- **Phase-3 log-flush + `Detach { acked_offset }` + final watermark delta** to eliminate output duplication across the Phase 1 to Phase 3 warm-up window.
- **`RevokeHandover` credential rotation on Phase-2 abort** to close the split-brain hijack window where a stalled successor later wakes up holding a Phase-1 snapshot.
- **Zero-gap TCP transfer with automatic bind fallback**: `WSADuplicateSocketW` checks `XP1_IFS_HANDLES` and uses the kernel-authenticated peer PID from `GetNamedPipeClientProcessId`; if unavailable or if `tokio::net::TcpListener::from_std` fails, the WS thread automatically falls back to a 25 ms `TcpListener::bind` retry loop.
- **Dedicated PTY writer thread and drain-to-EOF on kill** in the shim so a stalled child stdin never blocks `Detach`/`Kill`/`Status`/`RevokeHandover`, and `ClosePseudoConsole` cannot deadlock on a full output pipe.
- **Scoped owner-only `<log_dir>/live-shims.json`** for crash-reattach, checked only when `!has_inherited_sessions` and after acquiring `first_pipe_instance(true)` so a warming-up handover successor can never hijack a live daemon's shims.

## What Changed

- Added `crates/triaged/src/windows_security.rs` with owner-only DACL + matching `TokenIntegrityLevel` Mandatory Integrity Label descriptors, Job Object (`JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE`), `GetProcessTimes` birth identity, `GetNamedPipeClientProcessId`, `WSADuplicateSocketW`/`WSASocketW` listener duplication (`XP1_IFS_HANDLES` checked), atomic owner-only file writes, and `SetConsoleCtrlHandler` registration.
- Added `crates/triaged/src/pty_shim_proto.rs` (platform-independent framing, `OutputRingBuffer` with newline-aligned drop and `Gap` reporting, `auth_token_eq`) and `crates/triaged/src/bin/triage_pty_shim.rs` (`[[bin]]` with `default-run = "triaged"`, dedicated PTY writer/reader threads, drain-to-EOF on kill, 5 s detached backpressure grace, exit watcher, panic log, and orphan watchdog).
- Added `crates/triaged/src/windows_shim.rs` providing `ShimMasterPty`, `ShimChild`, `ShimPtyReader`, `ShimPtyWriter`, and `WindowsShimHandle` (`detach_and_ack`, `revoke_handover`).
- Replaced `interprocess` in `crates/triaged/src/ipc.rs` with async `tokio::net::windows::named_pipe`, owner-only + `reject_remote_clients(true)` server creation, `bind_grace` retries, `DaemonIdentity`/`Shutdown`/`HandoverProbe` handling, and `handle_handover_server_windows`.
- Updated `crates/triaged/src/handover.rs`, `crates/triaged/src/session.rs`, `crates/triaged/src/main.rs`, `crates/triaged/src/service.rs`, `crates/triaged/src/handover_tests.rs`, and added `crates/triaged/src/shutdown_windows.rs` to support Phase-3 delta detach, `RevokeHandover` credential rotation on abort, `WSADuplicateSocketW` listener transfer with 25 ms bind fallback, cold-start crash-reattach from `<log_dir>/live-shims.json` (only when `!has_inherited_sessions` and after `first_pipe_instance(true)` succeeds), stale `*.exe.old*` cleanup, and synchronous console shutdown rescue (3.5 s budget for `CTRL_C`/`CTRL_BREAK`/`CTRL_CLOSE`, no respawn for `CTRL_LOGOFF`/`CTRL_SHUTDOWN`).
- Updated `.github/workflows/publish.yml` to package `triage-pty-shim.exe` and `AGENTS.md` to document Windows rename-before-replace upgrades.
- Added integration tests in `crates/triaged/tests/windows_pty_shim.rs` and `crates/triaged/tests/windows_handover.rs`.
- Reordered `pipe` before `rt` in `ClientStream` (`ipc.rs`) and `PendingWindowsHandover` (`handover.rs`) so `NamedPipeClient` always drops while its Tokio runtime is still alive, letting `mio` drain IOCP completions during teardown.

## Issues

- **Mandatory Integrity Label on named pipes**: `OwnerOnlySecurityDescriptor` initially set only `D:P(A;;GA;;;<user_sid>)`, which caused access errors when creator integrity level differed from the pipe label; added `S:(ML;;NW;;;<integrity_sid>)` from `TokenIntegrityLevel`.
- **`watch::Sender::send` with no active receivers**: In `triage_pty_shim.rs`, `watch::channel(0)` dropped its initial receiver, so `.send(...)` did not advance the stored value and emitted `OutputFrame::Superseded`; switched to `send_replace(...)`.
- **`ClientOptions::open` outside Tokio reactor**: In `ipc.rs`, `ClientStream::connect` opened the pipe outside `rt.block_on(...)`, panicking with no reactor running; moved the open loop inside `rt.block_on(...)`.
- **ConPTY DSR query**: `cmd.exe /Q /K` under ConPTY emits `\x1b[6n` and waits for `\x1b[1;1R` before rendering output; added DSR reply handling in the shim test harness so lifecycle tests don't stall waiting for cursor position.
- **`mio` Windows `NamedPipe` deferred `CloseHandle`**: Dropping a `NamedPipeClient` cancels pending reads without cancelling writes, leaving `Arc<Inner>` and the Win32 handle open until the Tokio runtime polls IOCP again. In `windows_handover`, sleeping with `std::thread::sleep` outside `rt.block_on` delayed EOF delivery to the daemon until the exact moment the test resumed `rt.block_on` to send `generation + 1`, racing `revoke_aborted_handover()` (`os error 232`). Fixed by sleeping with `tokio::time::sleep(...).await` inside `rt.block_on` and reordering `pipe` before `rt` in `ClientStream` and `PendingWindowsHandover`.
- **Pre-existing `sh -c` tests on Windows**: Three pre-existing tests (`http::history_http_tests::history_http_endpoint_enforces_auth_and_serves_tail_delta_and_backward_pages`, `http::history_http_tests::unpaired_mode_rejects_cross_origin_requests`, and `session::tests::attach_history_cap_limits_the_served_tail`) fail on Windows when Git's `usr\bin` is not in the Windows registry `PATH` because `portable-pty`'s `CommandBuilder` reloads `PATH` from `HKEY_LOCAL_MACHINE`/`HKEY_CURRENT_USER\Environment` instead of the process environment.

## Progress

- 2026-12-21T12:50-0800 — Created worktree `worktrees/windows-zero-downtime-handover` on branch `feat/windows-zero-downtime-handover` (no upstream tracking). Created devlog and plan file.
- 2026-12-21T18:05-08:00 — Completed implementation, verified `windows_pty_shim` (5/5), `windows_handover` (6/6), `triage-pty-shim` (9/9), `triaged` lib (400 passed, 19 ignored, 3 pre-existing `sh -c` skipped), `triaged` bin (12/12), remaining workspace crates and doc-tests, `cargo fmt --all -- --check`, and `cargo clippy --offline --workspace --all-targets --all-features -- -D warnings`.
- 2026-12-21T22:53-08:00 — Rebased onto PR #231 (`3675bda`), added `windows_shim: None` in `handover_preserves_sideband_terminal_modes` (`#[cfg(unix)]`), matched `set_read_timeout` signature (`&mut ClientStream`) on Unix, and restored the `#[cfg(unix)]` `ws::start_websocket_server` call in `crates/triaged/src/main.rs` to clear Linux CI `Format and Lint`.

## Commits

- e615a01 — feat(triaged): add zero-downtime handover on Windows via ConPTY shim
- HEAD — fix(triaged): fix unix build, ws startup, and clippy lints
