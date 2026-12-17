import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:triage_client/models/agent_activity.dart';
import 'package:triage_client/models/virtual_office_scene.dart';
import 'package:triage_client/state/agent_activity_store.dart';
import 'package:triage_client/widgets/office_3d_texture_view.dart';

class VirtualOfficeView extends StatefulWidget {
  const VirtualOfficeView({
    super.key,
    required this.store,
    required this.sessionLabelsById,
    this.clock,
    this.enableAnimations,
    this.enable3d,
    this.controller3d,
  });

  final AgentActivityStore store;
  final Map<String, String> sessionLabelsById;
  final DateTime Function()? clock;
  final bool? enableAnimations;
  final bool? enable3d;
  final Office3DTextureController? controller3d;

  @override
  State<VirtualOfficeView> createState() => _VirtualOfficeViewState();
}

class _VirtualOfficeViewState extends State<VirtualOfficeView>
    with SingleTickerProviderStateMixin {
  static const Size _logicalSize = Size(880, 560);

  late final AnimationController _controller;
  final TransformationController _transformController =
      TransformationController();
  final Map<String, Offset> _lerpedWorkerPositions = <String, Offset>{};
  bool _showAmbientLife = true;
  bool _showLiveTicker = true;
  bool _tickerExpanded = true;
  bool _native3dUnavailable = false;
  bool _showWhiteboardCard = false;
  OfficeWeather _weather = OfficeWeather.clear;
  int _cameraResetToken = 0;

  bool _canAttempt3d() {
    if (widget.enable3d == false || _native3dUnavailable) {
      return false;
    }
    return widget.enable3d ?? isPlatformOffice3dSupported();
  }

  bool _shouldAnimate(BuildContext context) {
    return widget.enableAnimations ?? !MediaQuery.disableAnimationsOf(context);
  }

  @override
  void initState() {
    super.initState();
    _controller = AnimationController(
      vsync: this,
      duration: const Duration(seconds: 12),
    );
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _syncAnimationState();
  }

  @override
  void didUpdateWidget(covariant VirtualOfficeView oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.enableAnimations != widget.enableAnimations) {
      _syncAnimationState();
    }
  }

  void _syncAnimationState() {
    final animate = _shouldAnimate(context);
    if (animate) {
      if (!_controller.isAnimating) {
        _controller.repeat();
      }
    } else if (_controller.isAnimating) {
      _controller.stop();
    }
  }

  @override
  void dispose() {
    _controller.dispose();
    _transformController.dispose();
    super.dispose();
  }

  Map<String, Offset> _resolveWorkerPositions(
    VirtualOfficeScene scene, {
    required bool animate,
  }) {
    final activeIds = <String>{for (final d in scene.desks) d.sessionId};
    _lerpedWorkerPositions.removeWhere((id, _) => !activeIds.contains(id));

    for (final desk in scene.desks) {
      final prev = _lerpedWorkerPositions[desk.sessionId];
      if (!animate || prev == null) {
        _lerpedWorkerPositions[desk.sessionId] = desk.workerPosition;
      } else {
        final dist = (desk.workerPosition - prev).distance;
        if (dist < 0.002) {
          _lerpedWorkerPositions[desk.sessionId] = desk.workerPosition;
        } else {
          _lerpedWorkerPositions[desk.sessionId] = Offset.lerp(
            prev,
            desk.workerPosition,
            0.16,
          )!;
        }
      }
    }
    return _lerpedWorkerPositions;
  }

  void _handleCanvasTap(VirtualOfficeScene scene, Offset localPosition) {
    final normalized = Offset(
      (localPosition.dx / _logicalSize.width).clamp(0.0, 1.0),
      (localPosition.dy / _logicalSize.height).clamp(0.0, 1.0),
    );
    final hit = scene.hitTestSession(normalized);
    widget.store.dispatch(AgentOfficeSessionSelected(hit));
  }

  void _handleCanvasDoubleTap(VirtualOfficeScene scene) {
    final selected = scene.selectedDesk;
    if (selected != null) {
      widget.store.dispatch(
        AgentActivityJumpToSessionRequested(selected.sessionId),
      );
    }
  }

  void _resetZoom() {
    setState(() {
      _cameraResetToken++;
    });
    _transformController.value = Matrix4.identity();
  }

  @override
  Widget build(BuildContext context) {
    final animate = _shouldAnimate(context);
    return ValueListenableBuilder<AgentActivityState>(
      valueListenable: widget.store,
      builder: (context, state, _) {
        final now = (widget.clock ?? DateTime.now)();
        final scene = buildVirtualOfficeScene(
          state: state,
          sessionLabelsById: widget.sessionLabelsById,
          now: now,
          showAmbientLife: _showAmbientLife,
        );
        final selectedDesk = scene.selectedDesk;
        final waitingDesk = scene.desks
            .where((d) => d.mood == OfficeWorkerMood.waitingApproval)
            .firstOrNull;
        final canUse3d = _canAttempt3d();
        final show3d =
            canUse3d && state.officeRenderMode == OfficeRenderMode.mode3d;

        return Container(
          color: const Color(0xff1b1917),
          child: LayoutBuilder(
            builder: (context, box) {
              final tickerTop = box.maxWidth >= 900 ? 10.0 : 48.0;
              return Stack(
                children: [
                  Positioned.fill(
                    child: show3d
                        ? Office3DTextureView(
                            scene: scene,
                            showAmbientLife: _showAmbientLife,
                            weather: _weather,
                            resetToken: _cameraResetToken,
                            controller: widget.controller3d,
                            onSelectSession: (id) {
                              if (id == kOfficeWhiteboardHitId) {
                                widget.store.dispatch(
                                  const AgentOfficeSessionSelected(null),
                                );
                                if (mounted) {
                                  setState(() => _showWhiteboardCard = true);
                                }
                                return;
                              }
                              if (_showWhiteboardCard && mounted) {
                                setState(() => _showWhiteboardCard = false);
                              }
                              widget.store.dispatch(
                                AgentOfficeSessionSelected(id),
                              );
                            },
                            onJumpToSession: (id) => widget.store.dispatch(
                              AgentActivityJumpToSessionRequested(id),
                            ),
                            onUnavailable: () {
                              if (mounted) {
                                setState(() => _native3dUnavailable = true);
                              }
                            },
                          )
                        : LayoutBuilder(
                            builder: (context, constraints) {
                              return InteractiveViewer(
                                transformationController: _transformController,
                                minScale: 0.8,
                                maxScale: 2.8,
                                boundaryMargin: const EdgeInsets.all(64),
                                child: SizedBox(
                                  width: constraints.maxWidth,
                                  height: constraints.maxHeight,
                                  child: Center(
                                    child: FittedBox(
                                      fit: BoxFit.contain,
                                      child: SizedBox(
                                        width: _logicalSize.width,
                                        height: _logicalSize.height,
                                        child: GestureDetector(
                                          behavior: HitTestBehavior.opaque,
                                          onTapUp: (details) =>
                                              _handleCanvasTap(
                                                scene,
                                                details.localPosition,
                                              ),
                                          onDoubleTap: () =>
                                              _handleCanvasDoubleTap(scene),
                                          child: AnimatedBuilder(
                                            animation: _controller,
                                            builder: (context, _) {
                                              final phase = animate
                                                  ? _controller.value
                                                  : 0.25;
                                              final workerPositions =
                                                  _resolveWorkerPositions(
                                                    scene,
                                                    animate: animate,
                                                  );
                                              return CustomPaint(
                                                size: _logicalSize,
                                                painter: _VirtualOfficePainter(
                                                  scene: scene,
                                                  phase: phase,
                                                  workerPositions:
                                                      workerPositions,
                                                  showAmbientLife:
                                                      _showAmbientLife,
                                                ),
                                              );
                                            },
                                          ),
                                        ),
                                      ),
                                    ),
                                  ),
                                ),
                              );
                            },
                          ),
                  ),
                  Positioned(
                    top: 10,
                    right: 12,
                    child: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        if (canUse3d) ...[
                          _OfficeOverlayChip(
                            icon: show3d
                                ? Icons.view_in_ar
                                : Icons.layers_outlined,
                            label: show3d ? '3D' : '2D',
                            active: show3d,
                            onTap: () => widget.store.dispatch(
                              AgentOfficeRenderModeSelected(
                                show3d
                                    ? OfficeRenderMode.mode2d
                                    : OfficeRenderMode.mode3d,
                              ),
                            ),
                          ),
                          const SizedBox(width: 6),
                        ],
                        if (show3d) ...[
                          _OfficeOverlayChip(
                            icon: switch (_weather) {
                              OfficeWeather.clear => Icons.wb_sunny_outlined,
                              OfficeWeather.clouds => Icons.cloud_outlined,
                              OfficeWeather.rain => Icons.grain,
                            },
                            label: _weather.label,
                            active: _weather != OfficeWeather.clear,
                            onTap: () =>
                                setState(() => _weather = _weather.next),
                          ),
                          const SizedBox(width: 6),
                        ],
                        _OfficeOverlayChip(
                          icon: Icons.analytics_outlined,
                          label: 'Board',
                          active: _showWhiteboardCard,
                          onTap: () {
                            if (!_showWhiteboardCard) {
                              widget.store.dispatch(
                                const AgentOfficeSessionSelected(null),
                              );
                            }
                            setState(
                              () => _showWhiteboardCard = !_showWhiteboardCard,
                            );
                          },
                        ),
                        const SizedBox(width: 6),
                        _OfficeOverlayChip(
                          icon: Icons.bolt_outlined,
                          label: 'Live',
                          active: _showLiveTicker,
                          onTap: () => setState(
                            () => _showLiveTicker = !_showLiveTicker,
                          ),
                        ),
                        const SizedBox(width: 6),
                        _OfficeOverlayChip(
                          icon: Icons.pets_outlined,
                          label: _showAmbientLife
                              ? 'Ambient On'
                              : 'Ambient Off',
                          active: _showAmbientLife,
                          onTap: () => setState(
                            () => _showAmbientLife = !_showAmbientLife,
                          ),
                        ),
                        const SizedBox(width: 6),
                        _OfficeOverlayButton(
                          tooltip: 'Reset office zoom',
                          icon: Icons.center_focus_strong,
                          onTap: _resetZoom,
                        ),
                      ],
                    ),
                  ),
                  if (_showLiveTicker &&
                      (state.events.isNotEmpty || scene.desks.isNotEmpty))
                    Positioned(
                      top: tickerTop,
                      left: 12,
                      child: ConstrainedBox(
                        constraints: const BoxConstraints(maxWidth: 320),
                        child: _LiveOfficeTicker(
                          scene: scene,
                          events: state.events.take(3).toList(),
                          sessionLabelsById: widget.sessionLabelsById,
                          expanded: _tickerExpanded,
                          onToggleExpanded: () => setState(
                            () => _tickerExpanded = !_tickerExpanded,
                          ),
                          onSelectSession: (sessionId) {
                            setState(() => _showWhiteboardCard = false);
                            widget.store.dispatch(
                              AgentOfficeSessionSelected(sessionId),
                            );
                          },
                        ),
                      ),
                    ),
                  if (scene.desks.isEmpty && !_showWhiteboardCard)
                    Positioned(
                      left: 12,
                      bottom: 12,
                      child: Container(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 10,
                          vertical: 6,
                        ),
                        decoration: BoxDecoration(
                          color: const Color(0xe6141d20),
                          borderRadius: BorderRadius.circular(8),
                          border: Border.all(color: const Color(0xff2a363a)),
                        ),
                        child: const Text(
                          'Office is quiet. Start an agent session to assign a desk.',
                          style: TextStyle(
                            fontSize: 11,
                            color: Color(0xff9bb0b3),
                          ),
                        ),
                      ),
                    ),
                  if (selectedDesk == null &&
                      waitingDesk != null &&
                      !_showWhiteboardCard)
                    Positioned(
                      left: 12,
                      bottom: 12,
                      child: _WaitingApprovalBanner(
                        waitingCount: scene.whiteboard.waitingApprovals,
                        firstSessionLabel: waitingDesk.label,
                        onSelectWaiting: () => widget.store.dispatch(
                          AgentOfficeSessionSelected(waitingDesk.sessionId),
                        ),
                        onReviewNow: () => widget.store.dispatch(
                          AgentActivityJumpToSessionRequested(
                            waitingDesk.sessionId,
                          ),
                        ),
                      ),
                    ),
                  if (selectedDesk != null)
                    Positioned(
                      left: 12,
                      right: 12,
                      bottom: 12,
                      child: Align(
                        alignment: Alignment.bottomLeft,
                        child: ConstrainedBox(
                          constraints: const BoxConstraints(maxWidth: 460),
                          child: _DeskInspectorCard(
                            desk: selectedDesk,
                            onClose: () => widget.store.dispatch(
                              const AgentOfficeSessionSelected(null),
                            ),
                            onJumpToSession: () => widget.store.dispatch(
                              AgentActivityJumpToSessionRequested(
                                selectedDesk.sessionId,
                              ),
                            ),
                          ),
                        ),
                      ),
                    )
                  else if (_showWhiteboardCard)
                    Positioned(
                      left: 12,
                      right: 12,
                      bottom: 12,
                      child: Align(
                        alignment: Alignment.bottomLeft,
                        child: ConstrainedBox(
                          constraints: const BoxConstraints(maxWidth: 480),
                          child: _WhiteboardBreakdownCard(
                            scene: scene,
                            onClose: () =>
                                setState(() => _showWhiteboardCard = false),
                            onSelectDesk: (sessionId) {
                              setState(() => _showWhiteboardCard = false);
                              widget.store.dispatch(
                                AgentOfficeSessionSelected(sessionId),
                              );
                            },
                            onJumpToSession: (sessionId) =>
                                widget.store.dispatch(
                                  AgentActivityJumpToSessionRequested(
                                    sessionId,
                                  ),
                                ),
                          ),
                        ),
                      ),
                    ),
                ],
              );
            },
          ),
        );
      },
    );
  }
}

