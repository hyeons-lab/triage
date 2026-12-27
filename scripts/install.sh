#!/usr/bin/env bash
#
# Build and install the triage binaries without ever overwriting a live inode.
#
# Why this script exists
# ----------------------
# The release binaries are adhoc / linker-signed, and macOS caches a binary's
# code directory hash against its *inode*. Writing new bytes into the inode of an
# installed binary — which is exactly what `cp dst` does — leaves that cached
# hash describing content that no longer exists, and the kernel then SIGKILLs
# both the running daemon and every subsequent launch from that path:
#
#   exception:   EXC_CRASH, signal "SIGKILL (Code Signature Invalid)"
#   termination: namespace CODESIGNING, "Launch Constraint Violation"
#
# With the LaunchAgent installed, launchd re-spawns the corpse on a timer, so a
# single bad copy turns into a respawn storm that takes every session with it.
#
# Installing through a temporary file plus rename(2) allocates a *fresh* inode
# and swaps it in atomically, so the signature is evaluated against the bytes
# that are actually there. A running daemon keeps its own (now unlinked) inode
# and is left alone until it is restarted deliberately.
set -euo pipefail

BIN_DIR="${TRIAGE_BIN_DIR:-$HOME/.cargo/bin}"
BINARIES=(triaged triage triage-mcp triage-hook)

usage() {
    cat <<'EOF'
usage: scripts/install.sh

Build the release binaries and install them into $TRIAGE_BIN_DIR
(default: $HOME/.cargo/bin) without overwriting a live inode.

environment:
  TRIAGE_BIN_DIR   destination directory (default: $HOME/.cargo/bin)
EOF
}

case "${1:-}" in
    -h | --help) usage; exit 0 ;;
    "") ;;
    *) usage >&2; exit 2 ;;
esac

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"

die() { echo "error: $*" >&2; exit 1; }

staged=""
# `return 0` is load-bearing: as the last command of an EXIT trap under `set -e`,
# a failing `[[ -n "" ]]` would become the script's exit status and report a
# successful install as a failure.
cleanup() {
    [[ -n "$staged" ]] && rm -f "$staged"
    return 0
}
trap cleanup EXIT

echo "==> Building release binaries"
cargo build --release --locked --manifest-path "$ROOT/Cargo.toml"

mkdir -p "$BIN_DIR"

for binary in "${BINARIES[@]}"; do
    src="$ROOT/target/release/$binary"
    [[ -f "$src" ]] || die "missing build output: $src"

    dst="$BIN_DIR/$binary"
    # The staging file must live in the destination directory: rename(2) is only
    # atomic within a single filesystem, and $BIN_DIR may well be on a different
    # one from the build tree.
    staged="$(mktemp "$dst.XXXXXX")"
    cp "$src" "$staged"
    chmod 755 "$staged"

    # Explicit ad-hoc codesign on macOS before moving
    if [[ "$(uname -s)" == "Darwin" ]]; then
        codesign -s - -f "$staged" >/dev/null 2>&1 || true
    fi

    # Atomic replace: $dst becomes a brand-new inode, never a rewritten one.
    mv -f "$staged" "$dst"
    staged=""

    # Verify signature
    if [[ "$(uname -s)" == "Darwin" ]]; then
        codesign -v --strict "$dst" || die "codesign verification failed for $dst"
    fi

    echo "==> Installed $dst"
done

# Only triaged parses --version; the client and the MCP server reject unknown
# options, so running them here would fail an otherwise good install. triaged is
# enough to prove the point anyway: a codesigning kill is a property of how the
# file was written, not of which binary it is.
echo
echo "==> Verifying the installed daemon launches"
"$BIN_DIR/triaged" --version \
    || die "$BIN_DIR/triaged failed to run — check 'codesign -v' and Console for a CODESIGNING kill"

echo
echo "==> Configuring agent lifecycle hooks"
HOOK_BIN="$BIN_DIR/triage-hook"
LIFECYCLE_EVENTS=(PostToolUse UserPromptSubmit SubagentStart SubagentStop Stop Notification)

# Locations discovered by Antigravity, Claude Code, and user-level agents:
HOOK_DESTINATIONS=(
  "$HOME/.gemini/config/hooks.json"
  "$HOME/.agents/hooks.json"
)

