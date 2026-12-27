import 'dart:convert';
import 'dart:js_interop';
import 'dart:ui_web' as ui_web;

import 'package:flutter/widgets.dart';
import 'package:web/web.dart' as web;

import 'office_3d_texture_view.dart'
    show Office3DProjectedLabel, Office3DTextureController;

@JS('window.__triageOfficeWgpu')
external _OfficeWgpuBridge? get _bridge;

extension type _OfficeWgpuCreateResult._(JSObject _) implements JSObject {
  external int get id;
  external String get backend;
  external int get width;
  external int get height;
}

extension type _OfficeWgpuLabelsResult._(JSObject _) implements JSObject {
  external int get width;
  external int get height;
  external String get labels;
}

extension type _OfficeWgpuBridge._(JSObject _) implements JSObject {
  external JSPromise<_OfficeWgpuCreateResult> create(
    web.HTMLCanvasElement canvas,
    int width,
    int height,
    JSFunction onLabels,
    JSFunction onLost,
  );
  external void resize(int id, int width, int height);
  external void updateState(int id, String json);
  external void orbit(int id, double dx, double dy);
  external void zoom(int id, double delta);
  external void resetCamera(int id);
  external void focusTarget(int id, String targetId);
  external String? hitTest(int id, double x, double y, double vw, double vh);
  external String? setHover(int id, double x, double y, double vw, double vh);
  external void clearHover(int id);
  external void setPaused(int id, bool paused);
  external _OfficeWgpuLabelsResult? latestLabels(int id);
  external void dispose(int id);
}

int _nextViewSeq = 1;

Office3DTextureController createDefaultOffice3dController() =>
    Office3DWebController();

class Office3DWebController extends Office3DTextureController {
  int? _instanceId;
  String? _viewType;
  web.HTMLCanvasElement? _canvas;
  bool _disposed = false;

  @override
  Future<int?> create({required int width, required int height}) async {
    final bridge = _bridge;
    if (bridge == null) {
      return null;
    }

    final canvas =
        web.document.createElement('canvas') as web.HTMLCanvasElement;
    canvas.width = width;
    canvas.height = height;
    canvas.style
      ..width = '100%'
      ..height = '100%'
      ..display = 'block'
      ..pointerEvents = 'none';

    final viewType = 'triage-office-3d-canvas-${_nextViewSeq++}';
    ui_web.platformViewRegistry.registerViewFactory(
      viewType,
      (int _) => canvas,
    );

    final onLabels = ((int w, int h, String rawLabels) {
      if (_disposed) return;
      _dispatchLabels(w, h, rawLabels);
    }).toJS;

    final onLost = (() {
      if (_disposed) return;
      onUnavailable?.call();
    }).toJS;

    try {
      final result = await bridge
          .create(canvas, width, height, onLabels, onLost)
          .toDart;
      if (_disposed) {
        bridge.dispose(result.id);
        return null;
      }
      _canvas = canvas;
      _viewType = viewType;
      _instanceId = result.id;
      return result.id;
    } catch (_) {
      return null;
    }
  }

  void _dispatchLabels(int width, int height, String rawLabels) {
    try {
      final decoded = jsonDecode(rawLabels);
      if (decoded is List) {
        final labels = [
          for (final item in decoded)
            if (item is Map)
              Office3DProjectedLabel.fromJson(Map<String, dynamic>.from(item)),
        ];
        onLabelsUpdated?.call(width, height, labels);
      }
    } catch (_) {
      // Ignore malformed label payloads from transient context teardown.
    }
  }

  @override
  Widget buildSurface(int surfaceId) {
    final viewType = _viewType;
    if (viewType == null) {
      return const SizedBox.shrink();
    }
    return HtmlElementView(viewType: viewType);
  }

  @override
  Future<void> pullLatestLabels() async {
    final id = _instanceId;
    final bridge = _bridge;
    if (id == null || bridge == null || _disposed) return;
    try {
      final res = bridge.latestLabels(id);
      if (res != null) {
        _dispatchLabels(res.width, res.height, res.labels);
      }
    } catch (_) {
      // Ignore transient bridge errors.
    }
  }

  @override
  Future<void> disposeTexture() async {
    _disposed = true;
    final id = _instanceId;
    _instanceId = null;
    _canvas = null;
    _viewType = null;
    if (id != null) {
      try {
        _bridge?.dispose(id);
      } catch (_) {
        // Ignore teardown errors if the context was already dropped.
      }
    }
  }

  @override
  Future<void> setPaused(bool paused) async {
    final id = _instanceId;
    if (id == null || _disposed) return;
    try {
      _bridge?.setPaused(id, paused);
    } catch (_) {}
  }

  @override
  Future<void> resize(int width, int height) async {
    final id = _instanceId;
    if (id == null || _disposed) return;
    _canvas?.width = width;
    _canvas?.height = height;
    try {
      _bridge?.resize(id, width, height);
    } catch (_) {}
  }

  @override
  Future<void> updateSceneJson(String json) async {
    final id = _instanceId;
    if (id == null || _disposed) return;
    try {
      _bridge?.updateState(id, json);
    } catch (_) {}
  }

  @override
  Future<void> orbit(double dx, double dy) async {
    final id = _instanceId;
    if (id == null || _disposed) return;
    try {
      _bridge?.orbit(id, dx, dy);
    } catch (_) {}
  }

  @override
  Future<void> zoom(double delta) async {
    final id = _instanceId;
    if (id == null || _disposed) return;
    try {
      _bridge?.zoom(id, delta);
    } catch (_) {}
  }

  @override
  Future<void> resetCamera() async {
    final id = _instanceId;
    if (id == null || _disposed) return;
    try {
      _bridge?.resetCamera(id);
    } catch (_) {}
  }

  @override
  Future<String?> hitTest({
    required double x,
    required double y,
    required double viewportW,
    required double viewportH,
  }) async {
    final id = _instanceId;
    if (id == null || _disposed) return null;
    try {
      return _bridge?.hitTest(id, x, y, viewportW, viewportH);
    } catch (_) {
      return null;
    }
  }

  @override
  Future<String?> setHover({
    required double x,
    required double y,
    required double viewportW,
    required double viewportH,
  }) async {
    final id = _instanceId;
    if (id == null || _disposed) return null;
    try {
      return _bridge?.setHover(id, x, y, viewportW, viewportH);
    } catch (_) {
      return null;
    }
  }

  @override
  Future<void> clearHover() async {
    final id = _instanceId;
    if (id == null || _disposed) return;
    try {
      _bridge?.clearHover(id);
    } catch (_) {}
  }

  @override
  Future<void> focusTarget(String targetId) async {
    final id = _instanceId;
    if (id == null || _disposed) return;
    try {
      _bridge?.focusTarget(id, targetId);
    } catch (_) {}
  }
}
