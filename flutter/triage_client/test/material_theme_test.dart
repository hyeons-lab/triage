import 'package:flutter_test/flutter_test.dart';
import 'package:material_ui/material_ui.dart';
import 'package:triage_client/main.dart';

void main() {
  testWidgets('the app theme uses Material 3 Expressive', (tester) async {
    await tester.pumpWidget(const TriageClientApp());

    final context = tester.element(find.byType(TriageHome));
    expect(
      TextButtonTheme.variantOf(context),
      StyleVariant.material3Expressive,
    );
    expect(
      ElevatedButtonTheme.variantOf(context),
      StyleVariant.material3Expressive,
    );
    expect(
      OutlinedButtonTheme.variantOf(context),
      StyleVariant.material3Expressive,
    );
    expect(
      FilledButtonTheme.variantOf(context),
      StyleVariant.material3Expressive,
    );
    expect(
      IconButtonTheme.variantOf(context),
      StyleVariant.material3Expressive,
    );
    expect(
      FloatingActionButtonTheme.variantOf(context),
      StyleVariant.material3Expressive,
    );

    final textTheme = Theme.of(context).textTheme;
    expect(textTheme.bodyMediumEmphasized, isNotNull);
    expect(textTheme.bodyMedium?.fontFamily, 'Segoe UI');
    expect(textTheme.bodyMediumEmphasized?.fontFamily, 'Segoe UI');
  });
}
