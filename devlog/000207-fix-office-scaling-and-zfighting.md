# 000207 - Fix Virtual Office Scaling & Z-Fighting Lines

## Agent
- Gemini (Antigravity) @ triage branch fix/office-scaling-and-zfighting

## Intent
Fix the odd z-fighting lines and non-scaling desk layout in the Virtual Office when many live sessions (e.g. 90+) exist, by paginating the floor cleanly into non-overlapping 3x3 floors, hardening `office-wgpu` desk limits and Y separation, and tuning mobile shadow bias.

## Decisions
- 2026-12-19T18:58-0800 Decision: Cap each rendered office floor at `kMaxOfficeFloorDesks = 9` (non-overlapping 3x3 grid with clear walkways/aisles inside normalized `0.34..0.80` x `0.36..0.82`) priority-sorted by urgency (`waitingApproval`, `errorSpark`, `typing`/`thinking`, `completed`/`napping`, then `lastEventMs` descending), while preserving every session in `VirtualOfficeScene.allDesks` so the Whiteboard, Waiting Banner, Live Ticker, and Inspector remain complete and jump to the corresponding floor on selection.
- 2026-12-19T18:58-0800 Decision: Add defense-in-depth in Rust `office-wgpu`: cap rendered desks in `OfficeWorld::apply_input` at `MAX_RENDERED_DESKS = 12` by selection/mood priority, apply a deterministic `(desk_index % 12) * 0.0006` Y micro-offset per desk rig in `update_desk_rig` to eliminate coplanar surface z-fighting, and raise shadow `slope_scale` (`2.5`), Android shadow bias (`0.0035`), and shader bias floor (`0.0012`) to prevent grazing-angle shadow acne on 1024px mobile shadow maps.

## Progress
- [x] Create stacked worktree `worktrees/fix-office-scaling-and-zfighting` off `fix/android-approval-flicker` and verify no upstream
- [x] Initialize branch devlog and plan `devlog/plans/000207-01-fix-office-scaling-and-zfighting.md`
- [x] Add Flutter floor pagination and non-overlapping 3x3 desk layout
- [x] Harden Rust `office-wgpu` scaling cap, Y micro-offset, and mobile shadow bias
- [x] Add unit/widget tests and run Rust + Flutter verification
- [x] Update devlog, commit, push, open stacked PR, and rebuild/host updated APK

## What Changed
- 2026-12-19T18:54-0800 `devlog/000207-fix-office-scaling-and-zfighting.md`, `devlog/plans/000207-01-fix-office-scaling-and-zfighting.md`: Initialized branch devlog and implementation plan.
- 2026-12-19T18:58-0800 `flutter/triage_client/lib/models/virtual_office_scene.dart`, `flutter/triage_client/lib/widgets/virtual_office_view.dart`: Added `kMaxOfficeFloorDesks = 9`, `allDesks`, `floorPage`, `floorCount`, `overflowDeskCount`, `floorPageForSession`, non-overlapping `3x3` slot bounds (`minX = 0.34..0.80`, `minY = 0.36..0.82`), priority sorting, lounge waiting-slot grid distribution, HUD `Floor X/Y` selector chip, auto-floor jump on session selection, and `allDesks` aggregation for Whiteboard, Live Ticker, empty banner, and Waiting Banner.
- 2026-12-19T18:58-0800 `office-wgpu/src/scene.rs`, `office-wgpu/src/office_scene.rs`, `office-wgpu/crates/triage-engine3d/src/renderer/mod.rs`, `office-wgpu/crates/triage-engine3d/src/renderer/shaders/pbr.wgsl`: Added `MAX_RENDERED_DESKS = 12` priority cap in `OfficeWorld::apply_input`, per-desk Y micro-offset `(desk_index % 12) * 0.0006` in `update_desk_rig`, and tuned shadow slope/Android bias (`slope_scale: 2.5`, Android `0.0035`, WGSL floor `0.0012`).
- 2026-12-19T18:58-0800 `flutter/triage_client/test/virtual_office_scene_test.dart`, `flutter/triage_client/test/virtual_office_view_test.dart`: Added 94-session pagination/spacing tests and >9 session HUD/Whiteboard widget test; verified Rust (`cargo fmt --check`, `cargo test --workspace` 7 + 22 passed, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo ndk --platform 24 -t arm64-v8a clippy -- -D warnings`) and Flutter (`dart format`, `flutter analyze` 0 issues, 22/22 tests passed across `virtual_office_scene_test.dart`, `virtual_office_view_test.dart`, and `office_3d_texture_view_test.dart`).

## Commits
- HEAD: fix(office): paginate virtual office floors and prevent desk overlap z-fighting
