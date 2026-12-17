# 000202 - Direct wgpu 3D Virtual Office Android SurfaceProducer & JNI (Milestone B)

## Agent
- Gemini (Antigravity) @ triage branch feat/agent-virtual-office-wgpu-android

## Intent
Extend the direct `wgpu` 3D Virtual Office renderer to Android using zero-copy `SurfaceProducer` (`ANativeWindow`) and JNI so Android devices run hardware-accelerated 3D natively without CPU pixel readback.

## Decisions
- 2026-12-16T22:37-0800 Decision: Extract `SceneDrawResources` in `office-wgpu/src/renderer.rs` so both macOS offscreen resolve+staging readback and Android zero-copy `wgpu::Surface<'static>` rendering share one WGSL pipeline, uniform layout, and dynamic vertex/index buffers.
- 2026-12-16T22:37-0800 Decision: Use Flutter's `SurfaceProducer` (`SurfaceLifecycle.manual` default / callback lifecycle) with a synchronous `detach_surface()` Condvar barrier in `AndroidOfficeRuntime` so `wgpu::Surface` and `ANativeWindow` are always released before `onSurfaceCleanup()` returns.
- 2026-12-16T22:37-0800 Decision: Keep `System.loadLibrary("triage_office_wgpu")` inside a guarded Kotlin loader and retain graceful fallback to 2D if native libraries or a GPU surface are unavailable.

## Progress
- [x] Create worktree `worktrees/agent-virtual-office-wgpu-android` branched from `feat/agent-virtual-office-wgpu` and verify no upstream tracking
- [x] Create devlog `000202` and plan `000202-01`
- [x] Refactor `SceneDrawResources` and implement `android_surface.rs` + `android_jni.rs` in `office-wgpu/`
- [x] Extend `scripts/build-office-wgpu.sh` with `--android` / `cargo-ndk` cross-build support
- [x] Implement `Office3DTexturePlugin.kt`, wire `MainActivity.kt`, and enable Android in `office_3d_texture_view.dart`
- [x] Verify Rust, Android NDK, and Flutter tests + release APK bundle; commit, push, open stacked PR, and host APK

## What Changed
- 2026-12-16T22:37-0800 `devlog/000202-feat-agent-virtual-office-wgpu-android.md`, `devlog/plans/000202-01-agent-virtual-office-wgpu-android.md`: Initialized branch devlog and Milestone B implementation plan.
- 2026-12-16T22:46-0800 `office-wgpu/{Cargo.toml,Cargo.lock,src/lib.rs,src/renderer.rs,src/android_surface.rs,src/android_jni.rs}`: Extracted shared `SceneDrawResources` + `PassTargets`, added `select_surface_format` / `clamp_dimensions` tests, and implemented `#[cfg(target_os = "android")]` `AndroidSurfaceRenderer` (`wgpu::Surface<'static>` over `ANativeWindow`) and `AndroidOfficeRuntime` JNI entrypoints with synchronous `detach_surface()` barrier (`cargo test` 7/7 passed, Android `cargo ndk -t arm64-v8a clippy -- -D warnings` 0 warnings).
- 2026-12-16T22:46-0800 `scripts/build-office-wgpu.sh`: Added `--android` / `--bundle-android` using `cargo-ndk` (`arm64-v8a`, `armeabi-v7a`, `x86_64`, API 24, 16KB ELF page alignment) into gitignored `jniLibs/`.
- 2026-12-16T22:46-0800 `flutter/triage_client/{android/.../Office3DTexturePlugin.kt,android/.../MainActivity.kt,lib/widgets/office_3d_texture_view.dart,test/office_3d_texture_view_test.dart}`: Implemented Android `SurfaceProducer` bridge, registered lifecycle hooks in `MainActivity`, enabled Android in `isPlatformOffice3dSupported()`, added platform-support unit test (`flutter analyze` 0 issues, `flutter test --no-pub` 821 passed / 2 skipped, `flutter build apk --release` verified all 3 `.so` ABIs inside `app-release.apk`).
- 2026-12-17T06:43-0800 `office-wgpu/src/camera.rs`: Fixed horizontal orbit yaw direction (`yaw + dx * 0.0075` so dragging right rotates foreground right and dragging left rotates left) and added `orbit_drag_right_moves_foreground_point_right_on_screen` (`cargo test` 8/8 passed).
- 2026-12-17T06:54-0800 `office-wgpu/src/{scene.rs,camera.rs,runtime.rs,android_jni.rs}`, `flutter/triage_client/{android/.../Office3DTexturePlugin.kt,lib/widgets/office_3d_texture_view.dart,test/office_3d_texture_view_test.dart}`: Fixed Android JNI 60fps local-reference leak via `env.with_local_frame(16, ...)` and only marked `last_pushed_labels` after verified delivery; updated `OrbitCamera::default().yaw` to `0.78` facing the cutaway room; added `WHITEBOARD` (`active_agents`, `waiting_approvals`, metrics) and `CAFE` projected labels; added startup/fallback `latestLabels` pull and full-bounds `Positioned.fill` label overlay in Flutter (`cargo test` 9/9 passed, `flutter test --no-pub` 822 passed / 2 skipped).
- 2026-12-17T07:07-0800 `office-wgpu/src/{camera.rs,android_jni.rs}`, `flutter/triage_client/{android/.../Office3DTexturePlugin.kt,lib/widgets/office_3d_texture_view.dart,test/office_3d_texture_view_test.dart}`: Added adaptive vertical FOV for portrait viewports and widened max zoom-out to `30.0`, re-attached `ImageReaderSurfaceProducer` when `producer.surface` changes after `setSize()`, cleared `last_pushed_labels` on Android surface attach, switched `Office3DTextureView` to layout-first initialization with aspect-preserving `clampOffice3dDimensions` and clipped label painting (`cargo test` 10/10 passed, `flutter test --no-pub` 823 passed / 2 skipped).

## Commits
- c7a42d8: feat: add Android SurfaceProducer and JNI bridge for wgpu 3D virtual office
- 0d207ee: fix(office-wgpu): invert horizontal orbit yaw direction
- a663cf8: fix(office-wgpu): fix 3D label projection, Android JNI local frames, and default camera angle
- HEAD: fix(office-wgpu): re-attach Android SurfaceProducer on resize and adapt portrait FOV
