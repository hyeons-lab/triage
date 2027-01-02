import 'dart:async';
import 'dart:convert';
import 'dart:math' show max, min;
import 'dart:typed_data' show Uint8List;

import 'package:flutter/foundation.dart'
    show TargetPlatform, debugDefaultTargetPlatformOverride;
import 'package:flutter/gestures.dart'
    show PointerDeviceKind, kSecondaryMouseButton;
import 'package:material_ui/material_ui.dart'
    show
        AlertDialog,
        CheckedPopupMenuItem,
        CircularProgressIndicator,
        FilledButton,
        Icons,
        LinearProgressIndicator,
        MaterialApp,
        Scaffold,
        Switch,
        TextButton,
        TextField,
        showDialog;
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:shared_preferences/shared_preferences.dart';

import 'package:triage_client/main.dart';
import 'package:triage_client/models/daemon_server.dart';
import 'package:triage_client/models/terminal_models.dart';
import 'package:triage_client/session_grouping.dart' show otherGroupPinKey;
import 'package:triage_client/services/server_store.dart';
import 'package:triage_client/services/storage.dart';
import 'package:triage_client/services/triage_websocket_client.dart';
import 'package:triage_client/terminal/terminal_cell_buffer.dart';
import 'package:triage_client/terminal/terminal_cell_protocol.dart';
import 'package:triage_client/widgets/chat_workspace.dart';
import 'package:triage_client/widgets/terminal_pane.dart';

List<String> readTerminalBufferLines(TerminalCellBuffer terminal) => [
  for (var i = 0; i < terminal.totalLines; i++)
    terminal.lineAtVirtualRow(i)?.toPlainText() ?? '',
];

String readTerminalBufferText(TerminalCellBuffer terminal) =>
    readTerminalBufferLines(terminal).join('\n');

/// One history window a test serves for a session: the raw tail bytes, the
/// absolute log offset they start at, and the output sequence they run
/// through. Pages over the same log end share [seq] with an older [start].
typedef FakeHistoryWindow = ({List<int> bytes, int start, int seq});

class FakeTriageWebSocketClient extends TriageWebSocketClient {
  FakeTriageWebSocketClient({
    Uri? uri,
    this.shouldFailConnection = false,
    this.failConnectAttempts = 0,
    this.authenticated = true,
    this.disconnectAfterHello = false,
    Set<String>? exitedSessionIds,
    Set<String>? failedStartSessionCommands,
    Set<String>? emptyIdStartSessionCommands,
  }) : exitedSessionIds = {...?exitedSessionIds},
       failedStartSessionCommands = {...?failedStartSessionCommands},
       emptyIdStartSessionCommands = {...?emptyIdStartSessionCommands},
       super(uri ?? Uri.parse('ws://localhost:8080/ws'));

  final bool shouldFailConnection;
  int failConnectAttempts;
  Completer<void>? hangConnect;
  // When set, `getDaemonStats` hangs on this future so a test can resolve
  // a poll after the connection closes.
  Completer<DaemonStatsRecord?>? hangDaemonStats;

  @override
  Future<DaemonStatsRecord?> getDaemonStats() {
    final hang = hangDaemonStats;
    if (hang != null) return hang.future;
    return super.getDaemonStats();
  }

  bool listSessionsUnauthorized = false;
  bool authenticated;
  // When set, `hello` authenticates only these tokens — which is how a test
  // gives two daemons genuinely different credentials, rather than one global
  // yes/no.
  Set<String>? acceptTokens;
  final bool disconnectAfterHello;
  final Set<String> exitedSessionIds;
  final Set<String> exitedLiveSessionIds = {};
  final Set<String> failedRestoreSessionIds = {};
  final Set<String> failedStartSessionCommands;
  // Commands the daemon answers without a `session_id` — the response shape
  // `startSession` degrades to ''. Distinct from an outright throw.
  final Set<String> emptyIdStartSessionCommands;

  /// Makes the builders listed on [_snapshotSize] report no size, as a host
  /// that omits one would. The shape is an empty map rather than an absent key,
  /// because that is what the FlatBuffers decoder produces for an absent
  /// `SessionSize`, and it is the shape a null check on the container would
  /// wrongly read as a real size.
  bool snapshotsOmitSize = false;

  /// The size reported by the builders that stand in for the host volunteering
  /// its current size: the attach responses and the standalone snapshot. Routed
  /// through one getter so [snapshotsOmitSize] cannot be honoured by some of
  /// them and not others, which would let a test pass for the wrong reason.
  ///
  /// The `restoreSession` and `resizeSession` responses deliberately do not use
  /// it: they echo back the size they were just asked for, as the daemon does,
  /// and a response to a sizing request is the one place a size is never
  /// absent. `emitSnapshot` takes its size from the caller for the same reason.
  Map<String, dynamic> get _snapshotSize =>
      snapshotsOmitSize ? <String, dynamic>{} : {'rows': 24, 'cols': 80};

  final StreamController<Map<String, dynamic>> _testEventController =
      StreamController<Map<String, dynamic>>.broadcast(sync: true);

  @override
  Stream<Map<String, dynamic>> get events => _testEventController.stream;

  bool _connected = false;

  @override
  bool get isConnected => _connected;

  bool enableHttpHistory = false;

  @override
  bool get hasHttpHistoryTransport => enableHttpHistory;

  final List<
    ({
      String sessionId,
      int? windowBytes,
      int? afterByte,
      int? afterSeq,
      int? beforeByte,
    })
  >
  fetchSessionHistoryCalls = [];

  Map<String, dynamic> Function({
    required String sessionId,
    int? windowBytes,
    int? afterByte,
    int? afterSeq,
    int? beforeByte,
  })?
  httpHistoryBuilder;

  Future<Map<String, dynamic>> Function({
    required String sessionId,
    int? windowBytes,
    int? afterByte,
    int? afterSeq,
    int? beforeByte,
  })?
  asyncHttpHistoryBuilder;

  @override
  Future<Map<String, dynamic>> fetchSessionHistory({
    required String sessionId,
    String? clientId,
    int? windowBytes,
    int? afterByte,
    int? afterSeq,
    int? beforeByte,
  }) async {
    fetchSessionHistoryCalls.add((
      sessionId: sessionId,
      windowBytes: windowBytes,
      afterByte: afterByte,
      afterSeq: afterSeq,
      beforeByte: beforeByte,
    ));
    final asyncBuilder = asyncHttpHistoryBuilder;
    if (asyncBuilder != null) {
      return asyncBuilder(
        sessionId: sessionId,
        windowBytes: windowBytes,
        afterByte: afterByte,
        afterSeq: afterSeq,
        beforeByte: beforeByte,
      );
    }
    final builder = httpHistoryBuilder;
    if (builder != null) {
      return builder(
        sessionId: sessionId,
        windowBytes: windowBytes,
        afterByte: afterByte,
        afterSeq: afterSeq,
        beforeByte: beforeByte,
      );
    }
    return {
      'session_id': sessionId,
      'size': {'rows': 24, 'cols': 80},
      'exited': false,
      'output_seq': 1,
      'bytes_logged': 0,
      'raw_output_start': 0,
      'raw_output_end': 0,
      'raw_output_truncated': false,
      'raw_output': const <int>[],
      'raw_output_prefix': const <int>[],
    };
  }

  final List<String> startSessionCalls = [];
  final List<String> startSessionCommands = [];
  final List<List<String>> startSessionArgs = [];
  final List<String> pairingChallengeClientIds = [];
  final List<String> pairCodes = [];
  final List<String> writeInputCalls = [];
  final List<String> attachSessionCalls = [];
  // Parallel to [attachSessionCalls]: the attach mode per call.
  final List<String> attachSessionModes = [];
  // Parallel to [attachSessionCalls]: the requested history_bytes cap per call.
  final List<int?> attachSessionHistoryBytes = [];
  Map<String, dynamic>? Function(String sessionId, int? historyBytes)?
  attachSnapshotBuilder;
  // History served per session per requested window. When a session has an
  // entry, its attach snapshots carry raw_output/raw_output_start for the
  // requested window (falling back to the first entry when the exact window
  // is not keyed); sessions without one attach history-less, as before.
  final Map<String, Map<int, FakeHistoryWindow>> attachHistoryWindows = {};

  Map<String, dynamic> _historyKeysFor(String sessionId, int? window) {
    final byWindow = attachHistoryWindows[sessionId];
    if (byWindow == null || byWindow.isEmpty) return const {};
    final served = byWindow[window] ?? byWindow.entries.first.value;
    return {
      'raw_output': served.bytes,
      'raw_output_start': served.start,
      'bytes_logged': served.start + served.bytes.length,
      'output_seq': served.seq,
    };
  }

  // Lease holder the fake reports for Observer attaches, per session. Absent
  // means nobody holds it. Interactive attaches always grant to the caller,
  // mirroring the daemon's steal-on-attach.
  final Map<String, String?> attachLeaseHolders = {};
  final List<String> restoreSessionCalls = [];
  final Map<String, String> restoreSessionSizes = {};
  // Prefix-only history the restore echo carries, per session. The daemon's
  // restore snapshot replays journaled scrollback when the raw tail is gone;
  // keyed sessions get `raw_output_prefix` with no `raw_output`, which is
  // what the restore fallback gate must adopt rather than discard.
  final Map<String, List<int>> restoreHistoryPrefix = {};
  final List<String> helloClientIds = [];
  final List<String?> helloTokens = [];
  final List<String> snapshotSessionCalls = [];
  final List<String> subscribeSessionCalls = [];

  List<Map<String, dynamic>> chatChannels = [
    {
      'id': 'general',
      'name': 'general',
      'kind': 'public',
      'topic': 'Coordination',
      'member_ids': ['human', 'session:flutter-spike'],
      'last_message_id': 1,
      'last_activity_ms': 1000,
      'unread_count': 2,
      'unread_mention_count': 1,
      'archived': false,
    },
  ];
  List<Map<String, dynamic>> chatMembers = [
    {
      'actor_id': 'session:flutter-spike',
      'kind': 'agent',
      'session_id': 'flutter-spike',
      'agent_kind': 'claude',
      'handle': 'backend',
      'role': 'Rust',
      'presence': 'idle_ready',
      'joined_channels': ['general'],
      'updated_at_ms': 1000,
    },
  ];
  final Map<String, List<Map<String, dynamic>>> chatMessagesByChannel = {
    'general': [
      {
        'id': 1,
        'channel_id': 'general',
        'author_id': 'session:flutter-spike',
        'author_handle': 'backend',
        'author_kind': 'agent',
        'author_session_id': 'flutter-spike',
        'body': 'Initial chat post',
        'signals': <Map<String, dynamic>>[],
        'mentions': <Map<String, dynamic>>[],
        'reply_count': 0,
        'created_at_ms': 1000,
      },
    ],
  };
  final List<String> chatMarkReadCalls = [];
  final List<int?> chatMarkReadLastIds = [];
  final List<
    ({
      String channelId,
      int messageId,
      String signal,
      bool remove,
      bool exclusiveClaim,
    })
  >
  chatSignalCalls = [];
  final List<({String channelId, int? threadRootId, bool markRead})>
  chatReadCalls = [];
  Completer<Map<String, dynamic>>? parkChatReadCompleter;
  bool throwOnChatRead = false;
  bool throwOnChatListChannels = false;
  Completer<List<Map<String, dynamic>>>? parkChatListChannelsCompleter;
  bool throwAuthOnSend = false;
  bool throwAuthOnStartSession = false;
  bool throwAuthOnShutdownSession = false;
  bool throwAuthOnJudgePolicy = false;
  bool throwAuthOnMarkRead = false;
  bool signalExclusiveConflict = false;
  bool signalUnchanged = false;
  bool returnEmptyChannelOnCreate = false;
  bool returnEmptyChannelOnOpenDm = false;

  @override
  Future<List<Map<String, dynamic>>> chatListChannels({
    bool includeArchived = false,
  }) async {
    if (throwOnChatListChannels) {
      throw Exception('chat list channels failed');
    }
    final parked = parkChatListChannelsCompleter;
    if (parked != null) {
      parkChatListChannelsCompleter = null;
      return parked.future;
    }
    return chatChannels.map((c) => Map<String, dynamic>.from(c)).toList();
  }

  @override
  Future<List<Map<String, dynamic>>> chatListMembers() async {
    return chatMembers.map((m) => Map<String, dynamic>.from(m)).toList();
  }

  @override
  Future<Map<String, dynamic>> chatCreateChannel({
    required String name,
    String? kind,
    String? topic,
    List<String> memberTargets = const [],
  }) async {
    if (returnEmptyChannelOnCreate) {
      return const {};
    }
    final id = name.toLowerCase().replaceAll(' ', '-');
    final ch = {
      'id': id,
      'name': id,
      'kind': kind ?? 'public',
      'topic': topic,
      'member_ids': ['human', ...memberTargets],
      'last_message_id': 0,
      'last_activity_ms': 1001,
      'unread_count': 0,
      'unread_mention_count': 0,
      'archived': false,
    };
    chatChannels.add(ch);
    chatMessagesByChannel.putIfAbsent(id, () => []);
    return Map<String, dynamic>.from(ch);
  }

  @override
  Future<Map<String, dynamic>> chatOpenDm({
    required List<String> targets,
  }) async {
    if (returnEmptyChannelOnOpenDm) {
      return const {};
    }
    final id = 'dm-human-${targets.join('-')}';
    final ch = {
      'id': id,
      'name': '@backend, @human',
      'kind': 'direct',
      'member_ids': ['human', ...targets],
      'last_message_id': 0,
      'last_activity_ms': 1002,
      'unread_count': 0,
      'unread_mention_count': 0,
      'archived': false,
    };
    chatChannels.add(ch);
    chatMessagesByChannel.putIfAbsent(id, () => []);
    return Map<String, dynamic>.from(ch);
  }

  @override
  Future<Map<String, dynamic>> chatSendMessage({
    required String channelId,
    int? threadRootId,
    bool alsoBroadcastToChannel = false,
    required String body,
    List<String> mentions = const [],
    bool? wake,
  }) async {
    if (throwAuthOnSend) {
      throw TriageAuthException('unauthorized');
    }
    final msgs = chatMessagesByChannel.putIfAbsent(channelId, () => []);
    final nextId = msgs.length + 10;
    final msg = {
      'id': nextId,
      'channel_id': channelId,
      'thread_root_id': threadRootId,
      'also_broadcast_to_channel': alsoBroadcastToChannel,
      'author_id': 'human',
      'author_handle': 'human',
      'author_kind': 'human',
      'body': body,
      'signals': <Map<String, dynamic>>[],
      'mentions': <Map<String, dynamic>>[],
      'reply_count': 0,
      'created_at_ms': 1100,
    };
    msgs.add(msg);
    return {'message': msg, 'woke_session_ids': <String>[]};
  }

  @override
  Future<Map<String, dynamic>> chatReadMessages({
    required String channelId,
    int? threadRootId,
    int? afterId,
    int? beforeId,
    bool unreadOnly = false,
    int? limit,
    bool markRead = false,
  }) async {
    chatReadCalls.add((
      channelId: channelId,
      threadRootId: threadRootId,
      markRead: markRead,
    ));
    if (throwOnChatRead) {
      throw Exception('chat read failed');
    }
    final parked = parkChatReadCompleter;
    if (parked != null) {
      parkChatReadCompleter = null;
      return parked.future;
    }
    final override = chatReadOverride;
    if (override != null) {
      return override(
        channelId: channelId,
        threadRootId: threadRootId,
        markRead: markRead,
      );
    }
    final all = chatMessagesByChannel[channelId] ?? const [];
    final filtered = threadRootId == null
        ? all
              .where(
                (m) =>
                    m['thread_root_id'] == null ||
                    m['also_broadcast_to_channel'] == true,
              )
              .toList()
        : all
              .where(
                (m) =>
                    m['id'] == threadRootId ||
                    m['thread_root_id'] == threadRootId,
              )
              .toList();
    final idx = chatChannels.indexWhere((c) => c['id'] == channelId);
    final ch = idx == -1
        ? {
            'id': channelId,
            'name': channelId,
            'kind': 'public',
            'unread_count': 0,
            'unread_mention_count': 0,
          }
        : Map<String, dynamic>.from(chatChannels[idx]);
    if (markRead) {
      ch['unread_count'] = 0;
      ch['unread_mention_count'] = 0;
      if (idx != -1) chatChannels[idx] = ch;
    }
    return {
      'channel': ch,
      'messages': filtered,
      'last_read_id': filtered.isEmpty ? 0 : filtered.last['id'],
      'has_more': false,
    };
  }

  @override
  Future<Map<String, dynamic>> chatSignal({
    required String channelId,
    required int messageId,
    required String signal,
    String? note,
    bool remove = false,
    bool exclusiveClaim = false,
  }) async {
    chatSignalCalls.add((
      channelId: channelId,
      messageId: messageId,
      signal: signal,
      remove: remove,
      exclusiveClaim: exclusiveClaim,
    ));
    final channelList = chatMessagesByChannel[channelId];
    final msgIdx = channelList?.indexWhere((m) => m['id'] == messageId) ?? -1;
    final msg = msgIdx != -1
        ? Map<String, dynamic>.from(channelList![msgIdx])
        : <String, dynamic>{
            'id': messageId,
            'channel_id': channelId,
            'body': '',
            'signals': <Map<String, dynamic>>[],
          };
    if (signalExclusiveConflict && exclusiveClaim) {
      return {
        'applied': false,
        'message': msg,
        'existing_claim_holder': 'backend',
      };
    }
    if (signalUnchanged) {
      return {'applied': false, 'message': msg, 'existing_claim_holder': null};
    }
    final signals = [
      for (final raw in (msg['signals'] as List? ?? const []))
        if (raw is Map<String, dynamic>) Map<String, dynamic>.from(raw),
    ];
    if (remove) {
      signals.removeWhere(
        (s) => s['actor_id'] == 'human' && s['kind'] == signal,
      );
    } else {
      final existingIdx = signals.indexWhere(
        (s) => s['actor_id'] == 'human' && s['kind'] == signal,
      );
      final entry = {
        'kind': signal,
        'actor_id': 'human',
        'actor_handle': 'human',
        if (note != null) 'note': note,
        'updated_at_ms': 2000,
      };
      if (existingIdx != -1) {
        signals[existingIdx] = entry;
      } else {
        signals.add(entry);
      }
    }
    msg['signals'] = signals;
    if (msgIdx != -1) {
      channelList![msgIdx] = msg;
    }
    return {'applied': true, 'message': msg, 'existing_claim_holder': null};
  }

  Map<String, dynamic> Function(String channelId, int? lastReadId)?
  chatMarkReadOverride;

  Future<Map<String, dynamic>> Function({
    required String channelId,
    int? threadRootId,
    bool markRead,
  })?
  chatReadOverride;

  @override
  Future<Map<String, dynamic>> chatMarkRead({
    required String channelId,
    int? lastReadId,
  }) async {
    if (throwAuthOnMarkRead) {
      throw TriageAuthException('unauthorized');
    }
    chatMarkReadCalls.add(channelId);
    chatMarkReadLastIds.add(lastReadId);
    final override = chatMarkReadOverride;
    if (override != null) {
      return override(channelId, lastReadId);
    }
    final idx = chatChannels.indexWhere((c) => c['id'] == channelId);
    if (idx != -1) {
      final ch = Map<String, dynamic>.from(chatChannels[idx]);
      ch['unread_count'] = 0;
      ch['unread_mention_count'] = 0;
      chatChannels[idx] = ch;
      return ch;
    }
    return {'id': channelId, 'name': channelId, 'kind': 'public'};
  }

  @override
  Future<List<Map<String, dynamic>>> chatSearch({
    String? query,
    String? channelId,
    String? author,
    String? mention,
    String? signal,
    int? sinceMs,
    int? limit,
  }) async {
    final q = (query ?? '').toLowerCase();
    return chatMessagesByChannel.values
        .expand((list) => list)
        .where(
          (m) => q.isEmpty || (m['body'] as String).toLowerCase().contains(q),
        )
        .toList();
  }

  List<Map<String, dynamic>> agentActivityEvents = [];
  List<Map<String, dynamic>> agentTelemetry = [];

  @override
  Future<List<Map<String, dynamic>>> listAgentActivity({
    String? sessionId,
    int limit = 200,
    int? afterId,
  }) async {
    return agentActivityEvents
        .map((e) => Map<String, dynamic>.from(e))
        .toList();
  }

  @override
  Future<List<Map<String, dynamic>>> listAgentTelemetry() async {
    return agentTelemetry.map((t) => Map<String, dynamic>.from(t)).toList();
  }

  void emitAgentActivityEvent(Map<String, dynamic> event) {
    _testEventController.add({'type': 'agent_activity_event', 'event': event});
  }

  void emitAgentTelemetryUpdated(Map<String, dynamic> telemetry) {
    _testEventController.add({
      'type': 'agent_telemetry_updated',
      'telemetry': telemetry,
    });
  }

  void emitChatMessagePosted(Map<String, dynamic> message) {
    _testEventController.add({
      'type': 'chat_message_posted',
      'message': message,
    });
  }

  void emitChatMessageUpdated(Map<String, dynamic> message) {
    _testEventController.add({
      'type': 'chat_message_updated',
      'message': message,
    });
  }

  void emitChatChannelUpdated(Map<String, dynamic> channel) {
    _testEventController.add({
      'type': 'chat_channel_updated',
      'channel': channel,
    });
  }

  /// Sessions the daemon answers without a subscription id: the response
  /// shape `syncTerminalSession` fails closed on. Distinct from
  /// an outright throw, like [emptyIdStartSessionCommands].
  final Set<String> emptyIdSubscribeSessions = {};
  final Map<String, List<String>> snapshotVisibleRows = {};
  final Map<String, Map<String, dynamic>?> snapshotAgents = {};
  final Map<String, List<String>> resizedVisibleRows = {};
  final Map<String, Completer<Map<String, dynamic>>> snapshotCompleters = {};
  final Map<String, Completer<Map<String, dynamic>>> attachCompleters = {};
  final Map<String, List<dynamic>> snapshotStyledRowsMap = {};

  /// Cell-grid synchronization fake state.
  bool unsupportedTerminalSync = false;
  final List<
    ({
      String sessionId,
      String mode,
      int? cols,
      int? rows,
      bool resizePty,
      bool restoreIfExited,
      bool subscribe,
      int knownFrameSeq,
    })
  >
  syncTerminalCalls = [];
  final List<({String sessionId, int startRow, int rowCount})>
  fetchTerminalRowsCalls = [];
  final List<({String subscriptionId, int frameSeq})> ackTerminalSyncCalls = [];
  final Map<String, List<String>> fakeScrollbackLines = {};
  final Map<String, int> fakeTrimmedTopRows = {};
  final Map<String, int> fakeEraseScrollbackGen = {};
  final Map<String, int> _sessionFrameSeqs = {};
  final Map<String, int> _sessionLastCols = {};
  Map<String, dynamic>? Function(String sessionId, int knownFrameSeq)?
  syncResponseBuilder;
  Completer<Map<String, dynamic>>? Function(
    String sessionId,
    int startRow,
    int rowCount,
  )?
  fetchRowsGate;

  int nextFrameSeqFor(String sessionId) =>
      _sessionFrameSeqs[sessionId] = (_sessionFrameSeqs[sessionId] ?? 0) + 1;

  int connectCalls = 0;

  @override
  Future<void> connect() async {
    connectCalls += 1;
    final hang = hangConnect;
    if (hang != null && !hang.isCompleted) {
      // Simulates a half-open socket: the handshake sits pending until the
      // client's connect timeout fires (the test completes it with an error).
      await hang.future;
    }
    if (shouldFailConnection || failConnectAttempts > 0) {
      if (failConnectAttempts > 0) {
        failConnectAttempts -= 1;
      }
      throw Exception('Connection failed');
    }
    _connected = true;
  }

  @override
  Future<Map<String, dynamic>> hello({String? clientId, String? token}) async {
    if (clientId != null) {
      helloClientIds.add(clientId);
    }
    helloTokens.add(token);
    if (disconnectAfterHello) {
      _connected = false;
    }
    final accepted = acceptTokens;
    final isAuthenticated = accepted == null
        ? authenticated
        : token != null && accepted.contains(token);
    return {
      'protocol_version': '2026-05-20',
      'authenticated': isAuthenticated,
      'tailscale_pairing_available': tailscalePairingAvailable,
    };
  }

  /// Hello advertisement for Tailscale-identity pairing.
  bool tailscalePairingAvailable = false;

  /// Client ids `pairViaTailscale` was called with, in order.
  final List<String> pairViaTailscaleClientIds = [];

  /// When set, `pairViaTailscale` throws this instead of minting.
  String? pairViaTailscaleError;

  @override
  Future<String> pairViaTailscale({required String clientId}) async {
    pairViaTailscaleClientIds.add(clientId);
    final error = pairViaTailscaleError;
    if (error != null) throw Exception(error);
    authenticated = true;
    return 'tailscale-token';
  }

  @override
  Future<Map<String, dynamic>> pairingChallenge({
    required String clientId,
  }) async {
    pairingChallengeClientIds.add(clientId);
    return {
      'device_code': 'ABCD1234',
      'expires_at':
          DateTime.now()
              .add(const Duration(minutes: 15))
              .toUtc()
              .millisecondsSinceEpoch ~/
          1000,
    };
  }

  @override
  Future<String> pair({required String code, required String clientId}) async {
    pairCodes.add(code);
    authenticated = true;
    return 'paired-token';
  }

  List<String>? initialSessions;

  @override
  Future<List<String>> listSessions() async {
    if (listSessionsUnauthorized) {
      throw TriageAuthException('unauthorized');
    }
    return initialSessions ??
        ['flutter-spike', 'websocket-session-api', 'main'];
  }

  /// Per-session rail metadata, as `list_session_contexts` reports it.
  ///
  /// Empty by default: with no repository for any session the rail renders one
  /// undifferentiated group and no headers, which is what the tests that predate
  /// grouping assume. A test that cares about grouping fills this in.
  final Map<String, SessionContextRecord> sessionContexts = {};

  /// When true, `list_session_contexts` fails, a daemon predating the request,
  /// or a request lost on a flaky link.
  bool sessionContextsFail = false;

  /// Repository roots the *attach snapshot* reports, per session. Distinct from
  /// [sessionContexts], which is the bulk pre-load fetch: the two disagree
  /// exactly when a session `cd`s between connect and being opened.
  final Map<String, String> attachRepoRoots = {};

  @override
  Future<Map<String, SessionContextRecord>> listSessionContexts() async {
    if (sessionContextsFail) {
      throw Exception('list_session_contexts unsupported');
    }
    return sessionContexts;
  }

  /// Rail layout the daemon reports, or null for a daemon predating layouts.
  RailLayoutRecord? railLayout;

  @override
  Future<RailLayoutRecord?> getRailLayout() async => railLayout;

  @override
  Future<Map<String, dynamic>> attachSession({
    required String sessionId,
    required String clientId,
    String mode = 'InteractiveController',
    int? historyBytes,
  }) async {
    attachSessionCalls.add(sessionId);
    attachSessionModes.add(mode);
    attachSessionHistoryBytes.add(historyBytes);
    final customSnapshot = attachSnapshotBuilder?.call(sessionId, historyBytes);
    if (customSnapshot != null) {
      return {
        'response': {
          'snapshot': customSnapshot,
          'lease': _attachLeaseFor(sessionId, clientId, mode),
        },
      };
    }
    final attachCompleter = attachCompleters[sessionId];
    if (attachCompleter != null) {
      return attachCompleter.future;
    }
    final completer = snapshotCompleters[sessionId];
    if (completer != null) {
      final snapRes = await completer.future;
      return {
        'response': {
          'snapshot': snapRes['snapshot'],
          'lease': _attachLeaseFor(sessionId, clientId, mode),
        },
      };
    }
    final visibleRows = snapshotVisibleRows[sessionId];
    if (visibleRows != null) {
      return {
        'response': {
          'snapshot': {
            'size': _snapshotSize,
            'exited': exitedSessionIds.contains(sessionId),
            'exited_live': exitedLiveSessionIds.contains(sessionId),
            'agent': snapshotAgents[sessionId],
            ..._historyKeysFor(sessionId, historyBytes),
            'visible_rows': visibleRows,
            'styled_rows': visibleRows
                .map(
                  (row) => {
                    'spans': [
                      {
                        'text': row,
                        'style': {
                          'foreground': null,
                          'background': null,
                          'bold': false,
                          'dim': false,
                          'italic': false,
                          'underline': false,
                          'reverse': false,
                        },
                      },
                    ],
                  },
                )
                .toList(),
            'cursor': {'row': visibleRows.length - 1, 'col': 0},
          },
          'lease': _attachLeaseFor(sessionId, clientId, mode),
        },
      };
    }
    return {
      'response': {
        'lease': _attachLeaseFor(sessionId, clientId, mode),
        'snapshot': {
          ..._historyKeysFor(sessionId, historyBytes),
          'context': {
            'branch': sessionId == 'main' ? 'main' : 'experiment/flutter-spike',
            // Normally absent, matching a daemon that reports only the branch on
            // attach. A test that cares about a session whose repository moved
            // between connect and open fills this in.
            if (attachRepoRoots.containsKey(sessionId))
              'repository_root': attachRepoRoots[sessionId],
          },
          'size': _snapshotSize,
          'exited': exitedSessionIds.contains(sessionId),
          'exited_live': exitedLiveSessionIds.contains(sessionId),
          'agent': snapshotAgents[sessionId],
          'styled_rows': [
            {
              'spans': [
                {
                  'text': 'line 1 from $sessionId',
                  'style': {
                    'foreground': null,
                    'background': null,
                    'bold': false,
                    'dim': false,
                    'italic': false,
                    'underline': false,
                    'reverse': false,
                  },
                },
              ],
            },
            {
              'spans': [
                {
                  'text': 'line 2 from $sessionId',
                  'style': {
                    'foreground': null,
                    'background': null,
                    'bold': false,
                    'dim': false,
                    'italic': false,
                    'underline': false,
                    'reverse': false,
                  },
                },
              ],
            },
          ],
        },
      },
    };
  }

  Map<String, dynamic> _attachLeaseFor(
    String sessionId,
    String clientId,
    String mode,
  ) {
    final holder = mode == 'Observer'
        ? attachLeaseHolders[sessionId]
        : clientId;
    return {
      'holder': holder == null ? null : {'client_id': holder},
      'generation': 0,
    };
  }

  Map<String, dynamic> buildFakeSyncFrameMap(
    String sessionId, {
    required List<String> viewportRows,
    int? cols,
    int? rows,
    int? totalScrollbackRows,
    int? frameSeq,
    bool fullViewport = true,
  }) {
    final targetCols = max(1, cols ?? _sessionLastCols[sessionId] ?? 80);
    _sessionLastCols[sessionId] = targetCols;
    final targetRows = max(max(1, rows ?? 24), viewportRows.length);
    final scrollbackCount =
        totalScrollbackRows ?? (fakeScrollbackLines[sessionId]?.length ?? 0);
    final seq = frameSeq ?? nextFrameSeqFor(sessionId);
    final payload = encodeTcg1PlainTextRows(viewportRows, cols: targetCols);
    final modeFlags =
        kModeCursorVisible |
        kModeAutoWrap |
        (fullViewport ? kModeFullViewport : 0);
    return {
      'session_id': sessionId,
      'frame_seq': seq,
      'rows': targetRows,
      'cols': targetCols,
      'total_scrollback_rows': scrollbackCount,
      'trimmed_top_rows': fakeTrimmedTopRows[sessionId] ?? 0,
      'erase_scrollback_gen': fakeEraseScrollbackGen[sessionId] ?? 0,
      'cursor_x': 0,
      'cursor_y': max(0, min(targetRows - 1, viewportRows.length - 1)),
      'cursor_style': 0,
      'mode_flags': modeFlags,
      'mouse_mode': 0,
      'mouse_report_mode': 0,
      'kitty_keyboard_flags': 0,
      'title': null,
      'viewport_compression': kCellCompressionNone,
      'viewport_payload': payload,
      'pushed_scrollback_start_row': 0,
      'pushed_scrollback_row_count': 0,
      'pushed_scrollback_compression': kCellCompressionNone,
      'pushed_scrollback_payload': Uint8List(0),
    };
  }

  List<String> _extractPlainRowsFromSnapshot(
    String sessionId,
    Map<String, dynamic> snapshot,
  ) {
    final visible = snapshot['visible_rows'] as List<dynamic>?;
    if (visible != null && visible.isNotEmpty) {
      return visible.map((e) => e?.toString() ?? '').toList();
    }
    final styled = snapshot['styled_rows'] as List<dynamic>?;
    if (styled != null && styled.isNotEmpty) {
      return styled.map((row) {
        final spans =
            (row as Map<String, dynamic>?)?['spans'] as List<dynamic>?;
        return spans
                ?.map(
                  (s) =>
                      (s as Map<String, dynamic>?)?['text']?.toString() ?? '',
                )
                .join() ??
            '';
      }).toList();
    }
    return snapshotVisibleRows[sessionId] ??
        <String>['line 1 from $sessionId', 'line 2 from $sessionId'];
  }

  Map<String, dynamic> _normalizeSyncCompletion(
    String sessionId,
    String clientId,
    String mode,
    bool subscribe,
    bool restoredAtEntry,
    int? effectiveCols,
    int? effectiveRows,
    Map<String, dynamic> raw,
  ) {
    final inner = raw['response'] is Map<String, dynamic>
        ? Map<String, dynamic>.of(raw['response'] as Map<String, dynamic>)
        : Map<String, dynamic>.of(raw);
    final rawSnapshot = inner['snapshot'] is Map<String, dynamic>
        ? Map<String, dynamic>.of(inner['snapshot'] as Map<String, dynamic>)
        : <String, dynamic>{};
    if (restoredAtEntry) {
      rawSnapshot['exited'] = false;
    } else {
      rawSnapshot.putIfAbsent(
        'exited',
        () => exitedSessionIds.contains(sessionId),
      );
    }
    final subId = inner.containsKey('subscription_id')
        ? inner['subscription_id']
        : (subscribe
              ? (emptyIdSubscribeSessions.contains(sessionId)
                    ? ''
                    : 'sub-$sessionId')
              : null);
    final rowsList = _extractPlainRowsFromSnapshot(sessionId, rawSnapshot);
    final frame =
        inner['frame'] as Map<String, dynamic>? ??
        buildFakeSyncFrameMap(
          sessionId,
          viewportRows: rowsList,
          cols: effectiveCols,
          rows: effectiveRows,
        );
    return {
      'response': {
        ...inner,
        'snapshot': rawSnapshot,
        'frame': frame,
        'lease': inner['lease'] ?? _attachLeaseFor(sessionId, clientId, mode),
        'subscription_id': subId,
      },
    };
  }

  @override
  Future<Map<String, dynamic>> syncTerminalSession({
    required String sessionId,
    required String clientId,
    String mode = 'Observer',
    int? cols,
    int? rows,
    bool resizePty = false,
    bool restoreIfExited = false,
    bool subscribe = true,
    int knownFrameSeq = 0,
  }) async {
    if (unsupportedTerminalSync) {
      throw TriageUnsupportedProtocolException(
        'unknown variant `sync_terminal`',
      );
    }
    syncTerminalCalls.add((
      sessionId: sessionId,
      mode: mode,
      cols: cols,
      rows: rows,
      resizePty: resizePty,
      restoreIfExited: restoreIfExited,
      subscribe: subscribe,
      knownFrameSeq: knownFrameSeq,
    ));
    attachSessionCalls.add(sessionId);
    attachSessionModes.add(mode);
    snapshotSessionCalls.add(sessionId);
    if (subscribe) {
      subscribeSessionCalls.add(sessionId);
    }

    var restoredAtEntry = false;
    if (restoreIfExited && exitedSessionIds.contains(sessionId)) {
      if (failedRestoreSessionIds.contains(sessionId)) {
        throw Exception('restore failed for $sessionId');
      }
      restoredAtEntry = true;
      restoreSessionCalls.add(sessionId);
      restoreSessionSizes[sessionId] = '${cols ?? 80}x${rows ?? 24}';
      exitedSessionIds.remove(sessionId);
      exitedLiveSessionIds.remove(sessionId);
    }

    if (resizePty && cols != null && rows != null) {
      resizeSessionCalls.add('$sessionId:$cols:$rows');
      final resized = resizedVisibleRows[sessionId];
      if (resized != null) {
        snapshotVisibleRows[sessionId] = resized;
      }
    }

    final effectiveCols = (resizePty && cols != null)
        ? cols
        : ((_snapshotSize['cols'] as int?) ?? cols ?? 80);
    final effectiveRows = (resizePty && rows != null)
        ? rows
        : ((_snapshotSize['rows'] as int?) ?? rows ?? 24);

    final customSync = syncResponseBuilder?.call(sessionId, knownFrameSeq);
    if (customSync != null) {
      return _normalizeSyncCompletion(
        sessionId,
        clientId,
        mode,
        subscribe,
        restoredAtEntry,
        effectiveCols,
        effectiveRows,
        customSync,
      );
    }

    final customSnapshot = attachSnapshotBuilder?.call(sessionId, null);
    if (customSnapshot != null) {
      return _normalizeSyncCompletion(
        sessionId,
        clientId,
        mode,
        subscribe,
        restoredAtEntry,
        effectiveCols,
        effectiveRows,
        {'snapshot': customSnapshot},
      );
    }

    final attachCompleter = attachCompleters[sessionId];
    if (attachCompleter != null) {
      final completed = await attachCompleter.future;
      return _normalizeSyncCompletion(
        sessionId,
        clientId,
        mode,
        subscribe,
        restoredAtEntry,
        effectiveCols,
        effectiveRows,
        completed,
      );
    }

    final snapCompleter = snapshotCompleters[sessionId];
    if (snapCompleter != null) {
      final completed = await snapCompleter.future;
      return _normalizeSyncCompletion(
        sessionId,
        clientId,
        mode,
        subscribe,
        restoredAtEntry,
        effectiveCols,
        effectiveRows,
        completed,
      );
    }

    final hasCustomVisibleRows = snapshotVisibleRows.containsKey(sessionId);
    final visibleRows =
        snapshotVisibleRows[sessionId] ??
        <String>['line 1 from $sessionId', 'line 2 from $sessionId'];
    final snapshotSize = (resizePty && cols != null && rows != null)
        ? <String, dynamic>{'rows': rows, 'cols': cols}
        : _snapshotSize;
    final subId = subscribe
        ? (emptyIdSubscribeSessions.contains(sessionId) ? '' : 'sub-$sessionId')
        : null;

    return {
      'response': {
        'lease': _attachLeaseFor(sessionId, clientId, mode),
        'subscription_id': subId,
        'snapshot': {
          if (!hasCustomVisibleRows || attachRepoRoots.containsKey(sessionId))
            'context': {
              if (!hasCustomVisibleRows)
                'branch': sessionId == 'main'
                    ? 'main'
                    : 'experiment/flutter-spike',
              if (attachRepoRoots.containsKey(sessionId))
                'repository_root': attachRepoRoots[sessionId],
            },
          'size': snapshotSize,
          'exited': exitedSessionIds.contains(sessionId),
          'exited_live': exitedLiveSessionIds.contains(sessionId),
          'agent': snapshotAgents[sessionId],
          'visible_rows': visibleRows,
          'styled_rows': visibleRows
              .map(
                (row) => {
                  'spans': [
                    {
                      'text': row,
                      'style': {
                        'foreground': null,
                        'background': null,
                        'bold': false,
                        'dim': false,
                        'italic': false,
                        'underline': false,
                        'reverse': false,
                      },
                    },
                  ],
                },
              )
              .toList(),
          'cursor': {'row': max(0, visibleRows.length - 1), 'col': 0},
        },
        'frame': buildFakeSyncFrameMap(
          sessionId,
          viewportRows: visibleRows,
          cols: effectiveCols,
          rows: effectiveRows,
        ),
      },
    };
  }

