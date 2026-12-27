# 000202-01 - Direct wgpu 3D Virtual Office Android SurfaceProducer & JNI (Milestone B)

## Thinking
Milestone A established `office-wgpu` and the macOS `FlutterTexture` bridge while keeping `isPlatformOffice3dSupported()` scoped to macOS. On Android, Flutter 3.47 provides `TextureRegistry.createSurfaceProducer()`, which vends an `android.view.Surface` backed by an Android `SurfaceTexture` / `ImageReader` hardware queue. Passing that `Surface` through JNI (`ANativeWindow_fromSurface`) lets `wgpu` create a `wgpu::Surface<'static>` directly against the NDK `ANativeWindow` and present Vulkan/GLES frames zero-copy to Flutter's compositor.

To guarantee safe Android surface lifecycles (`onSurfaceAvailable` / `onSurfaceCleanup`), the Rust runtime owns the `wgpu::Surface` and `NativeWindowHandle` exclusively on the render thread and provides a synchronous `detach_surface()` Condvar barrier invoked by `onSurfaceCleanup()`. Sharing `SceneDrawResources` between `OffscreenWgpuRenderer` and `AndroidSurfaceRenderer` keeps shaders, lighting, and procedural 3D meshes identical across macOS and Android.

## Plan
1. Create worktree `worktrees/agent-virtual-office-wgpu-android` off `feat/agent-virtual-office-wgpu`, verify no upstream, and initialize devlog `000202` and plan `000202-01`.
2. Update `office-wgpu/Cargo.toml` with Android-only `jni = "0.21"` and `raw-window-handle = "0.6"`, refactor `SceneDrawResources` / `clamp_dimensions` / `select_surface_format` in `office-wgpu/src/renderer.rs`, and implement `office-wgpu/src/android_surface.rs` and `office-wgpu/src/android_jni.rs` gated by `#[cfg(target_os = "android")]`.
3. Extend `scripts/build-office-wgpu.sh` with `--android` (`--bundle-android`) using `cargo-ndk` (`arm64-v8a`, `armeabi-v7a`, `x86_64`, API 24, 16KB ELF page alignment) writing to gitignored `flutter/triage_client/android/app/src/main/jniLibs/`.
4. Implement `Office3DTexturePlugin.kt`, register/clean it up in `MainActivity.kt`, enable `TargetPlatform.android` in `isPlatformOffice3dSupported()` in `office_3d_texture_view.dart`, and add platform-support tests.
5. Verify host Rust tests/clippy, Android NDK build + clippy, Flutter analyze/tests, and release APK `.so` packaging; update devlog, commit, push explicitly, open stacked PR targeting `feat/agent-virtual-office-wgpu`, and stage/host the updated APK on `http://100.104.160.90:8080/`.
