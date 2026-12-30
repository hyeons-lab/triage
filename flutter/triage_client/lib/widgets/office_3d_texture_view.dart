import 'dart:async';
import 'dart:convert';
import 'dart:math' as math;

import 'package:flutter/foundation.dart'
    show TargetPlatform, defaultTargetPlatform, kIsWeb;
import 'package:flutter/gestures.dart' show PointerScrollEvent;
import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';
import 'package:triage_client/models/agent_activity.dart';
import 'package:triage_client/models/virtual_office_scene.dart';

import 'office_3d_web_stub.dart'
    if (dart.library.js_interop) 'office_3d_web.dart';

export 'office_3d_web_stub.dart'
    if (dart.library.js_interop) 'office_3d_web.dart'
    show createDefaultOffice3dController;

const String kOfficeWhiteboardHitId = '__whiteboard__';
const String kOfficePetCatHitId = '__pet_cat__';
const String kOfficePetDogHitId = '__pet_dog__';
const String kOfficeCafeHitId = '__cafe__';
const String kOfficeDoorHitId = '__door__';
const String kOfficeLampHitId = '__lamp__';
const String kOfficeWindowHitId = '__window__';

enum OfficeWeather {
  clear('Sunny'),
  clouds('Cloudy'),
  rain('Rain');

  const OfficeWeather(this.label);
  final String label;

  OfficeWeather get next => switch (this) {
    OfficeWeather.clear => OfficeWeather.clouds,
    OfficeWeather.clouds => OfficeWeather.rain,
    OfficeWeather.rain => OfficeWeather.clear,
  };
}

enum OfficeLabelDensity {
  smart('Smart'),
  minimal('Minimal'),
  all('All');

  const OfficeLabelDensity(this.label);
  final String label;

  OfficeLabelDensity get next => switch (this) {
    OfficeLabelDensity.smart => OfficeLabelDensity.minimal,
    OfficeLabelDensity.minimal => OfficeLabelDensity.all,
    OfficeLabelDensity.all => OfficeLabelDensity.smart,
  };
}

bool isPlatformOffice3dSupported({
  bool isWeb = kIsWeb,
  TargetPlatform? platform,
}) {
  if (isWeb) return true;
  final resolved = platform ?? defaultTargetPlatform;
  return resolved == TargetPlatform.macOS || resolved == TargetPlatform.android;
}

(int, int) clampOffice3dDimensions(double rawW, double rawH) {
  const int maxEdge = 1600;
  var w = math.max(64.0, rawW.isFinite ? rawW : 800.0);
  var h = math.max(64.0, rawH.isFinite ? rawH : 520.0);
  final largest = math.max(w, h);
  if (largest > maxEdge) {
    final scale = maxEdge / largest;
    w = math.max(64.0, w * scale);
    h = math.max(64.0, h * scale);
  }
  return (w.round().clamp(64, maxEdge), h.round().clamp(64, maxEdge));
}

class Office3DProjectedLabel {
  const Office3DProjectedLabel({
    required this.kind,
    this.sessionId,
    required this.text,
    this.subtext,
    this.bubble,
    this.mood,
    required this.x,
    required this.y,
    required this.waiting,
    required this.selected,
    required this.error,
    this.camDist,
  });

  final String kind;
  final String? sessionId;
  final String text;
  final String? subtext;
  final String? bubble;
  final String? mood;
  final double x;
  final double y;
  final bool waiting;
  final bool selected;
  final bool error;
  final double? camDist;

  factory Office3DProjectedLabel.fromJson(Map<String, dynamic> map) {
    return Office3DProjectedLabel(
      kind: map['kind']?.toString() ?? 'session',
      sessionId: map['session_id']?.toString(),
      text: map['text']?.toString() ?? '',
      subtext: map['subtext']?.toString(),
      bubble: map['bubble']?.toString(),
      mood: map['mood']?.toString(),
      x: (map['x'] as num?)?.toDouble() ?? 0.0,
      y: (map['y'] as num?)?.toDouble() ?? 0.0,
      waiting: map['waiting'] == true,
      selected: map['selected'] == true,
      error: map['error'] == true,
      camDist: (map['cam_dist'] as num?)?.toDouble(),
    );
  }
}

enum Office3DLabelRenderMode { full, compact, dot }

class PlannedOffice3DLabel {
  const PlannedOffice3DLabel({
    required this.label,
    required this.mode,
    required this.center,
    required this.hitRect,
    required this.displayTitle,
    this.displaySubtext,
    this.displayBubble,
    required this.isHovered,
    required this.pillWidth,
    required this.pillHeight,
    this.dotColor,
  });

  final Office3DProjectedLabel label;
  final Office3DLabelRenderMode mode;
  final Offset center;
  final Rect hitRect;
  final String displayTitle;
  final String? displaySubtext;
  final String? displayBubble;
  final bool isHovered;
  final double pillWidth;
  final double pillHeight;
  final Color? dotColor;
}

bool isOffice3dLabelHovered(Office3DProjectedLabel label, String? hoveredId) {
  final hid = hoveredId;
  if (hid == null) return false;
  if ((label.kind == 'session' || label.kind == 'subagent') &&
      label.sessionId == hid) {
    return true;
  }
  return switch (label.kind) {
    'whiteboard' => hid == kOfficeWhiteboardHitId,
    'window' => hid == kOfficeWindowHitId,
    'cafe' => hid == kOfficeCafeHitId,
    'pet' =>
      (label.text == 'Mochi' && hid == kOfficePetCatHitId) ||
          (label.text == 'Biscuit' && hid == kOfficePetDogHitId),
    _ => false,
  };
}

String? office3dLabelTargetHitId(Office3DProjectedLabel label) {
  if ((label.kind == 'session' || label.kind == 'subagent') &&
      label.sessionId != null) {
    return label.sessionId;
  }
  return switch (label.kind) {
    'whiteboard' => kOfficeWhiteboardHitId,
    'window' => kOfficeWindowHitId,
    'cafe' => kOfficeCafeHitId,
    'pet' => label.text == 'Mochi' ? kOfficePetCatHitId : kOfficePetDogHitId,
    _ => null,
  };
}

