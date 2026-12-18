# 000204 - Custom Rust ECS and wgpu 3D Engine (Milestone 1)

## Agent
- Gemini (Antigravity) @ triage branch feat/office-3d-engine-ecs

## Intent
Design and build a reusable, modular Rust 3D engine crate (`triage-engine3d`) backed by `hecs` + `wgpu` 31 + `glam` 0.34 + `gltf` + `png`, providing a retained parent/child scene graph, Cook-Torrance GGX PBR with ACES tone mapping, adaptive directional shadow maps with 4-tap PCF, up to 8 dynamic point lights, instanced GPU batches fitting within Android `downlevel_defaults()` attribute limits, 3D OBB raycast picking, smooth camera focus, keyframe animations, and a rigid-hierarchy `.glb` importer.

## Decisions
- 2026-12-17T21:00-0800 Decision: Keep `office-wgpu` as a 2-crate Cargo workspace (`office-wgpu` + `office-wgpu/crates/triage-engine3d`) stacked off `feat/agent-virtual-office-agentopia` so PR #236 stays clean and `scripts/build-office-wgpu.sh` works unchanged across macOS universal binaries and Android NDK ABIs.
- 2026-12-17T21:00-0800 Decision: Use `hecs` + `gltf` (default-features off, `utils` + `names`) + `png` so engine builds stay fast and native `.so`/`.dylib` sizes remain compact, while packing per-instance GPU vertex streams to 10 attributes (well below the 16-attribute cap of `wgpu::Limits::downlevel_defaults()`), deriving analytic cofactor normal matrices in the vertex shader, using `2048` desktop / `1024` Android shadow maps with adapter-probed depth formats, converting colors sRGB to linear, and applying ACES Filmic tone mapping.
- 2026-12-17T21:00-0800 Decision: Scope Milestone 1 to the `triage-engine3d` engine crate with unit tests and headless visual render verification; Milestones 2-4 will migrate the Virtual Office onto `triage-engine3d` and wire hover highlights + smooth camera focus through Flutter.
- 2026-12-17T21:24-0800 Decision: In Milestone 2, share a fixed palette of 7 white base `PbrMaterial` archetypes differentiated by per-entity linear `MeshRenderer::color_tint` and `emissive_add`, use thread-safe `PickSnapshot` captures for off-thread 3D OBB raycast picking without locking the live ECS world, and orient the directional sun along `(+X, +Y, +Z)` so both cutaway walls receive direct sunlight instead of self-shadowing the room.

## Progress
- [x] Create stacked worktree `worktrees/office-3d-engine-ecs` off `feat/agent-virtual-office-agentopia` and verify no upstream
- [x] Create devlog `devlog/000204-feat-office-3d-engine-ecs.md` and plan `devlog/plans/000204-01-office-3d-engine-ecs.md`
- [x] Convert `office-wgpu` to 2-crate workspace and scaffold `crates/triage-engine3d`
- [x] Implement ECS scene graph, PBR materials/lighting, camera, OBB raycast picking, keyframe animation, and `.glb` loader
- [x] Implement instanced PBR + directional shadow map renderer (`shadow.wgsl` + `pbr.wgsl`)
- [x] Verify `cargo test --workspace`, Android NDK clippy, universal macOS build, and visual Milestone 1 render PNG
- [x] Milestone 2: Extend `triage-engine3d` with `MeshRenderer::emissive_add`, `PickSnapshot` raycasting, and configurable camera distance bounds
- [x] Milestone 2: Migrate Virtual Office diorama onto retained `OfficeSceneGraph` (`office_scene.rs`), `EngineRenderer`, and 3D OBB raycast picking; remove legacy `mesh.rs` and `office.wgsl`
- [x] Milestone 2: Verify `cargo test --workspace` (24 tests), `cargo ndk clippy`, universal macOS dylib build, and Day/Night visual preview PNGs

## What Changed
- 2026-12-17T21:00-0800 `devlog/000204-feat-office-3d-engine-ecs.md`, `devlog/plans/000204-01-office-3d-engine-ecs.md`: Initialized branch devlog and Milestone 1 engine plan.
- 2026-12-17T21:11-0800 `office-wgpu/Cargo.toml`, `office-wgpu/Cargo.lock`, `office-wgpu/crates/triage-engine3d/`: Converted `office-wgpu` into a 2-crate Cargo workspace and implemented `triage-engine3d` (`#![forbid(unsafe_code)]`) with `hecs`-backed retained hierarchy (`LocalTransform`, `GlobalTransform`, `Parent`, `Children`, cycle detection, `despawn_recursive`), PBR materials and directional/point lights, damped `OrbitCameraController`, OBB raycast picking with priority tie-breaking, TRS keyframe animation, rigid-hierarchy `.glb` asset loading, instanced PBR + directional PCF shadow map rendering (`shadow.wgsl`, `pbr.wgsl`), `examples/milestone1_preview.rs`, and 7 unit tests (including outward CCW winding invariant checks for procedural meshes after visual inspection caught inward winding on `unit_cylinder` sides and `uv_sphere`). Verified `cargo fmt --check`, `cargo test --workspace` (7 engine + 15 office tests), desktop `clippy --all-targets -- -D warnings`, `cargo ndk --platform 24 -t arm64-v8a clippy`, and `scripts/build-office-wgpu.sh`.
- 2026-12-17T21:24-0800 `devlog/plans/000204-02-milestone2-virtual-office-ecs.md`, `office-wgpu/crates/triage-engine3d/src/{assets,camera,ecs,gltf_loader,lib,picking,renderer/gpu_scene}.rs`, `office-wgpu/src/{office_scene,camera,renderer,android_surface,runtime,android_jni,lib}.rs`, `office-wgpu/examples/office_preview.rs` (deleted `office-wgpu/src/mesh.rs`, `office-wgpu/src/shaders/office.wgsl`): Migrated the Virtual Office onto retained `OfficeSceneGraph` (`hecs` hierarchies for loft, articulated entrance door hinge, skyline window, whiteboard, cafe, lounge, pets, host/residents, desks, monitors, scrolling code lines, workers, and subagents), instanced PBR + directional PCF shadows + 8 dynamic `PointLight`s (`EngineRenderer`), and off-thread 3D OBB raycast picking (`PickSnapshot`) while keeping C FFI and Android JNI surfaces unchanged. Verified `cargo fmt --check`, `cargo test --workspace` (7 `triage_engine3d` + 17 `triage_office_wgpu`), desktop clippy, `cargo ndk clippy`, universal macOS build, and visually inspected `office_m2_day.png` and `office_m2_night.png`.

## Commits
- 778fefc: feat(engine3d): scaffold modular ECS and wgpu 3D engine crate (Milestone 1)
- HEAD: feat(office): migrate virtual office onto triage-engine3d ECS and PBR renderer (Milestone 2)
