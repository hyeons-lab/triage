#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
MANIFEST="$ROOT_DIR/office-wgpu/Cargo.toml"
OUT_DIR="$ROOT_DIR/office-wgpu/target/release"
DYLIB_SRC="$OUT_DIR/libtriage_office_wgpu.dylib"
BUNDLE_APP=""

while [ $# -gt 0 ]; do
  case "$1" in
    --bundle-macos)
      BUNDLE_APP="${2:-}"
      shift 2
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

ARM_LIB="$ROOT_DIR/office-wgpu/target/aarch64-apple-darwin/release/libtriage_office_wgpu.dylib"
X64_LIB="$ROOT_DIR/office-wgpu/target/x86_64-apple-darwin/release/libtriage_office_wgpu.dylib"

if rustup target list --installed | grep -q "aarch64-apple-darwin" && rustup target list --installed | grep -q "x86_64-apple-darwin"; then
  cargo build --release --manifest-path "$MANIFEST" --target aarch64-apple-darwin
  cargo build --release --manifest-path "$MANIFEST" --target x86_64-apple-darwin
  mkdir -p "$OUT_DIR"
  lipo -create -output "$DYLIB_SRC" "$ARM_LIB" "$X64_LIB"
else
  cargo build --release --manifest-path "$MANIFEST"
fi

install_name_tool -id "@rpath/libtriage_office_wgpu.dylib" "$DYLIB_SRC"
codesign -s - -f "$DYLIB_SRC"

if [ -n "$BUNDLE_APP" ]; then
  FRAMEWORKS_DIR="$BUNDLE_APP/Contents/Frameworks"
  mkdir -p "$FRAMEWORKS_DIR"
  cp -f "$DYLIB_SRC" "$FRAMEWORKS_DIR/libtriage_office_wgpu.dylib"
  codesign -s - -f "$FRAMEWORKS_DIR/libtriage_office_wgpu.dylib"
  codesign -s - -f --deep "$BUNDLE_APP"
fi

echo "Built $DYLIB_SRC"