Color? office3dStatusDotColor(Office3DProjectedLabel label) {
  if (label.error) return const Color(0xffff7b72);
  if (label.waiting) return const Color(0xffffc857);
  return switch (label.kind) {
    'session' => switch (label.mood) {
      'typing' => const Color(0xff5fd38d),
      'thinking' => const Color(0xffcfa8ff),
      'completed' => const Color(0xff7fd1c7),
      'napping' => const Color(0xff6d7c7f),
      _ => const Color(0xff7fd1c7),
    },
    'subagent' => const Color(0xff5fd38d),
    'pet' => const Color(0xffff8fa3),
    'resident' => const Color(0xffe4b363),
    'host' => const Color(0xff7fd1c7),
    _ => null,
  };
}

String _clipLabelText(String text, int maxLen) =>
    truncateRunesWithEllipsis(text, maxLen, trimRightBeforeEllipsis: false);

String _formatCompactSessionLabel(String raw, int maxLen) {
  final trimmed = raw.trim();
  final slash = trimmed.lastIndexOf('/');
  if (slash >= 0 && slash < trimmed.length - 1) {
    final suffix = trimmed.substring(slash + 1).trim();
    if (suffix.isNotEmpty) {
      return _clipLabelText(suffix, maxLen);
    }
  }
  return _clipLabelText(trimmed, maxLen);
}

int _labelPriorityScore(Office3DProjectedLabel l, bool isHovered) {
  final hasBubble = l.bubble != null && l.bubble!.trim().isNotEmpty;
  if (l.waiting) return 0;
  if (l.error) return 1;
  if (l.kind == 'session' && l.selected) return 2;
  if (isHovered) return 3;
  if ((l.kind == 'pet' || l.kind == 'cafe') && hasBubble) return 4;
  return switch (l.kind) {
    'session' => 5,
    'subagent' => 6,
    'whiteboard' => 7,
    'host' => 8,
    'resident' => 9,
    'window' || 'cafe' => 10,
    _ => 11,
  };
}

