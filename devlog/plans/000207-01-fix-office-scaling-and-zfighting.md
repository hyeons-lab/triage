# 000207-01 - Fix Virtual Office Scaling & Z-Fighting Lines

## Thinking
The daemon has 94 live sessions, and `buildVirtualOfficeScene` in `flutter/triage_client/lib/models/virtual_office_scene.dart` puts every session from `state.sortedTelemetry` into `scene.desks` without capping or pagination. `_computeDeskSlots` caps `cols <= 3` and squeezes `rows = ceil(count / 3)` into a fixed `6.8m x 5.0m` world region while each 3D desk rig (`spawn_desk_rig`) is `2.36m x 1.75m` with coplanar `halo_pad` and `tabletop` planes. Above 9 desks, desks overlap directly and cause coplanar z-fighting stripes across the floor and surfaces plus excessive GPU instances. On mobile (`SHADOW_MAP_SIZE = 1024`), `pbr.wgsl` also uses a small `0.0008` minimum shadow bias that can show faint shadow-acne lines at grazing angles.

Paginating the floor at `kMaxOfficeFloorDesks = 9` (3x3 non-overlapping grid sorted by operational priority) while keeping `allDesks` complete for the Whiteboard, Waiting Banner, Live Ticker, and Inspector preserves full visibility of all sessions without visual overlap. Adding defense-in-depth in Rust (`MAX_RENDERED_DESKS = 12` cap, deterministic per-desk Y micro-offset, and slightly stronger Android shadow bias) eliminates coplanar z-fighting and shadow acne regardless of client payload size.

## Plan
1. Create stacked worktree `worktrees/fix-office-scaling-and-zfighting` off `fix/android-approval-flicker`, verify upstream is unset, and initialize devlog `000207` and plan `000207-01`.
2. In `flutter/triage_client/lib/models/virtual_office_scene.dart`:
   - Export `const int kMaxOfficeFloorDesks = 9;`.
   - Extend `VirtualOfficeScene` with `allDesks`, `floorPage`, `floorCount`, `overflowDeskCount`, `floorPageForSession(sessionId)`, and update `selectedDesk` to search `allDesks`.
   - Priority-sort telemetry sessions (`waitingApproval`, `errorSpark`, `typing`/`thinking`, `completed`/`napping`, then `lastEventMs` desc, then `sessionId`), paginate into floors of 9 desks, compute clean non-overlapping `_computeDeskSlots` (`minX = 0.36..0.82`, `minY = 0.34..0.80`, zero stagger for 3 cols), and distribute waiting lounge workers cleanly.
3. In `flutter/triage_client/lib/widgets/virtual_office_view.dart`:
   - Track `_floorPage`, jump floor automatically when selecting an off-floor session from Whiteboard, Live Ticker, or Waiting Banner, switch whole-office consumers (`waitingDesk`, live ticker, empty banner, `_WhiteboardBreakdownCard`) to `scene.allDesks`, and add a `Floor X/Y` chip to the HUD bar when `scene.floorCount > 1`.
4. In `office-wgpu`:
   - Add `MAX_RENDERED_DESKS = 12` priority cap in `OfficeWorld::apply_input` (`src/scene.rs`) + unit test.
   - Apply `(desk_index % 12) as f32 * 0.0006` Y micro-offset per desk rig in `update_desk_rig` (`src/office_scene.rs`).
   - Tune shadow bias (`slope_scale: 2.5`, Android `sun_color_bias.w = 0.0035`, `pbr.wgsl` floor `0.0012`).
5. Add unit and widget tests in Flutter, verify Rust (`cargo fmt`, `cargo test`, `cargo clippy`, `cargo ndk clippy`) and Flutter (`dart format`, `flutter analyze`, `flutter test`).
6. Update devlog, commit, push explicitly (`HEAD:refs/heads/fix/office-scaling-and-zfighting`), open stacked PR targeting `fix/android-approval-flicker`, rebuild `office-wgpu` Android libs + release APK, and host on `http://100.104.160.90:8080/app-release.apk`.
