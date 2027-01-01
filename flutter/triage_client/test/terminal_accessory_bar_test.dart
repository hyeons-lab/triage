import 'package:material_ui/material_ui.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:triage_client/widgets/terminal_accessory_bar.dart';

void main() {
  // Pumps the bar and returns the list of byte sequences it emits through
  // onSend, plus counters of onToggleCtrl and onPaste taps.
  Future<
    ({
      List<String> sent,
      int Function() ctrlToggles,
      int Function() altToggles,
      int Function() pastes,
    })
  >
  pumpBar(
    WidgetTester tester, {
    bool ctrlArmed = false,
    bool altArmed = false,
  }) async {
    final sent = <String>[];
    var ctrlToggles = 0;
    var altToggles = 0;
    var pastes = 0;
    await tester.pumpWidget(
      MaterialApp(
        home: Scaffold(
          body: Align(
            alignment: Alignment.bottomCenter,
            child: TerminalAccessoryBar(
              onSend: sent.add,
              onToggleCtrl: () => ctrlToggles++,
              onToggleAlt: () => altToggles++,
              onPaste: () => pastes++,
              ctrlArmed: ctrlArmed,
              altArmed: altArmed,
            ),
          ),
        ),
      ),
    );
    return (
      sent: sent,
      ctrlToggles: () => ctrlToggles,
      altToggles: () => altToggles,
      pastes: () => pastes,
    );
  }

  Future<void> tapKey(WidgetTester tester, String label) async {
    final finder = find.text(label);
    await tester.ensureVisible(finder);
    await tester.pumpAndSettle();
    await tester.tap(finder);
    await tester.pump();
  }

  testWidgets('each key emits its byte sequence through onSend', (
    tester,
  ) async {
    final bar = await pumpBar(tester);

    await tapKey(tester, 'esc');
    await tapKey(tester, 'tab');
    await tapKey(tester, '⇧tab');
    await tapKey(tester, 'enter');
    await tapKey(tester, '▲');
    await tapKey(tester, '▼');
    await tapKey(tester, '◀');
    await tapKey(tester, '▶');
    await tapKey(tester, '^C');
    await tapKey(tester, '^O');
    await tapKey(tester, '^K');
    await tapKey(tester, '/');
    await tapKey(tester, '|');
    await tapKey(tester, '-');
    await tapKey(tester, '~');

    expect(bar.sent, [
      '\x1b',
      '\t',
      '\x1b[Z',
      '\r',
      '\x1b[A',
      '\x1b[B',
      '\x1b[D',
      '\x1b[C',
      '\x03',
      '\x0f',
      '\x0b',
      '/',
      '|',
      '-',
      '~',
    ]);
  });

  testWidgets('ctrl reports through onToggleCtrl, not onSend', (tester) async {
    final bar = await pumpBar(tester);
    await tapKey(tester, 'ctrl');
    expect(bar.ctrlToggles(), 1);
    expect(bar.sent, isEmpty);
  });

  testWidgets('ctrl still toggles (never sends) even while already armed', (
    tester,
  ) async {
    final bar = await pumpBar(tester, ctrlArmed: true);
    await tapKey(tester, 'ctrl');
    expect(bar.ctrlToggles(), 1);
    expect(bar.sent, isEmpty);
  });

  Color ctrlKeyColor(WidgetTester tester) {
    final container = tester.widget<Container>(
      find
          .ancestor(of: find.text('ctrl'), matching: find.byType(Container))
          .first,
    );
    return (container.decoration as BoxDecoration).color!;
  }

  testWidgets('the ctrl key is highlighted only while armed', (tester) async {
    await pumpBar(tester, ctrlArmed: false);
    expect(ctrlKeyColor(tester), const Color(0xff232c2f));

    await pumpBar(tester, ctrlArmed: true);
    expect(ctrlKeyColor(tester), const Color(0xff2b6a63));
  });

  testWidgets('paste reports through onPaste, not onSend', (tester) async {
    final bar = await pumpBar(tester);
    await tapKey(tester, 'paste');
    expect(bar.pastes(), 1);
    expect(bar.sent, isEmpty);
    expect(bar.ctrlToggles(), 0);
  });

  testWidgets('no keyboard toggle lives in the accessory row', (tester) async {
    // The soft-keyboard switch moved to the workspace header; the bottom
    // bar keeps input keys only.
    await pumpBar(tester);
    expect(find.text('kbd'), findsNothing);
    expect(find.text('esc'), findsOneWidget);
  });

  Color altKeyColor(WidgetTester tester) {
    final container = tester.widget<Container>(
      find
          .ancestor(of: find.text('alt'), matching: find.byType(Container))
          .first,
    );
    return (container.decoration as BoxDecoration).color!;
  }

  testWidgets('alt reports through onToggleAlt and highlights while armed', (
    tester,
  ) async {
    final bar = await pumpBar(tester, altArmed: false);
    expect(altKeyColor(tester), const Color(0xff232c2f));
    await tapKey(tester, 'alt');
    expect(bar.altToggles(), 1);
    expect(bar.sent, isEmpty);

    await pumpBar(tester, altArmed: true);
    expect(altKeyColor(tester), const Color(0xff2b6a63));
  });
}