List<PlannedOffice3DLabel> planOffice3dLabelLayout({
  required List<Office3DProjectedLabel> labels,
  required double frameWidth,
  required double frameHeight,
  required Size viewportSize,
  required OfficeLabelDensity density,
  String? hoveredId,
}) {
  if (frameWidth <= 0 || frameHeight <= 0 || labels.isEmpty) {
    return const [];
  }
  final scaleX = viewportSize.width / frameWidth;
  final scaleY = viewportSize.height / frameHeight;

  double camDist = 16.0;
  for (final l in labels) {
    if (l.camDist != null && l.camDist!.isFinite) {
      camDist = l.camDist!;
      break;
    }
  }

  final isNarrow = viewportSize.width < 520.0;
  final isClose = camDist < (isNarrow ? 10.5 : 11.5);
  final isMid = camDist < (isNarrow ? 15.2 : 15.5);

  final focusedSessionIds = <String>{};
  for (final l in labels) {
    if (l.kind == 'session' &&
        l.sessionId != null &&
        (l.selected || isOffice3dLabelHovered(l, hoveredId))) {
      focusedSessionIds.add(l.sessionId!);
    }
  }

  final indexed = [for (var i = 0; i < labels.length; i++) (i, labels[i])];
  indexed.sort((a, b) {
    final pa = _labelPriorityScore(
      a.$2,
      isOffice3dLabelHovered(a.$2, hoveredId),
    );
    final pb = _labelPriorityScore(
      b.$2,
      isOffice3dLabelHovered(b.$2, hoveredId),
    );
    final cmp = pa.compareTo(pb);
    return cmp != 0 ? cmp : a.$1.compareTo(b.$1);
  });

  final planned = <PlannedOffice3DLabel>[];
  final occupied = <Rect>[];
  final dotCenters = <Offset>[];

  for (final entry in indexed) {
    final label = entry.$2;
    final sx = label.x * scaleX;
    final syBase = label.y * scaleY;
    if (sx < -40 ||
        sx > viewportSize.width + 40 ||
        syBase < -40 ||
        syBase > viewportSize.height + 40) {
      continue;
    }

    final hovered = isOffice3dLabelHovered(label, hoveredId);
    final rawSubtext = label.subtext?.trim();
    final subtext = (rawSubtext != null && rawSubtext.isNotEmpty)
        ? rawSubtext
        : null;
    final rawBubble = label.bubble?.trim();
    final bubble = (rawBubble != null && rawBubble.isNotEmpty)
        ? rawBubble
        : null;
    final hasReactionBubble =
        (label.kind == 'pet' || label.kind == 'cafe') && bubble != null;
    final dotColor = office3dStatusDotColor(label);

    Office3DLabelRenderMode? requestedMode;
    String displayTitle = label.text;
    String? displaySubtext;
    String? displayBubble;

    switch (density) {
      case OfficeLabelDensity.all:
        requestedMode = Office3DLabelRenderMode.full;
        final maxLen = (label.kind == 'whiteboard' || label.kind == 'window')
            ? 44
            : 24;
        displayTitle = _clipLabelText(label.text, maxLen);
        displaySubtext = subtext;
        displayBubble = bubble;
      case OfficeLabelDensity.minimal:
        final isUrgentOrFocused =
            label.waiting ||
            label.error ||
            hovered ||
            (label.kind == 'session' && label.selected) ||
            hasReactionBubble;
        if (isUrgentOrFocused) {
          requestedMode = Office3DLabelRenderMode.full;
          displayTitle = label.kind == 'session'
              ? _formatCompactSessionLabel(label.text, 22)
              : _clipLabelText(label.text, 22);
          displaySubtext =
              (label.kind == 'session' &&
                  (label.selected || hovered || isClose))
              ? subtext
              : null;
          displayBubble = bubble;
        } else if (label.kind == 'session') {
          requestedMode = Office3DLabelRenderMode.dot;
        }
      case OfficeLabelDensity.smart:
        switch (label.kind) {
          case 'window':
            if (hovered) {
              requestedMode = Office3DLabelRenderMode.full;
              displayTitle = _clipLabelText(label.text, 32);
              displaySubtext = subtext;
            }
          case 'cafe':
            if (hovered || bubble != null) {
              requestedMode = Office3DLabelRenderMode.full;
              displayTitle = _clipLabelText(label.text, 22);
              displayBubble = bubble;
            }
          case 'host':
            if (hovered) {
              requestedMode = Office3DLabelRenderMode.full;
              displayTitle = _clipLabelText(label.text, 22);
              displayBubble = bubble;
            }
          case 'resident':
            if (hovered) {
              requestedMode = Office3DLabelRenderMode.full;
              displayTitle = _clipLabelText(label.text, 22);
              displayBubble = bubble;
            }
          case 'pet':
            if (hovered || bubble != null) {
              requestedMode = Office3DLabelRenderMode.full;
              displayTitle = _clipLabelText(label.text, 20);
              displayBubble = bubble;
            }
          case 'whiteboard':
            if (hovered || (!isNarrow && (label.waiting || isMid))) {
              requestedMode = Office3DLabelRenderMode.full;
              displayTitle = _clipLabelText(label.text, 36);
              displaySubtext = subtext;
            } else if (label.waiting || isMid) {
              requestedMode = Office3DLabelRenderMode.compact;
              displayTitle = _clipLabelText(label.text, 26);
              displaySubtext = subtext;
            }
          case 'subagent':
            final parentFocused =
                label.sessionId != null &&
                focusedSessionIds.contains(label.sessionId);
            if (hovered || parentFocused || isClose || (isMid && !isNarrow)) {
              requestedMode = Office3DLabelRenderMode.compact;
              displayTitle = _clipLabelText(label.text, 16);
              if (hovered || isClose) {
                displayBubble = bubble;
              }
            } else {
              requestedMode = Office3DLabelRenderMode.dot;
            }
          case 'session':
            final isIdleSession =
                label.mood == 'napping' || label.mood == 'completed';
            if (label.waiting || label.error || label.selected || hovered) {
              requestedMode = Office3DLabelRenderMode.full;
              displayTitle = _formatCompactSessionLabel(label.text, 24);
              if (label.selected || hovered || isClose || !isNarrow) {
                displaySubtext = subtext;
              }
              displayBubble = bubble;
            } else if (isClose) {
              requestedMode = Office3DLabelRenderMode.full;
              displayTitle = _formatCompactSessionLabel(label.text, 22);
              displaySubtext = subtext;
              displayBubble = bubble;
            } else if (isIdleSession) {
              requestedMode = Office3DLabelRenderMode.dot;
            } else if (isMid) {
              requestedMode = Office3DLabelRenderMode.compact;
              displayTitle = _formatCompactSessionLabel(label.text, 18);
              if (label.mood == 'typing' || label.mood == 'thinking') {
                displayBubble = bubble;
                if (!isNarrow) {
                  displaySubtext = subtext;
                }
              }
            } else {
              requestedMode = Office3DLabelRenderMode.compact;
              displayTitle = _formatCompactSessionLabel(label.text, 16);
            }
          default:
            if (hovered || label.waiting || label.error) {
              requestedMode = Office3DLabelRenderMode.compact;
              displayTitle = _clipLabelText(label.text, 22);
              displayBubble = bubble;
            }
        }
    }

    if (requestedMode == null) continue;

    if (requestedMode == Office3DLabelRenderMode.dot) {
      final center = Offset(sx, syBase);
      final dotRect = Rect.fromCenter(
        center: center,
        width: 14.0,
        height: 14.0,
      );
      final coveredByPill =
          label.kind == 'subagent' && occupied.any((r) => r.overlaps(dotRect));
      final overlapsDot = dotCenters.any(
        (c) => (c.dx - sx).abs() < 11.0 && (c.dy - syBase).abs() < 11.0,
      );
      if (coveredByPill || (label.kind != 'session' && overlapsDot)) {
        continue;
      }
      dotCenters.add(center);
      occupied.add(dotRect.inflate(2.0));
      planned.add(
        PlannedOffice3DLabel(
          label: label,
          mode: Office3DLabelRenderMode.dot,
          center: center,
          hitRect: Rect.fromCenter(center: center, width: 28.0, height: 28.0),
          displayTitle: '',
          isHovered: hovered,
          pillWidth: 12.0,
          pillHeight: 12.0,
          dotColor: dotColor ?? const Color(0xff7fd1c7),
        ),
      );
      continue;
    }

    final hasDot = dotColor != null;
    final titleW = displayTitle.length * 7.8 + (hasDot ? 13.0 : 0.0);
    final subW = displaySubtext != null ? displaySubtext.length * 6.4 : 0.0;
    final pillW = math.max(46.0, math.max(titleW, subW) + 18.0);
    final pillH = displaySubtext != null ? 40.0 : 26.0;
    final bubbleW = displayBubble != null
        ? math.max(52.0, displayBubble.length * 7.2 + 18.0)
        : 0.0;
    final footW = math.max(pillW, bubbleW);
    final topExtra = displayBubble != null ? 30.0 : 0.0;

    if (density == OfficeLabelDensity.all) {
      var sy = syBase;
      for (var step = 0; step < 3; step++) {
        final candidate = Rect.fromLTRB(
          sx - footW * 0.5,
          sy - pillH * 0.5 - topExtra,
          sx + footW * 0.5,
          sy + pillH * 0.5,
        );
        if (!occupied.any((r) => r.overlaps(candidate))) {
          occupied.add(candidate);
          break;
        }
        sy -= 26.0;
      }
      final center = Offset(sx, sy);
      planned.add(
        PlannedOffice3DLabel(
          label: label,
          mode: requestedMode,
          center: center,
          hitRect: Rect.fromCenter(
            center: center,
            width: pillW + 8.0,
            height: pillH + 8.0,
          ),
          displayTitle: displayTitle,
          displaySubtext: displaySubtext,
          displayBubble: displayBubble,
          isHovered: hovered,
          pillWidth: pillW,
          pillHeight: pillH,
          dotColor: dotColor,
        ),
      );
      continue;
    }

    final isPriority =
        label.waiting ||
        label.error ||
        hovered ||
        (label.kind == 'session' && label.selected) ||
        hasReactionBubble ||
        (label.kind == 'host' && label.waiting);

    final offsets = isPriority
        ? const [0.0, -28.0]
        : (label.kind == 'session' || label.kind == 'subagent')
        ? const [0.0, -24.0]
        : const [0.0];

    var chosenSy = syBase;
    var placedPill = false;
    Rect? placedRect;
    for (final dy in offsets) {
      final trySy = syBase + dy;
      final candidate = Rect.fromLTRB(
        sx - footW * 0.5,
        trySy - pillH * 0.5 - topExtra,
        sx + footW * 0.5,
        trySy + pillH * 0.5,
      );
      if (!occupied.any((r) => r.overlaps(candidate))) {
        chosenSy = trySy;
        placedPill = true;
        placedRect = candidate;
        break;
      }
    }

    if (placedPill) {
      occupied.add(placedRect!.inflate(3.0));
      final center = Offset(sx, chosenSy);
      planned.add(
        PlannedOffice3DLabel(
          label: label,
          mode: requestedMode,
          center: center,
          hitRect: Rect.fromCenter(
            center: center,
            width: pillW + 8.0,
            height: pillH + 8.0,
          ),
          displayTitle: displayTitle,
          displaySubtext: displaySubtext,
          displayBubble: displayBubble,
          isHovered: hovered,
          pillWidth: pillW,
          pillHeight: pillH,
          dotColor: dotColor,
        ),
      );
    } else if (isPriority) {
      final candidate = Rect.fromLTRB(
        sx - footW * 0.5,
        syBase - pillH * 0.5 - topExtra,
        sx + footW * 0.5,
        syBase + pillH * 0.5,
      );
      occupied.add(candidate.inflate(3.0));
      final center = Offset(sx, syBase);
      planned.add(
        PlannedOffice3DLabel(
          label: label,
          mode: requestedMode,
          center: center,
          hitRect: Rect.fromCenter(
            center: center,
            width: pillW + 8.0,
            height: pillH + 8.0,
          ),
          displayTitle: displayTitle,
          displaySubtext: displaySubtext,
          displayBubble: displayBubble,
          isHovered: hovered,
          pillWidth: pillW,
          pillHeight: pillH,
          dotColor: dotColor,
        ),
      );
    } else if (label.kind == 'session' || label.kind == 'subagent') {
      final center = Offset(sx, syBase);
      final dotRect = Rect.fromCenter(
        center: center,
        width: 14.0,
        height: 14.0,
      );
      dotCenters.add(center);
      occupied.add(dotRect.inflate(2.0));
      planned.add(
        PlannedOffice3DLabel(
          label: label,
          mode: Office3DLabelRenderMode.dot,
          center: center,
          hitRect: Rect.fromCenter(center: center, width: 28.0, height: 28.0),
          displayTitle: '',
          isHovered: hovered,
          pillWidth: 12.0,
          pillHeight: 12.0,
          dotColor: dotColor ?? const Color(0xff7fd1c7),
        ),
      );
    }
  }

  return planned;
}

