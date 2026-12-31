import 'dart:math' as math;
import 'dart:ui' show Offset;

import 'package:flutter/foundation.dart';
import 'package:triage_client/models/agent_activity.dart';
import 'package:triage_client/state/agent_activity_store.dart';
import 'package:triage_client/terminal/approval_prompt_parser.dart';

const int kMaxOfficeFloorDesks = 9;

enum OfficeSkyPhase { dawn, day, sunset, night }

enum OfficeToolVisualKind { read, edit, execute, search, think, other }

enum OfficeWorkerMood {
  typing,
  thinking,
  waitingApproval,
  napping,
  completed,
  errorSpark,
}

@immutable
class OfficeDeskNode {
  const OfficeDeskNode({
    required this.sessionId,
    required this.label,
    this.agentKind,
    this.model,
    required this.workState,
    required this.mood,
    required this.toolKind,
    this.currentTool,
    this.pendingApprovalReason,
    this.bubbleText,
    required this.contextFillFraction,
    required this.monitorCount,
    required this.totalTokens,
    required this.estimatedCostUsdMicros,
    this.inputTokens = 0,
    this.outputTokens = 0,
    this.cacheReadTokens = 0,
    this.cacheCreationTokens = 0,
    this.lastEventMs = 0,
    required this.contextUsedTokens,
    required this.contextWindowTokens,
    this.activeSubagents = const <String>[],
    required this.deskPosition,
    required this.workerPosition,
    required this.isSelected,
    this.hasTerminalSession = true,
    this.recentEvents = const <AgentActivityEventVm>[],
  });

  final String sessionId;
  final String label;
  final String? agentKind;
  final String? model;
  final String workState;
  final OfficeWorkerMood mood;
  final OfficeToolVisualKind toolKind;
  final String? currentTool;
  final String? pendingApprovalReason;
  final String? bubbleText;
  final double contextFillFraction;
  final int monitorCount;
  final int totalTokens;
  final int estimatedCostUsdMicros;
  final int inputTokens;
  final int outputTokens;
  final int cacheReadTokens;
  final int cacheCreationTokens;
  final int lastEventMs;
  final int contextUsedTokens;
  final int contextWindowTokens;
  final List<String> activeSubagents;
  final Offset deskPosition;
  final Offset workerPosition;
  final bool isSelected;
  final bool hasTerminalSession;
  final List<AgentActivityEventVm> recentEvents;

  String get statusSubtext {
    final parts = <String>[];
    final kind = (agentKind ?? '').trim();
    if (kind.isNotEmpty) {
      parts.add('${kind[0].toUpperCase()}${kind.substring(1).toLowerCase()}');
    }
    if (contextWindowTokens > 0) {
      parts.add('${(contextFillFraction * 100).round()}% ctx');
    }
    if (totalTokens > 0) {
      parts.add('${formatCompactTokens(totalTokens)} tok');
    }
    if (activeSubagents.isNotEmpty) {
      parts.add('+${activeSubagents.length} sub');
    }
    if (parts.isEmpty) {
      if (workState == 'completed') return 'Completed';
      if (workState != 'idle' && workState.isNotEmpty) return 'Active';
      return 'Idle';
    }
    return parts.join(' · ');
  }
}

@immutable
class OfficeResidentNode {
  const OfficeResidentNode({
    required this.id,
    required this.name,
    required this.accentColorValue,
    required this.basePosition,
    required this.activityLabel,
  });

  final String id;
  final String name;
  final int accentColorValue;
  final Offset basePosition;
  final String activityLabel;
}

@immutable
class OfficeWhiteboardData {
  const OfficeWhiteboardData({
    required this.activeAgents,
    required this.waitingApprovals,
    required this.totalTokens,
    required this.totalCostUsdMicros,
    required this.stickyNoteCount,
    this.totalInputTokens = 0,
    this.totalOutputTokens = 0,
    this.totalCacheReadTokens = 0,
    this.totalCacheCreationTokens = 0,
  });

  final int activeAgents;
  final int waitingApprovals;
  final int totalTokens;
  final int totalCostUsdMicros;
  final int stickyNoteCount;
  final int totalInputTokens;
  final int totalOutputTokens;
  final int totalCacheReadTokens;
  final int totalCacheCreationTokens;
}