class _OfficeOverlayChip extends StatelessWidget {
  const _OfficeOverlayChip({
    required this.icon,
    required this.label,
    required this.active,
    required this.onTap,
  });

  final IconData icon;
  final String label;
  final bool active;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    return Material(
      color: active ? const Color(0xe61c2e31) : const Color(0xe6141d20),
      borderRadius: BorderRadius.circular(16),
      child: InkWell(
        onTap: onTap,
        borderRadius: BorderRadius.circular(16),
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(16),
            border: Border.all(
              color: active ? const Color(0xff42837d) : const Color(0xff2c383b),
            ),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(
                icon,
                size: 14,
                color: active
                    ? const Color(0xff7fd1c7)
                    : const Color(0xff8a999b),
              ),
              const SizedBox(width: 5),
              Text(
                label,
                style: TextStyle(
                  fontSize: 11,
                  fontWeight: FontWeight.w600,
                  color: active
                      ? const Color(0xffe6eded)
                      : const Color(0xff9aa6a8),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _OfficeOverlayButton extends StatelessWidget {
  const _OfficeOverlayButton({
    required this.tooltip,
    required this.icon,
    required this.onTap,
  });

  final String tooltip;
  final IconData icon;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    return Tooltip(
      message: tooltip,
      child: Material(
        color: const Color(0xe6141d20),
        borderRadius: BorderRadius.circular(16),
        child: InkWell(
          onTap: onTap,
          borderRadius: BorderRadius.circular(16),
          child: Container(
            padding: const EdgeInsets.all(6),
            decoration: BoxDecoration(
              borderRadius: BorderRadius.circular(16),
              border: Border.all(color: const Color(0xff2c383b)),
            ),
            child: Icon(icon, size: 15, color: const Color(0xffc9d6d8)),
          ),
        ),
      ),
    );
  }
}

class _WaitingApprovalBanner extends StatelessWidget {
  const _WaitingApprovalBanner({
    required this.waitingCount,
    required this.firstSessionLabel,
    required this.onSelectWaiting,
    required this.onReviewNow,
  });

  final int waitingCount;
  final String firstSessionLabel;
  final VoidCallback onSelectWaiting;
  final VoidCallback onReviewNow;

  @override
  Widget build(BuildContext context) {
    return Material(
      color: const Color(0xf21e2524),
      borderRadius: BorderRadius.circular(10),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(10),
          border: Border.all(color: const Color(0xffffc857)),
        ),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Icon(
              Icons.notifications_active_outlined,
              size: 16,
              color: Color(0xffffc857),
            ),
            const SizedBox(width: 8),
            InkWell(
              onTap: onSelectWaiting,
              child: Text(
                waitingCount == 1
                    ? '$firstSessionLabel wants approval'
                    : '$waitingCount agents waiting ($firstSessionLabel)',
                style: const TextStyle(
                  fontSize: 12,
                  fontWeight: FontWeight.w600,
                  color: Color(0xffffe2a8),
                ),
              ),
            ),
            const SizedBox(width: 10),
            FilledButton.tonal(
              style: FilledButton.styleFrom(
                visualDensity: VisualDensity.compact,
                backgroundColor: const Color(0xffffc857),
                foregroundColor: Colors.black,
                padding: const EdgeInsets.symmetric(
                  horizontal: 10,
                  vertical: 4,
                ),
              ),
              onPressed: onReviewNow,
              child: const Text(
                'Review',
                style: TextStyle(fontSize: 11, fontWeight: FontWeight.w700),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _DeskInspectorCard extends StatelessWidget {
  const _DeskInspectorCard({
    required this.desk,
    required this.onClose,
    required this.onJumpToSession,
  });

  final OfficeDeskNode desk;
  final VoidCallback onClose;
  final VoidCallback onJumpToSession;

  @override
  Widget build(BuildContext context) {
    final isWaiting = desk.mood == OfficeWorkerMood.waitingApproval;
    final (stateLabel, stateColor) = switch (desk.mood) {
      OfficeWorkerMood.waitingApproval => (
        'Waiting Approval',
        const Color(0xffffc857),
      ),
      OfficeWorkerMood.typing => (
        desk.currentTool != null
            ? 'Running ${desk.currentTool}'
            : 'Running tool',
        const Color(0xff7fd1c7),
      ),
      OfficeWorkerMood.thinking => ('Thinking', const Color(0xff5fd38d)),
      OfficeWorkerMood.errorSpark => ('Tool Error', const Color(0xffff7b72)),
      OfficeWorkerMood.completed => ('Completed', const Color(0xff9aa6a8)),
      OfficeWorkerMood.napping => ('Idle', const Color(0xff7f8b8d)),
    };

    return Material(
      color: const Color(0xf5131b1e),
      borderRadius: BorderRadius.circular(10),
      child: Container(
        padding: const EdgeInsets.all(12),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(10),
          border: Border.all(
            color: isWaiting
                ? const Color(0xffffc857)
                : const Color(0xff3c7570),
          ),
        ),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                Expanded(
                  child: Row(
                    children: [
                      Flexible(
                        child: Text(
                          desk.label,
                          maxLines: 1,
                          overflow: TextOverflow.ellipsis,
                          style: const TextStyle(
                            fontSize: 13,
                            fontWeight: FontWeight.w700,
                            color: Color(0xffe6eded),
                          ),
                        ),
                      ),
                      if (desk.agentKind != null) ...[
                        const SizedBox(width: 6),
                        Container(
                          padding: const EdgeInsets.symmetric(
                            horizontal: 6,
                            vertical: 2,
                          ),
                          decoration: BoxDecoration(
                            color: const Color(0xff222d30),
                            borderRadius: BorderRadius.circular(4),
                          ),
                          child: Text(
                            desk.agentKind!,
                            style: const TextStyle(
                              fontSize: 10,
                              color: Color(0xff9bb0b3),
                            ),
                          ),
                        ),
                      ],
                    ],
                  ),
                ),
                const SizedBox(width: 8),
                IconButton(
                  tooltip: 'Close inspector',
                  iconSize: 16,
                  padding: EdgeInsets.zero,
                  constraints: const BoxConstraints(
                    minWidth: 26,
                    minHeight: 26,
                  ),
                  onPressed: onClose,
                  icon: const Icon(Icons.close, color: Color(0xff8e9b9d)),
                ),
              ],
            ),
            const SizedBox(height: 4),
            Wrap(
              spacing: 8,
              runSpacing: 4,
              crossAxisAlignment: WrapCrossAlignment.center,
              children: [
                Text(
                  stateLabel,
                  style: TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w700,
                    color: stateColor,
                  ),
                ),
                Text(
                  '${desk.model ?? 'model pending'}  |  ${formatCompactTokens(desk.totalTokens)} tok  |  ${formatUsdMicros(desk.estimatedCostUsdMicros)}',
                  style: const TextStyle(
                    fontSize: 11,
                    color: Color(0xff9aa6a8),
                  ),
                ),
              ],
            ),
            if (desk.activeSubagents.isNotEmpty) ...[
              const SizedBox(height: 6),
              Wrap(
                spacing: 6,
                runSpacing: 4,
                children: [
                  for (final sub in desk.activeSubagents.take(4))
                    Container(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 6,
                        vertical: 2,
                      ),
                      decoration: BoxDecoration(
                        color: const Color(0xff242b24),
                        borderRadius: BorderRadius.circular(4),
                        border: Border.all(color: const Color(0xff4c573c)),
                      ),
                      child: Text(
                        sub,
                        style: const TextStyle(
                          fontSize: 10,
                          color: Color(0xffffd88a),
                        ),
                      ),
                    ),
                ],
              ),
            ],
            const SizedBox(height: 8),
            Row(
              children: [
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      LinearProgressIndicator(
                        value: desk.contextFillFraction,
                        minHeight: 5,
                        backgroundColor: const Color(0xff222b2e),
                        valueColor: AlwaysStoppedAnimation<Color>(
                          desk.contextFillFraction > 0.85
                              ? const Color(0xffffc857)
                              : const Color(0xff7fd1c7),
                        ),
                      ),
                      const SizedBox(height: 3),
                      Text(
                        desk.contextWindowTokens > 0
                            ? 'Context ${formatCompactTokens(desk.contextUsedTokens)} / ${formatCompactTokens(desk.contextWindowTokens)} (${desk.monitorCount} monitors)'
                            : '${desk.monitorCount} monitor${desk.monitorCount == 1 ? '' : 's'}',
                        style: const TextStyle(
                          fontSize: 10,
                          color: Color(0xff8e9b9d),
                        ),
                      ),
                    ],
                  ),
                ),
                const SizedBox(width: 12),
                FilledButton.tonal(
                  style: FilledButton.styleFrom(
                    visualDensity: VisualDensity.compact,
                    backgroundColor: isWaiting
                        ? const Color(0xffffc857)
                        : const Color(0xff223236),
                    foregroundColor: isWaiting
                        ? Colors.black
                        : const Color(0xffe6eded),
                    padding: const EdgeInsets.symmetric(
                      horizontal: 12,
                      vertical: 6,
                    ),
                  ),
                  onPressed: onJumpToSession,
                  child: Text(
                    isWaiting ? 'Review Approval' : 'Jump to Terminal',
                    style: const TextStyle(
                      fontSize: 11,
                      fontWeight: FontWeight.w700,
                    ),
                  ),
                ),
              ],
            ),
            if (desk.recentEvents.isNotEmpty) ...[
              const SizedBox(height: 8),
              const Divider(height: 1, color: Color(0xff232c2f)),
              const SizedBox(height: 6),
              for (final event in desk.recentEvents.take(2))
                Padding(
                  padding: const EdgeInsets.only(bottom: 2),
                  child: Text(
                    '${formatTimestampHms(event.timestampMs)}  ${event.summary}',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      fontSize: 10,
                      color: Color(0xff9eb0b3),
                    ),
                  ),
                ),
            ],
          ],
        ),
      ),
    );
  }
}