upsert_hooks_json() {
  local target_path="$1"
  local section_key="$2"
  local set_enabled="$3"
  local label="$4"
  python3 -c "
import json, os, sys
path, section_key, set_enabled, label, cmd = sys.argv[1:6]
events = sys.argv[6:]
data = {}
if os.path.exists(path):
    try:
        with open(path, 'r', encoding='utf-8') as f:
            data = json.load(f)
    except Exception as exc:
        print(f'warning: preserving existing {path}; failed to read/parse JSON: {exc}', file=sys.stderr)
        sys.exit(0)
if not isinstance(data, dict):
    print(f'warning: preserving existing {path}; top-level JSON value is not an object', file=sys.stderr)
    sys.exit(0)
if section_key in data:
    section = data[section_key]
    if not isinstance(section, dict):
        print(f'warning: preserving existing {path}; \"{section_key}\" is not a JSON object', file=sys.stderr)
        sys.exit(0)
else:
    section = {}
    data[section_key] = section
if set_enabled == '1':
    section.setdefault('enabled', True)

def ensure_event(mapping, event_name, desired_cmd, timeout_secs):
    entries = mapping.get(event_name)
    if not isinstance(entries, list):
        entries = []
    mapping[event_name] = entries
    for entry in entries:
        if isinstance(entry, dict) and isinstance(entry.get('hooks'), list):
            for h in entry['hooks']:
                if isinstance(h, dict) and 'triage-hook' in str(h.get('command', '')):
                    h['command'] = desired_cmd
                    return
    entries.append({
        'matcher': '.*',
        'hooks': [{'type': 'command', 'command': desired_cmd, 'timeout': timeout_secs}]
    })

ensure_event(section, 'PreToolUse', cmd, 15)
for ev in events:
    ensure_event(section, ev, f'{cmd} --event {ev}', 5)

tmp = path + '.tmp'
with open(tmp, 'w', encoding='utf-8') as f:
    json.dump(data, f, indent=2)
    f.write('\n')
os.replace(tmp, path)
print(f'==> Configured {label} in ' + path)
" "$target_path" "$section_key" "$set_enabled" "$label" "$HOOK_BIN" "${LIFECYCLE_EVENTS[@]}"
}

for hook_path in "${HOOK_DESTINATIONS[@]}"; do
  mkdir -p "$(dirname "$hook_path")"
  if command -v python3 >/dev/null 2>&1; then
    upsert_hooks_json "$hook_path" "triage-approval-judge" "1" "lifecycle hooks"
  elif [[ ! -f "$hook_path" ]]; then
    cat <<EOF > "$hook_path"
{
  "triage-approval-judge": {
    "enabled": true,
    "PreToolUse": [
      {
        "matcher": ".*",
        "hooks": [{"type": "command", "command": "$HOOK_BIN", "timeout": 15}]
      }
    ],
    "PostToolUse": [
      {
        "matcher": ".*",
        "hooks": [{"type": "command", "command": "$HOOK_BIN --event PostToolUse", "timeout": 5}]
      }
    ],
    "UserPromptSubmit": [
      {
        "matcher": ".*",
        "hooks": [{"type": "command", "command": "$HOOK_BIN --event UserPromptSubmit", "timeout": 5}]
      }
    ],
    "SubagentStart": [
      {
        "matcher": ".*",
        "hooks": [{"type": "command", "command": "$HOOK_BIN --event SubagentStart", "timeout": 5}]
      }
    ],
    "SubagentStop": [
      {
        "matcher": ".*",
        "hooks": [{"type": "command", "command": "$HOOK_BIN --event SubagentStop", "timeout": 5}]
      }
    ],
    "Stop": [
      {
        "matcher": ".*",
        "hooks": [{"type": "command", "command": "$HOOK_BIN --event Stop", "timeout": 5}]
      }
    ],
    "Notification": [
      {
        "matcher": ".*",
        "hooks": [{"type": "command", "command": "$HOOK_BIN --event Notification", "timeout": 5}]
      }
    ]
  }
}
EOF
    echo "==> Created $hook_path"
  fi
done

# Configure Meta Muse CLI hooks if Muse directory exists or muse is on PATH
MUSE_CONFIG_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/muse"
if [[ -d "$MUSE_CONFIG_DIR" ]] || command -v muse >/dev/null 2>&1; then
  mkdir -p "$MUSE_CONFIG_DIR"
  MUSE_SETTINGS="$MUSE_CONFIG_DIR/settings.json"
  if command -v python3 >/dev/null 2>&1; then
    upsert_hooks_json "$MUSE_SETTINGS" "hooks" "0" "Muse hooks"
  elif [[ ! -f "$MUSE_SETTINGS" ]]; then
    cat <<EOF > "$MUSE_SETTINGS"
{
  "hooks": {
    "PreToolUse": [
      {
        "matcher": ".*",
        "hooks": [{"type": "command", "command": "$HOOK_BIN", "timeout": 15}]
      }
    ],
    "PostToolUse": [
      {
        "matcher": ".*",
        "hooks": [{"type": "command", "command": "$HOOK_BIN --event PostToolUse", "timeout": 5}]
      }
    ],
    "UserPromptSubmit": [
      {
        "matcher": ".*",
        "hooks": [{"type": "command", "command": "$HOOK_BIN --event UserPromptSubmit", "timeout": 5}]
      }
    ],
    "SubagentStart": [
      {
        "matcher": ".*",
        "hooks": [{"type": "command", "command": "$HOOK_BIN --event SubagentStart", "timeout": 5}]
      }
    ],
    "SubagentStop": [
      {
        "matcher": ".*",
        "hooks": [{"type": "command", "command": "$HOOK_BIN --event SubagentStop", "timeout": 5}]
      }
    ],
    "Stop": [
      {
        "matcher": ".*",
        "hooks": [{"type": "command", "command": "$HOOK_BIN --event Stop", "timeout": 5}]
      }
    ],
    "Notification": [
      {
        "matcher": ".*",
        "hooks": [{"type": "command", "command": "$HOOK_BIN --event Notification", "timeout": 5}]
      }
    ]
  }
}
EOF
    echo "==> Created $MUSE_SETTINGS"
  fi
fi

echo
echo "To reload and adopt this build with zero downtime, run:"
echo "    $BIN_DIR/triaged reload"