String formatRelativeAge(int timestampMs, DateTime now) {
  if (timestampMs <= 0) return '--';
  final diffSec = math.max(
    0,
    (now.millisecondsSinceEpoch - timestampMs) ~/ 1000,
  );
  if (diffSec < 10) return 'just now';
  if (diffSec < 60) return '${diffSec}s ago';
  final diffMin = diffSec ~/ 60;
  if (diffMin < 60) return '${diffMin}m ago';
  final diffHrs = diffMin ~/ 60;
  if (diffHrs < 24) return '${diffHrs}h ago';
  return '${diffHrs ~/ 24}d ago';
}

@immutable
class VirtualOfficeScene {
  const VirtualOfficeScene({
    required this.skyPhase,
    required this.clockHour,
    required this.clockMinute,
    required this.desks,
    required this.residents,
    required this.whiteboard,
    this.selectedSessionId,
    List<OfficeDeskNode>? allDesks,
    this.floorPage = 0,
    this.floorCount = 1,
    this.activeOnly = false,
    this.activeSessionCount = 0,
    this.maxFloorDesks = kMaxOfficeFloorDesks,
  }) : _allDesks = allDesks;

  final OfficeSkyPhase skyPhase;
  final int clockHour;
  final int clockMinute;
  final List<OfficeDeskNode> desks;
  final List<OfficeDeskNode>? _allDesks;
  final List<OfficeResidentNode> residents;
  final OfficeWhiteboardData whiteboard;
  final String? selectedSessionId;
  final int floorPage;
  final int floorCount;
  final bool activeOnly;
  final int activeSessionCount;
  final int maxFloorDesks;

  List<OfficeDeskNode> get allDesks => _allDesks ?? desks;

  int get overflowDeskCount => math.max(0, allDesks.length - desks.length);

  int? floorPageForSession(String sessionId) {
    final pool = activeOnly
        ? allDesks.where((d) => isOfficeMoodActive(d.mood)).toList()
        : allDesks;
    final idx = pool.indexWhere((d) => d.sessionId == sessionId);
    if (idx < 0) return null;
    final perFloor = math.max(1, maxFloorDesks);
    return idx ~/ perFloor;
  }

  String get formattedClock12h {
    final h12 = clockHour % 12 == 0 ? 12 : clockHour % 12;
    final period = clockHour >= 12 ? 'PM' : 'AM';
    final mm = clockMinute.toString().padLeft(2, '0');
    return '$h12:$mm $period';
  }

  OfficeDeskNode? get selectedDesk {
    final target = selectedSessionId;
    if (target == null) return null;
    for (final desk in allDesks) {
      if (desk.sessionId == target) return desk;
    }
    return null;
  }

  /// Resolves a tap in normalized floor coordinates (`0..1`) to the closest
  /// matching session, checking waiting-approval characters at the lounge
  /// before desk stations.
  String? hitTestSession(Offset normalizedPos, {double radius = 0.085}) {
    final maxDistSq = radius * radius;
    String? bestSession;
    var bestDistSq = maxDistSq;

    for (final desk in desks) {
      if (desk.mood == OfficeWorkerMood.waitingApproval) {
        final d = (desk.workerPosition - normalizedPos).distanceSquared;
        if (d <= bestDistSq) {
          bestDistSq = d;
          bestSession = desk.sessionId;
        }
      }
    }
    if (bestSession != null) return bestSession;

    for (final desk in desks) {
      final dDesk = (desk.deskPosition - normalizedPos).distanceSquared;
      if (dDesk <= bestDistSq) {
        bestDistSq = dDesk;
        bestSession = desk.sessionId;
      }
      final dWorker = (desk.workerPosition - normalizedPos).distanceSquared;
      if (dWorker <= bestDistSq) {
        bestDistSq = dWorker;
        bestSession = desk.sessionId;
      }
    }
    return bestSession;
  }
}

