import 'dart:async';
import 'dart:math' as math;

import 'package:material_ui/material_ui.dart';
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
  bool? _tickerExpandedOverride;
  bool _native3dUnavailable = false;
  bool _showWhiteboardCard = false;
  bool _showSettingsPopover = false;
  bool _activeOnly = true;
  OfficeWeather _weather = OfficeWeather.clear;
  OfficeLabelDensity _labelDensity = OfficeLabelDensity.smart;
  bool _lightsOn = true;
  bool _doorOpen = false;
  int _catPetSeq = 0;
  int _dogPetSeq = 0;
  int _cafeBrewSeq = 0;
  int? _clockOverrideMinutes;
  String? _interactionToast;
  Timer? _toastTimer;
  Timer? _clockRefreshTimer;
  int _cameraResetToken = 0;
  String? _focusTargetId;
  int _focusToken = 0;
  int _floorPage = 0;

  bool _canAttempt3d() {
    if (widget.enable3d == false || _native3dUnavailable) {
      return false;
    }
    return widget.enable3d ?? isPlatformOffice3dSupported();
  }

  bool _shouldAnimate(
    BuildContext context, {
    OfficeRenderMode? officeRenderMode,
  }) {
    final mode = officeRenderMode ?? widget.store.value.officeRenderMode;
    final show3d = _canAttempt3d() && mode == OfficeRenderMode.mode3d;
    if (show3d) return false;
    return widget.enableAnimations ?? !MediaQuery.disableAnimationsOf(context);
  }

  @override
  void initState() {
    super.initState();
    _controller = AnimationController(
      vsync: this,
      duration: const Duration(seconds: 12),
    );
    widget.store.addListener(_syncAnimationState);
    if (widget.clock == null) {
      _clockRefreshTimer = Timer.periodic(const Duration(seconds: 10), (_) {
        if (mounted) {
          setState(() {});
        }
      });
    }
  }

  @override
  void didChangeDependencies() {
    super.didChangeDependencies();
    _syncAnimationState();
  }

  @override
  void didUpdateWidget(covariant VirtualOfficeView oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.store != widget.store) {
      oldWidget.store.removeListener(_syncAnimationState);
      widget.store.addListener(_syncAnimationState);
    }
    if (oldWidget.enableAnimations != widget.enableAnimations ||
        oldWidget.enable3d != widget.enable3d ||
        oldWidget.store != widget.store) {
      _syncAnimationState();
    }
  }

  void _syncAnimationState() {
    if (!mounted) return;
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
    widget.store.removeListener(_syncAnimationState);
    _clockRefreshTimer?.cancel();
    _clockRefreshTimer = null;
    _toastTimer?.cancel();
    _toastTimer = null;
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

  void _showToast(String message) {
    _toastTimer?.cancel();
    setState(() {
      _interactionToast = message;
    });
    _toastTimer = Timer(const Duration(milliseconds: 2400), () {
      if (mounted) {
        setState(() {
          _interactionToast = null;
        });
      }
    });
  }

  void _focusCameraOn(String id) {
    if (!mounted) return;
    setState(() {
      _focusTargetId = id;
      _focusToken++;
    });
  }

  void _jumpToSessionFloor(VirtualOfficeScene scene, String sessionId) {
    final targetIdx = scene.allDesks.indexWhere(
      (d) => d.sessionId == sessionId,
    );
    if (targetIdx < 0 || !mounted) return;
    final targetDesk = scene.allDesks[targetIdx];
    final needsShowAll = _activeOnly && !isOfficeMoodActive(targetDesk.mood);
    if (needsShowAll) {
      final perFloor = math.max(1, scene.maxFloorDesks);
      setState(() {
        _activeOnly = false;
        _floorPage = targetIdx ~/ perFloor;
      });
      return;
    }
    final targetPage = scene.floorPageForSession(sessionId);
    if (targetPage != null && targetPage != _floorPage) {
      setState(() => _floorPage = targetPage);
    }
  }

  void _handle3dSelect(String? id) {
    if (id == kOfficeWhiteboardHitId) {
      widget.store.dispatch(const AgentOfficeSessionSelected(null));
      if (mounted) {
        setState(() {
          _showWhiteboardCard = true;
          _showSettingsPopover = false;
          _focusTargetId = kOfficeWhiteboardHitId;
          _focusToken++;
        });
      }
      return;
    }
    if (id == kOfficeWindowHitId) {
      widget.store.dispatch(const AgentOfficeSessionSelected(null));
      if (mounted) {
        setState(() {
          _showSettingsPopover = !_showSettingsPopover;
          _showWhiteboardCard = false;
          _focusTargetId = kOfficeWindowHitId;
          _focusToken++;
        });
      }
      return;
    }
    if (id == kOfficePetCatHitId) {
      setState(() => _catPetSeq++);
      _showToast('Petted Mochi the cat!');
      return;
    }
    if (id == kOfficePetDogHitId) {
      setState(() => _dogPetSeq++);
      _showToast('Petted Biscuit the corgi!');
      return;
    }
    if (id == kOfficeCafeHitId) {
      setState(() => _cafeBrewSeq++);
      _showToast('Brewing fresh espresso...');
      return;
    }
    if (id == kOfficeDoorHitId) {
      setState(() => _doorOpen = !_doorOpen);
      _showToast(_doorOpen ? 'Opened office door' : 'Closed office door');
      return;
    }
    if (id == kOfficeLampHitId) {
      setState(() => _lightsOn = !_lightsOn);
      _showToast(_lightsOn ? 'Studio lights on' : 'Studio lights dimmed');
      return;
    }
    if (mounted &&
        (_showWhiteboardCard || _showSettingsPopover || id != null)) {
      setState(() {
        _showWhiteboardCard = false;
        _showSettingsPopover = false;
        if (id != null) {
          _focusTargetId = id;
          _focusToken++;
        }
      });
    }
    widget.store.dispatch(AgentOfficeSessionSelected(id));
  }

  void _resetZoom() {
    setState(() {
      _cameraResetToken++;
      _focusTargetId = null;
    });
    _transformController.value = Matrix4.identity();
  }

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder<AgentActivityState>(
      valueListenable: widget.store,
      builder: (context, state, _) {
        final now = (widget.clock ?? DateTime.now)();
        final canUse3d = _canAttempt3d();
        final show3d =
            canUse3d && state.officeRenderMode == OfficeRenderMode.mode3d;
        final animate = _shouldAnimate(
          context,
          officeRenderMode: state.officeRenderMode,
        );

        return Container(
          color: const Color(0xff1b1917),
          child: LayoutBuilder(
            builder: (context, box) {
              final maxFloorDesks = box.maxWidth < 520.0
                  ? 4
                  : box.maxWidth < 840.0
                  ? 6
                  : 9;
              final scene = buildVirtualOfficeScene(
                state: state,
                sessionLabelsById: widget.sessionLabelsById,
                now: now,
                showAmbientLife: _showAmbientLife,
                clockOverrideMinutes: _clockOverrideMinutes,
                floorPage: _floorPage,
                maxFloorDesks: maxFloorDesks,
                activeOnly: _activeOnly,
              );
              final selectedDesk = scene.selectedDesk;
              final waitingDesk = scene.allDesks
                  .where((d) => d.mood == OfficeWorkerMood.waitingApproval)
                  .firstOrNull;
              final tickerTop = box.maxWidth >= 900 ? 10.0 : 50.0;
              final tickerExpanded =
                  _tickerExpandedOverride ?? (box.maxWidth >= 600);
              final hiddenIdleActiveFilter =
                  _activeOnly &&
                  scene.desks.isEmpty &&
                  scene.allDesks.isNotEmpty;
              return Stack(
                children: [
                  Positioned.fill(
                    child: show3d
                        ? Office3DTextureView(
                            scene: scene,
                            showAmbientLife: _showAmbientLife,
                            labelDensity: _labelDensity,
                            weather: _weather,
                            lightsOn: _lightsOn,
                            doorOpen: _doorOpen,
                            catPetSeq: _catPetSeq,
                            dogPetSeq: _dogPetSeq,
                            cafeBrewSeq: _cafeBrewSeq,
                            resetToken: _cameraResetToken,
                            focusTargetId: _focusTargetId,
                            focusToken: _focusToken,
                            controller: widget.controller3d,
                            onSelectSession: _handle3dSelect,
                            onJumpToSession: (id) => widget.store.dispatch(
                              AgentActivityJumpToSessionRequested(id),
                            ),
                            onUnavailable: () {
                              if (mounted) {
                                setState(() => _native3dUnavailable = true);
                                _syncAnimationState();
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
                                            animation: Listenable.merge([
                                              _controller,
                                              _transformController,
                                            ]),
                                            builder: (context, _) {
                                              final phase = animate
                                                  ? _controller.value
                                                  : 0.25;
                                              final zoomScale =
                                                  _transformController.value
                                                      .getMaxScaleOnAxis();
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
                                                  labelDensity: _labelDensity,
                                                  zoomScale: zoomScale,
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
                    child: ConstrainedBox(
                      constraints: BoxConstraints(
                        maxWidth: math.max(120.0, box.maxWidth - 24.0),
                      ),
                      child: SingleChildScrollView(
                        scrollDirection: Axis.horizontal,
                        child: Row(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            if (scene.allDesks.isNotEmpty) ...[
                              _OfficeOverlayChip(
                                icon: _activeOnly
                                    ? Icons.bolt
                                    : Icons.groups_outlined,
                                label: _activeOnly
                                    ? 'Active (${scene.activeSessionCount})'
                                    : 'All (${scene.allDesks.length})',
                                active: _activeOnly,
                                onTap: () => setState(() {
                                  _activeOnly = !_activeOnly;
                                  _floorPage = 0;
                                }),
                              ),
                              const SizedBox(width: 6),
                            ],
                            if (scene.floorCount > 1) ...[
                              _OfficeFloorStepper(
                                page: scene.floorPage,
                                count: scene.floorCount,
                                onPrev: () => setState(
                                  () => _floorPage =
                                      (scene.floorPage - 1 + scene.floorCount) %
                                      scene.floorCount,
                                ),
                                onNext: () => setState(
                                  () => _floorPage =
                                      (scene.floorPage + 1) % scene.floorCount,
                                ),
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
                                setState(() {
                                  _showWhiteboardCard = !_showWhiteboardCard;
                                  if (_showWhiteboardCard) {
                                    _showSettingsPopover = false;
                                  }
                                });
                              },
                            ),
                            const SizedBox(width: 6),
                            _OfficeOverlayChip(
                              icon: Icons.tune,
                              label: 'Scene',
                              active: _showSettingsPopover,
                              onTap: () => setState(() {
                                _showSettingsPopover = !_showSettingsPopover;
                                if (_showSettingsPopover) {
                                  _showWhiteboardCard = false;
                                }
                              }),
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
                    ),
                  ),
                  if (_showSettingsPopover)
                    Positioned(
                      top: 50,
                      right: 12,
                      child: ConstrainedBox(
                        constraints: BoxConstraints(
                          maxWidth: math.min(350.0, box.maxWidth - 24.0),
                          maxHeight: math.max(160.0, box.maxHeight - 80.0),
                        ),
                        child: _OfficeSettingsPopover(
                          scene: scene,
                          weather: _weather,
                          lightsOn: _lightsOn,
                          doorOpen: _doorOpen,
                          canUse3d: canUse3d,
                          show3d: show3d,
                          labelDensity: _labelDensity,
                          showLiveTicker: _showLiveTicker,
                          showAmbientLife: _showAmbientLife,
                          hasClockOverride: _clockOverrideMinutes != null,
                          clockMinutes:
                              _clockOverrideMinutes ??
                              (now.toLocal().hour * 60 + now.toLocal().minute),
                          onClockMinutesChanged: (m) =>
                              setState(() => _clockOverrideMinutes = m),
                          onResetClock: () =>
                              setState(() => _clockOverrideMinutes = null),
                          onSelectWeather: (w) => setState(() => _weather = w),
                          onToggle3d: () => widget.store.dispatch(
                            AgentOfficeRenderModeSelected(
                              show3d
                                  ? OfficeRenderMode.mode2d
                                  : OfficeRenderMode.mode3d,
                            ),
                          ),
                          onSelectLabelDensity: (d) =>
                              setState(() => _labelDensity = d),
                          onToggleLiveTicker: () => setState(
                            () => _showLiveTicker = !_showLiveTicker,
                          ),
                          onToggleAmbient: () => setState(
                            () => _showAmbientLife = !_showAmbientLife,
                          ),
                          onToggleLights: () {
                            setState(() => _lightsOn = !_lightsOn);
                            _showToast(
                              _lightsOn
                                  ? 'Studio lights on'
                                  : 'Studio lights dimmed',
                            );
                          },
                          onToggleDoor: () {
                            setState(() => _doorOpen = !_doorOpen);
                            _showToast(
                              _doorOpen
                                  ? 'Opened office door'
                                  : 'Closed office door',
                            );
                          },
                          onBrewCoffee: () {
                            setState(() => _cafeBrewSeq++);
                            _showToast('Brewing fresh espresso...');
                          },
                          onPetCat: () {
                            setState(() => _catPetSeq++);
                            _showToast('Petted Mochi the cat!');
                          },
                          onPetDog: () {
                            setState(() => _dogPetSeq++);
                            _showToast('Petted Biscuit the corgi!');
                          },
                          onClose: () =>
                              setState(() => _showSettingsPopover = false),
                        ),
                      ),
                    )
                  else if (_interactionToast != null)
                    Positioned(
                      top: 50,
                      right: 12,
                      child: IgnorePointer(
                        child: Container(
                          padding: const EdgeInsets.symmetric(
                            horizontal: 10,
                            vertical: 6,
                          ),
                          decoration: BoxDecoration(
                            color: const Color(0xf0152326),
                            borderRadius: BorderRadius.circular(14),
                            border: Border.all(color: const Color(0xff7fd1c7)),
                          ),
                          child: Text(
                            _interactionToast!,
                            style: const TextStyle(
                              fontSize: 12,
                              fontWeight: FontWeight.w600,
                              color: Color(0xfff0f5f5),
                            ),
                          ),
                        ),
                      ),
                    ),
                  if (_showLiveTicker &&
                      (state.events.isNotEmpty || scene.allDesks.isNotEmpty))
                    Positioned(
                      top: tickerTop,
                      left: 12,
                      child: ConstrainedBox(
                        constraints: BoxConstraints(
                          maxWidth: math.min(340.0, box.maxWidth - 24.0),
                        ),
                        child: _LiveOfficeTicker(
                          scene: scene,
                          events: state.events.take(3).toList(),
                          sessionLabelsById: widget.sessionLabelsById,
                          expanded: tickerExpanded,
                          onToggleExpanded: () => setState(
                            () => _tickerExpandedOverride = !tickerExpanded,
                          ),
                          onSelectSession: (sessionId) {
                            setState(() => _showWhiteboardCard = false);
                            _jumpToSessionFloor(scene, sessionId);
                            _focusCameraOn(sessionId);
                            widget.store.dispatch(
                              AgentOfficeSessionSelected(sessionId),
                            );
                          },
                        ),
                      ),
                    ),
                  if (hiddenIdleActiveFilter &&
                      !_showWhiteboardCard &&
                      selectedDesk == null)
                    Positioned(
                      left: 12,
                      bottom: 12,
                      child: Material(
                        color: const Color(0xf0141d20),
                        borderRadius: BorderRadius.circular(10),
                        child: Container(
                          padding: const EdgeInsets.symmetric(
                            horizontal: 12,
                            vertical: 8,
                          ),
                          decoration: BoxDecoration(
                            borderRadius: BorderRadius.circular(10),
                            border: Border.all(color: const Color(0xff3c5055)),
                          ),
                          child: Row(
                            mainAxisSize: MainAxisSize.min,
                            children: [
                              Text(
                                '${scene.allDesks.length} idle sessions hidden',
                                style: const TextStyle(
                                  fontSize: 12.5,
                                  fontWeight: FontWeight.w600,
                                  color: Color(0xffd2dfe1),
                                ),
                              ),
                              const SizedBox(width: 10),
                              FilledButton.tonal(
                                style: FilledButton.styleFrom(
                                  visualDensity: VisualDensity.compact,
                                  backgroundColor: const Color(0xff234544),
                                  foregroundColor: const Color(0xffe6eded),
                                  padding: const EdgeInsets.symmetric(
                                    horizontal: 10,
                                    vertical: 4,
                                  ),
                                ),
                                onPressed: () => setState(() {
                                  _activeOnly = false;
                                  _floorPage = 0;
                                }),
                                child: const Text(
                                  'Show All',
                                  style: TextStyle(
                                    fontSize: 12,
                                    fontWeight: FontWeight.w700,
                                  ),
                                ),
                              ),
                            ],
                          ),
                        ),
                      ),
                    )
                  else if (scene.allDesks.isEmpty && !_showWhiteboardCard)
                    Positioned(
                      left: 12,
                      bottom: 12,
                      child: Container(
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 8,
                        ),
                        decoration: BoxDecoration(
                          color: const Color(0xf0141d20),
                          borderRadius: BorderRadius.circular(8),
                          border: Border.all(color: const Color(0xff35464b)),
                        ),
                        child: const Text(
                          'Office is quiet. Start an agent session to assign a desk.',
                          style: TextStyle(
                            fontSize: 12,
                            color: Color(0xffc2d2d5),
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
                      child: ConstrainedBox(
                        constraints: BoxConstraints(
                          maxWidth: math.max(160.0, box.maxWidth - 24.0),
                        ),
                        child: _WaitingApprovalBanner(
                          waitingCount: scene.whiteboard.waitingApprovals,
                          firstSessionLabel: waitingDesk.label,
                          onSelectWaiting: () {
                            _jumpToSessionFloor(scene, waitingDesk.sessionId);
                            _focusCameraOn(waitingDesk.sessionId);
                            widget.store.dispatch(
                              AgentOfficeSessionSelected(waitingDesk.sessionId),
                            );
                          },
                          onReviewNow: waitingDesk.hasTerminalSession
                              ? () => widget.store.dispatch(
                                  AgentActivityJumpToSessionRequested(
                                    waitingDesk.sessionId,
                                  ),
                                )
                              : () {
                                  _jumpToSessionFloor(
                                    scene,
                                    waitingDesk.sessionId,
                                  );
                                  _focusCameraOn(waitingDesk.sessionId);
                                  widget.store.dispatch(
                                    AgentOfficeSessionSelected(
                                      waitingDesk.sessionId,
                                    ),
                                  );
                                },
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
                          constraints: BoxConstraints(
                            maxWidth: 480,
                            maxHeight: math.max(220.0, box.maxHeight - 72.0),
                          ),
                          child: _DeskInspectorCard(
                            key: ValueKey<String>(selectedDesk.sessionId),
                            desk: selectedDesk,
                            now: now,
                            onClose: () => widget.store.dispatch(
                              const AgentOfficeSessionSelected(null),
                            ),
                            onDismissDesk: () {
                              widget.store.dispatch(
                                AgentActivitySessionTerminated(
                                  selectedDesk.sessionId,
                                ),
                              );
                              widget.store.dispatch(
                                const AgentOfficeSessionSelected(null),
                              );
                            },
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
                          constraints: BoxConstraints(
                            maxWidth: 520,
                            maxHeight: math.max(220.0, box.maxHeight - 72.0),
                          ),
                          child: _WhiteboardBreakdownCard(
                            scene: scene,
                            now: now,
                            onClose: () =>
                                setState(() => _showWhiteboardCard = false),
                            onSelectDesk: (sessionId) {
                              setState(() => _showWhiteboardCard = false);
                              _jumpToSessionFloor(scene, sessionId);
                              _focusCameraOn(sessionId);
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
      color: active ? const Color(0xf01c3135) : const Color(0xf0141e22),
      borderRadius: BorderRadius.circular(16),
      child: InkWell(
        onTap: onTap,
        borderRadius: BorderRadius.circular(16),
        child: Container(
          padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 6),
          decoration: BoxDecoration(
            borderRadius: BorderRadius.circular(16),
            border: Border.all(
              color: active ? const Color(0xff58a69f) : const Color(0xff38484c),
            ),
          ),
          child: Row(
            mainAxisSize: MainAxisSize.min,
            children: [
              Icon(
                icon,
                size: 15,
                color: active
                    ? const Color(0xff8be3d9)
                    : const Color(0xffb5c7c9),
              ),
              const SizedBox(width: 5),
              Text(
                label,
                style: TextStyle(
                  fontSize: 12,
                  fontWeight: FontWeight.w600,
                  color: active
                      ? const Color(0xffffffff)
                      : const Color(0xfff0f5f5),
                ),
              ),
            ],
          ),
        ),
      ),
    );
  }
}

class _OfficeFloorStepper extends StatelessWidget {
  const _OfficeFloorStepper({
    required this.page,
    required this.count,
    required this.onPrev,
    required this.onNext,
  });

  final int page;
  final int count;
  final VoidCallback onPrev;
  final VoidCallback onNext;

  @override
  Widget build(BuildContext context) {
    return Material(
      color: page > 0 ? const Color(0xf01c3135) : const Color(0xf0141e22),
      borderRadius: BorderRadius.circular(16),
      child: Container(
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(16),
          border: Border.all(
            color: page > 0 ? const Color(0xff58a69f) : const Color(0xff38484c),
          ),
        ),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            Tooltip(
              message: 'Previous floor',
              child: InkWell(
                onTap: onPrev,
                borderRadius: const BorderRadius.horizontal(
                  left: Radius.circular(16),
                ),
                child: const Padding(
                  padding: EdgeInsets.fromLTRB(7, 6, 3, 6),
                  child: Icon(
                    Icons.chevron_left,
                    size: 16,
                    color: Color(0xffd2e3e6),
                  ),
                ),
              ),
            ),
            Padding(
              padding: const EdgeInsets.symmetric(horizontal: 2),
              child: Text(
                '${page + 1}/$count',
                style: const TextStyle(
                  fontSize: 12,
                  fontWeight: FontWeight.w700,
                  fontFeatures: [FontFeature.tabularFigures()],
                  color: Color(0xfff0f5f5),
                ),
              ),
            ),
            Tooltip(
              message: 'Next floor',
              child: InkWell(
                onTap: onNext,
                borderRadius: const BorderRadius.horizontal(
                  right: Radius.circular(16),
                ),
                child: const Padding(
                  padding: EdgeInsets.fromLTRB(3, 6, 7, 6),
                  child: Icon(
                    Icons.chevron_right,
                    size: 16,
                    color: Color(0xffd2e3e6),
                  ),
                ),
              ),
            ),
          ],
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
      color: const Color(0xf5232927),
      borderRadius: BorderRadius.circular(10),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(10),
          border: Border.all(color: const Color(0xffffd166), width: 1.2),
        ),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Icon(
              Icons.notifications_active_outlined,
              size: 17,
              color: Color(0xffffd166),
            ),
            const SizedBox(width: 8),
            Flexible(
              child: InkWell(
                onTap: onSelectWaiting,
                child: Text(
                  waitingCount == 1
                      ? '$firstSessionLabel wants approval'
                      : '$waitingCount agents waiting ($firstSessionLabel)',
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: const TextStyle(
                    fontSize: 13,
                    fontWeight: FontWeight.w700,
                    color: Color(0xfffff2c2),
                  ),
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
                  vertical: 5,
                ),
              ),
              onPressed: onReviewNow,
              child: const Text(
                'Review',
                style: TextStyle(fontSize: 12, fontWeight: FontWeight.w700),
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _DeskInspectorCard extends StatefulWidget {
  const _DeskInspectorCard({
    super.key,
    required this.desk,
    required this.now,
    required this.onClose,
    required this.onDismissDesk,
    required this.onJumpToSession,
  });

  final OfficeDeskNode desk;
  final DateTime now;
  final VoidCallback onClose;
  final VoidCallback onDismissDesk;
  final VoidCallback onJumpToSession;

  @override
  State<_DeskInspectorCard> createState() => _DeskInspectorCardState();
}

class _ContextBucket {
  const _ContextBucket({
    required this.label,
    required this.tokens,
    required this.cells,
    required this.color,
  });

  final String label;
  final int tokens;
  final int cells;
  final Color color;
}

class _DeskInspectorCardState extends State<_DeskInspectorCard> {
  int? _inspectedCell;
  bool _showGrid = false;

  List<_ContextBucket> _buildBuckets(OfficeDeskNode desk) {
    const totalCells = 200;
    if (desk.model == null &&
        desk.totalTokens == 0 &&
        desk.contextUsedTokens == 0) {
      return const <_ContextBucket>[
        _ContextBucket(
          label: 'Awaiting transcript',
          tokens: 0,
          cells: totalCells,
          color: Color(0xff1e292d),
        ),
      ];
    }
    final win = desk.contextWindowTokens;
    final fillCells = win > 0
        ? (desk.contextFillFraction * totalCells).round().clamp(0, totalCells)
        : 0;
    final splitTotal =
        desk.inputTokens +
        desk.cacheReadTokens +
        desk.cacheCreationTokens +
        desk.outputTokens;

    final buckets = <_ContextBucket>[];
    var assigned = 0;

    if (fillCells > 0 && splitTotal > 0) {
      final raw = [
        ('Input', desk.inputTokens, const Color(0xff7fd1c7)),
        ('Cache Read', desk.cacheReadTokens, const Color(0xff5fd38d)),
        ('Cache Write', desk.cacheCreationTokens, const Color(0xffcfa8ff)),
        ('Output', desk.outputTokens, const Color(0xffffc857)),
      ];
      for (final (label, tok, color) in raw) {
        if (tok <= 0) continue;
        final remaining = fillCells - assigned;
        if (remaining <= 0) break;
        final share = ((tok / splitTotal) * fillCells).round().clamp(
          1,
          remaining,
        );
        if (share > 0) {
          buckets.add(
            _ContextBucket(
              label: label,
              tokens: tok,
              cells: share,
              color: color,
            ),
          );
          assigned += share;
        }
      }
    }

    if (fillCells > assigned) {
      final rem = fillCells - assigned;
      final remTok = math.max(0, desk.contextUsedTokens - splitTotal);
      buckets.add(
        _ContextBucket(
          label: 'Context',
          tokens: remTok > 0 ? remTok : desk.contextUsedTokens,
          cells: rem,
          color: const Color(0xff7fd1c7),
        ),
      );
      assigned = fillCells;
    }

    final freeCells = totalCells - assigned;
    final freeTokens = win > 0 ? math.max(0, win - desk.contextUsedTokens) : 0;
    buckets.add(
      _ContextBucket(
        label: 'Free Space',
        tokens: freeTokens,
        cells: freeCells,
        color: const Color(0xff1e292d),
      ),
    );
    return buckets;
  }

  _ContextBucket _bucketForCell(List<_ContextBucket> buckets, int cellIdx) {
    var cursor = 0;
    for (final b in buckets) {
      if (cellIdx < cursor + b.cells) return b;
      cursor += b.cells;
    }
    return buckets.last;
  }

  @override
  Widget build(BuildContext context) {
    final desk = widget.desk;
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
    final buckets = _buildBuckets(desk);
    final inspected = _inspectedCell != null
        ? _bucketForCell(buckets, _inspectedCell!.clamp(0, 199))
        : null;
    final awaitingTranscript =
        desk.model == null &&
        desk.totalTokens == 0 &&
        desk.contextUsedTokens == 0;
    final lastAgo = formatRelativeAge(desk.lastEventMs, widget.now);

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
        child: SingleChildScrollView(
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
                              fontSize: 14.5,
                              fontWeight: FontWeight.w700,
                              color: Color(0xffffffff),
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
                              color: const Color(0xff243236),
                              borderRadius: BorderRadius.circular(4),
                            ),
                            child: Text(
                              desk.agentKind!,
                              style: const TextStyle(
                                fontSize: 11,
                                fontWeight: FontWeight.w600,
                                color: Color(0xffcfe0e3),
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
                    iconSize: 18,
                    padding: EdgeInsets.zero,
                    constraints: const BoxConstraints(
                      minWidth: 26,
                      minHeight: 26,
                    ),
                    onPressed: widget.onClose,
                    icon: const Icon(Icons.close, color: Color(0xffb5c7c9)),
                  ),
                ],
              ),
              const SizedBox(height: 5),
              Wrap(
                spacing: 8,
                runSpacing: 4,
                crossAxisAlignment: WrapCrossAlignment.center,
                children: [
                  Text(
                    stateLabel,
                    style: TextStyle(
                      fontSize: 12.5,
                      fontWeight: FontWeight.w700,
                      color: stateColor,
                    ),
                  ),
                  Text(
                    awaitingTranscript
                        ? 'awaiting transcript | $lastAgo'
                        : '${desk.model ?? 'unknown model'} | ${formatCompactTokens(desk.totalTokens)} tok | ${formatUsdMicros(desk.estimatedCostUsdMicros)} | $lastAgo',
                    style: const TextStyle(
                      fontSize: 12,
                      color: Color(0xffc2d2d5),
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
                            fontSize: 11.5,
                            color: Color(0xffffd88a),
                          ),
                        ),
                      ),
                  ],
                ),
              ],
              const SizedBox(height: 8),
              if (_showGrid)
                LayoutBuilder(
                  builder: (context, gridConstraints) {
                    final gridW = gridConstraints.maxWidth;
                    const cols = 25;
                    const rows = 8;
                    const gap = 2.0;
                    final cellSize = ((gridW - gap * (cols - 1)) / cols).clamp(
                      4.0,
                      16.0,
                    );
                    final exactW = cellSize * cols + gap * (cols - 1);
                    final exactH = cellSize * rows + gap * (rows - 1);
                    return GestureDetector(
                      onTapDown: (d) {
                        final c = (d.localPosition.dx / (cellSize + gap))
                            .floor()
                            .clamp(0, cols - 1);
                        final r = (d.localPosition.dy / (cellSize + gap))
                            .floor()
                            .clamp(0, rows - 1);
                        setState(() => _inspectedCell = r * cols + c);
                      },
                      child: CustomPaint(
                        size: Size(exactW, exactH),
                        painter: _ContextGridPainter(
                          buckets: buckets,
                          cols: cols,
                          rows: rows,
                          cellSize: cellSize,
                          gap: gap,
                          selectedCell: _inspectedCell,
                        ),
                      ),
                    );
                  },
                )
              else
                ClipRRect(
                  borderRadius: BorderRadius.circular(4),
                  child: SizedBox(
                    height: 8,
                    child: Row(
                      children: [
                        for (final b in buckets)
                          if (b.cells > 0)
                            Expanded(
                              flex: b.cells,
                              child: Container(color: b.color),
                            ),
                      ],
                    ),
                  ),
                ),
              const SizedBox(height: 6),
              Wrap(
                spacing: 10,
                runSpacing: 4,
                children: [
                  for (final b in buckets)
                    Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        Container(
                          width: 8,
                          height: 8,
                          decoration: BoxDecoration(
                            color: b.color,
                            borderRadius: BorderRadius.circular(2),
                            border: Border.all(
                              color: const Color(0x55ffffff),
                              width: 0.5,
                            ),
                          ),
                        ),
                        const SizedBox(width: 4),
                        Text(
                          b.tokens > 0
                              ? '${b.label} ${formatCompactTokens(b.tokens)}'
                              : b.label,
                          style: const TextStyle(
                            fontSize: 11,
                            color: Color(0xffc2d2d5),
                          ),
                        ),
                      ],
                    ),
                ],
              ),
              if (_showGrid && inspected != null) ...[
                const SizedBox(height: 4),
                Text(
                  'Cell #${_inspectedCell! + 1}: ${inspected.label} '
                  '(${(inspected.cells * 0.5).toStringAsFixed(1)}% window, '
                  '${formatCompactTokens(inspected.tokens)} tok)',
                  style: const TextStyle(
                    fontSize: 11,
                    fontWeight: FontWeight.w600,
                    color: Color(0xff7fd1c7),
                  ),
                ),
              ],
              const SizedBox(height: 8),
              Row(
                children: [
                  Expanded(
                    child: Text(
                      awaitingTranscript
                          ? 'Transcript pending (${desk.monitorCount} monitor${desk.monitorCount == 1 ? '' : 's'})'
                          : desk.contextWindowTokens > 0
                          ? 'Context ${formatCompactTokens(desk.contextUsedTokens)} / ${formatCompactTokens(desk.contextWindowTokens)} (${desk.monitorCount} monitors)'
                          : '${desk.monitorCount} monitor${desk.monitorCount == 1 ? '' : 's'}',
                      style: const TextStyle(
                        fontSize: 11.5,
                        color: Color(0xffb5c7c9),
                      ),
                    ),
                  ),
                  const SizedBox(width: 6),
                  InkWell(
                    borderRadius: BorderRadius.circular(6),
                    onTap: () => setState(() => _showGrid = !_showGrid),
                    child: Padding(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 6,
                        vertical: 4,
                      ),
                      child: Text(
                        _showGrid ? 'Grid ▴' : 'Grid ▾',
                        style: const TextStyle(
                          fontSize: 11.5,
                          fontWeight: FontWeight.w600,
                          color: Color(0xff7fd1c7),
                        ),
                      ),
                    ),
                  ),
                ],
              ),
              const SizedBox(height: 8),
              Align(
                alignment: Alignment.centerRight,
                child: Wrap(
                  spacing: 8,
                  runSpacing: 6,
                  alignment: WrapAlignment.end,
                  children: [
                    OutlinedButton(
                      style: OutlinedButton.styleFrom(
                        visualDensity: VisualDensity.compact,
                        side: const BorderSide(color: Color(0xff4a6065)),
                        foregroundColor: const Color(0xffd2dfe1),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 8,
                          vertical: 5,
                        ),
                      ),
                      onPressed: widget.onDismissDesk,
                      child: const Text(
                        'Clear Desk',
                        style: TextStyle(
                          fontSize: 11.5,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                    ),
                    desk.hasTerminalSession
                        ? FilledButton.tonal(
                            style: FilledButton.styleFrom(
                              visualDensity: VisualDensity.compact,
                              backgroundColor: isWaiting
                                  ? const Color(0xffffc857)
                                  : const Color(0xff253b40),
                              foregroundColor: isWaiting
                                  ? Colors.black
                                  : const Color(0xffffffff),
                              padding: const EdgeInsets.symmetric(
                                horizontal: 10,
                                vertical: 5,
                              ),
                            ),
                            onPressed: widget.onJumpToSession,
                            child: Text(
                              isWaiting
                                  ? 'Review Approval'
                                  : 'Jump to Terminal',
                              style: const TextStyle(
                                fontSize: 12,
                                fontWeight: FontWeight.w700,
                              ),
                            ),
                          )
                        : Tooltip(
                            message: 'Running outside a Triage terminal',
                            child: FilledButton.tonal(
                              style: FilledButton.styleFrom(
                                visualDensity: VisualDensity.compact,
                                padding: const EdgeInsets.symmetric(
                                  horizontal: 10,
                                  vertical: 5,
                                ),
                              ),
                              onPressed: null,
                              child: const Text(
                                'External session',
                                style: TextStyle(
                                  fontSize: 12,
                                  fontWeight: FontWeight.w600,
                                ),
                              ),
                            ),
                          ),
                  ],
                ),
              ),
              if (desk.recentEvents.isNotEmpty) ...[
                const SizedBox(height: 8),
                const Divider(height: 1, color: Color(0xff232c2f)),
                const SizedBox(height: 6),
                for (final event in desk.recentEvents.take(5))
                  Padding(
                    padding: const EdgeInsets.only(bottom: 3),
                    child: Row(
                      children: [
                        Text(
                          formatRelativeAge(event.timestampMs, widget.now),
                          style: const TextStyle(
                            fontSize: 11,
                            color: Color(0xff9eb0b3),
                          ),
                        ),
                        if (event.toolName != null &&
                            event.toolName!.trim().isNotEmpty) ...[
                          const SizedBox(width: 5),
                          Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 4,
                              vertical: 1,
                            ),
                            decoration: BoxDecoration(
                              color: const Color(0xff1e292c),
                              borderRadius: BorderRadius.circular(3),
                            ),
                            child: Text(
                              event.toolName!,
                              style: const TextStyle(
                                fontSize: 10.5,
                                color: Color(0xff7fd1c7),
                              ),
                            ),
                          ),
                        ],
                        const SizedBox(width: 6),
                        Expanded(
                          child: Text(
                            event.summary,
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(
                              fontSize: 11.5,
                              color: Color(0xffd2dfe1),
                            ),
                          ),
                        ),
                      ],
                    ),
                  ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

class _ContextGridPainter extends CustomPainter {
  _ContextGridPainter({
    required this.buckets,
    required this.cols,
    required this.rows,
    required this.cellSize,
    required this.gap,
    this.selectedCell,
  });

  final List<_ContextBucket> buckets;
  final int cols;
  final int rows;
  final double cellSize;
  final double gap;
  final int? selectedCell;

  @override
  void paint(Canvas canvas, Size size) {
    var bucketIdx = 0;
    var bucketLeft = buckets.isNotEmpty ? buckets[0].cells : 0;

    for (var r = 0; r < rows; r++) {
      for (var c = 0; c < cols; c++) {
        final idx = r * cols + c;
        while (bucketLeft <= 0 && bucketIdx + 1 < buckets.length) {
          bucketIdx++;
          bucketLeft = buckets[bucketIdx].cells;
        }
        final color = buckets[bucketIdx].color;
        bucketLeft--;

        final rect = Rect.fromLTWH(
          c * (cellSize + gap),
          r * (cellSize + gap),
          cellSize,
          cellSize,
        );
        canvas.drawRRect(
          RRect.fromRectAndRadius(rect, const Radius.circular(1.5)),
          Paint()..color = color,
        );
        if (selectedCell == idx) {
          canvas.drawRRect(
            RRect.fromRectAndRadius(rect, const Radius.circular(1.5)),
            Paint()
              ..color = Colors.white
              ..style = PaintingStyle.stroke
              ..strokeWidth = 1.2,
          );
        }
      }
    }
  }

  @override
  bool shouldRepaint(covariant _ContextGridPainter oldDelegate) {
    return oldDelegate.buckets != buckets ||
        oldDelegate.selectedCell != selectedCell ||
        oldDelegate.cellSize != cellSize;
  }
}

enum _WhiteboardTab { sessions, byAgent, byModel, board }

class _WhiteboardBreakdownCard extends StatefulWidget {
  const _WhiteboardBreakdownCard({
    required this.scene,
    required this.now,
    required this.onClose,
    required this.onSelectDesk,
    required this.onJumpToSession,
  });

  final VirtualOfficeScene scene;
  final DateTime now;
  final VoidCallback onClose;
  final ValueChanged<String> onSelectDesk;
  final ValueChanged<String> onJumpToSession;

  @override
  State<_WhiteboardBreakdownCard> createState() =>
      _WhiteboardBreakdownCardState();
}

class _WhiteboardBreakdownCardState extends State<_WhiteboardBreakdownCard> {
  _WhiteboardTab _tab = _WhiteboardTab.sessions;
  final TextEditingController _searchController = TextEditingController();
  String _sessionQuery = '';

  @override
  void dispose() {
    _searchController.dispose();
    super.dispose();
  }

  List<OfficeDeskNode> _filterDesks(List<OfficeDeskNode> desks) {
    final q = _sessionQuery.trim().toLowerCase();
    if (q.isEmpty) return desks;
    return desks.where((d) {
      return d.label.toLowerCase().contains(q) ||
          d.sessionId.toLowerCase().contains(q) ||
          (d.agentKind ?? '').toLowerCase().contains(q) ||
          (d.model ?? '').toLowerCase().contains(q);
    }).toList();
  }

  List<({String name, int count, int tokens, int costMicros})> _aggregate(
    String Function(OfficeDeskNode d) keyOf,
  ) {
    final map = <String, ({int count, int tokens, int costMicros})>{};
    for (final d in widget.scene.allDesks) {
      final k = keyOf(d);
      final prev = map[k] ?? (count: 0, tokens: 0, costMicros: 0);
      map[k] = (
        count: prev.count + 1,
        tokens: prev.tokens + d.totalTokens,
        costMicros: prev.costMicros + d.estimatedCostUsdMicros,
      );
    }
    final list = [
      for (final e in map.entries)
        (
          name: e.key,
          count: e.value.count,
          tokens: e.value.tokens,
          costMicros: e.value.costMicros,
        ),
    ]..sort((a, b) => b.tokens.compareTo(a.tokens));
    return list;
  }

  @override
  Widget build(BuildContext context) {
    final wb = widget.scene.whiteboard;
    final desks = widget.scene.allDesks;
    final maxDeskTok = desks.fold<int>(1, (m, d) => math.max(m, d.totalTokens));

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
        child: SingleChildScrollView(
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
                        fontSize: 14.5,
                        fontWeight: FontWeight.w700,
                        color: Color(0xffffffff),
                      ),
                    ),
                  ),
                  IconButton(
                    tooltip: 'Close whiteboard',
                    iconSize: 18,
                    padding: EdgeInsets.zero,
                    constraints: const BoxConstraints(
                      minWidth: 26,
                      minHeight: 26,
                    ),
                    onPressed: widget.onClose,
                    icon: const Icon(Icons.close, color: Color(0xffc9c0b5)),
                  ),
                ],
              ),
              const SizedBox(height: 5),
              Text(
                'Active ${wb.activeAgents}  |  Waiting ${wb.waitingApprovals}  |  '
                '${formatCompactTokens(wb.totalTokens)} tok  |  '
                '${formatUsdMicros(wb.totalCostUsdMicros)}',
                style: const TextStyle(
                  fontSize: 12.5,
                  color: Color(0xffe6dfd5),
                ),
              ),
              const SizedBox(height: 6),
              Wrap(
                spacing: 6,
                runSpacing: 4,
                children: [
                  for (final (tab, label) in [
                    (_WhiteboardTab.sessions, 'Sessions'),
                    (_WhiteboardTab.byAgent, 'By Agent'),
                    (_WhiteboardTab.byModel, 'By Model'),
                    (_WhiteboardTab.board, 'Board'),
                  ])
                    ChoiceChip(
                      label: Text(label),
                      selected: _tab == tab,
                      visualDensity: VisualDensity.compact,
                      labelStyle: TextStyle(
                        fontSize: 12,
                        fontWeight: FontWeight.w600,
                        color: _tab == tab
                            ? const Color(0xffffffff)
                            : const Color(0xffc2d2d5),
                      ),
                      selectedColor: const Color(0xff234544),
                      backgroundColor: const Color(0xff24201c),
                      side: BorderSide(
                        color: _tab == tab
                            ? const Color(0xff7fd1c7)
                            : const Color(0xff4a423b),
                      ),
                      onSelected: (_) => setState(() => _tab = tab),
                    ),
                ],
              ),
              if (desks.isNotEmpty) ...[
                const SizedBox(height: 8),
                const Divider(height: 1, color: Color(0xff2e2a26)),
                const SizedBox(height: 8),
                if (_tab == _WhiteboardTab.sessions) ...[
                  if (wb.totalTokens > 0) ...[
                    Wrap(
                      spacing: 8,
                      runSpacing: 4,
                      children: [
                        _MiniStatBadge(
                          'In ${formatCompactTokens(wb.totalInputTokens)}',
                          const Color(0xff7fd1c7),
                        ),
                        _MiniStatBadge(
                          'Cache ${formatCompactTokens(wb.totalCacheReadTokens + wb.totalCacheCreationTokens)}',
                          const Color(0xff5fd38d),
                        ),
                        _MiniStatBadge(
                          'Out ${formatCompactTokens(wb.totalOutputTokens)}',
                          const Color(0xffffc857),
                        ),
                      ],
                    ),
                    const SizedBox(height: 6),
                  ],
                  if (desks.length > 8) ...[
                    SizedBox(
                      height: 34,
                      child: TextField(
                        controller: _searchController,
                        onChanged: (v) => setState(() => _sessionQuery = v),
                        style: const TextStyle(
                          fontSize: 12.5,
                          color: Color(0xfff4efe8),
                        ),
                        decoration: InputDecoration(
                          isDense: true,
                          hintText: 'Filter ${desks.length} sessions...',
                          hintStyle: const TextStyle(
                            fontSize: 12.5,
                            color: Color(0xff9bb0b3),
                          ),
                          prefixIcon: const Icon(
                            Icons.search,
                            size: 16,
                            color: Color(0xff9bb0b3),
                          ),
                          suffixIcon: _sessionQuery.isNotEmpty
                              ? IconButton(
                                  tooltip: 'Clear session filter',
                                  padding: EdgeInsets.zero,
                                  icon: const Icon(
                                    Icons.close,
                                    size: 15,
                                    color: Color(0xffb5c7c9),
                                  ),
                                  onPressed: () {
                                    _searchController.clear();
                                    setState(() => _sessionQuery = '');
                                  },
                                )
                              : null,
                          filled: true,
                          fillColor: const Color(0xff24201c),
                          contentPadding: const EdgeInsets.symmetric(
                            horizontal: 10,
                            vertical: 7,
                          ),
                          border: OutlineInputBorder(
                            borderRadius: BorderRadius.circular(8),
                            borderSide: const BorderSide(
                              color: Color(0xff4a423b),
                            ),
                          ),
                          enabledBorder: OutlineInputBorder(
                            borderRadius: BorderRadius.circular(8),
                            borderSide: const BorderSide(
                              color: Color(0xff4a423b),
                            ),
                          ),
                          focusedBorder: OutlineInputBorder(
                            borderRadius: BorderRadius.circular(8),
                            borderSide: const BorderSide(
                              color: Color(0xff7fd1c7),
                            ),
                          ),
                        ),
                      ),
                    ),
                    const SizedBox(height: 8),
                  ],
                  Builder(
                    builder: (context) {
                      final filtered = _filterDesks(desks);
                      if (filtered.isEmpty) {
                        return const Padding(
                          padding: EdgeInsets.symmetric(vertical: 12),
                          child: Text(
                            'No matching sessions.',
                            style: TextStyle(
                              fontSize: 12.5,
                              color: Color(0xffb5c2c4),
                            ),
                          ),
                        );
                      }
                      Widget buildDeskRow(OfficeDeskNode desk) {
                        return Padding(
                          padding: const EdgeInsets.only(bottom: 5),
                          child: InkWell(
                            borderRadius: BorderRadius.circular(6),
                            onTap: () => widget.onSelectDesk(desk.sessionId),
                            child: Padding(
                              padding: const EdgeInsets.symmetric(
                                horizontal: 4,
                                vertical: 3,
                              ),
                              child: Column(
                                crossAxisAlignment: CrossAxisAlignment.start,
                                children: [
                                  Row(
                                    children: [
                                      Expanded(
                                        child: Text(
                                          desk.label,
                                          maxLines: 1,
                                          overflow: TextOverflow.ellipsis,
                                          style: const TextStyle(
                                            fontSize: 12.5,
                                            fontWeight: FontWeight.w600,
                                            color: Color(0xfff4efe8),
                                          ),
                                        ),
                                      ),
                                      const SizedBox(width: 6),
                                      Text(
                                        formatRelativeAge(
                                          desk.lastEventMs,
                                          widget.now,
                                        ),
                                        style: const TextStyle(
                                          fontSize: 11,
                                          color: Color(0xffb5c2c4),
                                        ),
                                      ),
                                      const SizedBox(width: 8),
                                      Text(
                                        '${formatCompactTokens(desk.totalTokens)} tok  '
                                        '${formatUsdMicros(desk.estimatedCostUsdMicros)}',
                                        style: const TextStyle(
                                          fontSize: 11.5,
                                          color: Color(0xffbed0d3),
                                        ),
                                      ),
                                      const SizedBox(width: 6),
                                      desk.hasTerminalSession
                                          ? Tooltip(
                                              message: 'Jump to Terminal',
                                              child: GestureDetector(
                                                onTap: () =>
                                                    widget.onJumpToSession(
                                                      desk.sessionId,
                                                    ),
                                                child: const Icon(
                                                  Icons.open_in_new,
                                                  size: 14,
                                                  color: Color(0xff7fd1c7),
                                                ),
                                              ),
                                            )
                                          : const Tooltip(
                                              message:
                                                  'External session (no Triage terminal)',
                                              child: Icon(
                                                Icons.link_off,
                                                size: 14,
                                                color: Color(0xff6b777a),
                                              ),
                                            ),
                                    ],
                                  ),
                                  const SizedBox(height: 3),
                                  ClipRRect(
                                    borderRadius: BorderRadius.circular(2),
                                    child: LinearProgressIndicator(
                                      value: (desk.totalTokens / maxDeskTok)
                                          .clamp(0.05, 1.0),
                                      minHeight: 3,
                                      backgroundColor: const Color(0xff29241f),
                                      valueColor: AlwaysStoppedAnimation<Color>(
                                        desk.mood ==
                                                OfficeWorkerMood.waitingApproval
                                            ? const Color(0xffffc857)
                                            : const Color(0xff7fd1c7),
                                      ),
                                    ),
                                  ),
                                ],
                              ),
                            ),
                          ),
                        );
                      }

                      if (filtered.length <= 6) {
                        return Column(
                          mainAxisSize: MainAxisSize.min,
                          children: [
                            for (final desk in filtered) buildDeskRow(desk),
                          ],
                        );
                      }
                      return ConstrainedBox(
                        constraints: const BoxConstraints(maxHeight: 260),
                        child: ListView.builder(
                          shrinkWrap: true,
                          itemCount: filtered.length,
                          itemBuilder: (_, idx) => buildDeskRow(filtered[idx]),
                        ),
                      );
                    },
                  ),
                ] else if (_tab == _WhiteboardTab.byAgent ||
                    _tab == _WhiteboardTab.byModel) ...[
                  Builder(
                    builder: (context) {
                      final rows = _aggregate(
                        (d) => _tab == _WhiteboardTab.byAgent
                            ? ((d.agentKind ?? '').trim().isNotEmpty
                                  ? d.agentKind!
                                  : 'unknown')
                            : ((d.model ?? '').trim().isNotEmpty
                                  ? d.model!
                                  : 'model pending'),
                      );
                      final maxRow = rows.fold<int>(
                        1,
                        (m, r) => math.max(m, r.tokens),
                      );
                      return Column(
                        children: [
                          for (final r in rows)
                            Padding(
                              padding: const EdgeInsets.only(bottom: 6),
                              child: Column(
                                crossAxisAlignment: CrossAxisAlignment.start,
                                children: [
                                  Row(
                                    children: [
                                      Expanded(
                                        child: Text(
                                          '${r.name} (${r.count})',
                                          maxLines: 1,
                                          overflow: TextOverflow.ellipsis,
                                          style: const TextStyle(
                                            fontSize: 12.5,
                                            fontWeight: FontWeight.w600,
                                            color: Color(0xfff4efe8),
                                          ),
                                        ),
                                      ),
                                      Text(
                                        '${formatCompactTokens(r.tokens)} tok  ${formatUsdMicros(r.costMicros)}',
                                        style: const TextStyle(
                                          fontSize: 11.5,
                                          color: Color(0xffbed0d3),
                                        ),
                                      ),
                                    ],
                                  ),
                                  const SizedBox(height: 3),
                                  ClipRRect(
                                    borderRadius: BorderRadius.circular(2),
                                    child: LinearProgressIndicator(
                                      value: (r.tokens / maxRow).clamp(
                                        0.06,
                                        1.0,
                                      ),
                                      minHeight: 4,
                                      backgroundColor: const Color(0xff29241f),
                                      valueColor:
                                          const AlwaysStoppedAnimation<Color>(
                                            Color(0xff5fd38d),
                                          ),
                                    ),
                                  ),
                                ],
                              ),
                            ),
                        ],
                      );
                    },
                  ),
                ] else ...[
                  // Kanban Session Board: Active / Waiting / Idle sticky notes.
                  Row(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      for (final (title, colDesks, accent) in [
                        (
                          'Active',
                          desks
                              .where(
                                (d) =>
                                    d.mood == OfficeWorkerMood.typing ||
                                    d.mood == OfficeWorkerMood.thinking,
                              )
                              .toList(),
                          const Color(0xff5fd38d),
                        ),
                        (
                          'Waiting',
                          desks
                              .where(
                                (d) =>
                                    d.mood ==
                                        OfficeWorkerMood.waitingApproval ||
                                    d.mood == OfficeWorkerMood.errorSpark,
                              )
                              .toList(),
                          const Color(0xffffc857),
                        ),
                        (
                          'Idle',
                          desks
                              .where(
                                (d) =>
                                    d.mood == OfficeWorkerMood.napping ||
                                    d.mood == OfficeWorkerMood.completed,
                              )
                              .toList(),
                          const Color(0xff9bb0b3),
                        ),
                      ])
                        Expanded(
                          child: Padding(
                            padding: const EdgeInsets.symmetric(horizontal: 3),
                            child: Column(
                              crossAxisAlignment: CrossAxisAlignment.start,
                              children: [
                                Text(
                                  '$title (${colDesks.length})',
                                  style: TextStyle(
                                    fontSize: 11.5,
                                    fontWeight: FontWeight.w700,
                                    color: accent,
                                  ),
                                ),
                                const SizedBox(height: 4),
                                if (colDesks.isEmpty)
                                  const Text(
                                    'None',
                                    style: TextStyle(
                                      fontSize: 11,
                                      color: Color(0xff8a837b),
                                    ),
                                  )
                                else ...[
                                  for (final d in colDesks.take(12))
                                    Padding(
                                      padding: const EdgeInsets.only(bottom: 4),
                                      child: InkWell(
                                        onTap: () =>
                                            widget.onSelectDesk(d.sessionId),
                                        borderRadius: BorderRadius.circular(5),
                                        child: Container(
                                          width: double.infinity,
                                          padding: const EdgeInsets.all(6),
                                          decoration: BoxDecoration(
                                            color: const Color(0xff26231f),
                                            borderRadius: BorderRadius.circular(
                                              5,
                                            ),
                                            border: Border.all(
                                              color: accent.withValues(
                                                alpha: 0.45,
                                              ),
                                            ),
                                          ),
                                          child: Column(
                                            crossAxisAlignment:
                                                CrossAxisAlignment.start,
                                            children: [
                                              Text(
                                                d.label,
                                                maxLines: 1,
                                                overflow: TextOverflow.ellipsis,
                                                style: const TextStyle(
                                                  fontSize: 11.5,
                                                  fontWeight: FontWeight.w700,
                                                  color: Color(0xfff4efe8),
                                                ),
                                              ),
                                              if (d.bubbleText != null) ...[
                                                const SizedBox(height: 2),
                                                Text(
                                                  d.bubbleText!,
                                                  maxLines: 1,
                                                  overflow:
                                                      TextOverflow.ellipsis,
                                                  style: const TextStyle(
                                                    fontSize: 10.5,
                                                    color: Color(0xffccc2b6),
                                                  ),
                                                ),
                                              ],
                                            ],
                                          ),
                                        ),
                                      ),
                                    ),
                                  if (colDesks.length > 12)
                                    Padding(
                                      padding: const EdgeInsets.only(top: 2),
                                      child: Text(
                                        '+${colDesks.length - 12} more',
                                        style: const TextStyle(
                                          fontSize: 10.5,
                                          fontWeight: FontWeight.w600,
                                          color: Color(0xffb5c2c4),
                                        ),
                                      ),
                                    ),
                                ],
                              ],
                            ),
                          ),
                        ),
                    ],
                  ),
                ],
              ],
            ],
          ),
        ),
      ),
    );
  }
}

class _MiniStatBadge extends StatelessWidget {
  const _MiniStatBadge(this.text, this.color);

  final String text;
  final Color color;

  @override
  Widget build(BuildContext context) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
      decoration: BoxDecoration(
        color: color.withValues(alpha: 0.14),
        borderRadius: BorderRadius.circular(4),
        border: Border.all(color: color.withValues(alpha: 0.45)),
      ),
      child: Text(
        text,
        style: TextStyle(
          fontSize: 11,
          fontWeight: FontWeight.w600,
          color: color,
        ),
      ),
    );
  }
}

class _OfficeSettingsPopover extends StatelessWidget {
  const _OfficeSettingsPopover({
    required this.scene,
    required this.weather,
    required this.lightsOn,
    required this.doorOpen,
    required this.canUse3d,
    required this.show3d,
    required this.labelDensity,
    required this.showLiveTicker,
    required this.showAmbientLife,
    required this.hasClockOverride,
    required this.clockMinutes,
    required this.onClockMinutesChanged,
    required this.onResetClock,
    required this.onSelectWeather,
    required this.onToggle3d,
    required this.onSelectLabelDensity,
    required this.onToggleLiveTicker,
    required this.onToggleAmbient,
    required this.onToggleLights,
    required this.onToggleDoor,
    required this.onBrewCoffee,
    required this.onPetCat,
    required this.onPetDog,
    required this.onClose,
  });

  final VirtualOfficeScene scene;
  final OfficeWeather weather;
  final bool lightsOn;
  final bool doorOpen;
  final bool canUse3d;
  final bool show3d;
  final OfficeLabelDensity labelDensity;
  final bool showLiveTicker;
  final bool showAmbientLife;
  final bool hasClockOverride;
  final int clockMinutes;
  final ValueChanged<int> onClockMinutesChanged;
  final VoidCallback onResetClock;
  final ValueChanged<OfficeWeather> onSelectWeather;
  final VoidCallback onToggle3d;
  final ValueChanged<OfficeLabelDensity> onSelectLabelDensity;
  final VoidCallback onToggleLiveTicker;
  final VoidCallback onToggleAmbient;
  final VoidCallback onToggleLights;
  final VoidCallback onToggleDoor;
  final VoidCallback onBrewCoffee;
  final VoidCallback onPetCat;
  final VoidCallback onPetDog;
  final VoidCallback onClose;

  @override
  Widget build(BuildContext context) {
    final phaseLabel = switch (scene.skyPhase) {
      OfficeSkyPhase.dawn => 'Dawn',
      OfficeSkyPhase.day => 'Day',
      OfficeSkyPhase.sunset => 'Sunset',
      OfficeSkyPhase.night => 'Night',
    };
    return Material(
      color: const Color(0xf5131b1e),
      borderRadius: BorderRadius.circular(12),
      elevation: 8,
      child: Container(
        padding: const EdgeInsets.all(12),
        decoration: BoxDecoration(
          borderRadius: BorderRadius.circular(12),
          border: Border.all(color: const Color(0xff42837d)),
        ),
        child: SingleChildScrollView(
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              Row(
                children: [
                  const Icon(Icons.tune, size: 16, color: Color(0xff7fd1c7)),
                  const SizedBox(width: 6),
                  const Expanded(
                    child: Text(
                      'Office Atmosphere',
                      style: TextStyle(
                        fontSize: 13.5,
                        fontWeight: FontWeight.w700,
                        color: Color(0xffffffff),
                      ),
                    ),
                  ),
                  IconButton(
                    tooltip: 'Close scene settings',
                    iconSize: 16,
                    padding: EdgeInsets.zero,
                    constraints: const BoxConstraints(
                      minWidth: 24,
                      minHeight: 24,
                    ),
                    onPressed: onClose,
                    icon: const Icon(Icons.close, color: Color(0xffb5c7c9)),
                  ),
                ],
              ),
              const SizedBox(height: 8),
              const Text(
                'Display',
                style: TextStyle(
                  fontSize: 12,
                  fontWeight: FontWeight.w600,
                  color: Color(0xffcfe0e3),
                ),
              ),
              const SizedBox(height: 4),
              Wrap(
                spacing: 6,
                runSpacing: 4,
                children: [
                  if (canUse3d)
                    _RoomActionChip(
                      icon: show3d ? Icons.view_in_ar : Icons.layers_outlined,
                      label: show3d ? '3D' : '2D',
                      active: show3d,
                      onTap: onToggle3d,
                    ),
                  _RoomActionChip(
                    icon: Icons.bolt_outlined,
                    label: 'Live',
                    active: showLiveTicker,
                    onTap: onToggleLiveTicker,
                  ),
                  _RoomActionChip(
                    icon: Icons.pets_outlined,
                    label: showAmbientLife ? 'Ambient On' : 'Ambient Off',
                    active: showAmbientLife,
                    onTap: onToggleAmbient,
                  ),
                ],
              ),
              const SizedBox(height: 8),
              const Text(
                'Labels',
                style: TextStyle(
                  fontSize: 12,
                  fontWeight: FontWeight.w600,
                  color: Color(0xffcfe0e3),
                ),
              ),
              const SizedBox(height: 4),
              Wrap(
                spacing: 6,
                runSpacing: 4,
                children: [
                  for (final d in OfficeLabelDensity.values)
                    ChoiceChip(
                      label: Text(d.label),
                      selected: labelDensity == d,
                      visualDensity: VisualDensity.compact,
                      selectedColor: const Color(0xff234544),
                      backgroundColor: const Color(0xff1c272a),
                      side: BorderSide(
                        color: labelDensity == d
                            ? const Color(0xff7fd1c7)
                            : const Color(0xff384b50),
                      ),
                      labelStyle: const TextStyle(
                        fontSize: 11.5,
                        color: Color(0xfff0f5f5),
                      ),
                      onSelected: (_) => onSelectLabelDensity(d),
                    ),
                ],
              ),
              const SizedBox(height: 8),
              Row(
                children: [
                  Expanded(
                    child: Text(
                      'Daylight: ${scene.formattedClock12h} · $phaseLabel',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        fontSize: 12,
                        fontWeight: FontWeight.w600,
                        color: Color(0xffcfe0e3),
                      ),
                    ),
                  ),
                  if (hasClockOverride) ...[
                    const SizedBox(width: 8),
                    GestureDetector(
                      onTap: onResetClock,
                      child: const Text(
                        'Auto',
                        style: TextStyle(
                          fontSize: 11.5,
                          fontWeight: FontWeight.w700,
                          color: Color(0xff7fd1c7),
                        ),
                      ),
                    ),
                  ],
                ],
              ),
              SliderTheme(
                data: SliderTheme.of(context).copyWith(
                  trackHeight: 3,
                  thumbShape: const RoundSliderThumbShape(
                    enabledThumbRadius: 6,
                  ),
                ),
                child: Slider(
                  value: clockMinutes.toDouble().clamp(0, 1439),
                  min: 0,
                  max: 1439,
                  activeColor: const Color(0xff7fd1c7),
                  inactiveColor: const Color(0xff28363a),
                  onChanged: (v) => onClockMinutesChanged(v.round()),
                ),
              ),
              Wrap(
                spacing: 6,
                runSpacing: 4,
                children: [
                  for (final (label, mins) in [
                    ('Dawn', 390),
                    ('Day', 780),
                    ('Sunset', 1080),
                    ('Night', 1320),
                  ])
                    ActionChip(
                      label: Text(label),
                      visualDensity: VisualDensity.compact,
                      backgroundColor: const Color(0xff1c272a),
                      side: const BorderSide(color: Color(0xff384b50)),
                      labelStyle: const TextStyle(
                        fontSize: 11.5,
                        color: Color(0xfff0f5f5),
                      ),
                      onPressed: () => onClockMinutesChanged(mins),
                    ),
                ],
              ),
              if (show3d) ...[
                const SizedBox(height: 8),
                const Text(
                  'Weather',
                  style: TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                    color: Color(0xffcfe0e3),
                  ),
                ),
                const SizedBox(height: 4),
                Wrap(
                  spacing: 6,
                  runSpacing: 4,
                  children: [
                    for (final w in OfficeWeather.values)
                      ChoiceChip(
                        label: Text(w.label),
                        selected: weather == w,
                        visualDensity: VisualDensity.compact,
                        selectedColor: const Color(0xff234544),
                        backgroundColor: const Color(0xff1c272a),
                        side: BorderSide(
                          color: weather == w
                              ? const Color(0xff7fd1c7)
                              : const Color(0xff384b50),
                        ),
                        labelStyle: const TextStyle(
                          fontSize: 11.5,
                          color: Color(0xfff0f5f5),
                        ),
                        onSelected: (_) => onSelectWeather(w),
                      ),
                  ],
                ),
                const SizedBox(height: 8),
                const Text(
                  'Room & Pets',
                  style: TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                    color: Color(0xffcfe0e3),
                  ),
                ),
                const SizedBox(height: 4),
                Wrap(
                  spacing: 6,
                  runSpacing: 4,
                  children: [
                    _RoomActionChip(
                      icon: lightsOn
                          ? Icons.lightbulb_outline
                          : Icons.lightbulb_outlined,
                      label: lightsOn ? 'Lights On' : 'Lights Dim',
                      active: lightsOn,
                      onTap: onToggleLights,
                    ),
                    _RoomActionChip(
                      icon: Icons.door_front_door_outlined,
                      label: doorOpen ? 'Door Open' : 'Door Shut',
                      active: doorOpen,
                      onTap: onToggleDoor,
                    ),
                    _RoomActionChip(
                      icon: Icons.coffee_outlined,
                      label: 'Brew Coffee',
                      active: false,
                      onTap: onBrewCoffee,
                    ),
                    _RoomActionChip(
                      icon: Icons.pets,
                      label: 'Pet Cat',
                      active: false,
                      onTap: onPetCat,
                    ),
                    _RoomActionChip(
                      icon: Icons.pets,
                      label: 'Pet Dog',
                      active: false,
                      onTap: onPetDog,
                    ),
                  ],
                ),
              ],
            ],
          ),
        ),
      ),
    );
  }
}

class _RoomActionChip extends StatelessWidget {
  const _RoomActionChip({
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
    return ActionChip(
      avatar: Icon(
        icon,
        size: 13,
        color: active ? const Color(0xff7fd1c7) : const Color(0xff9bb0b3),
      ),
      label: Text(label),
      visualDensity: VisualDensity.compact,
      backgroundColor: active
          ? const Color(0xff234544)
          : const Color(0xff1c272a),
      side: BorderSide(
        color: active ? const Color(0xff7fd1c7) : const Color(0xff2f4247),
      ),
      labelStyle: const TextStyle(fontSize: 10, color: Color(0xffe6eded)),
      onPressed: onTap,
    );
  }
}

class _VirtualOfficePainter extends CustomPainter {
  _VirtualOfficePainter({
    required this.scene,
    required this.phase,
    required this.workerPositions,
    required this.showAmbientLife,
    this.labelDensity = OfficeLabelDensity.smart,
    this.zoomScale = 1.0,
  });

  final VirtualOfficeScene scene;
  final double phase;
  final Map<String, Offset> workerPositions;
  final bool showAmbientLife;
  final OfficeLabelDensity labelDensity;
  final double zoomScale;

  int _deskLabelPriority(OfficeDeskNode d) {
    if (d.mood == OfficeWorkerMood.waitingApproval) return 0;
    if (d.mood == OfficeWorkerMood.errorSpark) return 1;
    if (d.isSelected) return 2;
    if (d.mood == OfficeWorkerMood.typing ||
        d.mood == OfficeWorkerMood.thinking) {
      return 3;
    }
    return 4;
  }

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

    // Pass 1: paint desks back-to-front by vertical screen coordinate for clean depth.
    final sortedDesks = scene.desks.toList()
      ..sort((a, b) => a.deskPosition.dy.compareTo(b.deskPosition.dy));
    for (final desk in sortedDesks) {
      final wp = workerPositions[desk.sessionId] ?? desk.workerPosition;
      _paintDeskStation(canvas, desk, wp, w, h);
    }

    // Pass 2: paint desk bubbles and nameplates in priority order with collision collapse.
    final labelSortedDesks = scene.desks.toList()
      ..sort((a, b) => _deskLabelPriority(a).compareTo(_deskLabelPriority(b)));
    final occupied = <Rect>[];
    for (final desk in labelSortedDesks) {
      final wp = workerPositions[desk.sessionId] ?? desk.workerPosition;
      _paintDeskLabels(canvas, desk, wp, w, h, occupied);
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
    if (labelDensity == OfficeLabelDensity.all ||
        (labelDensity == OfficeLabelDensity.smart && zoomScale >= 1.35)) {
      _drawText(
        canvas,
        'CAFE',
        pos.translate(-14, 2),
        fontSize: 8,
        weight: FontWeight.w700,
        color: const Color(0xffbca997),
      );
    }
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
    if (scene.whiteboard.waitingApprovals > 0 ||
        labelDensity == OfficeLabelDensity.all) {
      _drawNameTag(
        canvas,
        'You (Review)',
        sofaCenter.translate(4, 30),
        highlight: scene.whiteboard.waitingApprovals > 0,
      );
    }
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
    if (labelDensity == OfficeLabelDensity.all ||
        (labelDensity == OfficeLabelDensity.smart && zoomScale >= 1.55)) {
      _drawNameTag(canvas, resident.name, pos.translate(0, 19));
    }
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
  }

  String _shortLabel(String raw, int maxLen) {
    final trimmed = raw.trim();
    final slash = trimmed.lastIndexOf('/');
    final effective = (slash >= 0 && slash < trimmed.length - 1)
        ? trimmed.substring(slash + 1).trim()
        : trimmed;
    final base = effective.isNotEmpty ? effective : trimmed;
    return truncateRunesWithEllipsis(
      base,
      maxLen,
      trimRightBeforeEllipsis: false,
    );
  }

  void _paintDeskLabels(
    Canvas canvas,
    OfficeDeskNode desk,
    Offset normWorkerPos,
    double w,
    double h,
    List<Rect> occupied,
  ) {
    final center = Offset(desk.deskPosition.dx * w, desk.deskPosition.dy * h);
    final workerPos = Offset(normWorkerPos.dx * w, normWorkerPos.dy * h);
    final accent = _agentAccentColor(desk.agentKind);
    final isSelected = desk.isSelected;
    final isWaiting = desk.mood == OfficeWorkerMood.waitingApproval;
    final isError = desk.mood == OfficeWorkerMood.errorSpark;
    final isPriority = isWaiting || isError || isSelected;
    final bob =
        (desk.mood == OfficeWorkerMood.typing ||
            desk.mood == OfficeWorkerMood.thinking)
        ? math.sin(phase * math.pi * 16 + center.dx) * 1.8
        : desk.mood == OfficeWorkerMood.waitingApproval
        ? math.sin(phase * math.pi * 6) * 2.0
        : 0.0;

    final showBubble =
        desk.bubbleText != null &&
        (labelDensity == OfficeLabelDensity.all ||
            isPriority ||
            (labelDensity == OfficeLabelDensity.smart && zoomScale >= 1.35));
    if (showBubble) {
      final bubbleAnchor = workerPos.translate(0, -32 + bob * 0.5);
      final bw = desk.bubbleText!.length * 7.6 + 16.0;
      const bh = 24.0;
      final left = (bubbleAnchor.dx - bw / 2).clamp(6.0, 880.0 - bw - 6.0);
      final top = (bubbleAnchor.dy - bh).clamp(4.0, 560.0 - bh - 4.0);
      final bubbleRect = Rect.fromLTWH(left, top, bw, bh);
      if (labelDensity == OfficeLabelDensity.all ||
          isPriority ||
          !occupied.any((r) => r.overlaps(bubbleRect))) {
        occupied.add(bubbleRect.inflate(2.0));
        _paintSpeechBubble(
          canvas,
          desk.bubbleText!,
          bubbleAnchor,
          isWarning: isWaiting,
          isError: isError,
        );
      }
    }

    final tagCenter = center.translate(0, 34);
    final dotColor = isWaiting
        ? const Color(0xffffc857)
        : isError
        ? const Color(0xffff7b72)
        : accent;

    switch (labelDensity) {
      case OfficeLabelDensity.all:
        _drawNameTag(
          canvas,
          desk.label,
          tagCenter,
          highlight: isSelected || isWaiting,
          accent: dotColor,
          short: false,
        );
      case OfficeLabelDensity.minimal:
        if (isPriority) {
          _drawNameTag(
            canvas,
            desk.label,
            tagCenter,
            highlight: true,
            accent: dotColor,
          );
        } else {
          _drawCollapsedStatusDot(canvas, tagCenter, dotColor);
        }
      case OfficeLabelDensity.smart:
        if (!isPriority && !isOfficeMoodActive(desk.mood) && zoomScale < 1.35) {
          _drawCollapsedStatusDot(canvas, tagCenter, dotColor);
          return;
        }
        final clipped = _shortLabel(desk.label, 18);
        final bw = clipped.length * 7.8 + 16.0;
        final tagRect = Rect.fromCenter(
          center: tagCenter,
          width: bw,
          height: 22.0,
        );
        if (isPriority || !occupied.any((r) => r.overlaps(tagRect))) {
          occupied.add(tagRect.inflate(2.0));
          _drawNameTag(
            canvas,
            desk.label,
            tagCenter,
            highlight: isSelected || isWaiting,
            accent: dotColor,
          );
        } else {
          occupied.add(
            Rect.fromCenter(center: tagCenter, width: 12.0, height: 12.0),
          );
          _drawCollapsedStatusDot(canvas, tagCenter, dotColor);
        }
    }
  }

  void _drawCollapsedStatusDot(Canvas canvas, Offset center, Color dotColor) {
    canvas.drawCircle(center, 5.5, Paint()..color = const Color(0xee0f171a));
    canvas.drawCircle(
      center,
      5.5,
      Paint()
        ..color = const Color(0xff4a646a)
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.1,
    );
    canvas.drawCircle(center, 3.6, Paint()..color = dotColor);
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
        ? const Color(0xf538270a)
        : isError
        ? const Color(0xf53a161a)
        : const Color(0xf0111c20);
    final border = isWarning
        ? const Color(0xffffd166)
        : isError
        ? const Color(0xffff7b72)
        : const Color(0xff56989f);
    final fg = isWarning
        ? const Color(0xfffff2c2)
        : isError
        ? const Color(0xffffd6d2)
        : const Color(0xffffffff);

    final painter = TextPainter(
      text: TextSpan(
        text: text,
        style: TextStyle(
          fontSize: 13.0,
          fontWeight: FontWeight.w700,
          color: fg,
        ),
      ),
      maxLines: 1,
      textDirection: TextDirection.ltr,
    )..layout();

    final bw = painter.width + 16;
    const bh = 24.0;
    final left = (anchor.dx - bw / 2).clamp(6.0, 880.0 - bw - 6.0);
    final top = (anchor.dy - bh).clamp(4.0, 560.0 - bh - 4.0);
    final rrect = RRect.fromRectAndRadius(
      Rect.fromLTWH(left, top, bw, bh),
      const Radius.circular(7),
    );
    canvas.drawRRect(rrect, Paint()..color = bg);
    canvas.drawRRect(
      rrect,
      Paint()
        ..color = border
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.4,
    );
    painter.paint(canvas, Offset(left + 8, top + (bh - painter.height) / 2));
  }

  void _drawNameTag(
    Canvas canvas,
    String label,
    Offset center, {
    bool highlight = false,
    Color accent = const Color(0xff7fd1c7),
    bool short = true,
  }) {
    final clipped = short
        ? _shortLabel(label, 18)
        : truncateRunesWithEllipsis(label, 22, trimRightBeforeEllipsis: false);
    final painter = TextPainter(
      text: TextSpan(
        text: clipped,
        style: TextStyle(
          fontSize: 13.5,
          fontWeight: FontWeight.w700,
          color: highlight ? const Color(0xffffffff) : const Color(0xfff0f5f5),
        ),
      ),
      maxLines: 1,
      textDirection: TextDirection.ltr,
    )..layout();
    final bw = painter.width + 16;
    const bh = 22.0;
    final rrect = RRect.fromRectAndRadius(
      Rect.fromCenter(center: center, width: bw, height: bh),
      const Radius.circular(7),
    );
    canvas.drawRRect(rrect, Paint()..color = const Color(0xf00f171a));
    canvas.drawRRect(
      rrect,
      Paint()
        ..color = highlight ? accent : const Color(0xff4a646a)
        ..style = PaintingStyle.stroke
        ..strokeWidth = 1.4,
    );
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
        oldDelegate.workerPositions != workerPositions ||
        oldDelegate.labelDensity != labelDensity ||
        (oldDelegate.zoomScale - zoomScale).abs() > 0.02;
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
                      fontSize: 11,
                      fontWeight: FontWeight.w800,
                      letterSpacing: 0.6,
                      color: Color(0xffffffff),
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
                        fontSize: 12,
                        fontWeight: FontWeight.w600,
                        color: Color(0xffd2e3e6),
                      ),
                    ),
                  ),
                  const SizedBox(width: 4),
                  Icon(
                    expanded
                        ? Icons.keyboard_arrow_up
                        : Icons.keyboard_arrow_down,
                    size: 16,
                    color: const Color(0xffb5c7c9),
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
                            fontSize: 11,
                            fontFeatures: [FontFeature.tabularFigures()],
                            color: Color(0xff9cb0b3),
                          ),
                        ),
                        const SizedBox(width: 6),
                        Expanded(
                          child: Text(
                            '${(sessionLabelsById[event.sessionId] ?? event.sessionId).trim()}: ${event.summary}',
                            maxLines: 1,
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(
                              fontSize: 12,
                              color: Color(0xffebf2f3),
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