class Office3DTextureController {
  Office3DTextureController({MethodChannel? channel})
    : _channel = channel ?? const MethodChannel('triage/office_3d_texture');

  final MethodChannel _channel;
  void Function(int frameW, int frameH, List<Office3DProjectedLabel> labels)?
  onLabelsUpdated;
  VoidCallback? onUnavailable;

  Widget buildSurface(int surfaceId) => Texture(textureId: surfaceId);

  Future<int?> create({required int width, required int height}) async {
    _channel.setMethodCallHandler(_handleNativeCall);
    final res = await _channel.invokeMapMethod<String, dynamic>('create', {
      'width': width,
      'height': height,
    });
    if (res == null || res['available'] != true) {
      return null;
    }
    return (res['textureId'] as num?)?.toInt();
  }

  Future<dynamic> _handleNativeCall(MethodCall call) async {
    if (call.method == 'labelsUpdated' && call.arguments is Map) {
      _dispatchLabelsPayload(Map<String, dynamic>.from(call.arguments as Map));
    }
  }

  Future<void> pullLatestLabels() async {
    try {
      final res = await _channel.invokeMapMethod<String, dynamic>(
        'latestLabels',
      );
      if (res != null) {
        _dispatchLabelsPayload(res);
      }
    } on MissingPluginException {
      // Headless or mocked channels may not register latestLabels.
    } on PlatformException {
      // Ignore transient platform fetch errors.
    }
  }

  void _dispatchLabelsPayload(Map<String, dynamic> args) {
    final w = (args['width'] as num?)?.toInt() ?? 0;
    final h = (args['height'] as num?)?.toInt() ?? 0;
    final raw = args['labels']?.toString() ?? '[]';
    try {
      final decoded = jsonDecode(raw);
      if (decoded is List) {
        final labels = [
          for (final item in decoded)
            if (item is Map)
              Office3DProjectedLabel.fromJson(Map<String, dynamic>.from(item)),
        ];
        onLabelsUpdated?.call(w, h, labels);
      }
    } catch (_) {
      // Ignore malformed label payloads during teardown or partial FFI writes.
    }
  }

  Future<void> disposeTexture() async {
    _channel.setMethodCallHandler(null);
    try {
      await _channel.invokeMethod<void>('dispose');
    } on MissingPluginException {
      // Ignore missing platform channel during widget teardown or headless tests.
    } on PlatformException {
      // Ignore transient platform channel teardown errors.
    }
  }

  Future<void> setPaused(bool paused) =>
      _channel.invokeMethod<void>('setPaused', {'paused': paused});

  Future<void> resize(int width, int height) =>
      _channel.invokeMethod<void>('resize', {'width': width, 'height': height});

  Future<void> updateSceneJson(String json) =>
      _channel.invokeMethod<void>('updateState', {'json': json});

  Future<void> orbit(double dx, double dy) =>
      _channel.invokeMethod<void>('orbit', {'dx': dx, 'dy': dy});

  Future<void> zoom(double delta) =>
      _channel.invokeMethod<void>('zoom', {'delta': delta});

  Future<void> resetCamera() => _channel.invokeMethod<void>('resetCamera');