OfficeSkyPhase skyPhaseForHour(int hour) {
  if (hour >= 5 && hour < 8) return OfficeSkyPhase.dawn;
  if (hour >= 8 && hour < 17) return OfficeSkyPhase.day;
  if (hour >= 17 && hour < 20) return OfficeSkyPhase.sunset;
  return OfficeSkyPhase.night;
}

OfficeToolVisualKind classifyOfficeTool(String? toolName) {
  final raw = (toolName ?? '').trim().toLowerCase();
  if (raw.isEmpty) return OfficeToolVisualKind.other;
  if (raw.contains('update_steps') ||
      raw.contains('update_plan') ||
      raw.contains('todo') ||
      raw.contains('task_boundary') ||
      raw.contains('plan_mode') ||
      raw.contains('think')) {
    return OfficeToolVisualKind.think;
  }
  if (raw.contains('grep') ||
      raw.contains('search') ||
      raw.contains('find') ||
      raw.contains('glob')) {
    return OfficeToolVisualKind.search;
  }
  if (raw.contains('read') ||
      raw.contains('view_file') ||
      raw.contains('list_dir') ||
      raw.contains('list_directory')) {
    return OfficeToolVisualKind.read;
  }
  if (raw.contains('edit') ||
      raw.contains('write') ||
      raw.contains('replace') ||
      raw.contains('patch')) {
    return OfficeToolVisualKind.edit;
  }
  if (raw.contains('command') ||
      raw.contains('bash') ||
      raw.contains('exec') ||
      raw.contains('shell') ||
      raw.contains('terminal')) {
    return OfficeToolVisualKind.execute;
  }
  return OfficeToolVisualKind.other;
}

int monitorCountForContextFill(double fillFraction) {
  if (fillFraction >= 0.75) return 3;
  if (fillFraction >= 0.40) return 2;
  return 1;
}

String truncateRunesWithEllipsis(
  String text,
  int maxCodePoints, {
  String ellipsis = '...',
  bool trimRightBeforeEllipsis = true,
}) {
  final runes = text.runes.toList(growable: false);
  if (runes.length <= maxCodePoints) return text;
  final ellipsisLen = ellipsis.runes.length;
  if (maxCodePoints <= ellipsisLen) {
    return String.fromCharCodes(runes.take(math.max(0, maxCodePoints)));
  }
  final takeCount = math.max(1, maxCodePoints - ellipsisLen);
  final head = String.fromCharCodes(runes.take(takeCount));
  return '${trimRightBeforeEllipsis ? head.trimRight() : head}$ellipsis';
}

String? clipOfficeBubbleText(String? raw, {int maxChars = 22}) {
  if (raw == null) return null;
  final collapsed = raw.replaceAll(RegExp(r'\s+'), ' ').trim();
  if (collapsed.isEmpty) return null;
  return truncateRunesWithEllipsis(collapsed, maxChars);
}

OfficeWorkerMood _deriveWorkerMood(
  SessionAgentTelemetryVm telemetry,
  List<AgentActivityEventVm> recentEvents,
) {
  if (telemetry.workState == 'waiting_approval') {
    return OfficeWorkerMood.waitingApproval;
  }
  if (telemetry.workState == 'running_tool') {
    return OfficeWorkerMood.typing;
  }
  if (telemetry.workState == 'thinking') {
    return OfficeWorkerMood.thinking;
  }
  if (recentEvents.isNotEmpty) {
    final latest = recentEvents.first;
    final lowerSummary = latest.summary.toLowerCase();
    if (latest.decision == 'deny' ||
        (latest.kind == 'tool_result' &&
            (lowerSummary.contains('error') ||
                lowerSummary.contains('failed')))) {
      return OfficeWorkerMood.errorSpark;
    }
  }
  if (telemetry.workState == 'completed') {
    return OfficeWorkerMood.completed;
  }
  return OfficeWorkerMood.napping;
}

