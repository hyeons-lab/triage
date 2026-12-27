import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:archive/archive.dart';
import 'package:flutter/foundation.dart';
import 'package:web_socket_channel/web_socket_channel.dart';
import 'package:triage_client/generated/triage_triage.generated_generated.dart'
    as fbs;
import 'package:triage_client/services/history_http.dart';

typedef WebSocketChannelFactory = WebSocketChannel Function(Uri uri);

/// Thrown when the daemon refuses a request because this client is not paired:
/// the bearer token was revoked or expired, or it belongs to a different client
/// id (a reinstall wipes the keystore-backed client id, so the stored token no
/// longer matches the id we send). Retrying is futile (the same token fails
/// identically forever), so callers must re-pair rather than reconnect.
///
/// A distinct type rather than a message substring, so that routing to the
/// pairing screen does not depend on how the daemon words the error.
class TriageAuthException implements Exception {
  TriageAuthException(this.message);

  final String message;

  // Callers display this straight to the user (stripping only an `Exception: `
  // prefix), so a `TriageAuthException: ` prefix here would leak into the UI.
  @override
  String toString() => message;
}

/// Thrown when a remote daemon predates `SyncTerminal` / `FetchTerminalRows`
/// cell-grid synchronization and rejects the request as an unrecognized payload
/// or variant. Callers surface a clear daemon-upgrade-required message.
class TriageUnsupportedProtocolException implements Exception {
  TriageUnsupportedProtocolException(this.message);

  final String message;

  @override
  String toString() => message;
}

bool isUnsupportedTerminalSyncError(Object error) {
  if (error is TriageUnsupportedProtocolException) return true;
  final text = error.toString().toLowerCase();
  return text.contains('unknown variant') &&
          (text.contains('sync_terminal') ||
              text.contains('fetch_terminal_rows')) ||
      text.contains('unsupported_payload') ||
      text.contains('not recognized or supported by triage');
}

/// The daemon's error code for a request refused because the connection has not
/// paired (`TransportError::Unauthorized`, whose message is the same string).
const _unauthorizedCode = 'unauthorized';

bool _isUnauthorized(String value) =>
    value.trim().toLowerCase() == _unauthorizedCode;

/// WebSocket subprotocols offered at connect, in descending preference.
/// The daemon defaults to FlatBuffers whenever `triage-flatbuffers` is offered
/// or when no subprotocol header is received. JSON is offered as a fallback
/// for daemons that predate the binary format, or can be explicitly negotiated
/// by requesting `triage-json` alone.
///
/// [TriageWebSocketClient.isFlatBuffersNegotiated] defaults to FlatBuffers unless
/// the server explicitly selected JSON (`triage-json`). This ensures proxies
/// that strip subprotocol headers continue using the high-performance binary transport.
const websocketSubprotocols = <String>[flatBuffersSubprotocol, jsonSubprotocol];

/// The subprotocol token that selects the binary encoding.
const flatBuffersSubprotocol = 'triage-flatbuffers';

/// The subprotocol token that selects the JSON encoding.
const jsonSubprotocol = 'triage-json';

/// One session's rail metadata as `listSessionContexts` returns it.
///
/// Distinct from the wire type `fbs.SessionContextEntry`: this is the decoded
/// shape both transports agree on.
///
/// Named because the same shape is spelled out at every hop between the socket
/// and the rail; adding `lastActivityMs` was a five-site edit without it.
typedef SessionContextRecord = ({
  String? repositoryRoot,
  String? worktreeRoot,
  String? branch,
  int lastActivityMs,
  int lastInputMs,
});

/// One session's tool-call auto-approval judge policy.
typedef SessionJudgePolicyRecord = ({bool? explicit, bool effective});

/// Status of the agent tool-call approval hook on disk.
typedef JudgeHookStatusRecord = ({
  String path,
  bool exists,
  bool enabled,
  bool shimInstalled,
});

/// A single past decision record from the approval judge.
typedef JudgeRecordItem = ({
  String timestamp,
  String sessionId,
  String toolName,
  String? commandLine,
  String decision,
  String source,
  String reason,
});

/// Active approval judge rules.
typedef JudgeRulesRecord = ({
  List<String> builtinAllowCommands,
  List<String> customAllowCommands,
  List<String> builtinDenySubstrings,
  List<String> customDenySubstrings,
});

/// Rail layout state containing pinned group keys, pinned session IDs, and custom session labels.
typedef RailLayoutRecord = ({
  List<String> groupKeys,
  List<String> sessionIds,
  Map<String, String> customLabels,
});

/// Daemon-host disk space for the volume holding the daemon's state.
/// 0/0 means the daemon could not probe it (or predates stats entirely).
typedef DaemonStatsRecord = ({
  int diskFreeBytes,
  int diskTotalBytes,
  int? cpuPercent,
  int? batteryPercent,
  String batteryState,
});

/// Whether a poll result is worth rendering over the current reading. A
/// record with no usable leg is a transient probe failure, not an empty
/// machine: the poller keeps the last good reading instead of flickering
/// the lines out.
bool isUsableDaemonStats(DaemonStatsRecord? stats) {
  return stats != null &&
      (stats.diskTotalBytes > 0 ||
          stats.cpuPercent != null ||
          stats.batteryPercent != null);
}

/// Merges [incoming] over [previous] per leg so a transient unknown on one
/// probe (e.g. a 0/0 disk read, a zero-delta CPU sample, or a failed battery
/// read) keeps that leg's last good reading instead of flickering its line or
/// segment out when a sibling leg succeeds.
DaemonStatsRecord mergeDaemonStats(
  DaemonStatsRecord? previous,
  DaemonStatsRecord incoming,
) {
  if (previous == null) return incoming;
  final hasDisk = incoming.diskTotalBytes > 0;
  final hasBattery = incoming.batteryPercent != null;
  return (
    diskFreeBytes: hasDisk ? incoming.diskFreeBytes : previous.diskFreeBytes,
    diskTotalBytes: hasDisk ? incoming.diskTotalBytes : previous.diskTotalBytes,
    cpuPercent: incoming.cpuPercent ?? previous.cpuPercent,
    batteryPercent: hasBattery
        ? incoming.batteryPercent
        : previous.batteryPercent,
    batteryState: hasBattery ? incoming.batteryState : previous.batteryState,
  );
}

/// Reads daemon stats out of a `hello` or `get_daemon_stats` response map.
/// Both carry the same keys; absent disk keys read as unknown (0/0), so a
/// hello from a daemon predating stats degrades to hidden lines. Host
/// percents normalize here for both protocols: negative (the FlatBuffers
/// unknown sentinel) reads as null, above 100 clamps, and an unrecognized
/// battery state reads as unknown.
DaemonStatsRecord daemonStatsFromResponse(Map<String, dynamic> response) {
  int? legibleInt(String key) {
    final raw = response[key];
    if (raw is! num || !raw.isFinite) return null;
    return raw.toInt();
  }

  int? legiblePercent(String key) {
    final value = legibleInt(key);
    if (value == null || value < 0) return null;
    return value > 100 ? 100 : value;
  }

  final rawState = response['battery_state']?.toString().toLowerCase();
  const knownStates = {'unknown', 'charging', 'discharging', 'full'};
  return (
    diskFreeBytes: legibleInt('disk_free_bytes') ?? 0,
    diskTotalBytes: legibleInt('disk_total_bytes') ?? 0,
    cpuPercent: legiblePercent('cpu_percent'),
    batteryPercent: legiblePercent('battery_percent'),
    batteryState: knownStates.contains(rawState) ? rawState! : 'unknown',
  );
}

/// Extracts and decompresses the raw output-history tail from a parsed snapshot map.
///
/// Supports:
/// - Uint8List: decoded binary FlatBuffers payloads.
/// - String: field-level compressed base64 gzip string from JSON payloads,
///   falling back to raw base64 bytes if uncompressed.
/// - `List<dynamic>`: legacy uncompressed JSON integer byte arrays.
Uint8List rawOutputFromSnapshot(Map<String, dynamic> snapshot) {
  return historyBytesFromField(snapshot['raw_output']);
}

/// Extracts the journaled scrollback prefix (lines at or older than the
/// raw window seam) from a parsed snapshot map. Empty from old hosts; same
/// encodings as the raw tail.
Uint8List rawOutputPrefixFromSnapshot(Map<String, dynamic> snapshot) {
  return historyBytesFromField(snapshot['raw_output_prefix']);
}

bool _isDefaultBlankSpanStyle(dynamic style) {
  if (style is! Map) return true;
  return style['background'] == null &&
      style['underline'] != true &&
      style['reverse'] != true;
}

/// Encodes the snapshot's visible `styled_rows` and `cursor` into an ANSI
/// byte stream that paints the authoritative visible viewport after
/// `raw_output_prefix` when a snapshot splits history across
/// `raw_output_prefix` and `raw_output`.
///
/// `raw_output_prefix` holds all scrolled lines up to row 0 of the visible
/// screen, ending with `\r\n` so the last `rows - 1` lines of the prefix are
/// still sitting on visible rows `0 .. rows - 2` of the client emulator.
/// Replaying a cursor-addressed `raw_output` tail (which begins mid-session
/// at `seam > 0` and uses relative/absolute cursor positioning without
/// scrolling `rows - 1` times) would overwrite those prefix lines in place.
/// Writing `styled_rows` separated by `\r\n` with autowrap disabled (`DECAWM`
/// `\x1b[?7l`) advances the emulator by `rows - 1` lines (pushing 100% of
/// `raw_output_prefix` into scrollback above visible row 0) and paints the
/// exact visible screen and cursor position.
Uint8List rawOutputViewportFromSnapshot(
  Map<String, dynamic> snapshot, {
  Uint8List? decodedPrefix,
  Uint8List? decodedRawOutput,
}) {
  final prefix = decodedPrefix ?? rawOutputPrefixFromSnapshot(snapshot);
  if (prefix.isEmpty) {
    return Uint8List(0);
  }
  final rawOutput = decodedRawOutput ?? rawOutputFromSnapshot(snapshot);
  if (rawOutput.isEmpty) {
    return Uint8List(0);
  }
  final styledRows = snapshot['styled_rows'];
  if (styledRows is! List || styledRows.isEmpty) {
    return Uint8List(0);
  }
  final buf = StringBuffer('\x1b[?7l');
  if (!prefix.contains(0x0a)) {
    buf.write('\x1b[H');
  }
  for (var i = 0; i < styledRows.length; i++) {
    if (i > 0) {
      buf.write('\r\n');
    }
    buf.write('\x1b[0m');
    final row = styledRows[i];
    if (row is Map) {
      final rawSpans = row['spans'];
      if (rawSpans is List && rawSpans.isNotEmpty) {
        var endSpan = rawSpans.length;
        while (endSpan > 0) {
          final last = rawSpans[endSpan - 1];
          if (last is! Map) {
            endSpan--;
            continue;
          }
          final text = last['text']?.toString() ?? '';
          if (text.trim().isEmpty && _isDefaultBlankSpanStyle(last['style'])) {
            endSpan--;
          } else {
            break;
          }
        }
        for (var s = 0; s < endSpan; s++) {
          final span = rawSpans[s];
          if (span is! Map) continue;
          var text = span['text']?.toString() ?? '';
          if (s == endSpan - 1 && _isDefaultBlankSpanStyle(span['style'])) {
            text = text.trimRight();
          }
          if (text.isEmpty) continue;
          final style = span['style'];
          buf.write('\x1b[0');
          if (style is Map) {
            if (style['bold'] == true) buf.write(';1');
            if (style['dim'] == true) buf.write(';2');
            if (style['italic'] == true) buf.write(';3');
            if (style['underline'] == true) buf.write(';4');
            if (style['reverse'] == true) buf.write(';7');
            final fg = style['foreground'];
            if (fg is Map) {
              final r = fg['red'] as int? ?? 0;
              final g = fg['green'] as int? ?? 0;
              final b = fg['blue'] as int? ?? 0;
              buf.write(';38;2;$r;$g;$b');
            }
            final bg = style['background'];
            if (bg is Map) {
              final r = bg['red'] as int? ?? 0;
              final g = bg['green'] as int? ?? 0;
              final b = bg['blue'] as int? ?? 0;
              buf.write(';48;2;$r;$g;$b');
            }
          }
          buf.write('m');
          buf.write(text);
        }
      }
    }
    buf.write('\x1b[0m');
  }
  buf.write('\x1b[?7h');
  final styledRowsStart = snapshot['styled_rows_start'] as int? ?? 0;
  final cursor = snapshot['cursor'];
  if (cursor is Map) {
    final rawRow = cursor['row'] as int? ?? styledRowsStart;
    final col = (cursor['col'] as int? ?? 0).clamp(0, 10000);
    final visible = cursor['visible'] as bool? ?? true;
    final viewportRow = (rawRow - styledRowsStart).clamp(
      0,
      styledRows.length - 1,
    );
    final rowsUp = (styledRows.length - 1) - viewportRow;
    buf.write('\r');
    if (rowsUp > 0) {
      buf.write('\x1b[${rowsUp}A');
    }
    if (col > 0) {
      buf.write('\x1b[${col}C');
    }
    buf.write(visible ? '\x1b[?25h' : '\x1b[?25l');
  }
  if (snapshot['bracketed_paste_enabled'] == true) {
    buf.write('\x1b[?2004h');
  }
  return Uint8List.fromList(utf8.encode(buf.toString()));
}

/// Whether a parsed snapshot carries replayable history: either the raw
/// tail or the journaled prefix counts. A prefix-only snapshot is
/// reachable when the raw tail is empty but offset-0 journal survivors
/// remain (a failed tail read re-queries the journal at seam 0, so only
/// records stamped exactly 0 ride along); the restore fallback must not
/// discard it as history-less.
bool snapshotCarriesHistory(Map<String, dynamic> snapshot) {
  return rawOutputFromSnapshot(snapshot).isNotEmpty ||
      rawOutputPrefixFromSnapshot(snapshot).isNotEmpty;
}

/// Decodes one compressed-bytes history field (snapshot tail or fetch page)
/// from either transport encoding into raw PTY bytes.
Uint8List historyBytesFromField(dynamic raw) {
  if (raw is Uint8List) return raw;
  if (raw is String) {
    if (raw.isEmpty) return Uint8List(0);
    try {
      final decoded = base64Decode(raw);
      final isGzip =
          decoded.length >= 2 && decoded[0] == 0x1f && decoded[1] == 0x8b;
      if (isGzip) {
        // Fast-path gzip footer ISIZE check (last 4 bytes of RFC 1952 payload)
        if (decoded.length >= 8) {
          final isize = ByteData.sublistView(
            decoded,
            decoded.length - 4,
          ).getUint32(0, Endian.little);
          if (isize > 16 * 1024 * 1024) {
            return Uint8List(0);
          }
        }
        try {
          final decompressed = GZipDecoder().decodeBytes(decoded, verify: true);
          if (decompressed.length > 16 * 1024 * 1024) {
            return Uint8List(0);
          }
          return Uint8List.fromList(decompressed);
        } catch (_) {
          // Corrupted or truncated gzip stream; reject rather than feeding garbage bytes to xterm.
          return Uint8List(0);
        }
      }
      return decoded;
    } catch (_) {
      return Uint8List(0);
    }
  }
  if (raw is List) {
    try {
      return Uint8List.fromList(raw.cast<int>());
    } catch (_) {
      return Uint8List(0);
    }
  }
  return Uint8List(0);
}