  Future<String?> hitTest({
    required double x,
    required double y,
    required double viewportW,
    required double viewportH,
  }) async {
    try {
      return await _channel.invokeMethod<String>('hitTest', {
        'x': x,
        'y': y,
        'viewportW': viewportW,
        'viewportH': viewportH,
      });
    } on MissingPluginException {
      return null;
    } on PlatformException {
      return null;
    }
  }

  Future<String?> setHover({
    required double x,
    required double y,
    required double viewportW,
    required double viewportH,
  }) async {
    try {
      return await _channel.invokeMethod<String>('setHover', {
        'x': x,
        'y': y,
        'viewportW': viewportW,
        'viewportH': viewportH,
      });
    } on MissingPluginException {
      return null;
    } on PlatformException {
      return null;
    }
  }

  Future<void> clearHover() async {
    try {
      await _channel.invokeMethod<void>('clearHover');
    } on MissingPluginException {
      // Ignore unimplemented channel handlers in older tests or plugins.
    } on PlatformException {
      // Ignore transient platform channel errors.
    }
  }

  Future<void> focusTarget(String targetId) async {
    try {
      await _channel.invokeMethod<void>('focusTarget', {'targetId': targetId});
    } on MissingPluginException {
      // Ignore unimplemented channel handlers in older tests or plugins.
    } on PlatformException {
      // Ignore transient platform channel errors.
    }
  }
}

class Office3DTextureView extends StatefulWidget {
  const Office3DTextureView({
    super.key,
    required this.scene,
    required this.showAmbientLife,
    this.labelDensity = OfficeLabelDensity.smart,
    this.weather = OfficeWeather.clear,
    this.lightsOn = true,
    this.doorOpen = false,
    this.catPetSeq = 0,
    this.dogPetSeq = 0,
    this.cafeBrewSeq = 0,
    required this.resetToken,
    this.focusTargetId,
    this.focusToken = 0,
    required this.onSelectSession,
    required this.onJumpToSession,
    required this.onUnavailable,
    this.controller,
  });

  final VirtualOfficeScene scene;
  final bool showAmbientLife;
  final OfficeLabelDensity labelDensity;
  final OfficeWeather weather;
  final bool lightsOn;
  final bool doorOpen;
  final int catPetSeq;
  final int dogPetSeq;
  final int cafeBrewSeq;
  final int resetToken;
  final String? focusTargetId;
  final int focusToken;
  final ValueChanged<String?> onSelectSession;
  final ValueChanged<String> onJumpToSession;
  final VoidCallback onUnavailable;
  final Office3DTextureController? controller;

  @override
  State<Office3DTextureView> createState() => _Office3DTextureViewState();
}