class _WhiteboardBreakdownCard extends StatelessWidget {
  const _WhiteboardBreakdownCard({
    required this.scene,
    required this.onClose,
    required this.onSelectDesk,
    required this.onJumpToSession,
  });

  final VirtualOfficeScene scene;
  final VoidCallback onClose;
  final ValueChanged<String> onSelectDesk;
  final ValueChanged<String> onJumpToSession;

  @override
  Widget build(BuildContext context) {
    final wb = scene.whiteboard;
    return Material(
      color: const Color(0xf41a1816),
      borderRadius: BorderRadius.circular(12),
      elevation: 8,
      child: Container(
        padding: const EdgeInsets.all(12),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(12),
          border: Border.all(color: const Color(0xff7fd1c7), width: 1.1),
        ),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            Row(
              children: [
                const Icon(
                  Icons.analytics_outlined,
                  size: 16,
                  color: Color(0xff7fd1c7),
                ),
                const SizedBox(width: 6),
                const Expanded(
                  child: Text(
                    'Office Whiteboard',
                    style: TextStyle(
                      fontSize: 13,
                      fontWeight: FontWeight.w700,
                      color: Color(0xfff2ede6),
                    ),
                  ),
                ),
                IconButton(
                  tooltip: 'Close whiteboard',
                  iconSize: 16,
                  padding: EdgeInsets.zero,
                  constraints: const BoxConstraints(
                    minWidth: 26,
                    minHeight: 26,
                  ),
                  onPressed: onClose,
                  icon: const Icon(Icons.close, color: Color(0xffa69e94)),
                ),
              ],
            ),
            const SizedBox(height: 4),
            Text(
              'Active ${wb.activeAgents}  |  Waiting ${wb.waitingApprovals}  |  '
              '${formatCompactTokens(wb.totalTokens)} tok  |  '
              '${formatUsdMicros(wb.totalCostUsdMicros)}',
              style: const TextStyle(fontSize: 11, color: Color(0xffc9c0b5)),
            ),
            if (scene.desks.isNotEmpty) ...[
              const SizedBox(height: 8),
              const Divider(height: 1, color: Color(0xff2e2a26)),
              const SizedBox(height: 6),
              for (final desk in scene.desks.take(4))
                Padding(
                  padding: const EdgeInsets.only(bottom: 4),
                  child: InkWell(
                    borderRadius: BorderRadius.circular(6),
                    onTap: () => onSelectDesk(desk.sessionId),
                    child: Padding(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 4,
                        vertical: 3,
                      ),
                      child: Row(
                        children: [
                          Expanded(
                            child: Text(
                              desk.label,
                              maxLines: 1,
                              overflow: TextOverflow.ellipsis,
                              style: const TextStyle(
                                fontSize: 11,
                                fontWeight: FontWeight.w600,
                                color: Color(0xffe6dfd5),
                              ),
                            ),
                          ),
                          const SizedBox(width: 8),
                          Text(
                            '${formatCompactTokens(desk.totalTokens)} tok  '
                            '${formatUsdMicros(desk.estimatedCostUsdMicros)}',
                            style: const TextStyle(
                              fontSize: 10,
                              color: Color(0xff9bb0b3),
                            ),
                          ),
                          const SizedBox(width: 6),
                          GestureDetector(
                            onTap: () => onJumpToSession(desk.sessionId),
                            child: const Icon(
                              Icons.open_in_new,
                              size: 13,
                              color: Color(0xff7fd1c7),
                            ),
                          ),
                        ],
                      ),
                    ),
                  ),
                ),
            ],
          ],
        ),
      ),
    );
  }
}

