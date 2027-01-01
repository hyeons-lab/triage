import 'package:flutter/gestures.dart';
import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';

import 'package:triage_client/main.dart';
import 'package:triage_client/session_grouping.dart';

SessionVm _session({
  String title = 'triage / abc',
  String? customLabel,
  String? branch,
  String? repoRoot,
  String? worktreeRoot,
  String? cwd,
}) {
  return SessionVm(
    title: title,
    customLabel: customLabel,
    status: 'attached',
    statusColor: const Color(0xff7fd1c7),
    icon: Icons.terminal,
    rows: const [],
    branch: branch,
    repoRoot: repoRoot,
    worktreeRoot: worktreeRoot,
    cwd: cwd,
  );
}

void main() {
  group('railTitle', () {
    test('leads with the branch, not the repo', () {
      final session = _session(
        branch: 'feat/rail-row-identity',
        repoRoot: '/Users/me/dev/triage',
        worktreeRoot: '/Users/me/dev/triage/worktrees/rail-row-identity',
      );
      expect(session.railTitle, 'feat/rail-row-identity');
      // The header keeps its repo-first form.
      expect(session.displayTitle, 'triage · rail-row-identity');
    });

    test('falls back to the worktree when there is no branch', () {
      final session = _session(
        repoRoot: '/Users/me/dev/triage',
        worktreeRoot: '/Users/me/dev/triage/worktrees/detached-work',
      );
      expect(session.railTitle, 'detached-work');
    });

    test('falls back to the repo in a main checkout with no branch', () {
      final session = _session(
        repoRoot: '/Users/me/dev/triage',
        worktreeRoot: '/Users/me/dev/triage',
      );
      expect(session.railTitle, 'triage');
    });

    test('falls back to the cwd leaf outside a repo', () {
      final session = _session(cwd: '/Users/me/scratch');
      expect(session.railTitle, 'scratch');
    });

    test('falls back to the stable title with no context at all', () {
      expect(_session().railTitle, 'triage / abc');
    });

    test('ignores a whitespace-only branch', () {
      final session = _session(
        branch: '   ',
        repoRoot: '/Users/me/dev/triage',
        worktreeRoot: '/Users/me/dev/triage/worktrees/thing',
      );
      expect(session.railTitle, 'thing');
    });
  });

  group('railTitle inferred worktree', () {
    // A root/`main` session that drives a worktree with `git -C worktrees/x` is
    // seen on the worktree only for the instant the command runs, then reverts.
    // These simulate that: observe the worktree (transient), observe root again
    // (the revert), then assert the rail keeps leading with the worktree.
    final t0 = DateTime(2026, 7, 22, 12, 0);

    SessionVm rootSession() => _session(
      branch: 'main',
      repoRoot: '/dev/triage',
      worktreeRoot: '/dev/triage',
    );

    void observeWorktree(
      SessionVm s, {
      String branch = 'feat/x',
      String worktree = '/dev/triage/worktrees/x',
      required DateTime now,
    }) {
      s.applyContext(
        repoRoot: '/dev/triage',
        worktreeRoot: worktree,
        branch: branch,
        now: now,
      );
    }

    void observeRoot(SessionVm s, {required DateTime now}) {
      s.applyContext(
        repoRoot: '/dev/triage',
        worktreeRoot: '/dev/triage',
        branch: 'main',
        now: now,
      );
    }

    test('a root/main row leads with the worktree it was seen driving', () {
      final s = rootSession();
      expect(s.railTitleAt(t0), 'main');
      observeWorktree(s, now: t0);
      observeRoot(s, now: t0); // the command finished; back at the root.
      expect(s.railTitleAt(t0), 'feat/x');
    });

    test('the inferred worktree expires back to main after the TTL', () {
      final s = rootSession();
      observeWorktree(s, now: t0);
      observeRoot(s, now: t0);
      expect(
        s.railTitleAt(
          t0.add(SessionVm.stickyWorktreeTtl - const Duration(minutes: 1)),
        ),
        'feat/x',
      );
      expect(s.railTitleAt(t0.add(SessionVm.stickyWorktreeTtl)), 'main');
    });

    test('a fresh observation refreshes the expiry', () {
      final s = rootSession();
      observeWorktree(s, now: t0);
      observeRoot(s, now: t0);
      // Re-run `git -C worktrees/x` 20 minutes later.
      final t1 = t0.add(const Duration(minutes: 20));
      observeWorktree(s, now: t1);
      observeRoot(s, now: t1);
      // 45 min past the first sighting, but only 25 past the refresh — still shown.
      expect(s.railTitleAt(t0.add(const Duration(minutes: 45))), 'feat/x');
    });

    test('a live feature branch is never overridden by the inference', () {
      final s = rootSession();
      observeWorktree(s, now: t0);
      // The primary checkout itself is now on a feature branch (no worktree).
      s.applyContext(
        repoRoot: '/dev/triage',
        worktreeRoot: '/dev/triage',
        branch: 'feat/live',
        now: t0,
      );
      expect(s.railTitleAt(t0), 'feat/live');
    });

    test('a distinct current worktree still wins over the inference', () {
      final s = rootSession();
      observeWorktree(s, now: t0);
      // Now genuinely cd'd into a different worktree.
      s.applyContext(
        repoRoot: '/dev/triage',
        worktreeRoot: '/dev/triage/worktrees/y',
        branch: 'feat/y',
        now: t0,
      );
      expect(s.railTitleAt(t0), 'feat/y');
    });

    test('a later worktree replaces the earlier inference', () {
      final s = rootSession();
      observeWorktree(s, now: t0);
      observeRoot(s, now: t0);
      final t1 = t0.add(const Duration(minutes: 5));
      observeWorktree(
        s,
        branch: 'feat/z',
        worktree: '/dev/triage/worktrees/z',
        now: t1,
      );
      observeRoot(s, now: t1);
      expect(s.railTitleAt(t1), 'feat/z');
    });

    test('a row that never touched a worktree stays on main', () {
      final s = rootSession();
      observeRoot(s, now: t0);
      expect(s.railTitleAt(t0), 'main');
    });

    test('leaving the repo shows the cwd, not the old worktree', () {
      final s = rootSession();
      observeWorktree(s, now: t0);
      // cd'd out of the repo entirely — no git context, just a directory.
      s.applyContext(
        repoRoot: null,
        worktreeRoot: null,
        branch: null,
        cwd: '/tmp/scratch',
        now: t0,
      );
      expect(s.railTitleAt(t0), 'scratch');
    });

    test('a different repo does not inherit this repo\'s worktree', () {
      final s = rootSession();
      observeWorktree(s, now: t0);
      // Now sitting at the root of an entirely different repo. It shows that
      // repo's own `main`, never this repo's `feat/x`.
      s.applyContext(
        repoRoot: '/dev/other',
        worktreeRoot: '/dev/other',
        branch: 'main',
        now: t0,
      );
      expect(s.railTitleAt(t0), 'main');
      expect(s.railTitleAt(t0), isNot('feat/x'));
    });

    test('an inferred worktree on a default branch leads with its leaf', () {
      final s = rootSession();
      observeWorktree(
        s,
        branch: 'master',
        worktree: '/dev/triage/worktrees/hotfix',
        now: t0,
      );
      observeRoot(s, now: t0);
      // `master` says no more than the repo, so the worktree leaf is clearer.
      expect(s.railTitleAt(t0), 'hotfix');
    });

    test('the glance title follows the inferred worktree, repo-first', () {
      final s = rootSession();
      observeWorktree(s, now: t0);
      observeRoot(s, now: t0);
      // Card heading and screen-reader label track the visible line.
      expect(s.railTitleAt(t0), 'feat/x');
      expect(s.glanceTitleAt(t0), 'triage · feat/x');
    });

    test('the glance title is the live display name when not inferring', () {
      final s = rootSession();
      observeRoot(s, now: t0);
      // No inference: the card keeps the plain repo-first display name.
      expect(s.glanceTitleAt(t0), s.displayTitle);
      expect(s.glanceTitleAt(t0), 'triage · main');
    });

    test('the glance title reverts with the title after the TTL', () {
      final s = rootSession();
      observeWorktree(s, now: t0);
      observeRoot(s, now: t0);
      final expired = t0.add(SessionVm.stickyWorktreeTtl);
      expect(s.railTitleAt(expired), 'main');
      expect(s.glanceTitleAt(expired), 'triage · main');
    });

    test(
      'the inferred lead uses the worktree leaf when its branch is empty',
      () {
        final s = rootSession();
        observeWorktree(
          s,
          branch: '   ',
          worktree: '/dev/triage/worktrees/detached-x',
          now: t0,
        );
        observeRoot(s, now: t0);
        expect(s.railTitleAt(t0), 'detached-x');
      },
    );

    test(
      'an attach straight into a worktree is remembered across a revert',
      () {
        // The constructor seeds the inference, so a reconnect that opens on the
        // worktree survives the session dropping back to the root.
        final s = _session(
          branch: 'feat/x',
          repoRoot: '/dev/triage',
          worktreeRoot: '/dev/triage/worktrees/x',
        );
        final now = DateTime.now();
        s.applyContext(
          repoRoot: '/dev/triage',
          worktreeRoot: '/dev/triage',
          branch: 'main',
          now: now,
        );
        expect(s.railTitleAt(now), 'feat/x');
      },
    );
  });

  group('worktreeEchoesBranch', () {
    test('matches the branch flattened whole', () {
      expect(worktreeEchoesBranch('feat-rail-row', 'feat/rail-row'), isTrue);
    });

    test("matches the branch's last segment", () {
      // What `git worktree add worktrees/<name> -b <type>/<name>` produces.
      expect(worktreeEchoesBranch('rail-row', 'feat/rail-row'), isTrue);
    });

    test('matches an exact branch name', () {
      expect(worktreeEchoesBranch('main', 'main'), isTrue);
    });

    test('does not match a genuinely different worktree name', () {
      expect(worktreeEchoesBranch('scratch', 'feat/rail-row'), isFalse);
    });

    test('does not match when there is no branch', () {
      expect(worktreeEchoesBranch('rail-row', null), isFalse);
      expect(worktreeEchoesBranch('rail-row', '   '), isFalse);
    });
  });

  group('indistinguishableRailRows', () {
    test('flags rows sharing a title and repo', () {
      final sessions = [
        _session(branch: 'feat/x', repoRoot: '/dev/triage'),
        _session(branch: 'feat/x', repoRoot: '/dev/triage'),
        _session(branch: 'feat/y', repoRoot: '/dev/triage'),
      ];
      expect(indistinguishableRailRows(sessions), {0, 1});
    });

    test('does not flag the same branch in different repos', () {
      final sessions = [
        _session(branch: 'main', repoRoot: '/dev/triage'),
        _session(branch: 'main', repoRoot: '/dev/other'),
      ];
      expect(indistinguishableRailRows(sessions), isEmpty);
    });

    test('flags context-less rows that render the same title', () {
      // Two sessions with no git context and the same stable title are just as
      // indistinguishable as two on one branch.
      final sessions = [_session(), _session()];
      expect(indistinguishableRailRows(sessions), {0, 1});
    });

    test('is empty for a single session', () {
      expect(indistinguishableRailRows([_session()]), isEmpty);
    });
  });

  group('formatRelativeActivity', () {
    final now = DateTime(2026, 7, 21, 12, 0);

    test('is null without a stamp — the client has no history to backfill', () {
      expect(formatRelativeActivity(null, now), isNull);
    });

    test('reads "now" under a minute', () {
      expect(
        formatRelativeActivity(now.subtract(const Duration(seconds: 59)), now),
        'now',
      );
    });

    test('steps to minutes, hours, then days at each boundary', () {
      expect(
        formatRelativeActivity(now.subtract(const Duration(minutes: 1)), now),
        '1m',
      );
      expect(
        formatRelativeActivity(now.subtract(const Duration(minutes: 59)), now),
        '59m',
      );
      expect(
        formatRelativeActivity(now.subtract(const Duration(hours: 1)), now),
        '1h',
      );
      expect(
        formatRelativeActivity(now.subtract(const Duration(hours: 23)), now),
        '23h',
      );
      expect(
        formatRelativeActivity(now.subtract(const Duration(days: 1)), now),
        '1d',
      );
    });

    test('treats a future stamp as clock skew, not time travel', () {
      expect(
        formatRelativeActivity(now.add(const Duration(minutes: 5)), now),
        'now',
      );
    });
  });

  group('SessionListTile', () {
    Widget host(Widget child) => MaterialApp(
      home: Scaffold(
        body: Align(
          alignment: Alignment.topLeft,
          child: SizedBox(width: 320, child: child),
        ),
      ),
    );

    testWidgets('same-repo sessions differ on their leading line', (
      tester,
    ) async {
      final a = _session(
        branch: 'feat/one',
        repoRoot: '/dev/triage',
        worktreeRoot: '/dev/triage/worktrees/one',
      );
      final b = _session(
        branch: 'feat/two',
        repoRoot: '/dev/triage',
        worktreeRoot: '/dev/triage/worktrees/two',
      );

      await tester.pumpWidget(
        host(
          Column(
            children: [
              SessionListTile(
                title: a.railTitle,
                subtitle: a.status,
                statusColor: a.statusColor,
                icon: a.icon,
                branch: a.branch,
                repoName: a.repoName,
                worktreeName: a.worktreeName,
                onTap: () {},
              ),
              SessionListTile(
                title: b.railTitle,
                subtitle: b.status,
                statusColor: b.statusColor,
                icon: b.icon,
                branch: b.branch,
                repoName: b.repoName,
                worktreeName: b.worktreeName,
                onTap: () {},
              ),
            ],
          ),
        ),
      );
      await tester.pump();

      expect(find.text('feat/one'), findsOneWidget);
      expect(find.text('feat/two'), findsOneWidget);
      // The shared repo appears as context on each row, never as the lead.
      expect(find.text('triage'), findsNWidgets(2));
    });

    testWidgets('agent badge shows kind and short conversation id', (
      tester,
    ) async {
      await tester.pumpWidget(
        host(
          SessionListTile(
            title: 'session',
            subtitle: 'attached',
            statusColor: const Color(0xff7fd1c7),
            icon: Icons.terminal,
            agent: const {'kind': 'claude', 'conversation_id': 'abc12345ef'},
            onTap: () {},
          ),
        ),
      );
      await tester.pump();

      expect(find.text('claude abc12345'), findsOneWidget);
    });

    testWidgets('kind-only agent badge marks most-recent fallback', (
      tester,
    ) async {
      await tester.pumpWidget(
        host(
          SessionListTile(
            title: 'session',
            subtitle: 'attached',
            statusColor: const Color(0xff7fd1c7),
            icon: Icons.terminal,
            agent: const {'kind': 'muse'},
            onTap: () {},
          ),
        ),
      );
      await tester.pump();

      expect(find.text('muse (recent)'), findsOneWidget);
    });

    testWidgets('agent badge shows codex kind and short conversation id', (
      tester,
    ) async {
      await tester.pumpWidget(
        host(
          SessionListTile(
            title: 'session',
            subtitle: 'attached',
            statusColor: const Color(0xff7fd1c7),
            icon: Icons.terminal,
            agent: const {'kind': 'codex', 'conversation_id': 'abc12345ef'},
            onTap: () {},
          ),
        ),
      );
      await tester.pump();

      expect(find.text('codex abc12345'), findsOneWidget);
    });

    testWidgets('agent badge shortens antigravity to the TUI name', (
      tester,
    ) async {
      await tester.pumpWidget(
        host(
          SessionListTile(
            title: 'session',
            subtitle: 'attached',
            statusColor: const Color(0xff7fd1c7),
            icon: Icons.terminal,
            agent: const {
              'kind': 'antigravity',
              'conversation_id': 'abc12345ef',
            },
            onTap: () {},
          ),
        ),
      );
      await tester.pump();

      expect(find.text('agy abc12345'), findsOneWidget);
    });

    testWidgets('agent badge shows grok kind and short conversation id', (
      tester,
    ) async {
      await tester.pumpWidget(
        host(
          SessionListTile(
            title: 'session',
            subtitle: 'attached',
            statusColor: const Color(0xff7fd1c7),
            icon: Icons.terminal,
            agent: const {'kind': 'grok', 'conversation_id': 'abc12345ef'},
            onTap: () {},
          ),
        ),
      );
      await tester.pump();

      expect(find.text('grok abc12345'), findsOneWidget);
    });

    testWidgets(
      'hover glance card shows agent badge and transcript path when present',
      (tester) async {
        await tester.pumpWidget(
          host(
            SessionListTile(
              title: 'session',
              subtitle: 'attached',
              statusColor: const Color(0xff7fd1c7),
              icon: Icons.terminal,
              agent: const {
                'kind': 'grok',
                'conversation_id': 'abc12345ef',
                'transcript_path': '/tmp/grok/transcript.jsonl',
              },
              onTap: () {},
            ),
          ),
        );
        await tester.pump();
        expect(find.text('/tmp/grok/transcript.jsonl'), findsNothing);

        final gesture = await tester.createGesture(
          kind: PointerDeviceKind.mouse,
        );
        addTearDown(gesture.removePointer);
        await gesture.addPointer(location: Offset.zero);
        await gesture.moveTo(tester.getCenter(find.byType(SessionListTile)));
        await tester.pump();

        expect(find.text('grok abc12345'), findsNWidgets(2));
        expect(find.text('/tmp/grok/transcript.jsonl'), findsOneWidget);
      },
    );

    testWidgets('empty conversation id reads as most-recent fallback', (
      tester,
    ) async {
      await tester.pumpWidget(
        host(
          SessionListTile(
            title: 'session',
            subtitle: 'attached',
            statusColor: const Color(0xff7fd1c7),
            icon: Icons.terminal,
            agent: const {'kind': 'claude', 'conversation_id': ''},
            onTap: () {},
          ),
        ),
      );
      await tester.pump();

      expect(find.text('claude (recent)'), findsOneWidget);
    });

    testWidgets('agent badge truncates by character, not UTF-16 unit', (
      tester,
    ) async {
      // Ten astral-plane chars: rune truncation keeps eight, while a
      // UTF-16 substring(0, 8) would keep only four.
      const id = '😀😀😀😀😀😀😀😀😀😀';
      await tester.pumpWidget(
        host(
          SessionListTile(
            title: 'session',
            subtitle: 'attached',
            statusColor: const Color(0xff7fd1c7),
            icon: Icons.terminal,
            agent: const {'kind': 'claude', 'conversation_id': id},
            onTap: () {},
          ),
        ),
      );
      await tester.pump();

      expect(find.text('claude 😀😀😀😀😀😀😀😀'), findsOneWidget);
    });

    testWidgets('the meta line never repeats the title', (tester) async {
      await tester.pumpWidget(
        host(
          SessionListTile(
            title: 'feat/rail-row',
            subtitle: 'attached',
            statusColor: const Color(0xff7fd1c7),
            icon: Icons.terminal,
            branch: 'feat/rail-row',
            repoName: 'triage',
            // Echoes the branch's last segment, so it is not repeated.
            worktreeName: 'rail-row',
            onTap: () {},
          ),
        ),
      );
      await tester.pump();

      expect(find.text('feat/rail-row'), findsOneWidget);
      expect(find.text('triage'), findsOneWidget);
      expect(find.text('rail-row'), findsNothing);
    });

    testWidgets('a distinct worktree name still earns its place', (
      tester,
    ) async {
      await tester.pumpWidget(
        host(
          SessionListTile(
            title: 'feat/rail-row',
            subtitle: 'attached',
            statusColor: const Color(0xff7fd1c7),
            icon: Icons.terminal,
            branch: 'feat/rail-row',
            repoName: 'triage',
            worktreeName: 'scratch',
            onTap: () {},
          ),
        ),
      );
      await tester.pump();

      expect(find.text('triage  ·  scratch'), findsOneWidget);
    });

    testWidgets('indistinguishable rows give the snippet a second line', (
      tester,
    ) async {
      const snippet =
          'fixing the handover adoption timeout in the daemon restart path';

      Future<int> maxLinesFor({required bool indistinguishable}) async {
        await tester.pumpWidget(
          host(
            SessionListTile(
              title: 'feat/x',
              subtitle: 'attached',
              statusColor: const Color(0xff7fd1c7),
              icon: Icons.terminal,
              branch: 'feat/x',
              repoName: 'triage',
              snippet: snippet,
              indistinguishable: indistinguishable,
              onTap: () {},
            ),
          ),
        );
        await tester.pump();
        return tester.widget<Text>(find.text(snippet)).maxLines!;
      }

      expect(await maxLinesFor(indistinguishable: false), 1);
      expect(await maxLinesFor(indistinguishable: true), 2);
    });

    testWidgets('renders a relative activity stamp, and nothing without one', (
      tester,
    ) async {
      await tester.pumpWidget(
        host(
          SessionListTile(
            title: 'feat/x',
            subtitle: 'attached',
            statusColor: const Color(0xff7fd1c7),
            icon: Icons.terminal,
            repoName: 'triage',
            activityAt: DateTime.now().subtract(const Duration(minutes: 4)),
            onTap: () {},
          ),
        ),
      );
      await tester.pump();
      expect(find.text('4m'), findsOneWidget);

      await tester.pumpWidget(
        host(
          SessionListTile(
            title: 'feat/x',
            subtitle: 'attached',
            statusColor: const Color(0xff7fd1c7),
            icon: Icons.terminal,
            repoName: 'triage',
            onTap: () {},
          ),
        ),
      );
      await tester.pump();
      // Not just the absence of '4m': a regression that invents a stamp for a
      // null activityAt would render some other label, and blank is the rule.
      expect(find.textContaining(RegExp(r'^(now|\d+[mhd])$')), findsNothing);
    });
  });

  group('the split between rail and header', () {
    Widget host(Widget child) => MaterialApp(
      home: Scaffold(
        body: Align(
          alignment: Alignment.topLeft,
          child: SizedBox(width: 420, height: 600, child: child),
        ),
      ),
    );

    testWidgets('the workspace header still leads with the repo', (
      tester,
    ) async {
      // Regression guard on the deliberate split: the header is the sole
      // statement of where you are and has no sibling to disambiguate against,
      // so it keeps displayTitle. Pointing it at railTitle would drop the repo.
      final session = _session(
        branch: 'feat/x',
        repoRoot: '/src/triage',
        worktreeRoot: '/src/triage',
      );
      // The two must actually differ, or the guard proves nothing.
      expect(session.displayTitle, isNot(session.railTitle));

      await tester.pumpWidget(
        host(WorkspaceHeader(session: session, connected: true)),
      );
      await tester.pump();

      // Not asserting railTitle's absence: the header also shows the branch in
      // its own right, so only the title line is the guard here.
      expect(find.text(session.displayTitle), findsOneWidget);
    });

    testWidgets(
      'workspace header adapts responsively on narrow mobile viewport',
      (tester) async {
        final session = _session(
          branch: 'feat/mobile-viewport',
          repoRoot: '/src/triage',
          worktreeRoot: '/src/triage',
        );

        await tester.pumpWidget(
          MaterialApp(
            home: Scaffold(
              body: SizedBox(
                width: 360,
                child: WorkspaceHeader(
                  session: session,
                  connected: true,
                  onOpenRail: () {},
                  onToggleJudge: () {},
                  onRefit: () {},
                  onClose: () {},
                ),
              ),
            ),
          ),
        );
        await tester.pump();

        expect(find.text(session.displayTitle), findsOneWidget);
        // Status text is hidden on narrow viewports to preserve space for title.
        expect(find.text(session.status), findsNothing);
        // Status dot icon remains present with tooltip.
        expect(find.byType(Tooltip), findsWidgets);
      },
    );

    testWidgets(
      'workspace header renders status text on wide desktop viewport',
      (tester) async {
        final session = _session(
          branch: 'feat/desktop-viewport',
          repoRoot: '/src/triage',
          worktreeRoot: '/src/triage',
        );

        await tester.pumpWidget(
          MaterialApp(
            home: Scaffold(
              body: SizedBox(
                width: 800,
                child: WorkspaceHeader(
                  session: session,
                  connected: true,
                  onOpenRail: () {},
                  onToggleJudge: () {},
                  onRefit: () {},
                  onClose: () {},
                ),
              ),
            ),
          ),
        );
        await tester.pump();

        expect(find.text(session.displayTitle), findsOneWidget);
        expect(find.text(session.status), findsOneWidget);
      },
    );

    testWidgets('the tile announces the repo-first name to a screen reader', (
      tester,
    ) async {
      // The visible title is a bare branch and there is no meta line for a
      // screen reader to fall back on, so the label carries the full name.
      // Nothing visual catches this if it regresses to widget.title.
      final handle = tester.ensureSemantics();
      await tester.pumpWidget(
        host(
          SessionListTile(
            title: 'feat/x',
            glanceTitle: 'triage · feat/x',
            subtitle: 'attached',
            statusColor: const Color(0xff7fd1c7),
            icon: Icons.terminal,
            branch: 'feat/x',
            repoName: 'triage',
            onTap: () {},
          ),
        ),
      );
      await tester.pump();

      // The tile's label merges with its descendants, so match the
      // repo-first name within it rather than as the whole string.
      expect(find.bySemanticsLabel(RegExp(r'triage · feat/x')), findsOneWidget);
      handle.dispose();
    });

    testWidgets(
      'a repo session with an empty meta line is not shown as pathless',
      (tester) async {
        // railTitle falls back to the repo for a detached HEAD in a main
        // checkout, which leaves _gitMeta with nothing left to say, so the whole
        // meta row is skipped. What must not happen is the tile claiming the
        // session has no git context: the folder icon and the absolute cwd are
        // that signal, and both belong to sessions outside a repo.
        await tester.pumpWidget(
          host(
            SessionListTile(
              title: 'triage',
              subtitle: 'attached',
              statusColor: const Color(0xff7fd1c7),
              icon: Icons.terminal,
              repoName: 'triage',
              cwd: '/src/triage',
              onTap: () {},
            ),
          ),
        );
        await tester.pump();

        expect(find.byIcon(Icons.folder_outlined), findsNothing);
        expect(find.text('/src/triage'), findsNothing);
        // ...and the row it does render is the title, not a degraded fallback.
        expect(find.text('triage'), findsOneWidget);
      },
    );
  });

  group('SessionRail search', () {
    Widget host(Widget child) => MaterialApp(
      home: Scaffold(
        body: Align(
          alignment: Alignment.topLeft,
          child: SizedBox(width: 320, height: 800, child: child),
        ),
      ),
    );

    testWidgets('filters sessions by repo, cwd, worktree, summary, and title', (
      tester,
    ) async {
      final s0 = _session(
        title: 'triage / s0',
        branch: 'main',
        repoRoot: '/src/triage',
        worktreeRoot: '/src/triage',
      )..snippet = 'compiling core';

      final s1 = _session(
        title: 'triage / s1',
        branch: 'feat/widget',
        repoRoot: '/src/frontend',
        worktreeRoot: '/src/frontend/worktrees/wt-search',
      )..snippet = 'flutter test passing';

      final s2 = _session(title: 'triage / s2', cwd: '/var/log/syslog')
        ..snippet = 'analyzing server logs';

      final sessions = [s0, s1, s2];
      final groups = [
        SessionGroup(
          repoRoot: '/src/triage',
          sessionIds: ['s0'],
          lastInteractionMs: 100,
          lastOutputMs: 0,
        ),
        SessionGroup(
          repoRoot: '/src/frontend',
          sessionIds: ['s1'],
          lastInteractionMs: 200,
          lastOutputMs: 0,
        ),
        const SessionGroup(
          repoRoot: null,
          sessionIds: ['s2'],
          lastInteractionMs: 50,
          lastOutputMs: 0,
        ),
      ];

      int? selectedIndex;

      await tester.pumpWidget(
        host(
          SessionRail(
            sessions: sessions,
            sessionGroups: groups,
            pins: SessionPins.none,
            onResetOrder: () {},
            sortMode: SessionRailSortMode.byRepo,
            onToggleSortMode: () {},
            onUnpinGroup: (_) {},
            onUnpinSession: (_) {},
            selectedIndex: 0,
            onSelectSession: (index) => selectedIndex = index,
            onReorderSession: (items, oldIdx, newIdx) {},
            railListKey: GlobalKey<ReorderableListState>(),
            onRailDragStart: (group, offset) {},
            onRailDragEnd: () {},
            draggingGroupKey: null,
            onCreateSession: (_) {},
            selectedShell: NewSessionShell.defaultPosix,
            shellOptions: const [NewSessionShell.defaultPosix],
            showShellMenu: false,
            connectionStatus: 'connected',
            connectionStatusColor: const Color(0xff7fd1c7),
            connected: true,
            onOpenSettings: () {},
            isCollapsed: false,
            onToggleCollapse: () {},
          ),
        ),
      );
      await tester.pump();

      // All 3 sessions initially visible; search field is hidden until search button is pressed
      expect(find.widgetWithText(SessionListTile, 'main'), findsOneWidget);
      expect(
        find.widgetWithText(SessionListTile, 'feat/widget'),
        findsOneWidget,
      );
      expect(find.widgetWithText(SessionListTile, 'syslog'), findsOneWidget);
      expect(find.byType(TextField), findsNothing);

      // Tap search button next to gear icon to open search field
      final searchButton = find.byTooltip('Search sessions');
      expect(searchButton, findsOneWidget);
      await tester.tap(searchButton);
      await tester.pump();

      final searchField = find.byType(TextField);
      expect(searchField, findsOneWidget);

      // 1. Search by repo name ("frontend")
      await tester.enterText(searchField, 'frontend');
      await tester.pump();
      expect(
        find.widgetWithText(SessionListTile, 'feat/widget'),
        findsOneWidget,
      );
      expect(find.widgetWithText(SessionListTile, 'main'), findsNothing);
      expect(find.widgetWithText(SessionListTile, 'syslog'), findsNothing);

      // Tap filtered result and verify original index (1) is selected
      await tester.tap(find.widgetWithText(SessionListTile, 'feat/widget'));
      expect(selectedIndex, 1);

      // 2. Search by worktree name ("wt-search")
      await tester.enterText(searchField, 'wt-search');
      await tester.pump();
      expect(
        find.widgetWithText(SessionListTile, 'feat/widget'),
        findsOneWidget,
      );
      expect(find.widgetWithText(SessionListTile, 'main'), findsNothing);

      // 3. Search by cwd ("syslog")
      await tester.enterText(searchField, 'syslog');
      await tester.pump();
      expect(find.widgetWithText(SessionListTile, 'syslog'), findsOneWidget);
      expect(find.widgetWithText(SessionListTile, 'feat/widget'), findsNothing);

      // 4. Search by summary snippet ("compiling core")
      await tester.enterText(searchField, 'compiling core');
      await tester.pump();
      expect(find.widgetWithText(SessionListTile, 'main'), findsOneWidget);
      expect(find.widgetWithText(SessionListTile, 'syslog'), findsNothing);

      // 5. Non-matching query
      await tester.enterText(searchField, 'nonexistent query 12345');
      await tester.pump();
      expect(find.text('No matching sessions'), findsOneWidget);
      expect(find.byType(SessionListTile), findsNothing);

      // 6. Close / Clear search
      final closeButton = find.byTooltip('Close search');
      expect(closeButton, findsOneWidget);
      await tester.tap(closeButton);
      await tester.pump();

      expect(find.byType(TextField), findsNothing);
      expect(find.widgetWithText(SessionListTile, 'main'), findsOneWidget);
      expect(
        find.widgetWithText(SessionListTile, 'feat/widget'),
        findsOneWidget,
      );
      expect(find.widgetWithText(SessionListTile, 'syslog'), findsOneWidget);

      // 7. Open search, type query, and press Escape to close
      await tester.tap(searchButton);
      await tester.pump();
      expect(find.byType(TextField), findsOneWidget);
      await tester.enterText(find.byType(TextField), 'frontend');
      await tester.pump();
      expect(find.widgetWithText(SessionListTile, 'main'), findsNothing);

      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      await tester.pump();
      expect(find.byType(TextField), findsNothing);
      expect(find.widgetWithText(SessionListTile, 'main'), findsOneWidget);
      expect(
        find.widgetWithText(SessionListTile, 'feat/widget'),
        findsOneWidget,
      );

      // 8. Open search, type query, and verify collapsing the sidebar resets search
      await tester.tap(searchButton);
      await tester.pump();
      expect(find.byType(TextField), findsOneWidget);
      await tester.enterText(find.byType(TextField), 'frontend');
      await tester.pump();
      expect(find.widgetWithText(SessionListTile, 'main'), findsNothing);

      // Re-pump with isCollapsed = true
      await tester.pumpWidget(
        host(
          SessionRail(
            sessions: sessions,
            sessionGroups: groups,
            pins: SessionPins.none,
            onResetOrder: () {},
            sortMode: SessionRailSortMode.byRepo,
            onToggleSortMode: () {},
            onUnpinGroup: (_) {},
            onUnpinSession: (_) {},
            selectedIndex: 0,
            onSelectSession: (index) => selectedIndex = index,
            onReorderSession: (items, oldIdx, newIdx) {},
            railListKey: GlobalKey<ReorderableListState>(),
            onRailDragStart: (group, offset) {},
            onRailDragEnd: () {},
            draggingGroupKey: null,
            onCreateSession: (_) {},
            selectedShell: NewSessionShell.defaultPosix,
            shellOptions: const [NewSessionShell.defaultPosix],
            showShellMenu: false,
            connectionStatus: 'connected',
            connectionStatusColor: const Color(0xff7fd1c7),
            connected: true,
            onOpenSettings: () {},
            isCollapsed: true,
            onToggleCollapse: () {},
          ),
        ),
      );
      await tester.pump();

      // Re-expand sidebar: search should be closed and all sessions visible
      await tester.pumpWidget(
        host(
          SessionRail(
            sessions: sessions,
            sessionGroups: groups,
            pins: SessionPins.none,
            onResetOrder: () {},
            sortMode: SessionRailSortMode.byRepo,
            onToggleSortMode: () {},
            onUnpinGroup: (_) {},
            onUnpinSession: (_) {},
            selectedIndex: 0,
            onSelectSession: (index) => selectedIndex = index,
            onReorderSession: (items, oldIdx, newIdx) {},
            railListKey: GlobalKey<ReorderableListState>(),
            onRailDragStart: (group, offset) {},
            onRailDragEnd: () {},
            draggingGroupKey: null,
            onCreateSession: (_) {},
            selectedShell: NewSessionShell.defaultPosix,
            shellOptions: const [NewSessionShell.defaultPosix],
            showShellMenu: false,
            connectionStatus: 'connected',
            connectionStatusColor: const Color(0xff7fd1c7),
            connected: true,
            onOpenSettings: () {},
            isCollapsed: false,
            onToggleCollapse: () {},
          ),
        ),
      );
      await tester.pump();
      expect(find.byType(TextField), findsNothing);
      expect(find.widgetWithText(SessionListTile, 'main'), findsOneWidget);
      expect(
        find.widgetWithText(SessionListTile, 'feat/widget'),
        findsOneWidget,
      );
      expect(find.widgetWithText(SessionListTile, 'syslog'), findsOneWidget);
    });
  });

  group('customLabel', () {
    test(
      'outranks branch, worktree, repo and cwd in railTitle and displayTitle',
      () {
        final session = _session(
          customLabel: 'Primary Web Worker',
          branch: 'feat/rail-identity',
          repoRoot: '/Users/me/dev/triage',
          worktreeRoot: '/Users/me/dev/triage/worktrees/rail-identity',
          cwd: '/Users/me/dev/triage',
        );
        expect(session.railTitle, 'Primary Web Worker');
        expect(session.displayTitle, 'Primary Web Worker');
        expect(session.glanceTitleAt(DateTime.now()), 'Primary Web Worker');
      },
    );

    test('whitespace-only customLabel is treated as absent', () {
      final session = _session(
        customLabel: '   ',
        branch: 'feat/rail-identity',
        repoRoot: '/Users/me/dev/triage',
      );
      expect(session.railTitle, 'feat/rail-identity');
      expect(session.displayTitle, 'triage · feat/rail-identity');
    });

    test('matchesSearch matches on customLabel', () {
      final session = _session(
        customLabel: 'Worker Pool Alpha',
        branch: 'main',
        repoRoot: '/Users/me/dev/triage',
      );
      expect(session.matchesSearch('worker', DateTime.now(), true), isTrue);
      expect(session.matchesSearch('POOL'), isTrue);
      expect(session.matchesSearch('alpha', DateTime.now(), true), isTrue);
      expect(session.matchesSearch('beta'), isFalse);
    });

    testWidgets('session rail search finds sessions by their customLabel', (
      tester,
    ) async {
      tester.view.physicalSize = const Size(1200, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final session1 = _session(
        title: 'session-1',
        customLabel: 'Frontend Dev Server',
        branch: 'main',
        repoRoot: '/Users/me/dev/frontend',
      );
      final session2 = _session(
        title: 'session-2',
        customLabel: 'Database Migration',
        branch: 'feat/migration',
        repoRoot: '/Users/me/dev/backend',
      );
      final sessions = [session1, session2];
      const groups = [
        SessionGroup(
          repoRoot: '/Users/me/dev/frontend',
          sessionIds: ['session-1'],
          lastInteractionMs: 100,
          lastOutputMs: 0,
        ),
        SessionGroup(
          repoRoot: '/Users/me/dev/backend',
          sessionIds: ['session-2'],
          lastInteractionMs: 50,
          lastOutputMs: 0,
        ),
      ];

      await tester.pumpWidget(
        MaterialApp(
          home: Scaffold(
            body: SessionRail(
              sessions: sessions,
              sessionGroups: groups,
              pins: SessionPins.none,
              onResetOrder: () {},
              sortMode: SessionRailSortMode.byRepo,
              onToggleSortMode: () {},
              onUnpinGroup: (_) {},
              onUnpinSession: (_) {},
              selectedIndex: 0,
              onSelectSession: (_) {},
              onReorderSession: (_, _, _) {},
              railListKey: GlobalKey<ReorderableListState>(),
              onRailDragStart: (_, _) {},
              onRailDragEnd: () {},
              draggingGroupKey: null,
              onCreateSession: (_) {},
              selectedShell: NewSessionShell.defaultPosix,
              shellOptions: const [NewSessionShell.defaultPosix],
              showShellMenu: false,
              connectionStatus: 'connected',
              connectionStatusColor: const Color(0xff7fd1c7),
              connected: true,
              onOpenSettings: () {},
              isCollapsed: false,
              onToggleCollapse: () {},
            ),
          ),
        ),
      );
      await tester.pump();

      expect(
        find.widgetWithText(SessionListTile, 'Frontend Dev Server'),
        findsOneWidget,
      );
      expect(
        find.widgetWithText(SessionListTile, 'Database Migration'),
        findsOneWidget,
      );

      final searchButton = find.byTooltip('Search sessions');
      await tester.tap(searchButton);
      await tester.pump();

      await tester.enterText(find.byType(TextField), 'Migration');
      await tester.pump();

      expect(
        find.widgetWithText(SessionListTile, 'Database Migration'),
        findsOneWidget,
      );
      expect(
        find.widgetWithText(SessionListTile, 'Frontend Dev Server'),
        findsNothing,
      );
    });
  });
}
