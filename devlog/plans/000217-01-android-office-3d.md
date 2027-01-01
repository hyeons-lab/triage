## Thinking

The Android 3D office is a separate Rust cdylib, `libtriage_office_wgpu.so`.
`scripts/build-office-wgpu.sh --android` is the only producer, and it writes
into gitignored `jniLibs/`. The CI APK job never runs that script. Gradle
packages whatever is already in `jniLibs/`, so a clean build ships an APK
whose office view falls back to 2D. `System.loadLibrary` catches the miss on
purpose, which is why the gap does not fail the build.

Web does not have this hole: the wasm bindings are committed and
`scripts/generate-office-wgpu-web.sh --check` runs in CI. A 2026-12-26
decision left the native Android bundle out of CI. That is the hole to close.

A device run of wgpu is not available on the Ubuntu runner. The check that
matches "the installed APK can load the 3D office" is:

- release packaging refuses to run unless all three ABI libraries are on disk
- the built APK contains each library
- each library exports every `Office3DNative` JNI method
- each PT_LOAD segment is aligned to at least 16 KB

Debug and profile builds keep the 2D fallback so UI work does not require a
native rebuild.

## Plan

1. Add `scripts/check-android-office-apk.py`. It reads the JNI names from
   `Office3DTexturePlugin.kt` and checks the APK. `--self-test` covers a
   complete library, a missing ABI, a 4 KB alignment, and a missing export.
2. Make `assembleRelease` and `bundleRelease` depend on a Gradle task that
   fails when any of `arm64-v8a`, `armeabi-v7a`, or `x86_64` is missing
   `libtriage_office_wgpu.so`.
3. In the Android APK job, install the Flutter-pinned NDK, the repo nightly,
   and cargo-ndk 4.1.2. Run `scripts/build-office-wgpu.sh --android` before
   `flutter build apk --release`, then run the APK checker. Run the
   self-test from the existing office-wgpu job. Raise the APK job timeout
   to 90 minutes for a cold three-ABI wgpu build.
4. Note the release-build prerequisite in the client README.