class _VirtualOfficePainter extends CustomPainter {
  _VirtualOfficePainter({
    required this.scene,
    required this.phase,
    required this.workerPositions,
    required this.showAmbientLife,
  });

  final VirtualOfficeScene scene;
  final double phase;
  final Map<String, Offset> workerPositions;
  final bool showAmbientLife;

  @override
  void paint(Canvas canvas, Size size) {
    final w = size.width;
    final h = size.height;
    final wallBottom = h * 0.22;

    _paintFloorAndWall(canvas, w, h, wallBottom);
    _paintSkyWindow(canvas, Rect.fromLTWH(28, 18, 405, wallBottom - 28));
    _paintWallClock(canvas, Offset(468, wallBottom * 0.50), 21);
    _paintWhiteboard(canvas, Rect.fromLTWH(510, 18, w - 538, wallBottom - 26));
    _paintCoffeeCorner(canvas, Offset(w * 0.88, h * 0.28));
    _paintPlant(canvas, Offset(w * 0.94, h * 0.42), 1.0);
    _paintPlant(canvas, Offset(36, h * 0.30), 0.95);
    _paintApprovalLounge(canvas, w, h);

    if (showAmbientLife) {
      _paintOfficeCat(canvas, w, h);
      for (var i = 0; i < scene.residents.length; i++) {
        _paintResident(canvas, scene.residents[i], w, h, i);
      }
    }

    // Paint desks back-to-front by vertical screen coordinate for clean depth.
    final sortedDesks = scene.desks.toList()
      ..sort((a, b) => a.deskPosition.dy.compareTo(b.deskPosition.dy));
    for (final desk in sortedDesks) {
      final wp = workerPositions[desk.sessionId] ?? desk.workerPosition;
      _paintDeskStation(canvas, desk, wp, w, h);
    }
  }

  void _paintFloorAndWall(
    Canvas canvas,
    double w,
    double h,
    double wallBottom,
  ) {
    canvas.drawRect(
      Rect.fromLTWH(0, 0, w, wallBottom),
      Paint()..color = const Color(0xff1b2528),
    );
    canvas.drawRect(
      Rect.fromLTWH(0, wallBottom, w, h - wallBottom),
      Paint()..color = const Color(0xff131b1e),
    );

    final tilePaint = Paint()
      ..color = const Color(0xff192428)
      ..strokeWidth = 1;
    const step = 44.0;
    for (double x = -h; x < w + h; x += step) {
      canvas.drawLine(
        Offset(x, wallBottom),
        Offset(x + (h - wallBottom) * 0.55, h),
        tilePaint,
      );
      canvas.drawLine(
        Offset(x, wallBottom),
        Offset(x - (h - wallBottom) * 0.55, h),
        tilePaint,
      );
    }

    // Baseboard divider along the back wall.
    canvas.drawRect(
      Rect.fromLTWH(0, wallBottom - 5, w, 6),
      Paint()..color = const Color(0xff2c3b3f),
    );
  }

