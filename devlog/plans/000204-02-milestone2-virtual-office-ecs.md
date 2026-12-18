# 000204-02 - Milestone 2: Migrate Virtual Office onto `triage-engine3d` ECS & PBR

## Thinking
In Milestone 1, `triage-engine3d` established a self-contained ECS (`hecs`), hierarchical transforms, sRGB-to-linear PBR shading, directional shadow mapping, dynamic `PointLight`s, damped `OrbitCameraController`, and local-space OBB raycast picking.

Meanwhile, `office-wgpu` still rebuilds every cube and cylinder vertex on the CPU each frame via immediate-mode `mesh.rs` + `office.wgsl` and uses 2D screen-space circle heuristics for `hit_test`.

Milestone 2 replaces that immediate-mode pipeline with a retained `OfficeSceneGraph` built on `EngineWorld`:
- Share 3 meshes (`unit_box`, `unit_cylinder`, `uv_sphere`) and 7 base PBR material archetypes (`matte`, `matte_no_cast`, `satin_wood`, `satin_plastic`, `metal_brass`, `metal_dark`, `unshadowed`), differentiating instances cleanly via `MeshRenderer::color_tint` and a new per-entity linear `MeshRenderer::emissive_add` field so shared materials can glow or pulse per entity without extra material allocations.
- Keep static loft geometry, desks, monitors, scrolling code lines, articulated humanoids, subagents, pets, skylight window elements, whiteboard charts, door hinge hierarchy, and dynamic `PointLight`s as persistent entities updated in place and cleanly torn down via `despawn_recursive`.
- Switch picking to true 3D local-space OBB raycasting using a lightweight lock-free/snapshot copy (`PickSnapshot`) so the offscreen/Android FFI threads never contend with the render thread while maintaining exact `PickPriority` ordering (WaitingApproval worker > Worker > Subagent > Desk > Pets > Props).
- Replace fake `add_shadow` floor quads with real directional PCF shadows cast by positive `(X, Y, Z)` sun angles across the cutaway loft.

## Plan
1. Create `devlog/plans/000204-02-milestone2-virtual-office-ecs.md`.
2. Add `MeshRenderer::emissive_add`, `PickCollider::enabled`, `PickSnapshot` + `raycast_pick_snapshots`, and `OrbitCameraController::{min_distance, max_distance}` (with unit test coverage) in `triage-engine3d`.
3. Implement `office-wgpu/src/office_scene.rs` (`OfficeSceneGraph`) with the shared asset palette, static loft, door hinge hierarchy, animated window/whiteboard/cafe/lounge props, articulated `CharacterRig`, `CatRig`, `DogRig`, `DeskRig`, dynamic `PointLight`s, and `SkyPhase`-reactive `LightingRig`.
4. Update `office-wgpu/src/camera.rs`, `renderer.rs`, `android_surface.rs`, `runtime.rs`, `android_jni.rs`, and `lib.rs` to render via `EngineRenderer` and pick via `PickSnapshot`, removing legacy `mesh.rs` and `shaders/office.wgsl`. Keep C FFI (`ffi.rs`) and Android JNI exports unchanged.
5. Add `examples/office_preview.rs` and workspace unit tests covering OBB raycast priority picking, zero-leak entity despawn, door hierarchy propagation, and odd-width offscreen PBR rendering.
6. Run `cargo fmt --check`, `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo ndk clippy`, `scripts/build-office-wgpu.sh`, inspect rendered Day & Night preview PNGs, update devlog `000204`, commit, and push to `feat/office-3d-engine-ecs`.
