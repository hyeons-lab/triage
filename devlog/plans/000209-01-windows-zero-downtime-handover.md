# Plan 000209-01 — Windows Zero-Downtime Daemon Handover

## Thinking

On Unix, `triaged` transfers live PTY masters and the HTTP/WS listener across daemon restarts via `SCM_RIGHTS`. On Windows, ConPTY (`CreatePseudoConsole`) returns an `HPCON` that is a user-mode heap pointer rather than a shareable kernel handle, so `DuplicateHandle` fails and closing the owning daemon tears down `conhost.exe` and its child shell.

Decoupling ConPTY ownership into a small per-session `triage-pty-shim.exe` helper process solves this cleanly without relying on undocumented `HPCON` internals:

1. **Security & OS primitives (`windows_security.rs`)**: Owner-only SDDL DACLs for pipes and `live-shims.json`, Job Objects with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` for whole-tree termination, `GetProcessTimes` for PID-reuse detection, `GetNamedPipeClientProcessId` for authenticated peer PID, `WSADuplicateSocketW`/`WSASocketW` (requiring `XP1_IFS_HANDLES`) for zero-gap TCP listener transfer, and `SetConsoleCtrlHandler` for console rescue.
2. **Shim protocol & binary (`pty_shim_proto.rs`, `src/bin/triage_pty_shim.rs`, `windows_shim.rs`)**: Bootstrap credentials over stdin JSON line (never argv/env); two overlapped pipe connections (`Control` then `Output`) governed by a single monotonic `active_generation` and constant-time `auth_token`; dedicated PTY writer thread so stalled child stdin never blocks control RPCs; dedicated PTY reader thread with 4 MiB ring buffer, 5 s detached backpressure grace for zero-drop handovers, newline-aligned drop fallback, and unconditional drain-to-EOF during `Kill` to prevent `ClosePseudoConsole` deadlocks; panic hook writing to `<log_dir>/triage-pty-shim.log`.
3. **Async IPC & 3-phase handover (`ipc.rs`, `handover.rs`, `session.rs`, `main.rs`, `service.rs`)**: Replace `interprocess` with `tokio::net::windows::named_pipe` so every deadline enforces real timeouts and `reject_remote_clients(true)`. Phase 3 flushes logs, sends `Detach { acked_offset }`, and sends `Phase3SessionDelta` right before `HANDOVER_DONE_BYTE` to prevent output duplication during warm-up. Phase-2 abort sends `RevokeHandover` to rotate tokens and bump generations. WS server falls back to 25 ms bind retry if duplicated listener adoption fails.
4. **Crash-reattach & console shutdown rescue (`live-shims.json`, `shutdown.rs`)**: Persist shim descriptors atomically with owner-only ACL under `<log_dir>/live-shims.json`. On cold start (`!has_inherited_sessions` and only after `first_pipe_instance(true)` succeeds), verify `shim_identity` and promote surviving `Historical` sessions back to `Live`. Handle `CTRL_C_EVENT`, `CTRL_BREAK_EVENT`, and `CTRL_CLOSE_EVENT` synchronously inside the handler (3.5 s budget) by flushing, detaching shims, spawning a detached successor, and exiting cleanly.
5. **Packaging, docs, and tests**: Include `triage-pty-shim.exe` in `publish.yml`'s Windows zip, document the Windows upgrade/handover flow in `AGENTS.md`, and add unit + integration tests covering shim attach/detach/revoke/kill/stalled-stdin, clean/aborted two-daemon handover, zero-gap TCP transfer, and crash-reattach.

## Plan

1. Create worktree, devlog, and plan file (`000209-01`).
2. Add `crates/triaged/src/windows_security.rs`, update `crates/triaged/Cargo.toml` (`default-run = "triaged"`, `[[bin]] triage-pty-shim`, `tokio` `io-util`, `windows-sys`) and `lib.rs`.
3. Implement `pty_shim_proto.rs`, `src/bin/triage_pty_shim.rs`, and `windows_shim.rs`.
4. Replace `interprocess` with `tokio::net::windows::named_pipe` in `ipc.rs`, implement Windows handover in `handover.rs` + `ipc.rs` + `session.rs`, wire `main.rs` and `service.rs` (including `DaemonIdentity`, `Shutdown`, atomic `triaged.pid`, `.old.*` cleanup).
5. Implement `<log_dir>/live-shims.json` crash-reattach and Windows `shutdown.rs` console ctrl rescue.
6. Update `.github/workflows/publish.yml` and `AGENTS.md`, add unit and integration tests (`windows_pty_shim.rs`, `windows_handover.rs`), and run `cargo fmt`, `cargo clippy`, `cargo test`, and `cargo run -p triaged -- --help`.
