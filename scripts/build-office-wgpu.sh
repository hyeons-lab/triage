#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
MANIFEST="$ROOT_DIR/office-wgpu/Cargo.toml"
OUT_DIR="$ROOT_DIR/office-wgpu/target/release"
DYLIB_SRC="$OUT_DIR/libtriage_office_wgpu.dylib"
BUNDLE_APP=""
BUILD_ANDROID=0
ANDROID_OUT="$ROOT_DIR/flutter/triage_client/android/app/src/main/jniLibs"

while [ $# -gt 0 ]; do
  case "$1" in
    --bundle-macos)
      BUNDLE_APP="${2:-}"
      shift 2
      ;;
    --android)
      BUILD_ANDROID=1
      shift 1
      ;;
    --bundle-android)
      BUILD_ANDROID=1
      ANDROID_OUT="${2:-}"
      shift 2
      ;;
    *)
      echo "Unknown argument: $1" >&2
      exit 1
      ;;
  esac
done

if [ "$BUILD_ANDROID" -eq 1 ]; then
  if ! command -v cargo-ndk >/dev/null 2>&1; then
    echo "cargo-ndk is required for --android builds (cargo install cargo-ndk)" >&2
    exit 1
  fi

  NDK_DIR="${ANDROID_NDK_HOME:-}"
  if [ -z "$NDK_DIR" ]; then
    SDK_BASE="${ANDROID_HOME:-$HOME/Library/Android/sdk}"
    if [ -d "$SDK_BASE/ndk" ]; then
      LATEST_VER="$(ls -1 "$SDK_BASE/ndk" | sort -V | tail -n 1 || true)"
      if [ -n "$LATEST_VER" ]; then
        NDK_DIR="$SDK_BASE/ndk/$LATEST_VER"
      fi
    fi
  fi

  if [ -z "$NDK_DIR" ] || [ ! -d "$NDK_DIR" ]; then
    echo "Android NDK not found; set ANDROID_NDK_HOME or install NDK under ANDROID_HOME/ndk" >&2
    exit 1
  fi

  mkdir -p "$ANDROID_OUT"
  ANDROID_NDK_HOME="$NDK_DIR" \
  RUSTFLAGS="-C link-arg=-Wl,-z,max-page-size=16384" \
    cargo ndk --platform 24 \
      -t arm64-v8a \
      -t armeabi-v7a \
      -t x86_64 \
      -o "$ANDROID_OUT" \
      build --release --manifest-path "$MANIFEST"

  echo "Built Android JNI libraries under $ANDROID_OUT:"
  ls -lh "$ANDROID_OUT"/*/libtriage_office_wgpu.so
  exit 0
fi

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
