# 000200-01 - Agent Virtual Office Visualization (Phase 2)

## Thinking
Phase 1 introduced `ActivityHub` in `triaged` and the MVI `AgentActivityStore` + `#activity` Live Feed in Flutter. The user wants the cozy, interactive Agentopia Virtual Office visualization directly inside Triage so each live session is represented as a desk on an open-plan floor with monitor stacks reflecting context usage, subagent helpers at the desk, waiting-approval agents walking over to the lounge to ask for review, ambient residents and an office cat keeping the floor alive, and a wall whiteboard tallying active sessions, approvals, tokens, and estimated cost.

To keep rendering fast, deterministic, and clean across macOS, Web, and mobile Flutter targets without heavy game-engine dependencies, we split the implementation into three pure layers:
1. MVI state (`AgentActivityStore`) extended with `AgentActivityViewMode` (`feed` / `office`) and `selectedOfficeSessionId`.
2. A pure scene builder (`VirtualOfficeScene` / `buildVirtualOfficeScene`) that translates `AgentActivityState` + `sessionLabelsById` + `DateTime` into normalized 2D floor coordinates, monitor counts, moods, speech bubbles, ambient residents, and hit-testing.
3. `VirtualOfficeView` using `CustomPainter` + `InteractiveViewer` + bottom/overlay inspector card that dispatches MVI intents (`AgentOfficeSessionSelected`, `AgentActivityJumpToSessionRequested`) cleanly.

## Plan
### Step 1: Worktree, Devlog, and Plan
1. Branch `feat/agent-virtual-office` off `feat/agent-activity-telemetry` in `worktrees/agent-virtual-office` and unset upstream.
2. Create `devlog/000200-feat-agent-virtual-office.md` and `devlog/plans/000200-01-agent-virtual-office.md`.

### Step 2: Extend MVI `AgentActivityStore`
1. Add `AgentActivityViewMode { feed, office }`, `viewMode`, and `selectedOfficeSessionId` to `AgentActivityState`.
2. Add `AgentActivityViewModeSelected` and `AgentOfficeSessionSelected` intents and handle them (plus session termination/clear cleanup) in `reduceAgentActivity`.

### Step 3: Pure Virtual Office Scene Model (`lib/models/virtual_office_scene.dart`)
1. Implement `OfficeSkyPhase`, `OfficeToolVisualKind`, `OfficeWorkerMood`, `OfficeDeskNode`, `OfficeResidentNode`, `OfficeWhiteboardData`, `VirtualOfficeScene`, and `buildVirtualOfficeScene`.
2. Support deterministic expanding isometric grid placement, waiting-approval lounge positioning, context-fill monitor stack count (1..3), tool classification, clipboard-safe 22-char speech bubbles, up to 3 recent events per session, ambient residents when < 3 sessions are active, and `hitTestSession`.

### Step 4: Interactive Virtual Office Widget (`lib/widgets/virtual_office_view.dart`)
1. Render sky window + analog clock, wall whiteboard, lounge sofa + human + waiting agents, coffee corner + plants, animated office cat, stacked-monitor desks, lead characters + subagent helpers + ambient residents, and selection halos inside `InteractiveViewer` + `GestureDetector`.
2. Provide compact `Ambient` & `Reset view` controls, floating `Waiting Approval` alert pill, and selected Desk Inspector Card with `Review Approval` / `Jump to Terminal` dispatching `AgentActivityJumpToSessionRequested`.

### Step 5: Wire `Feed | Office` Toggle into `ChatWorkspace`
1. Add `Feed | Office` segmented toggle in `_ActivityFeedView._buildSummaryBar` and switch body between `_ActivityFeedView` timeline and `VirtualOfficeView`.

### Step 6: Tests & Full Flutter Verification
1. Add `test/virtual_office_scene_test.dart`, `test/virtual_office_view_test.dart`, and extend `test/agent_activity_store_test.dart` and `test/chat_workspace_test.dart`.
2. Run `dart format`, `flutter analyze`, and full `flutter test --no-pub`.

### Step 7: Devlog, Commit, Push & Stacked PR
1. Update `devlog/000200-feat-agent-virtual-office.md`, commit cleanly, push to `HEAD:refs/heads/feat/agent-virtual-office`, and open PR targeting `feat/agent-activity-telemetry`.

### Step 8: Update Running `triaged` Web Bundle & `Triage.app`
1. Rebuild release `triaged` (embedding updated Flutter web build), install/sign, and run `triaged reload`.
2. Build `flutter build macos --release`, replace `/Applications/Triage.app`, relaunch, and restore any Xcode `project.pbxproj` drift in the worktree.
