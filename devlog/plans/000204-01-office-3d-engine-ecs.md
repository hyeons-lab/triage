# 000204-01 - Custom Rust ECS + wgpu 3D Engine (`triage-engine3d`)

## Thinking
The existing `office-wgpu` crate renders our Agentopia loft diorama using an immediate-mode vertex/index builder (`mesh.rs`) over flat state (`scene.rs`). Moving to a real, modular 3D engine (`triage-engine3d`) inside a 2-crate workspace separates core 3D engine infrastructure from Virtual Office domain logic while keeping our custom native Flutter `Texture` (`CVPixelBuffer` on macOS, `SurfaceProducer`/`ANativeWindow` on Android) pipeline intact.

Key critical-review design constraints baked into Milestone 1:
1. Android `wgpu::Limits::downlevel_defaults()` compatibility: limit total vertex + instance attributes to 10 (under the 16-attribute cap) by computing the cofactor normal matrix analytically in the vertex shader, and probe shadow depth formats (`Depth32Float` vs `Depth24Plus` / `Depth16Unorm`) with `1024x1024` shadow maps on Android (`2048x2048` on desktop) and a 4-tap rotated PCF filter.
2. Physically consistent color pipeline: convert palette colors from sRGB to linear, shade in linear space with Cook-Torrance GGX + hemisphere bounce + up to 8 dynamic `PointLight`s + emissive terms, and apply ACES Filmic tone mapping before `Bgra8UnormSrgb` output.
3. Safe `hecs` hierarchy management: explicit `set_parent` cycle detection, topological root-to-leaf `propagate_transforms`, and `despawn_recursive` so session lifecycles never leak child entities.
4. Ergonomic picking & camera: padded `PickCollider` OBBs in local space with `PickPriority` tiers, plus smooth damped `OrbitCameraController` focus that clears immediately on user drag/zoom.
5. Compact `gltf` 2.0 `.glb` loader: pure-Rust `gltf` (`default-features = false`, `features = ["utils", "names"]`) + `png` for embedded base-color textures, rigid node hierarchies, PBR metallic-roughness materials, and `Translation`/`Rotation`/`Scale` keyframe animation clips.

## Plan

### Milestone 1 (This Branch PR Base)
1. Scaffold 2-crate Cargo workspace under `office-wgpu/` (`office-wgpu` + `office-wgpu/crates/triage-engine3d`) with `#![forbid(unsafe_code)]`.
2. Implement `triage-engine3d` core modules: `transform`, `material`, `assets`, `light`, `camera`, `picking`, `animation`, `ecs`, and `gltf_loader`.
3. Implement `triage-engine3d` GPU renderer (`renderer/gpu_scene.rs`, `renderer/mod.rs`, `shaders/shadow.wgsl`, `shaders/pbr.wgsl`) with instanced draw batches, directional shadow mapping, PBR + point lights, hover rim highlight, ACES tone mapping, and `OffscreenEngineRenderer`.
4. Add comprehensive unit tests across hierarchy/cycle/despawn, OBB raycast picking & priority, camera focus/ray casting, animations, in-memory `.glb` loading, and headless offscreen PBR+shadow rendering.
5. Verify `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, Android NDK `arm64-v8a` clippy, universal macOS dylib build, and inspect a rendered visual verification PNG. Commit and push to `feat/office-3d-engine-ecs`.

### Subsequent Milestones (Follow-Up Turns)
- Milestone 2: Migrate the Virtual Office diorama (`mesh.rs` + `scene.rs`) onto `triage-engine3d` entities, materials, lights, and colliders with full visual parity.
- Milestone 3: Wire hover raycast highlights and smooth camera focus-on-desk/whiteboard through FFI, Swift, Kotlin, and Flutter.
- Milestone 4: End-to-end glTF asset showcase and updated macOS/Android builds.
