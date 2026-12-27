import 'dart:async';

import 'package:flutter/foundation.dart';
import 'package:triage_client/models/agent_activity.dart';

enum AgentActivityCategory {
  all('All'),
  approvals('Approvals'),
  tools('Tools'),
  subagents('Subagents'),
  prompts('Prompts');

  const AgentActivityCategory(this.label);
  final String label;
}

enum AgentActivityViewMode {
  feed('Feed'),
  office('Office');

  const AgentActivityViewMode(this.label);
  final String label;
}

enum OfficeRenderMode {
  mode3d('3D'),
  mode2d('2D');

  const OfficeRenderMode(this.label);
  final String label;
}

@immutable
class AgentActivityState {
  const AgentActivityState({
    this.events = const <AgentActivityEventVm>[],
    this.telemetryBySession = const <String, SessionAgentTelemetryVm>{},
    this.categoryFilter = AgentActivityCategory.all,
    this.sessionFilter,
    this.viewMode = AgentActivityViewMode.feed,
    this.selectedOfficeSessionId,
    this.officeRenderMode = OfficeRenderMode.mode3d,
  });

  static const int maxBufferedEvents = 500;

  final List<AgentActivityEventVm> events;
  final Map<String, SessionAgentTelemetryVm> telemetryBySession;
  final AgentActivityCategory categoryFilter;
  final String? sessionFilter;
  final AgentActivityViewMode viewMode;
  final String? selectedOfficeSessionId;
  final OfficeRenderMode officeRenderMode;

  int get activeAgentCount => telemetryBySession.values
      .where((t) => isAgentWorkStateActive(t.workState))
      .length;

  int get waitingApprovalCount => telemetryBySession.values
      .where((t) => t.workState == 'waiting_approval')
      .length;

  int get totalTokens => telemetryBySession.values.fold<int>(
    0,
    (sum, item) => sum + item.totalTokens,
  );

  int get totalCostUsdMicros => telemetryBySession.values.fold<int>(
    0,
    (sum, item) => sum + item.estimatedCostUsdMicros,
  );

  List<SessionAgentTelemetryVm> get sortedTelemetry {
    final items = telemetryBySession.values.toList();
    items.sort((a, b) {
      final aWaiting = a.workState == 'waiting_approval' ? 0 : 1;
      final bWaiting = b.workState == 'waiting_approval' ? 0 : 1;
      if (aWaiting != bWaiting) return aWaiting.compareTo(bWaiting);
      final tsCmp = b.lastEventMs.compareTo(a.lastEventMs);
      if (tsCmp != 0) return tsCmp;
      return a.sessionId.compareTo(b.sessionId);
    });
    return items;
  }

  List<AgentActivityEventVm> get filteredEvents {
    return events.where((event) {
      if (sessionFilter != null && event.sessionId != sessionFilter) {
        return false;
      }
      return switch (categoryFilter) {
        AgentActivityCategory.all => true,
        AgentActivityCategory.approvals =>
          event.kind == 'approval_requested' ||
              event.kind == 'approval_decided',
        AgentActivityCategory.tools =>
          event.kind == 'tool_use' || event.kind == 'tool_result',
        AgentActivityCategory.subagents =>
          event.kind == 'subagent_started' || event.kind == 'subagent_stopped',
        AgentActivityCategory.prompts =>
          event.kind == 'prompt_submitted' || event.kind == 'turn_completed',
      };
    }).toList();
  }

  AgentActivityState copyWith({
    List<AgentActivityEventVm>? events,
    Map<String, SessionAgentTelemetryVm>? telemetryBySession,
    AgentActivityCategory? categoryFilter,
    String? sessionFilter,
    bool clearSessionFilter = false,
    AgentActivityViewMode? viewMode,
    String? selectedOfficeSessionId,
    bool clearSelectedOfficeSession = false,
    OfficeRenderMode? officeRenderMode,
  }) {
    return AgentActivityState(
      events: events ?? this.events,
      telemetryBySession: telemetryBySession ?? this.telemetryBySession,
      categoryFilter: categoryFilter ?? this.categoryFilter,
      sessionFilter: clearSessionFilter
          ? null
          : (sessionFilter ?? this.sessionFilter),
      viewMode: viewMode ?? this.viewMode,
      selectedOfficeSessionId: clearSelectedOfficeSession
          ? null
          : (selectedOfficeSessionId ?? this.selectedOfficeSessionId),
      officeRenderMode: officeRenderMode ?? this.officeRenderMode,
    );
  }
}

sealed class AgentActivityIntent {
  const AgentActivityIntent();
}

final class AgentActivitySeeded extends AgentActivityIntent {
  const AgentActivitySeeded({required this.events, required this.telemetry});

  final List<AgentActivityEventVm> events;
  final List<SessionAgentTelemetryVm> telemetry;
}

final class AgentActivityEventPushed extends AgentActivityIntent {
  const AgentActivityEventPushed(this.event);

  final AgentActivityEventVm event;
}

final class AgentTelemetryPushed extends AgentActivityIntent {
  const AgentTelemetryPushed(this.telemetry);

  final SessionAgentTelemetryVm telemetry;
}

final class AgentActivitySessionTerminated extends AgentActivityIntent {
  const AgentActivitySessionTerminated(this.sessionId);