class _Office3DTextureViewState extends State<Office3DTextureView>
    with WidgetsBindingObserver {
  late final Office3DTextureController _controller;
  int? _textureId;
  bool _initStarted = false;
  bool _disposed = false;
  int _lastWidth = 800;
  int _lastHeight = 520;
  int _frameW = 800;
  int _frameH = 520;
  List<Office3DProjectedLabel> _labels = const [];
  String _lastSceneJson = '';
  double _lastScale = 1.0;
  Timer? _labelSyncTimer;
  String? _hoveredHitId;
  bool _hoverInFlight = false;
  Offset? _lastHoverPos;
  int _lastHoverMs = 0;

  @override
  void initState() {
    super.initState();
    WidgetsBinding.instance.addObserver(this);
    _controller = widget.controller ?? createDefaultOffice3dController();
    _controller.onUnavailable = () {
      if (!mounted || _disposed) return;
      widget.onUnavailable();
    };
    _controller.onLabelsUpdated = (fw, fh, labels) {
      if (!mounted || _disposed) return;
      if (labels.isNotEmpty) {
        _labelSyncTimer?.cancel();
        _labelSyncTimer = null;
      }
      setState(() {
        if (fw > 0 && fh > 0) {
          _frameW = fw;
          _frameH = fh;
        }
        _labels = labels;
      });
    };
  }

  Future<void> _initTexture(int width, int height) async {
    try {
      final id = await _controller.create(width: width, height: height);
      if (!mounted || _disposed) {
        if (id != null) {
          unawaited(_controller.disposeTexture());
        }
        return;
      }
      if (id == null) {
        widget.onUnavailable();
        return;
      }
      setState(() => _textureId = id);
      _pushScene();
      unawaited(_controller.pullLatestLabels());
      _labelSyncTimer?.cancel();
      _labelSyncTimer = Timer(const Duration(milliseconds: 200), () {
        if (mounted && !_disposed && _labels.isEmpty) {
          unawaited(_controller.pullLatestLabels());
        }
      });
    } on MissingPluginException {
      if (mounted && !_disposed) widget.onUnavailable();
    } on PlatformException {
      if (mounted && !_disposed) widget.onUnavailable();
    }
  }

  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    if (_textureId == null) return;
    final pause =
        state == AppLifecycleState.inactive ||
        state == AppLifecycleState.paused ||
        state == AppLifecycleState.hidden;
    unawaited(_controller.setPaused(pause));
  }

  @override
  void didUpdateWidget(covariant Office3DTextureView oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.resetToken != oldWidget.resetToken && _textureId != null) {
      unawaited(_controller.resetCamera());
    }
    _pushScene();
    if ((widget.focusToken != oldWidget.focusToken ||
            widget.focusTargetId != oldWidget.focusTargetId) &&
        widget.focusTargetId != null &&
        _textureId != null) {
      unawaited(_controller.focusTarget(widget.focusTargetId!));
    }
  }

  void _pushScene() {
    if (_textureId == null || _disposed) return;
    final payload = encodeOffice3dSceneJson(
      widget.scene,
      showAmbientLife: widget.showAmbientLife,
      weather: widget.weather,
      lightsOn: widget.lightsOn,
      doorOpen: widget.doorOpen,
      catPetSeq: widget.catPetSeq,
      dogPetSeq: widget.dogPetSeq,
      cafeBrewSeq: widget.cafeBrewSeq,
    );
    if (payload != _lastSceneJson) {
      _lastSceneJson = payload;
      unawaited(_controller.updateSceneJson(payload));
    }
  }

  @override
  void dispose() {
    _disposed = true;
    _labelSyncTimer?.cancel();
    _labelSyncTimer = null;
    WidgetsBinding.instance.removeObserver(this);
    _controller.onLabelsUpdated = null;
    _controller.onUnavailable = null;
    if (_textureId != null) {
      unawaited(_controller.disposeTexture());
    }
    super.dispose();
  }

  String? _hitTestProjectedLabel(Offset localPos, double vw, double vh) {
    final planned = planOffice3dLabelLayout(
      labels: _labels,
      frameWidth: _frameW.toDouble(),
      frameHeight: _frameH.toDouble(),
      viewportSize: Size(vw, vh),
      density: widget.labelDensity,
      hoveredId: _hoveredHitId,
    );
    for (final item in planned) {
      if (item.hitRect.contains(localPos)) {
        final targetId = office3dLabelTargetHitId(item.label);
        if (targetId != null) return targetId;
      }
    }
    return null;
  }

  void _handleHover(Offset localPos, double vw, double vh) {
    if (_textureId == null || _disposed) return;
    final labelHit = _hitTestProjectedLabel(localPos, vw, vh);
    final nowMs = DateTime.now().millisecondsSinceEpoch;
    final movedSmall =
        _lastHoverPos != null &&
        (localPos - _lastHoverPos!).distanceSquared < 9.0 &&
        (nowMs - _lastHoverMs) < 24;
    if (_hoverInFlight || (movedSmall && labelHit == _hoveredHitId)) {
      return;
    }

    _lastHoverPos = localPos;
    _lastHoverMs = nowMs;
    _hoverInFlight = true;
    final px = (localPos.dx / vw) * _frameW;
    final py = (localPos.dy / vh) * _frameH;
    unawaited(() async {
      try {
        final nativeHit = await _controller.setHover(
          x: px,
          y: py,
          viewportW: _frameW.toDouble(),
          viewportH: _frameH.toDouble(),
        );
        final resolved = labelHit ?? nativeHit;
        if (mounted && !_disposed && resolved != _hoveredHitId) {
          setState(() => _hoveredHitId = resolved);
        }
      } finally {
        _hoverInFlight = false;
      }
    }());
  }

  void _handleHoverExit() {
    _lastHoverPos = null;
    if (_hoveredHitId != null && mounted && !_disposed) {
      setState(() => _hoveredHitId = null);
    }
    if (_textureId != null && !_disposed) {
      unawaited(_controller.clearHover());
    }
  }

  @override
  Widget build(BuildContext context) {
    final dpr = MediaQuery.devicePixelRatioOf(context).clamp(1.0, 2.0);
    return LayoutBuilder(
      builder: (context, constraints) {
        final vw = constraints.maxWidth.isFinite
            ? math.max(64.0, constraints.maxWidth)
            : 800.0;
        final vh = constraints.maxHeight.isFinite
            ? math.max(64.0, constraints.maxHeight)
            : 520.0;
        final (targetW, targetH) = clampOffice3dDimensions(vw * dpr, vh * dpr);

        if (!_initStarted) {
          _initStarted = true;
          _lastWidth = targetW;
          _lastHeight = targetH;
          _frameW = targetW;
          _frameH = targetH;
          unawaited(_initTexture(targetW, targetH));
        }

        final tid = _textureId;
        if (tid == null) {
          return const Center(
            child: CircularProgressIndicator(color: Color(0xff7fd1c7)),
          );
        }

        if (targetW != _lastWidth || targetH != _lastHeight) {
          _lastWidth = targetW;
          _lastHeight = targetH;
          unawaited(_controller.resize(targetW, targetH));
        }

        return MouseRegion(
          cursor: _hoveredHitId != null
              ? SystemMouseCursors.click
              : SystemMouseCursors.grab,
          onHover: (event) => _handleHover(event.localPosition, vw, vh),
          onExit: (_) => _handleHoverExit(),
          child: Listener(
            onPointerSignal: (event) {
              if (event is PointerScrollEvent) {
                final delta = (event.scrollDelta.dy * 0.025).clamp(-2.5, 2.5);
                unawaited(_controller.zoom(delta));
              }
            },
            child: GestureDetector(
              behavior: HitTestBehavior.opaque,
              onScaleStart: (_) => _lastScale = 1.0,
              onScaleUpdate: (details) {
                if (details.pointerCount >= 2) {
                  if ((details.scale - _lastScale).abs() > 0.01) {
                    final delta = (_lastScale - details.scale) * 8.0;
                    _lastScale = details.scale;
                    unawaited(_controller.zoom(delta));
                  }
                  return;
                }
                unawaited(
                  _controller.orbit(
                    details.focalPointDelta.dx,
                    details.focalPointDelta.dy,
                  ),
                );
              },
              onTapUp: (details) async {
                final labelHit = _hitTestProjectedLabel(
                  details.localPosition,
                  vw,
                  vh,
                );
                if (labelHit != null) {
                  if (mounted && !_disposed) {
                    widget.onSelectSession(labelHit);
                  }
                  return;
                }
                final px = (details.localPosition.dx / vw) * _frameW;
                final py = (details.localPosition.dy / vh) * _frameH;
                final hit = await _controller.hitTest(
                  x: px,
                  y: py,
                  viewportW: _frameW.toDouble(),
                  viewportH: _frameH.toDouble(),
                );
                if (mounted && !_disposed) {
                  widget.onSelectSession(hit);
                }
              },
              onDoubleTap: () {
                final sel = widget.scene.selectedSessionId;
                if (sel != null) {
                  widget.onJumpToSession(sel);
                }
              },
              child: Stack(
                fit: StackFit.expand,
                children: [
                  _controller.buildSurface(tid),
                  Positioned.fill(
                    child: IgnorePointer(
                      child: CustomPaint(
                        size: Size(vw, vh),
                        painter: _ProjectedLabelsPainter(
                          labels: _labels,
                          frameWidth: _frameW.toDouble(),
                          frameHeight: _frameH.toDouble(),
                          labelDensity: widget.labelDensity,
                          hoveredId: _hoveredHitId,
                        ),
                      ),
                    ),
                  ),
                ],
              ),
            ),
          ),
        );
      },
    );
  }
}