String? _deriveBubbleText(
  SessionAgentTelemetryVm telemetry,
  OfficeWorkerMood mood,
  List<AgentActivityEventVm> recentEvents,
) {
  final recentSummary = recentEvents.isNotEmpty
      ? recentEvents.first.summary.trim()
      : '';
  switch (mood) {
    case OfficeWorkerMood.waitingApproval:
      final reason = telemetry.pendingApprovalReason?.trim() ?? '';
      if (reason.isNotEmpty && !isInternalJudgeStatus(reason)) {
        final lower = reason.toLowerCase();
        final text =
            (lower.startsWith('approve') ||
                lower.startsWith('confirm') ||
                lower.startsWith('need'))
            ? reason
            : 'Approve: $reason';
        return clipOfficeBubbleText(text, maxChars: 38);
      }
      return clipOfficeBubbleText(
        telemetry.currentTool != null
            ? 'Approve ${telemetry.currentTool}?'
            : 'Needs your approval!',
        maxChars: 38,
      );
    case OfficeWorkerMood.typing:
      return clipOfficeBubbleText(
        recentSummary.isNotEmpty
            ? recentSummary
            : (telemetry.currentTool != null
                  ? 'Running ${telemetry.currentTool}'
                  : 'Working...'),
        maxChars: 38,
      );
    case OfficeWorkerMood.thinking:
      return clipOfficeBubbleText(
        recentSummary.isNotEmpty
            ? 'Thinking: $recentSummary'
            : (telemetry.currentTool ?? 'Thinking...'),
        maxChars: 38,
      );
    case OfficeWorkerMood.errorSpark:
      return clipOfficeBubbleText(
        recentSummary.isNotEmpty ? 'Err: $recentSummary' : 'Tool failed',
        maxChars: 38,
      );
    case OfficeWorkerMood.completed:
      return clipOfficeBubbleText(
        recentSummary.isNotEmpty ? 'Done: $recentSummary' : 'Done!',
        maxChars: 38,
      );
    case OfficeWorkerMood.napping:
      return clipOfficeBubbleText(
        recentSummary.isNotEmpty ? 'Idle: $recentSummary' : 'Idle · Zzz',
        maxChars: 38,
      );
  }
}

bool isOfficeMoodActive(OfficeWorkerMood mood) {
  return switch (mood) {
    OfficeWorkerMood.waitingApproval ||
    OfficeWorkerMood.errorSpark ||
    OfficeWorkerMood.typing ||
    OfficeWorkerMood.thinking => true,
    OfficeWorkerMood.completed || OfficeWorkerMood.napping => false,
  };
}

int _deskMoodPriority(OfficeWorkerMood mood) {
  return switch (mood) {
    OfficeWorkerMood.waitingApproval => 0,
    OfficeWorkerMood.errorSpark => 1,
    OfficeWorkerMood.typing || OfficeWorkerMood.thinking => 2,
    OfficeWorkerMood.completed || OfficeWorkerMood.napping => 3,
  };
}

List<Offset> _computeDeskSlots(int count) {
  if (count <= 0) return const [];
  final cols = count <= 2
      ? math.max(1, count)
      : count <= 4
      ? 2
      : 3;
  final rows = (count / cols).ceil();
  const minX = 0.34;
  const maxX = 0.80;
  const minY = 0.36;
  const maxY = 0.82;

  final slots = <Offset>[];
  for (var i = 0; i < count; i++) {
    final row = i ~/ cols;
    final col = i % cols;
    final xFrac = cols == 1 ? 0.5 : col / (cols - 1);
    final yFrac = rows == 1 ? 0.45 : row / (rows - 1);
    // Slight stagger only on 2-column layouts so 3x3 columns keep clear aisles.
    final stagger = cols == 2 ? (row.isOdd ? 0.015 : -0.015) : 0.0;
    final x = (minX + (maxX - minX) * xFrac + stagger).clamp(0.32, 0.82);
    final y = (minY + (maxY - minY) * yFrac).clamp(0.34, 0.84);
    slots.add(Offset(x, y));
  }
  return slots;
}

