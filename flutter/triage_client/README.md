# triage_client

A Flutter-based cross-device remote client for **Triage**, the attention-routing
terminal supervisor.

## Overview

This is the human-interface remote client for Triage. From a single codebase it
targets **Web (PWA), iOS, Android, macOS, Windows, and Linux**. It connects to
the `triaged` daemon over a WebSocket, observes live terminal sessions, and
drives input through Triage's one-writer input-lease model. The pairing token is
kept in secure storage, so the client reconnects on later launches without
re-pairing.

## Features

- **Cross-Platform**: Web, macOS, Windows, Linux, Android, and iOS.
- **Approval Judge Dashboard**: Multi-tab Settings dialog with real-time tool-call audit stream, rule manager, and rail auto-approval toggle switch.
- **Advanced Terminal Emulation**: Synchronized Output mode 2026 support (eliminating cursor jumps), Unicode 11 wide-glyph and emoji rendering, and terminal query response filtering.
- **Multi-Daemon Management**: Switch smoothly between multiple daemons (LAN, Tailscale, localhost) with independent tokens and rail layouts.
- **Responsive Mobile & Desktop Layout**: Adaptive sidebar rail, touch selection with mobile clipboard support, and accessory input row.

## Getting the client

### Prebuilt desktop builds

Native desktop builds (macOS, Windows, Linux) are attached to every
[GitHub release](https://github.com/hyeons-lab/triage/releases) as
`Triage-<os>-v<version>` archives. These builds carry **no OS code-signing
certificate**: the macOS client is ad-hoc signed, and the Windows and Linux
builds are unsigned. macOS and Windows warn before running them — see
[Prebuilt desktop clients](../../crates/triaged/README.md#prebuilt-desktop-clients)
in the `triaged` docs for the per-platform unzip / unquarantine / "Run anyway"
steps. Independently of that, archives from releases after `v0.1.6` are signed
and checksummed; see
[Verifying a download](../../crates/triaged/README.md#verifying-a-download).

### Build from source

Requires the [Flutter SDK](https://docs.flutter.dev/get-started/install)
(stable channel; the project builds with Flutter `3.50.4` / Dart `>=3.14`).

```bash
cd flutter/triage_client
flutter pub get

# Run on a connected device or desktop target:
flutter run -d macos        # or: windows, linux, chrome, <ios/android device id>

# Or produce a release build:
flutter build macos         # or: windows, linux, web, apk, ipa
```

A release Android build also needs the 3D office JNI libraries. From the repo
root, `scripts/build-office-wgpu.sh --android` writes them into the gitignored
`jniLibs/` directory. `flutter build apk --release` fails if those libraries
are missing. Debug and profile builds still run without them and the office
falls back to 2D.

## Connecting to a daemon

On first launch, enter the address of your `triaged` daemon. The field accepts:

- a bare host or IP — `host` → `ws://host:7777/ws`
- `host:port`, or a bracketed IPv6 literal — `[::1]:7777`
- a full URL — `ws://`, `wss://`, `http://`, or `https://` (http→ws, https→wss;
  the path defaults to `/ws` and the port to `7777`)

The default is `ws://127.0.0.1:7777/ws` (a daemon on the same machine).

When the daemon has pairing enabled (the default), the client completes a
one-time device-code + PIN exchange before it can attach: it shows a device
code, you approve it on the daemon host and read back a PIN, and the client
stores the resulting bearer token for future launches. See
[Pairing](../../crates/triaged/README.md#pairing) in the `triaged` docs for the
full flow and the remote/Tailscale approval options.

### Multiple daemons

The client remembers a list of daemons — a machine at home and one at work, say
— and switches between them. The status pill at the top of the session rail
names the daemon you are attached to; tap it to open the daemon manager, where
you can add, rename, re-point, and forget daemons, or switch to another one.

Switching is not lossy. Each daemon gets **its own pairing token and its own
rail order**, so moving between two daemons costs no re-pairing and does not
disturb either one's session layout. Renaming a daemon, or editing its address
when the same machine moves (a new DHCP lease, LAN → Tailscale), keeps its
token — re-pairing is only needed when the address points at a genuinely
different daemon, which rejects the old token and routes to pairing on its own.

Upgrading from a single-daemon build migrates automatically: the address, token,
and rail order you already had become your first daemon entry, so an
already-paired client stays paired.

> On the **web** client this section does not appear. The web UI is served *by*
> its daemon, so that daemon is implied rather than chosen.

> Triage serves plain HTTP/WebSocket and terminates no TLS itself. For `wss://`
> from another device, front the daemon with a reverse proxy (e.g. Caddy or
> nginx), as described in the `triaged` docs.

## Development

```bash
flutter analyze
flutter test
```

Both run in CI (the "Flutter (analyze + test)" job).