class _ProjectedLabelsPainter extends CustomPainter {
  _ProjectedLabelsPainter({
    required this.labels,
    required this.frameWidth,
    required this.frameHeight,
    required this.labelDensity,
    this.hoveredId,
  });

  final List<Office3DProjectedLabel> labels;
  final double frameWidth;
  final double frameHeight;
  final OfficeLabelDensity labelDensity;
  final String? hoveredId;

  (Color bg, Color border, Color fg) _bubblePalette(
    Office3DProjectedLabel label,
  ) {
    if (label.waiting) {
      return (
        const Color(0xf538270a),
        const Color(0xffffd166),
        const Color(0xfffff2c2),
      );
    }
    if (label.error) {
      return (
        const Color(0xf53a161a),
        const Color(0xffff7b72),
        const Color(0xffffd6d2),
      );
    }
    return switch (label.mood ?? label.kind) {
      'thinking' => (
        const Color(0xf4231c36),
        const Color(0xffd7b8ff),
        const Color(0xfff1e8ff),
      ),
      'subagent' => (
        const Color(0xf4132a27),
        const Color(0xff5fd38d),
        const Color(0xffe2faec),
      ),
      'resident' => (
        const Color(0xf4282016),
        const Color(0xffe2b07d),
        const Color(0xfff7e7d4),
      ),
      'pet' => (
        const Color(0xf4361925),
        const Color(0xffff8fa3),
        const Color(0xffffdfe6),
      ),
      _ => (
        const Color(0xf4111c20),
        const Color(0xff56989f),
        const Color(0xfff2f7f8),
      ),
    };
  }

  @override
  void paint(Canvas canvas, Size size) {
    final planned = planOffice3dLabelLayout(
      labels: labels,
      frameWidth: frameWidth,
      frameHeight: frameHeight,
      viewportSize: size,
      density: labelDensity,
      hoveredId: hoveredId,
    );
    if (planned.isEmpty) return;

    canvas.save();
    canvas.clipRect(Offset.zero & size);
    // Paint lower-priority labels first so waiting/selected session cards layer cleanly on top.
    for (final item in planned.reversed) {
      final label = item.label;
      final center = item.center;
      if (item.mode == Office3DLabelRenderMode.dot) {
        final dotColor = item.dotColor ?? const Color(0xff7fd1c7);
        canvas.drawCircle(
          center.translate(0, 1.0),
          6.0,
          Paint()..color = const Color(0x77000000),
        );
        canvas.drawCircle(
          center,
          6.0,
          Paint()..color = const Color(0xee0d1518),
        );
        canvas.drawCircle(
          center,
          6.0,
          Paint()
            ..color = item.isHovered
                ? const Color(0xff9cf0e4)
                : const Color(0xff4a646a)
            ..style = PaintingStyle.stroke
            ..strokeWidth = item.isHovered ? 1.6 : 1.2,
        );
        canvas.drawCircle(center, 3.8, Paint()..color = dotColor);
        if (item.isHovered) {
          canvas.drawCircle(
            center,
            7.8,
            Paint()
              ..color = const Color(0x889cf0e4)
              ..style = PaintingStyle.stroke
              ..strokeWidth = 1.4,
          );
        }
        continue;
      }

      final isWhiteboard = label.kind == 'whiteboard';
      final isCafe = label.kind == 'cafe';
      final isWindow = label.kind == 'window';
      final dotColor = item.dotColor;
      final hasDot = dotColor != null;
      final titleFg = label.waiting
          ? const Color(0xfffff2c2)
          : label.error
          ? const Color(0xffffd6d2)
          : label.selected || isWhiteboard
          ? const Color(0xffffffff)
          : isCafe
          ? const Color(0xfff5d8ba)
          : isWindow
          ? const Color(0xffd4f0ff)
          : const Color(0xfff2f7f8);

      final titleTp = TextPainter(
        text: TextSpan(
          text: item.displayTitle,
          style: TextStyle(
            fontSize: 13,
            fontWeight: FontWeight.w700,
            color: titleFg,
          ),
        ),
        maxLines: 1,
        textDirection: TextDirection.ltr,
      )..layout();

      TextPainter? subTp;
      final subtext = item.displaySubtext ?? '';
      if (subtext.isNotEmpty) {
        subTp = TextPainter(
          text: TextSpan(
            text: subtext,
            style: TextStyle(
              fontSize: 11,
              fontWeight: FontWeight.w600,
              color: label.waiting
                  ? const Color(0xffffdfa0)
                  : const Color(0xffcfe0e3),
            ),
          ),
          maxLines: 1,
          textDirection: TextDirection.ltr,
        )..layout();
      }

      final measuredContentW = math.max(
        titleTp.width + (hasDot ? 13.0 : 0.0),
        subTp?.width ?? 0.0,
      );
      final pillW = math.max(item.pillWidth, measuredContentW + 18.0);
      final pillH = item.pillHeight;
      final bubbleOffsetY = (pillH * 0.5) + 18.0;

      if (item.displayBubble != null && item.displayBubble!.isNotEmpty) {
        final (bBg, bBorder, bFg) = _bubblePalette(label);
        _paintSpeechBubble(
          canvas,
          item.displayBubble!,
          Offset(center.dx, center.dy - bubbleOffsetY),
          bg: bBg,
          border: bBorder,
          fg: bFg,
        );
      }

      final rrect = RRect.fromRectAndRadius(
        Rect.fromCenter(center: center, width: pillW, height: pillH),
        const Radius.circular(8),
      );
      canvas.drawRRect(
        rrect.shift(const Offset(0, 1.5)),
        Paint()..color = const Color(0x77000000),
      );
      canvas.drawRRect(
        rrect,
        Paint()
          ..color = isCafe
              ? const Color(0xf0211912)
              : isWindow
              ? const Color(0xf0101e26)
              : const Color(0xf00f171a),
      );
      canvas.drawRRect(
        rrect,
        Paint()
          ..color = item.isHovered
              ? const Color(0xff9cf0e4)
              : label.waiting
              ? const Color(0xffffd166)
              : label.error
              ? const Color(0xffff7b72)
              : (label.selected || isWhiteboard)
              ? const Color(0xff7fd1c7)
              : isCafe
              ? const Color(0xffe2b07d)
              : isWindow
              ? const Color(0xff5fa2c2)
              : const Color(0xff4a646a)
          ..style = PaintingStyle.stroke
          ..strokeWidth = item.isHovered ? 1.8 : 1.3,
      );

      final titleRowW = titleTp.width + (hasDot ? 13.0 : 0.0);
      final titleLeft = center.dx - titleRowW * 0.5;
      final titleTop = subTp != null
          ? center.dy - pillH * 0.5 + 4.5
          : center.dy - titleTp.height * 0.5;
      if (hasDot) {
        canvas.drawCircle(
          Offset(titleLeft + 3.5, titleTop + titleTp.height * 0.5),
          3.6,
          Paint()..color = dotColor,
        );
      }
      titleTp.paint(
        canvas,
        Offset(titleLeft + (hasDot ? 11.5 : 0.0), titleTop),
      );
      if (subTp != null) {
        subTp.paint(
          canvas,
          Offset(
            center.dx - subTp.width * 0.5,
            titleTop + titleTp.height + 2.0,
          ),
        );
      }
    }
    canvas.restore();
  }

