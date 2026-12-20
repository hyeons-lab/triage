# 000207-02 - Virtual Office Legibility Overhaul

## Thinking
The Virtual Office has five interlocking legibility problems, especially on mobile and at night:
1. Microscopic and low-contrast text: floating pills use `11px` / `9.5px` muted text, overlays/cards use `9-11px`, and 2D mode shrinks `880px` canvas text via `FittedBox`.
2. Portrait camera framing shrinks the room into a small center diamond with large empty voids above and below (`adaptive_y` clamped up to `85 deg` at `distance = 16`).
3. Aggressive label collapse and prefix clipping: `viewportSize.width < 520` disables close/mid zoom LOD on mobile, idle desks show text pills at overview, `14`-char clips hide the unique branch/task suffix after `repo / ...`, and Host repeats a redundant waiting bubble.
4. Dark-on-dark night lighting: after 8 PM the floor, desks, chairs, and idle workers blend into low-contrast dark brown.
5. HUD and inspector chrome crowding: up to 9 chips span the top-right bar, the `LIVE` ticker defaults expanded over the lounge, and the always-open 200-cell context grid pushes the inspector over >55% of a phone screen.

Fixing all five together makes the full-screen 3D office immediately scannable on both desktop and mobile while defaulting large session counts (like 94 live sessions) to active + waiting work.

## Plan
1. Create `devlog/plans/000207-02-virtual-office-legibility.md`.
2. In `office-wgpu`:
   - `crates/triage-engine3d/src/camera.rs`: set default `distance = 14.8`, `min_distance = 5.5` (and `6.0` in `office-wgpu/src/camera.rs`), tighten portrait FOV (`desired_half_tan_x = (base_fov_y * 0.5).tan() * 1.22`, clamp `73.0_f32.to_radians()`, or `74.0` if needed for portrait label bounds).
   - `src/renderer.rs`: bump `MAX_OFFSCREEN_EDGE` to `1600` (and update unit test).
   - `src/office_scene.rs`: brighten `SkyPhase::Night` lighting (`sky [0.50, 0.60, 0.78]`, `ground [0.28, 0.24, 0.22]`, `amb 0.52`, `sun 1.35`, `sun_srgb [0.76, 0.84, 0.98]`, `clear [0.09, 0.11, 0.14]`), warm overhead pendant intensity (`2.20` night / `1.50` day), light birch desk tabletops (`[0.82, 0.68, 0.50, 1.0]`), and slightly brighter shirt emissive (`0.14` active / `0.08` idle).
3. In `flutter/triage_client/lib/models/virtual_office_scene.dart`:
   - Export `isOfficeMoodActive`, add `activeOnly`, `activeSessionCount`, and `maxFloorDesks` to `VirtualOfficeScene` and `buildVirtualOfficeScene`, update `floorPageForSession` to match `floorPool` / `maxFloorDesks`.
4. In `flutter/triage_client/lib/widgets/office_3d_texture_view.dart`:
   - Bump `maxEdge` to `1600` and DPR clamp to `(1.0, 2.0)`.
   - Add smart trailing-segment formatting (`_formatCompactSessionLabel`), mobile zoom LOD (`camDist`), collapse idle desks (`napping` / `completed`) to dots in `Smart` mode unless focused/hovered/close, suppress redundant Host waiting bubble, increase dot radius (`6.0`) / hit area (`28x28`), enlarge label typography (`13px` bold white titles, `11px` bright subtext, `12px` speech bubbles), and strengthen pill/bubble opacity & border contrast.
5. In `flutter/triage_client/lib/widgets/virtual_office_view.dart`:
   - Default `_activeOnly = true`, default `_tickerExpandedOverride` collapsed on `< 600px`, compute responsive `maxFloorDesks` (`4` < 520, `6` < 840, `9` >= 840), trim top-right HUD to Active/All filter + compact `< 1/N >` stepper + `Board` + `Scene` + `Reset zoom`, move `3D/2D`, `Labels`, `Live`, and `Ambient` into `_OfficeSettingsPopover`, add `"N idle sessions hidden -> Show All"` banner, bump typography across cards/banners/ticker, allow scrollable Whiteboard `Sessions` up to 30, and make the Inspector 200-cell context grid toggleable via `"Grid"` chip with a slim segmented bar by default.
6. Update & add Rust and Flutter tests, format, analyze, and run all Rust + Flutter checks.
7. Update `devlog/000207-fix-office-scaling-and-zfighting.md` with actual commit hash `2d416aa` -> `HEAD`, commit, push PR #240, update PR body, rebuild Android `office-wgpu` + release APK, and verify hosted APK.