  void _paintSkyWindow(Canvas canvas, Rect rect) {
    final (topColor, bottomColor) = switch (scene.skyPhase) {
      OfficeSkyPhase.dawn => (const Color(0xff2a3556), const Color(0xff8c6375)),
      OfficeSkyPhase.day => (const Color(0xff2b5b84), const Color(0xff679bc2)),
      OfficeSkyPhase.sunset => (
        const Color(0xff35284c),
        const Color(0xffb86b52),
      ),
      OfficeSkyPhase.night => (
        const Color(0xff0b1220),
        const Color(0xff192742),
      ),
    };

    final skyPaint = Paint()
      ..shader = LinearGradient(
        begin: Alignment.topCenter,
        end: Alignment.bottomCenter,
        colors: [topColor, bottomColor],
      ).createShader(rect);

    final rrect = RRect.fromRectAndRadius(rect, const Radius.circular(6));
    canvas.save();
    canvas.clipRRect(rrect);
    canvas.drawRect(rect, skyPaint);

    if (scene.skyPhase == OfficeSkyPhase.night) {
      final starAlpha = (0.55 + 0.35 * math.sin(phase * math.pi * 2)).clamp(
        0.2,
        1.0,
      );
      final starPaint = Paint()
        ..color = Colors.white.withValues(alpha: starAlpha);
      for (final offset in const [
        Offset(0.14, 0.25),
        Offset(0.28, 0.45),
        Offset(0.42, 0.20),
        Offset(0.65, 0.35),
        Offset(0.79, 0.24),
        Offset(0.90, 0.42),
      ]) {
        canvas.drawCircle(
          Offset(
            rect.left + rect.width * offset.dx,
            rect.top + rect.height * offset.dy,
          ),
          1.4,
          starPaint,
        );
      }
      // Crescent moon.
      final moonCenter = Offset(rect.right - 46, rect.top + 28);
      canvas.drawCircle(
        moonCenter,
        10,
        Paint()..color = const Color(0xffffefc2),
      );
      canvas.drawCircle(
        moonCenter.translate(4, -2),
        8.5,
        Paint()..color = topColor,
      );
    } else {
      final sunColor = scene.skyPhase == OfficeSkyPhase.sunset
          ? const Color(0xffff9b54)
          : const Color(0xffffde7d);
      final sunX = rect.left + rect.width * 0.72;
      final sunY = scene.skyPhase == OfficeSkyPhase.day
          ? rect.top + 26
          : rect.bottom - 24;
      canvas.drawCircle(Offset(sunX, sunY), 12, Paint()..color = sunColor);
    }

    // Distant skyline silhouettes.
    final skylinePaint = Paint()..color = Colors.black.withValues(alpha: 0.24);
    for (var i = 0; i < 8; i++) {
      final bx = rect.left + i * 52.0;
      final bh = 18.0 + ((i * 19) % 24);
      canvas.drawRect(
        Rect.fromLTWH(bx, rect.bottom - bh, 42, bh),
        skylinePaint,
      );
    }

    // Window mullions.
    final mullionPaint = Paint()
      ..color = const Color(0xff2d3b3f)
      ..strokeWidth = 3;
    canvas.drawLine(
      Offset(rect.left + rect.width * 0.33, rect.top),
      Offset(rect.left + rect.width * 0.33, rect.bottom),
      mullionPaint,
    );
    canvas.drawLine(
      Offset(rect.left + rect.width * 0.66, rect.top),
      Offset(rect.left + rect.width * 0.66, rect.bottom),
      mullionPaint,
    );
    canvas.restore();

    canvas.drawRRect(
      rrect,
      Paint()
        ..color = const Color(0xff3b4c50)
        ..style = PaintingStyle.stroke
        ..strokeWidth = 3,
    );
  }

  void _paintWallClock(Canvas canvas, Offset center, double radius) {
    canvas.drawCircle(center, radius, Paint()..color = const Color(0xff212e32));
    canvas.drawCircle(
      center,
      radius,
      Paint()
        ..color = const Color(0xff4c6065)
        ..style = PaintingStyle.stroke
        ..strokeWidth = 2.5,
    );
    final minuteAngle = (scene.clockMinute / 60.0) * math.pi * 2 - math.pi / 2;
    final hourAngle =
        (((scene.clockHour % 12) + scene.clockMinute / 60.0) / 12.0) *
            math.pi *
            2 -
        math.pi / 2;
    canvas.drawLine(
      center,
      center +
          Offset(math.cos(hourAngle), math.sin(hourAngle)) * (radius * 0.5),
      Paint()
        ..color = const Color(0xffe6eded)
        ..strokeWidth = 2.2
        ..strokeCap = StrokeCap.round,
    );
    canvas.drawLine(
      center,
      center +
          Offset(math.cos(minuteAngle), math.sin(minuteAngle)) *
              (radius * 0.72),
      Paint()
        ..color = const Color(0xff7fd1c7)
        ..strokeWidth = 1.6
        ..strokeCap = StrokeCap.round,
    );
  }

  void _paintWhiteboard(Canvas canvas, Rect rect) {
    final rrect = RRect.fromRectAndRadius(rect, const Radius.circular(6));
    canvas.drawRRect(rrect, Paint()..color = const Color(0xff1e2d30));
    canvas.drawRRect(
      rrect,
      Paint()
        ..color = const Color(0xff465a5e)
        ..style = PaintingStyle.stroke
        ..strokeWidth = 2.5,
    );

    final wb = scene.whiteboard;
    _drawText(
      canvas,
      'WHITEBOARD',
      Offset(rect.left + 12, rect.top + 8),
      fontSize: 9,
      weight: FontWeight.w700,
      color: const Color(0xff7fd1c7),
    );
    _drawText(
      canvas,
      'Active ${wb.activeAgents}   Wait ${wb.waitingApprovals}',
      Offset(rect.left + 12, rect.top + 25),
      fontSize: 11,
      weight: FontWeight.w600,
      color: wb.waitingApprovals > 0
          ? const Color(0xffffc857)
          : const Color(0xffe6eded),
    );
    _drawText(
      canvas,
      '${formatCompactTokens(wb.totalTokens)} tok   ${formatUsdMicros(wb.totalCostUsdMicros)}',
      Offset(rect.left + 12, rect.top + 45),
      fontSize: 12,
      weight: FontWeight.w700,
      color: const Color(0xff5fd38d),
    );

    // Sticky notes along the bottom of the whiteboard.
    const stickyColors = [
      Color(0xffffc857),
      Color(0xff7fd1c7),
      Color(0xff5fd38d),
      Color(0xfff29ca3),
      Color(0xff9dc4ff),
    ];
    final count = wb.stickyNoteCount;
    for (var i = 0; i < count; i++) {
      final sx = rect.left + 12 + i * 20.0;
      if (sx + 15 > rect.right - 10) break;
      final sy = rect.bottom - 20 + (i.isEven ? 0.0 : -2.5);
      canvas.drawRect(
        Rect.fromLTWH(sx, sy, 14, 12),
        Paint()..color = stickyColors[i % stickyColors.length],
      );
    }
  }

  void _paintCoffeeCorner(Canvas canvas, Offset pos) {
    final counter = RRect.fromRectAndRadius(
      Rect.fromCenter(center: pos, width: 84, height: 34),
      const Radius.circular(6),
    );
    canvas.drawRRect(counter, Paint()..color = const Color(0xff3b3029));
    canvas.drawRRect(
      counter,
      Paint()
        ..color = const Color(0xff5a493e)
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.5,
    );
    // Espresso machine.
    canvas.drawRRect(
      RRect.fromRectAndRadius(
        Rect.fromCenter(center: pos.translate(-12, -10), width: 22, height: 20),
        const Radius.circular(4),
      ),
      Paint()..color = const Color(0xff59676b),
    );
    // Animated steam puffs.
    final steamOffset = (phase * 14) % 10;
    final steamPaint = Paint()
      ..color = const Color(0x88c9d6d8)
      ..strokeWidth = 1.5
      ..style = PaintingStyle.stroke;
    canvas.drawArc(
      Rect.fromCenter(
        center: pos.translate(14, -18 - steamOffset),
        width: 8,
        height: 8,
      ),
      0.2,
      math.pi * 0.9,
      false,
      steamPaint,
    );
    _drawText(
      canvas,
      'CAFE',
      pos.translate(-14, 2),
      fontSize: 8,
      weight: FontWeight.w700,
      color: const Color(0xffbca997),
    );
  }