const int maxHistoryFramePayloadBytes = maxHistoryResponseBytes;

/// Decodes a `THS1` binary history frame into a snapshot-compatible map with
/// `raw_output_prefix` and `raw_output` populated as zero-copy [Uint8List]
/// subviews.
Map<String, dynamic> decodeHistoryFrame(Uint8List bytes) {
  if (bytes.length < 16 ||
      bytes[0] != 0x54 ||
      bytes[1] != 0x48 ||
      bytes[2] != 0x53 ||
      bytes[3] != 0x31) {
    throw const FormatException('Invalid THS1 history frame header');
  }
  final header = ByteData.sublistView(bytes, 0, 16);
  final metaLen = header.getUint32(4, Endian.little);
  final prefixLen = header.getUint32(8, Endian.little);
  final rawLen = header.getUint32(12, Endian.little);
  final payloadBytes = metaLen + prefixLen + rawLen;
  if (payloadBytes > maxHistoryFramePayloadBytes) {
    throw FormatException(
      'THS1 history frame payload ($payloadBytes bytes) exceeds 16 MiB limit',
    );
  }
  final expectedTotal = 16 + payloadBytes;
  if (bytes.length < expectedTotal) {
    throw FormatException(
      'Truncated THS1 history frame (${bytes.length} < $expectedTotal)',
    );
  }
  const metaOffset = 16;
  final prefixOffset = metaOffset + metaLen;
  final rawOffset = prefixOffset + prefixLen;
  final metaJson = utf8.decode(
    Uint8List.sublistView(bytes, metaOffset, prefixOffset),
  );
  final decoded = jsonDecode(metaJson);
  final result = decoded is Map<String, dynamic>
      ? Map<String, dynamic>.from(decoded)
      : <String, dynamic>{};
  result['raw_output_prefix'] = Uint8List.sublistView(
    bytes,
    prefixOffset,
    rawOffset,
  );
  result['raw_output'] = Uint8List.sublistView(
    bytes,
    rawOffset,
    rawOffset + rawLen,
  );
  return result;
}

class TriageWebSocketClient {
  TriageWebSocketClient(
    this.uri, {
    WebSocketChannelFactory? channelFactory,
    HistoryHttpFetcher? httpFetcher,
  }) : _channelFactory =
           channelFactory ??
           ((uri) =>
               WebSocketChannel.connect(uri, protocols: websocketSubprotocols)),
       _httpFetcher = httpFetcher;

  final Uri uri;
  final WebSocketChannelFactory _channelFactory;
  final HistoryHttpFetcher? _httpFetcher;
  WebSocketChannel? _channel;
  String? _authClientId;
  String? _authToken;

  /// True when a dedicated HTTP history transport is available for this client.
  bool get hasHttpHistoryTransport => _channel != null || _httpFetcher != null;
  // The current channel's listener, kept so it can be cancelled when the channel
  // is retired. A half-open socket never ends its own stream, so without this
  // the subscription — and the channel and socket it holds — would outlive every
  // reconnect.
  StreamSubscription<dynamic>? _subscription;

  final Map<String, Completer<Map<String, dynamic>>> _pendingRequests = {};
  final Map<String, String> _pendingRequestTypes = {};
  final Map<String, Timer> _requestTimers = {};
  final StreamController<Map<String, dynamic>> _eventController =
      StreamController<Map<String, dynamic>>.broadcast();

  Stream<Map<String, dynamic>> get events => _eventController.stream;

  int _requestIdCounter = 0;

  bool get isConnected => _channel != null;

  // Monotonic proof-of-life: any inbound frame (response, event, output)
  // shows the socket delivers, even when one request is slow behind a big
  // one on the daemon's serial per-connection queue.
  final Stopwatch _rxStopwatch = Stopwatch();
  int _lastRxElapsedMs = 0;

  /// Milliseconds since any frame arrived. Zero when disconnected or before the first connect.
  int get millisSinceLastInbound => (isConnected && _rxStopwatch.isRunning)
      ? _rxStopwatch.elapsedMilliseconds - _lastRxElapsedMs
      : 0;

  /// Default to FlatBuffers unless the server explicitly negotiated JSON.
  /// This ensures connections through reverse proxies that strip
  /// Sec-WebSocket-Protocol headers still default to binary FlatBuffers.
  bool get isFlatBuffersNegotiated =>
      isConnected && _channel?.protocol != jsonSubprotocol;

  /// How long [connect] waits for the WebSocket handshake before failing.
  ///
  /// `WebSocketChannel.ready` has no deadline of its own, so a half-open socket
  /// (routine on a phone whose network changed while the app was backgrounded)
  /// leaves it pending for as long as the OS keeps retransmitting. Callers
  /// treat a connect that is still in flight as "one is already running, don't
  /// start another", so a `ready` that never settles wedges reconnection
  /// entirely. Bounding it guarantees every attempt terminates and can retry.
  static const Duration connectTimeout = Duration(seconds: 10);

  /// How long a request waits for its response before failing. Note this does
  /// not close the socket: a request can time out on a connection that stays
  /// open, so callers must not treat "still connected" as "still working".
  static const Duration requestTimeout = Duration(seconds: 10);

  /// How long [disconnect] waits for the close handshake before abandoning the
  /// socket.
  static const Duration closeTimeout = Duration(seconds: 2);

  Future<void> connect() async {
    if (_channel != null) return;

    WebSocketChannel? channel;
    StreamSubscription<dynamic>? subscription;
    // Set when the channel dies before this call takes ownership of it — the
    // handlers below can't report that through `_channel`, because it isn't
    // ours yet.
    var diedBeforeOwned = false;
    try {
      final pending = _channelFactory(uri);
      channel = pending;
      subscription = pending.stream.listen(
        (message) {
          _handleIncomingMessage(message);
        },
        // Only the channel this client currently owns may tear it down. A
        // channel abandoned by a timed-out connect dies later, on its own
        // schedule — by then it may not be the current one, and disowning a
        // healthy successor here would drop a live connection. Same guard as
        // `writeInput`'s error path.
        onError: (error) {
          if (!identical(_channel, pending)) {
            diedBeforeOwned = true;
            return;
          }
          _cleanupPendingRequests();
          _channel = null;
          _subscription = null;
          _eventController.add({
            'type': 'connection_closed',
            'error': error.toString(),
          });
        },
        onDone: () {
          if (!identical(_channel, pending)) {
            diedBeforeOwned = true;
            return;
          }
          _cleanupPendingRequests();
          _channel = null;
          _subscription = null;
          _eventController.add({'type': 'connection_closed'});
        },
      );
      await pending.ready.timeout(connectTimeout);
      // A server that accepts the upgrade and closes immediately delivers
      // `onDone` in the gap between `ready` completing and the line below. Left
      // unchecked we would store a corpse and report it as connected — every
      // later write would vanish into it — so fail the connect instead.
      if (diedBeforeOwned) {
        throw StateError('WebSocket closed during the handshake');
      }
      _channel = pending;
      _subscription = subscription;
      _rxStopwatch
        ..reset()
        ..start();
      _lastRxElapsedMs = 0;
    } catch (error) {
      // This attempt never took ownership (`_channel` is assigned only on
      // success), so the same rule as the handlers above applies: if another
      // connect has since installed a live channel, leave it and its in-flight
      // requests alone. Only clean up when nothing has taken over.
      if (_channel == null) {
        _cleanupPendingRequests();
      }
      // A timeout does not cancel the handshake it gave up on, so retire this
      // channel for good: stop listening to it and close the socket. Left
      // subscribed, it would still be delivering frames — and running the
      // handlers above — long after this attempt was abandoned.
      unawaited(subscription?.cancel().catchError((_) {}));
      unawaited(channel?.sink.close().catchError((_) {}));
      rethrow;
    }
  }

  void _handleIncomingMessage(dynamic messageData) {
    _lastRxElapsedMs = _rxStopwatch.elapsedMilliseconds;
    try {
      final Map<String, dynamic> message;
      final binaryMessage = _asBinaryMessage(messageData);
      if (binaryMessage != null) {
        message = _parseFlatBuffers(binaryMessage);
      } else {
        message = jsonDecode(messageData.toString()) as Map<String, dynamic>;
      }
      final type = message['type'] as String?;

      if (type == 'response') {
        final id = message['id']?.toString();
        final result = message['result'] as Map<String, dynamic>?;
        if (id != null && _pendingRequests.containsKey(id)) {
          _requestTimers.remove(id)?.cancel();
          _pendingRequestTypes.remove(id);
          _pendingRequests.remove(id)!.complete(result ?? {});
        }
      } else if (type == 'error') {
        final id = message['id']?.toString();
        final error = message['error'] as Map<String, dynamic>?;
        final code = error?['code']?.toString();
        final errorMessage =
            error?['message']?.toString() ?? code ?? 'Unknown error';
        final lowerCode = (code ?? '').toLowerCase();
        final lowerMsg = errorMessage.toLowerCase();
        final looksLikeUnsupportedProtocol =
            lowerCode == 'unsupported_payload' ||
            lowerCode == 'invalid_flatbuffer' ||
            lowerMsg.contains('unknown variant') ||
            lowerMsg.contains('not recognized or supported');
        if (id != null && _pendingRequests.containsKey(id)) {
          _requestTimers.remove(id)?.cancel();
          final requestType = _pendingRequestTypes.remove(id);
          final isUnsupportedSync =
              (requestType == 'sync_terminal' ||
                  requestType == 'fetch_terminal_rows') &&
              looksLikeUnsupportedProtocol;
          // Classify pairing failures here, at the one place that sees the
          // daemon's error code, so callers route to pairing on a type rather
          // than sniffing message text. Fall back to the message only when
          // there is no code at all.
          final Object failure;
          if (_isUnauthorized(code ?? errorMessage)) {
            failure = TriageAuthException(errorMessage);
          } else if (isUnsupportedSync) {
            failure = TriageUnsupportedProtocolException(errorMessage);
          } else {
            failure = Exception(errorMessage);
          }
          _pendingRequests.remove(id)!.completeError(failure);
        } else if (id == null && looksLikeUnsupportedProtocol) {
          String? matchedId;
          for (final entry in _pendingRequestTypes.entries) {
            if (entry.value == 'sync_terminal' ||
                entry.value == 'fetch_terminal_rows') {
              matchedId = entry.key;
              break;
            }
          }
          if (matchedId != null && _pendingRequests.containsKey(matchedId)) {
            _requestTimers.remove(matchedId)?.cancel();
            _pendingRequestTypes.remove(matchedId);
            _pendingRequests
                .remove(matchedId)!
                .completeError(
                  TriageUnsupportedProtocolException(errorMessage),
                );
          } else {
            _eventController.add(message);
          }
        } else {
          _eventController.add(message);
        }
      } else if (type == 'event') {
        _eventController.add(message);
      } else if (type == 'subscription_closed') {
        _eventController.add(message);
      } else if (type == 'session_snippet_updated') {
        // Connection-wide push (not tied to a request or subscription); forward
        // to the app so it can update the session's rail snippet live.
        _eventController.add(message);
      } else if (type == 'session_context_updated') {
        // Connection-wide push: a session's working directory / git context
        // changed. Forward so the rail's repo·branch·worktree (or cwd) line
        // stays fresh without re-attaching.
        _eventController.add(message);
      } else if (type == 'session_judge_policy_updated') {
        // Connection-wide push: a session's tool-call judge policy changed.
        // Forward so the rail / sidebar badge updates in real-time.
        _eventController.add(message);
      } else if (type == 'rail_pins_updated') {
        // Connection-wide push: rail pins or rail order changed.
        _eventController.add(message);
      } else if (type == 'session_custom_label_updated') {
        // Connection-wide push: a session's custom label changed.
        _eventController.add(message);
      } else if (type == 'session_started') {
        // Connection-wide push: a new session was started on the daemon.
        _eventController.add(message);
      } else if (type == 'session_terminated') {
        // Connection-wide push: a session was shut down or deleted.
        _eventController.add(message);
      } else if (type == 'chat_message_posted' ||
          type == 'chat_message_updated' ||
          type == 'chat_channel_updated' ||
          type == 'agent_activity_event' ||
          type == 'agent_telemetry_updated') {
        _eventController.add(message);
      }
      // No branch for `update_available`: this client has never forwarded that
      // push, on JSON any more than on FlatBuffers, and nothing subscribes to
      // it. Both decoders produce it identically (see `_parseFlatBuffers`) and
      // both drop it here — parity preserved, behaviour unchanged. Wiring it up
      // is a self-update change, not a transport one.
    } catch (error) {
      debugPrint(
        'Failed to parse WebSocket message '
        '(${messageData.runtimeType}): $error',
      );
      _eventController.add({
        'type': 'protocol_error',
        'error': error.toString(),
      });
    }
  }

  Uint8List? _asBinaryMessage(dynamic messageData) {
    if (messageData is Uint8List) {
      return messageData;
    }
    if (messageData is ByteData) {
      return messageData.buffer.asUint8List(
        messageData.offsetInBytes,
        messageData.lengthInBytes,
      );
    }
    if (messageData is ByteBuffer) {
      return messageData.asUint8List();
    }
    if (messageData is List<int>) {
      return Uint8List.fromList(messageData);
    }
    return null;
  }

  Future<Map<String, dynamic>> _send(
    String type, [
    Map<String, dynamic>? extra,
  ]) async {
    if (_channel == null) {
      throw Exception('WebSocket is not connected');
    }

    final id = 'req-${_requestIdCounter++}';
    final completer = Completer<Map<String, dynamic>>();
    _pendingRequests[id] = completer;
    _pendingRequestTypes[id] = type;
    _requestTimers[id] = Timer(requestTimeout, () {
      if (_pendingRequests.remove(id) == completer && !completer.isCompleted) {
        final requestType = _pendingRequestTypes.remove(id) ?? type;
        completer.completeError(
          Exception('WebSocket request timed out: $requestType ($id)'),
        );
      }
      _requestTimers.remove(id);
    });

    try {
      if (isFlatBuffersNegotiated) {
        final List<int> bytes = _serializeFlatBuffersRequest(id, type, extra);
        _channel!.sink.add(bytes);
      } else {
        final payload = <String, dynamic>{'id': id, 'type': type};
        if (extra != null) {
          payload.addAll(extra);
        }
        _channel!.sink.add(jsonEncode(payload));
      }
    } catch (e) {
      _pendingRequests.remove(id);
      _pendingRequestTypes.remove(id);
      _requestTimers.remove(id)?.cancel();
      rethrow;
    }

    return completer.future;
  }

