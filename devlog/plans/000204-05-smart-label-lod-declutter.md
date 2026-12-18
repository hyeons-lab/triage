# 000204-05 - Smart Label LOD, Collision Collapse & Density Toggle

## Thinking

Floating labels in the 3D and 2D Virtual Office views currently show full 2-line cards, speech bubbles, ambient resident/prop labels, and subagent tags all at once. On an overview zoom or narrow mobile screen, those pills stack over desks and obscure the studio diorama.

To keep urgent state (approvals, errors, selected/hovered desks, reaction bubbles) crystal clear without hiding scene geometry:
1. Pass camera orbit distance (`cam_dist`) from Rust `OrbitCamera::project_labels` as an optional JSON field on `ProjectedLabel` (preserving backwards compatibility with C FFI, JNI, Swift, and Kotlin). Track 2D zoom scale via `_transformController` in `VirtualOfficeView`.
2. Add a 3-mode `OfficeLabelDensity` toggle (`Smart`, `Minimal`, `All`) defaulting to `Smart` in the HUD bar across both 3D and 2D views.
3. Extract a deterministic pure Dart layout engine `planOffice3dLabelLayout(...)` shared by `_ProjectedLabelsPainter` and `_hitTestProjectedLabel`, so hidden/dropped labels never intercept taps/hovers, priority items (`waiting`, `error`, `selected`, `hovered`, reaction bubbles) stay prominent, zoom levels progressively reveal compact chips vs full subtext + subagent cards, and overlapping lower-priority sessions/subagents collapse to interactive status dots instead of stacking text.
4. Apply matching `Smart` / `Minimal` / `All` + zoom-based LOD + priority collision dot-collapse rules to `_VirtualOfficePainter` in 2D.

## Plan

1. Add `#[serde(skip_serializing_if = "Option::is_none")] pub cam_dist: Option<f32>` to `ProjectedLabel` in `office-wgpu/src/scene.rs`, populate it in `OrbitCamera::project_labels` (`office-wgpu/src/camera.rs`), and add `project_labels_emits_camera_distance`.
2. Add `OfficeLabelDensity` (`Smart` / `Minimal` / `All`), `camDist` parsing on `Office3DProjectedLabel`, `Office3DLabelRenderMode`, `PlannedOffice3DLabel`, `isOffice3dLabelHovered`, and `planOffice3dLabelLayout(...)` in `office_3d_texture_view.dart`, updating `_hitTestProjectedLabel` and `_ProjectedLabelsPainter` to use the shared layout plan and render collapsed status dots cleanly.
3. Add `Labels: Smart/Minimal/All` chip to `virtual_office_view.dart`, wire `labelDensity` to `Office3DTextureView`, listen to `_transformController` for 2D zoom LOD, and split 2D desk painting into furniture + priority collision-checked label passes.
4. Add unit and widget tests in `office_3d_texture_view_test.dart` and `virtual_office_view_test.dart`.
5. Run Rust (`fmt`, `test --workspace`, desktop + Android NDK `clippy`) and Flutter (`analyze`, `test`) verification, update `devlog/000204-feat-office-3d-engine-ecs.md`, check for zero em dashes, commit, and push to `feat/office-3d-engine-ecs`.