  void _paintPlant(Canvas canvas, Offset base, double scale) {
    final pot = RRect.fromRectAndRadius(
      Rect.fromCenter(
        center: base.translate(0, 8 * scale),
        width: 18 * scale,
        height: 14 * scale,
      ),
      const Radius.circular(4),
    );
    canvas.drawRRect(pot, Paint()..color = const Color(0xff8c5a3c));
    final leafPaint = Paint()..color = const Color(0xff3d7a58);
    final hiLeaf = Paint()..color = const Color(0xff59a87a);
    canvas.drawCircle(
      base.translate(-7 * scale, -4 * scale),
      9 * scale,
      leafPaint,
    );
    canvas.drawCircle(
      base.translate(7 * scale, -3 * scale),
      9 * scale,
      leafPaint,
    );
    canvas.drawCircle(base.translate(0, -10 * scale), 10 * scale, hiLeaf);
  }

  void _paintApprovalLounge(Canvas canvas, double w, double h) {
    final rugRect = RRect.fromRectAndRadius(
      Rect.fromLTWH(24, h * 0.54, w * 0.255, h * 0.37),
      const Radius.circular(14),
    );
    canvas.drawRRect(rugRect, Paint()..color = const Color(0xff19272b));
    canvas.drawRRect(
      rugRect,
      Paint()
        ..color = scene.whiteboard.waitingApprovals > 0
            ? const Color(0x99ffc857)
            : const Color(0xff2a3d42)
        ..style = PaintingStyle.stroke
        ..strokeWidth = scene.whiteboard.waitingApprovals > 0 ? 2.2 : 1.5,
    );

    // Sofa.
    final sofaCenter = Offset(w * 0.095, h * 0.72);
    canvas.drawRRect(
      RRect.fromRectAndRadius(
        Rect.fromCenter(center: sofaCenter, width: 52, height: 102),
        const Radius.circular(10),
      ),
      Paint()..color = const Color(0xff2b454c),
    );
    canvas.drawRRect(
      RRect.fromRectAndRadius(
        Rect.fromCenter(
          center: sofaCenter.translate(-14, 0),
          width: 18,
          height: 94,
        ),
        const Radius.circular(6),
      ),
      Paint()..color = const Color(0xff395962),
    );

    // Human host on the sofa.
    _paintCharacterAvatar(
      canvas: canvas,
      center: sofaCenter.translate(2, -10),
      shirtColor: const Color(0xff7fd1c7),
      skinColor: const Color(0xfff0c8a0),
      mood: OfficeWorkerMood.completed,
      radius: 13,
      typingBob: 0,
    );
    _drawNameTag(
      canvas,
      'You (Review)',
      sofaCenter.translate(4, 30),
      highlight: scene.whiteboard.waitingApprovals > 0,
    );
  }

  void _paintOfficeCat(Canvas canvas, double w, double h) {
    final walkT = (math.sin(phase * math.pi * 2) + 1) * 0.5;
    final catPos = Offset(
      lerpDouble(w * 0.08, w * 0.24, walkT),
      h * 0.87 + math.sin(phase * math.pi * 8) * 1.5,
    );
    final catPaint = Paint()..color = const Color(0xffe69c53);
    canvas.drawOval(
      Rect.fromCenter(center: catPos, width: 16, height: 10),
      catPaint,
    );
    canvas.drawCircle(catPos.translate(7, -3), 5.5, catPaint);
    // Ears.
    final earPath = Path()
      ..moveTo(catPos.dx + 4, catPos.dy - 7)
      ..lineTo(catPos.dx + 6, catPos.dy - 12)
      ..lineTo(catPos.dx + 8.5, catPos.dy - 7)
      ..close();
    canvas.drawPath(earPath, catPaint);
    // Tail swish.
    final tailSwing = math.sin(phase * math.pi * 6) * 4;
    canvas.drawLine(
      catPos.translate(-7, -1),
      catPos.translate(-13, -7 + tailSwing * 0.4),
      Paint()
        ..color = const Color(0xffe69c53)
        ..strokeWidth = 2.4
        ..strokeCap = StrokeCap.round,
    );
  }

  void _paintResident(
    Canvas canvas,
    OfficeResidentNode resident,
    double w,
    double h,
    int index,
  ) {
    final sway = math.sin((phase + index * 0.35) * math.pi * 2) * 8;
    final pos = Offset(
      resident.basePosition.dx * w + sway,
      resident.basePosition.dy * h,
    );
    _paintCharacterAvatar(
      canvas: canvas,
      center: pos,
      shirtColor: Color(resident.accentColorValue),
      skinColor: const Color(0xffe9c29e),
      mood: OfficeWorkerMood.completed,
      radius: 10.5,
      typingBob: 0,
    );
    _drawNameTag(canvas, resident.name, pos.translate(0, 19));
  }