  Future<Map<String, dynamic>> hello({String? clientId, String? token}) async {
    if (clientId != null && clientId.isNotEmpty) {
      _authClientId = clientId;
    }
    if (token != null && token.isNotEmpty) {
      _authToken = token;
    }
    return _send('hello', {
      if (clientId != null) 'client_id': clientId,
      if (token != null) 'token': token,
    });
  }

  Future<String> pair({required String code, required String clientId}) async {
    _authClientId = clientId;
    final response = await _send('pair', {'code': code, 'client_id': clientId});
    final token = response['token']?.toString() ?? '';
    if (token.isNotEmpty) {
      _authToken = token;
    }
    return token;
  }

  Future<Map<String, dynamic>> pairingChallenge({
    required String clientId,
  }) async {
    return _send('pairing_challenge', {'client_id': clientId});
  }

  /// Pairs by Tailscale identity: the daemon whoises this connection's peer
  /// and mints a token only for allowlisted tailnet users. No code, no PIN.
  Future<String> pairViaTailscale({required String clientId}) async {
    _authClientId = clientId;
    final response = await _send('pair_via_tailscale', {'client_id': clientId});
    final token = response['token']?.toString() ?? '';
    if (token.isNotEmpty) {
      _authToken = token;
    }
    return token;
  }

  Future<String> startSession({
    required String command,
    List<String> args = const [],
    String? cwd,
    int rows = 24,
    int cols = 80,
  }) async {
    final response = await _send('start_session', {
      'request': {
        'command': command,
        'args': args,
        // ignore: use_null_aware_elements
        if (cwd != null) 'cwd': cwd,
        'size': {
          'rows': rows,
          'cols': cols,
          'pixel_width': cols * 10,
          'pixel_height': rows * 20,
          'dpi': 96,
        },
      },
    });
    return response['session_id']?.toString() ?? '';
  }

  Future<List<String>> listSessions() async {
    final response = await _send('list_sessions');
    final sessionIds = response['session_ids'] as List<dynamic>?;
    return sessionIds?.map((e) => e.toString()).toList() ?? [];
  }

  /// Returns the current snippet + detail summary for every session, keyed by
  /// session id. Sessions without a generated snippet carry `null` fields. Used
  /// to seed the side rail on connect; live updates arrive via
  /// `session_snippet_updated` events.
  Future<Map<String, ({String? snippet, String? detail})>>
  listSessionSnippets() async {
    final response = await _send('list_session_snippets');
    final entries = response['entries'] as List<dynamic>?;
    final result = <String, ({String? snippet, String? detail})>{};
    for (final entry in entries ?? const []) {
      final map = entry as Map<String, dynamic>;
      final sessionId = map['session_id'] as String?;
      if (sessionId != null) {
        result[sessionId] = (
          snippet: map['snippet'] as String?,
          detail: map['detail'] as String?,
        );
      }
    }
    return result;
  }

  /// Returns each session's git context (repository/worktree/branch), keyed by
  /// session id, so the side rail can show a meaningful title for every session
  /// on connect without subscribing to its event stream. The bulk response
  /// carries only the git fields (no live cwd — that arrives via
  /// `session_context_updated`). Best-effort: an older daemon that predates this
  /// request will error, which the caller swallows.
  Future<Map<String, SessionContextRecord>> listSessionContexts() async {
    final response = await _send('list_session_contexts');
    final entries = response['entries'] as List<dynamic>?;
    final result = <String, SessionContextRecord>{};
    for (final entry in entries ?? const []) {
      final map = entry as Map<String, dynamic>;
      final sessionId = map['session_id'] as String?;
      if (sessionId != null) {
        result[sessionId] = (
          repositoryRoot: map['repository_root'] as String?,
          worktreeRoot: map['worktree_root'] as String?,
          branch: map['branch'] as String?,
          // Absent from a daemon predating activity tracking; 0 reads as
          // "unknown", which the rail orders last rather than as epoch-old.
          lastActivityMs: (map['last_activity_ms'] as num?)?.toInt() ?? 0,
          lastInputMs: (map['last_input_ms'] as num?)?.toInt() ?? 0,
        );
      }
    }
    return result;
  }

  SessionJudgePolicyRecord _parseSessionJudgePolicy(Map<String, dynamic> map) {
    final hasPinned = map['has_pinned'] as bool? ?? false;
    final pinned = map['pinned'] as bool? ?? false;
    final effective = map['effective'] as bool? ?? false;
    return (explicit: hasPinned ? pinned : null, effective: effective);
  }

  Future<SessionJudgePolicyRecord?> _requestSessionJudgePolicy(
    String type,
    Map<String, dynamic> extra,
  ) async {
    try {
      final response = await _send(type, extra);
      return _parseSessionJudgePolicy(response);
    } on TriageAuthException {
      rethrow;
    } catch (_) {
      return null;
    }
  }

  Future<SessionJudgePolicyRecord?> getSessionJudgePolicy(String sessionId) =>
      _requestSessionJudgePolicy('get_session_judge_policy', {
        'session_id': sessionId,
      });

  Future<SessionJudgePolicyRecord?> setSessionJudgePolicy(
    String sessionId,
    bool? enabled,
  ) => _requestSessionJudgePolicy('set_session_judge_policy', {
    'session_id': sessionId,
    'has_enabled': enabled != null,
    'enabled': enabled ?? false,
  });

  Future<Map<String, SessionJudgePolicyRecord>>
  listSessionJudgePolicies() async {
    try {
      final response = await _send('list_session_judge_policies');
      final entries = response['entries'] as List<dynamic>?;
      final result = <String, SessionJudgePolicyRecord>{};
      for (final entry in entries ?? const []) {
        final map = entry as Map<String, dynamic>;
        final sessionId = map['session_id'] as String?;
        if (sessionId != null) {
          result[sessionId] = _parseSessionJudgePolicy(map);
        }
      }
      return result;
    } catch (_) {
      return {};
    }
  }

  Future<JudgeHookStatusRecord?> getJudgeHookStatus({
    String? workspacePath,
  }) async {
    try {
      final response = await _send('get_judge_hook_status', {
        // ignore: use_null_aware_elements
        if (workspacePath != null) 'workspace_path': workspacePath,
      });
      final status = (response['status'] as Map<String, dynamic>?) ?? response;
      return (
        path: status['path']?.toString() ?? '',
        exists: status['exists'] as bool? ?? false,
        enabled: status['enabled'] as bool? ?? false,
        shimInstalled: status['shim_installed'] as bool? ?? false,
      );
    } catch (_) {
      return null;
    }
  }

  Future<JudgeHookStatusRecord?> configureJudgeHook({
    String? workspacePath,
    required bool enabled,
  }) async {
    try {
      final response = await _send('configure_judge_hook', {
        // ignore: use_null_aware_elements
        if (workspacePath != null) 'workspace_path': workspacePath,
        'enabled': enabled,
      });
      final status = (response['status'] as Map<String, dynamic>?) ?? response;
      return (
        path: status['path']?.toString() ?? '',
        exists: status['exists'] as bool? ?? false,
        enabled: status['enabled'] as bool? ?? false,
        shimInstalled: status['shim_installed'] as bool? ?? false,
      );
    } catch (_) {
      return null;
    }
  }

  Future<List<JudgeRecordItem>> getJudgeHistory() async {
    try {
      final response = await _send('get_judge_history');
      final records = response['records'] as List<dynamic>?;
      if (records == null) return [];
      return records.map((e) {
        final m = e as Map<String, dynamic>;
        return (
          timestamp: m['timestamp']?.toString() ?? '',
          sessionId: m['session_id']?.toString() ?? '',
          toolName: m['tool_name']?.toString() ?? '',
          commandLine: m['command_line'] as String?,
          decision: m['decision']?.toString() ?? 'ask',
          source: m['source']?.toString() ?? 'fallback',
          reason: m['reason']?.toString() ?? '',
        );
      }).toList();
    } catch (_) {
      return [];
    }
  }

