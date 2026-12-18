# 000204-04 - Milestone 4: glTF 2.0 Asset Showcase & Updated Mobile/Desktop Builds

## Thinking
Milestones 1 through 3 delivered the `triage-engine3d` ECS + wgpu PBR/shadow engine, migrated the Virtual Office diorama onto it, and wired live hover rim highlights + smooth damped camera focus across macOS, Android, and Flutter.

While `triage-engine3d` includes a pure-Rust `gltf` 2.0 `.glb` loader (`load_glb_bytes`) with embedded PNG texture decoding, node hierarchies, PBR metallic-roughness materials, and `AnimationPlayer` keyframe clips, only unit tests exercised it so far. Milestone 4 proves the full pipeline inside the live Virtual Office diorama by bundling and displaying an animated `.glb` showcase sculpture (`studio_totem.glb`) in the open front-right studio corner, verifying it visually in Day and Night renders, opening the stacked PR, and shipping fresh Android APK and macOS release builds.

## Plan
1. Write `devlog/plans/000204-04-milestone4-gltf-showcase-and-builds.md`.
2. Add `scripts/generate-studio-totem-glb.py` and generate `office-wgpu/assets/studio_totem.glb` (embedded 32x32 PNG base-color texture, satin walnut pedestal, metallic brass collar and spinning gimbal ring, hovering textured octahedron crystal, outward CCW winding verified).
3. Embed and load `studio_totem.glb` in `office-wgpu/src/office_scene.rs` (`OfficeSceneGraph::new()`) via `load_glb_bytes` at `(6.15, 0.0, 1.35)` with unit tests verifying texture decoding, animation playback, and outward winding.
4. Run `cargo fmt --check`, `cargo test --workspace`, desktop & `arm64-v8a` clippy, render and visually inspect `office_m4_day.png` and `office_m4_night.png`.
5. Update devlog `000204`, commit, push to `feat/office-3d-engine-ecs`, and open stacked PR targeting `feat/agent-virtual-office-agentopia`.
6. Build and atomically host updated `app-release.apk` and `Triage-macos.zip` on Tailscale (`http://100.104.160.90:8080/`).