  void _paintDeskStation(
    Canvas canvas,
    OfficeDeskNode desk,
    Offset normWorkerPos,
    double w,
    double h,
  ) {
    final center = Offset(desk.deskPosition.dx * w, desk.deskPosition.dy * h);
    final workerPos = Offset(normWorkerPos.dx * w, normWorkerPos.dy * h);
    final accent = _agentAccentColor(desk.agentKind);
    final isSelected = desk.isSelected;
    final isWaiting = desk.mood == OfficeWorkerMood.waitingApproval;

    // Selection or waiting halo under desk.
    if (isSelected || isWaiting) {
      final pulse = 0.65 + 0.35 * math.sin(phase * math.pi * 4);
      final haloColor = isSelected
          ? const Color(0xff7fd1c7)
          : Color.lerp(
              const Color(0x55ffc857),
              const Color(0xffffc857),
              pulse,
            )!;
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          Rect.fromCenter(center: center, width: 120, height: 64),
          const Radius.circular(12),
        ),
        Paint()
          ..color = haloColor
          ..style = PaintingStyle.stroke
          ..strokeWidth = isSelected ? 2.5 : 1.8,
      );
    }

    // Night desk lamp glow pool.
    if (scene.skyPhase == OfficeSkyPhase.night) {
      canvas.drawCircle(
        center.translate(-34, -8),
        34,
        Paint()..color = const Color(0x1effd27a),
      );
    }

    // Desk shadow + wooden desktop.
    canvas.drawRRect(
      RRect.fromRectAndRadius(
        Rect.fromCenter(center: center.translate(0, 4), width: 106, height: 48),
        const Radius.circular(8),
      ),
      Paint()..color = const Color(0x55000000),
    );
    final deskRect = RRect.fromRectAndRadius(
      Rect.fromCenter(center: center, width: 104, height: 46),
      const Radius.circular(8),
    );
    canvas.drawRRect(deskRect, Paint()..color = const Color(0xff49372c));
    canvas.drawRRect(
      deskRect,
      Paint()
        ..color = isSelected ? const Color(0xff7fd1c7) : const Color(0xff6b5243)
        ..style = PaintingStyle.stroke
        ..strokeWidth = isSelected ? 1.8 : 1.2,
    );

    // Mini context fill bar along the front edge of the desk.
    final barTrack = RRect.fromRectAndRadius(
      Rect.fromLTWH(center.dx - 42, center.dy + 16, 84, 4),
      const Radius.circular(2),
    );
    canvas.drawRRect(barTrack, Paint()..color = const Color(0xff232d30));
    if (desk.contextFillFraction > 0) {
      final fillW = (84 * desk.contextFillFraction).clamp(4.0, 84.0);
      canvas.drawRRect(
        RRect.fromRectAndRadius(
          Rect.fromLTWH(center.dx - 42, center.dy + 16, fillW, 4),
          const Radius.circular(2),
        ),
        Paint()
          ..color = desk.contextFillFraction > 0.85
              ? const Color(0xffffc857)
              : const Color(0xff7fd1c7),
      );
    }

    // Desk lamp.
    canvas.drawCircle(
      center.translate(-38, -11),
      4.5,
      Paint()..color = const Color(0xffffd27a),
    );

    // Monitors (1 to 3 stacked/arranged cleanly based on context fill).
    final screenGlow = _toolColor(desk.toolKind, desk.mood);
    final monPositions = switch (desk.monitorCount) {
      3 => [
        center.translate(-18, -10),
        center.translate(4, -12),
        center.translate(26, -10),
      ],
      2 => [center.translate(-10, -11), center.translate(16, -11)],
      _ => [center.translate(3, -11)],
    };
    for (final mPos in monPositions) {
      final mRect = RRect.fromRectAndRadius(
        Rect.fromCenter(center: mPos, width: 22, height: 15),
        const Radius.circular(3),
      );
      canvas.drawRRect(mRect, Paint()..color = const Color(0xff10181b));
      canvas.drawRRect(
        mRect,
        Paint()
          ..color = screenGlow
          ..style = PaintingStyle.stroke
          ..strokeWidth = 1.4,
      );
      // Tiny glowing activity lines on monitor.
      canvas.drawLine(
        mPos.translate(-7, -2),
        mPos.translate(5, -2),
        Paint()
          ..color = screenGlow.withValues(alpha: 0.75)
          ..strokeWidth = 1.3,
      );
      canvas.drawLine(
        mPos.translate(-7, 2),
        mPos.translate(2, 2),
        Paint()
          ..color = screenGlow.withValues(alpha: 0.45)
          ..strokeWidth = 1.3,
      );
    }

    // Subagent helpers seated beside the desk.
    final subCount = math.min(3, desk.activeSubagents.length);
    for (var s = 0; s < subCount; s++) {
      final angleOffset = (s - (subCount - 1) / 2.0);
      final helperCenter = center.translate(
        44 + s * 16.0,
        22 + angleOffset * 4,
      );
      final helperBob = math.sin((phase * math.pi * 8) + s) * 1.6;
      _paintCharacterAvatar(
        canvas: canvas,
        center: helperCenter.translate(0, helperBob),
        shirtColor: const Color(0xffffc857),
        skinColor: const Color(0xfff1cba8),
        mood: OfficeWorkerMood.typing,
        radius: 8.5,
        typingBob: helperBob,
      );
    }
    if (desk.activeSubagents.length > 3) {
      _drawText(
        canvas,
        '+${desk.activeSubagents.length - 3}',
        center.translate(76, 16),
        fontSize: 9,
        weight: FontWeight.w700,
        color: const Color(0xffffc857),
      );
    }

    // Lead character at desk or walked over to lounge when waiting approval.
    final bob =
        (desk.mood == OfficeWorkerMood.typing ||
            desk.mood == OfficeWorkerMood.thinking)
        ? math.sin(phase * math.pi * 16 + center.dx) * 1.8
        : desk.mood == OfficeWorkerMood.waitingApproval
        ? math.sin(phase * math.pi * 6) * 2.0
        : 0.0;
    _paintCharacterAvatar(
      canvas: canvas,
      center: workerPos.translate(0, bob),
      shirtColor: accent,
      skinColor: const Color(0xfff4cfb2),
      mood: desk.mood,
      radius: 13.5,
      typingBob: bob,
      isSelected: isSelected,
    );

    // Waiting-approval urgency indicator or napping Zzz.
    if (desk.mood == OfficeWorkerMood.waitingApproval) {
      final badgeCenter = workerPos.translate(15, -18 + bob);
      canvas.drawCircle(
        badgeCenter,
        8.5,
        Paint()..color = const Color(0xffffc857),
      );
      _drawText(
        canvas,
        '!',
        badgeCenter.translate(-2.4, -6.5),
        fontSize: 11,
        weight: FontWeight.w800,
        color: Colors.black,
      );
    } else if (desk.mood == OfficeWorkerMood.napping) {
      final zLift = (phase * 18) % 8;
      _drawText(
        canvas,
        'z',
        workerPos.translate(13, -15 - zLift),
        fontSize: 10,
        weight: FontWeight.w700,
        color: const Color(0xff8e9b9d),
      );
    } else if (desk.mood == OfficeWorkerMood.errorSpark) {
      canvas.drawCircle(
        center.translate(4, -22),
        5,
        Paint()..color = const Color(0xffff7b72),
      );
    }

    // Speech bubble above worker when active/waiting/error.
    if (desk.bubbleText != null) {
      _paintSpeechBubble(
        canvas,
        desk.bubbleText!,
        workerPos.translate(0, -29 + bob * 0.5),
        isWarning: desk.mood == OfficeWorkerMood.waitingApproval,
        isError: desk.mood == OfficeWorkerMood.errorSpark,
      );
    }

    // Station nameplate beneath the desk.
    _drawNameTag(
      canvas,
      desk.label,
      center.translate(0, 31),
      highlight: isSelected || isWaiting,
      accent: isWaiting ? const Color(0xffffc857) : accent,
    );
  }

  void _paintCharacterAvatar({
    required Canvas canvas,
    required Offset center,
    required Color shirtColor,
    required Color skinColor,
    required OfficeWorkerMood mood,
    required double radius,
    required double typingBob,
    bool isSelected = false,
  }) {
    if (isSelected) {
      canvas.drawCircle(
        center,
        radius + 5,
        Paint()
          ..color = const Color(0x557fd1c7)
          ..style = PaintingStyle.stroke
          ..strokeWidth = 2,
      );
    }
    // Shoulders / torso.
    canvas.drawRRect(
      RRect.fromRectAndRadius(
        Rect.fromCenter(
          center: center.translate(0, radius * 0.65),
          width: radius * 1.7,
          height: radius * 1.15,
        ),
        Radius.circular(radius * 0.5),
      ),
      Paint()..color = shirtColor,
    );
    // Head.
    canvas.drawCircle(center, radius * 0.72, Paint()..color = skinColor);
    // Eyes.
    final eyePaint = Paint()..color = const Color(0xff141c1e);
    if (mood == OfficeWorkerMood.napping) {
      canvas.drawLine(
        center.translate(-3.5, -1),
        center.translate(-1, -1),
        eyePaint..strokeWidth = 1.4,
      );
      canvas.drawLine(
        center.translate(1, -1),
        center.translate(3.5, -1),
        eyePaint..strokeWidth = 1.4,
      );
    } else {
      canvas.drawCircle(center.translate(-2.5, -1.5), 1.3, eyePaint);
      canvas.drawCircle(center.translate(2.5, -1.5), 1.3, eyePaint);
    }
  }

  void _paintSpeechBubble(
    Canvas canvas,
    String text,
    Offset anchor, {
    required bool isWarning,
    required bool isError,
  }) {
    final bg = isWarning
        ? const Color(0xff332711)
        : isError
        ? const Color(0xff35191c)
        : const Color(0xff1a282c);
    final border = isWarning
        ? const Color(0xffffc857)
        : isError
        ? const Color(0xffff7b72)
        : const Color(0xff3d6166);
    final fg = isWarning
        ? const Color(0xffffe2a8)
        : isError
        ? const Color(0xffffb4ae)
        : const Color(0xffe6eded);

    final painter = TextPainter(
      text: TextSpan(
        text: text,
        style: TextStyle(fontSize: 9.5, fontWeight: FontWeight.w600, color: fg),
      ),
      maxLines: 1,
      textDirection: TextDirection.ltr,
    )..layout();

    final bw = painter.width + 12;
    const bh = 18.0;
    final left = (anchor.dx - bw / 2).clamp(6.0, 880.0 - bw - 6.0);
    final top = (anchor.dy - bh).clamp(4.0, 560.0 - bh - 4.0);
    final rrect = RRect.fromRectAndRadius(
      Rect.fromLTWH(left, top, bw, bh),
      const Radius.circular(6),
    );
    canvas.drawRRect(rrect, Paint()..color = bg);
    canvas.drawRRect(
      rrect,
      Paint()
        ..color = border
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.2,
    );
    painter.paint(canvas, Offset(left + 6, top + 3));
  }

  void _drawNameTag(
    Canvas canvas,
    String label,
    Offset center, {
    bool highlight = false,
    Color accent = const Color(0xff7fd1c7),
  }) {
    final clipped = label.length > 18 ? '${label.substring(0, 15)}...' : label;
    final painter = TextPainter(
      text: TextSpan(
        text: clipped,
        style: TextStyle(
          fontSize: 9.5,
          fontWeight: FontWeight.w600,
          color: highlight ? const Color(0xffe6eded) : const Color(0xff9bb0b3),
        ),
      ),
      maxLines: 1,
      textDirection: TextDirection.ltr,
    )..layout();
    final bw = painter.width + 12;
    const bh = 16.0;
    final rrect = RRect.fromRectAndRadius(
      Rect.fromCenter(center: center, width: bw, height: bh),
      const Radius.circular(5),
    );
    canvas.drawRRect(rrect, Paint()..color = const Color(0xe011191b));
    if (highlight) {
      canvas.drawRRect(
        rrect,
        Paint()
          ..color = accent
          ..style = PaintingStyle.stroke
          ..strokeWidth = 1,
      );
    }
    painter.paint(
      canvas,
      Offset(center.dx - painter.width / 2, center.dy - painter.height / 2),
    );
  }

  void _drawText(
    Canvas canvas,
    String text,
    Offset offset, {
    required double fontSize,
    required FontWeight weight,
    required Color color,
  }) {
    final tp = TextPainter(
      text: TextSpan(
        text: text,
        style: TextStyle(fontSize: fontSize, fontWeight: weight, color: color),
      ),
      maxLines: 1,
      textDirection: TextDirection.ltr,
    )..layout();
    tp.paint(canvas, offset);
  }

  Color _agentAccentColor(String? kind) {
    return switch ((kind ?? '').toLowerCase()) {
      'claude' => const Color(0xffe8915a),
      'codex' => const Color(0xff5fd38d),
      'antigravity' => const Color(0xff7fd1c7),
      'muse' => const Color(0xffcfa8ff),
      'grok' => const Color(0xff9bb0b3),
      _ => const Color(0xff7fd1c7),
    };
  }

  Color _toolColor(OfficeToolVisualKind toolKind, OfficeWorkerMood mood) {
    if (mood == OfficeWorkerMood.errorSpark) {
      return const Color(0xffff7b72);
    }
    if (mood == OfficeWorkerMood.waitingApproval) {
      return const Color(0xffffc857);
    }
    if (mood == OfficeWorkerMood.napping) {
      return const Color(0xff3e5054);
    }
    return switch (toolKind) {
      OfficeToolVisualKind.read => const Color(0xff7fd1c7),
      OfficeToolVisualKind.edit => const Color(0xff5fd38d),
      OfficeToolVisualKind.execute => const Color(0xffffc857),
      OfficeToolVisualKind.search => const Color(0xff9dc4ff),
      OfficeToolVisualKind.think => const Color(0xffcfa8ff),
      OfficeToolVisualKind.other => const Color(0xff7fd1c7),
    };
  }

  static double lerpDouble(double a, double b, double t) => a + (b - a) * t;

  @override
  bool shouldRepaint(covariant _VirtualOfficePainter oldDelegate) {
    return oldDelegate.scene != scene ||
        oldDelegate.phase != phase ||
        oldDelegate.showAmbientLife != showAmbientLife ||
        oldDelegate.workerPositions != workerPositions;
  }
}