  void _paintSpeechBubble(
    Canvas canvas,
    String text,
    Offset center, {
    required Color bg,
    required Color border,
    required Color fg,
  }) {
    final tp = TextPainter(
      text: TextSpan(
        text: text,
        style: TextStyle(fontSize: 12, fontWeight: FontWeight.w600, color: fg),
      ),
      maxLines: 1,
      textDirection: TextDirection.ltr,
    )..layout();
    final bw = tp.width + 18;
    const bh = 24.0;
    final rect = Rect.fromCenter(center: center, width: bw, height: bh);
    final rrect = RRect.fromRectAndRadius(rect, const Radius.circular(8));
    canvas.drawRRect(
      rrect.shift(const Offset(0, 1.5)),
      Paint()..color = const Color(0x66000000),
    );
    canvas.drawRRect(rrect, Paint()..color = bg);
    canvas.drawRRect(
      rrect,
      Paint()
        ..color = border
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.3,
    );

    final tail = Path()
      ..moveTo(center.dx - 4.5, rect.bottom - 0.5)
      ..lineTo(center.dx, rect.bottom + 5.0)
      ..lineTo(center.dx + 4.5, rect.bottom - 0.5)
      ..close();
    canvas.drawPath(tail, Paint()..color = bg);
    canvas.drawLine(
      Offset(center.dx - 4.5, rect.bottom),
      Offset(center.dx, rect.bottom + 5.0),
      Paint()
        ..color = border
        ..strokeWidth = 1.3,
    );
    canvas.drawLine(
      Offset(center.dx + 4.5, rect.bottom),
      Offset(center.dx, rect.bottom + 5.0),
      Paint()
        ..color = border
        ..strokeWidth = 1.3,
    );

    tp.paint(
      canvas,
      Offset(center.dx - tp.width / 2, center.dy - tp.height / 2),
    );
  }

  @override
  bool shouldRepaint(covariant _ProjectedLabelsPainter oldDelegate) {
    return oldDelegate.labels != labels ||
        oldDelegate.frameWidth != frameWidth ||
        oldDelegate.frameHeight != frameHeight ||
        oldDelegate.labelDensity != labelDensity ||
        oldDelegate.hoveredId != hoveredId;
  }
}

String encodeOffice3dSceneJson(
  VirtualOfficeScene scene, {
  required bool showAmbientLife,
  OfficeWeather weather = OfficeWeather.clear,
  bool lightsOn = true,
  bool doorOpen = false,
  int catPetSeq = 0,
  int dogPetSeq = 0,
  int cafeBrewSeq = 0,
}) {
  String moodName(OfficeWorkerMood m) => switch (m) {
    OfficeWorkerMood.typing => 'typing',
    OfficeWorkerMood.thinking => 'thinking',
    OfficeWorkerMood.waitingApproval => 'waiting_approval',
    OfficeWorkerMood.napping => 'napping',
    OfficeWorkerMood.completed => 'completed',
    OfficeWorkerMood.errorSpark => 'error_spark',
  };
  String toolName(OfficeToolVisualKind t) => switch (t) {
    OfficeToolVisualKind.read => 'read',
    OfficeToolVisualKind.edit => 'edit',
    OfficeToolVisualKind.execute => 'execute',
    OfficeToolVisualKind.search => 'search',
    OfficeToolVisualKind.think => 'think',
    OfficeToolVisualKind.other => 'other',
  };
  return jsonEncode({
    'sky_phase': scene.skyPhase.name,
    'weather': weather.name,
    'clock_label': scene.formattedClock12h,
    'lights_on': lightsOn,
    'door_open': doorOpen,
    'cat_pet_seq': catPetSeq,
    'dog_pet_seq': dogPetSeq,
    'cafe_brew_seq': cafeBrewSeq,
    'show_ambient_life': showAmbientLife,
    'waiting_approvals': scene.whiteboard.waitingApprovals,
    'active_agents': scene.whiteboard.activeAgents,
    'whiteboard_metrics':
        '${formatCompactTokens(scene.whiteboard.totalTokens)} tok · ${formatUsdMicros(scene.whiteboard.totalCostUsdMicros)} · Tap',
    'desks': [
      for (final d in scene.desks)
        {
          'session_id': d.sessionId,
          'label': d.label,
          'agent_kind': d.agentKind,
          'mood': moodName(d.mood),
          'tool_kind': toolName(d.toolKind),
          'bubble_text': d.bubbleText,
          'status_line': d.statusSubtext,
          'context_fill': d.contextFillFraction,
          'monitor_count': d.monitorCount,
          'active_subagents': d.activeSubagents,
          'desk_x': d.deskPosition.dx,
          'desk_y': d.deskPosition.dy,
          'worker_x': d.workerPosition.dx,
          'worker_y': d.workerPosition.dy,
          'is_selected': d.isSelected,
        },
    ],
    'residents': [
      for (final r in scene.residents)
        {
          'id': r.id,
          'name': r.name,
          'color': r.accentColorValue,
          'x': r.basePosition.dx,
          'y': r.basePosition.dy,
        },
    ],
  });
}
