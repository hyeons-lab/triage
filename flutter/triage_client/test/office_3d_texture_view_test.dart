import 'dart:convert';
import 'dart:ui' show PointerDeviceKind;

import 'package:flutter/foundation.dart'
    show TargetPlatform, debugDefaultTargetPlatformOverride;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:triage_client/models/agent_activity.dart';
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

      // Toggle 3D -> 2D switches to 2D canvas and disposes native texture.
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

      await tester.tap(find.text('Sunny'));
      await tester.pump();
      expect(find.text('Cloudy'), findsOneWidget);
      expect(updateJsons.last['weather'], 'clouds');

      await tester.tap(find.text('Cloudy'));
      await tester.pump();
      expect(find.text('Rain'), findsOneWidget);
      expect(updateJsons.last['weather'], 'rain');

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
      final gesture = await tester.createGesture(
        kind: PointerDeviceKind.mouse,
      );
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
      final focusCalls = calls
          .where((c) => c.method == 'focusTarget')
          .toList();
      expect(focusCalls, isNotEmpty);
      expect((focusCalls.last.arguments as Map)['targetId'], 's1');

      await gesture.moveTo(const Offset(-50, -50));
      await tester.pump();
      expect(calls.any((c) => c.method == 'clearHover'), isTrue);
    },
  );

  test('isPlatformOffice3dSupported enables macOS and Android only', () {
    addTearDown(() => debugDefaultTargetPlatformOverride = null);

    debugDefaultTargetPlatformOverride = TargetPlatform.macOS;
    expect(isPlatformOffice3dSupported(), isTrue);

    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    expect(isPlatformOffice3dSupported(), isTrue);

    debugDefaultTargetPlatformOverride = TargetPlatform.linux;
    expect(isPlatformOffice3dSupported(), isFalse);
  });

  test(
    'clampOffice3dDimensions preserves aspect ratio within 1280 edge cap',
    () {
      expect(clampOffice3dDimensions(1800, 900), (1280, 640));
      expect(clampOffice3dDimensions(600, 1600), (480, 1280));
      expect(clampOffice3dDimensions(20, 30), (64, 64));
    },
  );
}
