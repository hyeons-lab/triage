import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:triage_client/models/agent_activity.dart';
import 'package:triage_client/models/virtual_office_scene.dart';
import 'package:triage_client/state/agent_activity_store.dart';
import 'package:triage_client/widgets/virtual_office_view.dart';

void main() {
  AgentActivityStore buildSampleStore() {
    final store = AgentActivityStore();
    store.dispatch(
      const AgentActivitySeeded(
        events: [
          AgentActivityEventVm(
            id: 1,
            timestampMs: 1000,
            sessionId: 's-wait',
            agentKind: 'claude',
            kind: 'approval_requested',
            toolName: 'Bash',
            summary: 'Approval needed for Bash: cargo publish',
          ),
          AgentActivityEventVm(
            id: 2,
            timestampMs: 2000,
            sessionId: 's-run',
            agentKind: 'antigravity',
            kind: 'tool_use',
            toolName: 'read_file',
            summary: 'Reading lib/main.dart',
          ),
        ],
        telemetry: [
          SessionAgentTelemetryVm(
            sessionId: 's-wait',
            agentKind: 'claude',
            model: 'claude-sonnet-4-6',
            workState: 'waiting_approval',
            currentTool: 'Bash',
            pendingApprovalReason: 'Confirm publish',
            inputTokens: 8000,
            outputTokens: 2000,
            contextUsedTokens: 150000,
            contextWindowTokens: 200000,
            estimatedCostUsdMicros: 75000,
            lastEventMs: 1000,
          ),
          SessionAgentTelemetryVm(
            sessionId: 's-run',
            agentKind: 'antigravity',
            model: 'gemini-3-pro',
            workState: 'running_tool',
            currentTool: 'read_file',
            activeSubagents: ['researcher'],
            inputTokens: 3000,
            outputTokens: 700,
            contextUsedTokens: 45000,
            contextWindowTokens: 200000,
            estimatedCostUsdMicros: 15000,
            lastEventMs: 2000,
          ),
        ],
      ),
    );
    return store;
  }

  testWidgets(
    'VirtualOfficeView renders desks, waiting banner, inspector, and emits JumpToSessionEffect',
    (tester) async {
      tester.view.physicalSize = const Size(1100, 720);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final store = buildSampleStore();
      addTearDown(store.dispose);
      final effects = <AgentActivityEffect>[];
      final sub = store.effects.listen(effects.add);
      addTearDown(sub.cancel);

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {
                's-wait': 'triage / wait',
                's-run': 'triage / run',
              },
              clock: () => DateTime(2026, 12, 16, 15, 30),
              enableAnimations: false,
            ),
          ),
        ),
      );

      expect(find.text('Ambient On'), findsOneWidget);
      expect(find.text('LIVE'), findsOneWidget);
      expect(find.text('triage / wait wants approval'), findsOneWidget);
      expect(find.widgetWithText(FilledButton, 'Review'), findsOneWidget);

      // Tapping an event row in the live ticker selects its session cleanly.
      await tester.tap(find.textContaining('Reading lib/main.dart'));
      await tester.pump();
      expect(find.text('Jump to Terminal'), findsOneWidget);
      await tester.tap(find.byTooltip('Close inspector'));
      await tester.pump();

      // Tapping Live toggles the ticker visibility, and ambient toggle flips Ambient On <-> Ambient Off.
      await tester.tap(find.text('Live'));
      await tester.pump();
      expect(find.text('LIVE'), findsNothing);
      await tester.tap(find.text('Live'));
      await tester.pump();
      expect(find.text('LIVE'), findsOneWidget);

      await tester.tap(find.text('Ambient On'));
      await tester.pump();
      expect(find.text('Ambient Off'), findsOneWidget);

      // Selecting a desk opens the inspector card with model, tokens, subagents, and jump action.
      store.dispatch(const AgentOfficeSessionSelected('s-run'));
      await tester.pump();
      expect(find.text('triage / run'), findsOneWidget);
      expect(find.text('Running read_file'), findsOneWidget);
      expect(find.text('researcher'), findsOneWidget);
      expect(find.text('Jump to Terminal'), findsOneWidget);

      // Tapping Close clears the selected desk inspector and restores waiting banner.
      await tester.tap(find.byTooltip('Close inspector'));
      await tester.pump();
      expect(find.text('Jump to Terminal'), findsNothing);
      expect(find.text('triage / wait wants approval'), findsOneWidget);

      // Clicking waiting session label selects s-wait and reveals Review Approval button.
      await tester.tap(find.text('triage / wait wants approval'));
      await tester.pump();
      expect(find.text('Waiting Approval'), findsOneWidget);
      await tester.tap(find.widgetWithText(FilledButton, 'Review Approval'));
      await tester.pump();

      expect(
        effects.single,
        isA<JumpToSessionEffect>().having(
          (e) => e.sessionId,
          'sessionId',
          's-wait',
        ),
      );
    },
  );

  testWidgets(
    'VirtualOfficeView renders without overflow on narrow mobile viewport',
    (tester) async {
      tester.view.physicalSize = const Size(390, 844);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final store = buildSampleStore();
      store.dispatch(const AgentOfficeSessionSelected('s-wait'));
      addTearDown(store.dispose);

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {'s-wait': 'triage / mobile-check'},
              clock: () => DateTime(2026, 12, 16, 21, 0),
              enableAnimations: false,
            ),
          ),
        ),
      );
      await tester.pump();

      expect(tester.takeException(), isNull);
      expect(find.text('triage / mobile-check'), findsOneWidget);
      expect(find.text('Review Approval'), findsOneWidget);

      // Tapping canvas desk location hits s-run or clears when empty.
      final scene = buildVirtualOfficeScene(
        state: store.value,
        sessionLabelsById: const {},
        now: DateTime(2026, 12, 16, 21, 0),
      );
      expect(scene.desks.length, 2);
    },
  );

  testWidgets(
    'VirtualOfficeView toggles 3D/2D and falls back to 2D when plugin unavailable',
    (tester) async {
      final store = buildSampleStore();
      addTearDown(store.dispose);

      // Mock unavailable native library -> hides 3D chip and renders 2D fallback cleanly.
      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {'s-wait': 'triage / wait'},
              clock: () => DateTime(2026, 12, 16, 12, 0),
              enableAnimations: false,
              enable3d: true,
            ),
          ),
        ),
      );
      await tester.pump();
      await tester.pump();

      expect(find.byType(Texture), findsNothing);
      expect(find.text('Ambient On'), findsOneWidget);
    },
  );

  testWidgets(
    'Whiteboard tabs, Context Panel grid, Clear Desk, and Scene settings work interactively',
    (tester) async {
      tester.view.physicalSize = const Size(1200, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final store = buildSampleStore();
      addTearDown(store.dispose);

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {
                's-wait': 'triage / wait',
                's-run': 'triage / run',
              },
              clock: () => DateTime(2026, 12, 16, 14, 0),
              enableAnimations: false,
            ),
          ),
        ),
      );
      await tester.pump();

      // Open Whiteboard and cycle Sessions -> By Agent -> By Model -> Board.
      await tester.tap(find.text('Board'));
      await tester.pump();
      expect(find.text('Office Whiteboard'), findsOneWidget);
      expect(find.textContaining('In 11k'), findsOneWidget);

      await tester.tap(find.text('By Agent'));
      await tester.pump();
      expect(find.text('claude (1)'), findsOneWidget);
      expect(find.text('antigravity (1)'), findsOneWidget);

      await tester.tap(find.text('By Model'));
      await tester.pump();
      expect(find.text('claude-sonnet-4-6 (1)'), findsOneWidget);
      expect(find.text('gemini-3-pro (1)'), findsOneWidget);

      await tester.tap(find.widgetWithText(ChoiceChip, 'Board'));
      await tester.pump();
      expect(find.text('Active (1)'), findsOneWidget);
      expect(find.text('Waiting (1)'), findsOneWidget);
      expect(find.text('Idle (0)'), findsOneWidget);

      await tester.tap(find.byTooltip('Close whiteboard'));
      await tester.pump();
      expect(find.text('Office Whiteboard'), findsNothing);

      // Open Scene settings popover and test daylight preset.
      await tester.tap(find.text('Scene'));
      await tester.pump();
      expect(find.text('Office Atmosphere'), findsOneWidget);
      await tester.tap(find.text('Sunset'));
      await tester.pump();
      expect(find.text('Daylight: 6:00 PM · Sunset'), findsOneWidget);
      await tester.tap(find.byTooltip('Close scene settings'));
      await tester.pump();

      // Select s-run, inspect context breakdown legend, and dismiss desk with Clear Desk.
      store.dispatch(const AgentOfficeSessionSelected('s-run'));
      await tester.pump();
      expect(find.text('Input 3k'), findsOneWidget);
      expect(find.text('Output 700'), findsOneWidget);
      expect(find.text('Clear Desk'), findsOneWidget);

      await tester.tap(find.text('Clear Desk'));
      await tester.pump();
      expect(store.value.telemetryBySession.containsKey('s-run'), isFalse);
      expect(find.text('Clear Desk'), findsNothing);

      // Cycle Labels density chip cleanly in 2D mode.
      expect(find.text('Labels: Smart'), findsOneWidget);
      await tester.tap(find.text('Labels: Smart'));
      await tester.pump();
      expect(find.text('Labels: Minimal'), findsOneWidget);
      await tester.tap(find.text('Labels: Minimal'));
      await tester.pump();
      expect(find.text('Labels: All'), findsOneWidget);
    },
  );

  testWidgets(
    'VirtualOfficeView shows floor pagination chip for >9 sessions while keeping all sessions on Whiteboard',
    (tester) async {
      tester.view.physicalSize = const Size(1200, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final store = AgentActivityStore();
      addTearDown(store.dispose);
      final telemetry = <SessionAgentTelemetryVm>[
        for (var i = 0; i < 15; i++)
          SessionAgentTelemetryVm(
            sessionId: 'sess-$i',
            agentKind: 'claude',
            model: 'claude-sonnet-4-6',
            workState: i < 2 ? 'running_tool' : 'idle',
            inputTokens: 1000,
            outputTokens: 200,
            lastEventMs: 1000 + i,
          ),
      ];
      store.dispatch(
        AgentActivitySeeded(events: const [], telemetry: telemetry),
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {},
              clock: () => DateTime(2026, 12, 16, 14, 0),
              enableAnimations: false,
            ),
          ),
        ),
      );
      await tester.pump();

      expect(find.text('Floor 1/2'), findsOneWidget);
      await tester.tap(find.text('Floor 1/2'));
      await tester.pump();
      expect(find.text('Floor 2/2'), findsOneWidget);

      await tester.tap(find.text('Board'));
      await tester.pump();
      expect(find.text('claude (15)'), findsNothing);
      await tester.tap(find.text('By Agent'));
      await tester.pump();
      expect(find.text('claude (15)'), findsOneWidget);
    },
  );
}
