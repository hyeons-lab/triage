# 000218 - material_ui

## Agent
- Grok 4.7 @ triage branch chore/material-ui

## Intent
Move the Flutter client off the frozen in-SDK Material library onto
`package:material_ui`, so dialog, field, snack bar, dropdown, and slider
fixes that shipped after the freeze are the ones the app builds against.

## Decisions
- 2026-12-30T13:15-0800 Decision: Stack this branch on `chore/flutter-3.50`.
  `material_ui` 1.4.0 and later require Flutter 3.47, and that branch already
  pins 3.50.4. `main` still builds the client with 3.44.0.
- 2026-12-30T13:15-0800 Decision: Do not wrap the app in
  `MaterialUiCompatibilityBridge`. No direct dependency exposes in-SDK
  Material types, and the app does not import `flutter_localizations`. The
  bridge is a deprecated stand-in for that mismatch.
- 2026-12-30T13:15-0800 Decision: Do not opt into Material 3 Expressive
  variants. The migration changes the import and picks up bugfixes for
  widgets the client already uses. Button and typography variants stay at
  the package defaults.
- 2026-12-30T13:15-0800 Devlog number is 000218. 000216 is the Flutter pin
  this branch sits on. 000217 is the unpushed Android office branch.

## Progress
- [x] Add `material_ui` and rewrite imports
- [x] `flutter analyze` and `flutter test` on Flutter 3.50.4

## What Changed
- 2026-12-30T13:19-0800 `flutter/triage_client/pubspec.yaml`, `flutter/triage_client/pubspec.lock`: Direct dependency `material_ui` ^1.14.0. The lockfile also records transitive `cupertino_ui` 1.1.8.
- 2026-12-30T13:19-0800 `flutter/triage_client/lib/**`, `flutter/triage_client/test/**`, `flutter/triage_client/integration_test/replay_bench_test.dart`: `dart fix --apply --code=migrate_design_widgets` replaced 29 `package:flutter/material.dart` imports with `package:material_ui/material_ui.dart`. No call sites changed.

## Commits
- HEAD: refactor(client): move Material widgets to material_ui
