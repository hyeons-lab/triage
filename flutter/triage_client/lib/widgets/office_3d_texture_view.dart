import 'dart:async';
import 'dart:convert';
import 'dart:math' as math;

import 'package:flutter/foundation.dart'
    show TargetPlatform, defaultTargetPlatform, kIsWeb;
import 'package:flutter/gestures.dart' show PointerScrollEvent;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:triage_client/models/agent_activity.dart';
import 'package:triage_client/models/virtual_office_scene.dart';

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

bool isPlatformOffice3dSupported() {
  return !kIsWeb &&
      (defaultTargetPlatform == TargetPlatform.macOS ||
          defaultTargetPlatform == TargetPlatform.android);
}

(int, int) clampOffice3dDimensions(double rawW, double rawH) {
  const int maxEdge = 1280;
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
    );
  }
}

class Office3DTextureController {
  Office3DTextureController({MethodChannel? channel})
    : _channel = channel ?? const MethodChannel('triage/office_3d_texture');

  final MethodChannel _channel;
  void Function(int frameW, int frameH, List<Office3DProjectedLabel> labels)?
  onLabelsUpdated;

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
    final decoded = jsonDecode(raw);
    if (decoded is List) {
      final labels = [
        for (final item in decoded)
          if (item is Map)
            Office3DProjectedLabel.fromJson(Map<String, dynamic>.from(item)),
      ];
      onLabelsUpdated?.call(w, h, labels);
    }
  }

  Future<void> disposeTexture() async {
    _channel.setMethodCallHandler(null);
    await _channel.invokeMethod<void>('dispose');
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
  }) => _channel.invokeMethod<String>('hitTest', {
    'x': x,
    'y': y,
    'viewportW': viewportW,
    'viewportH': viewportH,
  });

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
    _controller = widget.controller ?? Office3DTextureController();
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
    if ((widget.focusToken != oldWidget.focusToken ||
            widget.focusTargetId != oldWidget.focusTargetId) &&
        widget.focusTargetId != null &&
        _textureId != null) {
      unawaited(_controller.focusTarget(widget.focusTargetId!));
    }
    _pushScene();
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
    if (_textureId != null) {
      unawaited(_controller.disposeTexture());
    }
    super.dispose();
  }

  String? _hitTestProjectedLabel(Offset localPos, double vw, double vh) {
    if (_frameW <= 0 || _frameH <= 0 || _labels.isEmpty) return null;
    final scaleX = vw / _frameW;
    final scaleY = vh / _frameH;
    for (final label in _labels) {
      final sx = label.x * scaleX;
      final sy = label.y * scaleY;
      final dx = (localPos.dx - sx).abs();
      final dy = (localPos.dy - sy).abs();
      if (dx <= 60.0 && dy <= 22.0) {
        if ((label.kind == 'session' || label.kind == 'subagent') &&
            label.sessionId != null) {
          return label.sessionId;
        }
        if (label.kind == 'whiteboard') return kOfficeWhiteboardHitId;
        if (label.kind == 'window') return kOfficeWindowHitId;
        if (label.kind == 'cafe') return kOfficeCafeHitId;
        if (label.kind == 'pet') {
          return label.text == 'Mochi'
              ? kOfficePetCatHitId
              : kOfficePetDogHitId;
        }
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
    final dpr = MediaQuery.devicePixelRatioOf(context).clamp(1.0, 1.5);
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
                if (details.pointerCount >= 2 &&
                    (details.scale - _lastScale).abs() > 0.01) {
                  final delta = (_lastScale - details.scale) * 8.0;
                  _lastScale = details.scale;
                  unawaited(_controller.zoom(delta));
                } else {
                  unawaited(
                    _controller.orbit(
                      details.focalPointDelta.dx,
                      details.focalPointDelta.dy,
                    ),
                  );
                }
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
                  Texture(textureId: tid),
                  Positioned.fill(
                    child: IgnorePointer(
                      child: CustomPaint(
                        size: Size(vw, vh),
                        painter: _ProjectedLabelsPainter(
                          labels: _labels,
                          frameWidth: _frameW.toDouble(),
                          frameHeight: _frameH.toDouble(),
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
    this.hoveredId,
  });

  final List<Office3DProjectedLabel> labels;
  final double frameWidth;
  final double frameHeight;
  final String? hoveredId;

  bool _isHovered(Office3DProjectedLabel label) {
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

  int _priorityScore(Office3DProjectedLabel l) {
    if (l.waiting) return 0;
    if (l.selected) return 1;
    return switch (l.kind) {
      'session' => 2,
      'subagent' => 3,
      'pet' => 4,
      'whiteboard' => 5,
      'host' => 6,
      'resident' => 7,
      'window' => 8,
      'cafe' => 9,
      _ => 10,
    };
  }

  Color? _statusDotColor(Office3DProjectedLabel label) {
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

  (Color bg, Color border, Color fg) _bubblePalette(
    Office3DProjectedLabel label,
  ) {
    if (label.waiting) {
      return (
        const Color(0xe8332711),
        const Color(0xffffc857),
        const Color(0xffffe2a8),
      );
    }
    if (label.error) {
      return (
        const Color(0xe835191c),
        const Color(0xffff7b72),
        const Color(0xffffb8b2),
      );
    }
    return switch (label.mood ?? label.kind) {
      'thinking' => (
        const Color(0xe8211b30),
        const Color(0xffcfa8ff),
        const Color(0xffe9dcff),
      ),
      'subagent' => (
        const Color(0xe8142725),
        const Color(0xff5fd38d),
        const Color(0xffd9f7e6),
      ),
      'resident' => (
        const Color(0xe8241d15),
        const Color(0xffd4a373),
        const Color(0xfff2dfc8),
      ),
      'pet' => (
        const Color(0xe8331a24),
        const Color(0xffff8fa3),
        const Color(0xffffd6df),
      ),
      _ => (
        const Color(0xe8162528),
        const Color(0xff4b878d),
        const Color(0xffe6eded),
      ),
    };
  }

  @override
  void paint(Canvas canvas, Size size) {
    if (frameWidth <= 0 || frameHeight <= 0 || labels.isEmpty) return;
    final scaleX = size.width / frameWidth;
    final scaleY = size.height / frameHeight;

    final sorted = [...labels]
      ..sort((a, b) => _priorityScore(a).compareTo(_priorityScore(b)));

    final placed =
        <
          (
            Office3DProjectedLabel,
            Offset,
            TextPainter,
            TextPainter?,
            bool,
            double,
            double,
          )
        >[];
    final occupied = <Rect>[];

    for (final label in sorted) {
      final sx = label.x * scaleX;
      final syBase = label.y * scaleY;
      if (sx < -40 ||
          sx > size.width + 40 ||
          syBase < -40 ||
          syBase > size.height + 40) {
        continue;
      }

      final isWhiteboard = label.kind == 'whiteboard';
      final isCafe = label.kind == 'cafe';
      final isWindow = label.kind == 'window';
      final maxLen = (isWhiteboard || isWindow) ? 44 : 24;
      final display = label.text.length > maxLen
          ? '${label.text.substring(0, maxLen - 3)}...'
          : label.text;

      final dotColor = _statusDotColor(label);
      final titleFg = label.selected || label.waiting || isWhiteboard
          ? const Color(0xffe6eded)
          : isCafe
          ? const Color(0xffe8ccb0)
          : isWindow
          ? const Color(0xffbde4f4)
          : const Color(0xffb8cbce);

      final titleTp = TextPainter(
        text: TextSpan(
          text: display,
          style: TextStyle(
            fontSize: 11,
            fontWeight: FontWeight.w600,
            color: titleFg,
          ),
        ),
        maxLines: 1,
        textDirection: TextDirection.ltr,
      )..layout();

      TextPainter? subTp;
      final subtext = label.subtext?.trim() ?? '';
      if (subtext.isNotEmpty) {
        subTp = TextPainter(
          text: TextSpan(
            text: subtext,
            style: TextStyle(
              fontSize: 9.5,
              fontWeight: FontWeight.w500,
              color: label.waiting
                  ? const Color(0xfff0cf8a)
                  : const Color(0xff8fa7ab),
            ),
          ),
          maxLines: 1,
          textDirection: TextDirection.ltr,
        )..layout();
      }

      final hasDot = dotColor != null;
      final contentW = math.max(
        titleTp.width + (hasDot ? 11.0 : 0.0),
        subTp?.width ?? 0.0,
      );
      final pillW = contentW + 14.0;
      final pillH = subTp != null ? 31.0 : 20.0;
      final hasBubble = label.bubble != null && label.bubble!.isNotEmpty;
      final totalTopExtra = hasBubble ? 26.0 : 0.0;

      var sy = syBase;
      for (var step = 0; step < 3; step++) {
        final candidate = Rect.fromLTRB(
          sx - pillW * 0.5,
          sy - pillH * 0.5 - totalTopExtra,
          sx + pillW * 0.5,
          sy + pillH * 0.5,
        );
        if (!occupied.any((r) => r.overlaps(candidate))) {
          occupied.add(candidate);
          break;
        }
        sy -= 22.0;
      }

      placed.add((label, Offset(sx, sy), titleTp, subTp, hasDot, pillW, pillH));
    }

    canvas.save();
    canvas.clipRect(Offset.zero & size);
    // Paint lower-priority labels first so waiting/selected session cards layer cleanly on top.
    for (final entry in placed.reversed) {
      final (label, center, titleTp, subTp, hasDot, pillW, pillH) = entry;
      final isWhiteboard = label.kind == 'whiteboard';
      final isCafe = label.kind == 'cafe';
      final isWindow = label.kind == 'window';
      final bubbleOffsetY = (pillH * 0.5) + 15.0;

      if (label.bubble != null && label.bubble!.isNotEmpty) {
        final (bBg, bBorder, bFg) = _bubblePalette(label);
        _paintSpeechBubble(
          canvas,
          label.bubble!,
          Offset(center.dx, center.dy - bubbleOffsetY),
          bg: bBg,
          border: bBorder,
          fg: bFg,
        );
      }

      final rrect = RRect.fromRectAndRadius(
        Rect.fromCenter(center: center, width: pillW, height: pillH),
        const Radius.circular(6),
      );
      canvas.drawRRect(
        rrect.shift(const Offset(0, 1.5)),
        Paint()..color = const Color(0x66000000),
      );
      canvas.drawRRect(
        rrect,
        Paint()
          ..color = isCafe
              ? const Color(0xe01c1610)
              : isWindow
              ? const Color(0xe0101d24)
              : const Color(0xe011191b),
      );
      canvas.drawRRect(
        rrect,
        Paint()
          ..color = _isHovered(label)
              ? const Color(0xff9cf0e4)
              : label.waiting
              ? const Color(0xffffc857)
              : label.error
              ? const Color(0xffff7b72)
              : (label.selected || isWhiteboard)
              ? const Color(0xff7fd1c7)
              : isCafe
              ? const Color(0xffd4a373)
              : isWindow
              ? const Color(0xff4a7b94)
              : const Color(0xff2c3b3f)
          ..style = PaintingStyle.stroke
          ..strokeWidth = _isHovered(label) ? 1.6 : 1.0,
      );

      final titleRowW = titleTp.width + (hasDot ? 11.0 : 0.0);
      final titleLeft = center.dx - titleRowW * 0.5;
      final titleTop = subTp != null
          ? center.dy - pillH * 0.5 + 3.5
          : center.dy - titleTp.height * 0.5;
      if (hasDot) {
        final dotColor = _statusDotColor(label)!;
        canvas.drawCircle(
          Offset(titleLeft + 3.0, titleTop + titleTp.height * 0.5),
          3.0,
          Paint()..color = dotColor,
        );
      }
      titleTp.paint(canvas, Offset(titleLeft + (hasDot ? 9.5 : 0.0), titleTop));
      if (subTp != null) {
        subTp.paint(
          canvas,
          Offset(
            center.dx - subTp.width * 0.5,
            titleTop + titleTp.height + 1.0,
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
        style: TextStyle(
          fontSize: 10.5,
          fontWeight: FontWeight.w600,
          color: fg,
        ),
      ),
      maxLines: 1,
      textDirection: TextDirection.ltr,
    )..layout();
    final bw = tp.width + 14;
    const bh = 19.0;
    final rect = Rect.fromCenter(center: center, width: bw, height: bh);
    final rrect = RRect.fromRectAndRadius(rect, const Radius.circular(7));
    canvas.drawRRect(
      rrect.shift(const Offset(0, 1.5)),
      Paint()..color = const Color(0x55000000),
    );
    canvas.drawRRect(rrect, Paint()..color = bg);
    canvas.drawRRect(
      rrect,
      Paint()
        ..color = border
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.0,
    );

    final tail = Path()
      ..moveTo(center.dx - 4, rect.bottom - 0.5)
      ..lineTo(center.dx, rect.bottom + 4.5)
      ..lineTo(center.dx + 4, rect.bottom - 0.5)
      ..close();
    canvas.drawPath(tail, Paint()..color = bg);
    canvas.drawLine(
      Offset(center.dx - 4, rect.bottom),
      Offset(center.dx, rect.bottom + 4.5),
      Paint()
        ..color = border
        ..strokeWidth = 1.0,
    );
    canvas.drawLine(
      Offset(center.dx + 4, rect.bottom),
      Offset(center.dx, rect.bottom + 4.5),
      Paint()
        ..color = border
        ..strokeWidth = 1.0,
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
