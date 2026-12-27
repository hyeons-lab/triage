const String kActivityFeedChannelId = '__activity__';

class AgentActivityEventVm {
  const AgentActivityEventVm({
    required this.id,
    required this.timestampMs,
    required this.sessionId,
    this.agentKind,
    required this.kind,
    this.toolName,
    required this.summary,
    this.detail,
    this.decision,
    this.subagentName,
  });

  final int id;
  final int timestampMs;
  final String sessionId;
  final String? agentKind;
  final String kind;
  final String? toolName;
  final String summary;
  final String? detail;
  final String? decision;
  final String? subagentName;

  factory AgentActivityEventVm.fromJson(Map<String, dynamic> map) {
    return AgentActivityEventVm(
      id: (map['id'] as num?)?.toInt() ?? 0,
      timestampMs: (map['timestamp_ms'] as num?)?.toInt() ?? 0,
      sessionId: map['session_id']?.toString() ?? '',
      agentKind: map['agent_kind']?.toString(),
      kind: map['kind']?.toString() ?? 'notification',
      toolName: map['tool_name']?.toString(),
      summary: map['summary']?.toString() ?? '',
      detail: map['detail']?.toString(),
      decision: map['decision']?.toString(),
      subagentName: map['subagent_name']?.toString(),
    );
  }
}

class SessionAgentTelemetryVm {
  const SessionAgentTelemetryVm({
    required this.sessionId,
    this.agentKind,
    this.model,
    required this.workState,
    this.currentTool,
    this.activeSubagents = const [],
    this.inputTokens = 0,
    this.outputTokens = 0,
    this.cacheReadTokens = 0,
    this.cacheCreationTokens = 0,
    this.contextUsedTokens = 0,
    this.contextWindowTokens = 0,
    this.estimatedCostUsdMicros = 0,
    this.pendingApprovalReason,
    this.lastEventMs = 0,
  });

  final String sessionId;
  final String? agentKind;
  final String? model;
  final String workState;
  final String? currentTool;
  final List<String> activeSubagents;
  final int inputTokens;
  final int outputTokens;
  final int cacheReadTokens;
  final int cacheCreationTokens;
  final int contextUsedTokens;
  final int contextWindowTokens;
  final int estimatedCostUsdMicros;
  final String? pendingApprovalReason;
  final int lastEventMs;

  int get totalTokens =>
      inputTokens + outputTokens + cacheReadTokens + cacheCreationTokens;

  double get contextFillFraction {
    if (contextWindowTokens <= 0) return 0.0;
    return (contextUsedTokens / contextWindowTokens).clamp(0.0, 1.0);
  }

  factory SessionAgentTelemetryVm.fromJson(Map<String, dynamic> map) {
    return SessionAgentTelemetryVm(
      sessionId: map['session_id']?.toString() ?? '',
      agentKind: map['agent_kind']?.toString(),
      model: map['model']?.toString(),
      workState: map['work_state']?.toString() ?? 'idle',
      currentTool: map['current_tool']?.toString(),
      activeSubagents:
          (map['active_subagents'] as List<dynamic>?)
              ?.map((e) => e.toString())
              .toList() ??
          const [],
      inputTokens: (map['input_tokens'] as num?)?.toInt() ?? 0,
      outputTokens: (map['output_tokens'] as num?)?.toInt() ?? 0,
      cacheReadTokens: (map['cache_read_tokens'] as num?)?.toInt() ?? 0,
      cacheCreationTokens: (map['cache_creation_tokens'] as num?)?.toInt() ?? 0,
      contextUsedTokens: (map['context_used_tokens'] as num?)?.toInt() ?? 0,
      contextWindowTokens: (map['context_window_tokens'] as num?)?.toInt() ?? 0,
      estimatedCostUsdMicros:
          (map['estimated_cost_usd_micros'] as num?)?.toInt() ?? 0,
      pendingApprovalReason: map['pending_approval_reason']?.toString(),
      lastEventMs: (map['last_event_ms'] as num?)?.toInt() ?? 0,
    );
  }
}

bool isAgentWorkStateActive(String workState) =>
    workState == 'waiting_approval' ||
    workState == 'running_tool' ||
    workState == 'thinking';

String formatCompactTokens(int tokens) {
  if (tokens < 1000) return '$tokens';
  if (tokens < 1000000) {
    final k = tokens / 1000.0;
    final text = k >= 100 ? k.toStringAsFixed(0) : k.toStringAsFixed(1);
    return '${text.endsWith('.0') ? text.substring(0, text.length - 2) : text}k';
  }
  final m = tokens / 1000000.0;
  final text = m.toStringAsFixed(1);
  return '${text.endsWith('.0') ? text.substring(0, text.length - 2) : text}M';
}

String formatUsdMicros(int micros) {
  if (micros <= 0) return r'$0.00';
  final dollars = micros / 1000000.0;
  if (micros < 10000) {
    return '\$${dollars.toStringAsFixed(3)}';
  }
  return '\$${dollars.toStringAsFixed(2)}';
}

String formatTimestampHms(int timestampMs) {
  if (timestampMs <= 0) return '--:--:--';
  final dt = DateTime.fromMillisecondsSinceEpoch(timestampMs).toLocal();
  String two(int n) => n.toString().padLeft(2, '0');
  return '${two(dt.hour)}:${two(dt.minute)}:${two(dt.second)}';
}