VirtualOfficeScene buildVirtualOfficeScene({
  required AgentActivityState state,
  required Map<String, String> sessionLabelsById,
  required DateTime now,
  bool showAmbientLife = true,
  int? clockOverrideMinutes,
  int floorPage = 0,
  int maxFloorDesks = kMaxOfficeFloorDesks,
  bool activeOnly = false,
}) {
  final effectiveMaxDesks = maxFloorDesks.clamp(1, kMaxOfficeFloorDesks);
  final eventsBySession = <String, List<AgentActivityEventVm>>{};
  for (final event in state.events) {
    final list = eventsBySession.putIfAbsent(event.sessionId, () => []);
    if (list.length < 8) {
      list.add(event);
    }
  }

  final telemetryList = state.sortedTelemetry.toList();
  if (telemetryList.isEmpty && eventsBySession.isNotEmpty) {
    for (final entry in eventsBySession.entries) {
      final first = entry.value.first;
      telemetryList.add(
        SessionAgentTelemetryVm(
          sessionId: entry.key,
          agentKind: first.agentKind,
          workState: 'idle',
          currentTool: first.toolName,
          lastEventMs: first.timestampMs,
        ),
      );
    }
  }

  final prioritized =
      <
          ({
            SessionAgentTelemetryVm item,
            List<AgentActivityEventVm> recent,
            OfficeWorkerMood mood,
            int priority,
          })
        >[
          for (final item in telemetryList)
            () {
              final recent =
                  eventsBySession[item.sessionId] ??
                  const <AgentActivityEventVm>[];
              final mood = _deriveWorkerMood(item, recent);
              return (
                item: item,
                recent: recent,
                mood: mood,
                priority: _deskMoodPriority(mood),
              );
            }(),
        ]
        ..sort((a, b) {
          final byPriority = a.priority.compareTo(b.priority);
          if (byPriority != 0) return byPriority;
          final byTime = b.item.lastEventMs.compareTo(a.item.lastEventMs);
          if (byTime != 0) return byTime;
          return a.item.sessionId.compareTo(b.item.sessionId);
        });

  var activeCount = 0;
  final floorPoolIndices = <int>[];
  for (var i = 0; i < prioritized.length; i++) {
    final isActive = isOfficeMoodActive(prioritized[i].mood);
    if (isActive) {
      activeCount++;
    }
    if (!activeOnly || isActive) {
      floorPoolIndices.add(i);
    }
  }

  final floorCount = floorPoolIndices.isEmpty
      ? 1
      : ((floorPoolIndices.length + effectiveMaxDesks - 1) ~/
            effectiveMaxDesks);
  final resolvedFloorPage = floorPage.clamp(0, floorCount - 1);
  final pageStart = resolvedFloorPage * effectiveMaxDesks;
  final pageEnd = math.min(
    floorPoolIndices.length,
    pageStart + effectiveMaxDesks,
  );
  final pageSlots = _computeDeskSlots(math.max(0, pageEnd - pageStart));
  final visibleSlotByPrioritizedIndex = <int, int>{
    for (var p = pageStart; p < pageEnd; p++)
      floorPoolIndices[p]: p - pageStart,
  };

  var waitingSlotIndex = 0;
  final allDesks = <OfficeDeskNode>[];
  final visibleDesks = <OfficeDeskNode>[];

  for (var i = 0; i < prioritized.length; i++) {
    final entry = prioritized[i];
    final item = entry.item;
    final recent = entry.recent;
    final mood = entry.mood;
    final slotIdx = visibleSlotByPrioritizedIndex[i];
    final onCurrentFloor = slotIdx != null;
    final deskPos = onCurrentFloor
        ? pageSlots[slotIdx]
        : const Offset(0.57, 0.57);
    final isWaiting = mood == OfficeWorkerMood.waitingApproval;
    final Offset workerPos;
    if (onCurrentFloor) {
      if (isWaiting) {
        workerPos = Offset(
          0.15 + (waitingSlotIndex % 3) * 0.055,
          (0.56 + ((waitingSlotIndex ~/ 3) % 3) * 0.11).clamp(0.54, 0.84),
        );
        waitingSlotIndex++;
      } else {
        workerPos = Offset(deskPos.dx, (deskPos.dy + 0.068).clamp(0.35, 0.90));
      }
    } else {
      workerPos = deskPos;
    }

    final rawLabel = sessionLabelsById[item.sessionId];
    final label = (rawLabel != null && rawLabel.trim().isNotEmpty)
        ? rawLabel.trim()
        : item.sessionId;
    final fill = item.contextFillFraction;

    final node = OfficeDeskNode(
      sessionId: item.sessionId,
      label: label,
      agentKind: item.agentKind,
      model: item.model,
      workState: item.workState,
      mood: mood,
      toolKind: classifyOfficeTool(item.currentTool),
      currentTool: item.currentTool,
      pendingApprovalReason: item.pendingApprovalReason,
      bubbleText: _deriveBubbleText(item, mood, recent),
      contextFillFraction: fill,
      monitorCount: monitorCountForContextFill(fill),
      totalTokens: item.totalTokens,
      estimatedCostUsdMicros: item.estimatedCostUsdMicros,
      inputTokens: item.inputTokens,
      outputTokens: item.outputTokens,
      cacheReadTokens: item.cacheReadTokens,
      cacheCreationTokens: item.cacheCreationTokens,
      lastEventMs: item.lastEventMs,
      contextUsedTokens: item.contextUsedTokens,
      contextWindowTokens: item.contextWindowTokens,
      activeSubagents: item.activeSubagents,
      deskPosition: deskPos,
      workerPosition: workerPos,
      isSelected: state.selectedOfficeSessionId == item.sessionId,
      hasTerminalSession: sessionLabelsById.containsKey(item.sessionId),
      recentEvents: List<AgentActivityEventVm>.unmodifiable(recent),
    );
    allDesks.add(node);
    if (onCurrentFloor) {
      visibleDesks.add(node);
    }
  }

  final residents = <OfficeResidentNode>[];
  if (showAmbientLife && visibleDesks.length < 3) {
    residents.add(
      const OfficeResidentNode(
        id: 'resident-coffee',
        name: 'Nova',
        accentColorValue: 0xff7fd1c7,
        basePosition: Offset(0.84, 0.34),
        activityLabel: 'brewing coffee',
      ),
    );
    if (visibleDesks.length < 2) {
      residents.add(
        const OfficeResidentNode(
          id: 'resident-board',
          name: 'Pip',
          accentColorValue: 0xffe4b363,
          basePosition: Offset(0.18, 0.38),
          activityLabel: 'reading board',
        ),
      );
    }
  }

  final localNow = now.toLocal();
  final resolvedHour = clockOverrideMinutes != null
      ? (clockOverrideMinutes ~/ 60) % 24
      : localNow.hour;
  final resolvedMinute = clockOverrideMinutes != null
      ? clockOverrideMinutes % 60
      : localNow.minute;
  final stickyCount = state.events.isEmpty
      ? 2
      : math.min(10, 2 + (state.events.length ~/ 4));

  var totalIn = 0;
  var totalOut = 0;
  var totalCacheRead = 0;
  var totalCacheCreate = 0;
  for (final item in telemetryList) {
    totalIn += item.inputTokens;
    totalOut += item.outputTokens;
    totalCacheRead += item.cacheReadTokens;
    totalCacheCreate += item.cacheCreationTokens;
  }

  return VirtualOfficeScene(
    skyPhase: skyPhaseForHour(resolvedHour),
    clockHour: resolvedHour,
    clockMinute: resolvedMinute,
    desks: List<OfficeDeskNode>.unmodifiable(visibleDesks),
    allDesks: List<OfficeDeskNode>.unmodifiable(allDesks),
    floorPage: resolvedFloorPage,
    floorCount: floorCount,
    activeOnly: activeOnly,
    activeSessionCount: activeCount,
    maxFloorDesks: effectiveMaxDesks,
    residents: List<OfficeResidentNode>.unmodifiable(residents),
    whiteboard: OfficeWhiteboardData(
      activeAgents: state.activeAgentCount,
      waitingApprovals: state.waitingApprovalCount,
      totalTokens: state.totalTokens,
      totalCostUsdMicros: state.totalCostUsdMicros,
      stickyNoteCount: stickyCount,
      totalInputTokens: totalIn,
      totalOutputTokens: totalOut,
      totalCacheReadTokens: totalCacheRead,
      totalCacheCreationTokens: totalCacheCreate,
    ),
    selectedSessionId: state.selectedOfficeSessionId,
  );
}
