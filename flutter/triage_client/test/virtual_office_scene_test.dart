import 'dart:convert';

import 'package:flutter_test/flutter_test.dart';
import 'package:triage_client/models/agent_activity.dart';
import 'package:triage_client/models/virtual_office_scene.dart';
import 'package:triage_client/state/agent_activity_store.dart';

void main() {
  test(
    'skyPhaseForHour and monitorCountForContextFill map boundaries cleanly',
    () {
      expect(skyPhaseForHour(6), OfficeSkyPhase.dawn);
      expect(skyPhaseForHour(12), OfficeSkyPhase.day);
      expect(skyPhaseForHour(18), OfficeSkyPhase.sunset);
      expect(skyPhaseForHour(23), OfficeSkyPhase.night);

      expect(monitorCountForContextFill(0.10), 1);
      expect(monitorCountForContextFill(0.40), 2);
      expect(monitorCountForContextFill(0.75), 3);
    },
  );

  test(
    'classifyOfficeTool and clipOfficeBubbleText normalize tool categories and bubbles',
    () {
      expect(classifyOfficeTool('read_file'), OfficeToolVisualKind.read);
      expect(classifyOfficeTool('grep_search'), OfficeToolVisualKind.search);
      expect(classifyOfficeTool('edit_file'), OfficeToolVisualKind.edit);
      expect(classifyOfficeTool('run_command'), OfficeToolVisualKind.execute);
      expect(classifyOfficeTool('update_steps'), OfficeToolVisualKind.think);
      expect(classifyOfficeTool('custom_mcp'), OfficeToolVisualKind.other);

      expect(clipOfficeBubbleText('   short  msg  '), 'short msg');
      expect(
        clipOfficeBubbleText('this message exceeds twenty two characters'),
        'this message exceed...',
      );
    },
  );

  test('a failed local judge does not become the office approval bubble', () {
    final scene = buildVirtualOfficeScene(
      state: const AgentActivityState(
        telemetryBySession: {
          's-wait': SessionAgentTelemetryVm(
            sessionId: 's-wait',
            workState: 'waiting_approval',
            currentTool: 'Bash',
            pendingApprovalReason: 'local model failed to load',
          ),
        },
      ),
      sessionLabelsById: const {'s-wait': 'triage / wait'},
      now: DateTime(2026, 12, 30, 12),
    );
    final desk = scene.desks.single;
    expect(desk.mood, OfficeWorkerMood.waitingApproval);
    expect(desk.bubbleText, 'Approve Bash?');
  });

  test(
    'buildVirtualOfficeScene places waiting leads at lounge and supports hitTestSession',
    () {
      final state = AgentActivityState(
        selectedOfficeSessionId: 's-run',
        events: const [
          AgentActivityEventVm(
            id: 1,
            timestampMs: 2000,
            sessionId: 's-wait',
            agentKind: 'claude',
            kind: 'approval_requested',
            toolName: 'Bash',
            summary: 'Need OK to run rm',
          ),
          AgentActivityEventVm(
            id: 2,
            timestampMs: 2500,
            sessionId: 's-run',
            agentKind: 'antigravity',
            kind: 'tool_use',
            toolName: 'edit_file',
            summary: 'Editing widget.dart',
          ),
        ],
        telemetryBySession: const {
          's-wait': SessionAgentTelemetryVm(
            sessionId: 's-wait',
            agentKind: 'claude',
            model: 'claude-sonnet-4-6',
            workState: 'waiting_approval',
            currentTool: 'Bash',
            pendingApprovalReason: 'Confirm dangerous bash call',
            contextUsedTokens: 160000,
            contextWindowTokens: 200000,
            inputTokens: 12000,
            outputTokens: 3000,
            estimatedCostUsdMicros: 50000,
            lastEventMs: 2000,
          ),
          's-run': SessionAgentTelemetryVm(
            sessionId: 's-run',
            agentKind: 'antigravity',
            model: 'gemini-3-pro',
            workState: 'running_tool',
            currentTool: 'edit_file',
            activeSubagents: ['researcher', 'reviewer'],
            contextUsedTokens: 50000,
            contextWindowTokens: 200000,
            inputTokens: 4000,
            outputTokens: 1000,
            estimatedCostUsdMicros: 20000,
            lastEventMs: 2500,
          ),
        },
      );

      final scene = buildVirtualOfficeScene(
        state: state,
        sessionLabelsById: const {
          's-wait': 'triage / wait',
          's-run': 'triage / run',
        },
        now: DateTime(2026, 12, 16, 22, 15),
        showAmbientLife: true,
      );

      expect(scene.skyPhase, OfficeSkyPhase.night);
      expect(scene.formattedClock12h, '10:15 PM');
      expect(scene.desks.length, 2);
      expect(scene.residents.length, 1);
      expect(scene.selectedDesk?.sessionId, 's-run');
      expect(scene.whiteboard.activeAgents, 2);
      expect(scene.whiteboard.waitingApprovals, 1);

      final waitDesk = scene.desks.firstWhere((d) => d.sessionId == 's-wait');
      final runDesk = scene.desks.firstWhere((d) => d.sessionId == 's-run');
      expect(waitDesk.mood, OfficeWorkerMood.waitingApproval);
      expect(waitDesk.bubbleText, 'Confirm dangerous bash call');
      expect(waitDesk.statusSubtext, 'Claude · 80% ctx · 15k tok');
      expect(waitDesk.monitorCount, 3);
      expect(waitDesk.workerPosition.dx, lessThan(0.30));
      expect(runDesk.mood, OfficeWorkerMood.typing);
      expect(runDesk.bubbleText, 'Editing widget.dart');
      expect(runDesk.statusSubtext, 'Antigravity · 25% ctx · 5k tok · +2 sub');
      expect(runDesk.monitorCount, 1);
      expect(runDesk.activeSubagents, ['researcher', 'reviewer']);

      expect(scene.hitTestSession(waitDesk.workerPosition), 's-wait');
      expect(scene.hitTestSession(runDesk.deskPosition), 's-run');
      expect(scene.hitTestSession(const Offset(0.01, 0.01)), isNull);

      final quietScene = buildVirtualOfficeScene(
        state: state,
        sessionLabelsById: const {},
        now: DateTime(2026, 12, 16, 14, 0),
        showAmbientLife: false,
      );
      expect(quietScene.skyPhase, OfficeSkyPhase.day);
      expect(quietScene.residents, isEmpty);
      expect(scene.whiteboard.totalInputTokens, 16000);
      expect(scene.whiteboard.totalOutputTokens, 4000);
      expect(waitDesk.inputTokens, 12000);
      expect(waitDesk.outputTokens, 3000);

      final dawnOverride = buildVirtualOfficeScene(
        state: state,
        sessionLabelsById: const {},
        now: DateTime(2026, 12, 16, 14, 0),
        clockOverrideMinutes: 390,
      );
      expect(dawnOverride.skyPhase, OfficeSkyPhase.dawn);
      expect(dawnOverride.formattedClock12h, '6:30 AM');

      final nowRef = DateTime(2026, 12, 17, 12, 0, 0);
      expect(formatRelativeAge(0, nowRef), '--');
      expect(
        formatRelativeAge(
          nowRef.subtract(const Duration(seconds: 4)).millisecondsSinceEpoch,
          nowRef,
        ),
        'just now',
      );
      expect(
        formatRelativeAge(
          nowRef.subtract(const Duration(seconds: 45)).millisecondsSinceEpoch,
          nowRef,
        ),
        '45s ago',
      );
      expect(
        formatRelativeAge(
          nowRef.subtract(const Duration(minutes: 5)).millisecondsSinceEpoch,
          nowRef,
        ),
        '5m ago',
      );
      expect(
        formatRelativeAge(
          nowRef.subtract(const Duration(hours: 2)).millisecondsSinceEpoch,
          nowRef,
        ),
        '2h ago',
      );
    },
  );

  test(
    'buildVirtualOfficeScene paginates large session counts without desk overlap',
    () {
      final telemetry = <String, SessionAgentTelemetryVm>{};
      final events = <AgentActivityEventVm>[];
      for (var i = 0; i < 94; i++) {
        final id = 's-${i.toString().padLeft(2, '0')}';
        final workState = switch (i) {
          85 => 'waiting_approval',
          86 => 'running_tool',
          87 => 'thinking',
          _ => 'idle',
        };
        telemetry[id] = SessionAgentTelemetryVm(
          sessionId: id,
          agentKind: i.isEven ? 'claude' : 'antigravity',
          model: 'claude-sonnet-4-6',
          workState: workState,
          contextUsedTokens: 10000,
          contextWindowTokens: 200000,
          inputTokens: 100,
          outputTokens: 50,
          lastEventMs: 1000 + i,
        );
        if (i == 84) {
          events.add(
            const AgentActivityEventVm(
              id: 1,
              timestampMs: 5000,
              sessionId: 's-84',
              agentKind: 'claude',
              kind: 'tool_result',
              toolName: 'Bash',
              summary: 'Command failed with exit code 1',
            ),
          );
        }
      }

      // Select an item that lands on a later floor to verify selectedDesk still resolves.
      final state = AgentActivityState(
        selectedOfficeSessionId: 's-00',
        events: events,
        telemetryBySession: telemetry,
      );

      final page0 = buildVirtualOfficeScene(
        state: state,
        sessionLabelsById: const {},
        now: DateTime(2026, 12, 16, 14, 0),
      );
      expect(page0.desks.length, kMaxOfficeFloorDesks);
      expect(page0.allDesks.length, 94);
      expect(page0.floorPage, 0);
      expect(page0.floorCount, 11);
      expect(page0.overflowDeskCount, 85);
      expect(page0.selectedDesk?.sessionId, 's-00');

      // Priority order: waitingApproval (s-85), errorSpark (s-84), typing/thinking (s-87, s-86).
      expect(page0.desks[0].sessionId, 's-85');
      expect(page0.desks[1].sessionId, 's-84');
      expect(
        page0.desks.take(4).map((d) => d.sessionId),
        containsAll(['s-85', 's-84', 's-86', 's-87']),
      );

      // Every pair of visible floor desks keeps >= 0.22 normalized spacing (no overlap / z-fighting).
      for (var i = 0; i < page0.desks.length; i++) {
        for (var j = i + 1; j < page0.desks.length; j++) {
          final dist =
              (page0.desks[i].deskPosition - page0.desks[j].deskPosition)
                  .distance;
          expect(dist, greaterThanOrEqualTo(0.22));
        }
      }

      final page1 = buildVirtualOfficeScene(
        state: state,
        sessionLabelsById: const {},
        now: DateTime(2026, 12, 16, 14, 0),
        floorPage: 1,
      );
      expect(page1.floorPage, 1);
      expect(page1.desks.length, kMaxOfficeFloorDesks);
      expect(page1.floorPageForSession('s-85'), 0);
      expect(page1.floorPageForSession('s-00'), 10);

      final lastPage = buildVirtualOfficeScene(
        state: state,
        sessionLabelsById: const {},
        now: DateTime(2026, 12, 16, 14, 0),
        floorPage: 99,
      );
      expect(lastPage.floorPage, 10);
      expect(lastPage.desks.length, 4);

      final activeOnly = buildVirtualOfficeScene(
        state: state,
        sessionLabelsById: const {},
        now: DateTime(2026, 12, 16, 14, 0),
        activeOnly: true,
        maxFloorDesks: 4,
      );
      expect(activeOnly.activeOnly, isTrue);
      expect(activeOnly.activeSessionCount, 4);
      expect(activeOnly.allDesks.length, 94);
      expect(activeOnly.desks.length, 4);
      expect(activeOnly.floorCount, 1);

      final pagedMobile = buildVirtualOfficeScene(
        state: state,
        sessionLabelsById: const {},
        now: DateTime(2026, 12, 16, 14, 0),
        activeOnly: false,
        maxFloorDesks: 4,
      );
      expect(pagedMobile.desks.length, 4);
      expect(pagedMobile.floorCount, 24);
      expect(pagedMobile.floorPageForSession('s-00'), 23);

      final labeled = buildVirtualOfficeScene(
        state: const AgentActivityState(
          telemetryBySession: {
            'session-1': SessionAgentTelemetryVm(
              sessionId: 'session-1',
              agentKind: 'claude',
              workState: 'thinking',
              lastEventMs: 2000,
            ),
            'ext-uuid-2': SessionAgentTelemetryVm(
              sessionId: 'ext-uuid-2',
              agentKind: 'antigravity',
              workState: 'thinking',
              lastEventMs: 1000,
            ),
          },
        ),
        sessionLabelsById: const {'session-1': 'triage / main'},
        now: DateTime(2026, 12, 16, 14, 0),
      );
      expect(labeled.allDesks.first.sessionId, 'session-1');
      expect(labeled.allDesks.first.hasTerminalSession, isTrue);
      expect(labeled.allDesks.last.sessionId, 'ext-uuid-2');
      expect(labeled.allDesks.last.hasTerminalSession, isFalse);
    },
  );

  test(
    'truncateRunesWithEllipsis and clipOfficeBubbleText do not split surrogate pairs',
    () {
      const emojis = '😀😁😂😃😄😅😆';
      final truncated = truncateRunesWithEllipsis(emojis, 6);
      expect(truncated, '😀😁😂...');
      expect(() => jsonEncode({'text': truncated}), returnsNormally);
      for (var i = 0; i < truncated.codeUnits.length; i++) {
        final unit = truncated.codeUnits[i];
        if (unit >= 0xD800 && unit <= 0xDBFF) {
          expect(i + 1, lessThan(truncated.codeUnits.length));
        }
      }

      final clipped = clipOfficeBubbleText('😀😁😂😃😄😅😆😆', maxChars: 6);
      expect(clipped, '😀😁😂...');
      expect(() => jsonEncode({'bubble': clipped}), returnsNormally);
    },
  );
}
