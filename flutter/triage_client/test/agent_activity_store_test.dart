import 'package:flutter_test/flutter_test.dart';
import 'package:triage_client/models/agent_activity.dart';
import 'package:triage_client/models/virtual_office_scene.dart';
import 'package:triage_client/state/agent_activity_store.dart';

void main() {
  AgentActivityEventVm sampleEvent(
    int id, {
    String sessionId = 's1',
    String kind = 'tool_use',
    int? timestampMs,
  }) {
    return AgentActivityEventVm(
      id: id,
      timestampMs: timestampMs ?? (1000 + id),
      sessionId: sessionId,
      agentKind: 'claude',
      kind: kind,
      toolName: kind == 'tool_use' ? 'Bash' : null,
      summary: 'event-$id',
    );
  }

  SessionAgentTelemetryVm sampleTelemetry(
    String sessionId, {
    String workState = 'thinking',
    int tokens = 100,
    int costMicros = 500,
    int lastEventMs = 1000,
  }) {
    return SessionAgentTelemetryVm(
      sessionId: sessionId,
      agentKind: 'claude',
      model: 'claude-sonnet-4-5',
      workState: workState,
      inputTokens: tokens,
      estimatedCostUsdMicros: costMicros,
      lastEventMs: lastEventMs,
    );
  }

  test('reducer seeds, deduplicates, caps at 500, and sorts newest first', () {
    final seedEvents = [for (var i = 1; i <= 510; i++) sampleEvent(i)];
    final state1 = reduceAgentActivity(
      const AgentActivityState(),
      AgentActivitySeeded(
        events: seedEvents,
        telemetry: [
          sampleTelemetry('s1', workState: 'thinking', tokens: 200),
          sampleTelemetry('s2', workState: 'waiting_approval', tokens: 300),
        ],
      ),
    );
    expect(state1.events.length, AgentActivityState.maxBufferedEvents);
    expect(state1.events.first.id, 510);
    expect(state1.events.last.id, 11);
    expect(state1.activeAgentCount, 2);
    expect(state1.waitingApprovalCount, 1);
    expect(state1.totalTokens, 500);
    expect(state1.totalCostUsdMicros, 1000);
    // Waiting approval sorts first in sortedTelemetry.
    expect(state1.sortedTelemetry.first.sessionId, 's2');

    // Duplicate event id replaces in place rather than duplicating.
    final updated510 = AgentActivityEventVm(
      id: 510,
      timestampMs: 9999,
      sessionId: 's1',
      kind: 'tool_result',
      summary: 'updated-510',
    );
    final state2 = reduceAgentActivity(
      state1,
      AgentActivityEventPushed(updated510),
    );
    expect(state2.events.where((e) => e.id == 510).length, 1);
    expect(state2.events.first.summary, 'updated-510');
  });

  test('reducer filters by category and session and cleans up on terminate', () {
    var state = reduceAgentActivity(
      const AgentActivityState(),
      AgentActivitySeeded(
        events: [
          sampleEvent(1, sessionId: 's1', kind: 'tool_use'),
          sampleEvent(2, sessionId: 's1', kind: 'approval_requested'),
          sampleEvent(3, sessionId: 's2', kind: 'prompt_submitted'),
        ],
        telemetry: [
          sampleTelemetry('s1', workState: 'waiting_approval'),
          sampleTelemetry('s2', workState: 'idle'),
        ],
      ),
    );

    state = reduceAgentActivity(
      state,
      const AgentActivityCategorySelected(AgentActivityCategory.approvals),
    );
    expect(state.filteredEvents.map((e) => e.id).toList(), [2]);

    state = reduceAgentActivity(
      state,
      const AgentActivityCategorySelected(AgentActivityCategory.all),
    );
    state = reduceAgentActivity(
      state,
      const AgentActivitySessionFilterSelected('s1'),
    );
    expect(state.filteredEvents.map((e) => e.id).toList(), [2, 1]);

    // Terminating s1 removes its telemetry and clears the matching sessionFilter.
    state = reduceAgentActivity(
      state,
      const AgentActivitySessionTerminated('s1'),
    );
    expect(state.telemetryBySession.containsKey('s1'), isFalse);
    expect(state.sessionFilter, isNull);
  });

  test(
    'reducer handles office viewMode and selectedOfficeSessionId transitions',
    () {
      var state = const AgentActivityState();
      expect(state.viewMode, AgentActivityViewMode.feed);
      expect(state.selectedOfficeSessionId, isNull);

      state = reduceAgentActivity(
        state,
        const AgentActivityViewModeSelected(AgentActivityViewMode.office),
      );
      expect(state.viewMode, AgentActivityViewMode.office);

      state = reduceAgentActivity(
        state,
        const AgentOfficeSessionSelected('s1'),
      );
      expect(state.selectedOfficeSessionId, 's1');

      state = reduceAgentActivity(
        state,
        const AgentActivitySessionTerminated('s1'),
      );
      expect(state.selectedOfficeSessionId, isNull);

      state = reduceAgentActivity(
        state,
        const AgentOfficeRenderModeSelected(OfficeRenderMode.mode2d),
      );
      expect(state.officeRenderMode, OfficeRenderMode.mode2d);

      state = reduceAgentActivity(
        state,
        const AgentOfficeSessionSelected('s2'),
      );
      state = reduceAgentActivity(state, const AgentActivityCleared());
      expect(state.viewMode, AgentActivityViewMode.feed);
      expect(state.selectedOfficeSessionId, isNull);
      expect(state.officeRenderMode, OfficeRenderMode.mode3d);
    },
  );

  test(
    'store emits JumpToSessionEffect when jump intent is dispatched',
    () async {
      final store = AgentActivityStore();
      addTearDown(store.dispose);

      final effects = <AgentActivityEffect>[];
      final sub = store.effects.listen(effects.add);
      addTearDown(sub.cancel);

      store.dispatch(const AgentActivityJumpToSessionRequested('s42'));
      await Future<void>.delayed(Duration.zero);

      expect(effects.length, 1);
      expect(
        effects.single,
        isA<JumpToSessionEffect>().having(
          (e) => e.sessionId,
          'sessionId',
          's42',
        ),
      );
    },
  );

  test(
    'activeAgentCount excludes completed sessions and counts active work states',
    () {
      var state = reduceAgentActivity(
        const AgentActivityState(),
        AgentActivitySeeded(
          events: const [],
          telemetry: [
            sampleTelemetry('s-think', workState: 'thinking'),
            sampleTelemetry('s-tool', workState: 'running_tool'),
            sampleTelemetry('s-wait', workState: 'waiting_approval'),
            sampleTelemetry('s-done', workState: 'completed'),
          ],
        ),
      );

      expect(state.activeAgentCount, 3);
    },
  );

  test(
    'AgentActivitySessionTerminated prunes stale session events so office desk stays gone',
    () {
      var state = reduceAgentActivity(
        const AgentActivityState(),
        AgentActivitySeeded(
          events: [
            sampleEvent(1, sessionId: 's-bye', timestampMs: 1000),
            sampleEvent(2, sessionId: 's-keep', timestampMs: 1500),
          ],
          telemetry: [
            sampleTelemetry('s-bye', workState: 'running_tool'),
            sampleTelemetry('s-keep', workState: 'thinking'),
          ],
        ),
      );

      state = reduceAgentActivity(
        state,
        const AgentActivitySessionTerminated('s-bye'),
      );

      expect(state.telemetryBySession.containsKey('s-bye'), isFalse);
      expect(state.events.any((e) => e.sessionId == 's-bye'), isFalse);
      expect(state.events.map((e) => e.sessionId), ['s-keep']);

      final scene = buildVirtualOfficeScene(
        state: state,
        sessionLabelsById: const {
          's-bye': 'triage / bye',
          's-keep': 'triage / keep',
        },
        now: DateTime(2026, 12, 16, 14, 0),
      );
      expect(scene.allDesks.map((d) => d.sessionId), ['s-keep']);
    },
  );
}