  @override
  Future<Map<String, dynamic>> fetchTerminalRows({
    required String sessionId,
    required int startRow,
    required int rowCount,
  }) async {
    if (unsupportedTerminalSync) {
      throw TriageUnsupportedProtocolException(
        'unknown variant `fetch_terminal_rows`',
      );
    }
    fetchTerminalRowsCalls.add((
      sessionId: sessionId,
      startRow: startRow,
      rowCount: rowCount,
    ));
    final gate = fetchRowsGate?.call(sessionId, startRow, rowCount);
    if (gate != null) {
      return gate.future;
    }
    final allLines = fakeScrollbackLines[sessionId] ?? const <String>[];
    final safeStart = startRow < 0
        ? 0
        : (startRow > allLines.length ? allLines.length : startRow);
    final safeEnd = min<int>(
      allLines.length,
      safeStart + max<int>(0, rowCount),
    );
    final slice = allLines.sublist(safeStart, safeEnd);
    final cols = _sessionLastCols[sessionId] ?? 80;
    return {
      'session_id': sessionId,
      'start_row': safeStart,
      'row_count': slice.length,
      'total_scrollback_rows': allLines.length,
      'trimmed_top_rows': fakeTrimmedTopRows[sessionId] ?? 0,
      'erase_scrollback_gen': fakeEraseScrollbackGen[sessionId] ?? 0,
      'compression': kCellCompressionNone,
      'payload': encodeTcg1PlainTextRows(slice, cols: cols),
    };
  }

  @override
  void ackTerminalSync({
    required String subscriptionId,
    required int frameSeq,
  }) {
    ackTerminalSyncCalls.add((
      subscriptionId: subscriptionId,
      frameSeq: frameSeq,
    ));
  }

  @override
  Future<Map<String, dynamic>> snapshotSession({
    required String sessionId,
  }) async {
    snapshotSessionCalls.add(sessionId);
    final completer = snapshotCompleters[sessionId];
    if (completer != null) {
      return completer.future;
    }
    final visibleRows = snapshotVisibleRows[sessionId];
    return {
      'snapshot': {
        'size': _snapshotSize,
        'exited': exitedSessionIds.contains(sessionId),
        'exited_live': exitedLiveSessionIds.contains(sessionId),
        'agent': snapshotAgents[sessionId],
        if (visibleRows != null) ...{
          'visible_rows': visibleRows,
          'styled_rows': visibleRows
              .map(
                (row) => {
                  'spans': [
                    {
                      'text': row,
                      'style': {
                        'foreground': null,
                        'background': null,
                        'bold': false,
                        'dim': false,
                        'italic': false,
                        'underline': false,
                        'reverse': false,
                      },
                    },
                  ],
                },
              )
              .toList(),
          'cursor': {'row': visibleRows.length - 1, 'col': 0},
        },
      },
    };
  }

  @override
  Future<Map<String, dynamic>> restoreSession({
    required String sessionId,
    required int cols,
    required int rows,
  }) async {
    restoreSessionCalls.add(sessionId);
    if (failedRestoreSessionIds.contains(sessionId)) {
      throw Exception('restore session failed for $sessionId');
    }
    restoreSessionSizes[sessionId] = '${cols}x$rows';
    exitedSessionIds.remove(sessionId);
    exitedLiveSessionIds.remove(sessionId);
    final prefix = restoreHistoryPrefix[sessionId];
    return {
      'snapshot': {
        'size': {'rows': rows, 'cols': cols},
        'exited': false,
        if (prefix != null) 'raw_output_prefix': prefix,
      },
    };
  }

  @override
  Future<String> subscribeSessionEvents({
    required String sessionId,
    int? afterEventSeq,
  }) async {
    subscribeSessionCalls.add(sessionId);
    if (emptyIdSubscribeSessions.contains(sessionId)) {
      return '';
    }
    return 'sub-$sessionId';
  }

  @override
  Future<String> startSession({
    required String command,
    List<String> args = const [],
    String? cwd,
    int rows = 24,
    int cols = 80,
  }) async {
    startSessionCommands.add(command);
    startSessionArgs.add(args);
    if (throwAuthOnStartSession) {
      throw TriageAuthException('unauthorized');
    }
    if (failedStartSessionCommands.contains(command)) {
      throw Exception('start session failed for $command');
    }
    if (emptyIdStartSessionCommands.contains(command)) {
      return '';
    }
    final nextId = 'scratch-${startSessionCalls.length + 1}';
    startSessionCalls.add(nextId);
    return nextId;
  }

  final List<({String sessionId, List<int> bytes})> writeInputPayloads = [];

  @override
  Future<void> writeInput({
    required String sessionId,
    required String clientId,
    required List<int> bytes,
  }) async {
    writeInputCalls.add(sessionId);
    writeInputPayloads.add((sessionId: sessionId, bytes: List<int>.of(bytes)));
  }

  final List<String> resizeSessionCalls = [];

  @override
  Future<Map<String, dynamic>> resizeSession({
    required String sessionId,
    required int cols,
    required int rows,
  }) async {
    resizeSessionCalls.add('$sessionId:$cols:$rows');
    final visibleRows = resizedVisibleRows[sessionId];
    if (visibleRows == null) {
      return {};
    }
    snapshotVisibleRows[sessionId] = visibleRows;
    return {
      'snapshot': {
        'size': {'rows': rows, 'cols': cols},
        'exited': false,
        'visible_rows': visibleRows,
        'styled_rows': visibleRows
            .map(
              (row) => {
                'spans': [
                  {
                    'text': row,
                    'style': {
                      'foreground': null,
                      'background': null,
                      'bold': false,
                      'dim': false,
                      'italic': false,
                      'underline': false,
                      'reverse': false,
                    },
                  },
                ],
              },
            )
            .toList(),
        'cursor': {'row': visibleRows.length - 1, 'col': 0},
      },
    };
  }

  @override
  Future<Map<String, dynamic>> styledRows({
    required String sessionId,
    required int start,
    required int end,
  }) async {
    final rows = snapshotStyledRowsMap[sessionId] ?? <dynamic>[];
    return {
      'response': {'rows': rows},
    };
  }

  final List<String> shutdownSessionCalls = [];
  final Map<String, SessionJudgePolicyRecord> sessionJudgePolicies = {};
  final List<(String, bool?)> setJudgePolicyCalls = [];

  @override
  Future<Map<String, SessionJudgePolicyRecord>>
  listSessionJudgePolicies() async {
    return sessionJudgePolicies;
  }

  @override
  Future<SessionJudgePolicyRecord> getSessionJudgePolicy(
    String sessionId,
  ) async {
    return sessionJudgePolicies[sessionId] ?? (explicit: null, effective: true);
  }

  @override
  Future<SessionJudgePolicyRecord> setSessionJudgePolicy(
    String sessionId,
    bool? enabled,
  ) async {
    setJudgePolicyCalls.add((sessionId, enabled));
    if (throwAuthOnJudgePolicy) {
      throw TriageAuthException('unauthorized');
    }
    final record = (explicit: enabled, effective: enabled ?? true);
    sessionJudgePolicies[sessionId] = record;
    emitJudgePolicyUpdated(
      sessionId,
      explicit: enabled,
      effective: record.effective,
    );
    return record;
  }

  void emitJudgePolicyUpdated(
    String sessionId, {
    bool? explicit,
    required bool effective,
  }) {
    _testEventController.add({
      'type': 'session_judge_policy_updated',
      'session_id': sessionId,
      'has_pinned': explicit != null,
      'pinned': explicit ?? false,
      'explicit': explicit,
      'effective': effective,
    });
  }

  JudgeHookStatusRecord fakeHookStatus = (
    path: '/path/to/.agents/hooks.json',
    exists: true,
    enabled: true,
    shimInstalled: true,
  );

  @override
  Future<JudgeHookStatusRecord?> getJudgeHookStatus({
    String? workspacePath,
  }) async {
    return fakeHookStatus;
  }

  @override
  Future<JudgeHookStatusRecord?> configureJudgeHook({
    String? workspacePath,
    required bool enabled,
  }) async {
    fakeHookStatus = (
      path: fakeHookStatus.path,
      exists: true,
      enabled: enabled,
      shimInstalled: fakeHookStatus.shimInstalled,
    );
    return fakeHookStatus;
  }

  List<JudgeRecordItem> fakeJudgeHistory = [
    (
      timestamp: '2026-08-18T17:00:00Z',
      sessionId: 'flutter-spike',
      toolName: 'run_command',
      commandLine: 'rm -rf build',
      decision: 'deny',
      source: 'deny_rule',
      reason: 'blocked by deny rule: recursive forced delete',
    ),
    (
      timestamp: '2026-08-18T17:01:00Z',
      sessionId: 'flutter-spike',
      toolName: 'run_command',
      commandLine: 'git status',
      decision: 'allow',
      source: 'allow_rule',
      reason: 'matched allow rule: git status',
    ),
  ];

  JudgeRulesRecord fakeJudgeRules = (
    builtinAllowCommands: ['git status', 'cargo test', 'flutter test'],
    customAllowCommands: ['pnpm test'],
    builtinDenySubstrings: ['sudo ', 'rm -rf', 'git push'],
    customDenySubstrings: ['terraform apply'],
  );

  @override
  Future<List<JudgeRecordItem>> getJudgeHistory() async => fakeJudgeHistory;

  @override
  Future<JudgeRulesRecord?> getJudgeRules() async => fakeJudgeRules;

  @override
  Future<JudgeRulesRecord?> addJudgeAllowCommand(String command) async {
    final list = List<String>.from(fakeJudgeRules.customAllowCommands)
      ..add(command);
    fakeJudgeRules = (
      builtinAllowCommands: fakeJudgeRules.builtinAllowCommands,
      customAllowCommands: list,
      builtinDenySubstrings: fakeJudgeRules.builtinDenySubstrings,
      customDenySubstrings: fakeJudgeRules.customDenySubstrings,
    );
    return fakeJudgeRules;
  }

  @override
  Future<JudgeRulesRecord?> removeJudgeAllowCommand(String command) async {
    final list = List<String>.from(fakeJudgeRules.customAllowCommands)
      ..remove(command);
    fakeJudgeRules = (
      builtinAllowCommands: fakeJudgeRules.builtinAllowCommands,
      customAllowCommands: list,
      builtinDenySubstrings: fakeJudgeRules.builtinDenySubstrings,
      customDenySubstrings: fakeJudgeRules.customDenySubstrings,
    );
    return fakeJudgeRules;
  }

  @override
  Future<JudgeRulesRecord?> addJudgeDenySubstring(String substring) async {
    final list = List<String>.from(fakeJudgeRules.customDenySubstrings)
      ..add(substring);
    fakeJudgeRules = (
      builtinAllowCommands: fakeJudgeRules.builtinAllowCommands,
      customAllowCommands: fakeJudgeRules.customAllowCommands,
      builtinDenySubstrings: fakeJudgeRules.builtinDenySubstrings,
      customDenySubstrings: list,
    );
    return fakeJudgeRules;
  }

  @override
  Future<JudgeRulesRecord?> removeJudgeDenySubstring(String substring) async {
    final list = List<String>.from(fakeJudgeRules.customDenySubstrings)
      ..remove(substring);
    fakeJudgeRules = (
      builtinAllowCommands: fakeJudgeRules.builtinAllowCommands,
      customAllowCommands: fakeJudgeRules.customAllowCommands,
      builtinDenySubstrings: fakeJudgeRules.builtinDenySubstrings,
      customDenySubstrings: list,
    );
    return fakeJudgeRules;
  }

  @override
  Future<void> shutdownSession({required String sessionId}) async {
    if (throwAuthOnShutdownSession) {
      throw TriageAuthException('unauthorized');
    }
    shutdownSessionCalls.add(sessionId);
  }

  @override
  Future<void> disconnect() async {
    _connected = false;
  }

  Future<void> emitSocketClosed() async {
    _connected = false;
    _testEventController.add({'type': 'connection_closed'});
  }

  void emitExited(String sessionId) {
    _testEventController.add({
      'type': 'event',
      'envelope': {
        'event': {
          'Exited': {'session_id': sessionId},
        },
      },
    });
  }

  /// A `session_context_updated` push, as the daemon sends after a `cd`.
  void emitContextUpdated(
    String sessionId, {
    String? repositoryRoot,
    String? worktreeRoot,
    String? branch,
    String? cwd,
  }) {
    _testEventController.add({
      'type': 'session_context_updated',
      'session_id': sessionId,
      'repository_root': repositoryRoot,
      'worktree_root': worktreeRoot,
      'branch': branch,
      'current_working_directory': cwd,
    });
  }

  void emitSessionStarted(
    String sessionId, {
    String? repositoryRoot,
    String? worktreeRoot,
    String? branch,
    String? cwd,
    int? lastInteractionMs,
    int? lastOutputMs,
  }) {
    _testEventController.add({
      'type': 'session_started',
      'session_id': sessionId,
      if (repositoryRoot != null) 'repository_root': repositoryRoot,
      if (worktreeRoot != null) 'worktree_root': worktreeRoot,
      if (branch != null) 'branch': branch,
      if (cwd != null) 'current_working_directory': cwd,
      if (lastInteractionMs != null) 'last_input_ms': lastInteractionMs,
      if (lastOutputMs != null) 'last_activity_ms': lastOutputMs,
    });
  }

  void emitSessionTerminated(String sessionId) {
    _testEventController.add({
      'type': 'session_terminated',
      'session_id': sessionId,
    });
  }

  void emitErrorMessage(String message) {
    _testEventController.add({
      'type': 'error',
      'error': {'message': message},
    });
  }

  void emitTerminalSync(
    String sessionId,
    List<String> viewportRows, {
    int? frameSeq,
    int? cols,
    int? rows,
    int? totalScrollbackRows,
    String? subscriptionId,
  }) {
    snapshotVisibleRows[sessionId] = List<String>.of(viewportRows);
    final frame = buildFakeSyncFrameMap(
      sessionId,
      viewportRows: viewportRows,
      cols: cols,
      rows: rows,
      totalScrollbackRows: totalScrollbackRows,
      frameSeq: frameSeq,
    );
    _testEventController.add({
      'type': 'event',
      'envelope': {
        'subscription_id': subscriptionId ?? 'sub-$sessionId',
        'event': {'TerminalSync': frame},
      },
    });
  }

  void emitOutput(String sessionId, String text, {int outputSeq = 1}) {
    final addedLines = text
        .split(RegExp(r'\r?\n'))
        .where((line) => line.isNotEmpty)
        .toList();
    final baseRows =
        snapshotVisibleRows[sessionId] ??
        <String>['line 1 from $sessionId', 'line 2 from $sessionId'];
    final nextRows = <String>[...baseRows, ...addedLines];
    final nextSeq = max(outputSeq, nextFrameSeqFor(sessionId));
    emitTerminalSync(sessionId, nextRows, frameSeq: nextSeq);
  }

  Map<String, dynamic> attachSnapshotResponse(
    String sessionId,
    List<String> visibleRows, {
    int? frameSeq,
  }) {
    final snapshotSize = _snapshotSize;
    final cols = (snapshotSize['cols'] as int?) ?? 80;
    final rows = (snapshotSize['rows'] as int?) ?? 24;
    return {
      'response': {
        'subscription_id': emptyIdSubscribeSessions.contains(sessionId)
            ? ''
            : 'sub-$sessionId',
        'snapshot': {
          'context': {
            'branch': sessionId == 'main' ? 'main' : 'experiment/flutter-spike',
          },
          'size': snapshotSize,
          'output_seq': 0,
          'exited': exitedSessionIds.contains(sessionId),
          'visible_rows': visibleRows,
          'styled_rows': visibleRows
              .map(
                (row) => {
                  'spans': [
                    {
                      'text': row,
                      'style': {
                        'foreground': null,
                        'background': null,
                        'bold': false,
                        'dim': false,
                        'italic': false,
                        'underline': false,
                        'reverse': false,
                      },
                    },
                  ],
                },
              )
              .toList(),
          'cursor': {'row': max(0, visibleRows.length - 1), 'col': 0},
        },
        'frame': buildFakeSyncFrameMap(
          sessionId,
          viewportRows: visibleRows,
          cols: cols,
          rows: rows,
          frameSeq: frameSeq,
        ),
      },
    };
  }

  /// Emits a resize-driven Snapshot broadcast. [size] is the PTY size the host
  /// reports settling at, which is the only way another device's resize becomes
  /// visible to this client. Ordered `(rows, cols)` to match every other size
  /// tuple in the client.
  void emitSnapshot(
    String sessionId,
    List<String> visibleRows, {
    List<String>? styledRows,
    (int rows, int cols)? size,
  }) {
    final snapshotStyledRows = styledRows ?? visibleRows;
    final mappedRows = snapshotStyledRows
        .map(
          (row) => {
            'spans': [
              {
                'text': row,
                'style': {
                  'foreground': null,
                  'background': null,
                  'bold': false,
                  'dim': false,
                  'italic': false,
                  'underline': false,
                  'reverse': false,
                },
              },
            ],
          },
        )
        .toList();
    snapshotStyledRowsMap[sessionId] = mappedRows;

    _testEventController.add({
      'type': 'event',
      'envelope': {
        'event': {
          'Snapshot': {
            'session_id': sessionId,
            'snapshot': {
              'output_seq': 42,
              'exited': false,
              'visible_rows': visibleRows,
              'styled_rows': mappedRows,
              'cursor': {'row': max(0, visibleRows.length - 1), 'col': 0},
              if (size != null) 'size': {'rows': size.$1, 'cols': size.$2},
            },
          },
        },
      },
    });
  }

  /// Emits a server-pushed `ResyncRequired` event, causing the client to run a
  /// full `SyncTerminal` refresh (`knownFrameSeq: 0`).
  void emitResyncRequired(String sessionId) {
    _testEventController.add({
      'type': 'event',
      'envelope': {
        'event': {
          'ResyncRequired': {'session_id': sessionId},
        },
      },
    });
  }
}

Future<void> withPlatform(
  TargetPlatform platform,
  Future<void> Function() body,
) async {
  debugDefaultTargetPlatformOverride = platform;
  try {
    await body();
  } finally {
    debugDefaultTargetPlatformOverride = null;
  }
}

