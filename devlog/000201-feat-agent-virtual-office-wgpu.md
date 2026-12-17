# 000201 - Direct wgpu 3D Virtual Office & macOS Flutter Texture

## Agent
- Gemini (Antigravity) @ triage branch feat/agent-virtual-office-wgpu

## Intent
Render the Virtual Office in real hardware-accelerated 3D using `wgpu` directly inside Flutter's native `Texture` widget (zero WebView), starting with Milestone A (`office-wgpu` core 3D engine + macOS `FlutterTexture` bridge + `3D | 2D` toggle with automatic 2D fallback).

## Decisions
- 2026-12-16T22:07-0800 Decision: Build `office-wgpu/` as a standalone Cargo workspace package outside `crates/*` so default `triaged` / workspace builds remain fast and `triaged` crates.io packaging stays lean.
- 2026-12-16T22:07-0800 Decision: Render with `wgpu` directly (4x MSAA -> single-sample `Bgra8UnormSrgb` resolve texture -> 256-byte row-aligned staging readback -> triple-buffered frames on a background render thread) so Flutter's raster thread never blocks in `copyPixelBuffer()`.
- 2026-12-16T22:07-0800 Decision: Stamp projected label anchor coordinates from the exact `view_proj` matrix that drew each frame and push coalesced updates on the main queue alongside `textureFrameAvailable`, preventing label drift during orbit/zoom.
- 2026-12-16T22:07-0800 Decision: Handle both 1-finger orbit and 2-finger pinch zoom inside a single `GestureDetector.onScaleUpdate` (plus `Listener.onPointerSignal` mouse wheel zoom), and provide an MVI `OfficeRenderMode` (`3D` / `2D`) toggle with seamless fallback to the 2D canvas in headless tests or unbundled platforms.

## Progress
- [x] Create worktree `worktrees/agent-virtual-office-wgpu` branched from `feat/agent-virtual-office` and verify no upstream tracking
- [x] Create devlog `000201` and plan `000201-01`
- [x] Implement standalone `office-wgpu/` crate (scene, camera, procedural 3D meshes, WGSL shader, 4x MSAA offscreen renderer, background triple-buffered runtime, C ABI, tests)
- [x] Create `scripts/build-office-wgpu.sh` for release `.dylib` build and `.app` bundling
- [x] Wire macOS `Office3DTexturePlugin` (`MainFlutterWindow.swift`), `OfficeRenderMode`, `Office3DTextureView`, and `3D | 2D` toggle in `VirtualOfficeView`
- [x] Add unit + widget tests and verify Rust + Flutter test suites
- [x] Commit, push, open stacked PR targeting `feat/agent-virtual-office`, and deploy updated `/Applications/Triage.app`

## What Changed
- 2026-12-16T22:07-0800 `devlog/000201-feat-agent-virtual-office-wgpu.md`, `devlog/plans/000201-01-agent-virtual-office-wgpu.md`: Initialized branch devlog and Milestone A plan.
- 2026-12-16T22:16-0800 `office-wgpu/`: Created standalone `wgpu` 31 (`glam`, `bytemuck`) 3D office engine (`scene.rs`, `camera.rs`, `mesh.rs`, `shaders/office.wgsl`, `renderer.rs`, `runtime.rs`, `ffi.rs`), featuring 4x MSAA -> `Bgra8UnormSrgb` resolved offscreen rendering, triple-buffered frame pool on a background thread, frame-stamped projected labels, and orbit/zoom/pick C ABI (`cargo clippy --all-targets -- -D warnings` and `cargo test` 5/5 passed).
- 2026-12-16T22:16-0800 `scripts/build-office-wgpu.sh`: Added release build and `.app` bundle/signing script for `libtriage_office_wgpu.dylib`.
- 2026-12-16T22:16-0800 `flutter/triage_client/macos/Runner/MainFlutterWindow.swift`: Implemented `Office3DTexturePlugin` (`FlutterTexture` with reusable `CVPixelBuffer` pair, row-stride copy, coalesced `textureFrameAvailable`, and dynamic `.dylib` loading with graceful fallback).
- 2026-12-16T22:16-0800 `flutter/triage_client/lib/{state/agent_activity_store.dart,widgets/office_3d_texture_view.dart,widgets/virtual_office_view.dart}`: Added `OfficeRenderMode` (`3D` / `2D`), `Office3DTextureView` (`Texture` + `onScaleUpdate` orbit/pinch + mouse-wheel zoom + projected HUD overlay + background pause), and `3D | 2D` toggle with automatic 2D fallback.
- 2026-12-16T22:16-0800 `flutter/triage_client/test/{agent_activity_store_test.dart,virtual_office_view_test.dart,office_3d_texture_view_test.dart}`: Added store, MethodChannel, and fallback tests (`dart format --output=none --set-exit-if-changed` 0 changed; `flutter analyze` 0 issues; `flutter test --no-pub` 820 passed, 2 skipped).

## Commits
- HEAD: feat: add wgpu 3D virtual office renderer and macOS Flutter texture bridge
