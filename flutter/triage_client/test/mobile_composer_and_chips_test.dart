import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:triage_client/terminal/terminal_cell_buffer.dart';
import 'package:triage_client/widgets/approval_chips_bar.dart';
import 'package:triage_client/widgets/terminal_accessory_bar.dart';
import 'package:triage_client/widgets/terminal_composer_bar.dart';
import 'package:triage_client/widgets/terminal_pane.dart';

void main() {
  const androidVariant = TargetPlatformVariant({TargetPlatform.android});

  Future<(TerminalController, TerminalCellBuffer, List<String>)>
  pumpNativeAndroidPane(
    WidgetTester tester, {
    bool pendingApproval = false,
    String? pendingApprovalReason,
    bool bracketedPasteEnabled = false,
  }) async {
    final previousForce = TerminalPane.debugForceNativeTerminalView;
    TerminalPane.debugForceNativeTerminalView = true;
    final controller = TerminalController();
    final terminal = TerminalCellBuffer(cols: 80, rows: 24);
    final sent = <String>[];
    void captureInput(String data) => sent.add(data);
    controller.addInputListener(captureInput);

    addTearDown(() {
      TerminalPane.debugForceNativeTerminalView = previousForce;
      controller.removeInputListener(captureInput);
      controller.dispose();
      terminal.dispose();
    });

    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: TerminalPane(
            terminalId: 'composer-chips-test',
            controller: controller,
            terminal: terminal,
            fallbackRows: const [],
            onTerminalResizeBind: (_) {},
            bracketedPasteEnabled: bracketedPasteEnabled,
            pendingApproval: pendingApproval,
            pendingApprovalReason: pendingApprovalReason,
          ),
        ),
      ),
    );
    await tester.pump();
    return (controller, terminal, sent);
  }

  testWidgets('TerminalAccessoryBar renders compose toggle when wired', (
    WidgetTester tester,
  ) async {
    final sent = <String>[];
    var toggles = 0;

    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Align(
            alignment: Alignment.bottomCenter,
            child: TerminalAccessoryBar(
              onSend: sent.add,
              onToggleCtrl: () {},
              onPaste: () {},
              ctrlArmed: false,
              composeOpen: true,
              onToggleComposer: () => toggles++,
            ),
          ),
        ),
      ),
    );

    await tester.tap(find.text('compose'));
    await tester.pump();
    expect(toggles, 1);
    expect(sent, isEmpty);
  });

  testWidgets(
    'composer bar toggles cleanly, preserves draft across close, and sends single and multiline drafts',
    variant: androidVariant,
    (WidgetTester tester) async {
      final (_, _, sent) = await pumpNativeAndroidPane(
        tester,
        bracketedPasteEnabled: true,
      );

      expect(find.byType(TerminalComposerBar), findsNothing);
      await tester.tap(find.text('compose'));
      await tester.pump();

      expect(find.byType(TerminalComposerBar), findsOneWidget);
      await tester.enterText(find.byType(TextField), 'git status');
      await tester.pump();

      // Closing composer preserves draft for when it is reopened.
      await tester.tap(find.text('compose'));
      await tester.pump();
      expect(find.byType(TerminalComposerBar), findsNothing);

      await tester.tap(find.text('compose'));
      await tester.pump();
      expect(
        tester.widget<TextField>(find.byType(TextField)).controller?.text,
        'git status',
      );

      // Sending single-line draft sends text + CR and clears the draft.
      await tester.tap(find.byIcon(Icons.send_rounded));
      await tester.pump();
      expect(sent, ['git status\r']);
      expect(
        tester.widget<TextField>(find.byType(TextField)).controller?.text,
        isEmpty,
      );
      sent.clear();

      // Sending multiline draft wraps in bracketed paste and submits CR.
      await tester.enterText(find.byType(TextField), 'line one\nline two');
      await tester.pump();
      await tester.tap(find.byIcon(Icons.send_rounded));
      await tester.pump();
      expect(sent, ['\x1b[200~line one\nline two\x1b[201~', '\r']);
    },
  );

  testWidgets(
    'approval chips appear for pending approval and send choice on tap',
    variant: androidVariant,
    (WidgetTester tester) async {
      final (_, _, sent) = await pumpNativeAndroidPane(
        tester,
        pendingApproval: true,
        pendingApprovalReason: 'Run migration? [y/N]',
      );

      expect(find.text('Run migration? [y/N]'), findsOneWidget);
      expect(find.text('Yes (y)'), findsOneWidget);
      expect(find.text('No (n)'), findsOneWidget);

      await tester.tap(find.text('Yes (y)'));
      await tester.pump();

      expect(sent, ['y\r']);
      // Dismisses immediately after tap so stale chips do not linger.
      expect(find.text('Yes (y)'), findsNothing);
    },
  );

  testWidgets(
    'sticky alt key modifies accessory keys, arrows, and next soft-keyboard char then disarms',
    variant: androidVariant,
    (WidgetTester tester) async {
      final (_, _, sent) = await pumpNativeAndroidPane(tester);

      // Alt + enter -> ESC + CR
      await tester.tap(find.text('alt'));
      await tester.pump();
      await tester.tap(find.text('enter'));
      await tester.pump();
      expect(sent.last, '\x1b\r');

      // Disarmed automatically: next enter is plain CR.
      await tester.tap(find.text('enter'));
      await tester.pump();
      expect(sent.last, '\r');

      // Alt + left arrow -> CSI 1;3 D
      await tester.tap(find.text('alt'));
      await tester.pump();
      await tester.tap(find.text('◀'));
      await tester.pump();
      expect(sent.last, '\x1b[1;3D');

      // Alt + 'b' via IME commits ESC + 'b' and disarms.
      await tester.tap(find.text('alt'));
      await tester.pump();
      final state = tester.state(find.byType(TerminalPane)) as dynamic;
      final currentVal = state.currentTextEditingValue as TextEditingValue;
      state.updateEditingValue(
        TextEditingValue(
          text: '${currentVal.text}b',
          selection: TextSelection.collapsed(
            offset: currentVal.text.length + 1,
          ),
        ),
      );
      await tester.pump();
      expect(sent.last, '\x1bb');
    },
  );

  testWidgets(
    'approval chips appearing with closed keyboard do not emit PTY resize or oscillate',
    variant: androidVariant,
    (WidgetTester tester) async {
      final (controller, terminal, _) = await pumpNativeAndroidPane(tester);
      // Settle initial layout and fit resize before attaching resize observer.
      await tester.pump(const Duration(milliseconds: 150));
      final initialHeight = terminal.viewHeight;
      final resizes = <(int, int)>[];
      void onResizeOut(int cols, int rows) => resizes.add((cols, rows));
      controller.addResizeOutListener(onResizeOut);
      addTearDown(() => controller.removeResizeOutListener(onResizeOut));

      void writePrompt() {
        terminal.setViewportLineForTest(
          0,
          TerminalCellLine.fromSpec(
            'Grant requested permission?'.split(''),
            width: terminal.viewWidth,
          ),
        );
        terminal.setViewportLineForTest(
          1,
          TerminalCellLine.fromSpec(
            '> 1. Yes, grant permission'.split(''),
            width: terminal.viewWidth,
          ),
        );
        terminal.setViewportLineForTest(
          2,
          TerminalCellLine.fromSpec(
            '  2. No, deny permission'.split(''),
            width: terminal.viewWidth,
          ),
        );
      }

      void clearPrompt() {
        for (var r = 0; r < 3; r++) {
          terminal.setViewportLineForTest(
            r,
            TerminalCellLine.blank(terminal.viewWidth),
          );
        }
      }

      writePrompt();
      await tester.pump(const Duration(milliseconds: 150));

      expect(find.byType(ApprovalChipsBar), findsOneWidget);
      expect(resizes, isEmpty);
      expect(terminal.viewHeight, initialHeight);

      // Transient clear frame during TUI redraw keeps chips mounted without flicker.
      clearPrompt();
      await tester.pump(const Duration(milliseconds: 50));
      expect(find.byType(ApprovalChipsBar), findsOneWidget);
      expect(resizes, isEmpty);

      // Prompt redraws before the 180ms debounce expires.
      writePrompt();
      await tester.pump(const Duration(milliseconds: 150));
      expect(find.byType(ApprovalChipsBar), findsOneWidget);
      expect(resizes, isEmpty);

      // Once cleared past the debounce window, chips unmount cleanly with no resize.
      clearPrompt();
      await tester.pump(const Duration(milliseconds: 220));
      expect(find.byType(ApprovalChipsBar), findsNothing);
      expect(resizes, isEmpty);
      expect(terminal.viewHeight, initialHeight);
    },
  );
}
