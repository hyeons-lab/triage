# 000211-01 - 3D Virtual Office Support for Flutter Web

## Thinking

The 3D Virtual Office currently only runs on macOS and Android because `isPlatformOffice3dSupported()` rejects `kIsWeb` and `office-wgpu` is only wired to native `TextureRegistry` / `MethodChannel` plugins (`Office3DTexturePlugin.kt` and macOS native plugin).

Following the same `wasm-bindgen` + `dart:js_interop` pattern used by `cera-wasm` / `cera_ffi_flutter`, `office-wgpu` can run directly in the browser without native FFI or OPFS because the scene graph is pure JSON and renders directly into an HTML `<canvas>` `wgpu::Surface`. Compiling `wgpu 31` with `["webgpu", "webgl"]` tries WebGPU first and falls back to WebGL2 automatically on non-secure HTTP origins (LAN/Tailscale) or browsers lacking WebGPU, and Flutter falls back gracefully to the existing 2D `CustomPainter` canvas if initialization fails or WebGL context is lost.

Checking the generated bindings into `flutter/triage_client/web/office_wgpu/` (alongside a `source.sha256` manifest) lets normal `flutter build web` and `triaged` builds ship the 3D office without requiring `wasm32-unknown-unknown` or `wasm-bindgen-cli` locally, while a pinned CI `--check` gate (mirroring `scripts/generate-dart-flatbuffers.sh`) prevents stale bindings.

## Plan

1. Make `triage-engine3d` and `office-wgpu` compile for `wasm32-unknown-unknown`:
   - Scope `pollster` to non-`wasm32`, enable `wgpu` `webgpu` + `webgl` features on `wasm32`, pin `wasm-bindgen = "=0.2.130"`.
   - Gate `OffscreenEngineRenderer`, `OffscreenWgpuRenderer`, `ffi`, and `runtime` behind `#[cfg(not(target_arch = "wasm32"))]`.
   - Use 1024px shadow map and 0.0035 bias on `wasm32` (matching Android) and gate sRGB encoding in `pbr.wgsl` via `SceneUniforms.counts.z` for non-sRGB WebGL2 surfaces.
   - Add `office-wgpu/src/web.rs` exposing `WebOfficeRenderer` with WebGPU-first + WebGL2 fallback, resize, state update, orbit/zoom/reset/focus, hit-test/hover, `step_and_render`, `latest_labels`, and `dispose`.
2. Add pinned `.github/actions/setup-wasm-bindgen/action.yml` (`0.2.130`) and `scripts/generate-office-wgpu-web.sh [--check]` with LF-normalized deterministic `source.sha256`, generate bindings into `flutter/triage_client/web/office_wgpu/`, and verify `--check`.
3. Add Flutter web integration:
   - `web/office_wgpu_bridge.js` (lazy dynamic ES import, RAF loop, visibility pause, `webglcontextlost` fallback).
   - Load bridge script in `web/index.html`.
   - `lib/widgets/office_3d_web_stub.dart` and `lib/widgets/office_3d_web.dart` (`HtmlElementView` + `dart:js_interop`).
   - Update `lib/widgets/office_3d_texture_view.dart` (`isPlatformOffice3dSupported`, `buildSurface`, `onUnavailable`).
   - Add `web: ^1.1.0` to `pubspec.yaml` and `"dist/office_wgpu/**/*"` to `crates/triaged/Cargo.toml`.
4. Add `office-wgpu-web` CI job (including `--check`), add `test/office_3d_web_compat_test.dart` to the Chrome web test step, and update `test/office_3d_texture_view_test.dart`.
5. Run all Rust, wasm freshness, and Flutter checks locally, update devlog, commit, push, open a stacked PR targeting `fix/android-mouse-modes`, and verify CI settles green.
