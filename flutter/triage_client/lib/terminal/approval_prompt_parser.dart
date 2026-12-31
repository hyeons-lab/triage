class ApprovalChoice {
  const ApprovalChoice({
    required this.label,
    required this.bytes,
    this.isPrimary = false,
    this.isDestructive = false,
  });

  final String label;
  final String bytes;
  final bool isPrimary;
  final bool isDestructive;
}

class ApprovalPromptState {
  const ApprovalPromptState({
    required this.reason,
    required this.choices,
    required this.signature,
  });

  final String reason;
  final List<ApprovalChoice> choices;
  final String signature;
}

final RegExp _numberedOptionPattern = RegExp(
  r'^(?:[│┃|]\s*)?(?:[❯›>*•-]\s*)?([1-9])[.)]\s+(.+)$',
);

const List<String> _approvalPhrases = <String>[
  'do you want to proceed',
  'do you want to continue',
  'do you want to run',
  'do you want to allow',
  'grant requested permission',
  'yes, grant permission',
  'allow once',
  'yes, allow',
  "yes, and don't ask again",
  'approve this',
  'waiting for approval',
  'press enter to confirm',
];

const List<String> _yesNoTokens = <String>[
  '[y/n]',
  '[y/n?',
  '(y/n)',
  '[yes/no]',
  '(yes/no)',
  '[y/n/a]',
  '(y/n/a)',
];

String _truncateChipLabel(String digit, String text) {
  final compact = text.replaceAll(RegExp(r'\s+'), ' ').trim();
  const maxBodyLen = 22;
  final runes = compact.runes.toList(growable: false);
  final body = runes.length <= maxBodyLen
      ? compact
      : '${String.fromCharCodes(runes.take(maxBodyLen - 1))}…';
  return '$digit. $body';
}

bool _isDestructiveOption(String body) {
  final lower = body.toLowerCase();
  return lower == 'no' ||
      lower.startsWith('no,') ||
      lower.startsWith('no ') ||
      lower.contains('deny') ||
      lower.contains('reject') ||
      lower.contains('cancel') ||
      lower.contains("don't");
}

String? _detectApprovalPhrase(List<String> tailRows) {
  final recent = tailRows.length <= 28
      ? tailRows
      : tailRows.sublist(tailRows.length - 28);
  for (final line in recent.reversed) {
    final lower = line.toLowerCase();
    for (final token in _yesNoTokens) {
      if (lower.contains(token)) return line;
    }
  }
  // Prefer prompt question lines over numbered option lines when both are visible.
  for (final line in recent.reversed) {
    if (_numberedOptionPattern.hasMatch(line)) continue;
    final lower = line.toLowerCase();
    for (final phrase in _approvalPhrases) {
      if (lower.contains(phrase)) return line;
    }
  }
  for (final line in recent.reversed) {
    final lower = line.toLowerCase();
    for (final phrase in _approvalPhrases) {
      if (lower.contains(phrase)) return line;
    }
  }
  return null;
}

List<ApprovalChoice> _extractNumberedChoices(List<String> tailRows) {
  final found = <int, String>{};
  for (final line in tailRows) {
    final match = _numberedOptionPattern.firstMatch(line);
    if (match == null) continue;
    final digit = int.tryParse(match.group(1) ?? '');
    final body = match.group(2)?.trim() ?? '';
    if (digit == null || body.isEmpty) continue;
    found[digit] = body;
  }
  if (found.length < 2 || !found.containsKey(1)) {
    return const <ApprovalChoice>[];
  }
  final orderedDigits = found.keys.toList()..sort();
  final choices = <ApprovalChoice>[];
  for (final digit in orderedDigits.take(4)) {
    final body = found[digit]!;
    final digitStr = '$digit';
    choices.add(
      ApprovalChoice(
        label: _truncateChipLabel(digitStr, body),
        bytes: digitStr,
        isPrimary: digit == 1,
        isDestructive: _isDestructiveOption(body),
      ),
    );
  }
  choices.add(
    const ApprovalChoice(label: 'Esc', bytes: '\x1b', isDestructive: true),
  );
  return choices;
}

