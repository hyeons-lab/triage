# 000216 - Flutter 3.50.4

## Agent
- Grok 4.7 @ triage branch chore/flutter-3.50

## Intent
See whether the Android manifests should be regenerated from the current
Flutter template, and move the pinned Flutter SDK to current stable.

## Decisions
- 2026-12-30T09:20-0800 Decision: Do not edit the Android manifests. The Flutter
  3.50.4 app template emits the same `src/main`, `src/debug`, and `src/profile`
  manifests this repo already has. `INTERNET` on `src/main` and
  `usesCleartextTraffic` stay, because a release merge does not include the
  debug or profile manifests and `triaged` has no TLS.
- 2026-12-30T09:20-0800 Decision: Pin Flutter 3.50.4 (Dart 3.14.4), the current
  stable. Raise Kotlin Gradle Plugin 2.2.20 to 2.4.20, the 3.50 template
  default. Flutter 3.50 rejects a KGP below 2.4.10 while
  `android.builtInKotlin=false`. Leave AGP at 9.4.1 and Gradle at 9.8.0. Both
  are already above the 3.50 template defaults (AGP 9.3.1, Gradle 9.5.0) and
  below the AGP 10 rejection.
- 2026-12-30T09:20-0800 Decision: Do not migrate `package:flutter/material.dart`
  to `package:material_ui` in this change. The in-framework library is
  deprecated in 3.50 and still compiles. Analyze in CI does not fail on that
  info.
- 2026-12-30T09:28-0800 Decision: Match the Flutter 3.50 Kotlin app template in
  `android/app/build.gradle.kts`. Drop the explicit `kotlin-android` plugin
  (the Flutter Gradle plugin applies it while `android.builtInKotlin=false`)
  and set `jvmTarget` through `kotlin.compilerOptions`. KGP 2.4 treats the old
  `kotlinOptions` block as a script compilation error.

## Progress
- [x] Compare Android manifests with the Flutter 3.50.4 template
- [x] Pin Flutter 3.50.4 and raise the Kotlin Gradle Plugin
- [x] `flutter pub get`, `flutter analyze`, `flutter test` on the 3.50.4 SDK
- [x] Release APK build with KGP 2.4.20

## What Changed
- 2026-12-30T09:20-0800 `.github/workflows/ci.yml`, `.github/workflows/publish.yml`: Flutter pin `3.44.0` to `3.50.4`.
- 2026-12-30T09:20-0800 `flutter/triage_client/android/settings.gradle.kts`: Kotlin Gradle Plugin `2.2.20` to `2.4.20`.
- 2026-12-30T09:28-0800 `flutter/triage_client/android/app/build.gradle.kts`: Kotlin JVM target moves to `compilerOptions`. The app module no longer applies `kotlin-android` itself.
- 2026-12-30T09:20-0800 `flutter/triage_client/pubspec.yaml`, `flutter/triage_client/pubspec.lock`, `flutter/triage_client/README.md`: Dart floor `3.14.0`, Flutter floor `3.50.0`. Lockfile picks up the SDK bounds plus `clock` 1.1.3, `stack_trace` 1.12.2, `test_api` 0.7.14, `vector_math` 2.4.4, and transitive `listen` 1.0.1.

## Issues
- 2026-12-30T09:28-0800 Release APK build warns that `url_launcher_android` still
  applies KGP. Flutter says a future release will fail that build. Left as-is:
  `android.builtInKotlin` stays false until that plugin ships a built-in
  Kotlin release. The APK still assembled.

## Next Steps
- Migrate Material and Cupertino imports to `material_ui` / `cupertino_ui` when
  a dependency forces it. The compatibility bridge is only useful after the
  app itself has moved.
- Revisit `url_launcher_android` when a built-in Kotlin release exists.

## Commits
- HEAD: chore(client): pin Flutter 3.50.4
