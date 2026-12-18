# 000204-03 - Milestone 3: Hover Highlights & Smooth Camera Focus

## Thinking
With the Virtual Office scene graph running on `triage-engine3d` (Milestone 2), we already have:
- A Fresnel cyan rim glow inside `pbr.wgsl` driven by the `HoverHighlight` component on any hovered entity.
- A damped `OrbitCameraController::set_focus(target, distance)` solver that smoothly glides toward any target and clears immediately when the user drags (`orbit`) or zooms (`zoom`).
- Off-thread `PickSnapshot` raycasting on both desktop FFI (`runtime.rs`) and Android JNI (`android_jni.rs`).

Milestone 3 connects these end to end across the entire stack (`triage-engine3d` -> `office-wgpu` -> C FFI / Android JNI -> Swift / Kotlin -> Flutter):
1. Extending `EngineWorld` to apply `HoverHighlight` recursively across an entity subtree (`set_hovered_entities`) so hovering a composite prop (whiteboard, window frame, cafe counter, lamps, desk, worker, pet) illuminates the whole object.
2. Tracking interactive prop roots (`window_root`, `whiteboard_root`, `cafe_root`, `lamp_roots`, `door_hinge`, plus dynamic desk/worker/pet roots) and mapping any hit ID to a world-space `(target, distance)` focus tuple.
3. Adding debounced/deduplicated hover raycast (`setHover`, `clearHover`) and `focusTarget` calls through C FFI, Android JNI, macOS Swift, Android Kotlin, and Flutter `MouseRegion` + selection handlers (desk taps, ticker clicks, waiting-approval banner, whiteboard/window selection).

## Plan
1. Write `devlog/plans/000204-03-milestone3-hover-and-camera-focus.md`.
2. Add `set_hovered_entities` (recursive subtree propagation) to `triage-engine3d/src/ecs.rs` and cover it with a unit test in `triage-engine3d/src/lib.rs`.
3. Add parent hover roots, `set_hovered_id`, and `focus_target_for_id` (plus unit tests) in `office-wgpu/src/office_scene.rs`.
4. Add `set_hover`, `clear_hover`, and `focus_target` across `office-wgpu/src/{runtime,ffi,android_jni}.rs`.
5. Bind those methods in `MainFlutterWindow.swift`, `Office3DTexturePlugin.kt`, `office_3d_texture_view.dart` (throttled `MouseRegion` hover + cursor + hovered label highlight + `focusToken`), `virtual_office_view.dart`, and `office_3d_texture_view_test.dart`.
6. Run `cargo fmt --check`, `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo ndk clippy`, `scripts/build-office-wgpu.sh`, `flutter analyze`, `flutter test`, and verify macOS/Android builds; update devlog `000204`, commit, and push.
