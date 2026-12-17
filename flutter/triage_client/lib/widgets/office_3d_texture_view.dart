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
    this.bubble,
    required this.x,
    required this.y,
    required this.waiting,
    required this.selected,
    required this.error,
  });

  final String kind;
  final String? sessionId;
  final String text;
  final String? bubble;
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
      bubble: map['bubble']?.toString(),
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
}

class Office3DTextureView extends StatefulWidget {
  const Office3DTextureView({
    super.key,
    required this.scene,
    required this.showAmbientLife,
    this.weather = OfficeWeather.clear,
    required this.resetToken,
    required this.onSelectSession,
    required this.onJumpToSession,
    required this.onUnavailable,
    this.controller,
  });

  final VirtualOfficeScene scene;
  final bool showAmbientLife;
  final OfficeWeather weather;
  final int resetToken;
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
    _pushScene();
  }

  void _pushScene() {
    if (_textureId == null || _disposed) return;
    final payload = encodeOffice3dSceneJson(
      widget.scene,
      showAmbientLife: widget.showAmbientLife,
      weather: widget.weather,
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

        return Listener(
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
                      ),
                    ),
                  ),
                ),
              ],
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
  });

  final List<Office3DProjectedLabel> labels;
  final double frameWidth;
  final double frameHeight;

  @override
  void paint(Canvas canvas, Size size) {
    if (frameWidth <= 0 || frameHeight <= 0 || labels.isEmpty) return;
    final scaleX = size.width / frameWidth;
    final scaleY = size.height / frameHeight;

    canvas.save();
    canvas.clipRect(Offset.zero & size);
    for (final label in labels) {
      final sx = label.x * scaleX;
      final sy = label.y * scaleY;
      if (sx < -40 ||
          sx > size.width + 40 ||
          sy < -40 ||
          sy > size.height + 40) {
        continue;
      }

      if (label.bubble != null && label.bubble!.isNotEmpty) {
        _paintPill(
          canvas,
          label.bubble!,
          Offset(sx, sy - 24),
          bg: label.waiting
              ? const Color(0xe8332711)
              : label.error
              ? const Color(0xe835191c)
              : const Color(0xe81a282c),
          border: label.waiting
              ? const Color(0xffffc857)
              : label.error
              ? const Color(0xffff7b72)
              : const Color(0xff3d6166),
          fg: label.waiting ? const Color(0xffffe2a8) : const Color(0xffe6eded),
        );
      }

      final isWhiteboard = label.kind == 'whiteboard';
      final isCafe = label.kind == 'cafe';
      final display = !isWhiteboard && label.text.length > 22
          ? '${label.text.substring(0, 19)}...'
          : label.text;
      _paintPill(
        canvas,
        display,
        Offset(sx, sy),
        bg: isCafe ? const Color(0xe01c1610) : const Color(0xe011191b),
        border: label.waiting
            ? const Color(0xffffc857)
            : (label.selected || isWhiteboard)
            ? const Color(0xff7fd1c7)
            : isCafe
            ? const Color(0xffd4a373)
            : const Color(0xff2c3b3f),
        fg: label.selected || label.waiting || isWhiteboard
            ? const Color(0xffe6eded)
            : isCafe
            ? const Color(0xffe8ccb0)
            : const Color(0xff9bb0b3),
      );
    }
    canvas.restore();
  }

  void _paintPill(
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
        style: TextStyle(fontSize: 11, fontWeight: FontWeight.w600, color: fg),
      ),
      maxLines: 1,
      textDirection: TextDirection.ltr,
    )..layout();
    final bw = tp.width + 12;
    const bh = 19.0;
    final rrect = RRect.fromRectAndRadius(
      Rect.fromCenter(center: center, width: bw, height: bh),
      const Radius.circular(6),
    );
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
        oldDelegate.frameHeight != frameHeight;
  }
}

String encodeOffice3dSceneJson(
  VirtualOfficeScene scene, {
  required bool showAmbientLife,
  OfficeWeather weather = OfficeWeather.clear,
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
    'show_ambient_life': showAmbientLife,
    'waiting_approvals': scene.whiteboard.waitingApprovals,
    'active_agents': scene.whiteboard.activeAgents,
    'whiteboard_metrics':
        '${formatCompactTokens(scene.whiteboard.totalTokens)} tok  ${formatUsdMicros(scene.whiteboard.totalCostUsdMicros)}',
    'desks': [
      for (final d in scene.desks)
        {
          'session_id': d.sessionId,
          'label': d.label,
          'agent_kind': d.agentKind,
          'mood': moodName(d.mood),
          'tool_kind': toolName(d.toolKind),
          'bubble_text': d.bubbleText,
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