bool _isUnjudgedToolReason(String reason) {
  final lower = reason.toLowerCase();
  return lower.startsWith('tool ') && lower.endsWith(' is not judged');
}

/// Judge machinery status, not the question the person is being asked.
///
/// These strings are recorded as `pending_approval_reason` when the on-device
/// model cannot decide. They must not replace the prompt that is on screen.
bool isInternalJudgeStatus(String reason) {
  final lower = reason.trim().toLowerCase();
  return lower.startsWith('local model ') ||
      lower == 'judge queue is full' ||
      lower.startsWith('judging is disabled') ||
      lower.startsWith('judging is off');
}

/// Derives tap-to-answer approval choices from daemon snapshot flags and the
/// bottom non-empty terminal rows, returning `null` when no confirmation is due.
ApprovalPromptState? parseApprovalPrompt({
  required bool pendingApproval,
  String? pendingApprovalReason,
  required List<String> visibleRows,
}) {
  final tailRows = visibleRows
      .map((row) => row.trim())
      .where((row) => row.isNotEmpty)
      .toList();
  final slice = tailRows.length <= 28
      ? tailRows
      : tailRows.sublist(tailRows.length - 28);

  final trimmedReason = pendingApprovalReason?.trim();
  final detectedLine = _detectApprovalPhrase(slice);
  final effectivePendingApproval =
      pendingApproval &&
      (trimmedReason == null || !_isUnjudgedToolReason(trimmedReason));
  if (!effectivePendingApproval && detectedLine == null) {
    return null;
  }

  final headlineReason =
      (trimmedReason != null &&
          trimmedReason.isNotEmpty &&
          !isInternalJudgeStatus(trimmedReason))
      ? trimmedReason
      : null;
  final reason = headlineReason ?? detectedLine ?? 'Approval requested';
  final lowerContext =
      '${reason.toLowerCase()}\n${slice.join('\n').toLowerCase()}';

  final numbered = _extractNumberedChoices(slice);
  final List<ApprovalChoice> choices;
  if (numbered.isNotEmpty) {
    choices = numbered;
  } else if (lowerContext.contains('press enter to confirm')) {
    choices = const <ApprovalChoice>[
      ApprovalChoice(label: 'Confirm', bytes: '\r', isPrimary: true),
      ApprovalChoice(label: 'Esc', bytes: '\x1b', isDestructive: true),
    ];
  } else if (lowerContext.contains('[y/n/a]') ||
      lowerContext.contains('(y/n/a)')) {
    choices = const <ApprovalChoice>[
      ApprovalChoice(label: 'Yes (y)', bytes: 'y\r', isPrimary: true),
      ApprovalChoice(label: 'Always (a)', bytes: 'a\r'),
      ApprovalChoice(label: 'No (n)', bytes: 'n\r', isDestructive: true),
      ApprovalChoice(label: 'Esc', bytes: '\x1b'),
    ];
  } else if (_yesNoTokens.any(lowerContext.contains)) {
    choices = const <ApprovalChoice>[
      ApprovalChoice(label: 'Yes (y)', bytes: 'y\r', isPrimary: true),
      ApprovalChoice(label: 'No (n)', bytes: 'n\r', isDestructive: true),
      ApprovalChoice(label: 'Esc', bytes: '\x1b'),
    ];
  } else if (detectedLine != null) {
    choices = const <ApprovalChoice>[
      ApprovalChoice(label: 'Confirm', bytes: '\r', isPrimary: true),
      ApprovalChoice(label: 'Esc', bytes: '\x1b', isDestructive: true),
    ];
  } else {
    return null;
  }

  final sigHead = detectedLine ?? reason;
  final signature =
      '$sigHead|${choices.map((c) => '${c.label}:${c.bytes}').join(',')}';
  return ApprovalPromptState(
    reason: reason,
    choices: choices,
    signature: signature,
  );
}
