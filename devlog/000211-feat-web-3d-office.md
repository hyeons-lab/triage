# 000211 - feat/web-3d-office

## Agent

Antigravity (2026-12-22T02:13-0800) @ triage branch feat/web-3d-office

## Intent

Enable the 3D Virtual Office on Flutter Web using `office-wgpu` compiled to `wasm32-unknown-unknown` via `wasm-bindgen` (WebGPU first, automatic WebGL2 fallback, graceful 2D canvas fallback on failure), with checked-in generated bindings under `flutter/triage_client/web/office_wgpu/` and a pinned `--check` freshness gate in CI matching `scripts/generate-dart-flatbuffers.sh`.

## Decisions

- `2026-12-22T02:13-0800` Direct `<canvas>` `wgpu::Surface` rendering with `Backends::BROWSER_WEBGPU | Backends::GL`: avoids CPU readback (unlike macOS offscreen mode) and works on plain HTTP LAN/Tailscale origins as well as browsers without WebGPU.
- `2026-12-22T02:13-0800` Checked-in generated bindings under `flutter/triage_client/web/office_wgpu/` (`triage_office_wgpu.js`, `triage_office_wgpu_bg.wasm`, `source.sha256`), pinned to `wasm-bindgen 0.2.130` via `.github/actions/setup-wasm-bindgen/action.yml` and verified by `scripts/generate-office-wgpu-web.sh --check` in CI.
- `2026-12-22T02:13-0800` Reuse Flutter's existing gesture, hover, wheel-zoom, and `_ProjectedLabelsPainter` overlay by mounting `<canvas style="pointer-events:none">` inside `HtmlElementView` behind the existing `MouseRegion`/`Listener`/`GestureDetector`.
- `2026-12-22T02:13-0800` Encode linear-to-sRGB in `pbr.wgsl` gated by `SceneUniforms.counts.z` when the surface format is non-sRGB (common on WebGL2 `Rgba8Unorm`) so WebGL2 colors match sRGB WebGPU/native outputs without changing `*Srgb` rendering.

## What Changed

- `office-wgpu/crates/triage-engine3d/Cargo.toml`, `office-wgpu/Cargo.toml`: Scoped `pollster` to non-`wasm32`, enabled `wgpu 31` `["webgpu", "webgl"]` features on `wasm32`, and added pinned `wasm-bindgen = "=0.2.130"`, `wasm-bindgen-futures`, `js-sys`, and narrowly feature-gated `web-sys` (`HtmlCanvasElement`, `console`).
- `office-wgpu/crates/triage-engine3d/src/renderer/mod.rs`, `shaders/pbr.wgsl`: Used 1024px shadow map and 0.0035 bias on `wasm32` (matching Android), gated `OffscreenEngineRenderer` behind `#[cfg(not(target_arch = "wasm32"))]`, and encoded linear-to-sRGB in `pbr.wgsl` when `SceneUniforms.counts.z != 0u` (non-sRGB WebGL2 surfaces).
- `office-wgpu/src/lib.rs`, `office-wgpu/src/renderer.rs`, `office-wgpu/src/web.rs`: Gated `ffi`, `runtime`, and `OffscreenWgpuRenderer` to non-`wasm32`; added `#![forbid(unsafe_code)]` `WebOfficeRenderer` with WebGPU-first + WebGL2 fallback, resize, state update, orbit/zoom/reset/focus, hit-test/hover, `step_and_render`, `latest_labels`, and `dispose`.
- `.github/actions/setup-wasm-bindgen/action.yml`, `scripts/generate-office-wgpu-web.sh`: Added pinned `wasm-bindgen 0.2.130` setup action and generator/`--check` script with LF-normalized deterministic `source.sha256` manifest over `office-wgpu` sources, shaders, `Cargo.toml`, and `Cargo.lock`. Generated and committed `flutter/triage_client/web/office_wgpu/{triage_office_wgpu.js,triage_office_wgpu_bg.wasm,source.sha256}`.
- `flutter/triage_client/web/office_wgpu_bridge.js`, `web/index.html`, `pubspec.yaml`, `pubspec.lock`: Added lazy dynamic-import ES module bridge with `requestAnimationFrame` loop, visibility pause, and `webglcontextlost` fallback; added direct `web: ^1.1.0` dependency (keeping `pubspec.lock` minimal).
- `flutter/triage_client/lib/widgets/office_3d_web_stub.dart`, `office_3d_web.dart`, `office_3d_texture_view.dart`: Enabled `isPlatformOffice3dSupported()` on web, added `createDefaultOffice3dController()`, `Office3DWebController` (`HtmlElementView` + `dart:js_interop`), `buildSurface()`, and `onUnavailable` context-loss fallback.
- `crates/triaged/Cargo.toml`, `.github/workflows/ci.yml`: Included `dist/office_wgpu/**/*` in `triaged` packaging; added `office-wgpu-web` CI job (fmt, `wasm32` clippy, native tests, `shellcheck`, and `scripts/generate-office-wgpu-web.sh --check`); added `test/office_3d_web_compat_test.dart` to the Chrome web test step.
- `flutter/triage_client/test/office_3d_texture_view_test.dart`, `test/office_3d_web_compat_test.dart`: Updated platform support test and added `buildSurface`/`onUnavailable` fallback widget test plus web-compat test.
- `office-wgpu/crates/triage-engine3d/src/lib.rs`, `flutter/triage_client/web/office_wgpu/`: Matched `office-wgpu/src/renderer.rs` by skipping `offscreen_pbr_shadow_renderer_produces_shaded_frame` when headless CI has no GPU adapter, and regenerated `source.sha256` bindings.
- `scripts/generate-office-wgpu-web.sh`: Normalized host-dependent rustc `-C metadata` crate hashes (`_[0-9a-f]{15,16}___`) and `shim_idx: <N>` in temporary copies during `--check` JS comparison so Linux CI matches Windows-generated bindings while still failing on any real JS/ABI drift.

## Progress

- [x] Create stacked worktree `worktrees/feat-web-3d-office` off `fix/android-mouse-modes` (`911469f`), devlog `000211`, and plan `000211-01`.
- [x] Make `triage-engine3d` and `office-wgpu` `wasm32`-clean and add `office-wgpu/src/web.rs` (`clippy --target wasm32-unknown-unknown`, native clippy, 7 + 22 tests passed).
- [x] Add `.github/actions/setup-wasm-bindgen/action.yml` and `scripts/generate-office-wgpu-web.sh`, generate and commit bindings (`source.sha256` 2.6K, `triage_office_wgpu.js` 122K, `triage_office_wgpu_bg.wasm` 5.2M), verify `--check` passes.
- [x] Add Flutter web JS bridge, `office_3d_web.dart`, CI job, and unit/web tests (`dart format`, `flutter analyze`, 25/25 Flutter tests, `flutter build web --release` passed; local Chrome binary absent so Chrome test deferred to CI).
- [x] Verify workspace `cargo fmt` and `cargo clippy`, update devlog, commit, push, and open stacked PR.

## Commits

- d5f5a99 — feat(office): add WebGPU/WebGL2 3D office support for Flutter web
- 87ca8d5 — fix(office): skip offscreen GPU test when no adapter is available
- HEAD — fix(ci): normalize rustc crate hashes in web bindings check
