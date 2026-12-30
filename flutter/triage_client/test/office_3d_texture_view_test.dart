import 'dart:convert';
import 'dart:ui' show PointerDeviceKind;

import 'package:flutter/foundation.dart'
    show TargetPlatform, debugDefaultTargetPlatformOverride;
import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:triage_client/models/agent_activity.dart';
import 'package:triage_client/models/virtual_office_scene.dart';
import 'package:triage_client/state/agent_activity_store.dart';
import 'package:triage_client/widgets/office_3d_texture_view.dart';
import 'package:triage_client/widgets/virtual_office_view.dart';

void main() {
  testWidgets(
    'Office3DTextureView drives create, updateState, orbit, hitTest, 3D/2D toggle, and dispose',
    (tester) async {
      final calls = <MethodCall>[];
      const channel = MethodChannel('triage/office_3d_texture_test');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
        call,
      ) async {
        calls.add(call);
        switch (call.method) {
          case 'create':
            return <String, dynamic>{'available': true, 'textureId': 7};
          case 'hitTest':
            return 's1';
          default:
            return null;
        }
      });
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          channel,
          null,
        ),
      );

      final store = AgentActivityStore();
      store.dispatch(
        const AgentActivitySeeded(
          events: [
            AgentActivityEventVm(
              id: 1,
              timestampMs: 1000,
              sessionId: 's1',
              agentKind: 'claude',
              kind: 'tool_use',
              toolName: 'edit_file',
              summary: 'Editing widget',
            ),
          ],
          telemetry: [
            SessionAgentTelemetryVm(
              sessionId: 's1',
              agentKind: 'claude',
              model: 'claude-sonnet-4-6',
              workState: 'running_tool',
              currentTool: 'edit_file',
              contextUsedTokens: 80000,
              contextWindowTokens: 200000,
              lastEventMs: 1000,
            ),
          ],
        ),
      );
      addTearDown(store.dispose);

      final controller = Office3DTextureController(channel: channel);

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {'s1': 'triage / 3d'},
              clock: () => DateTime(2026, 12, 16, 14, 0),
              enableAnimations: false,
              enable3d: true,
              controller3d: controller,
            ),
          ),
        ),
      );
      await tester.pump();

      expect(find.byType(Texture), findsOneWidget);
      final texture = tester.widget<Texture>(find.byType(Texture));
      expect(texture.textureId, 7);
      expect(calls.any((c) => c.method == 'create'), isTrue);
      final updateCall = calls.firstWhere((c) => c.method == 'updateState');
      final decoded =
          jsonDecode((updateCall.arguments as Map)['json'] as String)
              as Map<String, dynamic>;
      expect(decoded['sky_phase'], 'day');
      expect(decoded['clock_label'], '2:00 PM');
      expect(decoded['active_agents'], 1);
      expect(decoded['whiteboard_metrics'], isA<String>());
      final encodedDesk =
          (decoded['desks'] as List).single as Map<String, dynamic>;
      expect(encodedDesk['monitor_count'], 2);
      expect(encodedDesk['status_line'], 'Claude · 40% ctx');
      expect(find.text('LIVE'), findsOneWidget);
      expect(find.textContaining('Editing widget'), findsOneWidget);

      // Deliver label projections from native callback (including window, resident, subagent, and subtext).
      await tester.binding.defaultBinaryMessenger.handlePlatformMessage(
        channel.name,
        channel.codec.encodeMethodCall(
          MethodCall('labelsUpdated', <String, dynamic>{
            'width': 800,
            'height': 600,
            'labels': jsonEncode([
              {
                'kind': 'window',
                'text': 'SF · 2:00 PM · Sunny',
                'mood': 'window',
                'x': 240.0,
                'y': 110.0,
                'waiting': false,
                'selected': false,
                'error': false,
              },
              {
                'kind': 'resident',
                'text': 'Nova',
                'bubble': 'Brewing espresso',
                'mood': 'resident',
                'x': 610.0,
                'y': 220.0,
                'waiting': false,
                'selected': false,
                'error': false,
              },
              {
                'kind': 'session',
                'session_id': 's1',
                'text': 'triage / 3d',
                'subtext': 'Claude · 40% ctx',
                'bubble': 'Editing widget',
                'mood': 'typing',
                'x': 400.0,
                'y': 300.0,
                'waiting': false,
                'selected': false,
                'error': false,
              },
              {
                'kind': 'subagent',
                'session_id': 's1',
                'text': 'researcher',
                'bubble': 'Assisting',
                'mood': 'subagent',
                'x': 440.0,
                'y': 320.0,
                'waiting': false,
                'selected': false,
                'error': false,
              },
            ]),
          }),
        ),
        (_) {},
      );
      await tester.pump();

      // Tap selects s1 via native hitTest (after double-tap disambiguation) -> opens Desk Inspector Card.
      await tester.tap(find.byType(Texture));
      await tester.pump(const Duration(milliseconds: 350));
      expect(store.value.selectedOfficeSessionId, 's1');
      expect(find.text('Jump to Terminal'), findsOneWidget);

      // Toggle 3D -> 2D inside Scene popover switches to 2D canvas and disposes native texture.
      await tester.tap(find.text('Scene'));
      await tester.pump();
      await tester.tap(find.text('3D'));
      await tester.pump();
      expect(store.value.officeRenderMode, OfficeRenderMode.mode2d);
      expect(find.byType(Texture), findsNothing);
      expect(calls.any((c) => c.method == 'dispose'), isTrue);
      expect(find.text('2D'), findsOneWidget);
    },
  );

  testWidgets(
    'Office3DTextureView pulls latestLabels on startup when no push arrives',
    (tester) async {
      final calls = <String>[];
      const channel = MethodChannel('triage/office_3d_texture_pull_test');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
        call,
      ) async {
        calls.add(call.method);
        switch (call.method) {
          case 'create':
            return <String, dynamic>{'available': true, 'textureId': 9};
          case 'latestLabels':
            return <String, dynamic>{
              'width': 800,
              'height': 600,
              'labels': jsonEncode([
                {
                  'kind': 'whiteboard',
                  'text': 'WHITEBOARD  Active 1  Wait 0',
                  'bubble': '4k tok  \$0.01',
                  'x': 420.0,
                  'y': 140.0,
                  'waiting': false,
                  'selected': false,
                  'error': false,
                },
                {
                  'kind': 'cafe',
                  'text': 'CAFE',
                  'x': 580.0,
                  'y': 190.0,
                  'waiting': false,
                  'selected': false,
                  'error': false,
                },
              ]),
            };
          default:
            return null;
        }
      });
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          channel,
          null,
        ),
      );

      final store = AgentActivityStore();
      addTearDown(store.dispose);
      final controller = Office3DTextureController(channel: channel);

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {},
              clock: () => DateTime(2026, 12, 16, 14, 0),
              enableAnimations: false,
              enable3d: true,
              controller3d: controller,
            ),
          ),
        ),
      );
      await tester.pump();
      await tester.pump();

      expect(calls, contains('latestLabels'));
      expect(find.byType(Texture), findsOneWidget);
    },
  );

  testWidgets(
    'Weather chip cycles weather payload and tapping whiteboard opens breakdown card',
    (tester) async {
      final updateJsons = <Map<String, dynamic>>[];
      const channel = MethodChannel('triage/office_3d_agentopia_test');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
        call,
      ) async {
        switch (call.method) {
          case 'create':
            return <String, dynamic>{'available': true, 'textureId': 11};
          case 'updateState':
            updateJsons.add(
              jsonDecode((call.arguments as Map)['json'] as String)
                  as Map<String, dynamic>,
            );
            return null;
          case 'hitTest':
            return kOfficeWhiteboardHitId;
          default:
            return null;
        }
      });
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          channel,
          null,
        ),
      );

      final store = AgentActivityStore();
      store.dispatch(
        const AgentActivitySeeded(
          events: [],
          telemetry: [
            SessionAgentTelemetryVm(
              sessionId: 's1',
              agentKind: 'claude',
              model: 'claude-sonnet-4-6',
              workState: 'running_tool',
              inputTokens: 1000,
              outputTokens: 500,
              estimatedCostUsdMicros: 25000,
              lastEventMs: 1000,
            ),
          ],
        ),
      );
      addTearDown(store.dispose);

      final controller = Office3DTextureController(channel: channel);
      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {'s1': 'triage / loft'},
              clock: () => DateTime(2026, 12, 16, 14, 0),
              enableAnimations: false,
              enable3d: true,
              controller3d: controller,
            ),
          ),
        ),
      );
      await tester.pump();

      expect(updateJsons.last['weather'], 'clear');

      await tester.tap(find.text('Scene'));
      await tester.pump();
      await tester.tap(find.text('Cloudy'));
      await tester.pump();
      expect(updateJsons.last['weather'], 'clouds');

      await tester.tap(find.text('Rain'));
      await tester.pump();
      expect(updateJsons.last['weather'], 'rain');
      await tester.tap(find.byTooltip('Close scene settings'));
      await tester.pump();

      // Tap texture -> hitTest returns __whiteboard__ -> opens Office Whiteboard card.
      await tester.tap(find.byType(Texture));
      await tester.pump(const Duration(milliseconds: 350));
      expect(find.text('Office Whiteboard'), findsOneWidget);
      expect(find.text('triage / loft'), findsOneWidget);
    },
  );

  testWidgets(
    '3D room hits toggle lights/door/window and trigger pet/cafe animations',
    (tester) async {
      final updateJsons = <Map<String, dynamic>>[];
      var nextHit = kOfficePetCatHitId;
      const channel = MethodChannel('triage/office_3d_props_test');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
        call,
      ) async {
        switch (call.method) {
          case 'create':
            return <String, dynamic>{'available': true, 'textureId': 15};
          case 'updateState':
            updateJsons.add(
              jsonDecode((call.arguments as Map)['json'] as String)
                  as Map<String, dynamic>,
            );
            return null;
          case 'hitTest':
            return nextHit;
          default:
            return null;
        }
      });
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          channel,
          null,
        ),
      );

      final store = AgentActivityStore();
      addTearDown(store.dispose);
      final controller = Office3DTextureController(channel: channel);

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {},
              clock: () => DateTime(2026, 12, 16, 14, 0),
              enableAnimations: false,
              enable3d: true,
              controller3d: controller,
            ),
          ),
        ),
      );
      await tester.pump();
      expect(updateJsons.last['lights_on'], isTrue);
      expect(updateJsons.last['door_open'], isFalse);

      for (final (hitId, expectedToast, key, expectedVal) in [
        (kOfficePetCatHitId, 'Petted Mochi the cat!', 'cat_pet_seq', 1),
        (kOfficePetDogHitId, 'Petted Biscuit the corgi!', 'dog_pet_seq', 1),
        (kOfficeCafeHitId, 'Brewing fresh espresso...', 'cafe_brew_seq', 1),
        (kOfficeDoorHitId, 'Opened office door', 'door_open', true),
        (kOfficeLampHitId, 'Studio lights dimmed', 'lights_on', false),
      ]) {
        nextHit = hitId;
        await tester.tap(find.byType(Texture));
        await tester.pump(const Duration(milliseconds: 350));
        expect(find.text(expectedToast), findsOneWidget);
        expect(updateJsons.last[key], expectedVal);
      }

      // Clicking window toggles the Scene Atmosphere popover.
      nextHit = kOfficeWindowHitId;
      await tester.tap(find.byType(Texture));
      await tester.pump(const Duration(milliseconds: 350));
      expect(find.text('Office Atmosphere'), findsOneWidget);
      await tester.pump(const Duration(seconds: 3));
    },
  );

  testWidgets(
    'Mouse hover drives setHover/clearHover cursor and selections trigger smooth camera focusTarget',
    (tester) async {
      final calls = <MethodCall>[];
      const channel = MethodChannel('triage/office_3d_hover_focus_test');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
        call,
      ) async {
        calls.add(call);
        switch (call.method) {
          case 'create':
            return <String, dynamic>{'available': true, 'textureId': 21};
          case 'setHover':
            return 's1';
          case 'hitTest':
            return 's1';
          default:
            return null;
        }
      });
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          channel,
          null,
        ),
      );

      final store = AgentActivityStore();
      store.dispatch(
        const AgentActivitySeeded(
          events: [],
          telemetry: [
            SessionAgentTelemetryVm(
              sessionId: 's1',
              agentKind: 'claude',
              model: 'claude-sonnet-4-6',
              workState: 'running_tool',
              lastEventMs: 1000,
            ),
          ],
        ),
      );
      addTearDown(store.dispose);

      final controller = Office3DTextureController(channel: channel);
      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {'s1': 'triage / focus'},
              clock: () => DateTime(2026, 12, 16, 14, 0),
              enableAnimations: false,
              enable3d: true,
              controller3d: controller,
            ),
          ),
        ),
      );
      await tester.pump();

      final textureRect = tester.getRect(find.byType(Texture));
      final gesture = await tester.createGesture(kind: PointerDeviceKind.mouse);
      await gesture.addPointer(location: textureRect.center);
      addTearDown(gesture.removePointer);
      await tester.pump();
      await gesture.moveTo(textureRect.center + const Offset(12, 6));
      await tester.pump();

      expect(calls.any((c) => c.method == 'setHover'), isTrue);
      final region = tester.widget<MouseRegion>(
        find
            .ancestor(
              of: find.byType(Texture),
              matching: find.byType(MouseRegion),
            )
            .first,
      );
      expect(region.cursor, SystemMouseCursors.click);

      // Tapping desk focuses camera on session s1.
      await tester.tap(find.byType(Texture));
      await tester.pump(const Duration(milliseconds: 350));
      final focusCalls = calls.where((c) => c.method == 'focusTarget').toList();
      expect(focusCalls, isNotEmpty);
      expect((focusCalls.last.arguments as Map)['targetId'], 's1');

      await gesture.moveTo(const Offset(-50, -50));
      await tester.pump();
      expect(calls.any((c) => c.method == 'clearHover'), isTrue);
    },
  );

  test('isPlatformOffice3dSupported enables web, macOS, and Android only', () {
    addTearDown(() => debugDefaultTargetPlatformOverride = null);

    expect(
      isPlatformOffice3dSupported(isWeb: true, platform: TargetPlatform.linux),
      isTrue,
    );

    debugDefaultTargetPlatformOverride = TargetPlatform.macOS;
    expect(isPlatformOffice3dSupported(isWeb: false), isTrue);

    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    expect(isPlatformOffice3dSupported(isWeb: false), isTrue);

    debugDefaultTargetPlatformOverride = TargetPlatform.linux;
    expect(isPlatformOffice3dSupported(isWeb: false), isFalse);

    debugDefaultTargetPlatformOverride = TargetPlatform.windows;
    expect(isPlatformOffice3dSupported(isWeb: false), isFalse);

    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    expect(isPlatformOffice3dSupported(isWeb: false), isFalse);
  });

  testWidgets(
    'Office3DTextureView renders custom controller surface and forwards onUnavailable',
    (tester) async {
      final controller = _FakeSurfaceController();

      final store = AgentActivityStore();
      addTearDown(store.dispose);

      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {},
              clock: () => DateTime(2026, 12, 16, 14, 0),
              enableAnimations: false,
              enable3d: true,
              controller3d: controller,
            ),
          ),
        ),
      );
      await tester.pump();
      expect(find.byKey(const Key('fake-3d-surface')), findsOneWidget);

      controller.onUnavailable?.call();
      await tester.pump();
      expect(find.byKey(const Key('fake-3d-surface')), findsNothing);
    },
  );

  test(
    'clampOffice3dDimensions preserves aspect ratio within 1600 edge cap',
    () {
      expect(clampOffice3dDimensions(2400, 1200), (1600, 800));
      expect(clampOffice3dDimensions(600, 2000), (480, 1600));
      expect(clampOffice3dDimensions(20, 30), (64, 64));
    },
  );

  group('planOffice3dLabelLayout', () {
    List<Office3DProjectedLabel> sampleLabels({double camDist = 16.0}) {
      return [
        Office3DProjectedLabel(
          kind: 'window',
          text: 'SF SKYLINE · Sunny',
          x: 160,
          y: 90,
          waiting: false,
          selected: false,
          error: false,
          camDist: camDist,
        ),
        Office3DProjectedLabel(
          kind: 'cafe',
          text: 'CAFE',
          x: 820,
          y: 160,
          waiting: false,
          selected: false,
          error: false,
          camDist: camDist,
        ),
        Office3DProjectedLabel(
          kind: 'host',
          text: 'You (Lounge)',
          x: 180,
          y: 360,
          waiting: false,
          selected: false,
          error: false,
          camDist: camDist,
        ),
        Office3DProjectedLabel(
          kind: 'resident',
          text: 'Aria',
          bubble: 'Strolling office',
          x: 520,
          y: 420,
          waiting: false,
          selected: false,
          error: false,
          camDist: camDist,
        ),
        Office3DProjectedLabel(
          kind: 'session',
          sessionId: 's-wait',
          text: 'triage / wait-agent',
          subtext: 'Claude · 45% ctx',
          bubble: 'Approve Bash',
          mood: 'waiting',
          x: 340,
          y: 260,
          waiting: true,
          selected: false,
          error: false,
          camDist: camDist,
        ),
        Office3DProjectedLabel(
          kind: 'session',
          sessionId: 's-quiet',
          text: 'triage / quiet-agent',
          subtext: 'Codex · 12% ctx',
          bubble: 'Reading README',
          mood: 'typing',
          x: 680,
          y: 260,
          waiting: false,
          selected: false,
          error: false,
          camDist: camDist,
        ),
        Office3DProjectedLabel(
          kind: 'subagent',
          sessionId: 's-quiet',
          text: 'researcher',
          bubble: 'Assisting',
          x: 820,
          y: 310,
          waiting: false,
          selected: false,
          error: false,
          camDist: camDist,
        ),
      ];
    }

    test(
      'Smart mode at overview hides passive props and strips quiet subtext',
      () {
        final planned = planOffice3dLabelLayout(
          labels: sampleLabels(camDist: 16.0),
          frameWidth: 1000,
          frameHeight: 600,
          viewportSize: const Size(1000, 600),
          density: OfficeLabelDensity.smart,
        );

        final kinds = planned.map((p) => p.label.kind).toSet();
        expect(kinds, isNot(contains('window')));
        expect(kinds, isNot(contains('cafe')));
        expect(kinds, isNot(contains('host')));
        expect(kinds, isNot(contains('resident')));

        final waitItem = planned.firstWhere(
          (p) => p.label.sessionId == 's-wait' && p.label.kind == 'session',
        );
        expect(waitItem.mode, Office3DLabelRenderMode.full);
        expect(waitItem.displayBubble, 'Approve Bash');

        final quietItem = planned.firstWhere(
          (p) => p.label.sessionId == 's-quiet' && p.label.kind == 'session',
        );
        expect(quietItem.mode, Office3DLabelRenderMode.compact);
        expect(quietItem.displayTitle, 'quiet-agent');
        expect(quietItem.displaySubtext, isNull);
        expect(quietItem.displayBubble, isNull);

        final subItem = planned.firstWhere((p) => p.label.kind == 'subagent');
        expect(subItem.mode, Office3DLabelRenderMode.dot);
      },
    );

    test(
      'Smart mode zoomed in reveals subtext, bubbles, and subagent tags',
      () {
        final planned = planOffice3dLabelLayout(
          labels: sampleLabels(camDist: 9.0),
          frameWidth: 1000,
          frameHeight: 600,
          viewportSize: const Size(1000, 600),
          density: OfficeLabelDensity.smart,
        );

        final quietItem = planned.firstWhere(
          (p) => p.label.sessionId == 's-quiet' && p.label.kind == 'session',
        );
        expect(quietItem.mode, Office3DLabelRenderMode.full);
        expect(quietItem.displaySubtext, 'Codex · 12% ctx');
        expect(quietItem.displayBubble, 'Reading README');

        final subItem = planned.firstWhere((p) => p.label.kind == 'subagent');
        expect(subItem.mode, Office3DLabelRenderMode.compact);
        expect(subItem.displayTitle, 'researcher');
        expect(subItem.displayBubble, 'Assisting');
      },
    );

    test(
      'Smart mode collapses overlapping lower-priority sessions to dots',
      () {
        final overlapping = [
          const Office3DProjectedLabel(
            kind: 'session',
            sessionId: 's-wait',
            text: 'triage / urgent',
            bubble: 'Needs approval',
            mood: 'waiting',
            x: 400,
            y: 260,
            waiting: true,
            selected: false,
            error: false,
            camDist: 16.0,
          ),
          const Office3DProjectedLabel(
            kind: 'session',
            sessionId: 's-overlap-1',
            text: 'triage / second',
            mood: 'typing',
            x: 405,
            y: 262,
            waiting: false,
            selected: false,
            error: false,
            camDist: 16.0,
          ),
          const Office3DProjectedLabel(
            kind: 'session',
            sessionId: 's-overlap-2',
            text: 'triage / third',
            mood: 'napping',
            x: 406,
            y: 264,
            waiting: false,
            selected: false,
            error: false,
            camDist: 16.0,
          ),
        ];

        final planned = planOffice3dLabelLayout(
          labels: overlapping,
          frameWidth: 1000,
          frameHeight: 600,
          viewportSize: const Size(1000, 600),
          density: OfficeLabelDensity.smart,
        );

        final waitItem = planned.firstWhere(
          (p) => p.label.sessionId == 's-wait',
        );
        final dotItem = planned.firstWhere(
          (p) => p.label.sessionId == 's-overlap-2',
        );
        expect(waitItem.mode, Office3DLabelRenderMode.full);
        expect(dotItem.mode, Office3DLabelRenderMode.dot);
      },
    );

    test(
      'Smart mode reveals hovered props and keeps pet/cafe reaction bubbles',
      () {
        final withReactions = [
          ...sampleLabels(camDist: 16.0),
          const Office3DProjectedLabel(
            kind: 'pet',
            text: 'Mochi',
            bubble: 'Purrr <3',
            x: 260,
            y: 440,
            waiting: false,
            selected: false,
            error: false,
            camDist: 16.0,
          ),
        ];

        final planned = planOffice3dLabelLayout(
          labels: withReactions,
          frameWidth: 1000,
          frameHeight: 600,
          viewportSize: const Size(1000, 600),
          density: OfficeLabelDensity.smart,
          hoveredId: kOfficeWindowHitId,
        );

        expect(planned.any((p) => p.label.kind == 'window'), isTrue);
        final pet = planned.firstWhere((p) => p.label.kind == 'pet');
        expect(pet.displayBubble, 'Purrr <3');
      },
    );

    test('Minimal and All modes behave as expected', () {
      final labels = sampleLabels(camDist: 16.0);

      final minimal = planOffice3dLabelLayout(
        labels: labels,
        frameWidth: 1000,
        frameHeight: 600,
        viewportSize: const Size(1000, 600),
        density: OfficeLabelDensity.minimal,
      );
      final minimalWait = minimal.firstWhere(
        (p) => p.label.sessionId == 's-wait',
      );
      final minimalQuiet = minimal.firstWhere(
        (p) => p.label.sessionId == 's-quiet',
      );
      expect(minimalWait.mode, Office3DLabelRenderMode.full);
      expect(minimalQuiet.mode, Office3DLabelRenderMode.dot);
      expect(minimal.any((p) => p.label.kind == 'resident'), isFalse);
      expect(minimal.any((p) => p.label.kind == 'host'), isFalse);

      final all = planOffice3dLabelLayout(
        labels: labels,
        frameWidth: 1000,
        frameHeight: 600,
        viewportSize: const Size(1000, 600),
        density: OfficeLabelDensity.all,
      );
      expect(all.length, labels.length);
      expect(all.every((p) => p.mode == Office3DLabelRenderMode.full), isTrue);
    });

    test(
      'Smart mode collapses idle desks to dots, enables mobile close LOD, and suppresses host wait bubble',
      () {
        final labels = [
          const Office3DProjectedLabel(
            kind: 'host',
            text: 'You (Review)',
            bubble: 'Review 2 waiting!',
            mood: 'host',
            x: 150,
            y: 340,
            waiting: true,
            selected: false,
            error: false,
            camDist: 14.8,
          ),
          const Office3DProjectedLabel(
            kind: 'session',
            sessionId: 's-idle',
            text: 'triage / sleeping-task',
            mood: 'napping',
            x: 500,
            y: 300,
            waiting: false,
            selected: false,
            error: false,
            camDist: 14.8,
          ),
          const Office3DProjectedLabel(
            kind: 'session',
            sessionId: 's-active',
            text: 'triage / active-branch',
            subtext: 'Claude · 50% ctx',
            bubble: 'Editing camera.rs',
            mood: 'typing',
            x: 700,
            y: 300,
            waiting: false,
            selected: false,
            error: false,
            camDist: 9.0,
          ),
        ];

        final overview = planOffice3dLabelLayout(
          labels: labels,
          frameWidth: 1000,
          frameHeight: 600,
          viewportSize: const Size(390, 780),
          density: OfficeLabelDensity.smart,
        );
        expect(overview.any((p) => p.label.kind == 'host'), isFalse);
        final idleOverview = overview.firstWhere(
          (p) => p.label.sessionId == 's-idle',
        );
        expect(idleOverview.mode, Office3DLabelRenderMode.dot);

        final mobileZoomed = planOffice3dLabelLayout(
          labels: [labels[2]],
          frameWidth: 1000,
          frameHeight: 600,
          viewportSize: const Size(390, 780),
          density: OfficeLabelDensity.smart,
        );
        final activeZoomed = mobileZoomed.single;
        expect(activeZoomed.mode, Office3DLabelRenderMode.full);
        expect(activeZoomed.displayTitle, 'active-branch');
        expect(activeZoomed.displaySubtext, 'Claude · 50% ctx');
        expect(activeZoomed.displayBubble, 'Editing camera.rs');
      },
    );

    test(
      'Smart mode at default distance 14.8 shows whiteboard metrics, active desktop subtext, and subagents',
      () {
        final planned = planOffice3dLabelLayout(
          labels: [
            const Office3DProjectedLabel(
              kind: 'whiteboard',
              text: 'WHITEBOARD · 2 Active · 1 Wait',
              subtext: '44k tok · \$0.14 · Tap',
              mood: 'whiteboard',
              x: 520,
              y: 120,
              waiting: true,
              selected: false,
              error: false,
              camDist: 14.8,
            ),
            ...sampleLabels(camDist: 14.8),
          ],
          frameWidth: 1200,
          frameHeight: 720,
          viewportSize: const Size(1200, 720),
          density: OfficeLabelDensity.smart,
        );

        final wb = planned.firstWhere((p) => p.label.kind == 'whiteboard');
        expect(wb.mode, Office3DLabelRenderMode.full);
        expect(wb.displaySubtext, '44k tok · \$0.14 · Tap');

        final quiet = planned.firstWhere(
          (p) => p.label.sessionId == 's-quiet' && p.label.kind == 'session',
        );
        expect(quiet.displaySubtext, 'Codex · 12% ctx');
        expect(quiet.displayBubble, 'Reading README');

        final sub = planned.firstWhere((p) => p.label.kind == 'subagent');
        expect(sub.mode, Office3DLabelRenderMode.compact);
        expect(sub.displayTitle, 'researcher');
      },
    );
  });

  testWidgets(
    'Labels density chips cycle Smart -> Minimal -> All inside Scene popover',
    (tester) async {
      const channel = MethodChannel('triage/office_3d_density_chip_test');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
        call,
      ) async {
        if (call.method == 'create') {
          return <String, dynamic>{'available': true, 'textureId': 31};
        }
        return null;
      });
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          channel,
          null,
        ),
      );

      final store = AgentActivityStore();
      addTearDown(store.dispose);
      final controller = Office3DTextureController(channel: channel);

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {},
              clock: () => DateTime(2026, 12, 16, 14, 0),
              enableAnimations: false,
              enable3d: true,
              controller3d: controller,
            ),
          ),
        ),
      );
      await tester.pump();

      await tester.tap(find.text('Scene'));
      await tester.pump();
      expect(
        tester
            .widget<ChoiceChip>(find.widgetWithText(ChoiceChip, 'Smart'))
            .selected,
        isTrue,
      );
      await tester.tap(find.text('Minimal'));
      await tester.pump();
      expect(
        tester
            .widget<ChoiceChip>(find.widgetWithText(ChoiceChip, 'Minimal'))
            .selected,
        isTrue,
      );
      await tester.tap(find.text('All'));
      await tester.pump();
      expect(
        tester
            .widget<ChoiceChip>(find.widgetWithText(ChoiceChip, 'All'))
            .selected,
        isTrue,
      );
      await tester.tap(find.text('Smart'));
      await tester.pump();
      expect(
        tester
            .widget<ChoiceChip>(find.widgetWithText(ChoiceChip, 'Smart'))
            .selected,
        isTrue,
      );
    },
  );

  test(
    'Office3DTextureController swallows MissingPluginException and PlatformException on disposeTexture and hitTest',
    () async {
      TestWidgetsFlutterBinding.ensureInitialized();
      const channel = MethodChannel('triage/office_3d_missing_plugin_test');
      var throwMissing = true;
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(channel, (call) async {
            if (call.method == 'create') {
              return <String, dynamic>{'available': true, 'textureId': 3};
            }
            if (throwMissing) {
              throw MissingPluginException('missing ${call.method}');
            }
            throw PlatformException(code: 'ERR', message: 'transient');
          });
      addTearDown(
        () => TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
            .setMockMethodCallHandler(channel, null),
      );

      final controller = Office3DTextureController(channel: channel);
      expect(await controller.create(width: 120, height: 120), 3);
      expect(
        await controller.hitTest(x: 1, y: 2, viewportW: 100, viewportH: 100),
        isNull,
      );
      await controller.disposeTexture();

      throwMissing = false;
      expect(await controller.create(width: 120, height: 120), 3);
      expect(
        await controller.hitTest(x: 1, y: 2, viewportW: 100, viewportH: 100),
        isNull,
      );
      await controller.disposeTexture();
    },
  );

  testWidgets(
    'didUpdateWidget pushes scene before focusTarget and 2-finger pinch does not orbit',
    (tester) async {
      final calls = <String>[];
      const channel = MethodChannel('triage/office_3d_order_and_pinch_test');
      tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(channel, (
        call,
      ) async {
        calls.add(call.method);
        if (call.method == 'create') {
          return <String, dynamic>{'available': true, 'textureId': 9};
        }
        return null;
      });
      addTearDown(
        () => tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          channel,
          null,
        ),
      );

      final controller = Office3DTextureController(channel: channel);
      final baseState = const AgentActivityState(
        telemetryBySession: {
          's1': SessionAgentTelemetryVm(
            sessionId: 's1',
            agentKind: 'claude',
            workState: 'thinking',
            lastEventMs: 1000,
          ),
        },
      );
      final scene1 = buildVirtualOfficeScene(
        state: baseState,
        sessionLabelsById: const {'s1': 'triage / one'},
        now: DateTime(2026, 12, 16, 14, 0),
      );
      final scene2 = buildVirtualOfficeScene(
        state: AgentActivityState(
          selectedOfficeSessionId: 's2',
          telemetryBySession: {
            ...baseState.telemetryBySession,
            's2': const SessionAgentTelemetryVm(
              sessionId: 's2',
              agentKind: 'codex',
              workState: 'running_tool',
              currentTool: 'Edit',
              lastEventMs: 2000,
            ),
          },
        ),
        sessionLabelsById: const {'s1': 'triage / one', 's2': 'triage / two'},
        now: DateTime(2026, 12, 16, 14, 0),
      );

      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: Office3DTextureView(
              scene: scene1,
              showAmbientLife: false,
              resetToken: 0,
              focusTargetId: 's1',
              focusToken: 1,
              onSelectSession: (_) {},
              onJumpToSession: (_) {},
              onUnavailable: () {},
              controller: controller,
            ),
          ),
        ),
      );
      await tester.pump();
      calls.clear();

      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: Office3DTextureView(
              scene: scene2,
              showAmbientLife: false,
              resetToken: 0,
              focusTargetId: 's2',
              focusToken: 2,
              onSelectSession: (_) {},
              onJumpToSession: (_) {},
              onUnavailable: () {},
              controller: controller,
            ),
          ),
        ),
      );
      await tester.pump();

      final updateIdx = calls.indexOf('updateState');
      final focusIdx = calls.indexOf('focusTarget');
      expect(updateIdx, isNonNegative);
      expect(focusIdx, isNonNegative);
      expect(updateIdx, lessThan(focusIdx));

      calls.clear();
      final center = tester.getCenter(find.byType(Office3DTextureView));
      final p1 = await tester.startGesture(center + const Offset(-40, 0));
      final p2 = await tester.startGesture(center + const Offset(40, 0));
      await tester.pump();
      await p1.moveBy(const Offset(-25, 0));
      await p2.moveBy(const Offset(25, 0));
      await tester.pump();
      await p1.up();
      await p2.up();
      await tester.pump(const Duration(milliseconds: 100));

      expect(calls, contains('zoom'));
      expect(calls, isNot(contains('orbit')));
    },
  );
}

class _FakeSurfaceController extends Office3DTextureController {
  @override
  Future<int?> create({required int width, required int height}) async => 1;

  @override
  Widget buildSurface(int surfaceId) =>
      const SizedBox.expand(key: Key('fake-3d-surface'));

  @override
  Future<void> pullLatestLabels() async {}

  @override
  Future<void> updateSceneJson(String json) async {}

  @override
  Future<void> resize(int width, int height) async {}

  @override
  Future<void> setPaused(bool paused) async {}

  @override
  Future<void> disposeTexture() async {}
}
