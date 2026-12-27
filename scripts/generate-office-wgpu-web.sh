#!/usr/bin/env bash
#
# Regenerates the Flutter web client's checked-in office-wgpu wasm bindings.
#
# Usage: scripts/generate-office-wgpu-web.sh [--check]
#
#   (no arguments)  Build office-wgpu for wasm32-unknown-unknown, emit JS + wasm
#                   bindings + source.sha256 into
#                   flutter/triage_client/web/office_wgpu/.
#   --check         Fail if the checked-in bindings or source manifest are out
#                   of date. Used by CI; never modifies the working tree.
#
# Run this after any change to office-wgpu/ sources, shaders, Cargo.toml, or
# Cargo.lock, and commit the regenerated files alongside the change.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OFFICE_DIR="$ROOT/office-wgpu"
OUT_DIR="$ROOT/flutter/triage_client/web/office_wgpu"
ACTION_FILE="$ROOT/.github/actions/setup-wasm-bindgen/action.yml"
SEMVER_RE='^[0-9]+\.[0-9]+\.[0-9]+$'

die() { echo "error: $*" >&2; exit 1; }
usage() { sed -n '5,11{s/^# \{0,1\}//;p;}' "${BASH_SOURCE[0]}"; }

CHECK_ONLY=0
case "${1:-}" in
  --check) CHECK_ONLY=1 ;;
  -h | --help) usage; exit 0 ;;
  "") ;;
  *) usage >&2; exit 2 ;;
