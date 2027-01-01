## Thinking

Flutter 3.50 deprecates `package:flutter/material.dart`. The widgets now live
in `package:material_ui`, which has shipped fixes past the copy frozen inside
the SDK. This client uses `AlertDialog`, `TextButton`, `IconButton`,
`TextField`, `SnackBar`, `DropdownButton`, `Scaffold`, `Dialog`, and `Slider`.

The Flutter 3.50.4 pin is already on `chore/flutter-3.50`. `material_ui`
1.4.0 and later require Flutter 3.47, so this branch stacks on that pin
rather than on `main`, where CI is still Flutter 3.44.0. Devlog 000216 is
that pin, 000217 is the unpushed Android office branch, so this file is
000218.

The app does not import `package:flutter/cupertino.dart` or
`flutter_localizations`. Direct dependencies do not take Material types in
their public API, so `MaterialUiCompatibilityBridge` is not needed. Adding
it would keep a deprecated wrapper in the tree for a mismatch that is not
there.

`dart fix --apply --code=migrate_design_widgets` rewrites the imports.
Behavior changes in `material_ui` 1.x that affect widgets this app already
builds (dialog padding, dropdown clipping, snack bar text scale, slider
ticks) come along with the package. No new Expressive theme is opted in.

## Plan

1. Add `material_ui` with `flutter pub add`.
2. Run `dart fix --apply --code=migrate_design_widgets` across
   `flutter/triage_client`.
3. Fix anything the rewrite leaves ambiguous or that no longer type-checks.
4. Run `flutter analyze` and `flutter test` on Flutter 3.50.4.

## Thinking

The first pass left the theme on Material 3 defaults. `material_ui` 1.14 is
the latest library, and Material 3 Expressive is the latest style in it.
There is no `ThemeData.variant`. The opt-in is `StyleVariant.material3Expressive`
on each button theme that has a `variant`, plus `Typography.material2025`.

## Plan

1. Set those six component themes and the 2025 type scale on `TriageClientApp`,
   keeping the dark seed, scaffold color, and Segoe UI.
2. Add a widget test that reads the variants back from the app theme.
3. Re-run `flutter test`.
