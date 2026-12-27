# triaged

Persistent daemon process that manages terminal session state, PTY multiplexing, canonical VT performance structures, and local tool-call approval judging for **Triage**, the attention-routing terminal supervisor.

The daemon runs persistently in the background, keeping terminal scrollbacks, layout grids, and active PTY handles alive even when no clients are attached.

It runs on **macOS, Linux, and Windows**. The local control plane uses a Unix
domain socket on macOS/Linux and a named pipe on Windows, and `triaged` can
register itself to start at login on each platform (see
[Running as a background service](#running-as-a-background-service)). Terminal
sessions run on ConPTY on Windows and on a standard PTY elsewhere.

## Installation

```bash
cargo install triaged
```

> **Building from source needs a nightly toolchain on aarch64.** The `cera`
> inference engine behind the session summarizer and approval judge uses unstable NEON intrinsics
> there, and currently requires **1.99.0-nightly or newer** (`nightly-2026-07-08`
> and later). On an older toolchain the build fails inside `cera` with a wall of
> `E0658` errors rather than a clear message. `rustup toolchain install nightly`
> and retry with `cargo +nightly install triaged`. The unstable intrinsics are
> gated to aarch64, so x86-64 does not hit this. Prebuilt binaries below need
> none of this.

Or grab a prebuilt binary instead of compiling: releases after `v0.1.6` attach a
`Triage-cli-<os>-v<version>` archive (`.tar.gz` for macOS/Linux, `.zip` for
Windows) to the
[Releases page](https://github.com/hyeons-lab/triage/releases), containing the
`triaged`, `triage`, `triage-mcp`, and `triage-hook` binaries (unpack it and put them on your
`PATH`). The bundled `triaged` already embeds the web client. Each archive is
signed and checksummed; see [Verifying a download](#verifying-a-download).

> **Architecture.** Each archive is built on its GitHub-hosted runner: the macOS
> binaries are **Apple Silicon (arm64)** (`macos-latest`), Linux and Windows are
> **x86-64**. On a different architecture (e.g. an Intel Mac), install via
> `cargo install` instead.

## Running the Daemon

Start the persistent supervisor process in the foreground:

```bash
triaged
```

### Running as a background service

Instead of launching `triaged` by hand, register it to start automatically at
login and run in the background:

```bash
triaged service install     # register + start now + provision agent hooks
triaged service status      # is it installed / running?
triaged service stop        # stop it
triaged service start       # start it again
triaged service uninstall   # stop + remove the registration
```

This installs a **per-user** service that runs inside your login session — so it
can own your interactive terminals and the per-user control socket/pipe — using
each platform's native mechanism:

| Platform | Mechanism | Location |
| -------- | --------- | -------- |
| macOS   | LaunchAgent (`launchctl`)        | `~/Library/LaunchAgents/com.hyeons-lab.triaged.plist` |
| Linux   | systemd user unit (`systemctl --user`) | `~/.config/systemd/user/triaged.service` |
| Windows | Scheduled Task at logon (`schtasks`)   | task `triaged` |

`install` embeds the path of the `triaged` binary you ran, so install from the
binary you want the service to launch (e.g. the one `cargo install triaged`
placed on your `PATH`).

> **Linux: surviving logout.** A systemd `--user` service stops when your last
> session ends. To keep `triaged` running after you log out, enable lingering:
> `loginctl enable-linger $USER` (the `install` step prints this reminder).

---

## Tool-Call Approval Judge

`triaged` includes a built-in security judge for AI agent CLIs (Antigravity, Claude Code, Cline, etc.) running inside Triage sessions. Instead of prompting you for every routine tool call, agent hooks query `triaged` via `triage-hook` before running commands.

Every decision passes through three evaluation tiers:

1. **Layer 1: Deterministic Deny Rules**: Destructive commands (`rm -rf /`, formatting disks), credential exfiltration, and dangerous operations are denied immediately without model invocation.
2. **Layer 2: Deterministic Allow Rules**: Safe inspection commands (`git status`, `ls`, `cargo check`, `npm test`) are instantly auto-approved (<10ms).
3. **Layer 3: Resident Decision Model**: Ambiguous operations are evaluated locally by a Liquid `d1` decision model (`LiquidAI/d1-2B-GGUF` via `cera::d1::D1Engine`), scoring `allow` vs `ask` in a single calibrated forward pass with zero generated tokens.

For full setup, agent hook configs, audit logs, and rules customization, see [`docs/approval-judge.md`](../../docs/approval-judge.md).

---

## Configuration

Triage is configured through `~/.config/triage/config.toml`. All options are optional and carry defaults:

```toml
[general]
default_shell = "/bin/zsh"

[ui]
theme = "catppuccin-mocha"
sidebar_width_percent = 22
group_by = "worktree"        # "worktree", "repo", or "flat"

[remote]
bind = "0.0.0.0:7777"
require_pairing = true

[judge]
enabled = true
default_enabled_per_session = true
timeout_ms = 8000
model = "LiquidAI/d1-2B-GGUF"
quant = "Q4_K_M"
min_allow_confidence_pct = 65
deny_substrings = ["terraform apply"]
allow_commands = ["npm test", "pnpm lint"]

[summarizer]
enabled = true
bundle_id = "LFM2.5-1.2B-Instruct-GGUF"
quant = "Q4_0"
```

For the complete list of configuration options, defaults, and validation rules, see the [Configuration Reference](../../docs/configuration.md).

---

## Web Server & Connecting

`triaged` embeds an HTTP/WebSocket server that, by default, listens on
`0.0.0.0:7777` — all interfaces, so the client can connect from another device
on your LAN/tailnet. Access is gated by device-code + PIN pairing
(`require_pairing`, default true), and the daemon logs a warning at startup when
bound to an unspecified address. A single TCP port serves two things:

- **Web client**: a built-in browser UI is served at `/`. Open
  <http://127.0.0.1:7777> (or `http://<daemon-host>:7777` from another device) to
  attach to your sessions from a browser, no separate install required.
- **WebSocket API**: clients (the web UI, the native desktop/mobile clients, or
  your own integration) attach over `ws://<daemon-host>:7777/ws`.

### Connecting from another device

The default bind (`0.0.0.0:7777`) is already reachable from other devices on your
network. To restrict the daemon to loopback instead, set a narrower bind address
in `~/.config/triage/config.toml`:

```toml
[remote]
bind = "127.0.0.1:7777"   # loopback only; or a specific tailnet IP
require_pairing = true
# tailscale_pair_users = ["you@example.com"]  # SSO pairing (see below)
```

Then point a client at `http://<daemon-host>:7777` (web UI) or
`ws://<daemon-host>:7777/ws` (API). The daemon serves plain HTTP and WebSocket
only: it does not terminate TLS, so front it with a reverse proxy (e.g. Caddy
or nginx) if you need `https`/`wss`. Because the daemon owns live PTYs and
scrollback, you can detach and re-attach from any client without disturbing the
running shells.

> **Pairing requires local CLI approval.** Pairing PINs are never exposed over
> unauthenticated HTTP. To pair a new client, approve its device code securely
> via the CLI on the daemon host (see [Pairing](#pairing)) — or configure
> [Tailscale-identity pairing](#tailscale-identity-pairing) to skip codes
> entirely on a tailnet.

### Prebuilt desktop clients

Besides the browser UI, native desktop clients are published as artifacts on each
GitHub release. Publishing a new `triaged` version automatically creates the
`v<version>` tag, compiles the Flutter client on each platform, and attaches the
builds to the [Releases](https://github.com/hyeons-lab/triage/releases) page:

| Platform | Asset | Contains |
| -------- | ----- | -------- |
| macOS   | `Triage-macos-v<version>.zip`    | `Triage.app` |
| Windows | `Triage-windows-v<version>.zip`  | `triage_client.exe` + DLLs + `data/` |
| Linux   | `Triage-linux-v<version>.tar.gz` | `triage_client` + `lib/` + `data/` |

Download the one for your OS, unpack it, and point it at your daemon's address.

> **These builds carry no OS code-signing certificate.** The macOS client is
> ad-hoc signed; the Windows and Linux clients are unsigned. macOS and Windows
> will warn before running them — follow the per-platform steps below, or build
> from source if you'd rather not bypass those protections.
>
> This is unrelated to the minisign signatures carried by assets from releases
> after `v0.1.6` (see [Verifying a download](#verifying-a-download)). Developer ID
> signing and
> notarization for the macOS client are wired up but conditional — see
> [Release signing](https://github.com/hyeons-lab/triage/blob/main/docs/release-signing.md).

**macOS** — unzip, then open the app. If Gatekeeper blocks it (the download
quarantine flag), clear the flag and retry:

```bash
unzip Triage-macos-v<version>.zip
open Triage.app
# Blocked? Drop the "downloaded from the internet" flag and retry:
xattr -dr com.apple.quarantine Triage.app
open Triage.app
```

Without the terminal you can instead right-click `Triage.app` → **Open** → **Open**
in the dialog (only needed once); if it's still blocked, allow it under **System
Settings → Privacy & Security → Open Anyway**.

**Windows** — unzip and run `triage_client.exe`. SmartScreen may show "Windows
protected your PC" → choose **More info → Run anyway**.

**Linux** — extract and run the binary. A Secret Service provider (e.g.
`gnome-keyring`) must be available for the pairing token to persist:

```bash
tar -xzf Triage-linux-v<version>.tar.gz
chmod +x triage_client
./triage_client
```

---

## Verifying a download

Releases after `v0.1.6` attach a
[minisign](https://jedisct1.github.io/minisign/) signature (`.minisig`) and a
`.sha256` checksum to every asset — the desktop clients above and the CLI
archives alike; releases through `v0.1.6` predate this and have neither.
Download the asset and both sidecars **into the same directory** and run the
commands from there: the `.sha256` records only the asset's basename, so
`sha256sum -c` fails to find it from anywhere else. With `<asset>` your
archive's filename, and `minisign` from your package manager
(`brew install minisign`, `apt install minisign`):

```bash
cd <the directory you downloaded into>
minisign -Vm <asset> -P RWRinpvI8phW62LgDacQlEXg1JqBPZxvWKROZWAqmyToxr7Pw0e534yH
sha256sum -c <asset>.sha256
# macOS has no sha256sum; use: shasum -a 256 -c <asset>.sha256
```

A good signature prints `Signature and comment signature verified` and a trusted
comment of the form `triage release vX.Y.Z`. The public key above is pinned from
[`.github/minisign.pub`](https://github.com/hyeons-lab/triage/blob/main/.github/minisign.pub);
see [Release signing](https://github.com/hyeons-lab/triage/blob/main/docs/release-signing.md)
for the scheme, key custody, and rotation policy.

---

## Pairing

When `require_pairing` is enabled (the default), every client must complete a
one-time PIN exchange before it can attach. This is a device-authorization-style
flow, and the **approval step is performed securely via the CLI on the daemon host**.
To protect multi-user systems where multiple users share the same machine, pairing
PINs are never generated or exposed over unauthenticated HTTP. Approval requires
local IPC with kernel-authenticated peer credentials (`SO_PEERCRED` on Linux,
`getpeereid` on macOS/BSD), ensuring only the user running `triaged` can approve
a pairing request.

1. **Challenge.** A new client connects to `/ws` and sends a `hello` with its
   `client_id` (and a stored token, if it has one). With no valid token the
   daemon treats it as unauthenticated, and the client requests a *pairing
   challenge*. The daemon returns a short-lived `device_code`.
2. **Approve via CLI.** The client displays the device code and the command to run.
   On the machine running the daemon, run:
   ```bash
   triage pair <device-code>
   ```
   (If the device code argument is omitted, `triage pair` prompts for it on standard input).
   The CLI connects to `triaged` over the local control socket. The daemon
   verifies that the caller's effective UID matches the daemon process UID.
   Upon approval, the CLI prints the one-time, **device-bound PIN** and its
   expiration time.
3. **Enter the PIN.** That PIN is typed into the waiting client. The client
   exchanges it (`pair(pin, client_id)`) and the daemon, after verifying the PIN
   is bound to that exact client/device, issues a **bearer token**.
4. **Attach.** The client stores the token and reconnects with
   `hello { client_id, token }`; the daemon authenticates it and the session
   attaches. The token is reused on subsequent launches, so pairing is a
   one-time step per client.

Pairing can be disabled for trusted, isolated setups by setting
`require_pairing = false` under `[remote]`, in which case clients attach without
the PIN exchange.

### Tailscale-identity pairing

For daemons reached over a tailnet, pairing can skip the code/PIN exchange
entirely. List the allowed tailnet users under `[remote]`:

```toml
[remote]
tailscale_pair_users = ["you@example.com"]
```

With a non-empty allowlist the device-code flow is disabled, and the client
pairs with one automatic exchange: it sends `pair_via_tailscale`, the daemon
resolves the caller's tailnet user with the local `tailscale whois`, and
mints the standard pairing token only on an allowlist hit. Identity comes
from tailscaled's answer about the peer — never from the source IP alone —
and every resolution failure denies. `tagged-devices` (the pseudo-login
shared by all tag-owned nodes) can never authorize, and is rejected in
config validation.

Threat notes: tailnet membership is necessary but not sufficient — only
listed users pair. Anyone who can run commands as the daemon user can edit
the allowlist, and a compromised allowlisted node pairs as its owner, so
treat node hygiene as part of the trust boundary. The `tailscale` CLI must
be on the daemon host's `PATH`; without it pairing fails closed.

---

## Update checks

`triaged` periodically asks the release host for the latest published version and
surfaces an "update available" notice — the `triage` TUI shows a one-row banner
naming the newer version. **Nothing is ever downloaded or installed
automatically**; the check is a notification, and upgrading stays your call
(`cargo install triaged`, or a new release archive, followed by
[a handover](#zero-downtime-upgrades-process-handover)).

Defaults, in `~/.config/triage/config.toml`:

```toml
[update]
check = true          # set false to disable the check entirely
interval_hours = 6    # how often to poll; must be > 0
channel = "stable"    # the only channel supported today
```

> The config parser rejects unknown keys, so a typo here is a startup error
> rather than a silently ignored setting.

---

## Zero-Downtime Upgrades (Process Handover)

On Unix-like operating systems (including Linux, WSL, and macOS), `triaged` supports **zero-downtime updates**. This allows you to upgrade the daemon binary or restart the service without dropping active terminal sessions or interrupting running foreground shells.

### How it Works

The upgrade is performed using a robust, low-level **Three-Phase Sync Protocol**:
1.  **Transfer Phase**: The new daemon process is launched and connects to the running old daemon over a Unix Domain Socket, initiating a file descriptor transfer using `SCM_RIGHTS` (`sendmsg`/`recvmsg`). The old daemon passes all active master PTY file descriptors and the bound TCP listening socket directly to the new process.
2.  **Adoption & Sync Phase**: The new daemon adopts the active descriptors, reconstructs the in-memory virtual terminal grids and scrollback history by replaying the session log files, and starts network supervision.
3.  **Teardown Phase**: Once adopted, the new daemon writes a synchronization byte back to the old daemon. The old daemon gracefully drops its session references (without closing the underlying shells), closes its Unix socket, and exits, completing a zero-downtime handover.

### Initiating a Handover

To upgrade or restart the daemon with zero downtime, run:

```bash
triaged reload
```

Or run the successor binary directly with `--handover`:

```bash
triaged --handover
```

### SIGTERM Rescue Handover

If the supervisor stops `triaged` via `SIGTERM` (`launchctl stop`, `systemctl --user stop`, user logout, or standard `kill`), `triaged` does not close PTY masters. Instead, a self-pipe signal handler wakes an internal rescue thread that immediately spawns a detached successor (`triaged --handover`) to adopt all live sessions before the old process exits.

### Windows Support (Handover & Rescue)

The daemon runs natively on Windows: its local control plane uses a named pipe
(`\\.\pipe\triage-<user>`) in place of the Unix domain socket, and terminal
sessions run via `triage-pty-shim.exe` backed by ConPTY (`portable-pty`) and
named output/control pipes. Clients (TUI, MCP, GUI) connect the same way they
do on macOS and Linux.

Zero-downtime upgrade handover (`triaged reload`) and `CTRL_CLOSE_EVENT`
process rescue preserve live Windows sessions across daemon restarts by keeping
per-session `triage-pty-shim.exe` holders alive and re-attaching them via named
pipes. If handover is unavailable or a session stops externally, Triage falls
back to **Session Restore**, preserving session metadata and agent attachments.

## Agent Tracking & Conversation Restore

Each session actor watches its PTY's foreground process for a known AI coding
agent (Claude Code, Codex, Antigravity's `agy`, Muse, Grok). When one holds the
foreground, the daemon records an attachment (agent kind, conversation id,
transcript path, and binary path) against the session and persists it in the
session manifest. Restoring such a session (after a reboot, a daemon kill, or
from history) relaunches the agent resumed into the same conversation instead
of a fresh shell.

Exiting the agent back to the shell clears the attachment, so going back to
the shell and rebooting restores a shell; a session that exits while a
confirmed agent still holds the foreground keeps its attachment across
demotion so restoring it from history resumes the conversation. When the
attachment is provably stale (recorded transcript gone),
or the agent binary fails to spawn, restore falls back to the session's
original launch command: the shell for shell sessions, a fresh agent for
sessions started directly in an agent. A recorded binary that moved degrades
to a `PATH` lookup rather than failing outright. Conversation ids come from
argv when the agent was started with a resume flag, else from transcript
correlation, and only on a single unambiguous candidate, so a wrong guess
never resumes the wrong conversation.

Detection is read-only observation (process names, argv, transcript metadata);
transcript content is never read. Agents behind wrappers (`sudo`, `just`),
inside tmux/screen, on remote hosts, or in the Antigravity IDE (as opposed to
its CLI) are not visible to the foreground check and are not tracked.
Detection currently runs on macOS and Linux; other platforms skip it.

To stop recording new attachments, set `TRIAGE_DISABLE_AGENT_TRACKING` to
anything but empty, `0`, or `false` in the daemon's environment.
Attachments already in the manifest still display and restore until the
agent exits and clears them.