esac
if [[ $# -gt 1 ]]; then
  usage >&2
  exit 2
fi

EXPECTED_VERSION="$(
  awk '
    /^  version:/ { in_version = 1; next }
    in_version && /^  [a-zA-Z_]+:/ { exit }
    in_version && /^    default:/ { gsub(/[":]/, "", $2); print $2; exit }
  ' "$ACTION_FILE"
)"
[[ "$EXPECTED_VERSION" =~ $SEMVER_RE ]] ||
  die "could not read wasm-bindgen version pin from $ACTION_FILE (got '$EXPECTED_VERSION')"
RELEASE_URL="https://github.com/wasm-bindgen/wasm-bindgen/releases/tag/$EXPECTED_VERSION"

command -v wasm-bindgen >/dev/null 2>&1 ||
  die "wasm-bindgen not found on PATH. Install v$EXPECTED_VERSION from $RELEASE_URL"

ACTUAL_VERSION="$(wasm-bindgen --version | grep -oE '[0-9]+\.[0-9]+\.[0-9]+' | head -1 || true)"
[[ -n "$ACTUAL_VERSION" ]] ||
  die "could not parse version from 'wasm-bindgen --version': $(wasm-bindgen --version)"
[[ "$ACTUAL_VERSION" == "$EXPECTED_VERSION" ]] ||
  die "wasm-bindgen $ACTUAL_VERSION found, but bindings are pinned to $EXPECTED_VERSION ($RELEASE_URL)"

if command -v python3 >/dev/null 2>&1 && python3 -c "" >/dev/null 2>&1; then
  PYTHON_BIN="python3"
elif command -v python >/dev/null 2>&1 && python -c "" >/dev/null 2>&1; then
  PYTHON_BIN="python"
else
  die "python3 or python is required to compute source.sha256"
fi

installed_targets="$(rustup target list --installed)"
grep -qx 'wasm32-unknown-unknown' <<< "$installed_targets" ||
  die "wasm32-unknown-unknown target is not installed; run: rustup target add wasm32-unknown-unknown"

compute_manifest() {
  local office_root="$1"
  local pin="$2"
  local out_file="$3"
  if command -v cygpath >/dev/null 2>&1; then
    office_root="$(cygpath -w "$office_root")"
    out_file="$(cygpath -w "$out_file")"
  fi
  "$PYTHON_BIN" - "$office_root" "$pin" "$out_file" <<'PY'
import hashlib
import pathlib
import sys

root = pathlib.Path(sys.argv[1]).resolve()
pin = sys.argv[2]
out_path = pathlib.Path(sys.argv[3])

candidates = set()
for name in ("Cargo.toml", "Cargo.lock"):
    p = root / name
    if p.is_file():
        candidates.add(p)

src_dir = root / "src"
if src_dir.is_dir():
    candidates.update(p for p in src_dir.rglob("*.rs") if p.is_file())
    candidates.update(p for p in src_dir.rglob("*.wgsl") if p.is_file())

crates_dir = root / "crates"
if crates_dir.is_dir():
    for crate_toml in crates_dir.glob("*/Cargo.toml"):
        if crate_toml.is_file():
            candidates.add(crate_toml)
    for crate_src in crates_dir.glob("*/src"):
        if crate_src.is_dir():
            candidates.update(p for p in crate_src.rglob("*.rs") if p.is_file())
            candidates.update(p for p in crate_src.rglob("*.wgsl") if p.is_file())

binary_assets = set()
assets_dir = root / "assets"
if assets_dir.is_dir():
    binary_assets.update(p for p in assets_dir.rglob("*") if p.is_file())
    candidates.update(binary_assets)

lines = [f"wasm-bindgen-version={pin}"]
for path in sorted(candidates, key=lambda p: p.relative_to(root).as_posix()):
    rel = path.relative_to(root).as_posix()
    raw = path.read_bytes()
    if path not in binary_assets:
        raw = raw.replace(b"\r\n", b"\n")
    digest = hashlib.sha256(raw).hexdigest()
    lines.append(f"{digest}  {rel}")

out_path.write_bytes(("\n".join(lines) + "\n").encode("utf-8"))
PY
}

SCRATCH="$(mktemp -d)"
trap 'rm -rf "$SCRATCH"' EXIT

# Remap absolute build roots so wasm-bindgen JS/wasm output is unaffected by
# checkout location differences across machines and CI runners.
RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$OFFICE_DIR=/office-wgpu" \
  cargo build \
    --manifest-path "$OFFICE_DIR/Cargo.toml" \
    --target wasm32-unknown-unknown \
    --release \
    --locked

WASM_PATH="$OFFICE_DIR/target/wasm32-unknown-unknown/release/triage_office_wgpu.wasm"
[[ -f "$WASM_PATH" ]] || die "expected wasm artifact at $WASM_PATH"

wasm-bindgen \
  --target web \
  --no-typescript \
  --out-dir "$SCRATCH" \
  "$WASM_PATH"

rm -f "$SCRATCH/.gitignore"

JS_FILE="$SCRATCH/triage_office_wgpu.js"
BG_WASM="$SCRATCH/triage_office_wgpu_bg.wasm"
[[ -f "$JS_FILE" ]] || die "expected $JS_FILE after wasm-bindgen"
[[ -f "$BG_WASM" ]] || die "expected $BG_WASM after wasm-bindgen"

# Normalize line endings to LF so Windows and Unix match byte-for-byte.
tr -d '\r' < "$JS_FILE" > "$JS_FILE.lf"
mv "$JS_FILE.lf" "$JS_FILE"

compute_manifest "$OFFICE_DIR" "$EXPECTED_VERSION" "$SCRATCH/source.sha256"

if [[ $CHECK_ONLY -eq 1 ]]; then
  for required in source.sha256 triage_office_wgpu.js triage_office_wgpu_bg.wasm; do
    [[ -f "$OUT_DIR/$required" ]] ||
      die "missing checked-in artifact $OUT_DIR/$required. Run scripts/generate-office-wgpu-web.sh and commit."
  done

  wasm_check_path="$OUT_DIR/triage_office_wgpu_bg.wasm"
  if command -v cygpath >/dev/null 2>&1; then
    wasm_check_path="$(cygpath -w "$wasm_check_path")"
  fi
  "$PYTHON_BIN" - "$wasm_check_path" <<'PY'
import pathlib, sys
data = pathlib.Path(sys.argv[1]).read_bytes()
if len(data) < 8 or data[:4] != b"\x00asm":
    print("error: checked-in triage_office_wgpu_bg.wasm is not a valid wasm binary", file=sys.stderr)
    sys.exit(1)
PY

  if ! diff -u "$OUT_DIR/source.sha256" "$SCRATCH/source.sha256"; then
    echo "error: office-wgpu web bindings source manifest is out of date." >&2
    echo "       Run scripts/generate-office-wgpu-web.sh and commit the result." >&2
    exit 1
  fi

  # Normalize host-dependent rustc -C metadata crate hashes and closure shim
  # indices when comparing across OSes (checked-in JS/wasm remain untouched so
  # their internal symbol names stay in lockstep).
  js_in_path="$OUT_DIR/triage_office_wgpu.js"
  js_fresh_path="$SCRATCH/triage_office_wgpu.js"
  norm_in_path="$SCRATCH/checked_in.norm.js"
  norm_fresh_path="$SCRATCH/fresh.norm.js"
  if command -v cygpath >/dev/null 2>&1; then
    js_in_path="$(cygpath -w "$js_in_path")"
    js_fresh_path="$(cygpath -w "$js_fresh_path")"
    norm_in_path="$(cygpath -w "$norm_in_path")"
    norm_fresh_path="$(cygpath -w "$norm_fresh_path")"
  fi
  "$PYTHON_BIN" - "$js_in_path" "$norm_in_path" "$js_fresh_path" "$norm_fresh_path" <<'PY'
import pathlib, re, sys

hash_re = re.compile(r"_[0-9a-f]{15,16}___")
shim_re = re.compile(r"shim_idx: \d+")

for src, dst in ((sys.argv[1], sys.argv[2]), (sys.argv[3], sys.argv[4])):
    text = pathlib.Path(src).read_text(encoding="utf-8").replace("\r\n", "\n")
    text = hash_re.sub("_<crate_hash>___", text)
    text = shim_re.sub("shim_idx: <N>", text)
    pathlib.Path(dst).write_bytes(text.encode("utf-8"))
PY

  if ! diff -u "$SCRATCH/checked_in.norm.js" "$SCRATCH/fresh.norm.js"; then
    echo "error: office-wgpu web JS bindings are out of date." >&2
    echo "       Run scripts/generate-office-wgpu-web.sh and commit the result." >&2
    exit 1
  fi

  echo "office-wgpu web bindings are up to date."
  exit 0
fi

rm -rf "$OUT_DIR"
mkdir -p "$OUT_DIR"
cp -R "$SCRATCH/." "$OUT_DIR"
echo "Regenerated office-wgpu web bindings in $OUT_DIR"
