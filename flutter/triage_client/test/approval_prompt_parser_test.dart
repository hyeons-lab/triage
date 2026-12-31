import 'package:flutter_test/flutter_test.dart';
import 'package:triage_client/terminal/approval_prompt_parser.dart';

void main() {
  test('returns null for ordinary terminal output without approval flag', () {
    final prompt = parseApprovalPrompt(
      pendingApproval: false,
      visibleRows: const [
        '1. First build step',
        '2. Second build step',
        'cargo test passed',
        r'~/repo $',
      ],
    );
    expect(prompt, isNull);
  });

  test('parses [y/N] confirmation prompts into tap-to-answer choices', () {
    final prompt = parseApprovalPrompt(
      pendingApproval: false,
      visibleRows: const ['Apply database migration? [y/N]'],
    );
    expect(prompt, isNotNull);
    expect(prompt!.reason, 'Apply database migration? [y/N]');
    expect(prompt.choices.map((c) => (c.label, c.bytes)).toList(), [
      ('Yes (y)', 'y\r'),
      ('No (n)', 'n\r'),
      ('Esc', '\x1b'),
    ]);
  });

  test('parses numbered menu choices ahead of fallback defaults', () {
    final prompt = parseApprovalPrompt(
      pendingApproval: false,
      visibleRows: const [
        'Do you want to proceed?',
        '❯ 1. Yes',
        '  2. Yes, always allow',
        '  3. No, cancel',
      ],
    );
    expect(prompt, isNotNull);
    expect(prompt!.reason, 'Do you want to proceed?');
    expect(prompt.choices.map((c) => (c.label, c.bytes)).toList(), [
      ('1. Yes', '1'),
      ('2. Yes, always allow', '2'),
      ('3. No, cancel', '3'),
      ('Esc', '\x1b'),
    ]);
  });

  test('ignores daemon pendingApproval when rows lack a visible prompt', () {
    final prompt = parseApprovalPrompt(
      pendingApproval: true,
      pendingApprovalReason: 'Tool requires human approval: rm -rf ./tmp',
      visibleRows: const ['waiting...'],
    );
    expect(prompt, isNull);
  });

  test('parses box-bordered numbered menu choices', () {
    final prompt = parseApprovalPrompt(
      pendingApproval: true,
      pendingApprovalReason: 'Tool needs confirmation',
      visibleRows: const [
        '│ Grant requested permission?',
        '│ > 1. Yes, grant permission',
        '│   2. No, deny permission',
      ],
    );
    expect(prompt, isNotNull);
    expect(prompt!.choices.map((c) => (c.label, c.bytes)).toList(), [
      ('1. Yes, grant permission', '1'),
      ('2. No, deny permission', '2'),
      ('Esc', '\x1b'),
    ]);
  });

  test('uses Confirm instead of y when phrase appears without [y/n]', () {
    final prompt = parseApprovalPrompt(
      pendingApproval: false,
      visibleRows: const ['Do you want to proceed?'],
    );
    expect(prompt, isNotNull);
    expect(prompt!.choices.map((c) => (c.label, c.bytes)).toList(), [
      ('Confirm', '\r'),
      ('Esc', '\x1b'),
    ]);
  });

  test('parses wrapped Antigravity Grant requested permission 6-option menu', () {
    final prompt = parseApprovalPrompt(
      pendingApproval: false,
      visibleRows: const [
        'Tool',
        'Reason: tool update_steps is not judged tool:update_steps',
        'Grant requested permission?',
        '> 1. Yes, grant permission',
        "2. Yes, and always grant permission for 'tool:update_steps' in this",
        'conversation',
        "3. Yes, and always grant permission for 'tool:update_steps' (Persist to",
        'settings.json)',
        '4. No, deny permission',
        "5. No, and always deny permission for 'tool:update_steps' in this",
        'conversation',
        "6. No, and always deny permission for 'tool:update_steps' (Persist to",
        'settings.json)',
      ],
    );
    expect(prompt, isNotNull);
    expect(prompt!.reason, 'Grant requested permission?');
    expect(prompt.choices.map((c) => c.bytes).toList(), [
      '1',
      '2',
      '3',
      '4',
      '\x1b',
    ]);
    expect(prompt.choices.first.label, '1. Yes, grant permission');
  });

  test('uses the on-screen question when the judge model failed to load', () {
    final prompt = parseApprovalPrompt(
      pendingApproval: true,
      pendingApprovalReason: 'local model failed to load',
      visibleRows: const [
        'Do you want to proceed?',
        '❯ 1. Yes',
        '  2. No, cancel',
      ],
    );
    expect(prompt, isNotNull);
    expect(prompt!.reason, 'Do you want to proceed?');
    expect(prompt.choices.map((c) => c.bytes).toList(), ['1', '2', '\x1b']);
  });

  test(
    'ignores unjudged-tool fallback approval reasons without visible prompt',
    () {
      final prompt = parseApprovalPrompt(
        pendingApproval: true,
        pendingApprovalReason: 'tool exit_plan_mode is not judged',
        visibleRows: const ['working on plan...'],
      );
      expect(prompt, isNull);
    },
  );

  test(
    'truncates numbered choice labels safely across emoji surrogate pairs',
    () {
      const longEmoji =
          '1. Allow tool with emoji suffix 😀😁😂😃😄😅😆😇😉😊😋😌😍😎😏😐😑';
      final prompt = parseApprovalPrompt(
        pendingApproval: false,
        visibleRows: const [
          'Grant requested permission?',
          '> $longEmoji',
          '2. No, deny permission',
        ],
      );
      expect(prompt, isNotNull);
      final label = prompt!.choices.first.label;
      expect(label.endsWith('…'), isTrue);
      expect(label.runes.length, 25);
      for (var i = 0; i < label.codeUnits.length; i++) {
        final cu = label.codeUnits[i];
        if (cu >= 0xD800 && cu <= 0xDBFF) {
          expect(i + 1, lessThan(label.codeUnits.length));
        }
      }
    },
  );
}
