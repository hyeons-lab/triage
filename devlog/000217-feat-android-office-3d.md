# 000217 - Android 3D office in the release APK

## Agent
- Grok 4.7 @ triage branch feat/android-office-3d

## Intent
Make a release Android build include `libtriage_office_wgpu.so`, and fail CI
when the packaged library cannot satisfy the 3D office JNI surface.

## Decisions
- 2026-12-30T09:37-0800 Decision: Keep `jniLibs/` gitignored. The libraries are
  built in CI, the same way a local release build has to run
  `scripts/build-office-wgpu.sh --android`. Checking multi-megabyte `.so`
  files in would drift from the Rust sources the way an unchecked wasm blob
  would. Web keeps its committed bindings because those are a generated,
  hash-checked artifact. These are not.
- 2026-12-30T09:37-0800 Decision: Gate `assembleRelease` and `bundleRelease`
  on the three ABI files being present. Debug and profile stay optional, so
  `flutter run` still falls back to 2D when the native library has not been
  built.
- 2026-12-30T09:37-0800 Decision: The CI proof is the APK itself, not the
  `jniLibs/` directory. `scripts/check-android-office-apk.py` requires each
  ABI's library, a defined JNI export for every `Office3DNative` external
  method, and PT_LOAD alignment of at least 16 KB. A synthetic ELF self-test
  covers the failure cases. An emulator wgpu run is not part of this check.
- 2026-12-30T09:37-0800 Devlog number is 000217. 000216 is the unpushed
  Flutter 3.50 pin on `chore/flutter-3.50`, and this branch is from main,
  whose last devlog is 000215.

## Progress
- [x] APK checker and self-test
- [x] Release Gradle gate
- [x] CI builds the libraries and checks the APK
- [x] Confirm a locally cross-compiled `.so` passes the checker

## What Changed
- 2026-12-30T09:37-0800 `scripts/check-android-office-apk.py`: Checks a release APK for the three office JNI libraries.
- 2026-12-30T09:37-0800 `flutter/triage_client/android/app/build.gradle.kts`: `assembleRelease` and `bundleRelease` fail when an ABI library is missing.
- 2026-12-30T09:37-0800 `.github/workflows/ci.yml`: The Android APK job cross-compiles office-wgpu before packaging and runs the checker. The office-wgpu job runs the checker's self-test. APK job timeout is 90 minutes.
- 2026-12-30T09:37-0800 `flutter/triage_client/README.md`: Release Android builds require the JNI step.
- 2026-12-30T09:43-0800 Local check: `scripts/build-office-wgpu.sh --android` produced the three ABI libraries, `flutter build apk --release` packaged them (79.2MB), and `scripts/check-android-office-apk.py` accepted that APK. The checker's `--self-test` passed first.

## Commits
- HEAD: feat(client): bundle and check the Android 3D office library