  final String sessionId;
}

final class AgentActivityCategorySelected extends AgentActivityIntent {
  const AgentActivityCategorySelected(this.category);

  final AgentActivityCategory category;
}

final class AgentActivitySessionFilterSelected extends AgentActivityIntent {
  const AgentActivitySessionFilterSelected(this.sessionId);

  final String? sessionId;
}

final class AgentActivityCleared extends AgentActivityIntent {
  const AgentActivityCleared();
}

final class AgentActivityJumpToSessionRequested extends AgentActivityIntent {
  const AgentActivityJumpToSessionRequested(this.sessionId);

  final String sessionId;
}

final class AgentActivityViewModeSelected extends AgentActivityIntent {
  const AgentActivityViewModeSelected(this.mode);

  final AgentActivityViewMode mode;
}

final class AgentOfficeSessionSelected extends AgentActivityIntent {
  const AgentOfficeSessionSelected(this.sessionId);

  final String? sessionId;
}

final class AgentOfficeRenderModeSelected extends AgentActivityIntent {
  const AgentOfficeRenderModeSelected(this.mode);

  final OfficeRenderMode mode;
}

sealed class AgentActivityEffect {
  const AgentActivityEffect();
}

final class JumpToSessionEffect extends AgentActivityEffect {
  const JumpToSessionEffect(this.sessionId);

  final String sessionId;
}

List<AgentActivityEventVm> _mergeNewestFirst(
  List<AgentActivityEventVm> existing,
  Iterable<AgentActivityEventVm> incoming,
) {
  final byId = <int, AgentActivityEventVm>{};
  for (final e in existing) {
    byId[e.id] = e;
  }
  for (final e in incoming) {
    byId[e.id] = e;
  }
  final merged = byId.values.toList()
    ..sort((a, b) {
      final tsCmp = b.timestampMs.compareTo(a.timestampMs);
      if (tsCmp != 0) return tsCmp;
      return b.id.compareTo(a.id);
    });
  if (merged.length > AgentActivityState.maxBufferedEvents) {
    return List<AgentActivityEventVm>.unmodifiable(
      merged.sublist(0, AgentActivityState.maxBufferedEvents),
    );
  }
  return List<AgentActivityEventVm>.unmodifiable(merged);
}

/// Pure MVI state transition reducer for agent activity & live telemetry.
AgentActivityState reduceAgentActivity(
  AgentActivityState state,
  AgentActivityIntent intent,
) {
  return switch (intent) {
    AgentActivitySeeded(:final events, :final telemetry) => state.copyWith(
      events: _mergeNewestFirst(const [], events),
      telemetryBySession: Map<String, SessionAgentTelemetryVm>.unmodifiable({
        for (final item in telemetry) item.sessionId: item,
      }),
    ),
    AgentActivityEventPushed(:final event) => state.copyWith(
      events: _mergeNewestFirst(state.events, [event]),
    ),
    AgentTelemetryPushed(:final telemetry) => state.copyWith(
      telemetryBySession: Map<String, SessionAgentTelemetryVm>.unmodifiable({
        ...state.telemetryBySession,
        telemetry.sessionId: telemetry,
      }),
    ),
    AgentActivitySessionTerminated(:final sessionId) => state.copyWith(
      events: List<AgentActivityEventVm>.unmodifiable([
        for (final event in state.events)
          if (event.sessionId != sessionId) event,
      ]),
      telemetryBySession: Map<String, SessionAgentTelemetryVm>.unmodifiable({
        for (final entry in state.telemetryBySession.entries)
          if (entry.key != sessionId) entry.key: entry.value,
      }),
      clearSessionFilter: state.sessionFilter == sessionId,
      clearSelectedOfficeSession: state.selectedOfficeSessionId == sessionId,
    ),
    AgentActivityCategorySelected(:final category) => state.copyWith(
      categoryFilter: category,
    ),
    AgentActivitySessionFilterSelected(:final sessionId) => state.copyWith(
      sessionFilter: sessionId,
      clearSessionFilter: sessionId == null,
    ),
    AgentActivityViewModeSelected(:final mode) => state.copyWith(
      viewMode: mode,
    ),
    AgentOfficeSessionSelected(:final sessionId) => state.copyWith(
      selectedOfficeSessionId: sessionId,
      clearSelectedOfficeSession: sessionId == null,
    ),
    AgentOfficeRenderModeSelected(:final mode) => state.copyWith(
      officeRenderMode: mode,
    ),
    AgentActivityCleared() => const AgentActivityState(),
    AgentActivityJumpToSessionRequested() => state,
  };
}

class AgentActivityStore extends ValueNotifier<AgentActivityState> {
  AgentActivityStore([super.initialState = const AgentActivityState()]);

  final StreamController<AgentActivityEffect> _effectController =
      StreamController<AgentActivityEffect>.broadcast();

  Stream<AgentActivityEffect> get effects => _effectController.stream;

  void dispatch(AgentActivityIntent intent) {
    value = reduceAgentActivity(value, intent);
    if (intent is AgentActivityJumpToSessionRequested) {
      if (!_effectController.isClosed) {
        _effectController.add(JumpToSessionEffect(intent.sessionId));
      }
    }
  }

  @override
  void dispose() {
    unawaited(_effectController.close());
    super.dispose();
  }
}
