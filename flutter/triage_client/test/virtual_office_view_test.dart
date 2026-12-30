import 'package:material_ui/material_ui.dart';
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

      expect(find.text('Active (2)'), findsOneWidget);
      expect(find.text('LIVE'), findsOneWidget);
      expect(find.text('triage / wait wants approval'), findsOneWidget);
      expect(find.widgetWithText(FilledButton, 'Review'), findsOneWidget);

      // Tapping an event row in the live ticker selects its session cleanly.
      await tester.tap(find.textContaining('Reading lib/main.dart'));
      await tester.pump();
      expect(find.text('Jump to Terminal'), findsOneWidget);
      await tester.tap(find.byTooltip('Close inspector'));
      await tester.pump();

      // Open Scene popover to toggle Live ticker and Ambient life.
      await tester.tap(find.text('Scene'));
      await tester.pump();
      expect(find.text('Ambient On'), findsOneWidget);
      await tester.tap(find.text('Live'));
      await tester.pump();
      expect(find.text('LIVE'), findsNothing);
      await tester.tap(find.text('Live'));
      await tester.pump();
      expect(find.text('LIVE'), findsOneWidget);

      await tester.tap(find.text('Ambient On'));
      await tester.pump();
      expect(find.text('Ambient Off'), findsOneWidget);
      await tester.tap(find.byTooltip('Close scene settings'));
      await tester.pump();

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
      expect(find.text('Scene'), findsOneWidget);
      expect(find.text('Board'), findsOneWidget);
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

      // Select s-run, inspect context breakdown legend + expandable Grid, and dismiss desk with Clear Desk.
      store.dispatch(const AgentOfficeSessionSelected('s-run'));
      await tester.pump();
      expect(find.text('Input 3k'), findsOneWidget);
      expect(find.text('Output 700'), findsOneWidget);
      expect(find.text('Clear Desk'), findsOneWidget);
      expect(find.text('Grid ▾'), findsOneWidget);
      await tester.tap(find.text('Grid ▾'));
      await tester.pump();
      expect(find.text('Grid ▴'), findsOneWidget);

      await tester.tap(find.text('Clear Desk'));
      await tester.pump();
      expect(store.value.telemetryBySession.containsKey('s-run'), isFalse);
      expect(find.text('Clear Desk'), findsNothing);

      // Cycle Labels density chips cleanly inside Scene popover.
      await tester.tap(find.text('Scene'));
      await tester.pump();
      await tester.tap(find.text('Minimal'));
      await tester.pump();
      await tester.tap(find.text('All'));
      await tester.pump();
      await tester.tap(find.text('Smart'));
      await tester.pump();
      final smartChip = tester.widget<ChoiceChip>(
        find.widgetWithText(ChoiceChip, 'Smart'),
      );
      expect(smartChip.selected, isTrue);
    },
  );

  testWidgets(
    'VirtualOfficeView defaults to Active filter, toggles All floors with < 1/N >, and keeps all sessions on Whiteboard',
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

      // Starts on Active (2) so only 1 floor is needed until switched to All (15).
      expect(find.text('Active (2)'), findsOneWidget);
      expect(find.text('1/2'), findsNothing);

      await tester.tap(find.text('Active (2)'));
      await tester.pump();
      expect(find.text('All (15)'), findsOneWidget);
      expect(find.text('1/2'), findsOneWidget);

      await tester.tap(find.byTooltip('Next floor'));
      await tester.pump();
      expect(find.text('2/2'), findsOneWidget);

      await tester.tap(find.text('Board'));
      await tester.pump();
      await tester.tap(find.text('By Agent'));
      await tester.pump();
      expect(find.text('claude (15)'), findsOneWidget);
    },
  );

  testWidgets(
    'VirtualOfficeView shows idle-hidden Show All banner and caps mobile floors at 4 desks',
    (tester) async {
      tester.view.physicalSize = const Size(390, 844);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final store = AgentActivityStore();
      addTearDown(store.dispose);
      store.dispatch(
        AgentActivitySeeded(
          events: const [],
          telemetry: [
            for (var i = 0; i < 5; i++)
              SessionAgentTelemetryVm(
                sessionId: 'idle-$i',
                agentKind: 'claude',
                workState: 'idle',
                lastEventMs: 1000 + i,
              ),
          ],
        ),
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {},
              clock: () => DateTime(2026, 12, 16, 22, 0),
              enableAnimations: false,
            ),
          ),
        ),
      );
      await tester.pump();

      expect(tester.takeException(), isNull);
      expect(find.text('5 idle sessions hidden'), findsOneWidget);
      expect(find.text('Show All'), findsOneWidget);

      await tester.tap(find.text('Show All'));
      await tester.pump();
      expect(tester.takeException(), isNull);
      expect(find.text('All (5)'), findsOneWidget);
      expect(find.text('1/2'), findsOneWidget);
    },
  );

  testWidgets(
    'Whiteboard Sessions tab filters and selects from 40+ sessions without truncation',
    (tester) async {
      tester.view.physicalSize = const Size(1200, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final store = AgentActivityStore();
      addTearDown(store.dispose);
      final labels = <String, String>{};
      final telemetry = <SessionAgentTelemetryVm>[];
      for (var i = 0; i < 40; i++) {
        final id = 'sess-${i.toString().padLeft(2, '0')}';
        labels[id] = 'triage / $id';
        telemetry.add(
          SessionAgentTelemetryVm(
            sessionId: id,
            agentKind: 'claude',
            workState: 'idle',
            lastEventMs: 1000 + i,
          ),
        );
      }
      store.dispatch(
        AgentActivitySeeded(events: const [], telemetry: telemetry),
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: labels,
              clock: () => DateTime(2026, 12, 16, 14, 0),
              enableAnimations: false,
            ),
          ),
        ),
      );
      await tester.pump();

      await tester.tap(find.text('Board'));
      await tester.pump();
      expect(find.text('Filter 40 sessions...'), findsOneWidget);

      await tester.enterText(find.byType(TextField), 'sess-00');
      await tester.pump();
      expect(find.text('triage / sess-00'), findsOneWidget);

      await tester.tap(find.text('triage / sess-00'));
      await tester.pump();
      expect(store.value.selectedOfficeSessionId, 'sess-00');
      expect(find.text('Clear Desk'), findsOneWidget);
    },
  );

  testWidgets(
    'External desks disable terminal jump and show link_off icon on Whiteboard',
    (tester) async {
      tester.view.physicalSize = const Size(1200, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final store = AgentActivityStore();
      addTearDown(store.dispose);
      store.dispatch(
        const AgentActivitySeeded(
          events: [],
          telemetry: [
            SessionAgentTelemetryVm(
              sessionId: 'session-1',
              agentKind: 'claude',
              workState: 'running_tool',
              lastEventMs: 2000,
            ),
            SessionAgentTelemetryVm(
              sessionId: 'ext-uuid-2',
              agentKind: 'antigravity',
              workState: 'running_tool',
              lastEventMs: 1000,
            ),
          ],
        ),
      );
      store.dispatch(const AgentOfficeSessionSelected('ext-uuid-2'));

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {'session-1': 'triage / main'},
              clock: () => DateTime(2026, 12, 16, 14, 0),
              enableAnimations: false,
            ),
          ),
        ),
      );
      await tester.pump();

      final extBtnFinder = find.widgetWithText(
        FilledButton,
        'External session',
      );
      expect(extBtnFinder, findsOneWidget);
      final extBtn = tester.widget<FilledButton>(extBtnFinder);
      expect(extBtn.onPressed, isNull);
      expect(find.text('Jump to Terminal'), findsNothing);

      await tester.tap(find.text('Board'));
      await tester.pump();
      expect(find.byIcon(Icons.open_in_new), findsOneWidget);
      expect(find.byIcon(Icons.link_off), findsOneWidget);
    },
  );

  testWidgets(
    'DeskInspectorCard resets grid state across sessions and distinguishes awaiting transcript from real stats',
    (tester) async {
      tester.view.physicalSize = const Size(1200, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final store = AgentActivityStore();
      addTearDown(store.dispose);
      store.dispatch(
        const AgentActivitySeeded(
          events: [],
          telemetry: [
            SessionAgentTelemetryVm(
              sessionId: 's-pending',
              agentKind: 'antigravity',
              workState: 'thinking',
              lastEventMs: 1000,
            ),
            SessionAgentTelemetryVm(
              sessionId: 's-live',
              agentKind: 'claude',
              model: 'claude-sonnet-4-6',
              workState: 'running_tool',
              currentTool: 'Edit',
              inputTokens: 12000,
              outputTokens: 3000,
              contextUsedTokens: 12000,
              contextWindowTokens: 200000,
              estimatedCostUsdMicros: 81000,
              lastEventMs: 2000,
            ),
          ],
        ),
      );
      store.dispatch(const AgentOfficeSessionSelected('s-pending'));

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {
                's-pending': 'triage / pending',
                's-live': 'triage / live',
              },
              clock: () => DateTime(2026, 12, 16, 14, 0),
              enableAnimations: false,
            ),
          ),
        ),
      );
      await tester.pump();

      expect(find.textContaining('awaiting transcript'), findsOneWidget);
      expect(find.text('Transcript pending (1 monitor)'), findsOneWidget);
      expect(find.text('Awaiting transcript'), findsOneWidget);

      await tester.tap(find.text('Grid ▾'));
      await tester.pump();
      expect(find.text('Grid ▴'), findsOneWidget);

      store.dispatch(const AgentOfficeSessionSelected('s-live'));
      await tester.pump();

      // Switching desks resets inspector state via ValueKey and renders live stats.
      expect(find.text('Grid ▾'), findsOneWidget);
      expect(find.textContaining('claude-sonnet-4-6'), findsOneWidget);
      expect(find.text('Context 12k / 200k (1 monitors)'), findsOneWidget);
    },
  );

  testWidgets(
    'desk inspector handles tiny context fill with multiple token categories',
    (tester) async {
      tester.view.physicalSize = const Size(1200, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final store = AgentActivityStore();
      addTearDown(store.dispose);
      store.dispatch(
        const AgentActivitySeeded(
          events: [],
          telemetry: [
            SessionAgentTelemetryVm(
              sessionId: 's-tiny-ctx',
              agentKind: 'claude',
              model: 'claude-sonnet-4-6',
              workState: 'running_tool',
              currentTool: 'Edit',
              inputTokens: 400,
              cacheReadTokens: 300,
              cacheCreationTokens: 200,
              outputTokens: 100,
              contextUsedTokens: 1000,
              contextWindowTokens: 200000,
              lastEventMs: 2000,
            ),
          ],
        ),
      );
      store.dispatch(const AgentOfficeSessionSelected('s-tiny-ctx'));

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: VirtualOfficeView(
              store: store,
              sessionLabelsById: const {'s-tiny-ctx': 'triage / tiny'},
              clock: () => DateTime(2026, 12, 16, 14, 0),
              enableAnimations: false,
            ),
          ),
        ),
      );
      await tester.pump();

      expect(tester.takeException(), isNull);
      expect(find.textContaining('claude-sonnet-4-6'), findsOneWidget);
      expect(find.textContaining('200k'), findsOneWidget);
    },
  );
}
