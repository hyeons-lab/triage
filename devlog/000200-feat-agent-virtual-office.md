# 000200 - Agent Virtual Office Visualization (Phase 2)

## Agent
- Gemini (Antigravity) @ triage branch feat/agent-virtual-office

## Intent
Build Phase 2 of Agentopia-style agent observability in the Flutter client: an interactive 2.5D/isometric Virtual Office view powered directly by the MVI `AgentActivityStore`, accessible alongside the `#activity` Live Feed via a `Feed | Office` toggle.

## Decisions
- 2026-12-16T17:42-0800 Decision: Branch off `feat/agent-activity-telemetry` (`f6b53f6`) in `worktrees/agent-virtual-office` as a stacked PR (`000200`).
- 2026-12-16T17:42-0800 Decision: Keep all Virtual Office view state (`AgentActivityViewMode.feed | office` and `selectedOfficeSessionId`) inside `AgentActivityStore`'s MVI `AgentActivityState` + reducer so switching between `Feed` and `Office` preserves filter and selection state cleanly without extra ad-hoc StatefulWidget caches.
- 2026-12-16T17:42-0800 Decision: Isolate layout geometry, monitor stack calculation, tool classification, sky phase, ambient residents, and hit-testing inside a pure immutable `VirtualOfficeScene` model (`lib/models/virtual_office_scene.dart`) with zero Flutter widget dependencies so geometry and state mapping are 100% deterministic and unit-testable.
- 2026-12-16T17:42-0800 Decision: Draw the animated 2.5D/isometric office floor in Flutter using a single `CustomPainter` + `InteractiveViewer` (pan/zoom, hit-test selection, approval walk-ups to the lounge sofa, stacked monitors proportional to context fill, subagent helpers, office cat, ambient residents, and a live wall whiteboard) matching Triage's dark palette and disabling animation ticks automatically when `MediaQuery.disableAnimationsOf(context)` or `enableAnimations: false` is set.

## Progress
- [x] Create worktree `worktrees/agent-virtual-office` branched from `feat/agent-activity-telemetry` and verify no upstream tracking
- [x] Create devlog `000200` and plan `000200-01`
- [x] Extend `AgentActivityStore` MVI state and reducer for `viewMode` and `selectedOfficeSessionId`
- [x] Create pure `VirtualOfficeScene` model (`lib/models/virtual_office_scene.dart`)
- [x] Implement interactive `VirtualOfficeView` (`lib/widgets/virtual_office_view.dart`)
- [x] Wire `Feed | Office` toggle into `ChatWorkspace`
- [x] Add unit + widget tests and run full Flutter verification
- [ ] Commit, push, and open stacked PR targeting `feat/agent-activity-telemetry`
- [ ] Rebuild and reload running `triaged` web client and macOS `Triage.app`

## What Changed
- 2026-12-16T17:42-0800 `devlog/000200-feat-agent-virtual-office.md`, `devlog/plans/000200-01-agent-virtual-office.md`: Initialized branch devlog and Phase 2 plan.
- 2026-12-16T17:47-0800 `flutter/triage_client/lib/state/agent_activity_store.dart`: Added `AgentActivityViewMode` (`feed`, `office`), `selectedOfficeSessionId`, and `AgentActivityViewModeSelected` / `AgentOfficeSessionSelected` MVI intents and reducer cleanup on session termination and clear.
- 2026-12-16T17:47-0800 `flutter/triage_client/lib/models/virtual_office_scene.dart`: Implemented pure deterministic scene builder (`OfficeSkyPhase`, `OfficeToolVisualKind`, `OfficeWorkerMood`, `OfficeDeskNode`, `OfficeResidentNode`, `OfficeWhiteboardData`, `VirtualOfficeScene.hitTestSession`).
- 2026-12-16T17:47-0800 `flutter/triage_client/lib/widgets/virtual_office_view.dart`: Built interactive `VirtualOfficeView` custom painter + `InteractiveViewer` with sky window, wall clock, whiteboard, approval lounge sofa + waiting walk-ups, stacked monitors per context usage, subagent helpers, office cat, ambient residents, floating waiting banner, and desk inspector card dispatching `JumpToSessionEffect`.
- 2026-12-16T17:47-0800 `flutter/triage_client/lib/widgets/chat_workspace.dart`: Added `Feed | Office` `SegmentedButton` toggle in `_ActivityFeedView` summary bar switching cleanly between timeline feed and `VirtualOfficeView`.
- 2026-12-16T17:47-0800 `flutter/triage_client/test/{virtual_office_scene_test.dart,virtual_office_view_test.dart,agent_activity_store_test.dart,chat_workspace_test.dart}`: Added scene unit tests, narrow/desktop widget tests, MVI transition tests, and `ChatWorkspace` toggle coverage (`dart format --output=none --set-exit-if-changed` 0 changed; `flutter analyze` 0 issues; `flutter test --no-pub` 818 passed, 2 skipped).

## Commits
- HEAD: feat(flutter): add interactive virtual office view for agent activity