  Future<JudgeRulesRecord?> getJudgeRules() async {
    try {
      final response = await _send('get_judge_rules');
      final rules = (response['rules'] as Map<String, dynamic>?) ?? response;
      return (
        builtinAllowCommands:
            (rules['builtin_allow_commands'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
        customAllowCommands:
            (rules['custom_allow_commands'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
        builtinDenySubstrings:
            (rules['builtin_deny_substrings'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
        customDenySubstrings:
            (rules['custom_deny_substrings'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
      );
    } catch (_) {
      return null;
    }
  }

  Future<JudgeRulesRecord?> addJudgeAllowCommand(String command) async {
    try {
      final response = await _send('add_judge_allow_command', {
        'command': command,
      });
      final rules = (response['rules'] as Map<String, dynamic>?) ?? response;
      return (
        builtinAllowCommands:
            (rules['builtin_allow_commands'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
        customAllowCommands:
            (rules['custom_allow_commands'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
        builtinDenySubstrings:
            (rules['builtin_deny_substrings'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
        customDenySubstrings:
            (rules['custom_deny_substrings'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
      );
    } catch (_) {
      return null;
    }
  }

  Future<JudgeRulesRecord?> removeJudgeAllowCommand(String command) async {
    try {
      final response = await _send('remove_judge_allow_command', {
        'command': command,
      });
      final rules = (response['rules'] as Map<String, dynamic>?) ?? response;
      return (
        builtinAllowCommands:
            (rules['builtin_allow_commands'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
        customAllowCommands:
            (rules['custom_allow_commands'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
        builtinDenySubstrings:
            (rules['builtin_deny_substrings'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
        customDenySubstrings:
            (rules['custom_deny_substrings'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
      );
    } catch (_) {
      return null;
    }
  }

  Future<JudgeRulesRecord?> addJudgeDenySubstring(String substring) async {
    try {
      final response = await _send('add_judge_deny_substring', {
        'substring': substring,
      });
      final rules = (response['rules'] as Map<String, dynamic>?) ?? response;
      return (
        builtinAllowCommands:
            (rules['builtin_allow_commands'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
        customAllowCommands:
            (rules['custom_allow_commands'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
        builtinDenySubstrings:
            (rules['builtin_deny_substrings'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
        customDenySubstrings:
            (rules['custom_deny_substrings'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
      );
    } catch (_) {
      return null;
    }
  }

  Future<JudgeRulesRecord?> removeJudgeDenySubstring(String substring) async {
    try {
      final response = await _send('remove_judge_deny_substring', {
        'substring': substring,
      });
      final rules = (response['rules'] as Map<String, dynamic>?) ?? response;
      return (
        builtinAllowCommands:
            (rules['builtin_allow_commands'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
        customAllowCommands:
            (rules['custom_allow_commands'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
        builtinDenySubstrings:
            (rules['builtin_deny_substrings'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
        customDenySubstrings:
            (rules['custom_deny_substrings'] as List<dynamic>?)
                ?.map((e) => e.toString())
                .toList() ??
            [],
      );
    } catch (_) {
      return null;
    }
  }

  /// Fetches the synchronized rail layout (pins and custom labels) from the daemon.
  Future<RailLayoutRecord?> getRailLayout() async {
    try {
      final response = await _send('get_rail_layout');
      final groupKeys =
          (response['group_keys'] as List<dynamic>?)
              ?.map((e) => e.toString())
              .toList() ??
          <String>[];
      final sessionIds =
          (response['session_ids'] as List<dynamic>?)
              ?.map((e) => e.toString())
              .toList() ??
          <String>[];
      final rawLabels =
          response['custom_labels'] as Map<String, dynamic>? ?? {};
      final customLabels = <String, String>{
        for (final entry in rawLabels.entries)
          entry.key: entry.value.toString(),
      };
      return (
        groupKeys: groupKeys,
        sessionIds: sessionIds,
        customLabels: customLabels,
      );
    } catch (_) {
      return null;
    }
  }

  /// Fetches the daemon host's current disk stats. Polled while connected so
  /// the daemon selector's free-space line tracks long sessions.
  Future<DaemonStatsRecord?> getDaemonStats() async {
    try {
      final response = await _send('get_daemon_stats');
      return daemonStatsFromResponse(response);
    } catch (_) {
      return null;
    }
  }

  /// Updates the pinned group and session ordering on the daemon.
  Future<void> setRailPins({
    required List<String> groupKeys,
    required List<String> sessionIds,
  }) async {
    await _send('set_rail_pins', {
      'group_keys': groupKeys,
      'session_ids': sessionIds,
    });
  }

  /// Sets or clears a custom label for a session on the daemon.
  Future<void> setSessionCustomLabel({
    required String sessionId,
    String? customLabel,
  }) async {
    await _send('set_session_custom_label', {
      'session_id': sessionId,
      'label': customLabel,
      'has_label': customLabel != null,
    });
  }

  Future<Map<String, dynamic>> attachSession({
    required String sessionId,
    required String clientId,
    String mode = 'InteractiveController',
    int? historyBytes,
  }) async {
    return _send('attach_session', {
      'request': {
        'session_id': sessionId,
        'client_id': clientId,
        'mode': mode,
        if (historyBytes != null) 'history_bytes': historyBytes,
      },
    });
  }

  /// Derives the HTTP(S) history endpoint URI from the WebSocket [uri],
  /// preserving any reverse-proxy prefix before `/ws`. Supports both cleartext
  /// `http://` (from `ws://`) and TLS `https://` (from `wss://`).
  Uri buildHistoryUri(
    String sessionId, {
    int? windowBytes,
    int? afterByte,
    int? afterSeq,
    int? beforeByte,
  }) {
    final httpScheme = switch (uri.scheme.toLowerCase()) {
      'wss' || 'https' => 'https',
      _ => 'http',
    };
    final segments = List<String>.from(uri.pathSegments);
    while (segments.isNotEmpty && segments.last.isEmpty) {
      segments.removeLast();
    }
    if (segments.isNotEmpty && segments.last == 'ws') {
      segments.removeLast();
    }
    segments.addAll(['api', 'sessions', sessionId, 'history']);
    final queryParameters = <String, String>{
      if (windowBytes != null) 'window_bytes': windowBytes.toString(),
      if (afterByte != null) 'after_byte': afterByte.toString(),
      if (afterSeq != null) 'after_seq': afterSeq.toString(),
      if (beforeByte != null) 'before_byte': beforeByte.toString(),
    };
    return uri.replace(
      scheme: httpScheme,
      pathSegments: segments,
      queryParameters: queryParameters.isEmpty ? null : queryParameters,
    );
  }

  /// Fetches session scrollback history over HTTP (`GET /api/sessions/{id}/history`).
  ///
  /// Supports full tail windows ([windowBytes]), forward deltas ([afterByte],
  /// [afterSeq]), and backward range paging ([beforeByte]). Automatically falls
  /// back to an `Observer` WebSocket [attachSession] when [hasHttpHistoryTransport]
  /// is false or when connected to an older daemon whose HTTP server falls back
  /// to `index.html`.
  Future<Map<String, dynamic>> fetchSessionHistory({
    required String sessionId,
    String? clientId,
    int? windowBytes,
    int? afterByte,
    int? afterSeq,
    int? beforeByte,
  }) async {
    final effectiveClientId = clientId ?? _authClientId ?? '';
    if (!hasHttpHistoryTransport) {
      final attachRes = await attachSession(
        sessionId: sessionId,
        clientId: effectiveClientId,
        mode: 'Observer',
        historyBytes: windowBytes,
      );
      final responseObj = attachRes['response'] as Map<String, dynamic>?;
      return responseObj?['snapshot'] as Map<String, dynamic>? ??
          attachRes['snapshot'] as Map<String, dynamic>? ??
          <String, dynamic>{};
    }

    final targetUri = buildHistoryUri(
      sessionId,
      windowBytes: windowBytes,
      afterByte: afterByte,
      afterSeq: afterSeq,
      beforeByte: beforeByte,
    );
    final headers = <String, String>{
      'Accept': 'application/x-triage-history',
      if (effectiveClientId.isNotEmpty) 'X-Triage-Client-Id': effectiveClientId,
      if (_authToken != null && _authToken!.isNotEmpty)
        'Authorization': 'Bearer $_authToken',
    };
    final fetcher = _httpFetcher ?? getHistoryHttp;
    final HistoryHttpResponse response;
    try {
      response = await fetcher(targetUri, headers: headers);
    } catch (e) {
      if (e is TriageAuthException) rethrow;
      if (_channel != null) {
        final attachRes = await attachSession(
          sessionId: sessionId,
          clientId: effectiveClientId,
          mode: 'Observer',
          historyBytes: windowBytes,
        );
        final responseObj = attachRes['response'] as Map<String, dynamic>?;
        return responseObj?['snapshot'] as Map<String, dynamic>? ??
            attachRes['snapshot'] as Map<String, dynamic>? ??
            <String, dynamic>{};
      }
      rethrow;
    }
    if (response.statusCode == 401) {
      var message = 'authentication required';
      try {
        final decoded = jsonDecode(utf8.decode(response.body));
        if (decoded is Map) {
          final error = decoded['error'];
          if (error is Map && error['message'] != null) {
            message = error['message'].toString();
          }
        }
      } catch (_) {}
      throw TriageAuthException(message);
    }

    final contentType = response.contentType.toLowerCase();
    if (response.statusCode == 404 || contentType.contains('text/html')) {
      if (_channel != null) {
        final attachRes = await attachSession(
          sessionId: sessionId,
          clientId: effectiveClientId,
          mode: 'Observer',
          historyBytes: windowBytes,
        );
        final responseObj = attachRes['response'] as Map<String, dynamic>?;
        return responseObj?['snapshot'] as Map<String, dynamic>? ??
            attachRes['snapshot'] as Map<String, dynamic>? ??
            <String, dynamic>{};
      }
      throw Exception(
        'Session $sessionId history not found (HTTP ${response.statusCode})',
      );
    }

    if (response.statusCode != 200) {
      var message = 'HTTP ${response.statusCode}';
      try {
        final decoded = jsonDecode(utf8.decode(response.body));
        if (decoded is Map) {
          final error = decoded['error'];
          if (error is Map && error['message'] != null) {
            message = error['message'].toString();
          }
        }
      } catch (_) {}
      throw Exception(message);
    }

    return decodeHistoryFrame(response.body);
  }

  Future<String> subscribeSessionEvents({
    required String sessionId,
    int? afterEventSeq,
  }) async {
    final response = await _send('subscribe_session_events', {
      'request': {
        'session_id': sessionId,
        // ignore: use_null_aware_elements
        if (afterEventSeq != null) 'after_event_seq': afterEventSeq,
      },
    });
    return response['subscription_id']?.toString() ?? '';
  }

  Future<void> writeInput({
    required String sessionId,
    required String clientId,
    required List<int> bytes,
  }) async {
    final channel = _channel;
    if (channel == null) {
      throw StateError('WebSocket is not connected');
    }
    try {
      final isFb = isFlatBuffersNegotiated;
      if (isFb) {
        final bytesPayload = fbs.WriteInputRequestTableObjectBuilder(
          sessionId: sessionId,
          clientId: clientId,
          bytes: bytes,
        );
        final msg = fbs.ClientMessageObjectBuilder(
          id: 'req-${_requestIdCounter++}',
          payloadType: fbs.ClientRequestPayloadTypeId.WriteInputRequestTable,
          payload: bytesPayload,
        );
        channel.sink.add(msg.toBytes());
      } else {
        final payload = <String, dynamic>{
          'type': 'write_input',
          'request': {
            'session_id': sessionId,
            'client_id': clientId,
            'bytes': bytes,
          },
        };
        channel.sink.add(jsonEncode(payload));
      }
    } catch (error, stackTrace) {
      _cleanupPendingRequests();
      if (identical(_channel, channel)) {
        _channel = null;
        unawaited(_subscription?.cancel().catchError((_) {}));
        _subscription = null;
      }
      _eventController.add({
        'type': 'connection_closed',
        'error': error.toString(),
      });
      Error.throwWithStackTrace(error, stackTrace);
    }
  }

  Future<Map<String, dynamic>> resizeSession({
    required String sessionId,
    required int cols,
    required int rows,
  }) async {
    return _send('resize_session', {
      'request': {
        'session_id': sessionId,
        'size': {
          'rows': rows,
          'cols': cols,
          'pixel_width': cols * 10,
          'pixel_height': rows * 20,
          'dpi': 96,
        },
      },
    });
  }

  Future<Map<String, dynamic>> restoreSession({
    required String sessionId,
    required int cols,
    required int rows,
  }) async {
    return _send('restore_session', {
      'request': {
        'session_id': sessionId,
        'size': {
          'rows': rows,
          'cols': cols,
          'pixel_width': cols * 10,
          'pixel_height': rows * 20,
          'dpi': 96,
        },
      },
    });
  }

  Future<Map<String, dynamic>> snapshotSession({
    required String sessionId,
  }) async {
    return _send('snapshot_session', {'session_id': sessionId});
  }

  Future<void> shutdownSession({required String sessionId}) async {
    await _send('shutdown_session', {'session_id': sessionId});
  }

  Future<Map<String, dynamic>> styledRows({
    required String sessionId,
    required int start,
    required int end,
  }) async {
    return _send('styled_rows', {
      'request': {'session_id': sessionId, 'start': start, 'end': end},
    });
  }

  /// Synchronizes authoritative server-computed terminal cell-grid state for
  /// [sessionId] in a single round-trip: optionally restores an exited session,
  /// acquires or observes the input lease, optionally resizes the PTY, returns
  /// the initial full `TerminalSyncFrame` + lightweight `SessionSnapshot`, and
  /// registers a live `TerminalSync` subscription when [subscribe] is true.
  Future<Map<String, dynamic>> syncTerminalSession({
    required String sessionId,
    required String clientId,
    String mode = 'InteractiveController',
    int? cols,
    int? rows,
    bool resizePty = false,
    bool restoreIfExited = false,
    bool subscribe = true,
    int knownFrameSeq = 0,
  }) async {
    final hasSize = cols != null && rows != null;
    return _send('sync_terminal', {
      'request': {
        'session_id': sessionId,
        'client_id': clientId,
        'mode': mode,
        if (hasSize)
          'size': {
            'rows': rows,
            'cols': cols,
            'pixel_width': cols * 10,
            'pixel_height': rows * 20,
            'dpi': 96,
          },
        'resize_pty': resizePty,
        'restore_if_exited': restoreIfExited,
        'subscribe': subscribe,
        'known_frame_seq': knownFrameSeq,
      },
    });
  }

  /// Demand-pages `[startRow .. startRow + rowCount)` of virtual scrollback
  /// rows (`0` = oldest retained row) packed in `TCG1` cell-grid format.
  Future<Map<String, dynamic>> fetchTerminalRows({
    required String sessionId,
    required int startRow,
    required int rowCount,
  }) async {
    return _send('fetch_terminal_rows', {
      'request': {
        'session_id': sessionId,
        'start_row': startRow,
        'row_count': rowCount,
      },
    });
  }

  /// Fire-and-forget flow-control acknowledgment for [frameSeq] on
  /// [subscriptionId]. Intentionally omits `id` so the daemon updates its
  /// in-flight window without sending a response frame.
  void ackTerminalSync({
    required String subscriptionId,
    required int frameSeq,
  }) {
    final channel = _channel;
    if (channel == null || subscriptionId.isEmpty) {
      return;
    }
    try {
      if (isFlatBuffersNegotiated) {
        final ackPayload = fbs.AckTerminalSyncRequestTableObjectBuilder(
          subscriptionId: subscriptionId,
          frameSeq: frameSeq,
        );
        final msg = fbs.ClientMessageObjectBuilder(
          id: null,
          payloadType:
              fbs.ClientRequestPayloadTypeId.AckTerminalSyncRequestTable,
          payload: ackPayload,
        );
        channel.sink.add(msg.toBytes());
      } else {
        channel.sink.add(
          jsonEncode(<String, dynamic>{
            'type': 'ack_terminal_sync',
            'subscription_id': subscriptionId,
            'frame_seq': frameSeq,
          }),
        );
      }
    } catch (_) {
      // Connection teardown will be handled by the stream error/done callbacks.
    }
  }

  Map<String, dynamic> _humanChatActorPayload() => {
    if (_authClientId != null && _authClientId!.isNotEmpty)
      'client_id': _authClientId,
  };

  Future<Map<String, dynamic>> chatRegisterProfile({
    String? handle,
    String? role,
  }) async {
    final res = await _send('chat_register_profile', {
      'request': {
        'actor': _humanChatActorPayload(),
        if (handle != null) 'handle': handle,
        if (role != null) 'role': role,
      },
    });
    return (res['profile'] as Map<String, dynamic>?) ?? const {};
  }

  Future<List<Map<String, dynamic>>> chatListMembers() async {
    final res = await _send('chat_list_members');
    final list = res['members'] as List<dynamic>? ?? const [];
    return list.whereType<Map<String, dynamic>>().toList();
  }

  Future<List<Map<String, dynamic>>> chatListChannels({
    bool includeArchived = false,
  }) async {
    final res = await _send('chat_list_channels', {
      'request': {
        'viewer': _humanChatActorPayload(),
        'include_archived': includeArchived,
      },
    });
    final list = res['channels'] as List<dynamic>? ?? const [];
    return list.whereType<Map<String, dynamic>>().toList();
  }

  Future<Map<String, dynamic>> chatCreateChannel({
    required String name,
    String? kind,
    String? topic,
    List<String> memberTargets = const [],
  }) async {
    final res = await _send('chat_create_channel', {
      'request': {
        'name': name,
        if (kind != null) 'kind': kind,
        if (topic != null && topic.trim().isNotEmpty) 'topic': topic,
        'creator': _humanChatActorPayload(),
        'member_targets': memberTargets,
      },
    });
    return (res['channel'] as Map<String, dynamic>?) ?? const {};
  }

  Future<Map<String, dynamic>> chatOpenDm({
    required List<String> targets,
  }) async {
    final res = await _send('chat_open_dm', {
      'request': {'requester': _humanChatActorPayload(), 'targets': targets},
    });
    return (res['channel'] as Map<String, dynamic>?) ?? const {};
  }

  Future<Map<String, dynamic>> chatJoinLeaveChannel({
    required String channelId,
    required bool join,
  }) async {
    final res = await _send('chat_join_leave_channel', {
      'request': {
        'channel_id': channelId,
        'actor': _humanChatActorPayload(),
        'join': join,
      },
    });
    return (res['channel'] as Map<String, dynamic>?) ?? const {};
  }

  Future<Map<String, dynamic>> chatSendMessage({
    required String channelId,
    int? threadRootId,
    bool alsoBroadcastToChannel = false,
    required String body,
    List<String> mentions = const [],
    bool? wake,
  }) async {
    final res = await _send('chat_send_message', {
      'request': {
        'channel_id': channelId,
        if (threadRootId != null) 'thread_root_id': threadRootId,
        'also_broadcast_to_channel': alsoBroadcastToChannel,
        'sender': _humanChatActorPayload(),
        'body': body,
        'mentions': mentions,
        if (wake != null) 'wake': wake,
      },
    });
    return (res['response'] as Map<String, dynamic>?) ?? const {};
  }

  Future<Map<String, dynamic>> chatReadMessages({
    required String channelId,
    int? threadRootId,
    int? afterId,
    int? beforeId,
    bool unreadOnly = false,
    int? limit,
    bool markRead = false,
  }) async {
    final res = await _send('chat_read_messages', {
      'request': {
        'channel_id': channelId,
        if (threadRootId != null) 'thread_root_id': threadRootId,
        'viewer': _humanChatActorPayload(),
        if (afterId != null) 'after_id': afterId,
        if (beforeId != null) 'before_id': beforeId,
        'unread_only': unreadOnly,
        if (limit != null) 'limit': limit,
        'mark_read': markRead,
      },
    });
    return (res['response'] as Map<String, dynamic>?) ?? const {};
  }

  Future<Map<String, dynamic>> chatSignal({
    required String channelId,
    required int messageId,
    required String signal,
    String? note,
    bool remove = false,
    bool exclusiveClaim = false,
  }) async {
    final res = await _send('chat_signal', {
      'request': {
        'channel_id': channelId,
        'message_id': messageId,
        'actor': _humanChatActorPayload(),
        'signal': signal,
        if (note != null && note.trim().isNotEmpty) 'note': note,
        'remove': remove,
        'exclusive_claim': exclusiveClaim,
      },
    });
    return (res['response'] as Map<String, dynamic>?) ?? const {};
  }

  Future<Map<String, dynamic>> chatMarkRead({
    required String channelId,
    int? lastReadId,
  }) async {
    final res = await _send('chat_mark_read', {
      'request': {
        'channel_id': channelId,
        'viewer': _humanChatActorPayload(),
        if (lastReadId != null) 'last_read_id': lastReadId,
      },
    });
    return (res['channel'] as Map<String, dynamic>?) ?? const {};
  }

  Future<List<Map<String, dynamic>>> chatSearch({
    String? query,
    String? channelId,
    String? author,
    String? mention,
    String? signal,
    int? sinceMs,
    int? limit,
  }) async {
    final res = await _send('chat_search', {
      'request': {
        'viewer': _humanChatActorPayload(),
        if (query != null && query.trim().isNotEmpty) 'query': query,
        if (channelId != null && channelId.trim().isNotEmpty)
          'channel_id': channelId,
        if (author != null && author.trim().isNotEmpty) 'author': author,
        if (mention != null && mention.trim().isNotEmpty) 'mention': mention,
        if (signal != null && signal.trim().isNotEmpty) 'signal': signal,
        if (sinceMs != null) 'since_ms': sinceMs,
        if (limit != null) 'limit': limit,
      },
    });
    final list = res['messages'] as List<dynamic>? ?? const [];
    return list.whereType<Map<String, dynamic>>().toList();
  }

  Future<List<Map<String, dynamic>>> listAgentActivity({
    String? sessionId,
    int limit = 200,
    int? afterId,
  }) async {
    final res = await _send('list_agent_activity', {
      'request': {
        if (sessionId != null && sessionId.trim().isNotEmpty)
          'session_id': sessionId,
        'limit': limit,
        if (afterId != null) 'after_id': afterId,
      },
    });
    final list = res['events'] as List<dynamic>? ?? const [];
    return list.whereType<Map<String, dynamic>>().toList();
  }

  Future<List<Map<String, dynamic>>> listAgentTelemetry() async {
    final res = await _send('list_agent_telemetry');
    final list = res['telemetry'] as List<dynamic>? ?? const [];
    return list.whereType<Map<String, dynamic>>().toList();
  }

  void _cleanupPendingRequests() {
    for (final timer in _requestTimers.values) {
      timer.cancel();
    }
    _requestTimers.clear();
    _pendingRequestTypes.clear();
    for (final completer in _pendingRequests.values) {
      if (!completer.isCompleted) {
        completer.completeError(Exception('WebSocket connection closed'));
      }
    }
    _pendingRequests.clear();
  }

  Future<void> disconnect() async {
    final channel = _channel;
    final subscription = _subscription;
    _channel = null;
    _subscription = null;
    _rxStopwatch
      ..stop()
      ..reset();
    _lastRxElapsedMs = 0;
    // Stop listening first: on a half-open socket the close below never
    // completes, so the stream would never end on its own and the subscription
    // would keep this channel (and its socket) alive past every reconnect.
    unawaited(subscription?.cancel().catchError((_) {}));
    if (channel != null) {
      // Closing is a handshake, and a half-open socket never answers it. Bound
      // the wait: callers disconnect in order to reconnect, so a dead socket
      // must never be able to hold up the connection replacing it.
      try {
        await channel.sink.close().timeout(closeTimeout);
      } catch (_) {}
    }
    _cleanupPendingRequests();
  }

  Map<String, dynamic> _parseFlatBuffers(List<int> bytes) {
    final serverMsg = fbs.ServerMessage(bytes);
    final payloadType = serverMsg.payloadType;
    final payload = serverMsg.payload;

    if (payloadType == fbs.ServerMessagePayloadTypeId.ResponsePayload) {
      final resp = payload as fbs.ResponsePayload;
      return {
        'type': 'response',
        'id': resp.id,
        'result': _parseServerResult(resp.resultType, resp.result),
      };
    } else if (payloadType == fbs.ServerMessagePayloadTypeId.ErrorPayload) {
      final err = payload as fbs.ErrorPayload;
      return {
        'type': 'error',
        'id': err.id,
        'error': {'code': err.code, 'message': err.message},
      };
    } else if (payloadType == fbs.ServerMessagePayloadTypeId.EventPayload) {
      final evt = payload as fbs.EventPayload;
      return {
        'type': 'event',
        'subscription_id': evt.subscriptionId,
        'event_seq': evt.eventSeq,
        'envelope': {
          'event_seq': evt.eventSeq,
          'event': _parseSessionEvent(evt.eventType, evt.event),
        },
      };
    } else if (payloadType ==
        fbs.ServerMessagePayloadTypeId.SubscriptionClosedPayload) {
      final closed = payload as fbs.SubscriptionClosedPayload;
      return {
        'type': 'subscription_closed',
        'subscription_id': closed.subscriptionId,
      };
    } else if (payloadType ==
        fbs.ServerMessagePayloadTypeId.SessionSnippetUpdatedPayload) {
      final updated = payload as fbs.SessionSnippetUpdatedPayload;
      return {
        'type': 'session_snippet_updated',
        'session_id': updated.sessionId,
        'snippet': updated.snippet,
        'detail': updated.detail,
        'output_seq': updated.outputSeq,
      };
    } else if (payloadType ==
        fbs.ServerMessagePayloadTypeId.SessionContextUpdatedPayload) {
      final updated = payload as fbs.SessionContextUpdatedPayload;
      return {
        'type': 'session_context_updated',
        'session_id': updated.sessionId,
        'current_working_directory': updated.currentWorkingDirectory,
        'repository_root': updated.repositoryRoot,
        'worktree_root': updated.worktreeRoot,
        'branch': updated.branch,
      };
    } else if (payloadType ==
        fbs.ServerMessagePayloadTypeId.UpdateAvailablePayload) {
      final update = payload as fbs.UpdateAvailablePayload;
      return {
        'type': 'update_available',
        'current_version': update.currentVersion,
        'latest_version': update.latestVersion,
      };
    } else if (payloadType ==
        fbs.ServerMessagePayloadTypeId.SessionJudgePolicyUpdatedPayload) {
      final updated = payload as fbs.SessionJudgePolicyUpdatedPayload;
      return {
        'type': 'session_judge_policy_updated',
        'session_id': updated.sessionId,
        'has_pinned': updated.hasPinned,
        'pinned': updated.pinned,
        'effective': updated.effective,
      };
    } else if (payloadType ==
        fbs.ServerMessagePayloadTypeId.RailPinsUpdatedPayload) {
      final updated = payload as fbs.RailPinsUpdatedPayload;
      return {
        'type': 'rail_pins_updated',
        'group_keys': updated.groupKeys ?? [],
        'session_ids': updated.sessionIds ?? [],
      };
    } else if (payloadType ==
        fbs.ServerMessagePayloadTypeId.SessionCustomLabelUpdatedPayload) {
      final updated = payload as fbs.SessionCustomLabelUpdatedPayload;
      return {
        'type': 'session_custom_label_updated',
        'session_id': updated.sessionId,
        'custom_label': updated.hasLabel ? updated.label : null,
      };
    } else if (payloadType ==
        fbs.ServerMessagePayloadTypeId.SessionStartedPayload) {
      final started = payload as fbs.SessionStartedPayload;
      return {
        'type': 'session_started',
        'session_id': started.sessionId,
        'current_working_directory': started.currentWorkingDirectory,
        'repository_root': started.repositoryRoot,
        'worktree_root': started.worktreeRoot,
        'branch': started.branch,
        'last_activity_ms': started.lastActivityMs,
        'last_input_ms': started.lastInputMs,
      };
    } else if (payloadType ==
        fbs.ServerMessagePayloadTypeId.SessionTerminatedPayload) {
      final terminated = payload as fbs.SessionTerminatedPayload;
      return {'type': 'session_terminated', 'session_id': terminated.sessionId};
    } else if (payloadType ==
        fbs.ServerMessagePayloadTypeId.ChatMessagePostedPayload) {
      final posted = payload as fbs.ChatMessagePostedPayload;
      return {
        'type': 'chat_message_posted',
        'message': _parseChatMessage(posted.message),
      };
    } else if (payloadType ==
        fbs.ServerMessagePayloadTypeId.ChatMessageUpdatedPayload) {
      final updated = payload as fbs.ChatMessageUpdatedPayload;
      return {
        'type': 'chat_message_updated',
        'message': _parseChatMessage(updated.message),
      };
    } else if (payloadType ==
        fbs.ServerMessagePayloadTypeId.ChatChannelUpdatedPayload) {
      final updated = payload as fbs.ChatChannelUpdatedPayload;
      return {
        'type': 'chat_channel_updated',
        'channel': _parseChatChannel(updated.channel),
      };
    } else if (payloadType ==
        fbs.ServerMessagePayloadTypeId.AgentActivityEventPayload) {
      final evt = payload as fbs.AgentActivityEventPayload;
      return {
        'type': 'agent_activity_event',
        'event': _parseAgentActivityEvent(evt.event),
      };
    } else if (payloadType ==
        fbs.ServerMessagePayloadTypeId.AgentTelemetryUpdatedPayload) {
      final tel = payload as fbs.AgentTelemetryUpdatedPayload;
      return {
        'type': 'agent_telemetry_updated',
        'telemetry': _parseSessionAgentTelemetry(tel.telemetry),
      };
    }
    // Reached for `NONE`, or for a union member the bindings know but the
    // branches above have not been taught — which is exactly how the missing
    // `SessionContextsResult` case went unnoticed. Tag it rather than returning
    // a bare `{}`, so a forgotten branch is distinguishable from a decode that
    // legitimately produced nothing.
    //
    // Note this is not the forward-compatibility path: a tag from a *newer*
    // daemon never arrives here, because `ServerMessagePayloadTypeId.fromValue`
    // throws on an unknown value and `_handleIncomingMessage` catches that as a
    // `protocol_error`.
    return _unhandled('server payload', payloadType?.value);
  }

  /// Result for a union member no branch handles, carrying the tag so the gap
  /// is visible instead of looking like an empty decode.
  Map<String, dynamic> _unhandled(String what, int? tag) {
    assert(() {
      debugPrint('TriageWebSocketClient: unhandled FlatBuffers $what $tag');
      return true;
    }());
    return {'type': 'unknown', 'unhandled': what, 'tag': tag};
  }

  /// Reads a generated `BatteryState` getter as its lowercase wire name. The
  /// generated `fromValue` throws on values from a newer daemon, so a guard
  /// here (rather than at the call site) keeps one future enum member from
  /// failing the whole hello/stats decode.
  String _batteryStateName(fbs.BatteryState Function() read) {
    try {
      return read().name.toLowerCase();
    } catch (_) {
      return 'unknown';
    }
  }

  Map<String, dynamic> _parseServerResult(
    fbs.ServerResultPayloadTypeId? type,
    dynamic result,
  ) {
    if (result == null || type == null) return {};
    switch (type.value) {
      case 1: // UnitResult
        return {'result': 'unit'};
      case 2: // HelloResult
        final hello = result as fbs.HelloResult;
        // `hello` hands its whole map back to callers, so every field the JSON
        // form carries has to survive the binary one too — the self-update
        // fields below would otherwise just stop arriving once FlatBuffers is
        // the negotiated default. `latest_version` stays null rather than ""
        // until the daemon has completed a release check (see the schema).
        return {
          'result': 'hello',
          'protocol_version': hello.protocolVersion,
          'authenticated': hello.authenticated,
          'server_version': hello.serverVersion,
          'update_available': hello.updateAvailable,
          // Omitted rather than null when unset, matching the daemon's
          // `skip_serializing_if` on the JSON side.
          if (hello.latestVersion != null)
            'latest_version': hello.latestVersion,
          'disk_free_bytes': hello.diskFreeBytes,
          'disk_total_bytes': hello.diskTotalBytes,
          'tailscale_pairing_available': hello.tailscalePairingAvailable,
          'cpu_percent': hello.cpuPercent,
          'battery_percent': hello.batteryPercent,
          'battery_state': _batteryStateName(() => hello.batteryState),
        };
      case 3: // PairedResult
        final paired = result as fbs.PairedResult;
        return {'result': 'paired', 'token': paired.token};
      case 12: // PairingChallengeResult
        final challenge = result as fbs.PairingChallengeResult;
        return {
          'result': 'pairing_challenge',
          'device_code': challenge.deviceCode,
          'expires_at': challenge.expiresAt,
        };
      case 4: // SessionIdsResult
        final sids = result as fbs.SessionIdsResult;
        return {'result': 'session_ids', 'session_ids': sids.sessionIds ?? []};
      case 5: // SessionIdResult
        final sid = result as fbs.SessionIdResult;
        return {'result': 'session_id', 'session_id': sid.sessionId};
      case 6: // AttachSessionResult
        final attach = result as fbs.AttachSessionResult;
        return {
          'result': 'attach_session',
          'response': _parseAttachSessionResponse(attach.response),
        };
      case 7: // SubscribedResult
        final sub = result as fbs.SubscribedResult;
        return {'result': 'subscribed', 'subscription_id': sub.subscriptionId};
      case 8: // LeaseChangeResult
        final lease = result as fbs.LeaseChangeResult;
        return {
          'result': 'lease_change',
          'change': _parseLeaseChange(lease.change),
        };
      case 9: // SessionSnapshotResult
        final snap = result as fbs.SessionSnapshotResult;
        return {
          'result': 'session_snapshot',
          'snapshot': _parseSessionSnapshot(snap.snapshot),
        };
      case 10: // StyledRowsResult
        final styled = result as fbs.StyledRowsResult;
        return {
          'result': 'styled_rows',
          'response': _parseStyledRowsResponse(styled.response),
        };
      case 11: // CompletedSessionResult
        final completed = result as fbs.CompletedSessionResult;
        return {
          'result': 'completed_session',
          'completed': _parseCompletedSession(completed.completed),
        };
      case 13: // SessionSnippetsResult
        final snippets = result as fbs.SessionSnippetsResult;
        return {
          'result': 'session_snippets',
          'entries': (snippets.entries ?? [])
              .map(
                (entry) => {
                  'session_id': entry.sessionId,
                  'snippet': entry.snippet,
                  'detail': entry.detail,
                },
              )
              .toList(),
        };
      case 14: // SessionContextsResult
        final contexts = result as fbs.SessionContextsResult;
        // Shaped to match the JSON form exactly, since `listSessionContexts`
        // reads one map regardless of which transport produced it.
        return {
          'result': 'session_contexts',
          'entries': (contexts.entries ?? [])
              .map(
                (entry) => {
                  'session_id': entry.sessionId,
                  'current_working_directory': entry.currentWorkingDirectory,
                  'repository_root': entry.repositoryRoot,
                  'worktree_root': entry.worktreeRoot,
                  'branch': entry.branch,
                  // Omitting this would not fail (`listSessionContexts`
                  // defaults it to 0) but it would silently flatten every
                  // session's activity to "unknown" and drop the rail back to
                  // id order, on the transport that is now the default.
                  'last_activity_ms': entry.lastActivityMs,
                  'last_input_ms': entry.lastInputMs,
                },
              )
              .toList(),
        };
      case 15: // SessionJudgePolicyResult
        final policy = result as fbs.SessionJudgePolicyResult;
        return {
          'result': 'session_judge_policy',
          'session_id': policy.sessionId,
          'has_pinned': policy.hasPinned,
          'pinned': policy.pinned,
          'effective': policy.effective,
        };
      case 16: // SessionJudgePoliciesResult
        final policies = result as fbs.SessionJudgePoliciesResult;
        return {
          'result': 'session_judge_policies',
          'entries': (policies.entries ?? [])
              .map(
                (entry) => {
                  'session_id': entry.sessionId,
                  'has_pinned': entry.hasPinned,
                  'pinned': entry.pinned,
                  'effective': entry.effective,
                },
              )
              .toList(),
        };
      case 17: // JudgeHookStatusResult
        final hook = result as fbs.JudgeHookStatusResult;
        return {
          'result': 'judge_hook_status',
          'path': hook.path ?? '',
          'exists': hook.exists,
          'enabled': hook.enabled,
          'shim_installed': hook.shimInstalled,
        };
      case 18: // JudgeHistoryResult
        final history = result as fbs.JudgeHistoryResult;
        return {
          'result': 'judge_history',
          'records': (history.records ?? [])
              .map(
                (r) => {
                  'timestamp': r.timestamp,
                  'session_id': r.sessionId,
                  'tool_name': r.toolName,
                  'command_line': r.commandLine,
                  'decision': r.decision,
                  'source': r.source,
                  'reason': r.reason,
                },
              )
              .toList(),
        };
      case 19: // JudgeRulesResult
        final rules = result as fbs.JudgeRulesResult;
        return {
          'result': 'judge_rules',
          'rules': {
            'builtin_allow_commands': rules.builtinAllowCommands ?? [],
            'custom_allow_commands': rules.customAllowCommands ?? [],
            'builtin_deny_substrings': rules.builtinDenySubstrings ?? [],
            'custom_deny_substrings': rules.customDenySubstrings ?? [],
          },
        };
      case 20: // RailLayoutResult
        final layout = result as fbs.RailLayoutResult;
        return {
          'result': 'rail_layout',
          'group_keys': layout.groupKeys ?? [],
          'session_ids': layout.sessionIds ?? [],
          'custom_labels': {
            for (final entry in layout.customLabels ?? <fbs.CustomLabelEntry>[])
              if (entry.sessionId != null && entry.label != null)
                entry.sessionId!: entry.label!,
          },
        };
      case 21: // DaemonStatsResult
        final stats = result as fbs.DaemonStatsResult;
        return {
          'result': 'daemon_stats',
          'disk_free_bytes': stats.diskFreeBytes,
          'disk_total_bytes': stats.diskTotalBytes,
          'cpu_percent': stats.cpuPercent,
          'battery_percent': stats.batteryPercent,
          'battery_state': _batteryStateName(() => stats.batteryState),
        };
      case 22: // SyncTerminalResult
        final sync = result as fbs.SyncTerminalResult;
        return {
          'result': 'sync_terminal',
          'response': {
            if (sync.subscriptionId != null)
              'subscription_id': sync.subscriptionId,
            'snapshot': _parseSessionSnapshot(sync.snapshot),
            'lease': _parseLeaseState(sync.lease),
            'frame': _parseTerminalSyncFrame(sync.frame),
          },
        };
      case 23: // FetchTerminalRowsResult
        final page = result as fbs.FetchTerminalRowsResult;
        final rawPayload = page.payload;
        return {
          'result': 'fetch_terminal_rows',
          'response': {
            'session_id': page.sessionId,
            'start_row': page.startRow,
            'row_count': page.rowCount,
            'total_scrollback_rows': page.totalScrollbackRows,
            'trimmed_top_rows': page.trimmedTopRows,
            'erase_scrollback_gen': page.eraseScrollbackGen,
            'compression': page.compression,
            'payload': rawPayload == null
                ? Uint8List(0)
                : (rawPayload is Uint8List
                      ? rawPayload
                      : Uint8List.fromList(rawPayload)),
          },
        };
      case 24: // ChatMemberProfileResult
        final prof = result as fbs.ChatMemberProfileResult;
        return {
          'result': 'chat_member_profile',
          'profile': _parseChatMemberProfile(prof.profile),
        };
      case 25: // ChatMembersResult
        final members = result as fbs.ChatMembersResult;
        return {
          'result': 'chat_members',
          'members': (members.members ?? [])
              .map(_parseChatMemberProfile)
              .toList(),
        };
      case 26: // ChatChannelsResult
        final channels = result as fbs.ChatChannelsResult;
        return {
          'result': 'chat_channels',
          'channels': (channels.channels ?? []).map(_parseChatChannel).toList(),
        };
      case 27: // ChatChannelResult
        final ch = result as fbs.ChatChannelResult;
        return {
          'result': 'chat_channel',
          'channel': _parseChatChannel(ch.channel),
        };
      case 28: // ChatSendMessageResult
        final sent = result as fbs.ChatSendMessageResult;
        return {
          'result': 'chat_send_message',
          'response': {
            'message': _parseChatMessage(sent.message),
            'woke_session_ids': sent.wokeSessionIds ?? [],
          },
        };
      case 29: // ChatReadMessagesResult
        final read = result as fbs.ChatReadMessagesResult;
        return {
          'result': 'chat_read_messages',
          'response': {
            'channel': _parseChatChannel(read.channel),
            'messages': (read.messages ?? []).map(_parseChatMessage).toList(),
            'last_read_id': read.lastReadId,
            'has_more': read.hasMore,
          },
        };
      case 30: // ChatSignalResult
        final sig = result as fbs.ChatSignalResult;
        return {
          'result': 'chat_signal',
          'response': {
            'applied': sig.applied,
            'message': _parseChatMessage(sig.message),
            if (sig.existingClaimHolder != null)
              'existing_claim_holder': sig.existingClaimHolder,
          },
        };
      case 31: // ChatMessagesResult
        final msgs = result as fbs.ChatMessagesResult;
        return {
          'result': 'chat_messages',
          'messages': (msgs.messages ?? []).map(_parseChatMessage).toList(),
        };
      case 32: // ListAgentActivityResult
        final res = result as fbs.ListAgentActivityResult;
        return {
          'result': 'agent_activity',
          'events': (res.events ?? []).map(_parseAgentActivityEvent).toList(),
        };
      case 33: // ListAgentTelemetryResult
        final res = result as fbs.ListAgentTelemetryResult;
        return {
          'result': 'agent_telemetry',
          'telemetry': (res.telemetry ?? [])
              .map(_parseSessionAgentTelemetry)
              .toList(),
        };
      default:
        return _unhandled('server result', type.value);
    }
  }

  Map<String, dynamic> _parseTerminalSyncFrame(fbs.TerminalSyncFrame? frame) {
    if (frame == null) return {};
    final vp = frame.viewportPayload;
    final sb = frame.pushedScrollbackPayload;
    return {
      'frame_seq': frame.frameSeq,
      'rows': frame.rows,
      'cols': frame.cols,
      'total_scrollback_rows': frame.totalScrollbackRows,
      'trimmed_top_rows': frame.trimmedTopRows,
      'erase_scrollback_gen': frame.eraseScrollbackGen,
      'cursor_x': frame.cursorX,
      'cursor_y': frame.cursorY,
      'cursor_style': frame.cursorStyle,
      'mode_flags': frame.modeFlags,
      'mouse_mode': frame.mouseMode,
      'mouse_report_mode': frame.mouseReportMode,
      'kitty_keyboard_flags': frame.kittyKeyboardFlags,
      if (frame.title != null) 'title': frame.title,
      'viewport_compression': frame.viewportCompression,
      'viewport_payload': vp == null
          ? Uint8List(0)
          : (vp is Uint8List ? vp : Uint8List.fromList(vp)),
      'pushed_scrollback_start_row': frame.pushedScrollbackStartRow,
      'pushed_scrollback_row_count': frame.pushedScrollbackRowCount,
      'pushed_scrollback_compression': frame.pushedScrollbackCompression,
      'pushed_scrollback_payload': sb == null
          ? Uint8List(0)
          : (sb is Uint8List ? sb : Uint8List.fromList(sb)),
    };
  }

  Map<String, dynamic> _parseAttachSessionResponse(
    fbs.AttachSessionResponse? resp,
  ) {
    if (resp == null) return {};
    return {
      'snapshot': _parseSessionSnapshot(resp.snapshot),
      'lease': _parseLeaseState(resp.lease),
    };
  }

  Map<String, dynamic> _parseSessionSnapshot(fbs.SessionSnapshot? snap) {
    if (snap == null) return {};
    return {
      'output_seq': snap.outputSeq,
      'bytes_logged': snap.bytesLogged,
      'size': _parseSessionSize(snap.size),
      'visible_rows': snap.visibleRows ?? [],
      'styled_rows_start': snap.styledRowsStart,
      'styled_rows': (snap.styledRows ?? [])
          .map((row) => _parseStyledRow(row))
          .toList(),
      'cursor': _parseTerminalCursor(snap.cursor),
      'current_working_directory': snap.currentWorkingDirectory,
      'context': _parseSessionContext(snap.context),
      'bracketed_paste_enabled': snap.bracketedPasteEnabled,
      'exited': snap.exited,
      'exited_live': snap.exitedLive,
      // Raw output-history tail for client-side re-emulation (empty from old
      // hosts). raw_output_start is its byte offset in the full output log.
      'raw_output': snap.rawOutput == null
          ? null
          : (snap.rawOutput is Uint8List
                ? snap.rawOutput as Uint8List
                : Uint8List.fromList(snap.rawOutput!)),
      'raw_output_start': snap.rawOutputStart,
      // Journaled scrollback lines at or older than the raw window seam,
      // replayed ahead of it on full replays and ignored by delta merges.
      'raw_output_prefix': snap.rawOutputPrefix == null
          ? null
          : (snap.rawOutputPrefix is Uint8List
                ? snap.rawOutputPrefix as Uint8List
                : Uint8List.fromList(snap.rawOutputPrefix!)),
      // Local-LLM one-line description of the session, if generated.
      'snippet': snap.snippet,
      // Local-LLM longer-form summary for the hover popover / search.
      'snippet_detail': snap.snippetDetail,
      // Foreground AI coding agent observed by the daemon, if any. Shape
      // matches the JSON protocol's serde keys.
      'agent': _parseAgentAttachment(snap.agent),
      'parent_session_id': snap.parentSessionId,
      'outlive_parent': snap.outliveParent,
      'pending_approval': snap.pendingApproval,
      'pending_approval_reason': snap.pendingApprovalReason,
    };
  }

  Map<String, dynamic>? _parseAgentAttachment(fbs.AgentAttachment? agent) {
    if (agent == null) return null;
    // An unknown enum value throws inside the generated getter; degrade
    // the kind, never the whole attachment (a throw here would drop the
    // snapshot and strand the request's completer). The badge falls back
    // to 'agent' on a null kind, so a future agent stays recognizable.
    final kindName = _agentKindNameOrNull(true, () => agent.kind);
    return {
      'kind': kindName,
      'conversation_id': agent.conversationId,
      'transcript_path': agent.transcriptPath,
      'exe_path': agent.exePath,
      'last_seen_ms': agent.lastSeenMs,
    };
  }

  Map<String, dynamic> _parseSessionSize(fbs.SessionSize? size) {
    if (size == null) return {};
    return {
      'rows': size.rows,
      'cols': size.cols,
      'pixel_width': size.pixelWidth,
      'pixel_height': size.pixelHeight,
      'dpi': size.dpi,
    };
  }

  Map<String, dynamic> _parseStyledRow(fbs.StyledRow? row) {
    if (row == null) return {};
    return {
      'spans': (row.spans ?? []).map((span) => _parseStyledSpan(span)).toList(),
    };
  }

  Map<String, dynamic> _parseStyledSpan(fbs.StyledSpan? span) {
    if (span == null) return {};
    return {'text': span.text, 'style': _parseTerminalStyle(span.style)};
  }

  Map<String, dynamic> _parseTerminalStyle(fbs.TerminalStyle? style) {
    if (style == null) return {};
    return {
      'foreground': style.hasForeground
          ? _parseTerminalColor(style.foreground)
          : null,
      'background': style.hasBackground
          ? _parseTerminalColor(style.background)
          : null,
      'bold': style.bold,
      'dim': style.dim,
      'italic': style.italic,
      'underline': style.underline,
      'reverse': style.reverse,
    };
  }

  Map<String, dynamic> _parseTerminalColor(fbs.TerminalColor? color) {
    if (color == null) return {};
    return {'red': color.red, 'green': color.green, 'blue': color.blue};
  }

  Map<String, dynamic> _parseTerminalCursor(fbs.TerminalCursor? cursor) {
    if (cursor == null) return {};
    return {'row': cursor.row, 'col': cursor.col, 'visible': cursor.visible};
  }

  Map<String, dynamic> _parseSessionContext(fbs.SessionContext? ctx) {
    if (ctx == null) return {};
    return {
      'repository_root': ctx.repositoryRoot,
      'worktree_root': ctx.worktreeRoot,
      'branch': ctx.branch,
    };
  }

  Map<String, dynamic> _parseLeaseState(fbs.InputLeaseState? state) {
    if (state == null) return {};
    return {
      'holder': _parseLeaseHolder(state.holder),
      'generation': state.generation,
    };
  }

  Map<String, dynamic>? _parseLeaseHolder(fbs.InputLeaseHolder? holder) {
    if (holder == null) return null;
    return {'client_id': holder.clientId, 'kind': holder.kind.name};
  }

  Map<String, dynamic> _parseLeaseChange(fbs.LeaseChange? change) {
    if (change == null) return {};
    return {
      'generation': change.generation,
      'previous': _parseLeaseHolder(change.previous),
      'current': _parseLeaseHolder(change.current),
      'action': change.action.name,
    };
  }

  Map<String, dynamic> _parseStyledRowsResponse(fbs.StyledRowsResponse? resp) {
    if (resp == null) return {};
    return {
      'output_seq': resp.outputSeq,
      'start': resp.start,
      'rows': (resp.rows ?? []).map((row) => _parseStyledRow(row)).toList(),
    };
  }

  Map<String, dynamic> _parseCompletedSession(fbs.CompletedSession? comp) {
    if (comp == null) return {};
    return {
      'output_seq': comp.outputSeq,
      'bytes_logged': comp.bytesLogged,
      'visible_rows': comp.visibleRows ?? [],
    };
  }

  Map<String, dynamic> _parseSessionEvent(
    fbs.SessionEventPayloadTypeId? type,
    dynamic event,
  ) {
    if (event == null || type == null) return {};
    switch (type.value) {
      case 1: // ResyncRequiredEvent
        final res = event as fbs.ResyncRequiredEvent;
        return {
          'ResyncRequired': {
            'session_id': res.sessionId,
            'latest_event_seq': res.latestEventSeq,
            'snapshot': _parseSessionSnapshot(res.snapshot),
          },
        };
      case 2: // OutputEvent
        final out = event as fbs.OutputEvent;
        return {
          'Output': {
            'session_id': out.sessionId,
            'output_seq': out.outputSeq,
            'bytes': out.bytes ?? [],
          },
        };
      case 3: // SnapshotEvent
        final snap = event as fbs.SnapshotEvent;
        return {
          'Snapshot': {
            'session_id': snap.sessionId,
            'snapshot': _parseSessionSnapshot(snap.snapshot),
          },
        };
      case 4: // LeaseChangedEvent
        final lease = event as fbs.LeaseChangedEvent;
        return {
          'LeaseChanged': {
            'session_id': lease.sessionId,
            'change': _parseLeaseChange(lease.change),
          },
        };
      case 5: // ExitedEvent
        final exited = event as fbs.ExitedEvent;
        return {
          'Exited': {
            'session_id': exited.sessionId,
            'completed': _parseCompletedSession(exited.completed),
          },
        };
      case 6: // TerminalSyncEvent
        final sync = event as fbs.TerminalSyncEvent;
        return {
          'TerminalSync': {
            'session_id': sync.sessionId,
            'frame': _parseTerminalSyncFrame(sync.frame),
          },
        };
      default:
        return _unhandled('session event', type.value);
    }
  }

  List<int> _serializeFlatBuffersRequest(
    String id,
    String type,
    Map<String, dynamic>? extra,
  ) {
    final fbs.ClientRequestPayloadTypeId payloadType;
    final dynamic payload;

    switch (type) {
      case 'hello':
        payloadType = fbs.ClientRequestPayloadTypeId.HelloRequest;
        payload = fbs.HelloRequestObjectBuilder(
          clientId: extra?['client_id'] as String?,
          token: extra?['token'] as String?,
        );
        break;

      case 'pair':
        payloadType = fbs.ClientRequestPayloadTypeId.PairRequest;
        payload = fbs.PairRequestObjectBuilder(
          code: extra?['code'] as String?,
          clientId: extra?['client_id'] as String?,
        );
        break;

      case 'pairing_challenge':
        payloadType = fbs.ClientRequestPayloadTypeId.PairingChallengeRequest;
        payload = fbs.PairingChallengeRequestObjectBuilder(
          clientId: extra?['client_id'] as String?,
        );
        break;

      case 'pair_via_tailscale':
        payloadType = fbs.ClientRequestPayloadTypeId.PairViaTailscaleRequest;
        payload = fbs.PairViaTailscaleRequestObjectBuilder(
          clientId: extra?['client_id'] as String?,
        );
        break;

      case 'list_sessions':
        payloadType = fbs.ClientRequestPayloadTypeId.ListSessionsRequest;
        payload = fbs.ListSessionsRequestObjectBuilder();
        break;

      case 'start_session':
        payloadType = fbs.ClientRequestPayloadTypeId.StartSessionRequestTable;
        final request = extra?['request'] as Map<String, dynamic>?;
        final sizeMap = request?['size'] as Map<String, dynamic>?;
        payload = fbs.StartSessionRequestTableObjectBuilder(
          command: request?['command'] as String?,
          args: (request?['args'] as List?)?.cast<String>(),
          cwd: request?['cwd'] as String?,
          size: sizeMap == null
              ? null
              : fbs.SessionSizeObjectBuilder(
                  rows: sizeMap['rows'] as int? ?? 24,
                  cols: sizeMap['cols'] as int? ?? 80,
                  pixelWidth: sizeMap['pixel_width'] as int? ?? 800,
                  pixelHeight: sizeMap['pixel_height'] as int? ?? 480,
                  dpi: sizeMap['dpi'] as int? ?? 96,
                ),
        );
        break;

      case 'attach_session':
        payloadType = fbs.ClientRequestPayloadTypeId.AttachSessionRequestTable;
        final request = extra?['request'] as Map<String, dynamic>?;
        final modeStr = request?['mode'] as String?;
        final fbs.AttachMode mode;
        mode = switch (modeStr) {
          'Observer' => fbs.AttachMode.Observer,
          'AgentController' => fbs.AttachMode.AgentController,
          'InteractiveController' => fbs.AttachMode.InteractiveController,
          _ => throw ArgumentError.value(
            modeStr,
            'mode',
            'Unknown attach mode',
          ),
        };
        payload = fbs.AttachSessionRequestTableObjectBuilder(
          sessionId: request?['session_id'] as String?,
          clientId: request?['client_id'] as String?,
          mode: mode,
          historyBytes: (request?['history_bytes'] as num?)?.toInt(),
        );
        break;

      case 'subscribe_session_events':
        payloadType =
            fbs.ClientRequestPayloadTypeId.SubscribeSessionEventsRequestTable;
        final request = extra?['request'] as Map<String, dynamic>?;
        payload = fbs.SubscribeSessionEventsRequestTableObjectBuilder(
          sessionId: request?['session_id'] as String?,
          afterEventSeq: request?['after_event_seq'] as int?,
        );
        break;

      case 'resize_session':
        payloadType = fbs.ClientRequestPayloadTypeId.ResizeSessionRequestTable;
        final request = extra?['request'] as Map<String, dynamic>?;
        final sizeMap = request?['size'] as Map<String, dynamic>?;
        payload = fbs.ResizeSessionRequestTableObjectBuilder(
          sessionId: request?['session_id'] as String?,
          size: sizeMap == null
              ? null
              : fbs.SessionSizeObjectBuilder(
                  rows: sizeMap['rows'] as int? ?? 24,
                  cols: sizeMap['cols'] as int? ?? 80,
                  pixelWidth: sizeMap['pixel_width'] as int? ?? 800,
                  pixelHeight: sizeMap['pixel_height'] as int? ?? 480,
                  dpi: sizeMap['dpi'] as int? ?? 96,
                ),
        );
        break;

      case 'restore_session':
        payloadType = fbs.ClientRequestPayloadTypeId.RestoreSessionRequestTable;
        final request = extra?['request'] as Map<String, dynamic>?;
        final sizeMap = request?['size'] as Map<String, dynamic>?;
        payload = fbs.RestoreSessionRequestTableObjectBuilder(
          sessionId: request?['session_id'] as String?,
          size: sizeMap == null
              ? null
              : fbs.SessionSizeObjectBuilder(
                  rows: sizeMap['rows'] as int? ?? 24,
                  cols: sizeMap['cols'] as int? ?? 80,
                  pixelWidth: sizeMap['pixel_width'] as int? ?? 800,
                  pixelHeight: sizeMap['pixel_height'] as int? ?? 480,
                  dpi: sizeMap['dpi'] as int? ?? 96,
                ),
        );
        break;

      case 'write_input':
        payloadType = fbs.ClientRequestPayloadTypeId.WriteInputRequestTable;
        final writeReq = extra?['request'] as Map<String, dynamic>?;
        payload = fbs.WriteInputRequestTableObjectBuilder(
          sessionId: writeReq?['session_id'] as String?,
          clientId: writeReq?['client_id'] as String?,
          bytes: (writeReq?['bytes'] as List?)?.cast<int>(),
        );
        break;

      case 'snapshot_session':
        payloadType = fbs.ClientRequestPayloadTypeId.SnapshotSessionRequest;
        payload = fbs.SnapshotSessionRequestObjectBuilder(
          sessionId: extra?['session_id'] as String?,
        );
        break;

      case 'shutdown_session':
        payloadType = fbs.ClientRequestPayloadTypeId.ShutdownSessionRequest;
        payload = fbs.ShutdownSessionRequestObjectBuilder(
          sessionId: extra?['session_id'] as String?,
        );
        break;

      case 'styled_rows':
        payloadType = fbs.ClientRequestPayloadTypeId.StyledRowsRequestTable;
        final request = extra?['request'] as Map<String, dynamic>?;
        payload = fbs.StyledRowsRequestTableObjectBuilder(
          sessionId: request?['session_id'] as String?,
          start: request?['start'] as int?,
          end: request?['end'] as int?,
        );
        break;

      case 'list_session_snippets':
        payloadType = fbs.ClientRequestPayloadTypeId.ListSessionSnippetsRequest;
        payload = fbs.ListSessionSnippetsRequestObjectBuilder();
        break;

      case 'list_session_contexts':
        payloadType = fbs.ClientRequestPayloadTypeId.ListSessionContextsRequest;
        payload = fbs.ListSessionContextsRequestObjectBuilder();
        break;

      case 'get_session_judge_policy':
        payloadType =
            fbs.ClientRequestPayloadTypeId.GetSessionJudgePolicyRequest;
        payload = fbs.GetSessionJudgePolicyRequestObjectBuilder(
          sessionId: extra?['session_id'] as String?,
        );
        break;

      case 'set_session_judge_policy':
        payloadType =
            fbs.ClientRequestPayloadTypeId.SetSessionJudgePolicyRequest;
        payload = fbs.SetSessionJudgePolicyRequestObjectBuilder(
          sessionId: extra?['session_id'] as String?,
          hasEnabled: extra?['has_enabled'] as bool? ?? false,
          enabled: extra?['enabled'] as bool? ?? false,
        );
        break;

      case 'list_session_judge_policies':
        payloadType =
            fbs.ClientRequestPayloadTypeId.ListSessionJudgePoliciesRequest;
        payload = fbs.ListSessionJudgePoliciesRequestObjectBuilder();
        break;

      case 'get_judge_hook_status':
        payloadType = fbs.ClientRequestPayloadTypeId.GetJudgeHookStatusRequest;
        payload = fbs.GetJudgeHookStatusRequestObjectBuilder(
          workspacePath: extra?['workspace_path'] as String?,
        );
        break;

      case 'configure_judge_hook':
        payloadType = fbs.ClientRequestPayloadTypeId.ConfigureJudgeHookRequest;
        payload = fbs.ConfigureJudgeHookRequestObjectBuilder(
          workspacePath: extra?['workspace_path'] as String?,
          enabled: extra?['enabled'] as bool? ?? false,
        );
        break;

      case 'get_judge_history':
        payloadType = fbs.ClientRequestPayloadTypeId.GetJudgeHistoryRequest;
        payload = fbs.GetJudgeHistoryRequestObjectBuilder();
        break;

      case 'get_judge_rules':
        payloadType = fbs.ClientRequestPayloadTypeId.GetJudgeRulesRequest;
        payload = fbs.GetJudgeRulesRequestObjectBuilder();
        break;

      case 'add_judge_allow_command':
        payloadType =
            fbs.ClientRequestPayloadTypeId.AddJudgeAllowCommandRequest;
        payload = fbs.AddJudgeAllowCommandRequestObjectBuilder(
          command: extra?['command'] as String?,
        );
        break;

      case 'remove_judge_allow_command':
        payloadType =
            fbs.ClientRequestPayloadTypeId.RemoveJudgeAllowCommandRequest;
        payload = fbs.RemoveJudgeAllowCommandRequestObjectBuilder(
          command: extra?['command'] as String?,
        );
        break;

      case 'add_judge_deny_substring':
        payloadType =
            fbs.ClientRequestPayloadTypeId.AddJudgeDenySubstringRequest;
        payload = fbs.AddJudgeDenySubstringRequestObjectBuilder(
          substring: extra?['substring'] as String?,
        );
        break;

      case 'remove_judge_deny_substring':
        payloadType =
            fbs.ClientRequestPayloadTypeId.RemoveJudgeDenySubstringRequest;
        payload = fbs.RemoveJudgeDenySubstringRequestObjectBuilder(
          substring: extra?['substring'] as String?,
        );
        break;

      case 'get_rail_layout':
        payloadType = fbs.ClientRequestPayloadTypeId.GetRailLayoutRequest;
        payload = fbs.GetRailLayoutRequestObjectBuilder();
        break;

      case 'get_daemon_stats':
        payloadType = fbs.ClientRequestPayloadTypeId.GetDaemonStatsRequest;
        payload = fbs.GetDaemonStatsRequestObjectBuilder();
        break;

      case 'set_rail_pins':
        payloadType = fbs.ClientRequestPayloadTypeId.SetRailPinsRequest;
        final rawGroupKeys = extra?['group_keys'];
        final groupKeys = (rawGroupKeys is List)
            ? rawGroupKeys.map((e) => e.toString()).toList()
            : <String>[];
        final rawSessionIds = extra?['session_ids'];
        final sessionIds = (rawSessionIds is List)
            ? rawSessionIds.map((e) => e.toString()).toList()
            : <String>[];
        payload = fbs.SetRailPinsRequestObjectBuilder(
          groupKeys: groupKeys,
          sessionIds: sessionIds,
        );
        break;

      case 'set_session_custom_label':
        payloadType =
            fbs.ClientRequestPayloadTypeId.SetSessionCustomLabelRequest;
        final label = extra?['label'] as String?;
        final hasLabel = extra?['has_label'] as bool? ?? (label != null);
        payload = fbs.SetSessionCustomLabelRequestObjectBuilder(
          sessionId: extra?['session_id'] as String?,
          label: label,
          hasLabel: hasLabel,
        );
        break;

      case 'sync_terminal':
        payloadType = fbs.ClientRequestPayloadTypeId.SyncTerminalRequestTable;
        final request = extra?['request'] as Map<String, dynamic>?;
        final modeStr = request?['mode'] as String?;
        final mode = switch (modeStr) {
          null || 'Observer' => fbs.AttachMode.Observer,
          'AgentController' => fbs.AttachMode.AgentController,
          'InteractiveController' => fbs.AttachMode.InteractiveController,
          _ => throw ArgumentError.value(
            modeStr,
            'mode',
            'Unknown attach mode',
          ),
        };
        final sizeMap = request?['size'] as Map<String, dynamic>?;
        payload = fbs.SyncTerminalRequestTableObjectBuilder(
          sessionId: request?['session_id'] as String?,
          clientId: request?['client_id'] as String?,
          mode: mode,
          hasSize: sizeMap != null,
          size: sizeMap == null
              ? null
              : fbs.SessionSizeObjectBuilder(
                  rows: sizeMap['rows'] as int? ?? 24,
                  cols: sizeMap['cols'] as int? ?? 80,
                  pixelWidth: sizeMap['pixel_width'] as int? ?? 800,
                  pixelHeight: sizeMap['pixel_height'] as int? ?? 480,
                  dpi: sizeMap['dpi'] as int? ?? 96,
                ),
          resizePty: request?['resize_pty'] as bool? ?? false,
          restoreIfExited: request?['restore_if_exited'] as bool? ?? false,
          subscribe: request?['subscribe'] as bool? ?? true,
          knownFrameSeq: (request?['known_frame_seq'] as num?)?.toInt() ?? 0,
        );
        break;

      case 'fetch_terminal_rows':
        payloadType =
            fbs.ClientRequestPayloadTypeId.FetchTerminalRowsRequestTable;
        final request = extra?['request'] as Map<String, dynamic>?;
        payload = fbs.FetchTerminalRowsRequestTableObjectBuilder(
          sessionId: request?['session_id'] as String?,
          startRow: (request?['start_row'] as num?)?.toInt() ?? 0,
          rowCount: (request?['row_count'] as num?)?.toInt() ?? 0,
        );
        break;

      case 'ack_terminal_sync':
        payloadType =
            fbs.ClientRequestPayloadTypeId.AckTerminalSyncRequestTable;
        payload = fbs.AckTerminalSyncRequestTableObjectBuilder(
          subscriptionId: extra?['subscription_id'] as String?,
          frameSeq: (extra?['frame_seq'] as num?)?.toInt() ?? 0,
        );
        break;

      case 'chat_register_profile':
        payloadType =
            fbs.ClientRequestPayloadTypeId.ChatRegisterProfileRequestTable;
        final req = extra?['request'] as Map<String, dynamic>?;
        final role = req?['role'] as String?;
        payload = fbs.ChatRegisterProfileRequestTableObjectBuilder(
          actor: _buildChatActorSpec(req?['actor'] as Map<String, dynamic>?),
          handle: req?['handle'] as String?,
          role: role,
          hasRole: role != null,
        );
        break;

      case 'chat_list_members':
        payloadType =
            fbs.ClientRequestPayloadTypeId.ChatListMembersRequestTable;
        payload = fbs.ChatListMembersRequestTableObjectBuilder();
        break;

      case 'chat_list_channels':
        payloadType =
            fbs.ClientRequestPayloadTypeId.ChatListChannelsRequestTable;
        final req = extra?['request'] as Map<String, dynamic>?;
        payload = fbs.ChatListChannelsRequestTableObjectBuilder(
          viewer: _buildChatActorSpec(req?['viewer'] as Map<String, dynamic>?),
          includeArchived: req?['include_archived'] as bool? ?? false,
        );
        break;

      case 'chat_create_channel':
        payloadType =
            fbs.ClientRequestPayloadTypeId.ChatCreateChannelRequestTable;
        final req = extra?['request'] as Map<String, dynamic>?;
        final kindStr = req?['kind'] as String?;
        payload = fbs.ChatCreateChannelRequestTableObjectBuilder(
          name: req?['name'] as String?,
          hasKind: kindStr != null,
          kind: _chatChannelKindToFb(kindStr),
          topic: req?['topic'] as String?,
          creator: _buildChatActorSpec(
            req?['creator'] as Map<String, dynamic>?,
          ),
          memberTargets: (req?['member_targets'] as List?)
              ?.map((e) => e.toString())
              .toList(),
        );
        break;

      case 'chat_open_dm':
        payloadType = fbs.ClientRequestPayloadTypeId.ChatOpenDmRequestTable;
        final req = extra?['request'] as Map<String, dynamic>?;
        payload = fbs.ChatOpenDmRequestTableObjectBuilder(
          requester: _buildChatActorSpec(
            req?['requester'] as Map<String, dynamic>?,
          ),
          targets: (req?['targets'] as List?)
              ?.map((e) => e.toString())
              .toList(),
        );
        break;

      case 'chat_join_leave_channel':
        payloadType =
            fbs.ClientRequestPayloadTypeId.ChatJoinLeaveChannelRequestTable;
        final req = extra?['request'] as Map<String, dynamic>?;
        payload = fbs.ChatJoinLeaveChannelRequestTableObjectBuilder(
          channelId: req?['channel_id'] as String?,
          actor: _buildChatActorSpec(req?['actor'] as Map<String, dynamic>?),
          join: req?['join'] as bool? ?? true,
        );
        break;

      case 'chat_send_message':
        payloadType =
            fbs.ClientRequestPayloadTypeId.ChatSendMessageRequestTable;
        final req = extra?['request'] as Map<String, dynamic>?;
        final rootId = (req?['thread_root_id'] as num?)?.toInt();
        final wake = req?['wake'] as bool?;
        payload = fbs.ChatSendMessageRequestTableObjectBuilder(
          channelId: req?['channel_id'] as String?,
          hasThreadRootId: rootId != null,
          threadRootId: rootId ?? 0,
          alsoBroadcastToChannel:
              req?['also_broadcast_to_channel'] as bool? ?? false,
          sender: _buildChatActorSpec(req?['sender'] as Map<String, dynamic>?),
          body: req?['body'] as String?,
          mentions: (req?['mentions'] as List?)
              ?.map((e) => e.toString())
              .toList(),
          hasWake: wake != null,
          wake: wake ?? false,
        );
        break;

      case 'chat_read_messages':
        payloadType =
            fbs.ClientRequestPayloadTypeId.ChatReadMessagesRequestTable;
        final req = extra?['request'] as Map<String, dynamic>?;
        final rootId = (req?['thread_root_id'] as num?)?.toInt();
        final afterId = (req?['after_id'] as num?)?.toInt();
        final beforeId = (req?['before_id'] as num?)?.toInt();
        final readLimit = (req?['limit'] as num?)?.toInt();
        if (readLimit != null) {
          _requireUint32(readLimit, 'limit');
        }
        payload = fbs.ChatReadMessagesRequestTableObjectBuilder(
          channelId: req?['channel_id'] as String?,
          hasThreadRootId: rootId != null,
          threadRootId: rootId ?? 0,
          viewer: _buildChatActorSpec(req?['viewer'] as Map<String, dynamic>?),
          hasAfterId: afterId != null,
          afterId: afterId ?? 0,
          hasBeforeId: beforeId != null,
          beforeId: beforeId ?? 0,
          unreadOnly: req?['unread_only'] as bool? ?? false,
          hasLimit: readLimit != null,
          limit: readLimit ?? 0,
          markRead: req?['mark_read'] as bool? ?? false,
        );
        break;

      case 'chat_signal':
        payloadType = fbs.ClientRequestPayloadTypeId.ChatSignalRequestTable;
        final req = extra?['request'] as Map<String, dynamic>?;
        payload = fbs.ChatSignalRequestTableObjectBuilder(
          channelId: req?['channel_id'] as String?,
          messageId: (req?['message_id'] as num?)?.toInt() ?? 0,
          actor: _buildChatActorSpec(req?['actor'] as Map<String, dynamic>?),
          signal: req?['signal'] as String?,
          note: req?['note'] as String?,
          remove: req?['remove'] as bool? ?? false,
          exclusiveClaim: req?['exclusive_claim'] as bool? ?? false,
        );
        break;

      case 'chat_mark_read':
        payloadType = fbs.ClientRequestPayloadTypeId.ChatMarkReadRequestTable;
        final req = extra?['request'] as Map<String, dynamic>?;
        final lastReadId = (req?['last_read_id'] as num?)?.toInt();
        payload = fbs.ChatMarkReadRequestTableObjectBuilder(
          channelId: req?['channel_id'] as String?,
          viewer: _buildChatActorSpec(req?['viewer'] as Map<String, dynamic>?),
          hasLastReadId: lastReadId != null,
          lastReadId: lastReadId ?? 0,
        );
        break;

      case 'chat_search':
        payloadType = fbs.ClientRequestPayloadTypeId.ChatSearchRequestTable;
        final req = extra?['request'] as Map<String, dynamic>?;
        final sinceMs = (req?['since_ms'] as num?)?.toInt();
        final searchLimit = (req?['limit'] as num?)?.toInt();
        if (searchLimit != null) {
          _requireUint32(searchLimit, 'limit');
        }
        payload = fbs.ChatSearchRequestTableObjectBuilder(
          query: req?['query'] as String?,
          channelId: req?['channel_id'] as String?,
          author: req?['author'] as String?,
          mention: req?['mention'] as String?,
          signal: req?['signal'] as String?,
          hasSinceMs: sinceMs != null,
          sinceMs: sinceMs ?? 0,
          hasLimit: searchLimit != null,
          limit: searchLimit ?? 0,
          viewer: _buildChatActorSpec(req?['viewer'] as Map<String, dynamic>?),
        );
        break;

      case 'list_agent_activity':
        payloadType = fbs.ClientRequestPayloadTypeId.ListAgentActivityParams;
        final req = extra?['request'] as Map<String, dynamic>?;
        final limit = (req?['limit'] as num?)?.toInt();
        if (limit != null) {
          _requireUint32(limit, 'limit');
        }
        final afterId = (req?['after_id'] as num?)?.toInt();
        payload = fbs.ListAgentActivityParamsObjectBuilder(
          sessionId: req?['session_id'] as String?,
          hasLimit: limit != null,
          limit: limit ?? 0,
          hasAfterId: afterId != null,
          afterId: afterId ?? 0,
        );
        break;

      case 'list_agent_telemetry':
        payloadType = fbs.ClientRequestPayloadTypeId.ListAgentTelemetryParams;
        payload = fbs.ListAgentTelemetryParamsObjectBuilder();
        break;

      default:
        throw UnimplementedError(
          'FlatBuffers serialization not implemented for request type: $type',
        );
    }

    final msg = fbs.ClientMessageObjectBuilder(
      id: id,
      payloadType: payloadType,
      payload: payload,
    );
    return msg.toBytes();
  }

  void _requireUint32(int value, String field) {
    if (value < 0 || value > 0xFFFFFFFF) {
      throw RangeError.range(value, 0, 0xFFFFFFFF, field);
    }
  }

  fbs.ChatActorSpecTableObjectBuilder _buildChatActorSpec(
    Map<String, dynamic>? map,
  ) {
    return fbs.ChatActorSpecTableObjectBuilder(
      sessionId: map?['session_id'] as String?,
      clientId: map?['client_id'] as String?,
    );
  }

  fbs.ChatChannelKind _chatChannelKindToFb(String? kind) {
    return switch (kind) {
      null => fbs.ChatChannelKind.Public,
      'public' => fbs.ChatChannelKind.Public,
      'repo' => fbs.ChatChannelKind.Repo,
      'direct' => fbs.ChatChannelKind.Direct,
      _ => throw ArgumentError.value(kind, 'kind', 'Unknown chat channel kind'),
    };
  }

  String _chatChannelKindName(fbs.ChatChannelKind Function() read) {
    try {
      return switch (read()) {
        fbs.ChatChannelKind.Public => 'public',
        fbs.ChatChannelKind.Repo => 'repo',
        fbs.ChatChannelKind.Direct => 'direct',
      };
    } catch (_) {
      return 'public';
    }
  }

  String _chatAuthorKindName(fbs.ChatAuthorKind Function() read) {
    try {
      return switch (read()) {
        fbs.ChatAuthorKind.Human => 'human',
        fbs.ChatAuthorKind.Agent => 'agent',
        fbs.ChatAuthorKind.Shell => 'shell',
        fbs.ChatAuthorKind.System => 'system',
      };
    } catch (_) {
      return 'human';
    }
  }

  String _chatPresenceName(fbs.ChatPresence Function() read) {
    try {
      return switch (read()) {
        fbs.ChatPresence.Waiting => 'waiting',
        fbs.ChatPresence.Active => 'active',
        fbs.ChatPresence.IdleReady => 'idle_ready',
        fbs.ChatPresence.Offline => 'offline',
      };
    } catch (_) {
      return 'offline';
    }
  }

  String? _agentKindNameOrNull(
    bool hasAgentKind,
    fbs.AgentKind Function() read,
  ) {
    if (!hasAgentKind) return null;
    try {
      // Explicit strings, not `kind.name.toLowerCase()`: the first
      // multi-word kind would otherwise report a different string than
      // the JSON transport's serde `snake_case`.
      return switch (read()) {
        fbs.AgentKind.Claude => 'claude',
        fbs.AgentKind.Codex => 'codex',
        fbs.AgentKind.Antigravity => 'antigravity',
        fbs.AgentKind.Muse => 'muse',
        fbs.AgentKind.Grok => 'grok',
      };
    } catch (_) {
      return null;
    }
  }

  Map<String, dynamic> _parseChatMemberProfile(
    fbs.ChatMemberProfileTable? profile,
  ) {
    if (profile == null) return {};
    return {
      'actor_id': profile.actorId ?? '',
      'kind': _chatAuthorKindName(() => profile.kind),
      if (profile.sessionId != null) 'session_id': profile.sessionId,
      'agent_kind': _agentKindNameOrNull(
        profile.hasAgentKind,
        () => profile.agentKind,
      ),
      'handle': profile.handle ?? '',
      if (profile.role != null) 'role': profile.role,
      'presence': _chatPresenceName(() => profile.presence),
      'joined_channels': profile.joinedChannels ?? const <String>[],
      'updated_at_ms': profile.updatedAtMs,
    };
  }

  Map<String, dynamic> _parseChatChannel(fbs.ChatChannelTable? channel) {
    if (channel == null) return {};
    return {
      'id': channel.id ?? '',
      'name': channel.name ?? '',
      'kind': _chatChannelKindName(() => channel.kind),
      if (channel.topic != null) 'topic': channel.topic,
      if (channel.repoRoot != null) 'repo_root': channel.repoRoot,
      'member_ids': channel.memberIds ?? const <String>[],
      'last_message_id': channel.lastMessageId,
      'last_activity_ms': channel.lastActivityMs,
      'unread_count': channel.unreadCount,
      'unread_mention_count': channel.unreadMentionCount,
      'archived': channel.archived,
    };
  }

  Map<String, dynamic> _parseChatMessage(fbs.ChatMessageTable? msg) {
    if (msg == null) return {};
    return {
      'id': msg.id,
      'channel_id': msg.channelId ?? '',
      if (msg.hasThreadRootId) 'thread_root_id': msg.threadRootId,
      'also_broadcast_to_channel': msg.alsoBroadcastToChannel,
      'author_id': msg.authorId ?? '',
      'author_handle': msg.authorHandle ?? '',
      'author_kind': _chatAuthorKindName(() => msg.authorKind),
      if (msg.authorSessionId != null) 'author_session_id': msg.authorSessionId,
      'body': msg.body ?? '',
      'mentions': (msg.mentions ?? const [])
          .map(
            (m) => {
              'token': m.token ?? '',
              if (m.actorId != null) 'actor_id': m.actorId,
            },
          )
          .toList(),
      'signals': (msg.signals ?? const [])
          .map(
            (s) => {
              'kind': _decodeWireSignalKind(s.kind ?? 'ack'),
              'actor_id': s.actorId ?? '',
              'actor_handle': s.actorHandle ?? '',
              if (s.note != null) 'note': s.note,
              'updated_at_ms': s.updatedAtMs,
            },
          )
          .toList(),
      'reply_count': msg.replyCount,
      if (msg.hasLatestReplyAtMs) 'latest_reply_at_ms': msg.latestReplyAtMs,
      'created_at_ms': msg.createdAtMs,
    };
  }

  String _decodeWireSignalKind(String raw) {
    return raw.toLowerCase();
  }

  Map<String, dynamic> _parseAgentActivityEvent(
    fbs.AgentActivityEventTable? event,
  ) {
    if (event == null) return {};
    return {
      'id': event.id,
      'timestamp_ms': event.timestampMs,
      'session_id': event.sessionId ?? '',
      if (event.hasAgentKind)
        'agent_kind': _agentKindNameOrNull(true, () => event.agentKind),
      'kind': event.kind ?? 'notification',
      if (event.toolName != null) 'tool_name': event.toolName,
      'summary': event.summary ?? '',
      if (event.detail != null) 'detail': event.detail,
      if (event.decision != null) 'decision': event.decision,
      if (event.subagentName != null) 'subagent_name': event.subagentName,
    };
  }

  Map<String, dynamic> _parseSessionAgentTelemetry(
    fbs.SessionAgentTelemetryTable? telemetry,
  ) {
    if (telemetry == null) return {};
    return {
      'session_id': telemetry.sessionId ?? '',
      if (telemetry.hasAgentKind)
        'agent_kind': _agentKindNameOrNull(true, () => telemetry.agentKind),
      if (telemetry.model != null) 'model': telemetry.model,
      'work_state': telemetry.workState ?? 'idle',
      if (telemetry.currentTool != null) 'current_tool': telemetry.currentTool,
      'active_subagents': telemetry.activeSubagents ?? const <String>[],
      'input_tokens': telemetry.inputTokens,
      'output_tokens': telemetry.outputTokens,
      'cache_read_tokens': telemetry.cacheReadTokens,
      'cache_creation_tokens': telemetry.cacheCreationTokens,
      'context_used_tokens': telemetry.contextUsedTokens,
      'context_window_tokens': telemetry.contextWindowTokens,
      'estimated_cost_usd_micros': telemetry.estimatedCostUsdMicros,
      if (telemetry.pendingApprovalReason != null)
        'pending_approval_reason': telemetry.pendingApprovalReason,
      'last_event_ms': telemetry.lastEventMs,
    };
  }
}