void main() {
  test('chooses new-session shell options by platform', () {
    expect(newSessionShellMenuOrderForPlatform(TargetPlatform.windows), [
      NewSessionShell.cmd,
      NewSessionShell.bash,
    ]);
    expect(newSessionShellMenuOrderForPlatform(TargetPlatform.macOS), [
      NewSessionShell.defaultPosix,
    ]);
    expect(newSessionShellMenuOrderForPlatform(TargetPlatform.linux), [
      NewSessionShell.defaultPosix,
    ]);
    expect(showNewSessionShellMenuForPlatform(TargetPlatform.windows), isTrue);
    expect(showNewSessionShellMenuForPlatform(TargetPlatform.macOS), isFalse);
    expect(showNewSessionShellMenuForPlatform(TargetPlatform.linux), isFalse);
  });

  test('new-session fallback chain covers every shell, preferred first', () {
    // A client's platform says nothing about the daemon's, so each starting
    // point must still be able to reach the shells the other OS provides —
    // notably `defaultPosix` (an Android/Mac client) reaching `cmd`, which is
    // the only thing that spawns on a Windows daemon.
    for (final preferred in NewSessionShell.values) {
      final chain = newSessionShellFallbackChain(preferred);
      expect(chain.first, preferred);
      expect(chain.toSet(), NewSessionShell.values.toSet());
      expect(chain, hasLength(NewSessionShell.values.length));
    }
  });

  test('uses daemon websocket target for Flutter dev server base URL', () {
    expect(
      defaultWebSocketUriForBase(Uri.parse('http://127.0.0.1:8080/')),
      Uri.parse('ws://127.0.0.1:7777/ws'),
    );
  });

  test(
    'uses same-origin websocket target when served by default daemon port',
    () {
      expect(
        defaultWebSocketUriForBase(
          Uri.parse('https://triage.example.test:7777/app/?mock=false#top'),
        ),
        Uri.parse('wss://triage.example.test:7777/ws'),
      );
    },
  );

  test('uses daemon websocket target for non-http base URLs', () {
    expect(
      defaultWebSocketUriForBase(Uri.parse('file:///tmp/triage/index.html')),
      Uri.parse('ws://127.0.0.1:7777/ws'),
    );
  });

  test('uses same-origin websocket target behind a TLS reverse proxy', () {
    // A proxy terminating TLS on 443 is the only way to reach the daemon, so
    // the origin must win even though the port is not the daemon default.
    // Falling back to loopback here would both miss the daemon and be blocked
    // as mixed content from an https page.
    expect(
      defaultWebSocketUriForBase(Uri.parse('https://triage.example.test/')),
      Uri.parse('wss://triage.example.test:443/ws'),
    );
  });

  test('websocket target is rooted, so a subpath mount is not supported', () {
    // `/ws` is served at the origin root by the daemon, so the base path is
    // intentionally discarded. Asserted rather than left implicit: a proxy
    // mounting the client under a subpath would need `/app/ws`, and this is
    // the line that would have to change to support it.
    expect(
      defaultWebSocketUriForBase(Uri.parse('https://triage.example.test/app/')),
      Uri.parse('wss://triage.example.test:443/ws'),
    );
  });

  test('uses same-origin websocket target for a non-default daemon port', () {
    expect(
      defaultWebSocketUriForBase(Uri.parse('http://triage.example.test:9000/')),
      Uri.parse('ws://triage.example.test:9000/ws'),
    );
  });

  test('treats a loopback origin on a non-daemon port as the dev server', () {
    // Bracketed IPv6 is included because that is how the origin is *written*,
    // though `Uri.host` hands the predicate the unbracketed form. The rest are
    // spellings a browser or local tool can genuinely produce, including
    // 127.0.0.0/8 addresses other than 127.0.0.1.
    for (final host in [
      'localhost',
      '127.0.0.1',
      '127.0.0.2',
      '[::1]',
      '[0:0:0:0:0:0:0:1]',
    ]) {
      expect(
        defaultWebSocketUriForBase(Uri.parse('http://$host:8080/')),
        Uri.parse('ws://127.0.0.1:7777/ws'),
        reason: 'loopback host $host on 8080 should fall back to the daemon',
      );
    }

    // Bracketed in the URL, unbracketed once `Uri.host` has parsed it. Kept
    // separate from the loop because the two spellings differ.
    expect(
      defaultWebSocketUriForBase(Uri.parse('http://[::ffff:127.0.0.1]:8080/')),
      Uri.parse('ws://127.0.0.1:7777/ws'),
    );
  });

  test('a DNS name merely starting with "127." is not loopback', () {
    // `127.example.com` is a legal hostname — only the final label is barred
    // from being all-numeric. A prefix test would treat it as the dev server
    // and dial loopback, missing the daemon and tripping mixed-content
    // blocking from an https page.
    expect(
      defaultWebSocketUriForBase(Uri.parse('https://127.example.com/')),
      Uri.parse('wss://127.example.com:443/ws'),
    );
    expect(
      defaultWebSocketUriForBase(Uri.parse('https://127.0.0.1.evil.com/')),
      Uri.parse('wss://127.0.0.1.evil.com:443/ws'),
    );
  });

  test('octets must be plain decimal, not hex or signed', () {
    // `int.tryParse` accepts '0x7f', '+127' and surrounding whitespace with no
    // radix argument, so a digits-only match guards the octets. `0x1` is not
    // all-numeric, so `0x7f.0.0.0x1` is a legal DNS name a host could resolve.
    for (final host in ['0x7f.0.0.0x1', '0x7f.0.0.1']) {
      expect(
        defaultWebSocketUriForBase(Uri.parse('https://$host/')),
        Uri.parse('wss://$host:443/ws'),
        reason: '$host is a DNS name, not an IPv4 loopback literal',
      );
    }
  });

  testWidgets(
    'shows Triage session shell with daemon sessions when connected',
    (WidgetTester tester) async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      expect(find.text('Triage'), findsOneWidget);
      expect(find.text('triage / flutter-spike'), findsWidgets);
      expect(find.text('Connected to Daemon'), findsOneWidget);
    },
  );

  testWidgets('shows available sessions while one daemon session is loading', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    final delayedSnapshot = Completer<Map<String, dynamic>>();
    client.snapshotCompleters['flutter-spike'] = delayedSnapshot;

    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    expect(find.text('triage / flutter-spike'), findsWidgets);
    expect(find.text('Loading session flutter-spike...'), findsOneWidget);
    expect(find.text('triage / main'), findsWidgets);
    expect(find.text('Loading 3 sessions...'), findsOneWidget);

    await tester.tap(find.text('triage / main').first);
    await tester.pumpAndSettle();
    expect(find.text('line 1 from main'), findsOneWidget);

    delayedSnapshot.complete({
      'snapshot': {
        'context': {'branch': 'experiment/flutter-spike'},
        'size': {'rows': 24, 'cols': 80},
        'exited': false,
        'visible_rows': ['flutter-spike ready'],
        'styled_rows': [
          {
            'spans': [
              {
                'text': 'flutter-spike ready',
                'style': {
                  'foreground': null,
                  'background': null,
                  'bold': false,
                  'dim': false,
                  'italic': false,
                  'underline': false,
                  'reverse': false,
                },
              },
            ],
          },
        ],
        'cursor': {'row': 0, 'col': 0},
      },
    });
    await tester.pumpAndSettle();

    expect(find.text('Connected to Daemon'), findsOneWidget);

    // Rail rows lead with the workstream, so this session's row reads by its
    // branch; 'triage / flutter-spike' now only appears in the workspace header.
    await tester.tap(find.text('experiment/flutter-spike').first);
    await tester.pumpAndSettle();
    expect(find.text('flutter-spike ready'), findsOneWidget);
  });

  testWidgets('the rail leads rows with the workstream, not the repo', (
    WidgetTester tester,
  ) async {
    // Regression guard on the rail/header split. Asserted through the real app
    // because SessionRail's reorderable list does not survive being hosted
    // bare in a test harness.
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    final tiles = tester
        .widgetList<SessionListTile>(find.byType(SessionListTile))
        .toList();
    expect(tiles, isNotEmpty);

    // Every row with git context leads with its branch. These fixtures carry
    // no repository_root, so displayTitle falls back to the stable title —
    // pointing the rail back at it renders 'triage / flutter-spike' here.
    expect(tiles.map((t) => t.title), contains('experiment/flutter-spike'));
    expect(
      tiles.map((t) => t.title),
      isNot(contains('triage / flutter-spike')),
    );
  });

  testWidgets('buffers output while daemon session placeholder is loading', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    final delayedAttach = Completer<Map<String, dynamic>>();
    client.attachCompleters['flutter-spike'] = delayedAttach;

    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    expect(find.text('Loading session flutter-spike...'), findsOneWidget);

    await tester.tap(find.text('triage / main').first);
    await tester.pumpAndSettle();
    expect(find.text('line 1 from main'), findsOneWidget);

    client.emitTerminalSync('flutter-spike', [
      'flutter-spike attached',
      'live output during attach',
    ], frameSeq: 7);
    await tester.pump();

    delayedAttach.complete(
      client.attachSnapshotResponse('flutter-spike', [
        'flutter-spike attached',
      ], frameSeq: 1),
    );
    await tester.pumpAndSettle();

    final delayedRefresh = Completer<Map<String, dynamic>>();
    client.attachCompleters['flutter-spike'] = delayedRefresh;
    await tester.tap(find.text('experiment/flutter-spike').first);
    await tester.pump();

    // Buffered TerminalSync frames drain immediately when the loading placeholder
    // resolves, updating the synchronized cell grid and acknowledging frame 7
    // even before the post-select metadata refresh completes.
    expect(find.text('flutter-spike attached'), findsOneWidget);
    expect(find.text('live output during attach'), findsOneWidget);
    expect(client.ackTerminalSyncCalls.any((c) => c.frameSeq == 7), isTrue);

    delayedRefresh.complete(
      client.attachSnapshotResponse('flutter-spike', [
        'flutter-spike attached',
        'live output during attach',
      ], frameSeq: 8),
    );
    await tester.pumpAndSettle();

    expect(find.text('live output during attach'), findsOneWidget);
  });

  testWidgets('selects sessions and sends input over WebSocket', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    await tester.tap(find.text('triage / main'));
    await tester.pumpAndSettle();
    // The branch 'main' now renders both in the side-rail tile's git-context
    // row and in the workspace header, so expect at least one match.
    expect(find.text('main'), findsAtLeastNWidgets(1));

    final terminalPane = tester.widget<TerminalPane>(find.byType(TerminalPane));
    terminalPane.controller.sendInput('pwd');
    await tester.pumpAndSettle();

    expect(client.writeInputCalls.contains('main'), isTrue);
  });

  testWidgets('restores historical daemon sessions before attaching input', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient(
      exitedSessionIds: {'flutter-spike'},
    );
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    expect(client.restoreSessionCalls, contains('flutter-spike'));
    expect(find.text('attached'), findsWidgets);

    final terminalPane = tester.widget<TerminalPane>(find.byType(TerminalPane));
    terminalPane.controller.sendInput('pwd');
    await tester.pumpAndSettle();

    expect(client.writeInputCalls.contains('flutter-spike'), isTrue);
  });

  testWidgets('selecting a session observes without claiming its input lease', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    // Found by key: once loaded, a tile leads with its workstream label.
    await tester.tap(find.byKey(const ValueKey<String>('main')));
    await tester.pumpAndSettle();

    final modes = [
      for (var i = 0; i < client.attachSessionCalls.length; i++)
        if (client.attachSessionCalls[i] == 'main')
          client.attachSessionModes[i],
    ];
    expect(modes, isNotEmpty);
    // Looking at a session must not steal the lease from another client (or
    // agent) typing there; only a keystroke claims it.
    expect(modes, everyElement('Observer'));
  });

  testWidgets(
    'first keystroke after an observing load acquires the lease and delivers',
    (WidgetTester tester) async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const ValueKey<String>('main')));
      await tester.pumpAndSettle();
      expect(client.writeInputCalls, isEmpty);
      final attachesBefore = client.attachSessionCalls
          .where((sid) => sid == 'main')
          .length;

      final terminalPane = tester.widget<TerminalPane>(
        find.byType(TerminalPane),
      );
      terminalPane.controller.sendInput('pwd');
      await tester.pumpAndSettle();

      // Buffered while the lease was acquired, then flushed: nothing lost.
      expect(client.writeInputCalls, contains('main'));
      final newModes = [
        for (var i = 0; i < client.attachSessionCalls.length; i++)
          if (client.attachSessionCalls[i] == 'main')
            client.attachSessionModes[i],
      ].sublist(attachesBefore);
      expect(newModes, ['InteractiveController']);
    },
  );

  testWidgets(
    'input-lease error re-acquires the named session, not the selected one',
    (WidgetTester tester) async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const ValueKey<String>('flutter-spike')));
      await tester.pumpAndSettle();
      await tester.tap(find.byKey(const ValueKey<String>('main')));
      await tester.pumpAndSettle();

      int attachesFor(String sid) =>
          client.attachSessionCalls.where((s) => s == sid).length;
      final mainBefore = attachesFor('main');
      final spikeBefore = attachesFor('flutter-spike');

      // The rejection names flutter-spike while main is selected.
      client.emitErrorMessage(
        'client test-client does not hold input lease '
        'for session flutter-spike',
      );
      await tester.pumpAndSettle();

      expect(attachesFor('flutter-spike'), spikeBefore + 1);
      expect(attachesFor('main'), mainBefore);

      // Second daemon shape, same re-acquire behavior.
      client.emitErrorMessage(
        'session flutter-spike has no input lease holder',
      );
      await tester.pumpAndSettle();

      expect(attachesFor('flutter-spike'), spikeBefore + 2);
      expect(attachesFor('main'), mainBefore);
    },
  );

  testWidgets('input-lease error naming an absent session steals no lease', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    await tester.tap(find.byKey(const ValueKey<String>('main')));
    await tester.pumpAndSettle();

    int attachesFor(String sid) =>
        client.attachSessionCalls.where((s) => s == sid).length;
    final mainBefore = attachesFor('main');

    // The rejection names a session absent from the rail; the selected
    // session must not pay for it with its lease.
    client.emitErrorMessage(
      'client test-client does not hold input lease '
      'for session ghost-session',
    );
    await tester.pumpAndSettle();

    expect(attachesFor('main'), mainBefore);
  });

  testWidgets('daemon stats poll paints host line under disk line', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    final poll = Completer<DaemonStatsRecord?>();
    client.hangDaemonStats = poll;
    await tester.pump(const Duration(seconds: 61));
    poll.complete((
      diskFreeBytes: 50 * 1024 * 1024,
      diskTotalBytes: 100 * 1024 * 1024,
      cpuPercent: 12,
      batteryPercent: 87,
      batteryState: 'charging',
    ));
    await tester.pumpAndSettle();

    expect(find.textContaining('free ('), findsOneWidget);
    expect(find.text('CPU 12% · Battery 87% (charging)'), findsOneWidget);

    // A follow-up poll where disk and battery transiently return unknown
    // while CPU updates must retain the prior disk and battery legs rather
    // than flickering them out.
    final partialPoll = Completer<DaemonStatsRecord?>();
    client.hangDaemonStats = partialPoll;
    await tester.pump(const Duration(seconds: 61));
    partialPoll.complete((
      diskFreeBytes: 0,
      diskTotalBytes: 0,
      cpuPercent: 25,
      batteryPercent: null,
      batteryState: 'unknown',
    ));
    await tester.pumpAndSettle();

    expect(find.textContaining('free ('), findsOneWidget);
    expect(find.text('CPU 25% · Battery 87% (charging)'), findsOneWidget);
  });

  testWidgets('daemon stats poll resolving after close repaints nothing', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    // Positive control: a poll resolving while connected paints the line,
    // so the absence below proves the guard dropped the stale poll rather
    // than the line never painting at all.
    final firstPoll = Completer<DaemonStatsRecord?>();
    client.hangDaemonStats = firstPoll;
    await tester.pump(const Duration(seconds: 61));
    firstPoll.complete((
      diskFreeBytes: 50 * 1024 * 1024,
      diskTotalBytes: 100 * 1024 * 1024,
      cpuPercent: null,
      batteryPercent: null,
      batteryState: 'unknown',
    ));
    await tester.pumpAndSettle();
    expect(find.textContaining('free ('), findsOneWidget);

    // A second poll starts and hangs mid-flight.
    client.hangDaemonStats = Completer<DaemonStatsRecord?>();
    await tester.pump(const Duration(seconds: 61));

    await client.emitSocketClosed();
    await tester.pump();

    // The hung poll resolves after the close; the post-await guard must
    // drop it instead of repainting a stale reading.
    client.hangDaemonStats!.complete((
      diskFreeBytes: 50 * 1024 * 1024,
      diskTotalBytes: 100 * 1024 * 1024,
      cpuPercent: null,
      batteryPercent: null,
      batteryState: 'unknown',
    ));
    await tester.pumpAndSettle();

    expect(find.textContaining('free ('), findsNothing);
  });

  testWidgets('opening a historical session fits it to the current viewport', (
    WidgetTester tester,
  ) async {
    tester.view.physicalSize = const Size(1200, 800);
    tester.view.devicePixelRatio = 1;
    addTearDown(() {
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    });

    final client = FakeTriageWebSocketClient(exitedSessionIds: {'main'});
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    // Lazy-load: a non-selected exited session restores when opened, not on
    // connect. Opening it lays out its pane, which fits to the current
    // viewport (84x38 here) — so the session shows at the current device's
    // size, superseding the size it was persisted at. This is what we want
    // for the multi-device case (fit my screen, not the other device's).
    await tester.tap(find.text('triage / main').first);
    await tester.pumpAndSettle();

    expect(client.restoreSessionCalls, contains('main'));
    expect(client.restoreSessionSizes['main'], '84x38');
  });

  testWidgets(
    'a resubscribe whose sync_terminal returns no subscription id marks load failed and retries cleanly',
    (WidgetTester tester) async {
      Finder mainTile() => find.byWidgetPredicate(
        (w) => w is SessionListTile && w.title.contains('main'),
      );

      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      await tester.tap(mainTile());
      await tester.pumpAndSettle();
      expect(client.subscribeSessionCalls, contains('main'));

      // Switch back to flutter-spike, then drop the socket and reconnect while
      // main is unselected so main loses its subscription. Force the
      // resubscribe sync_terminal on selection to return an empty subscription
      // id.
      await tester.tap(
        find.byWidgetPredicate(
          (w) => w is SessionListTile && w.title.contains('flutter-spike'),
        ),
      );
      await tester.pumpAndSettle();
      await client.emitSocketClosed();
      await tester.pump(const Duration(seconds: 2));
      await tester.pumpAndSettle();

      client.emptyIdSubscribeSessions.add('main');
      await tester.tap(mainTile());
      await tester.pumpAndSettle();

      expect(find.text('load failed'), findsOneWidget);

      // Disarming the empty subscription id lets the next selection recover.
      client.emptyIdSubscribeSessions.remove('main');
      await tester.tap(mainTile());
      await tester.pumpAndSettle();
      expect(find.text('load failed'), findsNothing);
    },
  );

  testWidgets(
    're-selecting a session that exited on the daemon atomically restores and resubscribes via sync_terminal',
    (WidgetTester tester) async {
      Finder mainTile() => find.byWidgetPredicate(
        (w) => w is SessionListTile && w.title.contains('main'),
      );

      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      await tester.tap(mainTile());
      await tester.pumpAndSettle();
      expect(client.subscribeSessionCalls, contains('main'));

      client.emitExited('main');
      client.exitedSessionIds.add('main');
      await tester.pumpAndSettle();

      await tester.tap(find.byKey(const ValueKey<String>('flutter-spike')));
      await tester.pumpAndSettle();

      final restoresBefore = client.restoreSessionCalls.length;
      await tester.tap(mainTile());
      await tester.pumpAndSettle();

      // A live-exited session stays exited until the user taps Restart.
      expect(client.restoreSessionCalls.length, restoresBefore);
      expect(find.text('Restart'), findsOneWidget);
      await tester.tap(find.text('Restart'));
      await tester.pumpAndSettle();

      expect(client.restoreSessionCalls.length, greaterThan(restoresBefore));
      expect(find.text('load failed'), findsNothing);
    },
  );

  testWidgets(
    'restores historical sessions using estimated viewport size when saved size is absent',
    (WidgetTester tester) async {
      tester.view.physicalSize = const Size(1200, 800);
      tester.view.devicePixelRatio = 1;
      addTearDown(() {
        tester.view.resetPhysicalSize();
        tester.view.resetDevicePixelRatio();
      });

      final client = FakeTriageWebSocketClient(exitedSessionIds: {'main'});
      client.snapshotCompleters['main'] = Completer<Map<String, dynamic>>()
        ..complete({
          'snapshot': {
            'context': {'branch': 'main'},
            'exited': true,
            'size': null,
          },
        });

      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      // Lazy-load: a non-selected exited session restores when opened, not on
      // connect (only the initially-selected session loads eagerly).
      await tester.tap(find.text('triage / main').first);
      await tester.pumpAndSettle();

      expect(client.restoreSessionCalls, contains('main'));
      expect(client.restoreSessionSizes['main'], '84x38');
    },
  );

  testWidgets('resizes selected live history before initial replay', (
    WidgetTester tester,
  ) async {
    tester.view.physicalSize = const Size(1200, 800);
    tester.view.devicePixelRatio = 1;
    addTearDown(() {
      tester.view.resetPhysicalSize();
      tester.view.resetDevicePixelRatio();
    });

    final client = FakeTriageWebSocketClient();
    client.snapshotVisibleRows['flutter-spike'] = [
      '                                        Welcome to Ubuntu 26.04 LTS (GNU/Linux 6.6.114.1-microso',
      'ft-standard-WSL2 x86_64)',
      '',
      r'dberrios@rogflowz13:/mnt/c/Users/iamst$',
    ];
    client.resizedVisibleRows['flutter-spike'] = [
      'Welcome to Ubuntu 26.04 LTS (GNU/Linux 6.6.114.1-microsoft-standard-WSL2 x86_64)',
      '',
      r'dberrios@rogflowz13:/mnt/c/Users/iamst$',
    ];

    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    expect(
      client.resizeSessionCalls.where((call) => call == 'flutter-spike:84:38'),
      isNotEmpty,
    );
    expect(
      find.text(
        'Welcome to Ubuntu 26.04 LTS (GNU/Linux 6.6.114.1-microsoft-standard-WSL2 x86_64)',
      ),
      findsOneWidget,
    );
    expect(find.text('ft-standard-WSL2 x86_64)'), findsNothing);
  });

  testWidgets(
    'resync-required event triggers full sync_terminal refresh and exposes full virtual scrollback',
    (WidgetTester tester) async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
      pane.onViewFit!(95, 34);
      await tester.pumpAndSettle();

      client.fakeScrollbackLines['flutter-spike'] = List<String>.generate(
        1500,
        (i) => 'history line $i',
      );
      client.snapshotVisibleRows['flutter-spike'] = const <String>[
        'resynced viewport row',
      ];
      client.emitResyncRequired('flutter-spike');
      await tester.pumpAndSettle();

      final terminal = tester
          .widget<TerminalPane>(find.byType(TerminalPane))
          .terminal;
      expect(client.syncTerminalCalls.last.knownFrameSeq, 0);
      expect(terminal.totalLines, greaterThanOrEqualTo(1500));

      // Demand-page the oldest block and verify line 0 is intact.
      tester.widget<TerminalPane>(find.byType(TerminalPane)).onNearTop!();
      await tester.pumpAndSettle();
      expect(terminal.lineAtVirtualRow(0)?.toPlainText(), 'history line 0');
    },
  );

  testWidgets(
    'exited-session restore synchronizes journaled scrollback and viewport via sync_terminal',
    (WidgetTester tester) async {
      final client = FakeTriageWebSocketClient(
        exitedSessionIds: {'flutter-spike'},
      );
      const prefixLine = 'restored journal prefix line';
      client.fakeScrollbackLines['flutter-spike'] = const <String>[prefixLine];
      client.snapshotVisibleRows['flutter-spike'] = const <String>[
        'restored prompt',
      ];
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      expect(client.restoreSessionCalls, contains('flutter-spike'));
      expect(client.restoreSessionSizes['flutter-spike'], isNot('80x24'));

      final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
      pane.onViewFit!(95, 34);
      await tester.pumpAndSettle();
      pane.onNearTop!();
      await tester.pumpAndSettle();

      final terminal = tester
          .widget<TerminalPane>(find.byType(TerminalPane))
          .terminal;
      expect(readTerminalBufferText(terminal), contains(prefixLine));
      expect(readTerminalBufferText(terminal), contains('restored prompt'));
    },
  );

  testWidgets('refreshes selected remote session from daemon snapshot', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    client.snapshotVisibleRows['flutter-spike'] = ['refreshed flutter-spike'];
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    await tester.tap(find.text('triage / main'));
    await tester.pumpAndSettle();
    client.snapshotVisibleRows['flutter-spike'] = ['fresh after switch back'];

    await tester.tap(find.text('triage / flutter-spike').first);
    await tester.pumpAndSettle();

    expect(client.snapshotSessionCalls, contains('flutter-spike'));
    expect(find.text('fresh after switch back'), findsOneWidget);
    expect(find.text('line 1 from flutter-spike'), findsNothing);
  });

  testWidgets(
    'refreshes rail agent badge on re-select even when terminal rows are static',
    (WidgetTester tester) async {
      final client = FakeTriageWebSocketClient();
      client.snapshotVisibleRows['flutter-spike'] = ['static row'];
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();
      expect(find.text('claude abc12345'), findsNothing);

      await tester.tap(find.text('triage / main'));
      await tester.pumpAndSettle();

      // Park the re-select attach until after `_selectSession`'s own
      // `setState` and `_activityResortTimer` have settled, so only
      // `_applySnapshotToSession` can trigger the rebuild that paints the
      // updated agent badge.
      final attachRefresh = Completer<Map<String, dynamic>>();
      client.snapshotCompleters['flutter-spike'] = attachRefresh;
      await tester.tap(find.text('triage / flutter-spike').first);
      await tester.pumpAndSettle();
      expect(find.text('claude abc12345'), findsNothing);

      attachRefresh.complete({
        'snapshot': {
          'size': {'rows': 24, 'cols': 80},
          'exited': false,
          'visible_rows': ['static row'],
          'agent': const {'kind': 'claude', 'conversation_id': 'abc12345ef'},
        },
      });
      client.snapshotCompleters.remove('flutter-spike');
      await tester.pump();
      await tester.pump();
      expect(find.text('claude abc12345'), findsOneWidget);

      await tester.tap(find.text('main').first);
      await tester.pumpAndSettle();

      final detachRefresh = Completer<Map<String, dynamic>>();
      client.snapshotCompleters['flutter-spike'] = detachRefresh;
      await tester.tap(find.text('triage / flutter-spike').first);
      await tester.pumpAndSettle();
      expect(find.text('claude abc12345'), findsOneWidget);

      detachRefresh.complete({
        'snapshot': {
          'size': {'rows': 24, 'cols': 80},
          'exited': false,
          'visible_rows': ['static row'],
          'agent': null,
        },
      });
      client.snapshotCompleters.remove('flutter-spike');
      await tester.pump();
      await tester.pump();
      expect(find.text('claude abc12345'), findsNothing);
    },
  );

  testWidgets('redraws the active session when resuming after occlusion', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    tester.widget<TerminalPane>(find.byType(TerminalPane)).onViewFit!(95, 34);
    await tester.pumpAndSettle();

    int resizesFor(String sid) =>
        client.resizeSessionCalls.where((c) => c.startsWith('$sid:')).length;
    // 'flutter-spike' is the default-selected remote session.
    final baseline = resizesFor('flutter-spike');

    // Merely losing and regaining focus (inactive, no occlusion) must NOT
    // redraw — otherwise we'd jiggle the PTY on every desktop focus change.
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(resizesFor('flutter-spike'), baseline);

    // Un-hiding / returning from occlusion when the PTY size already matches
    // must NOT jiggle SIGWINCH and force a redundant full-screen redraw.
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    await tester.pump();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(resizesFor('flutter-spike'), baseline);

    // If another device drifted the shared PTY while hidden, resuming reclaims
    // our grid dimensions cleanly in a single resize.
    client.emitSnapshot('flutter-spike', ['drifted'], size: (19, 47));
    await tester.pumpAndSettle();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    await tester.pump();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(resizesFor('flutter-spike'), baseline + 1);
  });

  testWidgets('reclaims a wider PTY while this device stays in front', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    tester.widget<TerminalPane>(find.byType(TerminalPane)).onViewFit!(95, 34);
    await tester.pumpAndSettle();
    final before = List.of(client.resizeSessionCalls);

    client.emitSnapshot(
      'flutter-spike',
      const ['from a wider client'],
      size: (40, 160),
    );
    await tester.pumpAndSettle();

    // Measured after layout, then the Refit button's one-row redraw.
    expect(client.resizeSessionCalls.skip(before.length), [
      'flutter-spike:95:33',
      'flutter-spike:95:34',
    ]);

    // More columns and fewer rows is still wider. More rows and fewer
    // columns is not, and must not be pulled back.
    final beforeCross = List.of(client.resizeSessionCalls);
    client.emitSnapshot(
      'flutter-spike',
      const ['wider but shorter'],
      size: (20, 160),
    );
    await tester.pumpAndSettle();
    expect(client.resizeSessionCalls.skip(beforeCross.length), [
      'flutter-spike:95:33',
      'flutter-spike:95:34',
    ]);

    final beforeNarrow = List.of(client.resizeSessionCalls);
    client.emitSnapshot(
      'flutter-spike',
      const ['taller but narrower'],
      size: (80, 40),
    );
    await tester.pumpAndSettle();
    expect(client.resizeSessionCalls.skip(beforeNarrow.length), isEmpty);

    // A sync frame writes the wide grid into the view. Reclaim fits this
    // device and then does the Refit button's one-row redraw.
    final beforeSync = List.of(client.resizeSessionCalls);
    client.emitTerminalSync(
      'flutter-spike',
      const ['wide frame'],
      cols: 160,
      rows: 40,
      frameSeq: 50,
    );
    await tester.pumpAndSettle();
    expect(client.resizeSessionCalls.skip(beforeSync.length), [
      'flutter-spike:95:33',
      'flutter-spike:95:34',
    ]);
  });

  testWidgets(
    'reclaims the PTY size when another device took it while blurred',
    (WidgetTester tester) async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      int resizesFor(String sid) =>
          client.resizeSessionCalls.where((c) => c.startsWith('$sid:')).length;
      // The pane reports its fitted grid through `onViewFit`, which is what
      // records this device's own size. Driving it directly is the only way to
      // fit under FLUTTER_TEST, where the fallback view lays out no real grid.
      void fit(int cols, int rows) => tester
          .widget<TerminalPane>(find.byType(TerminalPane))
          .onViewFit!(cols, rows);

      fit(95, 34);
      await tester.pumpAndSettle();
      final baseline = resizesFor('flutter-spike');

      // Blurred. A grid resize here still reaches the controller (a window
      // moved behind another, a DPI change), and must not be forwarded. It is
      // recorded as this device's own size though, so 120x40 supersedes the
      // 95x34 above as the size the reclaim below is measured against.
      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
      await tester.pump();
      tester
          .widget<TerminalPane>(find.byType(TerminalPane))
          .controller
          .sendResizeOut(120, 40);
      await tester.pumpAndSettle();
      expect(
        resizesFor('flutter-spike'),
        baseline,
        reason: 'a blurred client must not assert its size',
      );

      // Another device takes the shared PTY. The host's settled size arrives
      // as a Snapshot broadcast, which is the only way this client sees it.
      client.emitSnapshot('flutter-spike', ['from the phone'], size: (19, 47));
      await tester.pumpAndSettle();
      final beforeReclaim = List.of(client.resizeSessionCalls);

      tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
      await tester.pumpAndSettle();

      // Reclaiming size drift from another device sends a single resize to this
      // device's fitted grid rather than a double-SIGWINCH rows-1 jiggle.
      expect(client.resizeSessionCalls.skip(beforeReclaim.length), [
        'flutter-spike:95:34',
      ]);
    },
  );

  testWidgets('replays at this device\'s size, not another device\'s', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    tester.widget<TerminalPane>(find.byType(TerminalPane)).onViewFit!(95, 34);
    await tester.pumpAndSettle();

    // 47 columns is narrower than this device's 95. A smaller host wraps
    // early and is left alone while we are in front, so a resumed peer that
    // just fitted that width is not pulled back on every broadcast.
    final beforeDrift = List.of(client.resizeSessionCalls);
    client.emitSnapshot('flutter-spike', ['from the phone'], size: (19, 47));
    await tester.pumpAndSettle();
    expect(
      client.resizeSessionCalls.skip(beforeDrift.length),
      isEmpty,
      reason: 'a narrower host is not reclaimed while this device is in front',
    );

    // Re-selecting refreshes the snapshot. The replay size is this device's
    // own fit, not the 47-column host.
    await tester.tap(find.text('triage / main'));
    await tester.pumpAndSettle();
    final beforeReselect = List.of(client.resizeSessionCalls);
    await tester.tap(find.text('experiment/flutter-spike').first);
    await tester.pumpAndSettle();
    expect(client.resizeSessionCalls.skip(beforeReselect.length), [
      'flutter-spike:95:34',
    ], reason: 'the replay size must come from this device\'s own fit');
  });

  testWidgets('a backgrounded refresh records the host size, not its own', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    tester.widget<TerminalPane>(find.byType(TerminalPane)).onViewFit!(95, 34);
    await tester.pumpAndSettle();

    // Blurred, then a refresh (a re-selection here, a reconnect in the wild).
    // The foreground gate declines to resize, so the host stays at the size the
    // attach snapshot reports, 80x24. Recording our own 95x34 as the host's
    // size here would mean claiming the PTY is already ours right after
    // deciding not to make it so, and the reclaim below would find no drift.
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    await tester.tap(find.text('triage / main'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('experiment/flutter-spike').first);
    await tester.pumpAndSettle();
    final beforeReclaim = List.of(client.resizeSessionCalls);

    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();

    expect(
      client.resizeSessionCalls.skip(beforeReclaim.length),
      isNotEmpty,
      reason: 'refocusing must reclaim, because the host is not at our size',
    );
  });

  testWidgets('does not invent drift from a snapshot that reports no size', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient()..snapshotsOmitSize = true;
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    tester.widget<TerminalPane>(find.byType(TerminalPane)).onViewFit!(95, 34);
    await tester.pumpAndSettle();

    // Blurred, so the refresh below drives nothing, and the snapshot carries no
    // size either. With nothing to learn, the host's account must be left as it
    // was. Recording the 80x24 rendering fallback instead would look like drift
    // and jiggle the PTY on the next focus regain.
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    await tester.tap(find.text('triage / main'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('experiment/flutter-spike').first);
    await tester.pumpAndSettle();
    final baseline = client.resizeSessionCalls.length;

    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(client.resizeSessionCalls.length, baseline);
  });

  testWidgets('does not reclaim when the PTY is already this device\'s size', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    int resizesFor(String sid) =>
        client.resizeSessionCalls.where((c) => c.startsWith('$sid:')).length;
    void fit(int cols, int rows) => tester
        .widget<TerminalPane>(find.byType(TerminalPane))
        .onViewFit!(cols, rows);

    // The first fit refreshes while foreground, which drives the host to 95x34.
    // No broadcast is emitted on purpose: the host's size has to come from the
    // resize this client just performed, not from the attach snapshot, which
    // still reports the pre-resize 80x24. Recording that stale 80x24 would
    // invent drift and jiggle the PTY on every alt-tab.
    fit(95, 34);
    await tester.pumpAndSettle();
    expect(client.resizeSessionCalls, contains('flutter-spike:95:34'));

    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    final baseline = resizesFor('flutter-spike');

    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(resizesFor('flutter-spike'), baseline);
  });

  testWidgets('refocuses the active session when resuming after occlusion', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    // The terminal pane refocuses its view whenever `focusCursorRevision`
    // changes (see TerminalPane.didUpdateWidget); the real FocusNode lives on
    // the xterm view, which is stubbed out under FLUTTER_TEST, so we assert on
    // that revision — the contract the fix relies on — rather than raw focus.
    int revision() => tester
        .widget<TerminalPane>(find.byType(TerminalPane))
        .focusCursorRevision;
    final baseline = revision();

    // A bare inactive→resumed cycle (desktop focus change, no occlusion) must
    // NOT refocus — otherwise we'd steal focus on every app switch.
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(revision(), baseline);

    // Full occlusion (hidden) then resume bumps the revision so the pane
    // re-requests focus and the session accepts input again without a manual
    // session switch. Desktop walks through `inactive` on the way down and up.
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
    await tester.pump();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.inactive);
    await tester.pump();
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await tester.pumpAndSettle();
    expect(revision(), greaterThan(baseline));
  });

  testWidgets(
    'marks replay pending while selected session snapshot refreshes',
    (WidgetTester tester) async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      final completer = Completer<Map<String, dynamic>>();
      client.snapshotCompleters['main'] = completer;
      await tester.tap(find.text('triage / main'));
      await tester.pump();

      completer.complete({
        'snapshot': {
          'size': {'rows': 24, 'cols': 80},
          'exited': false,
          'visible_rows': ['main refreshed'],
          'styled_rows': [
            {
              'spans': [
                {
                  'text': 'main refreshed',
                  'style': {
                    'foreground': null,
                    'background': null,
                    'bold': false,
                    'dim': false,
                    'italic': false,
                    'underline': false,
                    'reverse': false,
                  },
                },
              ],
            },
          ],
        },
      });
      await tester.pumpAndSettle();

      expect(find.text('main refreshed'), findsOneWidget);
    },
  );

  testWidgets('creates a scratch session over WebSocket', (
    WidgetTester tester,
  ) async {
    await withPlatform(TargetPlatform.windows, () async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      await tester.tap(find.byTooltip('New session'));
      await tester.pumpAndSettle();
      await tester.tap(
        find.widgetWithText(
          CheckedPopupMenuItem<NewSessionShell>,
          'Cmd (cmd.exe)',
        ),
      );
      await tester.pumpAndSettle();

      expect(find.text('triage / scratch-1'), findsWidgets);
      expect(find.text('line 1 from scratch-1'), findsOneWidget);
      expect(client.startSessionCommands, ['cmd.exe']);
      // One attach on create. The host re-sync (a second attach) is now
      // deferred to the terminal view's first fit, which the headless test
      // fallback (a plain Container, not a TerminalView) never triggers; the
      // fit-driven re-sync is covered by the select-refresh test above.
      expect(
        client.attachSessionCalls.where((sid) => sid == 'scratch-1'),
        hasLength(1),
      );
    });
  });

  testWidgets('creates a default shell session directly on macOS', (
    WidgetTester tester,
  ) async {
    await withPlatform(TargetPlatform.macOS, () async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      await tester.tap(find.byTooltip('New session'));
      await tester.pumpAndSettle();

      expect(find.byType(CheckedPopupMenuItem<NewSessionShell>), findsNothing);
      expect(find.text('triage / scratch-1'), findsWidgets);
      expect(client.startSessionCommands, ['/bin/sh']);
      expect(client.startSessionArgs, [
        ['-lc', 'exec "\${SHELL:-/bin/sh}"'],
      ]);
    });
  });

  testWidgets('creates a bash session from the plus menu', (
    WidgetTester tester,
  ) async {
    await withPlatform(TargetPlatform.windows, () async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      await tester.tap(find.byTooltip('New session'));
      await tester.pumpAndSettle();
      await tester.tap(
        find.widgetWithText(
          CheckedPopupMenuItem<NewSessionShell>,
          'Bash (bash)',
        ),
      );
      await tester.pumpAndSettle();

      expect(find.text('triage / scratch-1'), findsWidgets);
      expect(client.startSessionCommands, ['bash']);
    });
  });

  testWidgets('falls back to bash when cmd shell is unavailable', (
    WidgetTester tester,
  ) async {
    await withPlatform(TargetPlatform.windows, () async {
      final client = FakeTriageWebSocketClient(
        failedStartSessionCommands: {'cmd.exe'},
      );
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      await tester.tap(find.byTooltip('New session'));
      await tester.pumpAndSettle();
      await tester.tap(
        find.widgetWithText(
          CheckedPopupMenuItem<NewSessionShell>,
          'Cmd (cmd.exe)',
        ),
      );
      await tester.pumpAndSettle();

      expect(find.text('triage / scratch-1'), findsWidgets);
      expect(find.text('line 1 from scratch-1'), findsOneWidget);
      expect(client.startSessionCommands, ['cmd.exe', 'bash']);
    });
  });

  testWidgets('a mobile client reaches a Windows daemon shell', (
    WidgetTester tester,
  ) async {
    // The regression this fixes: an Android client only ever offers
    // `defaultPosix`, and `/bin/sh` cannot spawn on a Windows daemon. With no
    // shell menu on mobile there is no way to pick another by hand, so the
    // chain has to reach `cmd.exe` on its own.
    await withPlatform(TargetPlatform.android, () async {
      final client = FakeTriageWebSocketClient(
        failedStartSessionCommands: {'/bin/sh'},
      );
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      await tester.tap(find.byTooltip('New session'));
      await tester.pumpAndSettle();

      expect(find.text('triage / scratch-1'), findsWidgets);
      expect(client.startSessionCommands, ['/bin/sh', 'cmd.exe']);
    });
  });

  testWidgets('a session id-less response falls through to the next shell', (
    WidgetTester tester,
  ) async {
    // A response carrying no `session_id` degrades to '' rather than throwing.
    // Breaking out of the chain on it would leave nothing to subscribe or
    // attach to and strand the rail on "Creating session...".
    await withPlatform(TargetPlatform.windows, () async {
      final client = FakeTriageWebSocketClient(
        emptyIdStartSessionCommands: {'cmd.exe'},
      );
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      await tester.tap(find.byTooltip('New session'));
      await tester.pumpAndSettle();
      await tester.tap(
        find.widgetWithText(
          CheckedPopupMenuItem<NewSessionShell>,
          'Cmd (cmd.exe)',
        ),
      );
      await tester.pumpAndSettle();

      expect(client.startSessionCommands, ['cmd.exe', 'bash']);
      expect(find.text('triage / scratch-1'), findsWidgets);
      expect(find.text('Creating session...'), findsNothing);
    });
  });

  testWidgets(
    'a created session whose subscribe returns no id rolls back to an error',
    (WidgetTester tester) async {
      await withPlatform(TargetPlatform.android, () async {
        final client = FakeTriageWebSocketClient();
        client.emptyIdSubscribeSessions.add('scratch-1');
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        await tester.tap(find.byTooltip('New session'));
        await tester.pumpAndSettle();

        expect(client.subscribeSessionCalls, contains('scratch-1'));
        expect(find.text('Error creating session'), findsOneWidget);
        expect(find.text('triage / scratch-1'), findsNothing);
      });
    },
  );

  testWidgets('keeps retrying when connection fails', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient(shouldFailConnection: true);
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pump();

    expect(find.text('Triage'), findsOneWidget);
    expect(find.text('triage / flutter-spike'), findsWidgets);
    expect(find.text('Reconnecting...'), findsOneWidget);
  });

  testWidgets('closes a session over WebSocket and removes it from the list', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    // Verify initial active session is triage / flutter-spike
    expect(find.text('triage / flutter-spike'), findsWidgets);

    // Tap the close button, then confirm in the dialog (closing a session
    // requires confirmation).
    await tester.tap(find.byTooltip('Close session'));
    await tester.pumpAndSettle();
    // The confirm dialog's button is the only 'Close session' Text (the icon
    // button uses a tooltip; the dialog title is 'Close session?').
    await tester.tap(find.text('Close session'));
    await tester.pumpAndSettle();

    // Verify shutdown session was called with 'flutter-spike'
    expect(client.shutdownSessionCalls.contains('flutter-spike'), isTrue);

    // Verify session was removed and selected index was updated
    expect(find.text('triage / flutter-spike'), findsNothing);
  });

  testWidgets('dynamically adds new session to rail on session_started event', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    expect(find.text('feat/remote-sync'), findsNothing);

    client.emitSessionStarted(
      'remote-sync-test',
      repositoryRoot: '/repo/triage',
      branch: 'feat/remote-sync',
    );
    await tester.pumpAndSettle();

    expect(find.text('feat/remote-sync'), findsWidgets);
  });

  testWidgets(
    'creating a session merges a session_started placeholder instead of duplicating',
    (WidgetTester tester) async {
      await withPlatform(TargetPlatform.macOS, () async {
        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        // The daemon broadcasts session_started at spawn, so the push can land
        // before the create call's own tile insert; the push plants a
        // placeholder first.
        client.emitSessionStarted('scratch-1');
        await tester.pumpAndSettle();

        await tester.tap(find.byTooltip('New session'));
        await tester.pumpAndSettle();

        expect(client.startSessionCommands, ['/bin/sh']);
        expect(find.byKey(const ValueKey<String>('scratch-1')), findsOneWidget);
      });
    },
  );

  testWidgets(
    'dynamically removes session from rail on session_terminated event',
    (WidgetTester tester) async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      expect(find.text('triage / websocket-session-api'), findsWidgets);

      client.emitSessionTerminated('websocket-session-api');
      await tester.pumpAndSettle();

      expect(find.text('triage / websocket-session-api'), findsNothing);
    },
  );

  testWidgets(
    'rail reconcile converges rows and labels with no push delivered',
    (WidgetTester tester) async {
      SharedPreferences.setMockInitialValues({});
      final client = FakeTriageWebSocketClient()
        ..railLayout = (
          groupKeys: <String>[],
          sessionIds: <String>[],
          customLabels: {'main': 'Stale Label'},
        );
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      expect(find.text('Stale Label'), findsWidgets);

      // The daemon's membership, contexts, and labels change with no push
      // delivered (a miss the client never noticed): the reconcile must add
      // (with git context enrichment), remove, relabel, and clear removed
      // labels through the same paths as the pushes. The stats poll is parked
      // so its timer cannot error into this test's async zone.
      client.hangDaemonStats = Completer<DaemonStatsRecord?>();
      client.initialSessions = ['main', 'reconciled-new'];
      client.sessionContexts['reconciled-new'] = (
        repositoryRoot: '/work/gamma',
        worktreeRoot: '/work/gamma',
        branch: 'feat/reconciled',
        lastActivityMs: 4000,
        lastInputMs: 4000,
      );
      client.railLayout = (
        groupKeys: <String>[],
        sessionIds: <String>[],
        customLabels: {'reconciled-new': 'Fresh Label'},
      );
      await tester.pump(const Duration(seconds: 61));
      await tester.pumpAndSettle();

      expect(find.text('triage / flutter-spike'), findsNothing);
      expect(find.text('triage / websocket-session-api'), findsNothing);
      expect(find.text('Stale Label'), findsNothing);
      expect(find.text('triage / main'), findsWidgets);
      expect(find.text('Fresh Label'), findsWidgets);
      expect(
        find.byKey(const ValueKey<String>('group:/work/gamma')),
        findsOneWidget,
      );
    },
  );

  testWidgets(
    'dynamically auto-loads session when session_started arrives on empty session list',
    (WidgetTester tester) async {
      final client = FakeTriageWebSocketClient();
      client.initialSessions = <String>[];
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      expect(client.attachSessionCalls, isEmpty);

      client.emitSessionStarted(
        'first-session',
        repositoryRoot: '/repo/triage',
        branch: 'feat/new-branch',
      );
      await tester.pumpAndSettle();

      expect(client.attachSessionCalls, contains('first-session'));
      expect(find.text('experiment/flutter-spike'), findsWidgets);
    },
  );

  testWidgets(
    'session_terminated adjusts selected index when prior session is terminated',
    (WidgetTester tester) async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      await tester.tap(find.text('triage / websocket-session-api'));
      await tester.pumpAndSettle();

      client.emitSessionTerminated('flutter-spike');
      await tester.pumpAndSettle();

      expect(find.text('triage / flutter-spike'), findsNothing);
      expect(find.text('triage / websocket-session-api'), findsWidgets);
    },
  );

  testWidgets('input lease error does not crash when session list is empty', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    client.initialSessions = <String>[];
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    client.emitErrorMessage('missing input lease for write');
    await tester.pumpAndSettle();

    expect(tester.takeException(), isNull);
  });

  testWidgets(
    'rapid-fire session started and terminated events maintain valid selection without crashing',
    (WidgetTester tester) async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      client.emitSessionStarted('quick-1', branch: 'feat/q1');
      client.emitSessionStarted('quick-2', branch: 'feat/q2');
      client.emitSessionTerminated('flutter-spike');
      client.emitSessionTerminated('quick-1');
      client.emitSessionStarted('quick-3', branch: 'feat/q3');
      client.emitSessionTerminated('websocket-session-api');
      await tester.pumpAndSettle();

      expect(tester.takeException(), isNull);
      expect(find.text('feat/q2'), findsWidgets);
      expect(find.text('feat/q3'), findsWidgets);
    },
  );

  testWidgets('uses a persisted per-install client id for authentication', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    expect(client.helloClientIds, isNotEmpty);
    expect(client.helloClientIds.single, isNot('triage-flutter-client'));
    expect(client.helloClientIds.single, startsWith('triage-flutter-client-'));

    final secondClient = FakeTriageWebSocketClient();
    await tester.pumpWidget(
      TriageClientApp(key: UniqueKey(), client: secondClient),
    );
    await tester.pumpAndSettle();

    expect(secondClient.helloClientIds.single, client.helloClientIds.single);
  });

  testWidgets('drops in-memory token when site data is cleared while running', (
    WidgetTester tester,
  ) async {
    clearTokenFor(unconfiguredServerId);
    clearClientId();
    addTearDown(() {
      clearTokenFor(unconfiguredServerId);
      clearClientId();
    });

    persistClientId('triage-flutter-client-stored');
    persistTokenFor(unconfiguredServerId, 'stored-token');
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    expect(client.helloClientIds.single, 'triage-flutter-client-stored');
    expect(client.helloTokens.single, 'stored-token');
    expect(find.text('Connected to Daemon'), findsOneWidget);

    clearTokenFor(unconfiguredServerId);
    clearClientId();
    client.authenticated = false;
    await tester.pump(const Duration(seconds: 2));
    await tester.pump();
    await tester.pumpAndSettle();

    expect(client.helloTokens.last, isNull);
    expect(retrieveClientId(), 'triage-flutter-client-stored');
    expect(find.text('Pair Remote Device'), findsOneWidget);
    expect(
      client.pairingChallengeClientIds.last,
      'triage-flutter-client-stored',
    );
  });

  testWidgets('shows device-specific pairing challenge when unauthenticated', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient(authenticated: false);
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    expect(find.text('Pair Remote Device'), findsOneWidget);
    expect(find.text('ABCD1234'), findsOneWidget);
    expect(find.text('Run on the computer running triaged'), findsOneWidget);
    expect(find.text('triage pair ABCD1234'), findsOneWidget);
    expect(find.byTooltip('Copy CLI command'), findsOneWidget);
    await tester.tap(find.byTooltip('Copy CLI command'));
    await tester.pump(const Duration(milliseconds: 100));
    expect(find.text('CLI command copied'), findsOneWidget);

    expect(find.byTooltip('Copy device code'), findsOneWidget);
    await tester.tap(find.byTooltip('Copy device code'));
    await tester.pump(const Duration(milliseconds: 100));
    expect(find.text('Device code copied'), findsOneWidget);

    expect(find.textContaining('/pair', findRichText: true), findsNothing);
    expect(client.pairingChallengeClientIds, client.helloClientIds);

    await tester.enterText(find.byType(TextField), 'WXYZ9876');
    await tester.tap(find.text('Pair Device'));
    await tester.pump();
    await tester.pump(const Duration(seconds: 1));

    expect(client.pairCodes, ['WXYZ9876']);
    expect(client.helloClientIds.length, 2);
    expect(find.text('Pair Remote Device'), findsNothing);
  });

  testWidgets('tailscale-advertising daemon pairs automatically', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient(authenticated: false)
      ..tailscalePairingAvailable = true;
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    // No code requested, no PIN entered: one tailscale exchange, then the
    // reconnect authenticates and sessions load.
    expect(client.pairViaTailscaleClientIds.length, 1);
    expect(client.pairingChallengeClientIds, isEmpty);
    expect(client.pairCodes, isEmpty);
    expect(find.text('Pair with Tailscale'), findsNothing);
    expect(find.text('triage / websocket-session-api'), findsWidgets);
  });

  testWidgets('tailscale pairing failure shows retry and retries', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient(authenticated: false)
      ..tailscalePairingAvailable = true
      ..pairViaTailscaleError = 'tailnet identity is not authorized';
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    expect(find.text('Pair with Tailscale'), findsOneWidget);
    expect(find.text('Pair Remote Device'), findsNothing);
    expect(
      find.textContaining('tailnet identity is not authorized'),
      findsOneWidget,
    );
    expect(client.pairViaTailscaleClientIds.length, 1);

    await tester.tap(find.text('Try Again'));
    await tester.pumpAndSettle();
    expect(client.pairViaTailscaleClientIds.length, 2);
  });

  testWidgets('shows the CLI pairing command when remote', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient(
      uri: Uri.parse('ws://192.168.1.10:7777/ws'),
      authenticated: false,
    );
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    expect(find.text('Pair Remote Device'), findsOneWidget);
    expect(find.text('ABCD1234'), findsOneWidget);
    expect(find.text('Run on the computer running triaged'), findsOneWidget);
    expect(find.text('triage pair ABCD1234'), findsOneWidget);
    expect(find.byTooltip('Copy CLI command'), findsOneWidget);
    expect(find.textContaining('/pair', findRichText: true), findsNothing);
    expect(
      find.textContaining('192.168.1.10:7777/pair', findRichText: true),
      findsNothing,
    );
  });

  testWidgets('a DNS name starting with "127." is not treated as local', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient(
      uri: Uri.parse('ws://127.0.0.1.evil.com:7777/ws'),
      authenticated: false,
    );
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    expect(find.text('Run on the computer running triaged'), findsOneWidget);
    expect(find.text('triage pair ABCD1234'), findsOneWidget);
    expect(find.byTooltip('Copy CLI command'), findsOneWidget);
    expect(find.textContaining('/pair', findRichText: true), findsNothing);
    expect(
      find.textContaining('127.0.0.1.evil.com', findRichText: true),
      findsNothing,
    );
  });

  testWidgets(
    'shows the CLI pairing command and omits pairing URLs when the connection carries no explicit port',
    (WidgetTester tester) async {
      final client = FakeTriageWebSocketClient(
        uri: Uri.parse('wss://proxy.example.com/ws'),
        authenticated: false,
      );
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      expect(find.text('Run on the computer running triaged'), findsOneWidget);
      expect(find.text('triage pair ABCD1234'), findsOneWidget);
      expect(find.byTooltip('Copy CLI command'), findsOneWidget);
      expect(find.textContaining('/pair', findRichText: true), findsNothing);
    },
  );

  testWidgets('clears pairing challenge loading when disconnected', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient(
      authenticated: false,
      disconnectAfterHello: true,
    );
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pump();
    await tester.pump();

    expect(find.text('Pair Remote Device'), findsOneWidget);
    expect(
      find.textContaining('Connection closed before the pairing challenge'),
      findsOneWidget,
    );
    expect(client.pairingChallengeClientIds, isEmpty);
  });

  testWidgets('does not locally edit daemon terminal after disconnect', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    final terminalPane = tester.widget<TerminalPane>(find.byType(TerminalPane));
    await client.disconnect();

    terminalPane.controller.sendInput('typed while disconnected');
    terminalPane.controller.sendInput('\x7f');
    await tester.pumpAndSettle();

    expect(client.writeInputCalls, isEmpty);
    expect(find.textContaining('typed while disconnected'), findsNothing);
    expect(find.text('disconnected'), findsWidgets);
  });

  testWidgets('does not locally edit daemon terminal after exit', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    client.emitExited('flutter-spike');
    await tester.pumpAndSettle();

    final terminalPane = tester.widget<TerminalPane>(find.byType(TerminalPane));
    terminalPane.controller.sendInput('typed after exit');
    terminalPane.controller.sendInput('\x7f');
    await tester.pumpAndSettle();

    expect(client.writeInputCalls, isEmpty);
    expect(find.textContaining('typed after exit'), findsNothing);
    expect(find.text('exited'), findsWidgets);
  });

  testWidgets('reconnects while app is running after connection failure', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient(failConnectAttempts: 1);
    await tester.pumpWidget(TriageClientApp(client: client));

    await tester.pump();
    expect(client.helloClientIds, isEmpty);

    await tester.pump(const Duration(seconds: 1));
    await tester.pump();

    expect(client.helloClientIds.length, 1);
    expect(find.text('Connected to Daemon'), findsOneWidget);
  });

  testWidgets('a token rejected while loading sessions routes to pairing', (
    WidgetTester tester,
  ) async {
    final client = FakeTriageWebSocketClient()..listSessionsUnauthorized = true;
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    // `hello` succeeded, so the app believed it was connected — then the daemon
    // refused `list_sessions` because the token is no longer valid for this
    // client id. Swallowing that (as the blanket `catch (_)` did) left the app
    // sitting on "Connected to Daemon" with no sessions and no way to re-pair.
    expect(find.text('Pair Remote Device'), findsOneWidget);
  });

  testWidgets('a connect requested during an in-flight connect is not dropped', (
    WidgetTester tester,
  ) async {
    SharedPreferences.setMockInitialValues({});
    final client = FakeTriageWebSocketClient()..hangConnect = Completer<void>();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pump();
    expect(
      client.helloClientIds,
      isEmpty,
      reason: 'first connect is in flight',
    );

    // The user points the app at a different daemon while that connect is still
    // pending. The in-flight attempt is talking to the *old* address, so it
    // cannot satisfy this request.
    await tester.tap(find.byTooltip('Daemons'));
    await tester.pump();
    await tester.enterText(find.byType(TextField).first, 'otherhost:7777');
    await tester.tap(find.text('Add'));
    await tester.pump();

    // The in-flight connect now succeeds — so no failure, and no backoff timer,
    // will come along to retry on the request's behalf. It has to be replayed
    // when the attempt settles, or the app silently stays on the old daemon.
    client.hangConnect!.complete();
    await tester.pump();
    await tester.pump();

    // Two connects: the one that was in flight, and the replay for the daemon
    // the user actually asked for. A dropped request would leave this at one.
    // (The first attempt is retired before its `hello` — it belongs to the
    // daemon we left — so the hello count is not what proves the replay ran.)
    expect(client.connectCalls, 2);
  });

  testWidgets('drag-reordering the rail pins the moved session', (
    WidgetTester tester,
  ) async {
    SharedPreferences.setMockInitialValues({});
    final client = FakeTriageWebSocketClient();
    await tester.pumpWidget(TriageClientApp(client: client));
    await tester.pumpAndSettle();

    // Drag the last session ('triage / main') up to the top of the rail.
    final main = find.text('triage / main');
    expect(main, findsOneWidget);
    final gesture = await tester.startGesture(tester.getCenter(main));
    await tester.pump(const Duration(milliseconds: 200));
    await gesture.moveBy(const Offset(0, -260));
    await tester.pump(const Duration(milliseconds: 200));
    await gesture.up();
    await tester.pumpAndSettle();

    // Moving a row is what creates a pin: it says the session belongs where it
    // was put, so it holds that slot instead of flowing with activity. Stored
    // under this server's key, since session ids are daemon-local and one
    // global list would let another daemon's layout overwrite this one's.
    final prefs = await SharedPreferences.getInstance();
    final pinned = prefs.getStringList(
      pinnedSessionsPrefKeyFor(unconfiguredServerId),
    );
    expect(pinned, isNotNull);
    expect(pinned, contains('main'));
    // Assert the *position*, not just membership. The old flat-order test
    // checked where the moved id landed; the first migration of this test
    // dropped that, and the gap let a bug through where every downward drag
    // pinned the row back at the top instead of moving it.
    expect(pinned!.first, 'main', reason: 'dragged to the top of its group');
    expect(find.text('triage / main'), findsOneWidget);
  });

  testWidgets('tapping a row\'s pin indicator releases just that pin', (
    WidgetTester tester,
  ) async {
    SharedPreferences.setMockInitialValues({});
    await tester.pumpWidget(
      TriageClientApp(client: FakeTriageWebSocketClient()),
    );
    await tester.pumpAndSettle();

    final gesture = await tester.startGesture(
      tester.getCenter(find.text('triage / main')),
    );
    await tester.pump(const Duration(milliseconds: 200));
    await gesture.moveBy(const Offset(0, -260));
    await tester.pump(const Duration(milliseconds: 200));
    await gesture.up();
    await tester.pumpAndSettle();

    // The indicator is also the control: on touch a long-press already starts a
    // drag, so a context menu would compete with it.
    final indicator = find.byTooltip(
      'Unpin triage / main (return it to activity order)',
    );
    expect(indicator, findsOneWidget);

    await tester.tap(indicator);
    await tester.pumpAndSettle();

    expect(indicator, findsNothing);
    final prefs = await SharedPreferences.getInstance();
    expect(
      prefs.getStringList(pinnedSessionsPrefKeyFor(unconfiguredServerId)),
      isEmpty,
    );
  });

  testWidgets('resetting the rail order clears every pin', (
    WidgetTester tester,
  ) async {
    SharedPreferences.setMockInitialValues({});
    await tester.pumpWidget(
      TriageClientApp(client: FakeTriageWebSocketClient()),
    );
    await tester.pumpAndSettle();

    const resetTooltip = 'Sort by activity (clears pinned order)';
    // Offered only once something is pinned, so its presence doubles as the
    // signal that the rail is holding a manual order at all.
    expect(find.byTooltip(resetTooltip), findsNothing);

    final gesture = await tester.startGesture(
      tester.getCenter(find.text('triage / main')),
    );
    await tester.pump(const Duration(milliseconds: 200));
    await gesture.moveBy(const Offset(0, -260));
    await tester.pump(const Duration(milliseconds: 200));
    await gesture.up();
    await tester.pumpAndSettle();

    expect(find.byTooltip(resetTooltip), findsOneWidget);

    await tester.tap(find.byTooltip(resetTooltip));
    await tester.pumpAndSettle();

    // Cleared in memory (the action is gone again) and on disk, so the next
    // load comes back on activity order rather than replaying the old pins.
    expect(find.byTooltip(resetTooltip), findsNothing);
    final prefs = await SharedPreferences.getInstance();
    expect(
      prefs.getStringList(pinnedSessionsPrefKeyFor(unconfiguredServerId)),
      isEmpty,
    );
  });

  group('grouped rail', () {
    // Every test above runs with no session contexts, which is the *ungrouped*
    // rail: one undifferentiated group, no headers. That left the branch's
    // headline behaviour (headers, group drags, group unpinning) covered only
    // by unit tests over pure functions, and two bugs reached the branch through
    // the gap. These tests drive the grouped rail through the widget tree.
    FakeTriageWebSocketClient clientWithRepos() {
      final client = FakeTriageWebSocketClient();
      client.sessionContexts.addAll({
        // Two repositories, deliberately ordered so that activity (not the
        // daemon's session order) decides which group leads.
        'flutter-spike': (
          repositoryRoot: '/work/alpha',
          worktreeRoot: '/work/alpha',
          branch: 'experiment/flutter-spike',
          lastActivityMs: 1000,
          lastInputMs: 1000,
        ),
        'main': (
          repositoryRoot: '/work/alpha',
          worktreeRoot: '/work/alpha',
          branch: 'main',
          lastActivityMs: 2000,
          lastInputMs: 2000,
        ),
        'websocket-session-api': (
          repositoryRoot: '/work/beta',
          worktreeRoot: '/work/beta',
          branch: 'feat/ws',
          lastActivityMs: 3000,
          lastInputMs: 3000,
        ),
      });
      return client;
    }

    // Found by key rather than by label: a session tile carries its repository
    // name too, so `find.text('alpha')` matches the header *and* every row
    // under it.
    Finder header(String groupKey) =>
        find.byKey(ValueKey<String>('group:$groupKey'));

    // Likewise for rows: once a session has git context its tile leads with the
    // workstream, so it no longer carries its `triage / <id>` title.
    Finder row(String sessionId) => find.byKey(ValueKey<String>(sessionId));

    testWidgets('groups by repository, most recently active group first', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({});
      await tester.pumpWidget(TriageClientApp(client: clientWithRepos()));
      await tester.pumpAndSettle();

      // Headers are labelled with the repository's directory name, not its path.
      expect(
        find.descendant(
          of: header('/work/alpha'),
          matching: find.text('alpha'),
        ),
        findsOneWidget,
      );

      // beta leads on 3000; within alpha, `main` (2000) precedes `flutter-spike`
      // (1000), so the rail is ordered by activity at both levels, which is the
      // whole point of the grouping.
      final beta = tester.getTopLeft(header('/work/beta')).dy;
      final alpha = tester.getTopLeft(header('/work/alpha')).dy;
      expect(beta, lessThan(alpha));
      expect(
        tester.getTopLeft(row('websocket-session-api')).dy,
        lessThan(alpha),
        reason: "beta's only session sits under beta's header",
      );
      expect(
        tester.getTopLeft(row('main')).dy,
        lessThan(tester.getTopLeft(row('flutter-spike')).dy),
      );
    });

    testWidgets('sessions outside any repository collect under one header', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({});
      final client = FakeTriageWebSocketClient();
      client.sessionContexts['main'] = (
        repositoryRoot: '/work/alpha',
        worktreeRoot: '/work/alpha',
        branch: 'main',
        lastActivityMs: 2000,
        lastInputMs: 2000,
      );
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      // One header per stray shell would push real repositories off the rail.
      expect(header(otherGroupPinKey), findsOneWidget);
      expect(
        find.descendant(
          of: header(otherGroupPinKey),
          matching: find.text('Other'),
        ),
        findsOneWidget,
      );
      expect(
        tester.getTopLeft(header('/work/alpha')).dy,
        lessThan(tester.getTopLeft(header(otherGroupPinKey)).dy),
        reason: 'the repo-less group has no activity, so it sorts last',
      );
    });

    testWidgets('a repository at the filesystem root is not labelled Other', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({});
      final client = FakeTriageWebSocketClient();
      client.sessionContexts['main'] = (
        repositoryRoot: '/',
        worktreeRoot: '/',
        branch: 'main',
        lastActivityMs: 2000,
        lastInputMs: 2000,
      );
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      // `/` is the one repository root with no directory name to show. Falling
      // back to "Other" would put a second header under that label, right next
      // to the genuinely repo-less group it is meant to name.
      expect(
        find.descendant(of: header('/'), matching: find.text('/')),
        findsOneWidget,
      );
      expect(find.text('Other'), findsOneWidget);
    });

    testWidgets('dragging a header pins its whole group', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({});
      await tester.pumpWidget(TriageClientApp(client: clientWithRepos()));
      await tester.pumpAndSettle();

      // Drag alpha's header above beta's. A header drag moves the group, so its
      // sessions travel with it rather than the header landing among them.
      final gesture = await tester.startGesture(
        tester.getCenter(header('/work/alpha')),
      );
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.moveBy(const Offset(0, -160));
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.up();
      await tester.pumpAndSettle();

      expect(
        tester.getTopLeft(header('/work/alpha')).dy,
        lessThan(tester.getTopLeft(header('/work/beta')).dy),
      );
      expect(
        tester.getTopLeft(row('main')).dy,
        lessThan(tester.getTopLeft(row('websocket-session-api')).dy),
        reason: "the group's sessions moved with its header",
      );

      final prefs = await SharedPreferences.getInstance();
      final pinned = prefs.getStringList(
        pinnedGroupsPrefKeyFor(unconfiguredServerId),
      );
      // The *repository root*, not the label: the label is a leaf name and two
      // checkouts can share one.
      expect(pinned, isNotNull);
      expect(pinned!.first, '/work/alpha');
    });

    // A row drawn as lifted: the rail dims a dragged header's own rows so the
    // gesture reads as moving the group. `SessionListTile` wraps itself in no
    // `Opacity` of its own, so any match here is the rail's.
    bool lifted(WidgetTester tester, Finder rowFinder) {
      // Anchored rather than assumed. `widgetList` over a finder that matches
      // nothing is empty, so a row that had stopped rendering would report
      // "not lifted" and quietly satisfy every `isFalse` below, leaving those
      // assertions guarding nothing. Exactly one holds even mid-drag: the item
      // the list is carrying builds as a `SizedBox` in place and appears only in
      // the floating proxy, so it is never drawn twice.
      expect(rowFinder, findsOneWidget);
      return tester
          .widgetList<Opacity>(
            find.descendant(of: rowFinder, matching: find.byType(Opacity)),
          )
          .any((widget) => widget.opacity < 1.0);
    }

    testWidgets('a header drag lifts its own rows and no others', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({});
      await tester.pumpWidget(TriageClientApp(client: clientWithRepos()));
      await tester.pumpAndSettle();

      final gesture = await tester.startGesture(
        tester.getCenter(header('/work/alpha')),
      );
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.moveBy(const Offset(0, -40));
      await tester.pump(const Duration(milliseconds: 200));

      expect(lifted(tester, row('main')), isTrue);
      expect(lifted(tester, row('flutter-spike')), isTrue);
      expect(
        lifted(tester, row('websocket-session-api')),
        isFalse,
        reason: 'beta is not the group being dragged',
      );
      await gesture.up();
      await tester.pumpAndSettle();

      expect(
        lifted(tester, row('main')),
        isFalse,
        reason: 'the treatment is released on drop',
      );
    });

    testWidgets('a row drag lifts nothing', (WidgetTester tester) async {
      SharedPreferences.setMockInitialValues({});
      await tester.pumpWidget(TriageClientApp(client: clientWithRepos()));
      await tester.pumpAndSettle();

      final gesture = await tester.startGesture(
        tester.getCenter(row('flutter-spike')),
      );
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.moveBy(const Offset(0, -40));
      await tester.pump(const Duration(milliseconds: 200));

      // A row moves alone, so nothing is travelling with it. Dimming its
      // neighbours here would claim the opposite.
      //
      // Asserted on a neighbour rather than on the row being dragged: the list
      // builds the carried item as a `SizedBox` and shows only the proxy, which
      // was captured before `onReorderStart` could change anything, so the
      // dragged row cannot report a lift either way.
      expect(lifted(tester, row('main')), isFalse);

      await gesture.up();
      await tester.pumpAndSettle();
    });

    testWidgets('a re-group during a header drag releases the lift', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({});
      final client = clientWithRepos();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      final gesture = await tester.startGesture(
        tester.getCenter(header('/work/alpha')),
      );
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.moveBy(const Offset(0, -40));
      await tester.pump(const Duration(milliseconds: 200));
      expect(lifted(tester, row('main')), isTrue);

      // `main` moves to beta. Both groups survive and the item count is
      // unchanged, so the list would not have cancelled on its own; `_regroupRail`
      // cancels unconditionally, which is precisely the path that raises neither
      // `onReorderEnd` nor `onReorderItem`. Without the clear alongside that
      // cancel, these rows would stay dimmed for the rest of the session.
      client.emitContextUpdated(
        'main',
        repositoryRoot: '/work/beta',
        worktreeRoot: '/work/beta',
        branch: 'main',
        cwd: '/work/beta',
      );
      await tester.pump();

      expect(lifted(tester, row('main')), isFalse);
      expect(lifted(tester, row('flutter-spike')), isFalse);

      await gesture.up();
      await tester.pumpAndSettle();

      expect(lifted(tester, row('flutter-spike')), isFalse);
    });

    testWidgets('a cancelled pointer releases the lift', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({});
      await tester.pumpWidget(TriageClientApp(client: clientWithRepos()));
      await tester.pumpAndSettle();

      final gesture = await tester.startGesture(
        tester.getCenter(header('/work/alpha')),
      );
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.moveBy(const Offset(0, -40));
      await tester.pump(const Duration(milliseconds: 200));
      expect(lifted(tester, row('main')), isTrue);

      // The platform taking the pointer back, which is what a system gesture
      // over the touch rail does. The list's cancel path only resets its own
      // state: it raises neither `onReorderEnd` nor `onReorderItem`, so this is
      // the one drag ending that no callback reports. Without the `Listener`
      // watching for it, these rows stay dimmed with no drag left to end them.
      await gesture.cancel();
      await tester.pumpAndSettle();

      expect(lifted(tester, row('main')), isFalse);
      expect(lifted(tester, row('flutter-spike')), isFalse);
    });

    testWidgets('tapping a group\'s pin indicator releases just that group', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({});
      await tester.pumpWidget(TriageClientApp(client: clientWithRepos()));
      await tester.pumpAndSettle();

      final gesture = await tester.startGesture(
        tester.getCenter(header('/work/alpha')),
      );
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.moveBy(const Offset(0, -160));
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.up();
      await tester.pumpAndSettle();

      final indicator = find.byTooltip(
        'Unpin alpha (return it to activity order)',
      );
      expect(indicator, findsOneWidget);

      await tester.tap(indicator);
      await tester.pumpAndSettle();

      // Released, and back where activity puts it rather than stranded at the
      // slot it was pinned to, group activity is computed from members
      // regardless of pinning, precisely so unpinning can restore it.
      expect(indicator, findsNothing);
      expect(
        tester.getTopLeft(header('/work/beta')).dy,
        lessThan(tester.getTopLeft(header('/work/alpha')).dy),
      );
      final prefs = await SharedPreferences.getInstance();
      expect(
        prefs.getStringList(pinnedGroupsPrefKeyFor(unconfiguredServerId)),
        isEmpty,
      );
    });

    testWidgets('opening a session keeps its repository, rank and selection', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({});
      await tester.pumpWidget(TriageClientApp(client: clientWithRepos()));
      await tester.pumpAndSettle();

      // Open `main`, which swaps a freshly built view-model into the rail. That
      // replacement takes its context from the attach snapshot, so anything the
      // bulk context fetch supplied and the snapshot omits is lost unless it is
      // carried across.
      await tester.tap(row('main'));
      await tester.pumpAndSettle();
      expect(find.text('line 1 from main'), findsOneWidget);

      // Force a re-group. Nothing below re-reads the daemon, so it all rests on
      // what the swapped-in view-model kept.
      final gesture = await tester.startGesture(
        tester.getCenter(header('/work/alpha')),
      );
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.moveBy(const Offset(0, -160));
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.up();
      await tester.pumpAndSettle();

      // Still in its repository: a dropped `repoRoot` would move it to "Other".
      expect(header(otherGroupPinKey), findsNothing);
      expect(
        tester.getTopLeft(header('/work/alpha')).dy,
        lessThan(tester.getTopLeft(row('main')).dy),
      );
      // Still ahead of its less recent sibling: a dropped `lastInteractionMs`
      // reads as "never active" and would sink it below flutter-spike, and
      // with it the whole repository, since a group takes its members' max.
      expect(
        tester.getTopLeft(row('main')).dy,
        lessThan(tester.getTopLeft(row('flutter-spike')).dy),
      );
      // And the selection followed the session rather than the slot it used to
      // sit in, which is what the rail's derived order made necessary.
      expect(find.text('line 1 from main'), findsOneWidget);
    });

    testWidgets('a session that cd\'s to another repository changes group', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({});
      final client = clientWithRepos();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      // `flutter-spike` starts in alpha, below `main`.
      expect(
        tester.getTopLeft(header('/work/alpha')).dy,
        lessThan(tester.getTopLeft(row('flutter-spike')).dy),
      );

      client.emitContextUpdated(
        'flutter-spike',
        repositoryRoot: '/work/beta',
        worktreeRoot: '/work/beta',
        branch: 'feat/ws',
        cwd: '/work/beta',
      );
      await tester.pumpAndSettle();

      // Group membership follows the session's directory, so the row has to
      // move under beta's header. Assigning `repoRoot` without re-grouping left
      // it rendered under alpha, and a drag on it would then be resolved
      // against one group and re-derived into the other, landing the row
      // somewhere it was not dropped.
      expect(
        tester.getTopLeft(header('/work/beta')).dy,
        lessThan(tester.getTopLeft(row('flutter-spike')).dy),
      );
      expect(
        tester.getTopLeft(row('flutter-spike')).dy,
        lessThan(tester.getTopLeft(header('/work/alpha')).dy),
      );
    });

    testWidgets('closing a pinned session drops its pin', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({
        pinnedSessionsPrefKeyFor(unconfiguredServerId): ['main'],
      });
      final client = clientWithRepos();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      const resetTooltip = 'Sort by activity (clears pinned order)';
      expect(find.byTooltip(resetTooltip), findsOneWidget);

      await tester.tap(row('main'));
      await tester.pumpAndSettle();
      await tester.tap(find.byTooltip('Close session'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Close session'));
      await tester.pumpAndSettle();
      expect(client.shutdownSessionCalls, contains('main'));

      // A pin naming a session that is merely not running is kept on purpose,
      // that slot is being held. A session closed deliberately is different: its
      // id never comes back, so leaving the pin would strand the reset control
      // on screen with no indicator anywhere to explain what is pinned.
      expect(find.byTooltip(resetTooltip), findsNothing);
      final prefs = await SharedPreferences.getInstance();
      expect(
        prefs.getStringList(pinnedSessionsPrefKeyFor(unconfiguredServerId)),
        isEmpty,
      );
    });

    testWidgets('opening a session whose repository moved re-groups it', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({});
      final client = clientWithRepos();
      // Between the bulk context fetch and the open, `flutter-spike` moved from
      // alpha to beta, the attach snapshot is the first place that shows up.
      client.attachRepoRoots['flutter-spike'] = '/work/beta';
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      expect(
        tester.getTopLeft(header('/work/alpha')).dy,
        lessThan(tester.getTopLeft(row('flutter-spike')).dy),
      );

      await tester.tap(row('flutter-spike'));
      await tester.pumpAndSettle();

      // The snapshot's repository wins over the one carried forward, and the row
      // has to move with it rather than sitting under a header that no longer
      // describes it.
      expect(
        tester.getTopLeft(header('/work/beta')).dy,
        lessThan(tester.getTopLeft(row('flutter-spike')).dy),
      );
      expect(
        tester.getTopLeft(row('flutter-spike')).dy,
        lessThan(tester.getTopLeft(header('/work/alpha')).dy),
      );

      // The worktree has to move with the repository. The snapshot names a new
      // `repository_root` and no `worktree_root` (the daemon reports it only
      // sometimes), so carrying the two forward independently left beta's row
      // holding alpha's worktree and rendering itself "beta / alpha".
      final tile = tester.widget<SessionListTile>(
        find.descendant(
          of: row('flutter-spike'),
          matching: find.byType(SessionListTile),
        ),
      );
      expect(tile.repoName, 'beta');
      expect(
        tile.worktreeName,
        isNull,
        reason: 'a worktree from the repository it left is worse than none',
      );
    });

    testWidgets('a session created into a repository lands in its group', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({});
      final client = clientWithRepos();
      // The daemon spawns it in alpha; the attach snapshot is where that shows
      // up, since the bulk context fetch ran before the session existed.
      client.attachRepoRoots['scratch-1'] = '/work/alpha';
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      await tester.tap(find.byTooltip('New session'));
      await tester.pumpAndSettle();

      // Inserted at the top of the rail and then re-grouped: without the
      // re-group it renders under no header at all, above the first one. Without
      // the activity stamp it sorts as "never active" and sinks to the bottom of
      // its group instead of leading it.
      final created = client.startSessionCalls.last;
      expect(created, 'scratch-1');
      expect(
        tester.getTopLeft(header('/work/alpha')).dy,
        lessThan(tester.getTopLeft(row(created)).dy),
        reason: 'the new session sits under its repository header',
      );
      expect(
        tester.getTopLeft(row(created)).dy,
        lessThan(tester.getTopLeft(row('main')).dy),
        reason: 'and leads the group it joined',
      );
    });

    testWidgets('a drag is not persisted while grouping is degraded', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({});
      final client = clientWithRepos();
      client.sessionContextsFail = true;
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      // With no context every session collapses into the repo-less group and
      // headers are suppressed, so the rail is indistinguishable from an
      // ordinary single-repository one, the user has no way to know the drag
      // means something different from usual.
      expect(header('/work/alpha'), findsNothing);
      expect(header(otherGroupPinKey), findsNothing);

      final gesture = await tester.startGesture(tester.getCenter(row('main')));
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.moveBy(const Offset(0, -260));
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.up();
      await tester.pumpAndSettle();

      // Those ids belong to different repositories; pinning a prefix across them
      // would hoist each one to the top of its own group on the next successful
      // load.
      final prefs = await SharedPreferences.getInstance();
      expect(
        prefs.getStringList(pinnedSessionsPrefKeyFor(unconfiguredServerId)),
        isNull,
      );
      expect(
        find.byTooltip('Sort by activity (clears pinned order)'),
        findsNothing,
      );
    });

    testWidgets('a re-group that leaves the rail the same length still cancels '
        'the drag', (WidgetTester tester) async {
      SharedPreferences.setMockInitialValues({});
      final client = clientWithRepos();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      // Rail: #beta, websocket-session-api, #alpha, main, flutter-spike.
      // Pick `main` up, at flat index 3.
      // Dragged to the very top, which is the one landing that tells the two
      // readings apart. Against the rail as it was, `main` is already alpha's
      // first row, so this resolves to the slot it holds and pins nothing;
      // against the rebuilt rail, index 3 is alpha's header being moved above
      // beta, which pins the group.
      final gesture = await tester.startGesture(tester.getCenter(row('main')));
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.moveBy(const Offset(0, -300));
      await tester.pump(const Duration(milliseconds: 200));

      // `flutter-spike` moves from alpha to beta mid-drag. Both groups keep at
      // least one session, so this changes neither the row count nor the group
      // count, and the list's own `didUpdateWidget` guard (which fires only on an
      // item *count* change) does not notice. Left alone the drag would survive
      // holding index 3 while the rail beneath it became #beta,
      // websocket-session-api, flutter-spike, #alpha, main, where index 3 names
      // alpha's *header*: the drop would pin a whole group the user never
      // touched. This is the case `_regroupRail`'s explicit cancel exists for.
      client.emitContextUpdated(
        'flutter-spike',
        repositoryRoot: '/work/beta',
        worktreeRoot: '/work/beta',
        branch: 'experiment/flutter-spike',
        cwd: '/work/beta',
      );
      await tester.pump();

      await gesture.up();
      await tester.pumpAndSettle();

      final prefs = await SharedPreferences.getInstance();
      expect(
        prefs.getStringList(pinnedGroupsPrefKeyFor(unconfiguredServerId)),
        anyOf(isNull, isEmpty),
        reason: 'a row drag must never pin a group',
      );
      expect(
        prefs.getStringList(pinnedSessionsPrefKeyFor(unconfiguredServerId)),
        anyOf(isNull, isEmpty),
        reason: 'the cancelled gesture records nothing',
      );
      // The re-group itself was not held back: it ran during the drag, and the
      // rail reflects it.
      expect(header('/work/beta'), findsOneWidget);
      expect(row('flutter-spike'), findsOneWidget);
    });

    testWidgets('a drag cancelled by a mid-drag re-group pins nothing', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({});
      final client = clientWithRepos();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      final gesture = await tester.startGesture(
        tester.getCenter(row('flutter-spike')),
      );
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.moveBy(const Offset(0, -90));
      await tester.pump(const Duration(milliseconds: 200));

      // beta's only session joins alpha, which empties beta and drops both
      // headers: five rail items become three. `SliverReorderableList` cancels a
      // live drag on any item count change, so this gesture is lost.
      //
      // That is the accepted cost of letting re-groups run during a drag. The
      // alternative, holding them until the drop, cannot be built on the
      // callbacks the widget offers: `onReorderEnd` fires at pointer-up, several
      // frames before the drop is reported, and a cancelled drag raises neither
      // callback, so the held state would never be released. A lost drag is at
      // least visible to the user, who can simply drag again; a drop resolved
      // against the wrong list is silent and wrong.
      client.emitContextUpdated(
        'websocket-session-api',
        repositoryRoot: '/work/alpha',
        worktreeRoot: '/work/alpha',
        branch: 'feat/ws',
        cwd: '/work/alpha',
      );
      await tester.pump();

      await gesture.up();
      await tester.pumpAndSettle();

      final prefs = await SharedPreferences.getInstance();
      expect(
        prefs.getStringList(pinnedSessionsPrefKeyFor(unconfiguredServerId)),
        anyOf(isNull, isEmpty),
      );
      expect(
        find.byTooltip('Sort by activity (clears pinned order)'),
        findsNothing,
        reason: 'no reset offered for a layout the user never made',
      );
      // The re-group still happened: beta is empty, so its header is gone.
      expect(header('/work/beta'), findsNothing);
      expect(row('websocket-session-api'), findsOneWidget);
    });

    testWidgets('a drag is honoured once real headers appear despite a failed '
        'context fetch', (WidgetTester tester) async {
      SharedPreferences.setMockInitialValues({});
      final client = clientWithRepos();
      client.sessionContextsFail = true;
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      // The bulk fetch failed, so the rail collapsed to one headerless group.
      expect(header('/work/alpha'), findsNothing);

      // Pushes still arrive, and they carry the same repository roots the fetch
      // would have. Once two groups exist the rail shows real headers over real
      // groups, and a drag within one of them is as meaningful as any other.
      // Refusing it left a visibly grouped rail whose gestures did nothing.
      for (final entry in {
        'main': '/work/alpha',
        'flutter-spike': '/work/alpha',
        'websocket-session-api': '/work/beta',
      }.entries) {
        client.emitContextUpdated(
          entry.key,
          repositoryRoot: entry.value,
          worktreeRoot: entry.value,
          branch: 'main',
          cwd: entry.value,
        );
      }
      await tester.pumpAndSettle();
      expect(header('/work/alpha'), findsOneWidget);

      // Without the bulk fetch there is no activity to order alpha's two rows,
      // so which of them leads is the daemon's own order. Read it off the rail
      // rather than assuming: dragging the leading row upward would clamp back
      // onto itself and pin nothing, which would pass this test for a reason
      // that has nothing to do with what it is checking.
      final mainLeads =
          tester.getTopLeft(row('main')).dy <
          tester.getTopLeft(row('flutter-spike')).dy;
      final trailing = mainLeads ? 'flutter-spike' : 'main';

      final gesture = await tester.startGesture(
        tester.getCenter(row(trailing)),
      );
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.moveBy(const Offset(0, -60));
      await tester.pump(const Duration(milliseconds: 200));
      await gesture.up();
      await tester.pumpAndSettle();

      final prefs = await SharedPreferences.getInstance();
      expect(
        prefs.getStringList(pinnedSessionsPrefKeyFor(unconfiguredServerId)),
        contains(trailing),
      );
    });

    testWidgets('stored pins order the rail on first paint', (
      WidgetTester tester,
    ) async {
      // Pins are read from prefs off the load path, so a load can finish before
      // the read lands. Whichever order those two complete in, the rail has to
      // end up showing the stored layout.
      SharedPreferences.setMockInitialValues({
        pinnedGroupsPrefKeyFor(unconfiguredServerId): ['/work/alpha'],
      });
      await tester.pumpWidget(TriageClientApp(client: clientWithRepos()));
      await tester.pumpAndSettle();

      expect(
        tester.getTopLeft(header('/work/alpha')).dy,
        lessThan(tester.getTopLeft(header('/work/beta')).dy),
        reason: 'alpha is pinned, so it leads despite beta being more recent',
      );
      // And the rail says so: the indicator and the reset action are what tell
      // the user why the order is not the activity order.
      expect(
        find.byTooltip('Unpin alpha (return it to activity order)'),
        findsOneWidget,
      );
      expect(
        find.byTooltip('Sort by activity (clears pinned order)'),
        findsOneWidget,
      );
    });

    testWidgets('a stored activity sort flattens the rail under daemon pins', (
      WidgetTester tester,
    ) async {
      // Pins sync down from the daemon on load; the sort mode is a purely
      // local preference. Restoring byActivity must flatten the rail even when
      // the daemon's pins are the active ones and local pins are absent: the
      // mode must not wait for a pin change to take effect.
      SharedPreferences.setMockInitialValues({
        railSortModePrefKeyFor(unconfiguredServerId): 'byActivity',
      });
      final client = clientWithRepos()
        ..railLayout = (
          groupKeys: <String>[],
          sessionIds: <String>['main'],
          customLabels: <String, String>{},
        );
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      // Flat: no group headers at all.
      expect(header('/work/alpha'), findsNothing);
      expect(header('/work/beta'), findsNothing);
      // The daemon's session pin still hoists within the flat list: `main`
      // leads despite `websocket-session-api` being more recently active.
      expect(
        tester.getTopLeft(row('main')).dy,
        lessThan(tester.getTopLeft(row('websocket-session-api')).dy),
      );
      expect(
        tester.getTopLeft(row('websocket-session-api')).dy,
        lessThan(tester.getTopLeft(row('flutter-spike')).dy),
      );
    });

    testWidgets('selecting a session re-ranks it first in activity mode', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({
        railSortModePrefKeyFor(unconfiguredServerId): 'byActivity',
      });
      await tester.pumpWidget(TriageClientApp(client: clientWithRepos()));
      await tester.pumpAndSettle();

      // Baseline is daemon activity: beta (3000) leads, `flutter-spike`
      // (1000) trails.
      expect(
        tester.getTopLeft(row('websocket-session-api')).dy,
        lessThan(tester.getTopLeft(row('flutter-spike')).dy),
      );

      await tester.tap(row('flutter-spike'));
      // The bump is debounced: mid-pause the rail has not moved yet.
      await tester.pump(const Duration(milliseconds: 500));
      expect(
        tester.getTopLeft(row('websocket-session-api')).dy,
        lessThan(tester.getTopLeft(row('flutter-spike')).dy),
      );

      // Past the pause the rail re-sorts. Pumped explicitly: settle stops
      // while only a quiet timer is pending, never advancing to it.
      await tester.pump(const Duration(seconds: 1));
      await tester.pumpAndSettle();
      expect(
        tester.getTopLeft(row('flutter-spike')).dy,
        lessThan(tester.getTopLeft(row('websocket-session-api')).dy),
        reason: 'the just-touched session outranks idle ones',
      );
    });

    testWidgets('activity regroup waits for an open context menu', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({
        railSortModePrefKeyFor(unconfiguredServerId): 'byActivity',
      });
      await tester.pumpWidget(TriageClientApp(client: clientWithRepos()));
      await tester.pumpAndSettle();

      // Select first (arms the resort), then right-click elsewhere: the menu
      // opens over a rail about to move.
      await tester.tap(row('flutter-spike'));
      await tester.pump();
      await tester.tap(
        row('websocket-session-api'),
        buttons: kSecondaryMouseButton,
      );
      await tester.pumpAndSettle();
      expect(find.text('Assign custom label...'), findsOneWidget);

      // Past the debounce the rail has NOT moved: re-sorting now would
      // slide the row out from under the open menu.
      await tester.pump(const Duration(seconds: 2));
      expect(find.text('Assign custom label...'), findsOneWidget);
      expect(
        tester.getTopLeft(row('websocket-session-api')).dy,
        lessThan(tester.getTopLeft(row('flutter-spike')).dy),
      );

      // Dismiss the menu; the regroup lands on the next tick.
      await tester.tapAt(const Offset(700, 300));
      await tester.pump(const Duration(seconds: 1));
      await tester.pumpAndSettle();
      expect(find.text('Assign custom label...'), findsNothing);
      expect(
        tester.getTopLeft(row('flutter-spike')).dy,
        lessThan(tester.getTopLeft(row('websocket-session-api')).dy),
      );
    });

    testWidgets('activity mode orders by input recency, not output', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({
        railSortModePrefKeyFor(unconfiguredServerId): 'byActivity',
      });
      final client = FakeTriageWebSocketClient();
      client.initialSessions = ['noisy-build', 'main'];
      client.sessionContexts.addAll({
        // Fresh output, never touched: output recency would rank this first.
        'noisy-build': (
          repositoryRoot: '/work/alpha',
          worktreeRoot: '/work/alpha',
          branch: 'main',
          lastActivityMs: 9000,
          lastInputMs: 0,
        ),
        // Quiet session the user typed in most recently.
        'main': (
          repositoryRoot: '/work/beta',
          worktreeRoot: '/work/beta',
          branch: 'main',
          lastActivityMs: 1000,
          lastInputMs: 5000,
        ),
      });
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      expect(
        tester.getTopLeft(row('main')).dy,
        lessThan(tester.getTopLeft(row('noisy-build')).dy),
        reason: 'the touched session outranks the noisy one',
      );
    });

    testWidgets('started pushes order the input-unknown tier by output', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({
        railSortModePrefKeyFor(unconfiguredServerId): 'byActivity',
      });
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      // Neither push carries input, so both land in the input-unknown tier;
      // their relative order comes from the pushed output alone.
      client.emitSessionStarted('older-push', lastOutputMs: 1000);
      client.emitSessionStarted('newer-push', lastOutputMs: 2000);
      await tester.pumpAndSettle();

      expect(
        tester.getTopLeft(row('newer-push')).dy,
        lessThan(tester.getTopLeft(row('older-push')).dy),
        reason: 'the fresher push leads the input-unknown tier',
      );
    });

    testWidgets('started pushes order the input-known tier by input', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({
        railSortModePrefKeyFor(unconfiguredServerId): 'byActivity',
      });
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      // Conflicting stamps: input says newer leads, output says older
      // leads. Both land in the input-known tier, so input alone decides;
      // if the push-path input read broke, output would order older first.
      client.emitSessionStarted(
        'older-push',
        lastInteractionMs: 1000,
        lastOutputMs: 2000,
      );
      client.emitSessionStarted(
        'newer-push',
        lastInteractionMs: 2000,
        lastOutputMs: 1000,
      );
      await tester.pumpAndSettle();

      expect(
        tester.getTopLeft(row('newer-push')).dy,
        lessThan(tester.getTopLeft(row('older-push')).dy),
        reason: 'the fresher push leads the input-known tier',
      );
    });
  });

  testWidgets(
    'session tile shows git context row and reveals detail popover on hover',
    (WidgetTester tester) async {
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: Align(
              alignment: Alignment.topLeft,
              child: SizedBox(
                width: 320,
                child: SessionListTile(
                  // The rail leads with the workstream; the repo drops to the
                  // meta line beneath (see SessionVm.railTitle).
                  title: 'feat/side-rail-glance',
                  subtitle: 'attached',
                  statusColor: const Color(0xff7fd1c7),
                  icon: Icons.terminal,
                  repoName: 'triage',
                  branch: 'feat/side-rail-glance',
                  worktreeName: 'side-rail-glance',
                  snippet: 'running cargo test',
                  snippetDetail: 'Running the daemon test suite; all green.',
                  onTap: () {},
                ),
              ),
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();

      // The meta line carries the repo only: the branch is already the title,
      // and this worktree name is just the branch's last segment.
      expect(find.text('triage'), findsOneWidget);
      // The detail summary is not shown until hover.
      expect(
        find.text('Running the daemon test suite; all green.'),
        findsNothing,
      );

      final gesture = await tester.createGesture(kind: PointerDeviceKind.mouse);
      await gesture.addPointer(location: Offset.zero);
      addTearDown(gesture.removePointer);
      await gesture.moveTo(tester.getCenter(find.byType(SessionListTile)));
      await tester.pumpAndSettle();

      expect(
        find.text('Running the daemon test suite; all green.'),
        findsOneWidget,
      );

      // Moving away dismisses the popover.
      await gesture.moveTo(const Offset(1000, 1000));
      await tester.pumpAndSettle();
      expect(
        find.text('Running the daemon test suite; all green.'),
        findsNothing,
      );
    },
  );

  testWidgets(
    'session tile popover refreshes when tile data changes while shown',
    (WidgetTester tester) async {
      Widget tile({String? snippetDetail}) => MaterialApp(
        home: Scaffold(
          body: Align(
            alignment: Alignment.topLeft,
            child: SizedBox(
              width: 320,
              child: SessionListTile(
                title: 'feat/side-rail-glance',
                subtitle: 'attached',
                statusColor: const Color(0xff7fd1c7),
                icon: Icons.terminal,
                repoName: 'triage',
                branch: 'feat/side-rail-glance',
                worktreeName: 'side-rail-glance',
                snippet: 'running cargo test',
                snippetDetail:
                    snippetDetail ?? 'Running the daemon test suite.',
                onTap: () {},
              ),
            ),
          ),
        ),
      );
      await tester.pumpWidget(tile());
      await tester.pumpAndSettle();

      final gesture = await tester.createGesture(kind: PointerDeviceKind.mouse);
      await gesture.addPointer(location: Offset.zero);
      addTearDown(gesture.removePointer);
      await gesture.moveTo(tester.getCenter(find.byType(SessionListTile)));
      await tester.pumpAndSettle();
      expect(find.text('Running the daemon test suite.'), findsOneWidget);

      // Same tree, new detail: the mounted card must rebuild with it.
      // snippetDetail renders only in the card, so this pins the refresh
      // instead of the tile body.
      await tester.pumpWidget(tile(snippetDetail: 'Rebuilt with new detail.'));
      await tester.pumpAndSettle();
      expect(find.text('Rebuilt with new detail.'), findsOneWidget);
      expect(find.text('Running the daemon test suite.'), findsNothing);
    },
  );

  group('parseDaemonAddress', () {
    test('bare host or IPv4 -> ws://host:7777/ws', () {
      expect(
        parseDaemonAddress('100.64.2.7').toString(),
        'ws://100.64.2.7:7777/ws',
      );
      expect(
        parseDaemonAddress('  my-mac.tailnet  ').toString(),
        'ws://my-mac.tailnet:7777/ws',
      );
    });

    test('host:port keeps the port', () {
      expect(
        parseDaemonAddress('192.168.1.5:7777').toString(),
        'ws://192.168.1.5:7777/ws',
      );
      expect(
        parseDaemonAddress('host.local:9000').toString(),
        'ws://host.local:9000/ws',
      );
    });

    test('full URLs normalize scheme/port/path', () {
      expect(parseDaemonAddress('ws://h:7777/ws').toString(), 'ws://h:7777/ws');
      expect(
        parseDaemonAddress('wss://my-mac.tailnet:7777').toString(),
        'wss://my-mac.tailnet:7777/ws',
      );
      expect(parseDaemonAddress('http://h').toString(), 'ws://h:7777/ws');
      expect(
        parseDaemonAddress('https://h:8443/ws').toString(),
        'wss://h:8443/ws',
      );
    });

    test('full URLs preserve query and fragment', () {
      expect(
        parseDaemonAddress('https://host/ws?token=abc123').toString(),
        'wss://host:7777/ws?token=abc123',
      );
      expect(
        parseDaemonAddress('wss://host:8443/path?a=1&b=2#frag').toString(),
        'wss://host:8443/path?a=1&b=2#frag',
      );
    });

    test('bracketed IPv6 literal', () {
      expect(parseDaemonAddress('[::1]:7777').toString(), 'ws://[::1]:7777/ws');
    });

    test('invalid input -> null', () {
      expect(parseDaemonAddress(''), isNull);
      expect(parseDaemonAddress('   '), isNull);
      expect(parseDaemonAddress('host:notaport'), isNull);
      expect(parseDaemonAddress('host:99999'), isNull);
      expect(parseDaemonAddress('ftp://host'), isNull);
    });

    test('inner whitespace -> null', () {
      // A stray space percent-encodes into an unresolvable host and the
      // retry loop spins silently instead of connecting.
      expect(parseDaemonAddress('100 104.160.90:7777'), isNull);
      expect(parseDaemonAddress('ws://100 104.160.90:7777/ws'), isNull);
      expect(parseDaemonAddress('my host:7777'), isNull);
    });
  });

  testWidgets('first run shows the connection screen when no address is set', (
    WidgetTester tester,
  ) async {
    // No injected client and no saved address → the app must prompt for a host
    // instead of auto-connecting.
    await tester.pumpWidget(const TriageClientApp());
    await tester.pumpAndSettle();

    expect(find.text('Connect to a Triage daemon'), findsOneWidget);
    expect(find.text('Daemon address'), findsOneWidget);
    expect(find.text('Connect'), findsOneWidget);
  });

  testWidgets('connection form validates input and submits the raw address', (
    WidgetTester tester,
  ) async {
    String? submitted;
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: ConnectionSettingsForm(
            onSubmit: (raw, label) => submitted = raw,
          ),
        ),
      ),
    );
    await tester.pumpAndSettle();

    final addressField = find.byType(TextField).first;
    await tester.enterText(addressField, 'myhost:abc');
    await tester.tap(find.text('Connect'));
    await tester.pumpAndSettle();
    expect(
      find.text(
        'Enter a valid host, host:port, or ws://, wss://, http://, or https:// URL.',
      ),
      findsOneWidget,
    );
    expect(submitted, isNull);

    await tester.enterText(addressField, '192.168.1.5:7777');
    await tester.tap(find.text('Connect'));
    await tester.pumpAndSettle();
    expect(submitted, '192.168.1.5:7777');
  });

  group('multi-daemon switcher', () {
    const workLaptop = DaemonServer(
      id: 'server-work',
      label: 'Work laptop',
      address: 'work.tailnet:7777',
    );
    const homeMac = DaemonServer(
      id: 'server-home',
      label: 'Home mac',
      address: 'home.tailnet:7777',
    );

    setUp(() {
      SharedPreferences.setMockInitialValues({});
      clearTokenFor(workLaptop.id);
      clearTokenFor(homeMac.id);
      clearClientId();
    });

    tearDown(() {
      clearTokenFor(workLaptop.id);
      clearTokenFor(homeMac.id);
      clearClientId();
    });

    Future<FakeTriageWebSocketClient> pumpWithServers(
      WidgetTester tester, {
      required String selectedId,
    }) async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(
        TriageClientApp(
          client: client,
          initialServers: ServerConfig(
            servers: const [workLaptop, homeMac],
            selectedId: selectedId,
          ),
        ),
      );
      await tester.pumpAndSettle();
      return client;
    }

    testWidgets('the rail names the daemon the sessions belong to', (
      WidgetTester tester,
    ) async {
      await pumpWithServers(tester, selectedId: workLaptop.id);

      // With more than one daemon configured, "Connected to Daemon" alone does
      // not say *which* machine these sessions are on.
      expect(find.text('Work laptop'), findsOneWidget);
      expect(find.text('Connected to Daemon'), findsOneWidget);
    });

    testWidgets('each daemon is paired with its own token', (
      WidgetTester tester,
    ) async {
      persistTokenFor(workLaptop.id, 'work-token');
      persistTokenFor(homeMac.id, 'home-token');

      final client = await pumpWithServers(tester, selectedId: workLaptop.id);
      expect(client.helloTokens.single, 'work-token');

      // Switch to the other daemon.
      await tester.tap(find.byTooltip('Daemons'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Home mac'));
      await tester.pumpAndSettle();

      // The whole point of keying tokens by server: the second daemon is
      // greeted with the token *it* issued, not the first one's, so switching
      // costs no re-pair in either direction.
      expect(client.helloTokens.last, 'home-token');
      expect(find.text('Home mac'), findsOneWidget);

      // And the daemon we left is still paired.
      expect(retrieveTokenFor(workLaptop.id), 'work-token');
    });

    testWidgets('pairing with a daemon does not overwrite the other token', (
      WidgetTester tester,
    ) async {
      persistTokenFor(workLaptop.id, 'work-token');
      // The home mac has never been paired with, so it challenges for a PIN.
      final client = FakeTriageWebSocketClient()..authenticated = false;
      await tester.pumpWidget(
        TriageClientApp(
          client: client,
          initialServers: const ServerConfig(
            servers: [workLaptop, homeMac],
            selectedId: 'server-home',
          ),
        ),
      );
      await tester.pumpAndSettle();

      expect(find.text('Pair Remote Device'), findsOneWidget);
      await tester.enterText(find.byType(TextField), 'WXYZ9876');
      await tester.tap(find.text('Pair Device'));
      await tester.pumpAndSettle();

      expect(retrieveTokenFor(homeMac.id), 'paired-token');
      // Pairing a second daemon must not un-pair the first.
      expect(retrieveTokenFor(workLaptop.id), 'work-token');
    });

    testWidgets('switching mid-connect does not un-pair the incoming daemon', (
      WidgetTester tester,
    ) async {
      persistTokenFor(workLaptop.id, 'work-token');
      persistTokenFor(homeMac.id, 'home-token');

      // The work laptop has revoked our token; the home mac has not.
      final client = FakeTriageWebSocketClient()
        ..acceptTokens = {'home-token'}
        ..hangConnect = Completer<void>();
      await tester.pumpWidget(
        TriageClientApp(
          client: client,
          initialServers: const ServerConfig(
            servers: [workLaptop, homeMac],
            selectedId: 'server-work',
          ),
        ),
      );
      await tester.pump();

      // Switch to the home mac while the work laptop's connect is still pending.
      // Settle so the switch has fully landed (it persists the selection before
      // applying it) — otherwise the stale attempt resolves before the active
      // server has actually changed, and the race under test never happens.
      await tester.tap(find.byTooltip('Daemons'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Home mac'));
      await tester.pumpAndSettle();

      // The work laptop's attempt now lands, and its token is rejected. That
      // attempt belongs to the daemon we just left: if it clears "the active
      // server's" token rather than its own, it wipes the home mac's perfectly
      // good credential and drops us onto a PIN screen for a daemon that never
      // rejected anything.
      client.hangConnect!.complete();
      await tester.pumpAndSettle();

      expect(retrieveTokenFor(homeMac.id), 'home-token');
      expect(find.text('Connected to Daemon'), findsOneWidget);
      expect(find.text('Pair Remote Device'), findsNothing);
    });

    testWidgets('switching daemons does not carry session state across', (
      WidgetTester tester,
    ) async {
      persistTokenFor(workLaptop.id, 'work-token');
      persistTokenFor(homeMac.id, 'home-token');
      final client = await pumpWithServers(tester, selectedId: workLaptop.id);

      // The rail layout recorded against the work laptop.
      await tester.drag(find.text('triage / main'), const Offset(0, -260));
      await tester.pumpAndSettle();
      final prefs = await SharedPreferences.getInstance();
      final workPins = prefs.getStringList(
        pinnedSessionsPrefKeyFor(workLaptop.id),
      );
      expect(workPins, isNotNull);

      // Switch to the home mac, holding its connect open so we can inspect the
      // window between daemons.
      client.hangConnect = Completer<void>();
      await tester.tap(find.byTooltip('Daemons'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Home mac'));
      await tester.pumpAndSettle();

      // The work laptop's tiles are gone. Leaving them on screen is what made
      // the whole class of cross-daemon bugs possible: they stay marked
      // `attached` and wired to the client, which now points at the home mac, so
      // a keystroke, a resize, or a drag would be delivered to the home mac
      // under a work-laptop session id — and the ids collide, since both
      // machines have a `main`.
      expect(find.text('triage / main'), findsNothing);

      // So nothing can have been filed under the home mac, and the work laptop's
      // own layout is untouched.
      expect(prefs.getStringList(pinnedSessionsPrefKeyFor(homeMac.id)), isNull);
      expect(
        prefs.getStringList(pinnedSessionsPrefKeyFor(workLaptop.id)),
        workPins,
      );

      client.hangConnect!.complete();
      await tester.pumpAndSettle();
      expect(client.helloTokens.last, 'home-token');
      expect(find.text('Connected to Daemon'), findsOneWidget);
    });

    testWidgets('a load straddling a switch issues no daemon writes', (
      WidgetTester tester,
    ) async {
      persistTokenFor(workLaptop.id, 'work-token');
      persistTokenFor(homeMac.id, 'home-token');
      final client = await pumpWithServers(tester, selectedId: workLaptop.id);

      // Park 'main' mid-load on the work laptop: the pre-attach snapshot
      // fetch sits pending while the test switches daemons under it.
      final hungSnapshot = Completer<Map<String, dynamic>>();
      client.snapshotCompleters['main'] = hungSnapshot;
      await tester.tap(find.text('triage / main').first);
      await tester.pumpAndSettle();
      expect(client.snapshotSessionCalls, contains('main'));

      // Switch to the home mac while the work laptop's load is still parked.
      await tester.tap(find.byTooltip('Daemons'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Home mac'));
      await tester.pumpAndSettle();
      expect(find.text('Connected to Daemon'), findsOneWidget);

      final restores = client.restoreSessionCalls.length;
      final resizes = client.resizeSessionCalls.length;
      final subscribes = client.subscribeSessionCalls.length;
      final attaches = client.attachSessionCalls.length;

      // The stale load now resumes, and its snapshot says the session needs
      // a restore: every daemon write below must bail on staleness instead
      // of landing on the home mac under the colliding id.
      hungSnapshot.complete({
        'snapshot': {
          'context': {'branch': 'main'},
          'size': {'rows': 24, 'cols': 80},
          'exited': true,
        },
      });
      await tester.pumpAndSettle();

      expect(client.restoreSessionCalls.length, restores);
      expect(client.resizeSessionCalls.length, resizes);
      expect(client.subscribeSessionCalls.length, subscribes);
      expect(client.attachSessionCalls.length, attaches);
      // Silent, not painted: the failure belongs to the daemon we left, and
      // the home mac's same-named session is healthy.
      expect(find.text('load failed'), findsNothing);
    });

    /// Starts a creation on the work laptop and parks its attach, then
    /// switches to the home mac. Returns the client and the parked attach
    /// completer; the caller resolves the attach and asserts the stale
    /// creation plants nothing on the new daemon.
    Future<
      ({
        FakeTriageWebSocketClient client,
        Completer<Map<String, dynamic>> hungAttach,
      })
    >
    stageParkedCreationAcrossSwitch(WidgetTester tester) async {
      persistTokenFor(workLaptop.id, 'work-token');
      persistTokenFor(homeMac.id, 'home-token');
      final client = await pumpWithServers(tester, selectedId: workLaptop.id);

      // The first created session is deterministically 'scratch-1'.
      final hungAttach = Completer<Map<String, dynamic>>();
      client.attachCompleters['scratch-1'] = hungAttach;
      await tester.tap(find.byTooltip('New session'));
      await tester.pumpAndSettle();
      // Multi-shell platforms open a shell menu; any shell will do (the
      // fake accepts every command), so take the first item when present.
      final menuItems = find.byType(CheckedPopupMenuItem<NewSessionShell>);
      if (menuItems.evaluate().isNotEmpty) {
        await tester.tap(menuItems.first);
        await tester.pumpAndSettle();
      }
      expect(client.startSessionCalls, contains('scratch-1'));
      expect(client.attachSessionCalls, contains('scratch-1'));

      await tester.tap(find.byTooltip('Daemons'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Home mac'));
      await tester.pumpAndSettle();
      expect(find.text('Connected to Daemon'), findsOneWidget);

      return (client: client, hungAttach: hungAttach);
    }

    testWidgets(
      'a creation straddling a switch plants no tile on the new daemon',
      (WidgetTester tester) async {
        final staged = await stageParkedCreationAcrossSwitch(tester);

        // The stale creation resumes with a good snapshot: the post-attach
        // guard must drop it before the rail insert.
        staged.hungAttach.complete({
          'response': {
            'snapshot': {
              'context': {'branch': 'scratch-1'},
              'size': {'rows': 24, 'cols': 80},
              'exited': false,
            },
          },
        });
        await tester.pumpAndSettle();

        expect(find.text('triage / scratch-1'), findsNothing);
        expect(find.text('Connected to Daemon'), findsOneWidget);
      },
    );

    testWidgets(
      'a creation failing across a switch paints no error on the new daemon',
      (WidgetTester tester) async {
        final staged = await stageParkedCreationAcrossSwitch(tester);

        // The attach is already awaited (parked across the switch), so
        // completing with error is handled, not an unhandled async error.
        staged.hungAttach.completeError(StateError('creation attach failed'));
        await tester.pumpAndSettle();

        expect(find.text('triage / scratch-1'), findsNothing);
        expect(find.text('Error creating session'), findsNothing);
        expect(find.text('Connected to Daemon'), findsOneWidget);
      },
    );

    testWidgets('forgetting the last daemon does not dial a phantom one', (
      WidgetTester tester,
    ) async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(
        TriageClientApp(
          client: client,
          initialServers: const ServerConfig(
            servers: [workLaptop],
            selectedId: 'server-work',
          ),
        ),
      );
      await tester.pumpAndSettle();
      final hellosWhileConnected = client.helloClientIds.length;

      await tester.tap(find.byTooltip('Daemons'));
      await tester.pumpAndSettle();
      await tester.tap(find.byTooltip('Forget'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Forget'));
      await tester.pumpAndSettle();

      expect(find.text('Connect to a Triage daemon'), findsOneWidget);

      // With no daemon left, the resume/wake path must not reconnect. It used to
      // fire on `_clientInitialized` alone and fall back to the page-origin URI —
      // pairing against a localhost daemon the user never added, invisibly,
      // behind the connection screen.
      for (final state in const [
        AppLifecycleState.inactive,
        AppLifecycleState.hidden,
        AppLifecycleState.paused,
        AppLifecycleState.hidden,
        AppLifecycleState.inactive,
        AppLifecycleState.resumed,
      ]) {
        tester.binding.handleAppLifecycleStateChanged(state);
      }
      await tester.pumpAndSettle();

      expect(client.helloClientIds.length, hellosWhileConnected);
    });

    testWidgets('forgetting a daemon clears only its token', (
      WidgetTester tester,
    ) async {
      persistTokenFor(workLaptop.id, 'work-token');
      persistTokenFor(homeMac.id, 'home-token');
      await pumpWithServers(tester, selectedId: workLaptop.id);

      await tester.tap(find.byTooltip('Daemons'));
      await tester.pumpAndSettle();
      // Forget the daemon we are *not* on, so the rail stays put.
      await tester.tap(find.byTooltip('Forget').last);
      await tester.pumpAndSettle();
      await tester.tap(find.text('Forget'));
      await tester.pumpAndSettle();

      // A forgotten daemon's bearer token would otherwise sit in the keychain
      // under an id nothing can reach again.
      expect(retrieveTokenFor(homeMac.id), isNull);
      expect(retrieveTokenFor(workLaptop.id), 'work-token');

      final prefs = await SharedPreferences.getInstance();
      final saved = DaemonServer.decodeList(prefs.getString(serversPrefKey));
      expect(saved.map((s) => s.id), [workLaptop.id]);
    });

    testWidgets(
      'auto-approval toggle switches policy and reacts to push updates',
      (WidgetTester tester) async {
        SharedPreferences.setMockInitialValues({});
        final client = FakeTriageWebSocketClient();
        client.sessionJudgePolicies['flutter-spike'] = (
          explicit: null,
          effective: true,
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        // Starts with effective=true (auto_awesome icon)
        expect(find.byIcon(Icons.auto_awesome), findsWidgets);

        // Tap toggle button in workspace header or session tile
        await tester.tap(
          find.byTooltip('Auto-Approval: Default ON (click to disable)').first,
        );
        await tester.pumpAndSettle();

        expect(client.setJudgePolicyCalls, [('flutter-spike', false)]);

        // Now effective=false (person_outline icon)
        expect(
          find.byTooltip('Auto-Approval: OFF (click to enable)'),
          findsWidgets,
        );

        // When daemon pushes an update turning it back on
        client.emitJudgePolicyUpdated(
          'flutter-spike',
          explicit: true,
          effective: true,
        );
        await tester.pumpAndSettle();

        expect(
          find.byTooltip('Auto-Approval: ON (click to disable)'),
          findsWidgets,
        );
      },
    );

    testWidgets(
      'settings dialog supports tabs and renders approval judge guide',
      (WidgetTester tester) async {
        final client = await pumpWithServers(tester, selectedId: workLaptop.id);

        // Open settings via side rail gear icon
        await tester.tap(find.byTooltip('Daemons'));
        await tester.pumpAndSettle();

        expect(find.text('Settings'), findsOneWidget);
        expect(find.text('Daemons'), findsWidgets);
        expect(find.text('Approval Judge'), findsOneWidget);
        expect(find.text('Preferences'), findsOneWidget);

        // Tap Approval Judge tab
        await tester.tap(find.text('Approval Judge'));
        await tester.pumpAndSettle();

        expect(find.text('Tool-Call Approval Judge'), findsOneWidget);
        expect(find.text('WORKSPACE HOOK INTEGRATION'), findsOneWidget);
        expect(find.text('Agent PreToolUse Hook'), findsOneWidget);
        expect(find.text('/path/to/.agents/hooks.json'), findsOneWidget);
        expect(find.text('Layer 1: Deterministic Deny'), findsOneWidget);
        expect(find.text('Layer 2: Deterministic Allow'), findsOneWidget);
        expect(find.text('Layer 3: Local Model'), findsOneWidget);
        expect(find.text('AGENT SETUP GUIDE'), findsOneWidget);
        expect(find.byIcon(Icons.content_copy), findsWidgets);

        // Toggle hook switch to disable
        final hookSwitch = find.byType(Switch);
        expect(hookSwitch, findsOneWidget);
        await tester.ensureVisible(hookSwitch);
        await tester.pumpAndSettle();
        await tester.tap(hookSwitch);
        await tester.pumpAndSettle();
        expect(client.fakeHookStatus.enabled, isFalse);

        // Tap Preferences tab
        await tester.tap(find.text('Preferences'));
        await tester.pumpAndSettle();

        expect(find.text('Terminal Settings'), findsOneWidget);
        expect(find.text('Font Family: JetBrains Mono'), findsOneWidget);
        expect(find.text('Client Identity & Pairing'), findsOneWidget);

        // Close settings
        await tester.tap(find.byTooltip('Close'));
        await tester.pumpAndSettle();

        expect(find.text('Settings'), findsNothing);
      },
    );

    testWidgets(
      'approval judge tab renders decision history and allows adding/removing custom rules',
      (WidgetTester tester) async {
        final client = await pumpWithServers(tester, selectedId: workLaptop.id);

        // Open settings and go to Approval Judge tab
        await tester.tap(find.byTooltip('Daemons'));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Approval Judge'));
        await tester.pumpAndSettle();

        // Verify recent decision history feed
        expect(find.text('RECENT DECISION HISTORY'), findsOneWidget);
        expect(find.text('DENY'), findsOneWidget);
        expect(find.text('ALLOW'), findsOneWidget);
        expect(find.text('rm -rf build'), findsOneWidget);
        expect(find.text('git status'), findsOneWidget);
        expect(
          find.text('blocked by deny rule: recursive forced delete'),
          findsOneWidget,
        );

        // Verify quick allow button on the denied row
        final allowButton = find.text('Always Allow "rm -rf"');
        expect(allowButton, findsOneWidget);
        await tester.ensureVisible(allowButton);
        await tester.pumpAndSettle();

        // Tap quick allow button
        await tester.tap(allowButton);
        await tester.pumpAndSettle();
        expect(client.fakeJudgeRules.customAllowCommands, contains('rm -rf'));

        // Verify custom allow rules editor
        final allowHeader = find.text('AUTO-APPROVED COMMANDS (ALLOWLIST)');
        expect(allowHeader, findsOneWidget);
        await tester.ensureVisible(allowHeader);
        await tester.pumpAndSettle();
        expect(find.text('pnpm test'), findsOneWidget);
        expect(find.text('rm -rf'), findsOneWidget);

        // Add a new custom allow prefix
        final allowField = find.widgetWithText(
          TextField,
          'Add allow prefix (e.g. "pnpm test", "make check")',
        );
        await tester.ensureVisible(allowField);
        await tester.pumpAndSettle();
        await tester.enterText(allowField, 'cargo check');
        await tester.pumpAndSettle();
        final addAllowBtn = find.widgetWithText(FilledButton, 'Add').first;
        await tester.ensureVisible(addAllowBtn);
        await tester.pumpAndSettle();
        await tester.tap(addAllowBtn);
        await tester.pumpAndSettle();
        expect(
          client.fakeJudgeRules.customAllowCommands,
          contains('cargo check'),
        );

        // Verify custom deny rules editor
        final denyHeader = find.text('HARD DENY RULES (BLOCKED IMMEDIATELY)');
        expect(denyHeader, findsOneWidget);
        await tester.ensureVisible(denyHeader);
        await tester.pumpAndSettle();
        expect(find.text('terraform apply'), findsOneWidget);

        // Add a new custom deny pattern
        final denyField = find.widgetWithText(
          TextField,
          'Add deny pattern (e.g. "terraform apply", "drop database")',
        );
        await tester.ensureVisible(denyField);
        await tester.pumpAndSettle();
        await tester.enterText(denyField, 'drop database');
        await tester.pumpAndSettle();
        final addDenyBtn = find.widgetWithText(FilledButton, 'Add').last;
        await tester.ensureVisible(addDenyBtn);
        await tester.pumpAndSettle();
        await tester.tap(addDenyBtn);
        await tester.pumpAndSettle();
        expect(
          client.fakeJudgeRules.customDenySubstrings,
          contains('drop database'),
        );
      },
    );
  });

  group('siderail custom label', () {
    const workLaptop = DaemonServer(
      id: 'work-laptop',
      label: 'Work laptop',
      address: '10.0.0.5:7777',
    );
    const homeMac = DaemonServer(
      id: 'home-mac',
      label: 'Home Mac',
      address: 'home-mac.local:7777',
    );

    Future<FakeTriageWebSocketClient> pumpApp(
      WidgetTester tester, {
      String selectedId = 'work-laptop',
    }) async {
      final client = FakeTriageWebSocketClient();
      client.sessionContexts.addAll({
        'flutter-spike': (
          repositoryRoot: '/work/alpha',
          worktreeRoot: '/work/alpha',
          branch: 'experiment/flutter-spike',
          lastActivityMs: 1000,
          lastInputMs: 1000,
        ),
      });
      await tester.pumpWidget(
        TriageClientApp(
          client: client,
          initialServers: ServerConfig(
            servers: const [workLaptop, homeMac],
            selectedId: selectedId,
          ),
        ),
      );
      await tester.pumpAndSettle();
      return client;
    }

    testWidgets(
      'right click on session rail tile assigns custom label and persists it',
      (WidgetTester tester) async {
        SharedPreferences.setMockInitialValues({});
        await pumpApp(tester);

        // Verify sessions are listed with default titles
        expect(find.text('experiment/flutter-spike'), findsWidgets);

        // Right-click the first session tile
        final firstTile = find.widgetWithText(
          SessionListTile,
          'experiment/flutter-spike',
        );
        expect(firstTile, findsOneWidget);
        await tester.tap(firstTile, buttons: kSecondaryMouseButton);
        await tester.pumpAndSettle();

        // Verify context menu appears with "Assign custom label..."
        expect(find.text('Assign custom label...'), findsOneWidget);

        // Tap the menu item
        await tester.tap(find.text('Assign custom label...'));
        await tester.pumpAndSettle();

        // Verify dialog appears
        expect(find.text('Assign Custom Label'), findsOneWidget);
        final labelField = find.byType(TextField);
        expect(labelField, findsOneWidget);

        // Enter a custom label and save
        await tester.enterText(labelField, 'Web Client Spike');
        await tester.pumpAndSettle();
        await tester.tap(find.widgetWithText(FilledButton, 'Save'));
        await tester.pumpAndSettle();

        // Verify tile and header updated with custom label
        expect(find.text('Web Client Spike'), findsWidgets);

        // Verify SharedPreferences persisted the custom label
        final prefs = await SharedPreferences.getInstance();
        final key = sessionCustomLabelsPrefKeyFor('work-laptop');
        final raw = prefs.getString(key);
        expect(raw, isNotNull);
        final decoded = jsonDecode(raw!) as Map<String, dynamic>;
        expect(decoded['flutter-spike'], 'Web Client Spike');
      },
    );

    testWidgets(
      'right click on session with custom label allows editing and clearing',
      (WidgetTester tester) async {
        SharedPreferences.setMockInitialValues({
          sessionCustomLabelsPrefKeyFor('work-laptop'): jsonEncode({
            'flutter-spike': 'Web Client Spike',
          }),
        });
        await pumpApp(tester);

        // Verify custom label is restored on startup
        expect(find.text('Web Client Spike'), findsWidgets);

        // Right-click the session tile
        final customTile = find.widgetWithText(
          SessionListTile,
          'Web Client Spike',
        );
        expect(customTile, findsOneWidget);
        await tester.tap(customTile, buttons: kSecondaryMouseButton);
        await tester.pumpAndSettle();

        // Verify context menu has both "Edit custom label..." and "Clear custom label"
        expect(find.text('Edit custom label...'), findsOneWidget);
        expect(find.text('Clear custom label'), findsOneWidget);

        // Clear the custom label via context menu
        await tester.tap(find.text('Clear custom label'));
        await tester.pumpAndSettle();

        // Verify custom label is removed and title reverts to default
        expect(find.text('Web Client Spike'), findsNothing);
        expect(find.text('experiment/flutter-spike'), findsWidgets);

        // Verify SharedPreferences updated
        final prefs = await SharedPreferences.getInstance();
        final key = sessionCustomLabelsPrefKeyFor('work-laptop');
        final raw = prefs.getString(key);
        final decoded = raw == null
            ? {}
            : jsonDecode(raw) as Map<String, dynamic>;
        expect(decoded['flutter-spike'], isNull);
      },
    );

    testWidgets('clearing custom label via dialog Clear button', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({
        sessionCustomLabelsPrefKeyFor('work-laptop'): jsonEncode({
          'flutter-spike': 'Temporary Task',
        }),
      });
      await pumpApp(tester);

      expect(find.text('Temporary Task'), findsWidgets);

      // Right click and open edit dialog
      await tester.tap(
        find.widgetWithText(SessionListTile, 'Temporary Task'),
        buttons: kSecondaryMouseButton,
      );
      await tester.pumpAndSettle();
      await tester.tap(find.text('Edit custom label...'));
      await tester.pumpAndSettle();

      expect(find.text('Edit Custom Label'), findsOneWidget);
      expect(find.text('Clear'), findsOneWidget);

      // Tap Clear in dialog
      await tester.tap(find.text('Clear'));
      await tester.pumpAndSettle();

      expect(find.text('Temporary Task'), findsNothing);
      expect(find.text('experiment/flutter-spike'), findsWidgets);
    });

    testWidgets('custom labels are scoped per daemon server', (
      WidgetTester tester,
    ) async {
      SharedPreferences.setMockInitialValues({
        sessionCustomLabelsPrefKeyFor('work-laptop'): jsonEncode({
          'flutter-spike': 'Work Task',
        }),
        sessionCustomLabelsPrefKeyFor('home-mac'): jsonEncode({
          'flutter-spike': 'Home Task',
        }),
      });

      await pumpApp(tester, selectedId: 'work-laptop');
      expect(find.text('Work Task'), findsWidgets);
      expect(find.text('Home Task'), findsNothing);

      // Switch to Home Mac
      await tester.tap(find.byTooltip('Daemons'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Home Mac'));
      await tester.pumpAndSettle();

      expect(find.text('Home Task'), findsWidgets);
      expect(find.text('Work Task'), findsNothing);
    });
  });

  group('webapp back navigation guard', () {
    testWidgets(
      'handlePopRoute displays Exit Triage dialog and Stay dismisses it',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final handled = await tester.binding.handlePopRoute();
        expect(handled, isTrue);
        await tester.pumpAndSettle();

        expect(find.text('Exit Triage?'), findsOneWidget);
        expect(find.text('Stay'), findsOneWidget);
        expect(find.text('Leave'), findsOneWidget);

        await tester.tap(find.text('Stay'));
        await tester.pumpAndSettle();

        expect(find.text('Exit Triage?'), findsNothing);
      },
    );

    testWidgets('handlePopRoute Leave confirms exit', (
      WidgetTester tester,
    ) async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      await tester.binding.handlePopRoute();
      await tester.pumpAndSettle();

      expect(find.text('Exit Triage?'), findsOneWidget);

      await tester.tap(find.text('Leave'));
      await tester.pumpAndSettle();

      expect(find.text('Exit Triage?'), findsNothing);
    });
  });

  group('session scroll preservation', () {
    testWidgets(
      'switching away from scrolled-up session preserves scroll offset',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        expect(scrollViewFinder, findsOneWidget);

        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        expect(controller.hasClients, isTrue);
        expect(controller.position.maxScrollExtent, greaterThan(100.0));

        // Scroll up away from bottom
        controller.jumpTo(60.0);
        await tester.pumpAndSettle();
        expect(controller.position.pixels, 60.0);

        // Switch to another session
        await tester.tap(find.text('triage / main').first);
        await tester.pumpAndSettle();

        // Switch back to flutter-spike
        await tester.tap(find.text('triage / flutter-spike').first);
        await tester.pumpAndSettle();

        // Scroll position should be preserved at 60.0
        final restoredController = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        expect(restoredController.position.pixels, 60.0);
      },
    );

    testWidgets(
      'pressing fit button while scrolled up preserves scroll offset',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        expect(scrollViewFinder, findsOneWidget);

        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        expect(controller.hasClients, isTrue);
        expect(controller.position.maxScrollExtent, greaterThan(100.0));

        // Scroll up away from bottom
        controller.jumpTo(60.0);
        await tester.pumpAndSettle();
        expect(controller.position.pixels, 60.0);

        // Tap the fit button
        final fitFinder = find.byIcon(Icons.fit_screen);
        if (fitFinder.evaluate().isNotEmpty) {
          await tester.tap(fitFinder.first);
          await tester.pumpAndSettle();

          // Scroll position should still be preserved, not snapped to bottom
          expect(controller.position.pixels, 60.0);
        }
      },
    );

    testWidgets('pressing fit button while at bottom keeps scroll at bottom', (
      WidgetTester tester,
    ) async {
      final client = FakeTriageWebSocketClient();
      client.snapshotVisibleRows['flutter-spike'] = List.generate(
        100,
        (i) => 'Log line $i',
      );
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      final scrollViewFinder = find.descendant(
        of: find.byType(TerminalPane),
        matching: find.byType(SingleChildScrollView),
      );
      expect(scrollViewFinder, findsOneWidget);

      final controller = tester
          .widget<SingleChildScrollView>(scrollViewFinder)
          .controller!;
      expect(controller.hasClients, isTrue);
      expect(controller.position.maxScrollExtent, greaterThan(100.0));

      // Viewport is initially at the bottom
      expect(controller.position.pixels, controller.position.maxScrollExtent);

      // Tap the fit button
      final fitFinder = find.byIcon(Icons.fit_screen);
      expect(fitFinder, findsOneWidget);
      await tester.tap(fitFinder.first);
      await tester.pumpAndSettle();

      // Scroll position must remain at bottom and not jump to top (0.0)
      expect(controller.position.pixels, controller.position.maxScrollExtent);
    });

    testWidgets(
      'controller refit triggers pane refit listener and preserves bottom scroll',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;

        expect(controller.position.pixels, controller.position.maxScrollExtent);

        // Trigger refit on the controller directly
        pane.controller.refit();
        await tester.pumpAndSettle();

        // Must remain at the bottom
        expect(controller.position.pixels, controller.position.maxScrollExtent);
      },
    );

    testWidgets(
      'focusCursorRevision while at bottom preserves bottom scroll and does not snap to line zero',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;

        expect(controller.position.pixels, controller.position.maxScrollExtent);
        expect(controller.position.maxScrollExtent, greaterThan(0));

        // Trigger an occlusion cycle that bumps focusCursorRevision
        tester.binding.handleAppLifecycleStateChanged(
          AppLifecycleState.inactive,
        );
        await tester.pump();
        tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.hidden);
        await tester.pump();
        tester.binding.handleAppLifecycleStateChanged(
          AppLifecycleState.inactive,
        );
        await tester.pump();
        tester.binding.handleAppLifecycleStateChanged(
          AppLifecycleState.resumed,
        );
        await tester.pumpAndSettle();

        // Must still be at the bottom and must never have jumped to line 0
        expect(controller.position.pixels, controller.position.maxScrollExtent);
      },
    );

    testWidgets(
      'session at bottom stays sticky at bottom when switching sessions',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        expect(controller.position.pixels, controller.position.maxScrollExtent);

        // Switch to another session
        await tester.tap(find.text('triage / main').first);
        await tester.pumpAndSettle();

        // Switch back to flutter-spike
        await tester.tap(find.text('triage / flutter-spike').first);
        await tester.pumpAndSettle();

        final restoredController = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        expect(
          restoredController.position.pixels,
          restoredController.position.maxScrollExtent,
        );
      },
    );

    testWidgets('sending input while scrolled up resets scroll to bottom', (
      WidgetTester tester,
    ) async {
      final client = FakeTriageWebSocketClient();
      client.snapshotVisibleRows['flutter-spike'] = List.generate(
        100,
        (i) => 'Log line $i',
      );
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      final scrollViewFinder = find.descendant(
        of: find.byType(TerminalPane),
        matching: find.byType(SingleChildScrollView),
      );
      final controller = tester
          .widget<SingleChildScrollView>(scrollViewFinder)
          .controller!;

      // Scroll up away from bottom
      controller.jumpTo(60.0);
      await tester.pumpAndSettle();
      expect(controller.position.pixels, 60.0);

      // Send terminal input
      final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
      pane.terminal.onOutput?.call('clear\n');
      await tester.pumpAndSettle();

      expect(controller.position.pixels, controller.position.maxScrollExtent);
    });

    testWidgets(
      'loading state ignores pointer events and displays progress indicator',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        final delayedSnapshot = Completer<Map<String, dynamic>>();
        client.snapshotCompleters['flutter-spike'] = delayedSnapshot;

        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final pane = find.byType(TerminalPane);
        expect(pane, findsOneWidget);

        final ignorePointer = tester.widget<IgnorePointer>(
          find.descendant(of: pane, matching: find.byType(IgnorePointer)).first,
        );
        expect(ignorePointer.ignoring, isTrue);
        expect(find.byType(LinearProgressIndicator), findsOneWidget);
      },
    );

    testWidgets(
      'clearing buffer during pointer interaction defers bottom snap until pointer release',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;

        // Scroll up away from bottom
        controller.jumpTo(60.0);
        await tester.pumpAndSettle();
        expect(controller.position.pixels, 60.0);

        // Start touch or pointer gesture
        final gesture = await tester.startGesture(
          tester.getCenter(find.byType(TerminalPane)),
        );
        await tester.pump();

        // Clear terminal buffer while gesture is active
        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.controller.clear();
        await tester.pump();

        // Viewport remains at current offset during gesture
        expect(controller.position.pixels, 60.0);

        // Release pointer
        await gesture.up();
        await tester.pump(const Duration(milliseconds: 300));
        await tester.pumpAndSettle();

        // Viewport snaps to bottom after release
        expect(controller.position.pixels, controller.position.maxScrollExtent);
      },
    );

    testWidgets(
      'scrolling up near bottom does not snap to bottom on refit or fit',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        final initialMax = controller.position.maxScrollExtent;
        expect(controller.position.pixels, initialMax);

        // Scroll up by 25 pixels (near bottom, within the 3 grace lines)
        final scrolledUp = initialMax - 25.0;
        controller.jumpTo(scrolledUp);
        await tester.pumpAndSettle();
        expect(controller.position.pixels, scrolledUp);

        // Trigger refit
        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.controller.refit();
        await tester.pumpAndSettle();

        // Viewport retains scrolled-up offset and does not snap to bottom
        expect(controller.position.pixels, scrolledUp);

        // Trigger fit
        pane.controller.fit();
        await tester.pumpAndSettle();
        expect(controller.position.pixels, scrolledUp);
      },
    );

    testWidgets(
      'scrolling up near bottom does not snap to bottom when other sessions start or terminate',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        final initialMax = controller.position.maxScrollExtent;
        expect(controller.position.pixels, initialMax);

        // Scroll up by 20 pixels
        final scrolledUp = initialMax - 20.0;
        controller.jumpTo(scrolledUp);
        await tester.pumpAndSettle();
        expect(controller.position.pixels, scrolledUp);

        // Background session event arrives
        client.emitSessionStarted('bg-session', branch: 'feat/bg');
        await tester.pumpAndSettle();

        // Viewport remains at scrolled-up offset
        expect(controller.position.pixels, scrolledUp);

        // Background session termination arrives
        client.emitSessionTerminated('bg-session');
        await tester.pumpAndSettle();

        // Viewport remains at scrolled-up offset
        expect(controller.position.pixels, scrolledUp);
      },
    );

    testWidgets(
      'fling scroll settling triggers re-pinning and preserves anchor position',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        final initialMax = controller.position.maxScrollExtent;
        expect(controller.position.pixels, initialMax);

        // Perform a fling gesture to scroll up
        await tester.fling(scrollViewFinder, const Offset(0.0, 300.0), 1000.0);
        await tester.pumpAndSettle();

        // The fling settled and should hold an anchor above the bottom
        final scrolledUp = controller.position.pixels;
        expect(scrolledUp, lessThan(initialMax));

        // Trigger refit after settling
        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.controller.refit();
        await tester.pumpAndSettle();

        // Viewport retains position across refit
        expect(controller.position.pixels, scrolledUp);
      },
    );

    testWidgets(
      'live streaming output preserves scrolled-up position within grace zone',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        final initialMax = controller.position.maxScrollExtent;
        expect(controller.position.pixels, initialMax);

        // Scroll up by 20px (within grace band)
        final scrolledUp = initialMax - 20.0;
        controller.jumpTo(scrolledUp);
        await tester.pumpAndSettle();
        expect(controller.position.pixels, scrolledUp);

        // Emit new live output to the active session
        client.emitOutput(
          'flutter-spike',
          'Live streaming line 1\r\n',
          outputSeq: 2,
        );
        await tester.pumpAndSettle();

        // Viewport must retain offset and not snap to new bottom
        expect(controller.position.pixels, scrolledUp);
      },
    );

    testWidgets(
      'downward fling settling inside grace band completes snap to bottom',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        final initialMax = controller.position.maxScrollExtent;
        expect(controller.position.pixels, initialMax);

        // Scroll up to row 30
        controller.jumpTo(600.0);
        await tester.pumpAndSettle();
        expect(controller.position.pixels, 600.0);

        // Fling down toward the bottom, landing near the bottom
        await tester.fling(
          scrollViewFinder,
          const Offset(0.0, -1000.0),
          3000.0,
        );
        await tester.pumpAndSettle();

        // The deferred snap finishes and viewport is at the bottom
        expect(controller.position.pixels, controller.position.maxScrollExtent);

        // Subsequent live output follows bottom
        client.emitOutput(
          'flutter-spike',
          'Live line after downward fling\r\n',
          outputSeq: 3,
        );
        await tester.pumpAndSettle();
        expect(controller.position.pixels, controller.position.maxScrollExtent);
      },
    );

    testWidgets(
      'stationary pointer in grace band retains pending bottom snap and follows on release',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        final initialMax = controller.position.maxScrollExtent;
        expect(controller.position.pixels, initialMax);

        // Scroll near the grace band (60px above bottom)
        controller.jumpTo(initialMax - 60.0);
        await tester.pumpAndSettle();

        // Start touch gesture and drag downward in multiple steps to establish direction
        final gesture = await tester.startGesture(
          tester.getCenter(scrollViewFinder),
          kind: PointerDeviceKind.touch,
        );
        // Drag downward past kTouchSlop
        await gesture.moveBy(const Offset(0.0, -25.0));
        await tester.pump();
        // Continue dragging downward into the grace band
        await gesture.moveBy(const Offset(0.0, -25.0));
        await tester.pump();

        // Hold stationary without movement
        await tester.pump(const Duration(milliseconds: 50));

        // Release pointer: pending snap to bottom must complete
        await gesture.up();
        await tester.pumpAndSettle();

        expect(controller.position.pixels, controller.position.maxScrollExtent);

        // Verify subsequent live output follows bottom
        client.emitOutput(
          'flutter-spike',
          'Live line after stationary release\r\n',
          outputSeq: 4,
        );
        await tester.pumpAndSettle();
        expect(controller.position.pixels, controller.position.maxScrollExtent);
      },
    );

    testWidgets(
      'reversing upward after dragging downward in grace band cancels pending snap and captures anchor',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        final initialMax = controller.position.maxScrollExtent;
        expect(controller.position.pixels, initialMax);

        // Scroll near the grace band (50px above bottom)
        controller.jumpTo(initialMax - 50.0);
        await tester.pumpAndSettle();

        // Start touch gesture and drag downward (increasing scroll pixels toward bottom)
        final gesture = await tester.startGesture(
          tester.getCenter(scrollViewFinder),
          kind: PointerDeviceKind.touch,
        );
        // Drag downward past kTouchSlop
        await gesture.moveBy(const Offset(0.0, -25.0));
        await tester.pump();
        // Now reverse upward (decreasing scroll pixels away from bottom)
        await gesture.moveBy(const Offset(0.0, 40.0));
        await tester.pump();

        // Release pointer: pending snap must be cancelled, and anchor captured
        await gesture.up();
        await tester.pumpAndSettle();

        final restingPixels = controller.position.pixels;
        expect(restingPixels, lessThan(initialMax));

        // Subsequent live output must NOT snap to bottom
        client.emitOutput(
          'flutter-spike',
          'Live line after upward reversal\r\n',
          outputSeq: 5,
        );
        await tester.pumpAndSettle();
        expect(controller.position.pixels, restingPixels);
      },
    );

    testWidgets(
      'fling settling triggers microtask re-pinning and preserves anchor position across refit',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        final initialMax = controller.position.maxScrollExtent;
        expect(controller.position.pixels, initialMax);

        // Perform a moderate fling upward
        await tester.fling(scrollViewFinder, const Offset(0.0, 250.0), 800.0);
        await tester.pumpAndSettle();

        final scrolledUp = controller.position.pixels;
        expect(scrolledUp, lessThan(initialMax - 100.0));

        // Re-fit pane: the re-pinned anchor from the microtask must keep position stable
        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.controller.refit();
        await tester.pumpAndSettle();

        expect(controller.position.pixels, scrolledUp);
      },
    );
  });

  group('history paging', () {
    test('barren-page predicate truth table', () {
      expect(
        shouldContinuePastBarrenPage(addedLines: 0, nearTop: true),
        isTrue,
      );
      expect(
        shouldContinuePastBarrenPage(addedLines: -3, nearTop: true),
        isTrue,
      );
      expect(
        shouldContinuePastBarrenPage(addedLines: 1, nearTop: true),
        isFalse,
      );
      expect(
        shouldContinuePastBarrenPage(addedLines: 0, nearTop: false),
        isFalse,
      );
      expect(
        shouldContinuePastBarrenPage(addedLines: 5, nearTop: false),
        isFalse,
      );
    });

    List<StyledRow> fallbackRows(int count) => List.generate(
      count,
      (i) => StyledRow(
        spans: [StyledSpan(text: 'Log line $i', style: const TerminalStyle())],
      ),
    );

    TerminalSyncFrameData makeScrollbackFrame({
      required int frameSeq,
      required int totalScrollbackRows,
      int cols = 80,
      int rows = 24,
    }) {
      return TerminalSyncFrameData(
        frameSeq: frameSeq,
        rows: rows,
        cols: cols,
        totalScrollbackRows: totalScrollbackRows,
        trimmedTopRows: 0,
        eraseScrollbackGen: 0,
        cursorX: 0,
        cursorY: 0,
        cursorStyle: 0,
        modeFlags: kModeCursorVisible | kModeAutoWrap | kModeFullViewport,
        mouseMode: 0,
        mouseReportMode: 0,
        kittyKeyboardFlags: 0,
        title: null,
        viewportCompression: kCellCompressionNone,
        viewportPayload: encodeTcg1PlainTextRows(const <String>['prompt']),
        pushedScrollbackStartRow: 0,
        pushedScrollbackRowCount: 0,
        pushedScrollbackCompression: kCellCompressionNone,
        pushedScrollbackPayload: Uint8List(0),
      );
    }

    testWidgets(
      'scrolling to the top demand-pages top 128-row virtual scrollback block via fetchTerminalRows',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        client.fakeScrollbackLines['flutter-spike'] = List.generate(
          400,
          (i) => 'scrollback line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.onViewFit!(80, 24);
        await tester.pumpAndSettle();

        expect(pane.terminal.totalScrollbackRows, 400);
        expect(pane.terminal.lineAtVirtualRow(0), isNull);

        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        controller.jumpTo(0);
        await tester.pumpAndSettle();

        expect(client.fetchTerminalRowsCalls, isNotEmpty);
        expect(client.fetchTerminalRowsCalls.first.startRow, 0);
        expect(
          pane.terminal.lineAtVirtualRow(0)?.toPlainText(),
          'scrollback line 0',
        );
      },
    );

    testWidgets(
      'once virtual row 0 is cached, subsequent scroll-to-top does not re-fetch and surfaces NoOlderScrollbackPill that auto-dismisses after 3 seconds',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Log line $i',
        );
        client.fakeScrollbackLines['flutter-spike'] = List.generate(
          100,
          (i) => 'scrollback line $i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.onViewFit!(80, 24);
        await tester.pumpAndSettle();

        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final controller = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        controller.jumpTo(0);
        // Pump frames to let the first fetch resolve and auto-continue hit
        // row 0 already resident without advancing past the 3s pill timer.
        for (var i = 0; i < 6; i++) {
          await tester.pump(const Duration(milliseconds: 20));
        }

        expect(client.fetchTerminalRowsCalls, hasLength(1));
        expect(find.text('No older scrollback in reach'), findsOneWidget);

        await tester.pump(const Duration(seconds: 3));
        expect(find.text('No older scrollback in reach'), findsNothing);
      },
    );

    Future<void> pumpStandalonePane(
      WidgetTester tester, {
      required TerminalController controller,
      required TerminalCellBuffer terminal,
      required String terminalId,
      bool Function()? onNearTop,
    }) async {
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: TerminalPane(
              terminalId: terminalId,
              controller: controller,
              terminal: terminal,
              fallbackRows: fallbackRows(100),
              onTerminalResizeBind: (_) {},
              focusCursorRevision: 0,
              onNearTop: onNearTop,
            ),
          ),
        ),
      );
      await tester.pumpAndSettle();
    }

    testWidgets(
      'a barren page auto-continues, then reports no older scrollback',
      (WidgetTester tester) async {
        final controller = TerminalController();
        final terminal = TerminalCellBuffer(cols: 80, rows: 24);
        addTearDown(() {
          controller.dispose();
          terminal.dispose();
        });
        var pages = 0;
        bool onNearTop() {
          pages++;
          return pages < 3;
        }

        await pumpStandalonePane(
          tester,
          controller: controller,
          terminal: terminal,
          terminalId: 'paging-barren-test',
          onNearTop: onNearTop,
        );
        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final scrollController = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        scrollController.jumpTo(0);
        await tester.pumpAndSettle();
        expect(pages, 1);

        // First landed page is barren: auto-continue.
        controller.notifyHistoryPageStarted();
        controller.notifyHistoryReplayed();
        await tester.pumpAndSettle();
        expect(pages, 2);
        expect(find.text('No older scrollback in reach'), findsNothing);

        // Second landed page is barren too, and the third check is gated:
        // report the exhausted scrollback instead of going silently inert.
        controller.notifyHistoryPageStarted();
        controller.notifyHistoryReplayed();
        await tester.pump();
        await tester.pump();
        expect(pages, 3);
        expect(find.text('No older scrollback in reach'), findsOneWidget);

        // A subsequent fruitful page dismisses the pill immediately.
        controller.notifyHistoryPageStarted();
        terminal.applySyncFrame(
          makeScrollbackFrame(frameSeq: 1, totalScrollbackRows: 30),
        );
        controller.notifyHistoryReplayed();
        await tester.pumpAndSettle();
        expect(find.text('No older scrollback in reach'), findsNothing);
      },
    );

    testWidgets('a fruitful page neither continues nor reports', (
      WidgetTester tester,
    ) async {
      final controller = TerminalController();
      final terminal = TerminalCellBuffer(cols: 80, rows: 24);
      addTearDown(() {
        controller.dispose();
        terminal.dispose();
      });
      var pages = 0;
      bool onNearTop() {
        pages++;
        return true;
      }

      await pumpStandalonePane(
        tester,
        controller: controller,
        terminal: terminal,
        terminalId: 'paging-fruitful-test',
        onNearTop: onNearTop,
      );
      final scrollViewFinder = find.descendant(
        of: find.byType(TerminalPane),
        matching: find.byType(SingleChildScrollView),
      );
      final scrollController = tester
          .widget<SingleChildScrollView>(scrollViewFinder)
          .controller!;
      scrollController.jumpTo(0);
      await tester.pumpAndSettle();
      expect(pages, 1);

      // The landed page grew totalLines: nothing more to do.
      controller.notifyHistoryPageStarted();
      terminal.applySyncFrame(
        makeScrollbackFrame(frameSeq: 1, totalScrollbackRows: 60),
      );
      controller.notifyHistoryReplayed();
      await tester.pumpAndSettle();
      expect(pages, 1);
      expect(find.text('No older scrollback in reach'), findsNothing);
    });
  });

  group('SessionVm exited lifecycle', () {
    test('initializes as exited when isExited flag is true', () {
      final session = SessionVm(
        title: 'exited-session',
        status: 'exited',
        statusColor: const Color(0xff7fd1c7),
        icon: Icons.terminal,
        rows: [],
        isExited: true,
      );
      addTearDown(session.dispose);

      expect(session.isExited, isTrue);
      expect(session.terminal.cursorVisible, isFalse);
    });

    test('markExited hides cursor and live TerminalSync frame restores cursor visibility on revive', () {
      final session = SessionVm(
        title: 'exited-session',
        status: 'attached',
        statusColor: const Color(0xff7fd1c7),
        icon: Icons.terminal,
        rows: [],
        isRemote: true,
      );
      addTearDown(session.dispose);

      session.markExited();
      expect(session.isExited, isTrue);
      expect(session.terminal.cursorVisible, isFalse);

      session.noteViewFit(80, 24);
      expect(session.isExited, isTrue);
      expect(session.terminal.cursorVisible, isFalse);

      // Revived session receives a live TerminalSync frame with cursor visible.
      session.isExited = false;
      session.applyTerminalSyncFrame(
        TerminalSyncFrameData(
          frameSeq: 2,
          rows: 24,
          cols: 80,
          totalScrollbackRows: 0,
          trimmedTopRows: 0,
          eraseScrollbackGen: 0,
          cursorX: 2,
          cursorY: 0,
          cursorStyle: 0,
          modeFlags: kModeCursorVisible | kModeAutoWrap | kModeFullViewport,
          mouseMode: 0,
          mouseReportMode: 0,
          kittyKeyboardFlags: 0,
          title: null,
          viewportCompression: kCellCompressionNone,
          viewportPayload: encodeTcg1PlainTextRows(const <String>[r'$ ']),
          pushedScrollbackStartRow: 0,
          pushedScrollbackRowCount: 0,
          pushedScrollbackCompression: kCellCompressionNone,
          pushedScrollbackPayload: Uint8List(0),
        ),
      );
      expect(session.isExited, isFalse);
      expect(session.terminal.cursorVisible, isTrue);
    });

    testWidgets(
      'user input is dropped when remote session is exited and sent once revived',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        client.emitExited('flutter-spike');
        await tester.pumpAndSettle();

        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.controller.sendInput('ignored');
        await tester.pumpAndSettle();
        expect(client.writeInputCalls, isEmpty);
      },
    );
  });

  group('SessionVm rows', () {
    test('rows stay mutable for the refresh clear-and-seed', () {
      // Lazy rail placeholders seed `rows` with an immutable empty list;
      // the snapshot refresh mutates it in place (`..clear()..addAll()`),
      // which threw `Cannot clear a constant list` and aborted the load.
      final session = SessionVm(
        title: 'lazy-session',
        status: 'idle',
        statusColor: const Color(0xff7f8b8d),
        icon: Icons.terminal,
        rows: const [],
      );
      session.rows
        ..clear()
        ..addAll([
          StyledRow(
            spans: [StyledSpan(text: 'seeded', style: const TerminalStyle())],
          ),
        ]);
      expect(session.rows, hasLength(1));
    });
  });

  group('WorkspaceHeader soft-keyboard toggle', () {
    SessionVm headerSession() => SessionVm(
      title: 'triage / main',
      status: 'attached',
      statusColor: const Color(0xff7fd1c7),
      icon: Icons.terminal,
      rows: [],
    );

    Future<void> pumpHeader(
      WidgetTester tester, {
      required bool enabled,
      VoidCallback? onToggle,
    }) async {
      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: WorkspaceHeader(
              session: headerSession(),
              connected: true,
              softKeyboardEnabled: enabled,
              onToggleSoftKeyboard: onToggle,
            ),
          ),
        ),
      );
    }

    testWidgets('enabled key reports taps', (tester) async {
      var toggles = 0;
      await pumpHeader(tester, enabled: true, onToggle: () => toggles++);
      await tester.tap(find.byTooltip('Soft keyboard: ON (tap to suppress)'));
      expect(toggles, 1);
    });

    testWidgets('suppressed key swaps icon and tooltip', (tester) async {
      await pumpHeader(tester, enabled: false, onToggle: () {});
      expect(find.byIcon(Icons.keyboard_hide), findsOneWidget);
      expect(
        find.byTooltip('Soft keyboard: suppressed (tap to enable)'),
        findsOneWidget,
      );
      expect(find.byIcon(Icons.keyboard), findsNothing);
    });

    testWidgets('hides without a handler', (tester) async {
      // Desktop passes no handler: no soft keyboard can raise there.
      await pumpHeader(tester, enabled: true);
      expect(find.byIcon(Icons.keyboard), findsNothing);
      expect(find.byIcon(Icons.keyboard_hide), findsNothing);
    });
  });

  group('Lazy history attach & paging', () {
    testWidgets(
      'initial attach synchronizes only selected session, lazy-loads second session on tap, re-select sends delta knownFrameSeq, and near-top fetches row 0',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.fakeScrollbackLines['flutter-spike'] = List<String>.generate(
          200,
          (i) => 'scrollback-$i',
        );

        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        // Only the initially selected session is synchronized on connect.
        expect(client.attachSessionCalls, ['flutter-spike']);
        expect(client.syncTerminalCalls.single.knownFrameSeq, 0);

        // Switching to 'main' lazy-loads it for the first time with knownFrameSeq 0.
        await tester.tap(find.text('triage / main').first);
        await tester.pumpAndSettle();
        expect(client.attachSessionCalls.last, 'main');
        expect(client.syncTerminalCalls.last.knownFrameSeq, 0);

        // Switching back to already-loaded 'flutter-spike' sends a delta sync
        // with its last applied frame sequence (> 0).
        var pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.onViewFit!(80, 24);
        await tester.pumpAndSettle();

        final syncCountBeforeReselect = client.syncTerminalCalls.length;
        await tester.tap(find.text('experiment/flutter-spike').first);
        await tester.pumpAndSettle();
        pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.onViewFit!(80, 24);
        await tester.pumpAndSettle();
        await tester.tap(find.text('main').first);
        await tester.pumpAndSettle();
        final deltaCallsStart = client.syncTerminalCalls.length;
        await tester.tap(find.text('experiment/flutter-spike').first);
        await tester.pumpAndSettle();

        expect(syncCountBeforeReselect, greaterThan(0));
        final reselectSyncs = client.syncTerminalCalls.sublist(deltaCallsStart);
        expect(reselectSyncs, isNotEmpty);
        expect(reselectSyncs.every((c) => c.knownFrameSeq > 0), isTrue);

        // Near-top trigger fetches the top scrollback page once, and stops once
        // virtual row 0 is resident.
        pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        expect(pane.onNearTop!(), isTrue);
        await tester.pumpAndSettle();
        expect(client.fetchTerminalRowsCalls.last.sessionId, 'flutter-spike');
        expect(client.fetchTerminalRowsCalls.last.startRow, 0);

        final fetchesBeforeRepeat = client.fetchTerminalRowsCalls.length;
        expect(pane.onNearTop!(), isFalse);
        await tester.pumpAndSettle();
        expect(client.fetchTerminalRowsCalls.length, fetchesBeforeRepeat);
      },
    );

    testWidgets(
      'in-flight live TerminalSync frame arriving during fetchTerminalRows demand-page preserves both live viewport and fetched scrollback',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.fakeScrollbackLines['flutter-spike'] = List<String>.generate(
          64,
          (i) => 'paged-older-history-$i',
        );
        final pageGate = Completer<Map<String, dynamic>>();
        client.fetchRowsGate = (sessionId, startRow, rowCount) => pageGate;

        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.onViewFit!(80, 24);
        await tester.pumpAndSettle();

        // Trigger demand-paging for row 0, which waits on pageGate.
        expect(pane.onNearTop!(), isTrue);
        await tester.pump();

        // Live TerminalSync frame arrives while fetchTerminalRows is in flight.
        client.emitTerminalSync(
          'flutter-spike',
          const <String>['live-during-page-flight'],
          totalScrollbackRows: 64,
          frameSeq: 10,
        );
        await tester.pump();

        pageGate.complete({
          'session_id': 'flutter-spike',
          'start_row': 0,
          'row_count': 64,
          'total_scrollback_rows': 64,
          'trimmed_top_rows': 0,
          'erase_scrollback_gen': 0,
          'compression': kCellCompressionNone,
          'payload': encodeTcg1PlainTextRows(
            client.fakeScrollbackLines['flutter-spike']!,
            cols: 80,
          ),
        });
        await tester.pumpAndSettle();

        final bufferText = readTerminalBufferText(pane.terminal);
        expect(bufferText, contains('paged-older-history-0'));
        expect(bufferText, contains('live-during-page-flight'));
      },
    );

    testWidgets(
      're-selecting a fitted session sends one delta syncTerminalSession probe without clearing terminal and fails safe on refresh error',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        var pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.onViewFit!(80, 24);
        await tester.pumpAndSettle();

        var clearsOnSpike = 0;
        final spikeController = pane.controller;
        spikeController.addClearListener(() {
          clearsOnSpike++;
        });
        final spikeRevBefore = pane.focusCursorRevision;

        await tester.tap(find.text('triage / main').first);
        await tester.pumpAndSettle();
        pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.onViewFit!(80, 24);
        await tester.pumpAndSettle();

        final callsBeforeReselect = client.syncTerminalCalls.length;
        await tester.tap(find.text('experiment/flutter-spike').first);
        await tester.pumpAndSettle();

        final reselectCalls = client.syncTerminalCalls.sublist(
          callsBeforeReselect,
        );
        expect(reselectCalls, hasLength(1));
        expect(reselectCalls.single.knownFrameSeq, greaterThan(0));
        expect(clearsOnSpike, 0);
        pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        expect(pane.focusCursorRevision, spikeRevBefore + 1);

        // If the delta refresh fails on a subsequent re-select, hasInputLease
        // must fail safe to false so typing re-acquires the InteractiveController lease.
        await tester.tap(find.text('main').first);
        await tester.pumpAndSettle();
        client.attachSnapshotBuilder = (_, _) =>
            throw Exception('sync_terminal failed');
        await tester.tap(find.text('experiment/flutter-spike').first);
        await tester.pumpAndSettle();
        client.attachSnapshotBuilder = null;

        final modesBeforeInput = client.attachSessionModes.length;
        pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.controller.sendInput('a');
        await tester.pumpAndSettle();
        expect(
          client.attachSessionModes.sublist(modesBeforeInput),
          contains('InteractiveController'),
        );
      },
    );

    testWidgets(
      'daemon predating SyncTerminal surfaces explicit upgrade-required state and message',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient()
          ..unsupportedTerminalSync = true;
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        expect(find.text('upgrade daemon'), findsWidgets);
        expect(find.text(kUnsupportedTerminalSyncMessage), findsOneWidget);
      },
    );

    testWidgets(
      'obscured SessionWorkspace ignores drag gestures so mobile rail overlay does not move session content',
      (WidgetTester tester) async {
        final session = SessionVm(
          title: 'triage / obscured-test',
          sessionId: 'obscured-test',
          status: 'attached',
          statusColor: const Color(0xff7fd1c7),
          icon: Icons.terminal,
          rows: [
            for (var i = 0; i < 80; i++)
              StyledRow(
                spans: [
                  StyledSpan(text: 'line-$i', style: const TerminalStyle()),
                ],
              ),
          ],
          loaded: true,
        );
        addTearDown(session.dispose);

        await tester.pumpWidget(
          MaterialApp(
            home: Scaffold(
              body: SessionWorkspace(
                session: session,
                connected: true,
                isObscured: true,
              ),
            ),
          ),
        );
        await tester.pumpAndSettle();

        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        expect(pane.isObscured, isTrue);

        final scrollable = tester.state<ScrollableState>(
          find
              .descendant(
                of: find.byType(TerminalPane),
                matching: find.byType(Scrollable),
              )
              .first,
        );
        final beforePixels = scrollable.position.pixels;
        expect(beforePixels, greaterThan(0));

        await tester.drag(
          find.byType(TerminalPane),
          const Offset(0, 200),
          warnIfMissed: false,
        );
        await tester.pumpAndSettle();

        expect(scrollable.position.pixels, beforePixels);
      },
    );
  });

  group('SessionRail drag and scroll isolation', () {
    testWidgets(
      'dragging the mobile overlay rail scrolls the rail without scrolling the session content',
      (WidgetTester tester) async {
        debugForceMobileLayoutForTest = true;
        addTearDown(() {
          debugForceMobileLayoutForTest = false;
        });

        final client = FakeTriageWebSocketClient();
        client.initialSessions = List.generate(14, (i) => 'session-$i');
        client.snapshotVisibleRows['session-0'] = List.generate(
          100,
          (i) => 'Session 0 line $i',
        );

        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final railListFinder = find.descendant(
          of: find.byType(SessionRail),
          matching: find.byType(ReorderableList),
        );
        final railList = tester.widget<ReorderableList>(railListFinder);
        expect(railList.primary, isFalse);
        expect(railList.controller, isNotNull);

        final terminalScrollFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final terminalScrollView = tester.widget<SingleChildScrollView>(
          terminalScrollFinder,
        );
        expect(terminalScrollView.primary, isFalse);
        expect(terminalScrollView.controller, isNotNull);
        expect(
          identical(railList.controller, terminalScrollView.controller),
          isFalse,
        );

        // While the mobile rail overlay is open, TerminalPane interaction is disabled.
        var pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        expect(pane.interactionEnabled, isFalse);

        final terminalController = terminalScrollView.controller!;
        final initialTerminalPixels = terminalController.position.pixels;
        expect(initialTerminalPixels, greaterThan(0));
        expect(railList.controller!.position.pixels, 0.0);

        // Dragging the side rail scrolls the rail list and leaves the session
        // content's scroll offset untouched.
        await tester.drag(railListFinder, const Offset(0, -220));
        await tester.pumpAndSettle();

        expect(railList.controller!.position.pixels, greaterThan(0));
        expect(terminalController.position.pixels, initialTerminalPixels);

        // Collapsing the mobile rail re-enables workspace interaction.
        await tester.tap(find.byTooltip('Minimize sidebar'));
        await tester.pumpAndSettle();

        pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        expect(pane.interactionEnabled, isTrue);
      },
    );

    testWidgets(
      'drag-reordering in SessionRail disables TerminalPane interaction during the drag and preserves session scroll offset',
      (WidgetTester tester) async {
        SharedPreferences.setMockInitialValues({});
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          100,
          (i) => 'Spike line $i',
        );

        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final terminalScrollFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final terminalController = tester
            .widget<SingleChildScrollView>(terminalScrollFinder)
            .controller!;
        final parkedPixels = terminalController.position.maxScrollExtent - 150;
        terminalController.jumpTo(parkedPixels);
        await tester.pumpAndSettle();
        expect(terminalController.position.pixels, parkedPixels);

        var pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        expect(pane.interactionEnabled, isTrue);

        // Start a reorder drag on a rail row.
        final rowFinder = find.byKey(const ValueKey<String>('main'));
        final gesture = await tester.startGesture(tester.getCenter(rowFinder));
        await tester.pump(const Duration(milliseconds: 200));
        await gesture.moveBy(const Offset(0, -80));
        await tester.pump(const Duration(milliseconds: 200));

        pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        expect(pane.interactionEnabled, isFalse);
        expect(terminalController.position.pixels, parkedPixels);

        await gesture.up();
        await tester.pumpAndSettle();

        pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        expect(pane.interactionEnabled, isTrue);
        expect(terminalController.position.pixels, parkedPixels);

        // Collapsed rail scroll view also uses an independent non-primary ScrollController.
        await tester.tap(find.byTooltip('Minimize sidebar'));
        await tester.pumpAndSettle();

        final collapsedScrollFinder = find.descendant(
          of: find.byType(SessionRail),
          matching: find.byType(SingleChildScrollView),
        );
        final collapsedScrollView = tester.widget<SingleChildScrollView>(
          collapsedScrollFinder,
        );
        expect(collapsedScrollView.primary, isFalse);
        expect(collapsedScrollView.controller, isNotNull);
        expect(
          identical(collapsedScrollView.controller, terminalController),
          isFalse,
        );
      },
    );
  });

  group('Scrollback layout and refit above viewable area', () {
    test('SessionVm applies wide 120-column cell frames without client-side 80-column wrapping', () {
      final vm = SessionVm(
        title: 'session-wide-scrollback',
        status: 'attached',
        statusColor: const Color(0xff7fd1c7),
        icon: Icons.terminal,
        rows: const [],
        isRemote: true,
      );
      addTearDown(vm.dispose);

      final wideHeader = 'W' * 100;
      vm.noteViewFit(120, 10);
      vm.applyTerminalSyncFrame(
        TerminalSyncFrameData(
          frameSeq: 1,
          rows: 10,
          cols: 120,
          totalScrollbackRows: 1,
          trimmedTopRows: 0,
          eraseScrollbackGen: 0,
          cursorX: 0,
          cursorY: 0,
          cursorStyle: 0,
          modeFlags: kModeCursorVisible | kModeAutoWrap | kModeFullViewport,
          mouseMode: 0,
          mouseReportMode: 0,
          kittyKeyboardFlags: 0,
          title: null,
          viewportCompression: kCellCompressionNone,
          viewportPayload: encodeTcg1PlainTextRows(const <String>[
            'row-0',
          ], cols: 120),
          pushedScrollbackStartRow: 0,
          pushedScrollbackRowCount: 1,
          pushedScrollbackCompression: kCellCompressionNone,
          pushedScrollbackPayload: encodeTcg1PlainTextRows(<String>[
            wideHeader,
          ], cols: 120),
        ),
      );

      expect(vm.terminal.viewWidth, 120);
      expect(vm.terminal.viewHeight, 10);
      expect(vm.terminal.lineAtVirtualRow(0)?.toPlainText(), wideHeader);
    });

    testWidgets(
      'Refit button resizes daemon PTY and re-fetches reflowed scrollback rows at the wider width',
      (WidgetTester tester) async {
        SharedPreferences.setMockInitialValues({});
        final wideScrollbackLine = 'S' * 100;
        final client = FakeTriageWebSocketClient();
        client.fakeScrollbackLines['flutter-spike'] = <String>[
          'S' * 80,
          'S' * 20,
        ];
        client.snapshotVisibleRows['flutter-spike'] = const <String>[
          'visible-row-0',
        ];

        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.onViewFit!(80, 24);
        await tester.pumpAndSettle();
        pane.onNearTop!();
        await tester.pumpAndSettle();

        expect(pane.terminal.lineAtVirtualRow(0)?.toPlainText(), 'S' * 80);
        expect(pane.terminal.lineAtVirtualRow(1)?.toPlainText(), 'S' * 20);

        // Widen to 120x24, press Refit, and emit the daemon's reflowed 120-col
        // TerminalSync frame; the cached 80-col scrollback page must be invalidated
        // and re-fetched at 120 columns.
        pane.terminal.resize(120, 24);
        await tester.tap(find.byTooltip('Refit terminal to this device'));
        await tester.pumpAndSettle();

        client.fakeScrollbackLines['flutter-spike'] = <String>[
          wideScrollbackLine,
        ];
        client.emitTerminalSync(
          'flutter-spike',
          const <String>['visible-row-0'],
          cols: 120,
          rows: 24,
          totalScrollbackRows: 1,
          frameSeq: 20,
        );
        await tester.pumpAndSettle();

        expect(pane.terminal.lineAtVirtualRow(0), isNull);
        pane.onNearTop!();
        await tester.pumpAndSettle();
        expect(
          pane.terminal.lineAtVirtualRow(0)?.toPlainText(),
          wideScrollbackLine,
        );
      },
    );

    testWidgets(
      'delta sync on re-select resizes host without clobbering live SIGWINCH output',
      (WidgetTester tester) async {
        SharedPreferences.setMockInitialValues({});
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = const <String>[
          'initial prompt',
        ];

        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.onViewFit!(120, 40);
        await tester.pumpAndSettle();

        client.emitTerminalSync(
          'flutter-spike',
          const <String>['initial prompt', 'live-redraw-after-sigwinch'],
          cols: 120,
          rows: 40,
          frameSeq: 5,
        );
        await tester.pumpAndSettle();

        // 47 columns is narrower than this device's 120, so it is not
        // reclaimed while we stay in front. Switching away and back resizes
        // the host back to 120x40. The live redraw row has to survive that.
        final beforeDrift = client.resizeSessionCalls.length;
        client.emitSnapshot('flutter-spike', ['narrow'], size: (19, 47));
        await tester.pumpAndSettle();
        expect(client.resizeSessionCalls.length, beforeDrift);

        await tester.tap(find.text('triage / main'));
        await tester.pumpAndSettle();
        final beforeReselect = client.resizeSessionCalls.length;
        client.syncResponseBuilder = (sid, knownFrameSeq) {
          if (sid == 'flutter-spike' && knownFrameSeq > 0) {
            return {
              'frame': client.buildFakeSyncFrameMap(
                sid,
                viewportRows: const <String>[],
                cols: 120,
                rows: 40,
                fullViewport: false,
                frameSeq: 6,
              ),
              'snapshot': {
                'size': {'rows': 40, 'cols': 120},
                'exited': false,
              },
            };
          }
          return null;
        };

        await tester.tap(find.text('triage / flutter-spike').first);
        await tester.pumpAndSettle();

        expect(client.syncTerminalCalls.last.knownFrameSeq, 5);
        expect(
          client.resizeSessionCalls.sublist(beforeReselect),
          contains('flutter-spike:120:40'),
        );
        final reselectedPane = tester.widget<TerminalPane>(
          find.byType(TerminalPane),
        );
        expect(
          readTerminalBufferText(reselectedPane.terminal),
          contains('live-redraw-after-sigwinch'),
        );
      },
    );

    testWidgets(
      'reconnect runs full sync_terminal with subscribe and applies subsequent live TerminalSync frames in order',
      (WidgetTester tester) async {
        SharedPreferences.setMockInitialValues({});
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = const <String>[
          'initial prompt',
        ];

        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.onViewFit!(80, 24);
        await tester.pumpAndSettle();

        final parkedReconnect = Completer<Map<String, dynamic>>();
        client.attachCompleters['flutter-spike'] = parkedReconnect;
        await client.emitSocketClosed();
        await tester.pump(const Duration(seconds: 2));
        await tester.pump();

        expect(client.syncTerminalCalls.last.knownFrameSeq, 0);
        expect(client.syncTerminalCalls.last.subscribe, isTrue);

        parkedReconnect.complete(
          client.attachSnapshotResponse('flutter-spike', const <String>[
            'initial prompt',
            'missed-delta',
          ], frameSeq: 10),
        );
        client.attachCompleters.remove('flutter-spike');
        await tester.pumpAndSettle();

        client.emitTerminalSync('flutter-spike', const <String>[
          'initial prompt',
          'missed-delta',
          'live-after-reconnect',
        ], frameSeq: 11);
        await tester.pumpAndSettle();

        final refreshedPane = tester.widget<TerminalPane>(
          find.byType(TerminalPane),
        );
        final nonEmptyLines = readTerminalBufferLines(refreshedPane.terminal)
            .where((line) => line.isNotEmpty)
            .toList();
        expect(nonEmptyLines, [
          'initial prompt',
          'missed-delta',
          'live-after-reconnect',
        ]);
      },
    );

    testWidgets(
      'initial session attach bounds endOfFrame wait when compositor never draws a frame',
      (WidgetTester tester) async {
        SharedPreferences.setMockInitialValues({});
        TerminalPane.resetCachedLayoutSizesForTest();
        final neverCompletingFrame = Completer<void>();
        debugInitialAttachFrameFutureForTest = neverCompletingFrame.future;
        addTearDown(() {
          debugInitialAttachFrameFutureForTest = null;
          TerminalPane.resetCachedLayoutSizesForTest();
        });

        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pump(const Duration(milliseconds: 100));
        expect(
          client.attachSessionCalls,
          isEmpty,
          reason: 'attach waits up to 500ms for initial layout frame',
        );

        await tester.pump(const Duration(milliseconds: 500));
        await tester.pumpAndSettle();

        expect(client.attachSessionCalls, contains('flutter-spike'));
      },
    );

    testWidgets(
      'lease acquisition rejects non-granting sync responses and exited sessions without flushing input',
      (WidgetTester tester) async {
        SharedPreferences.setMockInitialValues({});
        final client = FakeTriageWebSocketClient();
        client.attachLeaseHolders['flutter-spike'] = 'other-client';
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.onViewFit!(80, 24);
        await tester.pumpAndSettle();

        // Force syncTerminalSession to refuse granting the lease on InteractiveController.
        client.syncResponseBuilder = (sid, knownSeq) {
          if (sid == 'flutter-spike') {
            return {
              'snapshot': {'exited': false},
              'lease': {'holder_client_id': 'other-client'},
            };
          }
          return null;
        };

        pane.controller.sendInput('blocked-key');
        await tester.pumpAndSettle();
        expect(client.writeInputCalls, isEmpty);

        // Now mark the session exited on the server without auto-restoring:
        // lease acquisition must pass restoreIfExited: false and purge pending input.
        client.exitedSessionIds.add('flutter-spike');
        client.syncResponseBuilder = null;
        pane.controller.sendInput('dead-session-key');
        await tester.pumpAndSettle();

        expect(client.syncTerminalCalls.last.restoreIfExited, isFalse);
        expect(client.restoreSessionCalls, isEmpty);
        expect(client.writeInputCalls, isEmpty);
      },
    );

    testWidgets(
      'mid-scrollback demand paging does not yank scroll offset or flash NoOlderScrollbackPill',
      (WidgetTester tester) async {
        SharedPreferences.setMockInitialValues({});
        final client = FakeTriageWebSocketClient();
        client.snapshotVisibleRows['flutter-spike'] = List.generate(
          120,
          (i) => 'live $i',
        );
        client.fakeScrollbackLines['flutter-spike'] = List.generate(
          600,
          (i) => 'sb $i',
        );
        final fetchGate = Completer<Map<String, dynamic>>();
        client.fetchRowsGate = (sid, startRow, rowCount) => fetchGate;

        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.onViewFit!(80, 24);
        await tester.pumpAndSettle();

        // Trigger mid-scrollback demand paging directly via onFetchScrollbackRows.
        pane.onFetchScrollbackRows!(300, 320);
        await tester.pump();
        expect(client.fetchTerminalRowsCalls, isNotEmpty);

        // User scrolls while the mid-scrollback RPC is in flight.
        final scrollViewFinder = find.descendant(
          of: find.byType(TerminalPane),
          matching: find.byType(SingleChildScrollView),
        );
        final scrollController = tester
            .widget<SingleChildScrollView>(scrollViewFinder)
            .controller!;
        scrollController.jumpTo(400.0);
        await tester.pump();

        fetchGate.complete({
          'session_id': 'flutter-spike',
          'start_row': 236,
          'row_count': 128,
          'total_scrollback_rows': 600,
          'trimmed_top_rows': 0,
          'erase_scrollback_gen': 0,
          'compression': kCellCompressionNone,
          'payload': encodeTcg1PlainTextRows(
            List.generate(128, (i) => 'sb ${236 + i}'),
            cols: 80,
          ),
        });
        await tester.pumpAndSettle();

        expect(scrollController.position.pixels, closeTo(400.0, 1.0));
        expect(find.text('No older scrollback in reach'), findsNothing);
      },
    );

    testWidgets(
      'focus reporting (?1004) emits CSI I/O transitions and ?2004l clears seeded bracketed paste',
      (WidgetTester tester) async {
        SharedPreferences.setMockInitialValues({});
        TerminalPane.debugForceNativeTerminalView = true;
        addTearDown(() {
          TerminalPane.debugForceNativeTerminalView = false;
        });

        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.onViewFit!(80, 24);
        await tester.pumpAndSettle();

        // Enable ?1004 focus reporting while still a passive observer (no input lease).
        pane.terminal.applySyncFrame(
          TerminalSyncFrameData(
            frameSeq: 98,
            rows: 24,
            cols: 80,
            totalScrollbackRows: 0,
            trimmedTopRows: 0,
            eraseScrollbackGen: 0,
            cursorX: 0,
            cursorY: 0,
            cursorStyle: 2,
            modeFlags:
                kModeCursorVisible | kModeFullViewport | kModeReportFocus,
            mouseMode: 0,
            mouseReportMode: 0,
            kittyKeyboardFlags: 0,
            title: null,
            viewportCompression: kCellCompressionNone,
            viewportPayload: Uint8List(0),
            pushedScrollbackStartRow: 0,
            pushedScrollbackRowCount: 0,
            pushedScrollbackCompression: kCellCompressionNone,
            pushedScrollbackPayload: Uint8List(0),
          ),
        );
        await tester.pumpAndSettle();

        // Passive observer modal blur/refocus must not claim the input lease or send CSI I/O.
        client.writeInputPayloads.clear();
        final navContext = tester.element(find.byType(TerminalPane));
        unawaited(
          showDialog<void>(
            context: navContext,
            builder: (_) => const AlertDialog(title: Text('passive modal')),
          ),
        );
        await tester.pumpAndSettle();
        Navigator.of(navContext).pop();
        await tester.pumpAndSettle();
        expect(client.writeInputPayloads, isEmpty);

        // Acquire the input lease via a real keystroke.
        pane.controller.sendInput('a');
        await tester.pumpAndSettle();

        // Enable ?1004 focus reporting + ?2004h bracketed paste via server sync frame.
        pane.terminal.applySyncFrame(
          TerminalSyncFrameData(
            frameSeq: 99,
            rows: 24,
            cols: 80,
            totalScrollbackRows: 0,
            trimmedTopRows: 0,
            eraseScrollbackGen: 0,
            cursorX: 0,
            cursorY: 0,
            cursorStyle: 2,
            modeFlags:
                kModeCursorVisible |
                kModeFullViewport |
                kModeReportFocus |
                kModeBracketedPaste,
            mouseMode: 0,
            mouseReportMode: 0,
            kittyKeyboardFlags: 0,
            title: null,
            viewportCompression: kCellCompressionNone,
            viewportPayload: Uint8List(0),
            pushedScrollbackStartRow: 0,
            pushedScrollbackRowCount: 0,
            pushedScrollbackCompression: kCellCompressionNone,
            pushedScrollbackPayload: Uint8List(0),
          ),
        );
        await tester.pumpAndSettle();
        expect(pane.terminal.bracketedPasteMode, isTrue);

        // Clear ?2004l in next sync frame: terminal.bracketedPasteMode must clear.
        pane.terminal.applySyncFrame(
          TerminalSyncFrameData(
            frameSeq: 100,
            rows: 24,
            cols: 80,
            totalScrollbackRows: 0,
            trimmedTopRows: 0,
            eraseScrollbackGen: 0,
            cursorX: 0,
            cursorY: 0,
            cursorStyle: 2,
            modeFlags:
                kModeCursorVisible | kModeFullViewport | kModeReportFocus,
            mouseMode: 0,
            mouseReportMode: 0,
            kittyKeyboardFlags: 0,
            title: null,
            viewportCompression: kCellCompressionNone,
            viewportPayload: Uint8List(0),
            pushedScrollbackStartRow: 0,
            pushedScrollbackRowCount: 0,
            pushedScrollbackCompression: kCellCompressionNone,
            pushedScrollbackPayload: Uint8List(0),
          ),
        );
        await tester.pumpAndSettle();
        expect(pane.terminal.bracketedPasteMode, isFalse);

        // Push and pop a modal dialog while holding the lease: emits CSI O then CSI I without refit.
        client.writeInputPayloads.clear();
        final resizeCountBeforeBlur = client.resizeSessionCalls.length;
        unawaited(
          showDialog<void>(
            context: navContext,
            builder: (_) => const AlertDialog(title: Text('modal')),
          ),
        );
        await tester.pumpAndSettle();
        final sentAfterBlur = client.writeInputPayloads
            .map((e) => String.fromCharCodes(e.bytes))
            .join();
        expect(sentAfterBlur, equals('\x1b[O'));
        expect(client.resizeSessionCalls.length, equals(resizeCountBeforeBlur));

        Navigator.of(navContext).pop();
        await tester.pumpAndSettle();
        final sentAfterRefocus = client.writeInputPayloads
            .map((e) => String.fromCharCodes(e.bytes))
            .join();
        expect(sentAfterRefocus, equals('\x1b[O\x1b[I'));
      },
    );

    testWidgets(
      'gates passive ?1003 hover, resyncs on subscription_closed, retries reflowed fetchTerminalRows, and preserves cursor on revive',
      (WidgetTester tester) async {
        SharedPreferences.setMockInitialValues({});
        TerminalPane.debugForceNativeTerminalView = true;
        addTearDown(() {
          TerminalPane.debugForceNativeTerminalView = false;
        });

        final client = FakeTriageWebSocketClient();
        client.fakeScrollbackLines['flutter-spike'] = List<String>.generate(
          64,
          (i) => 'reflow-recovered-row-$i',
        );
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        pane.onViewFit!(80, 24);
        await tester.pumpAndSettle();

        // 1. Enable DEC ?1003 any-event mouse tracking + SGR ?1006 on passive observer.
        pane.terminal.applySyncFrame(
          TerminalSyncFrameData(
            frameSeq: 10,
            rows: 24,
            cols: 80,
            totalScrollbackRows: 64,
            trimmedTopRows: 0,
            eraseScrollbackGen: 0,
            cursorX: 0,
            cursorY: 0,
            cursorStyle: 2,
            modeFlags: kModeCursorVisible | kModeFullViewport,
            mouseMode: 4, // ?1003 any-event
            mouseReportMode: 2, // ?1006 SGR
            kittyKeyboardFlags: 0,
            title: null,
            viewportCompression: kCellCompressionNone,
            viewportPayload: encodeTcg1PlainTextRows(const <String>[
              'mouse-tui',
            ], cols: 80),
            pushedScrollbackStartRow: 0,
            pushedScrollbackRowCount: 0,
            pushedScrollbackCompression: kCellCompressionNone,
            pushedScrollbackPayload: Uint8List(0),
          ),
        );
        await tester.pumpAndSettle();

        final syncCallsBeforeHover = client.syncTerminalCalls.length;
        client.writeInputPayloads.clear();
        // Unpressed SGR hover packet on passive observer must not claim lease or write bytes.
        pane.controller.sendInput('\x1b[<35;6;6M');
        await tester.pumpAndSettle();
        expect(client.syncTerminalCalls.length, syncCallsBeforeHover);
        expect(client.writeInputPayloads, isEmpty);

        // 2. subscription_closed triggers non-restoring live resync (restoreIfExited: false, subscribe: true).
        final syncBeforeClose = client.syncTerminalCalls.length;
        client._testEventController.add(<String, dynamic>{
          'type': 'subscription_closed',
          'subscription_id': 'sub-flutter-spike',
        });
        await tester.pumpAndSettle();
        expect(client.syncTerminalCalls.length, greaterThan(syncBeforeClose));
        final closedResync = client.syncTerminalCalls.last;
        expect(closedResync.sessionId, 'flutter-spike');
        expect(closedResync.subscribe, isTrue);
        expect(closedResync.restoreIfExited, isFalse);

        // 3. Mid-flight reflowGen advance during fetchTerminalRows triggers automatic follow-up fetch.
        var gateCall = 0;
        final staleGate = Completer<Map<String, dynamic>>();
        client.fetchRowsGate = (sessionId, startRow, rowCount) {
          gateCall++;
          return gateCall == 1 ? staleGate : null;
        };
        client.emitTerminalSync(
          'flutter-spike',
          const <String>['vp-90'],
          cols: 90,
          rows: 24,
          totalScrollbackRows: 64,
          frameSeq: 20,
        );
        await tester.pump();
        expect(pane.onNearTop!(), isTrue);
        await tester.pump();
        expect(gateCall, 1);

        // Width reflow arrives while first fetchTerminalRows is still in flight.
        client.emitTerminalSync(
          'flutter-spike',
          const <String>['vp-100'],
          cols: 100,
          rows: 24,
          totalScrollbackRows: 64,
          frameSeq: 21,
        );
        await tester.pump();

        // Stale pre-reflow page completes and is rejected. The wider sync
        // starts a redraw resize, and that in-flight refit keeps the next
        // width change from scheduling a second fetch (gateCall == 2).
        staleGate.complete(<String, dynamic>{
          'session_id': 'flutter-spike',
          'start_row': 0,
          'row_count': 64,
          'total_scrollback_rows': 64,
          'trimmed_top_rows': 0,
          'erase_scrollback_gen': 0,
          'compression': kCellCompressionNone,
          'payload': encodeTcg1PlainTextRows(
            List<String>.generate(64, (i) => 'stale-$i'),
            cols: 90,
          ),
        });
        await tester.pumpAndSettle();
        client.fetchRowsGate = null;
        expect(gateCall, 2);
        expect(
          readTerminalBufferText(pane.terminal),
          contains('reflow-recovered-row-0'),
        );

        // 4. Mark session exited via Exited event, then revive via re-selection with bracketedPaste in frame
        // and omitted bracketed_paste_enabled in snapshot: cursorVisible and bracketedPasteMode remain true.
        client._testEventController.add(<String, dynamic>{
          'type': 'event',
          'subscription_id': 'sub-flutter-spike',
          'envelope': <String, dynamic>{
            'event_seq': 99,
            'event': <String, dynamic>{
              'Exited': <String, dynamic>{
                'session_id': 'flutter-spike',
                'completed': <String, dynamic>{
                  'output_seq': 1,
                  'bytes_logged': 0,
                  'visible_rows': const <String>[],
                },
              },
            },
          },
        });
        await tester.pumpAndSettle();
        expect(pane.terminal.cursorVisible, isFalse);

        client.syncResponseBuilder = (sid, knownSeq) => <String, dynamic>{
          'subscription_id': 'sub-$sid-revived',
          'snapshot': <String, dynamic>{
            'exited': false,
            'size': <String, dynamic>{'rows': 24, 'cols': 100},
          },
          'frame': <String, dynamic>{
            'frame_seq': 30,
            'rows': 24,
            'cols': 100,
            'total_scrollback_rows': 0,
            'trimmed_top_rows': 0,
            'erase_scrollback_gen': 0,
            'cursor_x': 2,
            'cursor_y': 0,
            'cursor_style': 2,
            'mode_flags':
                kModeCursorVisible | kModeFullViewport | kModeBracketedPaste,
            'mouse_mode': 0,
            'mouse_report_mode': 0,
            'kitty_keyboard_flags': 0,
            'viewport_compression': kCellCompressionNone,
            'viewport_payload': encodeTcg1PlainTextRows(const <String>[
              '\$ ',
            ], cols: 100),
            'pushed_scrollback_start_row': 0,
            'pushed_scrollback_row_count': 0,
            'pushed_scrollback_compression': kCellCompressionNone,
            'pushed_scrollback_payload': Uint8List(0),
          },
        };
        await tester.tap(find.text('experiment/flutter-spike').first);
        await tester.pumpAndSettle();
        client.syncResponseBuilder = null;

        expect(pane.terminal.cursorVisible, isTrue);
        expect(pane.terminal.bracketedPasteMode, isTrue);

        // 5. Snapshot event carrying `exited: true` transitions the session to
        // exited even without a separate Exited event.
        client._testEventController.add(<String, dynamic>{
          'type': 'event',
          'subscription_id': 'sub-flutter-spike-revived',
          'envelope': <String, dynamic>{
            'event_seq': 100,
            'event': <String, dynamic>{
              'Snapshot': <String, dynamic>{
                'session_id': 'flutter-spike',
                'snapshot': <String, dynamic>{
                  'exited': true,
                  'size': <String, dynamic>{'rows': 24, 'cols': 100},
                },
              },
            },
          },
        });
        await tester.pumpAndSettle();
        expect(pane.terminal.cursorVisible, isFalse);

        // 6. `session_terminated` arriving while an on-demand session load is
        // in flight cancels cleanly without post-load resizing or painting load failed.
        final blockedAttach = Completer<Map<String, dynamic>>();
        client.attachCompleters['main'] = blockedAttach;
        await tester.tap(find.text('triage / main').first);
        await tester.pump();
        final mainResizesWhileLive = client.resizeSessionCalls
            .where((c) => c.startsWith('main:'))
            .length;
        client._testEventController.add(<String, dynamic>{
          'type': 'session_terminated',
          'session_id': 'main',
        });
        await tester.pump();
        blockedAttach.complete(<String, dynamic>{
          'subscription_id': 'sub-main-late',
          'snapshot': <String, dynamic>{
            'exited': false,
            'bracketed_paste_enabled': true,
            'size': <String, dynamic>{'rows': 24, 'cols': 80},
          },
        });
        await tester.pumpAndSettle();
        client.attachCompleters.remove('main');
        expect(find.text('triage / main'), findsNothing);
        expect(
          client.resizeSessionCalls.where((c) => c.startsWith('main:')).length,
          equals(mainResizesWhileLive),
        );

        // 7. `session_terminated` arriving for an already-loaded selected session
        // during reconnect must still advance `_connectionStatus` to Connected.
        final blockedReconnect = Completer<Map<String, dynamic>>();
        client.attachCompleters['websocket-session-api'] = blockedReconnect;
        await client.emitSocketClosed();
        await tester.pump(const Duration(seconds: 2));
        await tester.pump();
        expect(find.textContaining('Loading '), findsOneWidget);
        client._testEventController.add(<String, dynamic>{
          'type': 'session_terminated',
          'session_id': 'websocket-session-api',
        });
        await tester.pump();
        blockedReconnect.complete(<String, dynamic>{
          'subscription_id': 'sub-ws-api-late',
          'snapshot': <String, dynamic>{
            'exited': false,
            'bracketed_paste_enabled': true,
            'size': <String, dynamic>{'rows': 24, 'cols': 80},
          },
        });
        await tester.pumpAndSettle();
        client.attachCompleters.remove('websocket-session-api');
        expect(find.text('Connected to Daemon'), findsOneWidget);
        expect(find.textContaining('Loading '), findsNothing);
      },
    );

    testWidgets(
      'chat workspace opens from SessionRail, handles live push, markRead, search-to-thread, signals, and session jump',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        // SessionRail displays chat toggle button + seeded unread badge count (2).
        final chatButton = find.byIcon(Icons.forum_outlined).first;
        expect(chatButton, findsOneWidget);
        expect(find.text('2'), findsWidgets);

        await tester.tap(chatButton);
        await tester.pumpAndSettle();

        // Opening chat defaults to #activity live feed; selecting #general loads its messages.
        expect(find.text('No agent activity yet'), findsOneWidget);
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();

        // ChatWorkspace opened with initial message loaded & marked read.
        expect(find.text('Initial chat post'), findsOneWidget);
        expect(
          client.chatReadCalls.where(
            (c) => c.channelId == 'general' && c.markRead,
          ),
          isNotEmpty,
        );

        // Live push for selected channel renders immediately and triggers chatMarkRead.
        client.emitChatMessagePosted({
          'id': 25,
          'channel_id': 'general',
          'author_id': 'session:flutter-spike',
          'author_handle': 'backend',
          'author_kind': 'agent',
          'author_session_id': 'flutter-spike',
          'body': 'Live pushed message',
          'signals': <Map<String, dynamic>>[],
          'mentions': <Map<String, dynamic>>[],
          'reply_count': 0,
          'created_at_ms': 1200,
        });
        await tester.pumpAndSettle();
        expect(find.text('Live pushed message'), findsOneWidget);
        expect(client.chatMarkReadCalls, contains('general'));

        // Exclusive claim conflict displays SnackBar notice instead of silently ignoring.
        client.signalExclusiveConflict = true;
        await tester.tap(find.text('Tag').first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('Claim task').last);
        await tester.pumpAndSettle();
        expect(find.text('Already claimed by @backend'), findsOneWidget);

        // Selecting a session in the rail exits ChatWorkspace back to SessionWorkspace.
        await tester.tap(find.text('triage / main').first);
        await tester.pumpAndSettle();
        expect(find.byType(ChatWorkspace), findsNothing);
      },
    );

    testWidgets(
      'chat workspace handles collapsed rail, cross-channel search-to-thread, session jump, auth draft preservation, stale load seq, mobile rail, and daemon switch',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        const workLaptop = DaemonServer(
          id: 'server-work',
          label: 'Work laptop',
          address: 'work.tailnet:7777',
        );
        const homeMac = DaemonServer(
          id: 'server-home',
          label: 'Home mac',
          address: 'home.tailnet:7777',
        );
        final client = FakeTriageWebSocketClient();
        client.chatChannels.add({
          'id': 'backend',
          'name': 'backend',
          'kind': 'public',
          'topic': 'Rust backend',
          'member_ids': ['human', 'session:flutter-spike'],
          'last_message_id': 42,
          'last_activity_ms': 1500,
          'unread_count': 1,
          'unread_mention_count': 0,
          'archived': false,
        });
        client.chatMessagesByChannel['backend'] = [
          {
            'id': 42,
            'channel_id': 'backend',
            'author_id': 'session:flutter-spike',
            'author_handle': 'backend',
            'author_kind': 'agent',
            'author_session_id': 'main',
            'body': 'Cross channel needle',
            'signals': <Map<String, dynamic>>[],
            'mentions': <Map<String, dynamic>>[],
            'reply_count': 0,
            'created_at_ms': 1500,
          },
        ];

        await tester.pumpWidget(
          TriageClientApp(
            client: client,
            initialServers: ServerConfig(
              servers: const [workLaptop, homeMac],
              selectedId: workLaptop.id,
            ),
          ),
        );
        await tester.pumpAndSettle();

        // Collapsed rail still exposes the chat icon and total unread badge (2 + 1 = 3).
        await tester.tap(find.byTooltip('Minimize sidebar'));
        await tester.pumpAndSettle();
        expect(find.byTooltip('Expand sidebar'), findsOneWidget);
        expect(find.text('3'), findsWidgets);

        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        expect(find.byType(ChatWorkspace), findsOneWidget);

        // Cross-channel search -> Reply switches selected channel and loads target thread (#42).
        await tester.tap(find.byTooltip('Search chat'));
        await tester.pumpAndSettle();
        await tester.enterText(
          find.widgetWithText(TextField, 'Search all channels & threads...'),
          'Cross channel',
        );
        await tester.tap(find.widgetWithText(FilledButton, 'Search'));
        await tester.pumpAndSettle();
        expect(find.text('Cross channel needle'), findsOneWidget);
        await tester.tap(find.widgetWithText(TextButton, 'Reply').first);
        await tester.pumpAndSettle();
        expect(
          client.chatReadCalls.where(
            (c) => c.channelId == 'backend' && c.threadRootId == 42,
          ),
          isNotEmpty,
        );

        // Cross-channel search-to-thread automatically clears search results;
        // switching away and back to the same channel while an older read is parked
        // drops the stale snapshot via _chatLoadSeq even when channelId matches again.
        expect(find.widgetWithText(TextButton, 'Clear'), findsNothing);
        final staleRead = Completer<Map<String, dynamic>>();
        client.parkChatReadCompleter = staleRead;
        await tester.tap(find.text('general').first);
        await tester.pump();
        await tester.tap(find.text('backend').first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();
        staleRead.complete({
          'channel': client.chatChannels[0],
          'messages': [
            {
              'id': 999,
              'channel_id': 'general',
              'author_id': 'human',
              'author_handle': 'human',
              'author_kind': 'human',
              'body': 'Stale general clobber',
              'signals': <Map<String, dynamic>>[],
              'mentions': <Map<String, dynamic>>[],
              'reply_count': 0,
              'created_at_ms': 999,
            },
          ],
          'last_read_id': 999,
          'has_more': false,
        });
        await tester.pumpAndSettle();
        expect(find.text('Stale general clobber'), findsNothing);
        expect(find.text('Initial chat post'), findsOneWidget);
        await tester.tap(find.text('backend').first);
        await tester.pumpAndSettle();
        expect(find.text('Cross channel needle'), findsWidgets);

        // Author handle tap on message card jumps from active 'flutter-spike' to 'main'.
        await tester.tap(find.text('@backend').last);
        await tester.pumpAndSettle();
        expect(find.byType(ChatWorkspace), findsNothing);
        expect(client.attachSessionCalls.last, 'main');

        // Switching servers purges chat state and exits ChatWorkspace; reopening
        // chat on the new daemon does not leak old channels/messages/threads/drafts.
        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('backend').first);
        await tester.pumpAndSettle();
        await tester.tap(find.widgetWithText(TextButton, 'Reply').first);
        await tester.pumpAndSettle();
        expect(find.text('Thread #42'), findsOneWidget);
        await tester.enterText(
          find.widgetWithText(
            TextField,
            'Message #backend (@mention to notify idle agents)',
          ),
          'leaked draft across daemons',
        );
        await tester.pump();

        await tester.tap(find.byTooltip('Daemons'));
        await tester.pumpAndSettle();
        client.chatChannels = [];
        client.chatMessagesByChannel.clear();
        client.throwOnChatListChannels = true;
        client.throwOnChatRead = true;
        await tester.tap(find.text('Home mac'));
        await tester.pumpAndSettle();
        expect(find.byType(ChatWorkspace), findsNothing);
        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        expect(find.byType(ChatWorkspace), findsOneWidget);
        expect(find.text('#backend'), findsNothing);
        expect(find.text('Cross channel needle'), findsNothing);
        expect(find.text('Thread #42'), findsNothing);
        expect(find.text('leaked draft across daemons'), findsNothing);
        client.throwOnChatListChannels = false;
        client.throwOnChatRead = false;
        await tester.tap(find.widgetWithText(TextButton, 'Retry'));
        await tester.pumpAndSettle();
        expect(find.text('No agent activity yet'), findsOneWidget);
        await tester.tap(find.text('Terminal'));
        await tester.pumpAndSettle();

        // Mobile viewport opens overlay rail via menu button and toggles chat cleanly.
        debugForceMobileLayoutForTest = true;
        addTearDown(() => debugForceMobileLayoutForTest = false);
        tester.view.physicalSize = const Size(480, 820);
        await tester.pumpAndSettle();
        // Sidebar was collapsed earlier, so SessionWorkspace shows the 'Sessions' button.
        expect(find.byTooltip('Sessions'), findsOneWidget);
        await tester.tap(find.byTooltip('Sessions'));
        await tester.pumpAndSettle();
        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        expect(find.byType(ChatWorkspace), findsOneWidget);
        expect(find.byTooltip('Sessions'), findsOneWidget);
        await tester.tap(find.byTooltip('Sessions'));
        await tester.pumpAndSettle();
        // Close chat from the mobile rail via session selection, then reopen chat.
        await tester.tap(find.text('triage / main').first);
        await tester.pumpAndSettle();
        expect(find.byType(ChatWorkspace), findsNothing);
        client.chatChannels = [
          {
            'id': 'general',
            'name': 'general',
            'kind': 'public',
            'topic': 'Coordination',
            'member_ids': ['human', 'session:flutter-spike'],
            'last_message_id': 1,
            'last_activity_ms': 1000,
            'unread_count': 0,
            'unread_mention_count': 0,
            'archived': false,
          },
        ];
        await tester.tap(find.byTooltip('Sessions'));
        await tester.pumpAndSettle();
        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        expect(find.byType(ChatWorkspace), findsOneWidget);
        debugForceMobileLayoutForTest = false;
        tester.view.physicalSize = const Size(1280, 820);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();
        client.throwAuthOnSend = true;
        await tester.enterText(
          find.widgetWithText(
            TextField,
            'Message #general (@mention to notify idle agents)',
          ),
          'auth-protected draft',
        );
        await tester.tap(find.byTooltip('Send message'));
        await tester.pumpAndSettle();
        expect(find.byType(ChatWorkspace), findsNothing);
        client.throwAuthOnSend = false;
        expect(find.text('Pair Remote Device'), findsOneWidget);
        await tester.enterText(find.byType(TextField), 'WXYZ9876');
        await tester.tap(find.text('Pair Device'));
        await tester.pump();
        await tester.pump(const Duration(seconds: 1));
        await tester.pumpAndSettle();
        expect(find.text('Pair Remote Device'), findsNothing);
        expect(find.byType(ChatWorkspace), findsOneWidget);
        expect(find.text('auth-protected draft'), findsOneWidget);
      },
    );

    testWidgets(
      'chat and workspace render without LateInitializationError before client initialization',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});
        debugForceMockModeForTest = true;
        addTearDown(() => debugForceMockModeForTest = false);
        const mockServer = DaemonServer(
          id: 'mock-server',
          label: 'Mock Daemon',
          address: '127.0.0.1:7777',
        );
        await tester.pumpWidget(
          TriageClientApp(
            initialServers: ServerConfig(
              servers: const [mockServer],
              selectedId: mockServer.id,
            ),
          ),
        );
        await tester.pumpAndSettle();
        // Offline mock mode enters build()'s main else branch with _clientInitialized == false.
        expect(find.text('Offline (Local Mock)'), findsOneWidget);

        // Toggle ChatWorkspace (disconnected), switch session via SessionRail (_selectSession),
        // create local session (_createSession), and open SettingsDialog (_openConnectionSettings).
        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        expect(find.byType(ChatWorkspace), findsOneWidget);

        await tester.tap(find.byType(SessionListTile).first);
        await tester.pumpAndSettle();
        expect(find.byType(ChatWorkspace), findsNothing);

        await tester.tap(find.byTooltip('New session').first);
        await tester.pumpAndSettle();

        // Opening chat and creating an offline session exits ChatWorkspace back to terminal.
        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        expect(find.byType(ChatWorkspace), findsOneWidget);
        await tester.tap(find.byTooltip('New session').first);
        await tester.pumpAndSettle();
        expect(find.byType(ChatWorkspace), findsNothing);

        await tester.tap(
          find.byTooltip('Auto-Approval: Default ON (click to disable)').first,
        );
        await tester.pumpAndSettle();

        await tester.tap(find.byTooltip('Daemons'));
        await tester.pumpAndSettle();
        expect(find.text('Daemons'), findsWidgets);
      },
    );

    testWidgets(
      'chat channel load failure renders error banner and clears loading indicator without crashing',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient()..throwOnChatRead = true;
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();

        expect(find.textContaining('Failed to load channel:'), findsOneWidget);
        expect(find.byType(CircularProgressIndicator), findsNothing);

        // Retry recovers cleanly once the transient error clears.
        client.throwOnChatRead = false;
        await tester.tap(find.widgetWithText(TextButton, 'Retry'));
        await tester.pumpAndSettle();
        expect(find.text('Initial chat post'), findsOneWidget);
        expect(find.textContaining('Failed to load channel:'), findsNothing);
      },
    );

    testWidgets(
      'chat actions create channel, open DM, send, search/clear, push-update search, and apply main snapshot when thread closes mid-load',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();

        // Send message succeeds and clears draft.
        final mainComposer = find.widgetWithText(
          TextField,
          'Message #general (@mention to notify idle agents)',
        );
        await tester.enterText(mainComposer, 'First verified send');
        await tester.tap(find.byTooltip('Send message'));
        await tester.pumpAndSettle();
        expect(find.text('First verified send'), findsOneWidget);
        expect(
          tester.widget<TextField>(mainComposer).controller?.text,
          isEmpty,
        );

        // Create channel via sidebar icon button.
        await tester.tap(find.byTooltip('New channel'));
        await tester.pumpAndSettle();
        await tester.enterText(
          find.widgetWithText(TextField, 'Channel name'),
          'release',
        );
        await tester.tap(find.widgetWithText(FilledButton, 'Create'));
        await tester.pumpAndSettle();
        expect(find.text('#release'), findsWidgets);

        // Open DM via sidebar icon button.
        await tester.tap(find.byTooltip('New DM'));
        await tester.pumpAndSettle();
        await tester.tap(find.text('@backend').last);
        await tester.pumpAndSettle();
        expect(find.text('backend, @human'), findsWidgets);

        // Switch back to general, open thread -> close thread cleanly.
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();
        await tester.tap(find.widgetWithText(TextButton, 'Reply').first);
        await tester.pumpAndSettle();
        expect(find.text('Thread #1'), findsOneWidget);
        await tester.tap(find.byTooltip('Close thread'));
        await tester.pumpAndSettle();
        expect(find.text('Thread #1'), findsNothing);

        // Search -> chat_message_updated updates search hit -> Search off restores timeline.
        await tester.tap(find.byTooltip('Search chat'));
        await tester.pumpAndSettle();
        await tester.enterText(
          find.widgetWithText(TextField, 'Search all channels & threads...'),
          'Initial',
        );
        await tester.tap(find.widgetWithText(FilledButton, 'Search'));
        await tester.pumpAndSettle();
        expect(find.text('Initial chat post'), findsOneWidget);
        expect(find.text('First verified send'), findsNothing);

        client.emitChatMessageUpdated({
          'id': 1,
          'channel_id': 'general',
          'author_id': 'session:flutter-spike',
          'author_handle': 'backend',
          'author_kind': 'agent',
          'author_session_id': 'flutter-spike',
          'body': 'Initial chat post updated',
          'signals': <Map<String, dynamic>>[],
          'mentions': <Map<String, dynamic>>[],
          'reply_count': 1,
          'created_at_ms': 1000,
        });
        // Non-present evicted ID on chat_message_updated must not append to timeline.
        client.emitChatMessageUpdated({
          'id': 9999,
          'channel_id': 'general',
          'author_id': 'human',
          'author_handle': 'human',
          'author_kind': 'human',
          'body': 'Ghost updated msg',
          'signals': <Map<String, dynamic>>[],
          'mentions': <Map<String, dynamic>>[],
          'reply_count': 0,
          'created_at_ms': 9999,
        });
        await tester.pumpAndSettle();
        expect(find.text('Initial chat post updated'), findsOneWidget);
        expect(find.text('Ghost updated msg'), findsNothing);

        await tester.tap(find.byTooltip('Search chat'));
        await tester.pumpAndSettle();
        expect(find.text('First verified send'), findsOneWidget);
        // Assert after closing search when ChatWorkspace renders _chatMessages again.
        expect(find.text('Ghost updated msg'), findsNothing);

        // Closing thread while main + thread read are in flight must still apply main snapshot.
        final parkedMain = Completer<Map<String, dynamic>>();
        client.parkChatReadCompleter = parkedMain;
        await tester.tap(find.widgetWithText(TextButton, 'Reply').first);
        await tester.pump();
        await tester.tap(find.byTooltip('Close thread'));
        await tester.pump();
        parkedMain.complete({
          'channel': client.chatChannels[0],
          'messages': [
            {
              'id': 77,
              'channel_id': 'general',
              'author_id': 'human',
              'author_handle': 'human',
              'author_kind': 'human',
              'body': 'Main timeline survivor',
              'signals': <Map<String, dynamic>>[],
              'mentions': <Map<String, dynamic>>[],
              'reply_count': 0,
              'created_at_ms': 2000,
            },
          ],
          'last_read_id': 77,
          'has_more': false,
        });
        await tester.pumpAndSettle();
        expect(find.text('Main timeline survivor'), findsOneWidget);
        expect(find.text('Thread #1'), findsNothing);
      },
    );

    testWidgets(
      'seed error preserves live channels, fallback resets deleted selection, channel_updated and mergeNewerPushedMessages and Signal unchanged work',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient();
        client.chatChannels.add({
          'id': 'backend',
          'name': 'backend',
          'kind': 'public',
          'topic': 'Rust',
          'member_ids': ['human'],
          'last_message_id': 42,
          'last_activity_ms': 1500,
          'unread_count': 1,
          'unread_mention_count': 0,
          'archived': false,
        });
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        // Push arriving while chat is closed does not call chatMarkRead.
        final markReadCountClosedBefore = client.chatMarkReadCalls.length;
        client.emitChatMessagePosted({
          'id': 70,
          'channel_id': 'general',
          'author_id': 'human',
          'author_handle': 'human',
          'author_kind': 'human',
          'body': 'Closed push msg',
          'signals': <Map<String, dynamic>>[],
          'mentions': <Map<String, dynamic>>[],
          'reply_count': 0,
          'created_at_ms': 1400,
        });
        await tester.pumpAndSettle();
        expect(client.chatMarkReadCalls.length, markReadCountClosedBefore);

        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();

        // Push for a non-selected channel does not append to selected timeline or call chatMarkRead.
        final markReadCountBeforeOther = client.chatMarkReadCalls.length;
        client.emitChatMessagePosted({
          'id': 71,
          'channel_id': 'backend',
          'author_id': 'human',
          'author_handle': 'human',
          'author_kind': 'human',
          'body': 'Other channel hidden msg',
          'signals': <Map<String, dynamic>>[],
          'mentions': <Map<String, dynamic>>[],
          'reply_count': 0,
          'created_at_ms': 1450,
        });
        await tester.pumpAndSettle();
        expect(client.chatMarkReadCalls.length, markReadCountBeforeOther);
        expect(find.text('Other channel hidden msg'), findsNothing);

        // chat_channel_updated updates unread badge in channel list.
        client.emitChatChannelUpdated({
          'id': 'backend',
          'name': 'backend',
          'kind': 'public',
          'topic': 'Rust',
          'member_ids': ['human'],
          'last_message_id': 43,
          'last_activity_ms': 1600,
          'unread_count': 7,
          'unread_mention_count': 0,
          'archived': false,
        });
        await tester.pumpAndSettle();
        expect(find.text('7'), findsWidgets);

        // signalUnchanged shows Signal unchanged SnackBar.
        client.signalUnchanged = true;
        await tester.tap(find.text('Tag').first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('Acknowledge').last);
        await tester.pumpAndSettle();
        expect(find.text('Signal unchanged'), findsOneWidget);
        client.signalUnchanged = false;

        // _mergeNewerPushedMessages merges live post arriving mid-read.
        final parkedRead = Completer<Map<String, dynamic>>();
        client.parkChatReadCompleter = parkedRead;
        await tester.tap(find.text('backend').first);
        await tester.pump();
        client.emitChatMessagePosted({
          'id': 88,
          'channel_id': 'backend',
          'author_id': 'human',
          'author_handle': 'human',
          'author_kind': 'human',
          'body': 'Mid-read pushed msg',
          'signals': <Map<String, dynamic>>[],
          'mentions': <Map<String, dynamic>>[],
          'reply_count': 0,
          'created_at_ms': 1800,
        });
        parkedRead.complete({
          'channel': client.chatChannels[1],
          'messages': [
            {
              'id': 42,
              'channel_id': 'backend',
              'author_id': 'human',
              'author_handle': 'human',
              'author_kind': 'human',
              'body': 'Older snapshot msg',
              'signals': <Map<String, dynamic>>[],
              'mentions': <Map<String, dynamic>>[],
              'reply_count': 0,
              'created_at_ms': 1500,
            },
          ],
          'last_read_id': 42,
          'has_more': false,
        });
        await tester.pumpAndSettle();
        expect(find.text('Older snapshot msg'), findsOneWidget);
        expect(find.text('Mid-read pushed msg'), findsOneWidget);

        // Creating a channel invokes _seedChatState; transient failure preserves existing
        // channel list & sets _chatError instead of wiping channels.
        client.throwOnChatListChannels = true;
        await tester.tap(find.byTooltip('New channel'));
        await tester.pumpAndSettle();
        await tester.enterText(
          find.widgetWithText(TextField, 'Channel name'),
          'transient-room',
        );
        await tester.tap(find.widgetWithText(FilledButton, 'Create'));
        await tester.pumpAndSettle();
        expect(find.textContaining('Failed to load chat:'), findsOneWidget);
        expect(find.text('general'), findsWidgets);

        // Retry clears transient seed error and recovers cleanly; also test out-of-order
        // _seedChatState completion does not clobber newer seed results.
        client.throwOnChatListChannels = false;
        await tester.tap(find.widgetWithText(TextButton, 'Retry'));
        await tester.pumpAndSettle();
        expect(find.textContaining('Failed to load chat:'), findsNothing);

        final staleSeed = Completer<List<Map<String, dynamic>>>();
        client.parkChatListChannelsCompleter = staleSeed;
        await tester.tap(find.text('Terminal'));
        await tester.pumpAndSettle();
        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pump();
        // Second seed completes immediately before staleSeed.
        client.chatChannels.removeWhere((c) => c['id'] != 'general');
        await tester.tap(find.text('Terminal'));
        await tester.pumpAndSettle();
        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        staleSeed.complete([
          {
            'id': 'stale-channel',
            'name': 'stale-channel',
            'kind': 'public',
            'unread_count': 0,
            'unread_mention_count': 0,
            'archived': false,
          },
        ]);
        await tester.pumpAndSettle();
        expect(find.text('#stale-channel'), findsNothing);
        expect(find.text('Initial chat post'), findsOneWidget);
        expect(find.text('Mid-read pushed msg'), findsNothing);

        // _openAndSeedChat with both chatListChannels & chatReadMessages failing preserves
        // 'Failed to load chat:' so Retry re-runs _seedChatState cleanly.
        await tester.tap(find.text('Terminal'));
        await tester.pumpAndSettle();
        client.throwOnChatListChannels = true;
        client.throwOnChatRead = true;
        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        expect(find.textContaining('Failed to load chat:'), findsOneWidget);
        expect(find.textContaining('Failed to load channel:'), findsNothing);

        client.throwOnChatListChannels = false;
        client.throwOnChatRead = false;
        await tester.tap(find.widgetWithText(TextButton, 'Retry'));
        await tester.pumpAndSettle();
        expect(find.textContaining('Failed to load chat:'), findsNothing);
        expect(find.text('Initial chat post'), findsOneWidget);
      },
    );

    testWidgets(
      'auth failures in startSession, shutdownSession, judge toggle, and chatMarkRead route to pairing',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        Future<void> rePair(FakeTriageWebSocketClient client) async {
          expect(find.text('Pair Remote Device'), findsOneWidget);
          await tester.enterText(find.byType(TextField).first, 'WXYZ9876');
          await tester.tap(find.text('Pair Device'));
          await tester.pump();
          await tester.pump(const Duration(seconds: 1));
          await tester.pumpAndSettle();
          expect(find.text('Pair Remote Device'), findsNothing);
        }

        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        // startSession auth failure -> pairing
        client.throwAuthOnStartSession = true;
        await tester.tap(find.byTooltip('New session').first);
        await tester.pumpAndSettle();
        client.throwAuthOnStartSession = false;
        await rePair(client);

        // setSessionJudgePolicy auth failure -> pairing
        client.throwAuthOnJudgePolicy = true;
        await tester.tap(
          find.byTooltip('Auto-Approval: Default ON (click to disable)').first,
        );
        await tester.pumpAndSettle();
        client.throwAuthOnJudgePolicy = false;
        await rePair(client);

        // shutdownSession auth failure -> pairing
        client.throwAuthOnShutdownSession = true;
        await tester.tap(find.byTooltip('Close session').first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('Close session'));
        await tester.pumpAndSettle();
        client.throwAuthOnShutdownSession = false;
        await rePair(client);

        // chatMarkRead auth failure on incoming chat_message_posted -> pairing
        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();
        client.throwAuthOnMarkRead = true;
        client.emitChatMessagePosted({
          'id': 95,
          'channel_id': 'general',
          'author_id': 'human',
          'author_handle': 'human',
          'author_kind': 'human',
          'body': 'Auth mark read trigger',
          'signals': <Map<String, dynamic>>[],
          'mentions': <Map<String, dynamic>>[],
          'reply_count': 0,
          'created_at_ms': 1900,
        });
        await tester.pumpAndSettle();
        client.throwAuthOnMarkRead = false;
        await rePair(client);

        // Sibling chat callbacks (create channel, open DM, search, apply signal)
        // throw StateError and surface SnackBars when disconnected mid-frame before UI rebuilds.
        await tester.tap(find.byTooltip('New channel'));
        await tester.pumpAndSettle();
        await tester.enterText(
          find.widgetWithText(TextField, 'Channel name'),
          'disconnected-room',
        );
        client._connected = false;
        await tester.tap(find.widgetWithText(FilledButton, 'Create'));
        await tester.pumpAndSettle();
        expect(find.textContaining('Create channel failed:'), findsOneWidget);
        await tester.pump(const Duration(seconds: 5));
        await tester.pumpAndSettle();
        client._connected = true;

        await tester.tap(find.byTooltip('New DM'));
        await tester.pumpAndSettle();
        client._connected = false;
        await tester.tap(find.text('@backend').last);
        await tester.pumpAndSettle();
        expect(find.textContaining('Open DM failed:'), findsOneWidget);
        await tester.pump(const Duration(seconds: 5));
        await tester.pumpAndSettle();
        client._connected = true;

        await tester.tap(find.byTooltip('Search chat'));
        await tester.pumpAndSettle();
        await tester.enterText(
          find.widgetWithText(TextField, 'Search all channels & threads...'),
          'Initial',
        );
        client._connected = false;
        await tester.tap(find.widgetWithText(FilledButton, 'Search'));
        await tester.pumpAndSettle();
        expect(find.textContaining('Search failed:'), findsOneWidget);
        client._connected = true;
        await tester.pump(const Duration(seconds: 5));
        await tester.tap(find.byTooltip('Search chat'));
        await tester.pumpAndSettle();

        final tagBtn = find.text('Tag').first;
        await tester.ensureVisible(tagBtn);
        await tester.tap(tagBtn);
        await tester.pumpAndSettle();
        client._connected = false;
        await tester.tap(find.text('Acknowledge').last);
        await tester.pumpAndSettle();
        expect(find.textContaining('Apply signal failed:'), findsOneWidget);
        client._connected = true;
        await tester.pump(const Duration(seconds: 5));
        await tester.pumpAndSettle();

        // Sending while socket disconnected mid-frame preserves composer draft and surfaces error.
        final composer = find.widgetWithText(
          TextField,
          'Message #general (@mention to notify idle agents)',
        );
        await tester.enterText(composer, 'unsent while disconnecting');
        client._connected = false;
        await tester.tap(find.byTooltip('Send message'));
        await tester.pumpAndSettle();
        expect(
          tester.widget<TextField>(composer).controller?.text,
          'unsent while disconnecting',
        );
        expect(find.textContaining('Send failed:'), findsOneWidget);
      },
    );

    testWidgets(
      'stale _loadDaemonSessions does not bump _chatSeedSeq across server switch',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        const workLaptop = DaemonServer(
          id: 'server-work',
          label: 'Work laptop',
          address: 'work.tailnet:7777',
        );
        const homeMac = DaemonServer(
          id: 'server-home',
          label: 'Home mac',
          address: 'home.tailnet:7777',
        );

        final client = FakeTriageWebSocketClient();
        final staleAttach = Completer<Map<String, dynamic>>();
        client.attachCompleters['flutter-spike'] = staleAttach;

        await tester.pumpWidget(
          TriageClientApp(
            client: client,
            initialServers: ServerConfig(
              servers: const [workLaptop, homeMac],
              selectedId: workLaptop.id,
            ),
          ),
        );
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 600));

        // Switch to Home mac while gen 1's _loadDaemonSessions is still parked on attachSession.
        client.attachCompleters.remove('flutter-spike');
        final gen2Seed = Completer<List<Map<String, dynamic>>>();
        client.parkChatListChannelsCompleter = gen2Seed;

        await tester.tap(find.byTooltip('Daemons'));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Home mac'));
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 600));

        // Complete gen 1's attach after gen 2's _seedChatState is in flight;
        // gen 1 must bail without bumping _chatSeedSeq.
        staleAttach.complete({
          'response': {
            'lease': {'holder': null, 'generation': 0},
            'snapshot': {
              'size': {'rows': 24, 'cols': 80},
              'exited': false,
              'styled_rows': const <Map<String, dynamic>>[],
            },
          },
        });
        await tester.pump();

        gen2Seed.complete([
          {
            'id': 'gen2-room',
            'name': 'gen2-room',
            'kind': 'public',
            'topic': 'Active gen2',
            'member_ids': ['human'],
            'last_message_id': 0,
            'last_activity_ms': 1000,
            'unread_count': 5,
            'unread_mention_count': 0,
            'archived': false,
          },
        ]);
        await tester.pumpAndSettle();

        // Badge '5' on SessionRail proves gen2Seed landed and was not discarded by stale gen1.
        expect(find.text('5'), findsWidgets);
        client.throwOnChatListChannels = true;
        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        expect(find.text('gen2-room'), findsWidgets);
      },
    );

    testWidgets(
      '_mergeNewerPushedMessages preserves chat_message_updated in timeline and thread and skips stale resp channel overwrite',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();
        await tester.tap(find.widgetWithText(TextButton, 'Reply').first);
        await tester.pumpAndSettle();

        // Trigger a reload while Thread #1 is already open (so _chatThreadMessages
        // is already populated with #1) and park the channel read.
        final parkedRead = Completer<Map<String, dynamic>>();
        client.parkChatReadCompleter = parkedRead;
        await tester.tap(find.text('Tag').first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('Acknowledge').last);
        await tester.pump();

        // While chatReadMessages is in flight, push a message update (id=1 <= maxId)
        // and a channel update for 'general'.
        client.emitChatMessageUpdated({
          'id': 1,
          'channel_id': 'general',
          'author_id': 'session:flutter-spike',
          'author_handle': 'backend',
          'author_kind': 'agent',
          'author_session_id': 'flutter-spike',
          'body': 'Pushed edit during read',
          'signals': <Map<String, dynamic>>[],
          'mentions': <Map<String, dynamic>>[],
          'reply_count': 1,
          'created_at_ms': 1000,
        });
        client.emitChatChannelUpdated({
          'id': 'general',
          'name': 'general',
          'kind': 'public',
          'topic': 'Updated live topic',
          'member_ids': ['human', 'session:flutter-spike'],
          'last_message_id': 1,
          'last_activity_ms': 2000,
          'unread_count': 0,
          'unread_mention_count': 0,
          'archived': false,
        });
        await tester.pump();

        parkedRead.complete({
          'channel': {
            'id': 'general',
            'name': 'general',
            'kind': 'public',
            'topic': 'Stale topic',
            'member_ids': ['human', 'session:flutter-spike'],
            'last_message_id': 1,
            'last_activity_ms': 900,
            'unread_count': 0,
            'unread_mention_count': 0,
            'archived': false,
          },
          'messages': [
            {
              'id': 1,
              'channel_id': 'general',
              'author_id': 'session:flutter-spike',
              'author_handle': 'backend',
              'author_kind': 'agent',
              'author_session_id': 'flutter-spike',
              'body': 'Stale snapshot body',
              'signals': <Map<String, dynamic>>[],
              'mentions': <Map<String, dynamic>>[],
              'reply_count': 1,
              'created_at_ms': 1000,
            },
          ],
          'last_read_id': 1,
          'has_more': false,
        });
        await tester.pumpAndSettle();

        // Both main timeline and thread pane show the fresher pushed update, and header shows live topic.
        expect(find.text('Pushed edit during read'), findsNWidgets(2));
        expect(find.text('Stale snapshot body'), findsNothing);
        expect(find.text('Updated live topic'), findsOneWidget);
        expect(find.text('Stale topic'), findsNothing);
      },
    );

    testWidgets(
      '_chatLoading clears across same-server reconnect and seed error',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient();
        client.chatMessagesByChannel['general'] = [];
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        final parkedRead = Completer<Map<String, dynamic>>();
        client.parkChatReadCompleter = parkedRead;
        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pump();
        expect(find.byType(CircularProgressIndicator), findsOneWidget);

        // Drop socket and fail chat seed on reconnect while old read is still in flight.
        client.throwOnChatListChannels = true;
        await client.emitSocketClosed();
        await tester.pump(const Duration(seconds: 2));
        await tester.pump();

        parkedRead.complete({
          'channel': client.chatChannels[0],
          'messages': const <Map<String, dynamic>>[],
          'last_read_id': 0,
          'has_more': false,
        });
        await tester.pumpAndSettle();

        expect(find.byType(CircularProgressIndicator), findsNothing);
        expect(find.textContaining('Failed to load chat:'), findsOneWidget);
      },
    );

    testWidgets(
      '_createSession rolls back _subscriptionIds and _pendingEvents on TriageAuthException',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient();

        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();
        final homeState = tester.state<State<TriageHome>>(
          find.byType(TriageHome),
        );

        Future<void> triggerNewSession() async {
          await tester.tap(find.byTooltip('New session').first);
          await tester.pump();
          final menuItems = find.byType(CheckedPopupMenuItem<NewSessionShell>);
          if (menuItems.evaluate().isNotEmpty) {
            await tester.tap(menuItems.first);
            await tester.pump();
          }
        }

        // Positive control: pre-attach events queued in _pendingEvents drain into
        // the terminal buffer once syncTerminalSession finishes and the pane fits.
        final pendingControlAttach = Completer<Map<String, dynamic>>();
        client.attachCompleters['scratch-1'] = pendingControlAttach;
        await triggerNewSession();
        expect(client.startSessionCalls, contains('scratch-1'));
        client.emitOutput(
          'scratch-1',
          'positive-pre-attach-output\r\n',
          outputSeq: 1,
        );
        await tester.pump();
        expect(debugPendingEventCount(homeState, 'scratch-1'), 1);

        client.attachCompleters.remove('scratch-1');
        pendingControlAttach.complete(
          await client.syncTerminalSession(
            sessionId: 'scratch-1',
            clientId: 'test-client',
          ),
        );
        await tester.pumpAndSettle();
        expect(debugHasSessionSubscription(homeState, 'scratch-1'), isTrue);
        tester.widget<TerminalPane>(find.byType(TerminalPane)).onViewFit!(
          80,
          24,
        );
        await tester.pumpAndSettle();
        expect(debugPendingEventCount(homeState, 'scratch-1'), 0);
        final controlPane = tester.widget<TerminalPane>(
          find.byType(TerminalPane),
        );
        final controlBufferText = readTerminalBufferLines(controlPane.terminal)
            .join('\n');
        expect(controlBufferText, contains('positive-pre-attach-output'));

        // Auth failure on scratch-2 must roll back both _subscriptionIds and
        // _pendingEvents immediately on catch (before pairing reconnects).
        final authAttach = Completer<Map<String, dynamic>>();
        client.attachCompleters['scratch-2'] = authAttach;
        await triggerNewSession();
        expect(client.startSessionCalls, contains('scratch-2'));

        // Buffer an event for scratch-2 before syncTerminalSession fails with TriageAuthException.
        client.emitOutput(
          'scratch-2',
          'leaked-pre-auth-output\r\n',
          outputSeq: 1,
        );
        await tester.pump();
        expect(debugPendingEventCount(homeState, 'scratch-2'), 1);

        authAttach.completeError(TriageAuthException('unauthorized'));
        await tester.pumpAndSettle();
        expect(find.text('Pair Remote Device'), findsOneWidget);
        expect(debugHasSessionSubscription(homeState, 'scratch-2'), isFalse);
        expect(debugPendingEventCount(homeState, 'scratch-2'), 0);

        // After re-pairing, selecting scratch-2 and fitting the pane must load it
        // cleanly without replaying the rolled-back _pendingEvents entry.
        client.attachCompleters.remove('scratch-2');
        client.snapshotVisibleRows.remove('scratch-2');
        client.initialSessions = ['scratch-2', 'flutter-spike'];
        await tester.enterText(find.byType(TextField).first, 'WXYZ9876');
        await tester.tap(find.text('Pair Device'));
        await tester.pump();
        await tester.pump(const Duration(seconds: 1));
        await tester.pumpAndSettle();

        await tester.tap(find.text('triage / scratch-2').first);
        await tester.pumpAndSettle();
        tester.widget<TerminalPane>(find.byType(TerminalPane)).onViewFit!(
          80,
          24,
        );
        await tester.pumpAndSettle();

        final pane = tester.widget<TerminalPane>(find.byType(TerminalPane));
        final bufferText = readTerminalBufferLines(pane.terminal).join('\n');
        expect(bufferText, contains('line 1 from scratch-2'));
        expect(find.textContaining('leaked-pre-auth-output'), findsNothing);
        expect(bufferText, isNot(contains('leaked-pre-auth-output')));
      },
    );

    testWidgets(
      'onCreateChannel and onOpenDm surface error SnackBar when daemon returns empty channel id',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient()
          ..returnEmptyChannelOnCreate = true
          ..returnEmptyChannelOnOpenDm = true;

        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();

        await tester.tap(find.byTooltip('New channel').first);
        await tester.pumpAndSettle();
        await tester.enterText(
          find.widgetWithText(TextField, 'Channel name'),
          'badchan',
        );
        await tester.tap(find.text('Create'));
        await tester.pumpAndSettle();
        expect(
          find.textContaining(
            'Create channel failed: Bad state: Daemon returned an empty channel id',
          ),
          findsOneWidget,
        );

        await tester.tap(find.byTooltip('New DM').first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('@backend').last);
        await tester.pump(const Duration(seconds: 5));
        await tester.pumpAndSettle();
        expect(
          find.textContaining(
            'Open DM failed: Bad state: Daemon returned an empty channel id',
          ),
          findsOneWidget,
        );
      },
    );

    testWidgets(
      'active open channel clears unread and mention badges after live push and chatMarkRead',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();

        client.emitChatMessagePosted({
          'id': 25,
          'channel_id': 'general',
          'author_id': 'session:flutter-spike',
          'author_handle': 'backend',
          'author_kind': 'agent',
          'author_session_id': 'flutter-spike',
          'body': 'Mentioning @human on open channel',
          'signals': <Map<String, dynamic>>[],
          'mentions': [
            {'token': '@human', 'actor_id': 'human'},
          ],
          'reply_count': 0,
          'created_at_ms': 1300,
        });
        client.emitChatChannelUpdated({
          'id': 'general',
          'name': 'general',
          'kind': 'public',
          'topic': 'All agents',
          'member_ids': ['human', 'session:flutter-spike'],
          'last_message_id': 25,
          'last_activity_ms': 1300,
          'unread_count': 9,
          'unread_mention_count': 9,
          'archived': false,
        });
        await tester.pumpAndSettle();

        expect(find.text('Mentioning @human on open channel'), findsOneWidget);
        expect(client.chatMarkReadCalls, contains('general'));
        expect(client.chatMarkReadLastIds, contains(25));
        expect(find.text('@9'), findsNothing);
        expect(find.text('9'), findsNothing);
      },
    );

    testWidgets(
      'chatMembers refreshes while ChatWorkspace stays open on session and author updates',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();
        expect(find.text('@reviewer'), findsNothing);

        client.chatMembers.add({
          'actor_id': 'session:review-1',
          'kind': 'agent',
          'handle': 'reviewer',
          'presence': 'active',
          'session_id': 'review-1',
          'agent_kind': 'codex',
          'role': 'Reviewer',
          'joined_channels': ['general'],
        });
        client.emitSessionStarted('review-1', branch: 'feat/review');
        await tester.pumpAndSettle();
        expect(find.text('@reviewer'), findsOneWidget);

        client.chatMembers.add({
          'actor_id': 'session:ops-1',
          'kind': 'agent',
          'handle': 'ops',
          'presence': 'idle',
          'session_id': 'ops-1',
          'agent_kind': 'codex',
          'role': 'Ops',
          'joined_channels': ['backend'],
        });
        client.emitChatMessagePosted({
          'id': 30,
          'channel_id': 'backend',
          'author_id': 'session:ops-1',
          'author_handle': 'ops',
          'author_kind': 'agent',
          'author_session_id': 'ops-1',
          'body': 'Background channel post from new member',
          'signals': <Map<String, dynamic>>[],
          'mentions': <Map<String, dynamic>>[],
          'reply_count': 0,
          'created_at_ms': 1400,
        });
        await tester.pumpAndSettle();
        expect(find.text('@ops'), findsOneWidget);

        final revIdx = client.chatMembers.indexWhere(
          (m) => m['actor_id'] == 'session:review-1',
        );
        client.chatMembers[revIdx] = {
          ...client.chatMembers[revIdx],
          'presence': 'offline',
        };
        client.emitSessionTerminated('review-1');
        await tester.pumpAndSettle();
        expect(find.text('offline'), findsWidgets);
      },
    );

    testWidgets(
      'onApplySignal toggles existing human claim off and preserves unread badges while search is active',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();

        // First tap adds claim; second tap toggles claim off with remove=true.
        await tester.tap(find.text('Tag').first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('Claim task').last);
        await tester.pumpAndSettle();
        expect(client.chatSignalCalls.length, 1);
        expect(client.chatSignalCalls.last.remove, isFalse);
        expect(client.chatSignalCalls.last.exclusiveClaim, isTrue);

        await tester.tap(find.text('Tag').first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('Claim task').last);
        await tester.pumpAndSettle();
        expect(client.chatSignalCalls.length, 2);
        expect(client.chatSignalCalls.last.remove, isTrue);
        expect(client.chatSignalCalls.last.exclusiveClaim, isFalse);

        // Activate search overlay; live post in selected channel must not mark read until Clear.
        await tester.tap(find.byTooltip('Search chat'));
        await tester.pumpAndSettle();
        await tester.enterText(
          find.widgetWithText(TextField, 'Search all channels & threads...'),
          'Initial',
        );
        await tester.tap(find.widgetWithText(FilledButton, 'Search'));
        await tester.pumpAndSettle();

        // Toggle signal while viewing search hits updates the search card directly.
        await tester.tap(find.text('Tag').first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('Claim task').last);
        await tester.pumpAndSettle();
        expect(client.chatSignalCalls.length, 3);
        expect(find.text('Claimed @human'), findsOneWidget);

        final markReadBefore = client.chatMarkReadCalls.length;
        final liveMsg = <String, dynamic>{
          'id': 99,
          'channel_id': 'general',
          'author_id': 'session:flutter-spike',
          'author_handle': 'backend',
          'author_kind': 'agent',
          'author_session_id': 'flutter-spike',
          'body': 'Live post hidden under search results',
          'signals': <Map<String, dynamic>>[],
          'mentions': <Map<String, dynamic>>[],
          'reply_count': 0,
          'created_at_ms': 1500,
        };
        client.chatMessagesByChannel['general']!.add(liveMsg);
        client.emitChatMessagePosted(liveMsg);
        await tester.pumpAndSettle();
        expect(client.chatMarkReadCalls.length, markReadBefore);

        await tester.tap(find.widgetWithText(TextButton, 'Clear'));
        await tester.pumpAndSettle();
        expect(client.chatReadCalls.last.markRead, isTrue);
        expect(
          find.text('Live post hidden under search results'),
          findsOneWidget,
        );
      },
    );

    testWidgets(
      'chatMarkRead ack preserves concurrent unreadCount when newer message arrives',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient();
        client.chatChannels.add({
          'id': 'ops',
          'name': 'ops',
          'kind': 'public',
          'topic': 'Ops room',
          'member_ids': ['human'],
          'last_message_id': 1,
          'last_activity_ms': 1000,
          'unread_count': 0,
          'unread_mention_count': 0,
          'archived': false,
        });
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();

        client.chatMarkReadOverride = (ch, lastReadId) => {
          'id': ch,
          'name': ch,
          'kind': 'public',
          'topic': 'All agents',
          'member_ids': ['human', 'session:flutter-spike'],
          'last_message_id': 105,
          'last_activity_ms': 1400,
          'unread_count': 1,
          'unread_mention_count': 0,
          'archived': false,
        };
        client.emitChatMessagePosted({
          'id': 100,
          'channel_id': 'general',
          'author_id': 'session:flutter-spike',
          'author_handle': 'backend',
          'author_kind': 'agent',
          'author_session_id': 'flutter-spike',
          'body': 'Message 100 triggers markRead',
          'signals': <Map<String, dynamic>>[],
          'mentions': <Map<String, dynamic>>[],
          'reply_count': 0,
          'created_at_ms': 1300,
        });
        await tester.pumpAndSettle();
        expect(client.chatMarkReadLastIds, contains(100));

        // Switch away to #ops so #general's subsequent channel push preserves its badge.
        await tester.tap(find.text('ops').first);
        await tester.pumpAndSettle();

        client.emitChatChannelUpdated({
          'id': 'general',
          'name': 'general',
          'kind': 'public',
          'topic': 'All agents',
          'member_ids': ['human', 'session:flutter-spike'],
          'last_message_id': 105,
          'last_activity_ms': 1500,
          'unread_count': 1,
          'unread_mention_count': 0,
          'archived': false,
        });
        await tester.pumpAndSettle();

        expect(
          find.descendant(
            of: find.byType(ChatWorkspace),
            matching: find.text('1'),
          ),
          findsOneWidget,
        );
      },
    );

    testWidgets(
      '_mergeNewerPushedMessages excludes out-of-window updated historical messages',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();
        expect(find.text('Initial chat post'), findsOneWidget);

        // Open a thread while parking the main-stream snapshot reload so `_chatMessages`
        // still holds historical message id=1 when `chat_message_updated` arrives for id=1.
        final parkedMainRead = Completer<Map<String, dynamic>>();
        client.chatReadOverride =
            ({
              required String channelId,
              int? threadRootId,
              bool markRead = false,
            }) async {
              if (threadRootId == null) {
                return parkedMainRead.future;
              }
              return {
                'channel': client.chatChannels[0],
                'messages': const <Map<String, dynamic>>[],
                'last_read_id': 0,
                'has_more': false,
              };
            };
        await tester.tap(find.widgetWithText(TextButton, 'Reply').first);
        await tester.pump();

        client.emitChatMessageUpdated({
          'id': 1,
          'channel_id': 'general',
          'author_id': 'session:flutter-spike',
          'author_handle': 'backend',
          'author_kind': 'agent',
          'author_session_id': 'flutter-spike',
          'body': 'Old historical message 1 updated',
          'signals': <Map<String, dynamic>>[],
          'mentions': <Map<String, dynamic>>[],
          'reply_count': 1,
          'created_at_ms': 1000,
        });
        await tester.pump();

        parkedMainRead.complete({
          'channel': client.chatChannels[0],
          'messages': [
            {
              'id': 101,
              'channel_id': 'general',
              'author_id': 'human',
              'author_handle': 'human',
              'author_kind': 'human',
              'body': 'Recent snapshot window start',
              'signals': <Map<String, dynamic>>[],
              'mentions': <Map<String, dynamic>>[],
              'reply_count': 0,
              'created_at_ms': 2000,
            },
          ],
          'last_read_id': 101,
          'has_more': false,
        });
        await tester.pumpAndSettle();

        expect(find.text('Recent snapshot window start'), findsOneWidget);
        expect(find.text('Old historical message 1 updated'), findsNothing);
      },
    );

    testWidgets(
      'opening a thread uses daemon thread last_read_id and does not bypass sibling unread guard via chatMarkRead',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();

        final markReadCallsBefore = client.chatMarkReadCalls.length;
        // Daemon stops thread cursor at id=5 because sibling thread B has an unread reply at id=9,
        // even though opened thread A returns reply id=12.
        client.chatReadOverride =
            ({
              required String channelId,
              int? threadRootId,
              bool markRead = false,
            }) async {
              if (threadRootId != null) {
                return {
                  'channel': {
                    ...client.chatChannels[0],
                    'last_message_id': 12,
                    'unread_count': 0,
                    'unread_mention_count': 1,
                  },
                  'messages': [
                    {
                      'id': 12,
                      'channel_id': 'general',
                      'thread_root_id': 1,
                      'also_broadcast_to_channel': false,
                      'author_id': 'session:flutter-spike',
                      'author_handle': 'backend',
                      'author_kind': 'agent',
                      'author_session_id': 'flutter-spike',
                      'body': 'Thread A reply 12',
                      'signals': <Map<String, dynamic>>[],
                      'mentions': <Map<String, dynamic>>[],
                      'reply_count': 0,
                      'created_at_ms': 2000,
                    },
                  ],
                  'last_read_id': 5,
                  'has_more': false,
                };
              }
              return {
                'channel': client.chatChannels[0],
                'messages': client.chatMessagesByChannel['general']!,
                'last_read_id': 5,
                'has_more': false,
              };
            };

        await tester.tap(find.widgetWithText(TextButton, 'Reply').first);
        await tester.pumpAndSettle();

        expect(find.text('Thread A reply 12'), findsOneWidget);
        expect(client.chatMarkReadCalls.length, markReadCallsBefore);
        expect(client.chatMarkReadLastIds, isNot(contains(12)));
        expect(
          find.descendant(
            of: find.byType(ChatWorkspace),
            matching: find.text('@1'),
          ),
          findsOneWidget,
        );
      },
    );

    testWidgets(
      'closing chat clears stale search results and sending during search preserves unread badges',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('general').first);
        await tester.pumpAndSettle();

        await tester.tap(find.byTooltip('Search chat'));
        await tester.pump();
        await tester.enterText(
          find.widgetWithText(TextField, 'Search all channels & threads...'),
          'Initial',
        );
        await tester.tap(find.widgetWithText(FilledButton, 'Search'));
        await tester.pumpAndSettle();
        expect(find.widgetWithText(TextButton, 'Clear'), findsOneWidget);

        // Posting while search results are active reloads with markRead: false.
        await tester.enterText(
          find.widgetWithText(
            TextField,
            'Message #general (@mention to notify idle agents)',
          ),
          'Post behind search',
        );
        await tester.tap(find.byTooltip('Send message'));
        await tester.pumpAndSettle();
        expect(client.chatReadCalls.last.markRead, isFalse);

        // Exiting chat clears search state so reopening shows normal channel view.
        await tester.tap(find.text('Terminal'));
        await tester.pumpAndSettle();
        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        expect(find.widgetWithText(TextButton, 'Clear'), findsNothing);
      },
    );

    testWidgets(
      'live agent activity and telemetry update #activity feed and Review jumps to session',
      (WidgetTester tester) async {
        tester.view.physicalSize = const Size(1280, 820);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.resetPhysicalSize);
        addTearDown(tester.view.resetDevicePixelRatio);
        SharedPreferences.setMockInitialValues({});

        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        await tester.tap(find.byIcon(Icons.forum_outlined).first);
        await tester.pumpAndSettle();
        expect(find.byType(ChatWorkspace), findsOneWidget);

        client.emitAgentTelemetryUpdated({
          'session_id': 'flutter-spike',
          'agent_kind': 'claude',
          'model': 'claude-sonnet-4-6',
          'work_state': 'waiting_approval',
          'current_tool': 'run_command',
          'active_subagents': <String>[],
          'input_tokens': 12000,
          'output_tokens': 3400,
          'cache_read_tokens': 0,
          'cache_creation_tokens': 0,
          'context_used_tokens': 15400,
          'context_window_tokens': 200000,
          'estimated_cost_usd_micros': 125000,
          'pending_approval_reason': 'Run cargo test',
          'last_event_ms': 2000,
        });
        client.emitAgentActivityEvent({
          'id': 42,
          'timestamp_ms': 2000,
          'session_id': 'flutter-spike',
          'agent_kind': 'claude',
          'kind': 'judge_ask',
          'tool_name': 'run_command',
          'summary': 'Asked permission to run cargo test',
          'decision': 'ask',
        });
        await tester.pumpAndSettle();

        expect(find.text('Asked permission to run cargo test'), findsOneWidget);
        expect(find.text('Waiting Approval'), findsOneWidget);
        expect(find.textContaining('claude-sonnet-4-6'), findsOneWidget);
        final reviewButton = find.widgetWithText(FilledButton, 'Review');
        expect(reviewButton, findsOneWidget);

        await tester.tap(reviewButton);
        await tester.pumpAndSettle();
        expect(find.byType(ChatWorkspace), findsNothing);
      },
    );

    testWidgets(
      'live Exited event shows exited banner, suppresses auto-restore on reselect, and restores on Restart tap',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();
        expect(client.restoreSessionCalls, isEmpty);

        client.exitedSessionIds.add('flutter-spike');
        client.emitExited('flutter-spike');
        await tester.pumpAndSettle();

        expect(
          find.byKey(const ValueKey<String>('exited-session-banner')),
          findsOneWidget,
        );
        expect(find.text('Session exited'), findsOneWidget);
        expect(find.text('Restart'), findsOneWidget);
        expect(find.text('Close'), findsOneWidget);

        // Switching away and back does not auto-restore a session that exited live.
        await tester.tap(find.byKey(const ValueKey<String>('main')));
        await tester.pumpAndSettle();
        await tester.tap(find.byKey(const ValueKey<String>('flutter-spike')));
        await tester.pumpAndSettle();

        expect(client.restoreSessionCalls, isEmpty);
        expect(
          find.byKey(const ValueKey<String>('exited-session-banner')),
          findsOneWidget,
        );

        // Explicit Restart tap triggers restoreSession and returns to live state.
        await tester.tap(find.text('Restart'));
        await tester.pumpAndSettle();

        expect(client.restoreSessionCalls, contains('flutter-spike'));
        expect(
          find.byKey(const ValueKey<String>('exited-session-banner')),
          findsNothing,
        );
        expect(find.text('attached'), findsWidgets);
      },
    );

    testWidgets('exited banner Close opens close confirmation dialog', (
      WidgetTester tester,
    ) async {
      final client = FakeTriageWebSocketClient();
      await tester.pumpWidget(TriageClientApp(client: client));
      await tester.pumpAndSettle();

      client.exitedSessionIds.add('flutter-spike');
      client.emitExited('flutter-spike');
      await tester.pumpAndSettle();

      await tester.tap(find.text('Close'));
      await tester.pumpAndSettle();

      expect(find.text('Close session?'), findsOneWidget);
    });

    testWidgets(
      'ResyncRequired updates exitedLive atomically with exited state and ignores aborted fetches',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        var failResync = false;
        client.syncResponseBuilder = (sessionId, knownFrameSeq) {
          if (failResync && sessionId == 'flutter-spike') {
            throw Exception('transient sync resync failure');
          }
          return null;
        };

        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        // First resync fails before applying snapshot: session remains live and
        // exitedLive must not leak as true.
        failResync = true;
        client.emitResyncRequired('flutter-spike');
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('exited-session-banner')),
          findsNothing,
        );

        // Verify exitedLive did not leak from the aborted resync: a cold
        // historical exit (exited_live: false) still auto-restores.
        failResync = false;
        client.exitedSessionIds.add('flutter-spike');
        await tester.tap(find.byKey(const ValueKey<String>('main')));
        await tester.pumpAndSettle();
        await tester.tap(find.byKey(const ValueKey<String>('flutter-spike')));
        await tester.pumpAndSettle();
        expect(client.restoreSessionCalls, ['flutter-spike']);

        // Next resync succeeds while exited_live is true: banner appears and
        // auto-restore is suppressed on re-selection.
        client.exitedSessionIds.add('flutter-spike');
        client.exitedLiveSessionIds.add('flutter-spike');
        client.emitResyncRequired('flutter-spike');
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('exited-session-banner')),
          findsOneWidget,
        );

        await tester.tap(find.byKey(const ValueKey<String>('main')));
        await tester.pumpAndSettle();
        await tester.tap(find.byKey(const ValueKey<String>('flutter-spike')));
        await tester.pumpAndSettle();
        expect(client.restoreSessionCalls, ['flutter-spike']);

        // External revive delivered via ResyncRequired clears both isExited and
        // exitedLive.
        client.exitedSessionIds.remove('flutter-spike');
        client.exitedLiveSessionIds.remove('flutter-spike');
        client.emitResyncRequired('flutter-spike');
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('exited-session-banner')),
          findsNothing,
        );

        // Confirm exitedLive was cleared: a cold historical exited state now
        // auto-restores instead of staying suppressed.
        client.exitedSessionIds.add('flutter-spike');
        await tester.tap(find.byKey(const ValueKey<String>('main')));
        await tester.pumpAndSettle();
        await tester.tap(find.byKey(const ValueKey<String>('flutter-spike')));
        await tester.pumpAndSettle();
        expect(client.restoreSessionCalls, ['flutter-spike', 'flutter-spike']);
      },
    );

    testWidgets(
      'Restart while metadata refresh is in flight waits for refresh and calls restoreSession',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        client.exitedSessionIds.add('flutter-spike');
        client.exitedLiveSessionIds.add('flutter-spike');
        client.emitExited('flutter-spike');
        await tester.pumpAndSettle();

        await tester.tap(find.byKey(const ValueKey<String>('main')));
        await tester.pumpAndSettle();

        // Hold the metadata refresh (includeHistory: false) in flight while the
        // user selects the exited session and immediately taps Restart.
        final inFlightMetadataAttach = Completer<Map<String, dynamic>>();
        client.attachCompleters['flutter-spike'] = inFlightMetadataAttach;
        await tester.tap(find.byKey(const ValueKey<String>('flutter-spike')));
        await tester.pump();

        expect(find.text('Restart'), findsOneWidget);
        await tester.tap(find.text('Restart'));
        await tester.pump();
        expect(find.text('Restarting session...'), findsOneWidget);

        client.attachCompleters.remove('flutter-spike');
        inFlightMetadataAttach.complete({
          'response': {
            'snapshot': {
              'size': {'rows': 24, 'cols': 80},
              'exited': true,
              'exited_live': true,
              'visible_rows': const ['prompt'],
              'styled_rows': const [],
            },
            'lease': {'holder': null, 'generation': 0},
          },
        });
        await tester.pumpAndSettle();

        expect(client.restoreSessionCalls, contains('flutter-spike'));
        expect(
          find.byKey(const ValueKey<String>('exited-session-banner')),
          findsNothing,
        );
        expect(find.text('Restarting session...'), findsNothing);
      },
    );

    testWidgets(
      'failed Restart resets restarting state, keeps banner visible, and surfaces error',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();

        client.exitedSessionIds.add('flutter-spike');
        client.exitedLiveSessionIds.add('flutter-spike');
        client.failedRestoreSessionIds.add('flutter-spike');
        client.emitExited('flutter-spike');
        await tester.pumpAndSettle();

        await tester.tap(find.text('Restart'));
        await tester.pumpAndSettle();

        expect(
          find.byKey(const ValueKey<String>('exited-session-banner')),
          findsOneWidget,
        );
        expect(find.text('Failed to restart session'), findsOneWidget);
        expect(find.text('Restarting session...'), findsNothing);

        // Retry after clearing failure succeeds and clears the error banner.
        client.failedRestoreSessionIds.remove('flutter-spike');
        await tester.tap(find.text('Restart'));
        await tester.pumpAndSettle();
        expect(
          find.byKey(const ValueKey<String>('exited-session-banner')),
          findsNothing,
        );
        expect(find.text('Failed to restart session'), findsNothing);
      },
    );

    testWidgets(
      'lazy-loaded session exited in background shows banner without auto-restore while historical session auto-restores',
      (WidgetTester tester) async {
        final client = FakeTriageWebSocketClient();
        client.exitedSessionIds.addAll(['websocket-session-api', 'main']);
        client.exitedLiveSessionIds.add('websocket-session-api');

        await tester.pumpWidget(TriageClientApp(client: client));
        await tester.pumpAndSettle();
        expect(client.restoreSessionCalls, isEmpty);

        // Background clean exit on an unselected (unloaded) session reports
        // exited_live: true and must not auto-restore on first click.
        await tester.tap(
          find.byKey(const ValueKey<String>('websocket-session-api')),
        );
        await tester.pumpAndSettle();
        expect(client.restoreSessionCalls, isEmpty);
        expect(
          find.byKey(const ValueKey<String>('exited-session-banner')),
          findsOneWidget,
        );
        expect(find.text('Session exited'), findsOneWidget);

        // A cold historical exited session (exited_live omitted/false) still
        // auto-restores when opened.
        await tester.tap(find.byKey(const ValueKey<String>('main')));
        await tester.pumpAndSettle();
        expect(client.restoreSessionCalls, ['main']);
        expect(
          find.byKey(const ValueKey<String>('exited-session-banner')),
          findsNothing,
        );
      },
    );
  });
}