class _LiveOfficeTicker extends StatelessWidget {
  const _LiveOfficeTicker({
    required this.scene,
    required this.events,
    required this.sessionLabelsById,
    required this.expanded,
    required this.onToggleExpanded,
    required this.onSelectSession,
  });

  final VirtualOfficeScene scene;
  final List<AgentActivityEventVm> events;
  final Map<String, String> sessionLabelsById;
  final bool expanded;
  final VoidCallback onToggleExpanded;
  final ValueChanged<String> onSelectSession;

  Color _eventDotColor(AgentActivityEventVm event) {
    if (event.kind == 'approval_requested' || event.decision == 'deny') {
      return const Color(0xffffc857);
    }
    if (event.kind == 'subagent_started' || event.kind == 'subagent_stopped') {
      return const Color(0xff5fd38d);
    }
    if (event.kind == 'tool_use' || event.kind == 'tool_result') {
      return const Color(0xff7fd1c7);
    }
    return const Color(0xff9bb0b3);
  }

  @override
  Widget build(BuildContext context) {
    final hasWaiting = scene.whiteboard.waitingApprovals > 0;
    final hasActive = scene.whiteboard.activeAgents > 0;
    final headerDot = hasWaiting
        ? const Color(0xffffc857)
        : hasActive
        ? const Color(0xff5fd38d)
        : const Color(0xff7f8b8d);

    return Material(
      color: const Color(0xe611191b),
      borderRadius: BorderRadius.circular(10),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(10),
          border: Border.all(
            color: hasWaiting
                ? const Color(0x99ffc857)
                : const Color(0xff2c383b),
          ),
        ),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            InkWell(
              onTap: onToggleExpanded,
              child: Row(
                mainAxisSize: MainAxisSize.min,
                children: [
                  Container(
                    width: 7,
                    height: 7,
                    decoration: BoxDecoration(
                      color: headerDot,
                      shape: BoxShape.circle,
                    ),
                  ),
                  const SizedBox(width: 6),
                  const Text(
                    'LIVE',
                    style: TextStyle(
                      fontSize: 10,
                      fontWeight: FontWeight.w800,
                      letterSpacing: 0.6,
                      color: Color(0xffe6eded),
                    ),
                  ),
                  const SizedBox(width: 7),
                  Flexible(
                    child: Text(
                      '${scene.whiteboard.activeAgents} active · '
                      '${scene.whiteboard.waitingApprovals} wait · '
                      '${formatCompactTokens(scene.whiteboard.totalTokens)} tok',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        fontSize: 11,
                        fontWeight: FontWeight.w600,
                        color: Color(0xffb8cbce),
                      ),
                    ),
                  ),
                  const SizedBox(width: 4),
                  Icon(
                    expanded
                        ? Icons.keyboard_arrow_up
                        : Icons.keyboard_arrow_down,
                    size: 14,
                    color: const Color(0xff8a999b),
                  ),
                ],
              ),
            ),
            if (expanded && events.isNotEmpty) ...[
              const SizedBox(height: 5),
              for (final event in events)
                InkWell(
                  onTap: () => onSelectSession(event.sessionId),
                  borderRadius: BorderRadius.circular(5),
                  child: Padding(
                    padding: const EdgeInsets.symmetric(vertical: 2),
                    child: Row(
                      children: [
                        Container(
                          width: 6,
                          height: 6,
                          decoration: BoxDecoration(
                            color: _eventDotColor(event),
                            shape: BoxShape.circle,
                          ),
                        ),
                        const SizedBox(width: 6),
                        Text(
                          formatTimestampHms(event.timestampMs),
                          style: const TextStyle(
                            fontSize: 9.5,
                            fontFeatures: [FontFeature.tabularFigures()],
                            color: Color(0xff7f8b8d),
                          ),
                        ),
                        const SizedBox(width: 6),
                        Expanded(
                          child: Text(
                            '${(sessionLabelsById[event.sessionId] ?? event.sessionId).trim()}: ${event.summary}',
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(
                              fontSize: 10.5,
                              color: Color(0xffd2dfe1),
                            ),
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
            ],
          ],
        ),
      ),
    );
  }
}
