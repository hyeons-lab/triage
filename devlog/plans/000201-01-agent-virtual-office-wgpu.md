# 000201-01 - Direct wgpu 3D Virtual Office & macOS Flutter Texture (Milestone A)

## Thinking
After evaluating `flame_3d` (lacks Windows/Linux/Web production readiness), `thermion_flutter` (20+ MB WASM / native Filament overhead), and Bevy (400+ crates and indirect readback), building directly on `wgpu` + `glam` + `bytemuck` gives full hardware-accelerated 3D rendering, minimal compile time and binary footprint, and complete control over threading, pixel format, MSAA resolve, and pause/resume lifecycle inside Flutter's native `Texture` widget.

Milestone A establishes the standalone `office-wgpu/` engine (scene simulation, orbit camera + picking, procedural 3D meshes, 4x MSAA -> `Bgra8UnormSrgb` offscreen renderer, non-blocking triple-buffered background render thread, C ABI) plus the macOS `FlutterTexture` `CVPixelBuffer` plugin and `3D | 2D` MVI UI toggle (automatically falling back to 2D in `flutter test` or unbundled targets). Subsequent milestones will add Android `SurfaceProducer` + JNI (Milestone B) and Web WASM / Windows / Linux (Milestone C).

## Plan
1. Create worktree `worktrees/agent-virtual-office-wgpu` (`feat/agent-virtual-office-wgpu` off `feat/agent-virtual-office`) and devlog/plan `000201`.
2. Implement `office-wgpu/` (`Cargo.toml`, `scene.rs`, `camera.rs`, `mesh.rs`, `shaders/office.wgsl`, `renderer.rs`, `runtime.rs`, `ffi.rs`, unit tests).
3. Create `scripts/build-office-wgpu.sh` to build, set `@rpath`, sign, and optionally bundle `libtriage_office_wgpu.dylib` into `Triage.app/Contents/Frameworks/`.
4. Register `Office3DTexturePlugin` in `macos/Runner/MainFlutterWindow.swift` with reusable `CVPixelBuffer` pair and coalesced `textureFrameAvailable`, add `OfficeRenderMode` to `AgentActivityStore`, create `Office3DTextureView`, and wire `3D | 2D` toggle into `VirtualOfficeView`.
5. Run Rust & Flutter formatting, clippy, analyze, and full test suites; update devlog, commit, push explicitly, open stacked PR targeting `feat/agent-virtual-office`, and deploy into `/Applications/Triage.app`.
