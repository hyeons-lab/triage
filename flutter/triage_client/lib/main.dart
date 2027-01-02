import 'dart:async';
import 'dart:collection';
import 'dart:convert';
import 'dart:math';

import 'package:flutter/foundation.dart'
    show
        TargetPlatform,
        defaultTargetPlatform,
        kIsWeb,
        listEquals,
        mapEquals,
        visibleForTesting;
import 'package:material_ui/material_ui.dart';
import 'package:flutter/services.dart';
import 'package:shared_preferences/shared_preferences.dart';
import 'package:triage_client/daemon_disk_stats.dart';
import 'package:triage_client/daemon_host_stats.dart';
import 'package:triage_client/services/triage_websocket_client.dart';
import 'package:triage_client/models/agent_activity.dart';
import 'package:triage_client/models/chat_models.dart';
import 'package:triage_client/models/terminal_models.dart';
import 'package:triage_client/models/daemon_server.dart';
import 'package:triage_client/state/agent_activity_store.dart';
import 'package:triage_client/widgets/chat_workspace.dart';
import 'package:triage_client/widgets/terminal_pane.dart';
import 'package:triage_client/services/generation_claims.dart';
import 'package:triage_client/services/server_store.dart';
import 'package:triage_client/services/storage.dart';
import 'package:triage_client/session_grouping.dart';
import 'package:triage_client/session_rail_layout.dart';
import 'package:triage_client/terminal/debug_log.dart';
import 'package:triage_client/terminal/emulator_query_response.dart';
import 'package:triage_client/terminal/size_drift.dart';
import 'package:triage_client/terminal/terminal_cell_buffer.dart';
import 'package:triage_client/terminal/terminal_cell_protocol.dart';
// Process-env access (home dir, marquee gating) behind a conditional import so
// the web client (which has no `dart:io`) compiles against web stubs.
import 'package:triage_client/platform_env_io.dart'
    if (dart.library.js_util) 'package:triage_client/platform_env_web.dart';

// Retain icons for Flutter's font tree-shaker in release web builds.
const List<IconData> _kRequiredIcons = <IconData>[
  Icons.auto_awesome,
  Icons.person_outline,
  Icons.dns_outlined,
  Icons.tune,
  Icons.content_copy,
  Icons.check,
  Icons.info_outline,
  Icons.shield_outlined,
  Icons.radio_button_checked,
  Icons.radio_button_unchecked,
  Icons.edit_outlined,
  Icons.delete_outline,
  Icons.add,
  Icons.settings,
  Icons.terminal,
  Icons.close,
  Icons.bolt,
  Icons.lock_outline,
  Icons.integration_instructions_outlined,
  Icons.warning_amber_rounded,
  Icons.check_circle_outline,
  Icons.label_outline,
  Icons.label_off_outlined,
];

void main() async {
  assert(_kRequiredIcons.isNotEmpty);
  WidgetsFlutterBinding.ensureInitialized();
  // Restore the persisted client id / per-server pairing tokens from secure
  // storage before the first frame so the app can reconnect without re-pairing
  // on each launch. Must precede loadServers, whose migration reads the legacy
  // token from the same cache.
  await loadCredentials();
  // Restore the known daemons so we auto-connect to the selected one (or, on
  // first run, show the connection screen).
  final servers = await loadServers();
  runApp(TriageClientApp(initialServers: servers));
}

const int _defaultDaemonPort = 7777;

/// Parses a user-entered daemon address into a WebSocket [Uri], or null if it
/// can't be normalized. Accepts a bare host/IP (`host` → `ws://host:7777/ws`),
/// `host:port`, a bracketed IPv6 literal (`[::1]:7777`), or a full
/// `ws://`/`wss://`/`http://`/`https://` URL (http→ws, https→wss; path defaults
/// to `/ws`, port to 7777).
@visibleForTesting
Uri? parseDaemonAddress(String input) {
  final raw = input.trim();
  if (raw.isEmpty) return null;
  // A stray inner space (autocorrect, fat-finger) percent-encodes into an
  // unresolvable host and the retry loop spins silently instead of
  // connecting. No valid host, literal, or URL carries whitespace.
  if (raw.contains(RegExp(r'\s'))) return null;

  final hasScheme = RegExp(r'^[a-zA-Z][a-zA-Z0-9+.-]*://').hasMatch(raw);
  if (hasScheme) {
    final parsed = Uri.tryParse(raw);
    if (parsed == null || parsed.host.isEmpty) return null;
    final scheme = switch (parsed.scheme.toLowerCase()) {
      'ws' || 'http' => 'ws',
      'wss' || 'https' => 'wss',
      _ => null,
    };
    if (scheme == null) return null;
    final port = parsed.hasPort ? parsed.port : _defaultDaemonPort;
    final path = (parsed.path.isEmpty || parsed.path == '/')
        ? '/ws'
        : parsed.path;
    return Uri(
      scheme: scheme,
      host: parsed.host,
      port: port,
      path: path,
      query: parsed.hasQuery ? parsed.query : null,
      fragment: parsed.hasFragment ? parsed.fragment : null,
    );
  }

  String host;
  var port = _defaultDaemonPort;
  final bracketedV6 = RegExp(r'^\[([^\]]+)\](?::(\d+))?$').firstMatch(raw);
  if (bracketedV6 != null) {
    host = bracketedV6.group(1)!;
    final portStr = bracketedV6.group(2);
    if (portStr != null) {
      final p = int.tryParse(portStr);
      if (p == null || p < 1 || p > 65535) return null;
      port = p;
    }
  } else {
    final colons = ':'.allMatches(raw).length;
    if (colons == 1) {
      final idx = raw.indexOf(':');
      host = raw.substring(0, idx);
      final p = int.tryParse(raw.substring(idx + 1));
      if (p == null || p < 1 || p > 65535) return null;
      port = p;
    } else {
      // 0 colons → host/IPv4; 2+ colons → bare IPv6 literal (default port).
      host = raw;
    }
  }
  if (host.isEmpty) return null;
  return Uri(scheme: 'ws', host: host, port: port, path: '/ws');
}

/// The per-server storage key used when no server is configured. Only the
/// injected-client test path, which never goes through server configuration,
/// reaches it.
@visibleForTesting
const String unconfiguredServerId = 'default';

/// The web client is served *by* a daemon, so its daemon is implied by the page
/// origin rather than configured. Synthesizing a server entry for it keeps the
/// invariant that a live connection always has an active server, so token
/// keying, session order, and the switcher need no web special case.
///
/// The id is derived from the origin — unlike a user-added server, whose address
/// is editable and whose id must therefore stay stable across an edit. Here the
/// origin *is* the identity, and deriving it keeps two daemons that both serve a
/// web client from colliding on one token.
DaemonServer webOriginServer(Uri wsUri) {
  return DaemonServer(
    id: 'web-${wsUri.host}-${wsUri.port}',
    label: DaemonServer.defaultLabelFor(wsUri.toString()),
    address: wsUri.toString(),
  );
}

const double _sessionRailCollapsedWidth = 72;
const double _sessionRailExpandedWidth = 320;
const Duration _sessionRailAnimationDuration = Duration(milliseconds: 220);

/// Matches an octet as plain decimal digits only.
///
/// `int.tryParse` is too permissive to use on its own here: it accepts `0x7f`
/// (hex, no radix needed), a leading `+`/`-`, and surrounding whitespace, so
/// `0x7f.0.0.1` and `+127.0.0.1` would parse as loopback.
final RegExp _decimalOctet = RegExp(r'^[0-9]{1,3}$');

/// Whether `host` is a dotted-quad IPv4 address in `127.0.0.0/8`.
///
/// Parsed rather than prefix-matched: `127.example.com` and
/// `127.0.0.1.evil.com` are perfectly legal DNS names (only the final label is
/// barred from being all-numeric), and a `startsWith('127.')` test treats both
/// as loopback.
bool _isIpv4LoopbackLiteral(String host) {
  final parts = host.split('.');
  if (parts.length != 4) return false;
  for (final part in parts) {
    if (!_decimalOctet.hasMatch(part)) return false;
    if (int.parse(part) > 255) return false;
  }
  return int.parse(parts.first) == 127;
}

/// Hosts that mean "this machine" — every loopback spelling a browser, proxy,
/// or local tool is liable to produce.
///
/// Shared by the dev-server check and pairing-URL verification so the two can't
/// drift apart. Takes a bare host as `Uri.host` reports it, which strips the
/// brackets from an IPv6 literal (`http://[::1]/` → `::1`) but does not
/// normalize between IPv6 spellings.
bool _isLoopbackHost(String host) {
  final normalized = host.toLowerCase();
  return normalized == 'localhost' ||
      normalized == '::1' ||
      normalized == '0:0:0:0:0:0:0:1' ||
      normalized == '::ffff:127.0.0.1' ||
      _isIpv4LoopbackLiteral(normalized);
}

/// The websocket target implied by the page that served the web client.
///
/// The web client is served *by* a daemon, so the page origin is normally the
/// daemon — including when a reverse proxy fronts it on 443, where the origin
/// is the only way to find the daemon at all. Deriving scheme from the origin
/// also keeps an `https` page on `wss`, which a browser requires (a `ws://`
/// target from an `https://` page is blocked as mixed content).
///
/// The exception is the Flutter dev server: `flutter run -d chrome` serves the
/// app from loopback on its own port while the daemon listens separately on
/// [_defaultDaemonPort], so a loopback origin on any other port means "dev
/// server" and falls back to the local daemon. A non-loopback origin is always
/// treated as the daemon, whatever its port.
@visibleForTesting
Uri defaultWebSocketUriForBase(Uri base) {
  final isHttp = base.scheme == 'http' || base.scheme == 'https';
  final isDevServer =
      _isLoopbackHost(base.host) && base.port != _defaultDaemonPort;

  if (isHttp && base.host.isNotEmpty && !isDevServer) {
    return Uri(
      scheme: base.scheme == 'https' ? 'wss' : 'ws',
      host: base.host,
      port: base.port,
      path: '/ws',
    );
  }

  return Uri.parse('ws://127.0.0.1:$_defaultDaemonPort/ws');
}

class TriageClientApp extends StatelessWidget {
  const TriageClientApp({
    super.key,
    this.client,
    this.initialServers = ServerConfig.empty,
  });

  final TriageWebSocketClient? client;
  // The daemons this device knows about, restored at startup, and which one to
  // connect to. Empty on first run → the connection screen is shown instead of
  // auto-connecting.
  final ServerConfig initialServers;

  @override
  Widget build(BuildContext context) {
    final colorScheme = ColorScheme.fromSeed(
      seedColor: const Color(0xff2b6f6f),
      brightness: Brightness.dark,
    );
    // material_ui 1.14 has no app-wide variant. Expressive is the latest
    // Material style, and each component theme that understands it has to
    // opt in. Typography.material2025 is the matching type scale.
    const expressive = StyleVariant.material3Expressive;
    return MaterialApp(
      debugShowCheckedModeBanner: false,
      title: 'Triage',
      theme: ThemeData(
        colorScheme: colorScheme,
        typography: Typography.material2025(colorScheme: colorScheme),
        fontFamily: 'Segoe UI',
        scaffoldBackgroundColor: const Color(0xff101416),
        textButtonTheme: const TextButtonThemeData(variant: expressive),
        elevatedButtonTheme: const ElevatedButtonThemeData(variant: expressive),
        outlinedButtonTheme: const OutlinedButtonThemeData(variant: expressive),
        filledButtonTheme: const FilledButtonThemeData(variant: expressive),
        iconButtonTheme: const IconButtonThemeData(variant: expressive),
        floatingActionButtonTheme: const FloatingActionButtonThemeData(
          variant: expressive,
        ),
      ),
      home: TriageHome(client: client, initialServers: initialServers),
    );
  }
}

enum NewSessionShell {
  cmd('cmd.exe', 'Cmd'),
  bash('bash', 'Bash'),
  defaultPosix('/bin/sh', 'Default', ['-lc', 'exec "\${SHELL:-/bin/sh}"']);

  const NewSessionShell(this.command, this.label, [this.args = const []]);

  final String command;
  final String label;
  final List<String> args;
}

@visibleForTesting
List<NewSessionShell> newSessionShellMenuOrderForPlatform(
  TargetPlatform platform,
) {
  return platform == TargetPlatform.windows
      ? const [NewSessionShell.cmd, NewSessionShell.bash]
      : const [NewSessionShell.defaultPosix];
}

@visibleForTesting
bool showNewSessionShellMenuForPlatform(TargetPlatform platform) {
  return platform == TargetPlatform.windows;
}

@visibleForTesting
bool debugForceMobileLayoutForTest = false;

@visibleForTesting
bool debugForceMockModeForTest = false;

@visibleForTesting
Future<void>? debugInitialAttachFrameFutureForTest;

/// True on touch platforms — where the terminal takes IME input, so requesting
/// focus raises the soft keyboard and insets the viewport.
///
/// False under the widget tests: their default platform is android, but they
/// assert the desktop side-by-side layout.
bool isMobilePlatform() =>
    debugForceMobileLayoutForTest ||
    (!runningUnderFlutterTest() &&
        (defaultTargetPlatform == TargetPlatform.iOS ||
            defaultTargetPlatform == TargetPlatform.android ||
            isWebMobileBrowser()));

/// Whether a client in [state] should be asserting its terminal size on the
/// shared PTY.
///
/// Only [AppLifecycleState.resumed] counts. `inactive` in particular does not:
/// Flutter's web engine maps a window `blur` to it and only a tab-hide to
/// `hidden`, and a desktop window sitting behind another reports it too. Those
/// are exactly the moments the user is looking at a different device, which is
/// when this client should stop competing for the size.
bool foregroundForLifecycle(AppLifecycleState state) =>
    state == AppLifecycleState.resumed;

/// The shells to attempt, in order, when creating a session.
///
/// The daemon spawns the shell, but the menu order above is derived from
/// `defaultTargetPlatform` — the device the *client* runs on, which says
/// nothing about the machine running `triaged`. A phone or Mac driving a
/// Windows daemon would otherwise only ever ask for `/bin/sh`, which cannot
/// spawn there ("spawning PTY child"), and the new-session button would fail
/// every time with no menu to pick a working shell from.
///
/// Every shell is tried rather than one hard-coded partner so the chain stays
/// correct as variants are added, and the preferred one still goes first — on a
/// daemon that matches the client's platform the first attempt succeeds and
/// nothing else is tried.
@visibleForTesting
List<NewSessionShell> newSessionShellFallbackChain(NewSessionShell preferred) {
  return [
    preferred,
    for (final shell in NewSessionShell.values)
      if (shell != preferred) shell,
  ];
}

class SessionVm {
  SessionVm({
    required this.title,
    required this.status,
    required this.statusColor,
    required this.icon,
    required List<StyledRow> rows,
    this.sessionId,
    this.customLabel,
    this.branch,
    this.repoRoot,
    this.worktreeRoot,
    this.cwd,
    this.isRemote = false,
    this.isExited = false,
    this.loaded = false,
  }) : // The snapshot refresh reseeds rows in place (`..clear()..addAll()`),
       // so the field must stay mutable no matter what a caller passes:
       // a lazy placeholder seeds an immutable empty list.
       rows = List<StyledRow>.of(rows),
       terminalController = TerminalController() {
    terminalController.addClearListener(() {
      _terminal?.clear();
    });
    terminalController.addResizeListener((cols, rows) {
      terminal.resize(cols, rows);
    });
    if (!isRemote && this.rows.isNotEmpty) {
      seedLocalRows();
    }
    // Seed the inferred worktree from the constructor's own context so an attach
    // straight into a worktree is remembered from the first frame.
    _recordInferredWorktree();
    if (isExited) {
      markExited();
    }
  }

  final String title;

  /// True when the input listener has been bound to this session's controller,
  /// preventing duplicate registrations from sending duplicated keystrokes.
  bool inputListenerBound = false;

  /// True when this client currently holds the daemon's input lease for this session.
  bool hasInputLease = false;

  /// Optional user-assigned label that overrides the automatic workstream title.
  String? customLabel;
  // Git context for this session, from the snapshot context and refreshed live
  // via `session_context_updated` pushes. All null when the session isn't in a
  // git repo (or the host is too old to report context).
  String? branch;
  // Absolute git repository root and worktree root for this session.
  String? repoRoot;
  String? worktreeRoot;
  // Milliseconds since the Unix epoch of this session's most recent input, as
  // last reported by the daemon; 0 when unknown. Held here so the rail can
  // re-group after a drag without another round-trip: the grouping needs
  // per-session activity, and a `SessionGroup` only carries the group's max.
  //
  // Deliberately *not* refreshed from live output events: the rail re-sorts only
  // when something structural happens (see [_sessionGroups]), not continuously,
  // so that rows do not slide out from under the pointer while a background
  // build is producing output. The cost is that this is a snapshot of recency
  // rather than a live ranking.
  int lastInteractionMs = 0;
  // The session's most recent output stamp, backing the input-unknown ordering
  // tier (see [compareRecencyStamps]). Set and carried alongside
  // [lastInteractionMs]; 0 means unknown.
  int lastOutputMs = 0;
  // The last distinct linked worktree this session was seen driving, kept so the
  // rail can lead a root/`main` row with it (see [railTitleAt]). A `git -C
  // worktrees/x …` run from the primary checkout chdirs git into the worktree,
  // so the daemon reports that worktree only for the instant the command runs;
  // this remembers it across the gaps. `_inferredRepoRoot` pins it to the repo
  // it belonged to, so a session that moves to a *different* repo does not
  // inherit this one's workstream. `_inferredWorktreeAt` stamps the last
  // observation for the [stickyWorktreeTtl] expiry.
  String? _inferredRepoRoot;
  String? _inferredWorktreeRoot;
  String? _inferredBranch;
  DateTime? _inferredWorktreeAt;
  // Absolute current working directory, shown in the rail in place of the git
  // line when the session isn't inside a repo. Mutable so live context pushes
  // can update it without recreating the view-model.
  String? cwd;
  String status;
  Color statusColor;
  // Local-LLM one-line description of what the session is doing, shown in the
  // side rail. Null until the daemon generates one (or summarization is off).
  String? snippet;
  // Local-LLM longer-form summary for the hover popover / future search. Null
  // until the daemon generates one (or summarization is off).
  String? snippetDetail;
  // Foreground AI coding agent observed by the daemon (`kind`,
  // `conversation_id`, `transcript_path`, ...). Null for plain shells,
  // exited agents, and old hosts. Populated from snapshots of attached
  // sessions only; the rail list carries no agent data.
  Map<String, dynamic>? agent;
  // When a `session_snippet_updated` push last brought a non-empty snippet for
  // this session — the closest thing to "last did something" the client can
  // observe for a session it isn't attached to.
  //
  // Deliberately *not* seeded from the bulk snippet fetch on connect: that says
  // when we asked, not when the session moved. There is no activity history on
  // the wire to backfill from (`SessionSnapshot` carries `output_seq` and
  // `bytes_logged`, no timestamp), so a freshly connected row stays null until
  // it next moves, and the rail renders nothing rather than inventing a time.
  DateTime? snippetUpdatedAt;

  /// Explicit user override for tool-call auto-approval judging (null = inherit daemon default).
  bool? judgePolicyExplicit;

  /// Effective auto-approval judge policy (true = auto-approval enabled, false = manual approval).
  bool judgePolicyEffective = true;

  /// Parent session id when this session was spawned as a tracked worker.
  String? parentSessionId;

  /// Whether this worker stays alive after its parent exits.
  bool outliveParent = false;

  /// Whether the daemon or agent hook currently awaits user confirmation.
  bool pendingApproval = false;

  /// Short confirmation prompt or reason reported alongside [pendingApproval].
  String? pendingApprovalReason;

  void applySnapshotMeta(Map<String, dynamic>? snapshot) {
    if (snapshot == null) return;
    parentSessionId = snapshot['parent_session_id']?.toString();
    outliveParent = snapshot['outlive_parent'] as bool? ?? false;
    pendingApproval = snapshot['pending_approval'] as bool? ?? false;
    pendingApprovalReason = snapshot['pending_approval_reason']?.toString();
  }

  /// Whether DEC Mode 2004 (bracketed paste) is enabled by the active shell/application.
  bool bracketedPasteEnabled = false;

  void setBracketedPasteEnabled(bool enabled) {
    bracketedPasteEnabled = enabled;
    final t = _terminal;
    if (t != null) {
      try {
        t.setBracketedPasteMode(enabled);
      } catch (_) {}
    }
    TerminalPane.setBracketedPasteMode(title, enabled);
  }

  void applyJudgePolicy({required bool? explicit, required bool effective}) {
    judgePolicyExplicit = explicit;
    judgePolicyEffective = effective;
  }

  /// Apply a freshly observed git context, updating the live fields and, when the
  /// context names a distinct linked worktree, refreshing the inferred-worktree
  /// memory the rail falls back to for a root/`main` row. The funnel for the two
  /// *live* context sources — the connect-time seed and `session_context_updated`
  /// pushes — so both feed the inference; the attach snapshot instead seeds it
  /// straight from the constructor.
  ///
  /// The seed carries no cwd, so it passes `updateCwd: false` to avoid clobbering
  /// a cwd a live push already set. `now` overrides the observation stamp for
  /// tests.
  void applyContext({
    required String? repoRoot,
    required String? worktreeRoot,
    required String? branch,
    String? cwd,
    bool updateCwd = true,
    DateTime? now,
  }) {
    this.repoRoot = repoRoot;
    this.worktreeRoot = worktreeRoot;
    this.branch = branch;
    if (updateCwd) this.cwd = cwd;
    _recordInferredWorktree(now: now);
  }

  /// Remember the current context as the session's inferred workstream when it
  /// names a distinct linked worktree — the same distinctness test the rail uses
  /// via [worktreeName]. A context with no distinct worktree — a root/`main`
  /// observation — leaves the memory untouched rather than clearing it, which is
  /// what lets the label survive the quiet gaps between `git -C worktrees/x`
  /// commands. The repo is pinned too, so [railTitleAt] can refuse to lend this
  /// workstream to a different repo's checkout.
  void _recordInferredWorktree({DateTime? now}) {
    if (worktreeName == null) return;
    _inferredRepoRoot = repoRoot;
    _inferredWorktreeRoot = worktreeRoot;
    final trimmed = branch?.trim();
    _inferredBranch = (trimmed != null && trimmed.isNotEmpty) ? trimmed : null;
    _inferredWorktreeAt = now ?? DateTime.now();
  }

  /// Last path segment of [repoRoot], for compact display (e.g. "triage").
  String? get repoName => leafOf(repoRoot);

  /// Last path segment of [worktreeRoot], for compact display. Null when it is
  /// the repo root itself (not a separate worktree) so the rail can hide it.
  String? get worktreeName {
    final wt = worktreeRoot;
    if (wt == null || wt.isEmpty || wt == repoRoot) return null;
    return leafOf(wt);
  }

  /// Returns [customLabel] trimmed if non-empty, or null.
  String? get trimmedCustomLabel {
    final trimmed = customLabel?.trim();
    return (trimmed != null && trimmed.isNotEmpty) ? trimmed : null;
  }

  /// Human-facing name for the rail/header, so sessions are identifiable at a
  /// glance instead of all reading "triage / session-NN". Prefers
  /// [customLabel] when assigned, then "repo · worktree", falls back to "repo · branch"
  /// when there is no distinct worktree, then the working-directory leaf, then the stable
  /// [title] (`triage / <id>`). Distinct from [title], which stays an identity key.
  String get displayTitle {
    final custom = trimmedCustomLabel;
    if (custom != null) return custom;
    final repo = repoName;
    if (repo != null) {
      final wt = worktreeName;
      if (wt != null) return '$repo · $wt';
      final b = branch;
      if (b != null && b.trim().isNotEmpty) return '$repo · ${b.trim()}';
      return repo;
    }
    final cwdLeaf = leafOf(cwd);
    if (cwdLeaf != null) return cwdLeaf;
    // No git context and no cwd: fall back to the stable title ("triage /
    // <id>") rather than a bare id, so a context-less session still reads
    // sensibly.
    return title;
  }

  /// How long the rail keeps leading a root/`main` row with the last worktree it
  /// was seen driving before reverting to the repo. Sessions drive a worktree
  /// from the primary checkout with `git -C worktrees/x …`, which the daemon only
  /// observes for the instant the command runs (see [railTitleAt]); this window
  /// makes that transient observation stick across the quiet gaps between
  /// commands, and expires it once the session genuinely stops touching the
  /// worktree. Long because these are long-lived agent sessions that revisit a
  /// worktree every few minutes while active. Not self-enforcing: the revert
  /// surfaces on the next rail rebuild (any output, selection, or activity tick),
  /// not via a dedicated timer.
  static const Duration stickyWorktreeTtl = Duration(minutes: 30);

  /// Rail-specific title, leading with the *workstream* rather than the repo.
  ///
  /// The rail's job is telling sibling sessions apart, and siblings share the
  /// repo — so leading with it, as [displayTitle] does, makes every row on one
  /// repo open with the same words and buries the part that differs mid-string.
  /// The repo moves to the meta line beneath (see `_SessionListTileState`).
  ///
  /// [displayTitle] keeps its repo-first form for the workspace header, where
  /// there is no sibling to disambiguate against and naming the repo is the
  /// point.
  String get railTitle => railTitleAt(DateTime.now());

  /// [railTitle] resolved against an explicit clock, so the [stickyWorktreeTtl]
  /// expiry of the inferred worktree is testable.
  ///
  /// Prefers an explicit [customLabel] if assigned.
  /// Otherwise, a row whose *live* context already names a workstream: a distinct current
  /// worktree, or any branch that isn't the default: uses it directly. Only a
  /// row that is inside a repo but reads as its root (no distinct worktree, and
  /// no branch or just `main`) would otherwise show the same uninformative word
  /// as every other root session, so it defers to the last worktree this session
  /// was seen driving in *this same repo*. The inference never overrides ground
  /// truth, and reverts once it goes stale.
  String railTitleAt(DateTime now) {
    final custom = trimmedCustomLabel;
    if (custom != null) return custom;
    final inferred = _activeInferredLead(now);
    if (inferred != null) return inferred;
    final b = branch?.trim();
    if (b != null && b.isNotEmpty) return b;
    // No branch: a detached HEAD, or a host too old to report one. The worktree
    // directory is the next most specific thing that still names the workstream.
    // Past this point there is no branch to promote, so displayTitle's own
    // fallbacks (repo, else cwd leaf, else the stable title) are already right
    // and are not worth restating.
    return worktreeName ?? displayTitle;
  }

  /// Repo-first name for the hover card and screen-reader label, following the
  /// same lead the rail shows: when an inferred worktree is leading the row it
  /// reads `repo · <worktree>`, so the visible line, the card heading, and the
  /// screen reader never disagree and two inferred rows stay distinguishable to
  /// assistive tech. Otherwise it is the plain [displayTitle]. The workspace
  /// header keeps its own [displayTitle]: only the rail's card/label follow the
  /// inference.
  String glanceTitleAt(DateTime now) {
    final custom = trimmedCustomLabel;
    if (custom != null) return custom;
    final inferred = _activeInferredLead(now);
    if (inferred != null) {
      final repo = repoName;
      // Match the rail line even in the degenerate case where the repo has no
      // displayable leaf, so the two never disagree within a frame.
      return repo != null ? '$repo · $inferred' : inferred;
    }
    return displayTitle;
  }

  /// What the rail row and workspace header show for this session: the
  /// sticky [status], except a remote session on a dead socket always reads
  /// disconnected. The sticky string only moves on observed events, so
  /// without this a half-dead socket holds a green "attached" while typing
  /// goes nowhere. Local sessions and exited sessions report as-is: the
  /// socket is irrelevant to the former and cannot revive the latter.
  ({String text, Color color}) displayStatus({required bool connected}) {
    if (!connected && isRemote && !isExited && status != 'exited') {
      return (text: 'disconnected', color: const Color(0xffff6b6b));
    }
    return (text: status, color: statusColor);
  }

  /// The inferred worktree currently leading the row, or null when the live
  /// context names its own workstream — a distinct current worktree or a branch
  /// that isn't the default — so the inference stays out of the way, or when
  /// nothing fresh and in-repo applies. Shared by [railTitleAt] and
  /// [glanceTitleAt] so a row's title, card, and label move together.
  String? _activeInferredLead(DateTime now) {
    final b = branch?.trim();
    final liveIsUninformative =
        worktreeName == null &&
        repoRoot != null &&
        (b == null || b.isEmpty || _isDefaultBranch(b));
    if (!liveIsUninformative) return null;
    return _freshInferredWorktreeLabel(now);
  }

  /// The default branch of a primary checkout, which the user treats as
  /// synonymous with "the repo root" — leading a rail row with it says nothing
  /// the repo line doesn't. Matched by name because the client has no cheap way
  /// to ask git which branch is default.
  static bool _isDefaultBranch(String branch) {
    final b = branch.trim().toLowerCase();
    return b == 'main' || b == 'master';
  }

  /// Whether an inferred worktree observation is fresh and within the active repo.
  bool _isFreshInference(DateTime now) {
    final at = _inferredWorktreeAt;
    final root = _inferredWorktreeRoot;
    if (at == null || root == null) return false;
    if (_inferredRepoRoot != repoRoot) return false;
    if (now.difference(at) >= stickyWorktreeTtl) return false;
    return true;
  }

  /// The inferred-worktree lead — its branch (unless that is itself a default
  /// name, which says no more than the repo), else its directory leaf — but only
  /// while it is both fresh and still relevant. Null once [stickyWorktreeTtl] has
  /// elapsed with no new observation, or once the session has moved to a
  /// different repo than the worktree belonged to, so the row reverts to its live
  /// identity instead of advertising a stale or foreign workstream.
  String? _freshInferredWorktreeLabel(DateTime now) {
    if (!_isFreshInference(now)) return null;
    final root = _inferredWorktreeRoot;
    if (root == null) return null;
    final inferredBranch = _inferredBranch;
    if (inferredBranch != null && !_isDefaultBranch(inferredBranch)) {
      return inferredBranch;
    }
    return leafOf(root);
  }

  SessionSearchInput toSearchInput([DateTime? now]) {
    final targetTime = now ?? DateTime.now();
    final fresh = _isFreshInference(targetTime);
    return SessionSearchInput(
      title: title,
      displayTitle: displayTitle,
      railTitle: railTitleAt(targetTime),
      customLabel: customLabel,
      sessionId: remoteSessionId ?? sessionId,
      repoRoot: repoRoot,
      repoName: repoName,
      worktreeRoot: worktreeRoot,
      worktreeName: worktreeName,
      inferredWorktreeRoot: fresh ? _inferredWorktreeRoot : null,
      inferredBranch: fresh ? _inferredBranch : null,
      branch: branch,
      cwd: cwd,
      snippet: snippet,
      snippetDetail: snippetDetail,
    );
  }

  bool matchesSearch(
    String query, [
    DateTime? now,
    bool queryIsNormalized = false,
  ]) =>
      toSearchInput(now)
          .matchesQuery(query, queryIsNormalized: queryIsNormalized);

  final String? sessionId;
  final IconData icon;
  // Plain visible rows kept for the test fallback view and local demo seeding;
  // production rendering uses [terminal] (`TerminalCellBuffer`) fed by `TCG1`
  // cell-grid synchronization frames.
  final List<StyledRow> rows;
  final TerminalController terminalController;
  final bool isRemote;
  bool isExited;
  bool exitedLive = false;
  bool restarting = false;
  String? restartError;
  // True once this remote session has been synchronized (lazy-loaded).
  // Non-selected sessions stay unloaded until the user opens them.
  bool loaded = false;
  // Active `SyncTerminal` subscription id on the current WebSocket connection.
  String? syncSubscriptionId;
  // Highest monotonic `frame_seq` applied on [syncSubscriptionId].
  int lastSyncedServerFrameSeq = 0;
  // Scrollback page claims (`(reflowGen, eraseScrollbackGen, absPage)`) in flight.
  final Set<(int, int, int)> inFlightScrollbackPages = <(int, int, int)>{};
  // True when the remote daemon predates `SyncTerminal` / `FetchTerminalRows`.
  bool unsupportedSyncDaemon = false;
  int focusCursorRevision = 0;
  int? lastFittedCols;
  int? lastFittedRows;
  // The size *this* device last fitted to, as distinct from `lastFittedCols`,
  // which also records sizes broadcast by the host after another device
  // resized. Keeping them apart is what lets a client regaining focus tell
  // "the PTY is already my size" from "another device has resized it since",
  // and so reclaim only when reclaiming would actually change something.
  int? ownFittedCols;
  int? ownFittedRows;
  // The PTY's actual size, as opposed to any size we would like it to be.
  // Written from the host's resize broadcast, from an attach snapshot that
  // reports one, and from a resize performed on the attach path (where the
  // response is not otherwise read back). Never from a fit alone, which is the
  // other half of the drift comparison: a local fit writing here would erase
  // the evidence that another device holds the size.
  //
  // The ordinary resize-out and the refit jiggle deliberately do not write
  // here; they are healed by the broadcast the daemon sends back, so this can
  // lag them by a round trip.
  int? hostSizeCols;
  int? hostSizeRows;

  /// Whether the shared PTY has drifted from the size this device last fitted
  /// to, meaning another client resized it while we were not asserting ours.
  ///
  /// False when either size is unknown: with nothing to compare, the quiet
  /// option is to leave the PTY alone.
  bool get hostSizeDriftedFromOwnFit => terminalSizesDrifted(
    aCols: ownFittedCols,
    aRows: ownFittedRows,
    bCols: hostSizeCols,
    bRows: hostSizeRows,
  );

  // Set once the view first reports its real fitted size after a fresh attach.
  // Gates the one-shot host re-sync to that size (see `_onSessionViewFit`).
  bool hasFitted = false;
  bool refitInFlight = false;
  int? inFlightCols;
  int? inFlightRows;
  int resizeRequestSeq = 0;

  TerminalCellBuffer? _terminal;
  TerminalCellBuffer get terminal => _terminal ??= _createTerminal();
  bool get isUsingAltBuffer => _terminal?.isUsingAltBuffer ?? false;

  TerminalCellBuffer _createTerminal() {
    final created = TerminalCellBuffer(
      onResize: (w, h, pw, ph) => onTerminalResize?.call(w, h, pw, ph),
    );
    if (bracketedPasteEnabled) {
      created.setBracketedPasteMode(true);
    }
    if (isExited) {
      created.setCursorVisible(false);
    }
    return created;
  }

  // Guards dispose against the second call: every teardown site disposes the
  // whole view model, and ChangeNotifier.dispose asserts on reuse.
  bool _disposed = false;
  void Function(int w, int h, int pw, int ph)? onTerminalResize;
  List<String>? _localDemoLines;
  int _pushedLocalScrollbackRows = 0;

  bool _viewReady = false;
  int _viewCols = 80;
  int _viewRows = 24;

  String? get remoteSessionId {
    if (sessionId != null && sessionId!.isNotEmpty) return sessionId;
    if (!isRemote) return null;
    final parts = title.split(' / ');
    if (parts.length > 1) return parts[1];
    if (title.startsWith('session-')) return title;
    return null;
  }

  /// Applies an authoritative `TerminalSyncFrame` from `SyncTerminal` or
  /// `SessionEvent::TerminalSync`.
  void applyTerminalSyncFrame(
    TerminalSyncFrameData frame, {
    bool notifyReplay = false,
    Map<String, dynamic>? snapshot,
  }) {
    if (_disposed) return;
    unsupportedSyncDaemon = false;
    terminal.applySyncFrame(frame);
    final effectiveExited = snapshot != null
        ? snapshot['exited'] == true
        : isExited;
    if (effectiveExited) {
      terminal.setCursorVisible(false);
    }
    final bp =
        frame.bracketedPaste ||
        (frame.modeFlags == 0 && snapshot?['bracketed_paste_enabled'] == true);
    setBracketedPasteEnabled(bp);
    if (runningUnderFlutterTest()) {
      final viewportStyled = terminal.viewportStyledRows(
        trimTrailingBlankRows: true,
      );
      if (viewportStyled.isNotEmpty) {
        rows
          ..clear()
          ..addAll(viewportStyled);
      }
    }
    if (notifyReplay) {
      terminalController.notifyHistoryReplayed();
    }
  }

  /// Marks this session as connected to an older daemon that does not support
  /// `SyncTerminal` / `FetchTerminalRows`.
  void markUnsupportedSyncDaemon() {
    if (_disposed) return;
    unsupportedSyncDaemon = true;
    loaded = true;
    hasInputLease = false;
    status = 'upgrade daemon';
    statusColor = const Color(0xffff6b6b);
    final cols = max(80, _viewCols);
    final rowsCount = max(24, _viewRows);
    final payload = encodeTcg1PlainTextRows(const <String>[
      kUnsupportedTerminalSyncMessage,
    ], cols: cols);
    terminal.applySyncFrame(
      TerminalSyncFrameData(
        frameSeq: 0,
        rows: rowsCount,
        cols: cols,
        totalScrollbackRows: 0,
        trimmedTopRows: 0,
        eraseScrollbackGen: 0,
        cursorX: 0,
        cursorY: 0,
        cursorStyle: 0,
        modeFlags: kModeFullViewport,
        mouseMode: 0,
        mouseReportMode: 0,
        kittyKeyboardFlags: 0,
        title: null,
        viewportCompression: kCellCompressionNone,
        viewportPayload: payload,
        pushedScrollbackStartRow: 0,
        pushedScrollbackRowCount: 0,
        pushedScrollbackCompression: kCellCompressionNone,
        pushedScrollbackPayload: Uint8List(0),
      ),
    );
    rows
      ..clear()
      ..add(
        const StyledRow(
          spans: <StyledSpan>[
            StyledSpan(
              text: kUnsupportedTerminalSyncMessage,
              style: TerminalStyle(),
            ),
          ],
        ),
      );
  }

  /// Records the view's fitted grid size.
  void noteViewFit(int cols, int rows) {
    tdbg('vm.noteViewFit', '$title ${cols}x$rows');
    _viewCols = cols;
    _viewRows = rows;
    _viewReady = true;
  }

  /// Seeds local/demo placeholder [rows] into [terminal] without a VT parser.
  void seedLocalRows() {
    if (_disposed) return;
    _pushedLocalScrollbackRows = 0;
    _localDemoLines = rows
        .map((r) => r.spans.map((s) => s.text).join())
        .toList();
    if (_localDemoLines!.isEmpty) {
      _localDemoLines!.add('');
    }
    final cols = max(80, _viewCols);
    final height = max(24, max(_viewRows, rows.length));
    final payload = encodeTcg1StyledRows(rows, cols: cols);
    final lastIdx = max(0, rows.length - 1);
    final lastLen = _localDemoLines!.last.runes.length.clamp(0, cols - 1);
    terminal.applySyncFrame(
      TerminalSyncFrameData(
        frameSeq: 0,
        rows: height,
        cols: cols,
        totalScrollbackRows: 0,
        trimmedTopRows: 0,
        eraseScrollbackGen: 0,
        cursorX: lastLen,
        cursorY: lastIdx,
        cursorStyle: 0,
        modeFlags: kModeCursorVisible | kModeAutoWrap | kModeFullViewport,
        mouseMode: 0,
        mouseReportMode: 0,
        kittyKeyboardFlags: 0,
        title: null,
        viewportCompression: kCellCompressionNone,
        viewportPayload: payload,
        pushedScrollbackStartRow: 0,
        pushedScrollbackRowCount: 0,
        pushedScrollbackCompression: kCellCompressionNone,
        pushedScrollbackPayload: Uint8List(0),
      ),
    );
  }

  /// Echo locally produced bytes for local/demo sessions (no remote PTY).
  void echoLocalBytes(List<int> bytes) {
    if (_disposed || bytes.isEmpty) return;
    final lines = _localDemoLines ??= rows
        .map((r) => r.spans.map((s) => s.text).join())
        .toList();
    if (lines.isEmpty) {
      lines.add('');
    }
    if (bytes.length == 3 &&
        bytes[0] == 0x08 &&
        bytes[1] == 0x20 &&
        bytes[2] == 0x08) {
      final current = lines.last;
      if (current.isNotEmpty) {
        final runes = current.runes.toList();
        runes.removeLast();
        lines[lines.length - 1] = String.fromCharCodes(runes);
      }
    } else {
      final text = utf8.decode(bytes, allowMalformed: true);
      for (final rune in text.runes) {
        if (rune == 0x0a) {
          lines.add('');
        } else if (rune == 0x0d) {
          // Handled alongside LF in CRLF or ignored alone on the demo prompt.
        } else if (rune == 0x08 || rune == 0x7f) {
          final current = lines.last;
          if (current.isNotEmpty) {
            final runes = current.runes.toList();
            runes.removeLast();
            lines[lines.length - 1] = String.fromCharCodes(runes);
          }
        } else if (rune >= 0x20) {
          lines[lines.length - 1] =
              '${lines.last}${String.fromCharCodes(<int>[rune])}';
        }
      }
    }
    final cols = max(80, _viewCols);
    final height = max(24, _viewRows);
    final scrollbackCount = max(0, lines.length - height);
    final viewportSlice = lines.sublist(scrollbackCount);
    rows
      ..clear()
      ..addAll(
        viewportSlice.map(
          (t) => StyledRow(
            spans: <StyledSpan>[
              StyledSpan(text: t, style: const TerminalStyle()),
            ],
          ),
        ),
      );
    final vpPayload = encodeTcg1PlainTextRows(viewportSlice, cols: cols);
    final pushStart = min(_pushedLocalScrollbackRows, scrollbackCount);
    final pushCount = scrollbackCount - pushStart;
    final sbPayload = pushCount > 0
        ? encodeTcg1PlainTextRows(
            lines.sublist(pushStart, scrollbackCount),
            cols: cols,
          )
        : Uint8List(0);
    _pushedLocalScrollbackRows = scrollbackCount;
    final cursorRow = max(0, viewportSlice.length - 1);
    final cursorCol = viewportSlice.isEmpty
        ? 0
        : viewportSlice.last.runes.length.clamp(0, cols - 1);
    terminal.applySyncFrame(
      TerminalSyncFrameData(
        frameSeq: 0,
        rows: height,
        cols: cols,
        totalScrollbackRows: scrollbackCount,
        trimmedTopRows: 0,
        eraseScrollbackGen: 0,
        cursorX: cursorCol,
        cursorY: cursorRow,
        cursorStyle: 0,
        modeFlags: kModeCursorVisible | kModeAutoWrap | kModeFullViewport,
        mouseMode: 0,
        mouseReportMode: 0,
        kittyKeyboardFlags: 0,
        title: null,
        viewportCompression: kCellCompressionNone,
        viewportPayload: vpPayload,
        pushedScrollbackStartRow: pushStart,
        pushedScrollbackRowCount: pushCount,
        pushedScrollbackCompression: kCellCompressionNone,
        pushedScrollbackPayload: sbPayload,
      ),
    );
  }

  void markExited() {
    isExited = true;
    _terminal?.setCursorVisible(false);
  }

  void focusCursorOnNextDisplay() {
    focusCursorRevision += 1;
  }

  void dispose() {
    if (_disposed) return;
    _disposed = true;
    inFlightScrollbackPages.clear();
    terminalController.dispose();
    _terminal?.dispose();
  }
}

/// Message surfaced when connecting to an older `triaged` daemon that does not
/// implement `SyncTerminal` / `FetchTerminalRows`.
const String kUnsupportedTerminalSyncMessage =
    'Daemon upgrade required: update triaged to support terminal cell-grid sync.';

/// Aborts a session load whose daemon changed mid-flight.
///
/// Thrown before each daemon write of a stale load, so a load straddling a
/// switch never restores, resizes, subscribes, or attaches on the new daemon
/// under a colliding session id. The load's catch rolls back neither map
/// for a superseded attempt (both now belong to the new generation), and
/// the outer loader returns silently for stale attempts.
final class _StaleLoad implements Exception {
  const _StaleLoad();
}

class TriageHome extends StatefulWidget {
  const TriageHome({
    super.key,
    this.client,
    this.initialServers = ServerConfig.empty,
  });

  final TriageWebSocketClient? client;
  final ServerConfig initialServers;

  @override
  State<TriageHome> createState() => _TriageHomeState();
}

/// Per-session buffer for input typed while lease-less or offline.
///
/// Keystrokes are never dropped while acquiring the lease or while the
/// socket is down; both flush on (re-)acquire. Past [capacity] per session
/// the excess drops (the session is gone or wedged rather than merely
/// slow), keeping only the fitting prefix so the flush still carries the
/// oldest bytes. A send attempt works on a [snapshot] copy and only
/// [confirmSent] removes bytes, so a failed write loses nothing and bytes
/// typed during the send stay queued behind the ones in flight.
class PendingInputBuffer {
  static const int capacity = 1024 * 1024;
  static const List<int> _bracketedPasteStart = <int>[
    0x1b,
    0x5b,
    0x32,
    0x30,
    0x30,
    0x7e,
  ];
  static const List<int> _bracketedPasteEnd = <int>[
    0x1b,
    0x5b,
    0x32,
    0x30,
    0x31,
    0x7e,
  ];

  final Map<String, List<int>> _buffered = {};

  /// Buffers [bytes] for [sessionId]; returns how many bytes did not fit
  /// and were dropped.
  int add(String sessionId, List<int> bytes) {
    final buffer = _buffered.putIfAbsent(sessionId, () => <int>[]);
    final room = capacity - buffer.length;
    final kept = _truncateToRoom(bytes, room);
    buffer.addAll(kept);
    return bytes.length - kept.length;
  }

  static List<int> _truncateToRoom(List<int> bytes, int room) {
    if (room <= 0) return const <int>[];
    if (bytes.length <= room) return bytes;
    if (_isBracketedPaste(bytes)) {
      if (room < _bracketedPasteStart.length + _bracketedPasteEnd.length) {
        return const <int>[];
      }
      final bodyEnd = _utf8SafePrefixLength(
        bytes,
        room - _bracketedPasteEnd.length,
      );
      return <int>[...bytes.sublist(0, bodyEnd), ..._bracketedPasteEnd];
    }
    final end = _utf8SafePrefixLength(bytes, room);
    return bytes.sublist(0, end);
  }

  static bool _isBracketedPaste(List<int> bytes) {
    if (bytes.length <
        _bracketedPasteStart.length + _bracketedPasteEnd.length) {
      return false;
    }
    for (var i = 0; i < _bracketedPasteStart.length; i++) {
      if (bytes[i] != _bracketedPasteStart[i]) return false;
    }
    final suffixOffset = bytes.length - _bracketedPasteEnd.length;
    for (var i = 0; i < _bracketedPasteEnd.length; i++) {
      if (bytes[suffixOffset + i] != _bracketedPasteEnd[i]) return false;
    }
    return true;
  }

  static int _utf8SafePrefixLength(List<int> bytes, int maxLen) {
    final limit = maxLen.clamp(0, bytes.length);
    if (limit == 0 || limit >= bytes.length) return limit;
    // If the first dropped byte is not a UTF-8 continuation byte (10xxxxxx),
    // the cut does not split a multi-byte sequence.
    if ((bytes[limit] & 0xC0) != 0x80) return limit;
    var start = limit - 1;
    while (start >= 0 && limit - start <= 3 && (bytes[start] & 0xC0) == 0x80) {
      start--;
    }
    if (start >= 0 && (bytes[start] & 0xC0) == 0xC0) {
      return start;
    }
    return limit;
  }

  bool hasPending(String sessionId) =>
      _buffered[sessionId]?.isNotEmpty ?? false;

  /// A copy of what is buffered for [sessionId], or null when nothing is.
  /// The copy is what a send attempts with, so typing during the send
  /// cannot mutate the in-flight payload.
  List<int>? snapshot(String sessionId) {
    final buffer = _buffered[sessionId];
    return buffer == null ? null : List<int>.of(buffer);
  }

  /// Drops the first [count] buffered bytes after a successful send. Bytes
  /// appended during the send survive; the entry goes away when drained.
  void confirmSent(String sessionId, int count) {
    final buffer = _buffered[sessionId];
    if (buffer == null) return;
    buffer.removeRange(0, count <= buffer.length ? count : buffer.length);
    if (buffer.isEmpty) _buffered.remove(sessionId);
  }

  void forget(String sessionId) => _buffered.remove(sessionId);

  void clear() => _buffered.clear();
}

/// Whether a failed heartbeat beat should tear the socket down: only when
/// the socket has also carried no inbound traffic within [tolerance]. A
/// beat can fail for reasons that leave the socket healthy (a slow hello
/// round-trip), so silence (not the failure alone) is the teardown
/// signal.
///
/// [millisSinceLastInbound] must mean "connected and silent for this
/// long": the client's getter returns 0 both for "a frame just arrived"
/// and for "never connected", and 0 reads as fresh traffic here, so
/// callers must pre-check connectedness (the one caller does, via
/// [heartbeatFailureAction]'s `connected` input).
bool heartbeatShouldTeardown({
  required int millisSinceLastInbound,
  required Duration tolerance,
}) {
  return millisSinceLastInbound >= tolerance.inMilliseconds;
}

/// What a failed heartbeat beat should do, as a pure decision over the
/// guard state at failure time. Extracted from the timer callback so each
/// guard has a leg: a beat that started in the foreground can fail only
/// after an up-to-10s timeout, by which time the app may be backgrounded,
/// so the foreground/pairing guards are re-checked here, at failure time,
/// not only before the await.
enum HeartbeatFailureAction { ignore, keepSocket, teardown }

HeartbeatFailureAction heartbeatFailureAction({
  required bool disposedOrStale,
  required bool needsPairing,
  required bool clientForeground,
  required bool connected,
  required int millisSinceLastInbound,
  required Duration tolerance,
}) {
  if (disposedOrStale || needsPairing || !clientForeground || !connected) {
    return HeartbeatFailureAction.ignore;
  }
  return heartbeatShouldTeardown(
        millisSinceLastInbound: millisSinceLastInbound,
        tolerance: tolerance,
      )
      ? HeartbeatFailureAction.teardown
      : HeartbeatFailureAction.keepSocket;
}

/// Outcome of one [PendingInputSender.flush] attempt.
enum PendingFlushOutcome {
  /// Another flush for the same session is already in flight; this call
  /// sent nothing and drained nothing.
  alreadyInFlight,

  /// Nothing was buffered.
  nothingPending,

  /// The write succeeded; the sent prefix left the buffer.
  sent,

  /// The daemon denied the write for lease reasons. It parked the bytes
  /// and flushes them itself on re-acquire, so the client copy is dropped
  /// to keep delivery exactly-once.
  deniedByDaemon,

  /// The write failed for a non-lease reason; the daemon may never have
  /// received the bytes, so they stay buffered for the next attempt.
  failed,
}

/// Session id named by a daemon input-lease rejection: "client X does not
/// hold input lease for session Y" or "session Y has no input lease
/// holder". Null when the message is not an input-lease rejection (e.g.
/// "session Y is being restored" or "session Y not found"), so non-lease
/// errors never look like daemon-parked denials.
String? leaseErrorSessionId(String message) {
  if (!message.contains('input lease')) return null;
  return RegExp(r'session ([a-zA-Z0-9_-]+)').firstMatch(message)?.group(1);
}

/// Whether an attach response reports [clientId] as the live session's
/// input lease holder. Exited/historical sessions retain their
/// pre-demotion lease for `restore_session` transfer, so an exited
/// snapshot never grants an active input lease.
bool attachGrantsInputLease(Map<String, dynamic>? attachRes, String clientId) {
  final response = attachRes?['response'] as Map<String, dynamic>?;
  final snapshot = response?['snapshot'] as Map<String, dynamic>?;
  if (snapshot?['exited'] == true) return false;
  final lease = response?['lease'] as Map<String, dynamic>?;
  final holder = lease?['holder'] as Map<String, dynamic>?;
  return holder?['client_id']?.toString().trim() == clientId;
}

/// Sends buffered pending input, owning the delivery outcome per attempt.
///
/// Single-flight per session: the daemon broadcasts a lease grant while
/// the attach that caused it is still returning, so a second flush call
/// for the same session mid-send would snapshot the same bytes and write
/// them twice (and then drain bytes typed during the sends). Loops until
/// the buffer is empty so bytes appended while a send is in flight are
/// drained by the active flush rather than stranded when the concurrent
/// call returns `alreadyInFlight`. Exactly one side owns denied bytes: on
/// a lease denial the daemon has parked them (it flushes on re-acquire),
/// so the client copy drops; on any other failure the daemon may never
/// have seen them, so the client keeps them.
class PendingInputSender {
  PendingInputSender(this._buffer);

  final PendingInputBuffer _buffer;
  final Set<String> _inFlight = {};

  Future<PendingFlushOutcome> flush(
    String sessionId, {
    required Future<void> Function(List<int> bytes) send,
    required bool Function(Object error) isLeaseDenial,
  }) async {
    if (!_inFlight.add(sessionId)) {
      return PendingFlushOutcome.alreadyInFlight;
    }
    try {
      var sentAny = false;
      while (true) {
        final toSend = _buffer.snapshot(sessionId);
        if (toSend == null || toSend.isEmpty) {
          return sentAny
              ? PendingFlushOutcome.sent
              : PendingFlushOutcome.nothingPending;
        }
        try {
          await send(toSend);
        } catch (e) {
          if (isLeaseDenial(e)) {
            _buffer.confirmSent(sessionId, toSend.length);
            return PendingFlushOutcome.deniedByDaemon;
          }
          return PendingFlushOutcome.failed;
        }
        _buffer.confirmSent(sessionId, toSend.length);
        sentAny = true;
      }
    } finally {
      _inFlight.remove(sessionId);
    }
  }
}

class _TriageHomeState extends State<TriageHome> with WidgetsBindingObserver {
  late TriageWebSocketClient _client;
  // Remote session ids currently being attached (lazy-load), so a repeated
  // select can't open a second subscription for the same session.
  // Generation-tagged: a newer generation evicts a stale holder instead of
  // letting it veto the load it will never perform.
  final GenerationClaims _loadingClaims = GenerationClaims();
  final PendingInputBuffer _pendingInput = PendingInputBuffer();
  late final PendingInputSender _pendingSender = PendingInputSender(
    _pendingInput,
  );
  final GenerationClaims _leaseAcquisitionClaims = GenerationClaims();
  // Marks the selected session's rail tile so reopening the rail can scroll it
  // to the top — the session you're in should be the first thing you see.
  final GlobalKey _selectedTileKey = GlobalKey();
  bool _clientInitialized = false;
  bool _isConnecting = false;
  bool _disposed = false;
  int _connectGeneration = 0;
  int _reconnectAttempt = 0;
  Timer? _reconnectTimer;
  // A connect was asked for while one was already in flight; replayed as soon
  // as that attempt settles. See `_connectWebSocket`.
  bool _reconnectRequested = false;
  Timer? _credentialStorageTimer;
  // Refreshes [_daemonStats] while connected; disk pressure builds over the
  // course of a session, so a connect-time reading alone goes stale.
  Timer? _daemonStatsTimer;
  Timer? _railReconcileTimer;
  int? _railReconcileInFlightGeneration;
  static const Duration _railReconcileInterval = Duration(seconds: 60);
  // Liveness probe for the socket; a failed beat tears the connection down
  // through the close path so a half-dead socket cannot hold a green
  // indicator while typing goes nowhere.
  Timer? _heartbeatTimer;
  // The active daemon's disk stats, seeded from the hello handshake and kept
  // current by [_daemonStatsTimer]. Null while unknown (no connection, or a
  // daemon predating stats), which hides the free-space line.
  DaemonStatsRecord? _daemonStats;
  StreamSubscription<Map<String, dynamic>>? _websocketSubscription;
  String? _bearerToken;
  bool _storageBackedClientId = false;
  bool _needsPairing = false;
  // Last hello's advertisement: the active daemon offers Tailscale-identity
  // pairing (and refuses device codes). Reset on server switch/config change
  // so a stale true can't route a new daemon down the tailscale path.
  bool _tailscalePairingAvailable = false;
  // The connect generation a displayed pairing challenge belongs to. A
  // stale-401 probe's hello can resolve before the connect hello and pair
  // first; the connect path skips refiring for that generation, since a
  // second challenge would burn a single-use code the user might be
  // reading. Every server change and every connect bumps the generation,
  // which only increases, so a stale tag can never match a later connect
  // and no server tag is needed.
  int? _pairingGeneration;
  bool _pairingChallengeLoading = false;
  String? _pairingDeviceCode;
  DateTime? _pairingExpiresAt;
  String? _pairingChallengeError;
  bool _sidebarCollapsed = false;
  // Mobile soft-keyboard kill switch, persisted globally. While false the
  // terminal panes neither take focus nor open their IME path, so the
  // keyboard stays down. Desktop ignores it.
  bool _softKeyboardEnabled = true;
  // The daemons this device knows about, and which one we are connected to.
  // Empty until a saved/entered server resolves (then the connection screen is
  // shown).
  List<DaemonServer> _servers = const [];
  String? _selectedServerId;
  // True when there is no daemon configured yet (first run, native) — render the
  // connection screen instead of auto-connecting.
  bool _needsConnectionConfig = false;
  String _connectionStatus = 'Offline (Local Mock)';
  Color _connectionStatusColor = const Color(0xff7f8b8d);
  late final String _clientId;
  final Map<String, String> _subscriptionIds = {};
  // Session ids with an in-flight snapshot refresh. A refresh clears and
  // re-emulates the terminal from history, so two concurrent refreshes for the
  // same session race and the second blanks the first (e.g. the select + first
  // view-fit refreshes that both fire on a session's initial load).
  // Generation-tagged like the load, lease, and resubscribe claims: the slot
  // must survive a purge without letting a stale finally release the live
  // generation's refresh.
  final GenerationClaims _refreshClaims = GenerationClaims();
  // Session ids with a dropped history refresh owed: a `_refresh(true)` that
  // lost the `_refreshClaims` race to a metadata refresh is re-run once the
  // in-flight refresh lands, so the history baseline is never silently
  // skipped while the caller reports success.
  final Set<String> _refreshHistoryFollowUp = {};
  final Set<String> _refreshForceRestoreFollowUp = {};
  final Map<String, Completer<void>> _inFlightRefreshDone = {};
  // Session ids with an in-flight resubscribe. Generation-tagged like the
  // load and lease claims above.
  final GenerationClaims _resubscribeClaims = GenerationClaims();
  final Map<String, List<Map<String, dynamic>>> _pendingEvents = {};
  final Queue<Map<String, dynamic>> _websocketEventQueue = Queue();
  bool _websocketProcessingEvent = false;

  late final List<SessionVm> _sessions;
  int _selectedIndex = 0;
  // The rail's current grouping. Recomputed on the events that can actually
  // change it: a load or reconnect, a drag, a session created or closed, and a
  // session changing repository. Held in state rather than derived per build so
  // the rail does not rearrange under the user mid-session as background output
  // arrives: a freshly active group surfaces on the next load, not while they
  // are clicking.
  List<SessionGroup> _sessionGroups = const [];
  // Groups and sessions the user placed by hand, which hold their slot instead
  // of flowing with activity. Loaded per server alongside the session list.
  SessionPins _pins = SessionPins.none;
  // How the rail orders its rows. Per server like the pins; defaults to the
  // repository grouping.
  SessionRailSortMode _railSortMode = SessionRailSortMode.byRepo;
  // User-assigned custom labels for sessions, keyed by session id. Loaded per server.
  Map<String, String> _customLabels = {};
  // Reaches the rail list's state so a re-group can cancel a drag in progress
  // before it reorders the rows out from under it. See [_regroupRail].
  final GlobalKey<ReorderableListState> _railListKey =
      GlobalKey<ReorderableListState>();
  // The group whose header is being dragged right now, or null when no header
  // drag is in flight. Drives the rail's "these rows are coming too" treatment.
  //
  // Held here rather than inside [SessionRail] because clearing it is the same
  // invariant as cancelling the drag, and [_regroupRail] is what cancels. A copy
  // living in the rail could not be reached from there, so a re-group arriving
  // mid-drag (a session created or closed, a load or reconnect, a session
  // changing repository) would leave it set over a drag the list had already
  // killed, dimming a group until the next one.
  String? _draggingRailGroup;
  bool _railDragging = false;
  // Set when the daemon could not supply session contexts, which leaves every
  // session in one repo-less group. On its own that is not enough to reject a
  // drag: see [_railGroupingIsCollapsed], which pairs it with what the rail is
  // actually showing.
  bool _railGroupingDegraded = false;
  // The daemon the sessions currently in the rail came from. Null while none are
  // loaded, or while a switch is in flight and the tiles still belong to the
  // daemon we are leaving — their ids mean nothing to the one we are joining.
  String? _sessionsServerId;
  int _createdSessionCount = 0;
  late NewSessionShell _newSessionShell;

  bool _chatOpen = false;
  List<ChatChannelVm> _chatChannels = const [];
  List<ChatMemberVm> _chatMembers = const [];
  String _chatSelectedChannelId = kActivityFeedChannelId;
  final AgentActivityStore _agentActivityStore = AgentActivityStore();
  StreamSubscription<AgentActivityEffect>? _agentActivityEffectSub;
  List<ChatMessageVm> _chatMessages = const [];
  int? _chatThreadRootId;
  List<ChatMessageVm> _chatThreadMessages = const [];
  List<ChatMessageVm>? _chatSearchResults;
  String? _chatSearchQuery;
  bool _chatLoading = false;
  String? _chatError;
  String _chatComposerDraft = '';
  int _chatSeedSeq = 0;
  int _chatMembersSeq = 0;
  int _chatLoadSeq = 0;
  int _chatSearchSeq = 0;
  static const int _maxChatPushSeqEntries = 500;
  int _chatPushSeq = 0;
  final Map<int, int> _chatMessagePushSeq = {};
  final Map<String, int> _chatChannelPushSeq = {};
  final Map<String, int> _chatMarkedReadIds = {};

  bool get _isClientConnected => _clientInitialized && _client.isConnected;

  SessionVm get _selectedSession => _sessions[_selectedIndex];

  /// The daemon we are pointed at, or null when none is configured (first run)
  /// or when a test injects a client and bypasses server configuration.
  DaemonServer? get _activeServer {
    for (final server in _servers) {
      if (server.id == _selectedServerId) return server;
    }
    return null;
  }

  /// The id the active daemon's per-server state — its pairing token and its
  /// rail order — is stored under. Both are issued/owned per daemon, so every
  /// read/write of them goes through this rather than a single global key.
  String get _activeServerId => _activeServer?.id ?? unconfiguredServerId;

  /// The daemon to connect to. Falls back to the page origin, which is right for
  /// the injected-client test path and for a web client whose origin server has
  /// not been synthesized yet.
  Uri get _activeDaemonUri {
    final address = _activeServer?.address;
    if (address != null) {
      final uri = parseDaemonAddress(address);
      if (uri != null) return uri;
    }
    return _defaultWebSocketUri();
  }

  StyledRow _plainRow(String text) {
    return StyledRow(
      spans: [StyledSpan(text: text, style: const TerminalStyle())],
    );
  }

  StyledRow _promptRow(String command) {
    return StyledRow(
      spans: [
        const StyledSpan(
          text: r'$ ',
          style: TerminalStyle(
            foreground: TerminalColor(red: 127, green: 209, blue: 199),
            bold: true,
          ),
        ),
        StyledSpan(text: command, style: const TerminalStyle(bold: true)),
      ],
    );
  }

  // True while the app is occluded (screen sleep / hidden / backgrounded). Gates
  // the resume redraw so we only repaint after genuine occlusion, not on every
  // desktop focus change.
  bool _wasOccluded = false;
  // Whether this client is the one the user is actually looking at, and so the
  // one allowed to size the shared PTY. Starts true: a client that never sees a
  // lifecycle event (tests, and any platform that does not report one) must
  // behave exactly as it did before this existed.
  bool _clientForeground = true;

  // Wall-clock watchdog for system sleep. macOS does not background a running app
  // on display/system sleep, so the lifecycle hook may never fire — but the
  // process IS frozen during system sleep, which stalls this periodic timer. A
  // tick that arrives far later than its interval means we just woke; redraw then.
  Timer? _wakeWatchdogTimer;
  DateTime _lastWatchdogTick = DateTime.now();
  static const Duration _wakeWatchdogInterval = Duration(seconds: 4);
  static const Duration _wakeWatchdogGap = Duration(seconds: 30);
  // Daemon disk-stats refresh cadence. Disk pressure builds over minutes, so a
  // minute keeps the free-space line honest without chattering the socket.
  static const Duration _daemonStatsPollInterval = Duration(seconds: 60);
  // Liveness cadence: comfortably above the 10s request timeout so one slow
  // beat cannot destroy a healthy connection, and short enough that a dead
  // socket is noticed while the user is still looking at it.
  static const Duration _heartbeatInterval = Duration(seconds: 25);
  // Inbound silence that must accompany a failed beat before the socket is
  // torn down: three beats' worth. A beat routinely fails on a
  // slow-but-alive connection (its hello waits behind a huge history
  // replay on the daemon's serial per-connection queue), and tearing down
  // there aborts the very load the user is waiting for, then reconnects
  // into the same wedge. Only sustained silence means dead.
  static const Duration _heartbeatSilenceTolerance = Duration(seconds: 75);

  @override
  void initState() {
    super.initState();
    _agentActivityEffectSub = _agentActivityStore.effects.listen((effect) {
      if (!mounted) return;
      if (effect is JumpToSessionEffect) {
        _jumpToChatSession(effect.sessionId);
      }
    });
    WidgetsBinding.instance.addObserver(this);
    // Resolve the active server before anything that keys off it — the rail
    // order below is stored per server.
    _servers = List.of(widget.initialServers.servers);
    _selectedServerId = widget.initialServers.selectedId;
    // Prime this server's pins and custom labels in the background; the load path
    // reads the cache synchronously rather than awaiting prefs.
    unawaited(_restorePins());
    unawaited(_restoreCustomLabels());
    unawaited(_restoreSoftKeyboard());
    _lastWatchdogTick = DateTime.now();
    _wakeWatchdogTimer = Timer.periodic(_wakeWatchdogInterval, (_) {
      final now = DateTime.now();
      final gap = now.difference(_lastWatchdogTick);
      _lastWatchdogTick = now;
      if (gap > _wakeWatchdogGap) {
        // Same as the resume path: don't wait out the accrued backoff after a
        // sleep/wake that never delivered a lifecycle event.
        _reconnectNowOnResume();
        _reclaimTerminalSizeIfDrifted();
        _refocusActiveSession();
      }
    });
    _clientId = _loadOrCreateClientId();
    _startCredentialStorageWatcher();
    _newSessionShell = newSessionShellMenuOrderForPlatform(
      defaultTargetPlatform,
    ).first;
    _sessions = [
      SessionVm(
        title: 'triage / flutter-spike',
        branch: 'experiment/flutter-spike',
        status: 'awaiting input',
        statusColor: const Color(0xffffc857),
        icon: Icons.terminal,
        rows: [
          _promptRow('cargo run -p triaged'),
          _plainRow('daemon listening on local session transport'),
          _plainRow(''),
          _promptRow('flutter run -d web-server --no-web-resources-cdn'),
          _plainRow('lib/main.dart is being served at http://127.0.0.1:8080'),
          _plainRow(''),
          _plainRow('awaiting input: define TerminalPane bridge boundary'),
        ],
      ),
      SessionVm(
        title: 'triage / websocket-session-api',
        branch: 'feat/websocket-session-api',
        status: 'running cargo test',
        statusColor: const Color(0xff7fd1c7),
        icon: Icons.sync,
        rows: [
          _promptRow('cargo test -p triage-transport-ws'),
          _plainRow('test protocol::tests::subscribe_streams_events ... ok'),
          _plainRow('test protocol::tests::invalid_json_returns_error ... ok'),
          _plainRow(''),
          _plainRow('running: websocket integration notes'),
        ],
      ),
      SessionVm(
        title: 'triage / main',
        branch: 'main',
        status: 'idle',
        statusColor: const Color(0xff7f8b8d),
        icon: Icons.pause_circle_outline,
        rows: [
          _promptRow('git status --short --branch'),
          _plainRow('## main...origin/main'),
          _plainRow(''),
          _plainRow('idle'),
        ],
      ),
    ];
    for (final s in _sessions) {
      _setupSessionInputListener(s);
    }
    final isMockMode =
        debugForceMockModeForTest || Uri.base.queryParameters['mock'] == 'true';
    if (!isMockMode && widget.client == null && kIsWeb) {
      // A server entry adopted from an earlier page origin (before this client
      // moved behind a reverse proxy, say) is still selected and would
      // short-circuit the checks below, dialing the dead origin forever. Repoint
      // it at the current origin — carrying its token — so the same-origin
      // default reaches already-loaded users, not just clean installs.
      final (reconciled, staleServerId) = reconcileWebOriginSelection(
        ServerConfig(servers: _servers, selectedId: _selectedServerId),
        webOriginServer(_defaultWebSocketUri()),
      );
      if (staleServerId != null) {
        final originId = reconciled.selectedId!;
        _servers = reconciled.servers;
        _selectedServerId = originId;
        unawaited(
          saveServers(_servers, selectedId: originId).then((saved) {
            // Retire the stale entry's per-server state only once the swap is
            // durably stored; a failed save leaves it for the next launch to
            // re-reconcile. The pins follow the daemon (best-effort) and are
            // then re-read, so this session keeps the layout it had.
            if (!saved) return;
            clearTokenFor(staleServerId);
            // Re-read after the move: `_restorePins` has already run for this
            // launch and found nothing under the new id, so without this the
            // session carries empty pins and the first drag persists a
            // one-entry list over everything just migrated.
            unawaited(
              migrateRailPins(staleServerId, originId).then((_) async {
                if (_disposed || _activeServerId != originId) return;
                await _restorePins();
                await _restoreCustomLabels();
              }),
            );
          }),
        );
      }
    }
    if (isMockMode) {
      _connectionStatus = 'Offline (Local Mock)';
      _connectionStatusColor = const Color(0xff7f8b8d);
    } else if (widget.client != null) {
      // Injected client (tests) connects directly, bypassing address config.
      _connectWebSocket();
    } else if (_activeServer != null) {
      _connectWebSocket();
    } else if (kIsWeb) {
      // The web client is served by a daemon, so adopt the page origin as a
      // server rather than asking which host to connect to.
      final origin = webOriginServer(_defaultWebSocketUri());
      // A web user upgrading from the single-server build is already paired with
      // this very daemon, but never had a daemon address stored — the page
      // origin was it — so loadServers' migration, which keys off that address,
      // never sees them. Copy their credential here instead, or every existing
      // web user is silently un-paired by this change. Synchronous, so the
      // connect below already sees the token.
      final copiedToken = copyLegacyTokenTo(origin.id);
      _servers = [..._servers, origin];
      _selectedServerId = origin.id;
      unawaited(
        saveServers(_servers, selectedId: _selectedServerId).then((saved) {
          // Retire the legacy token only once the origin entry is persisted; a
          // failed save leaves it so the next load re-adopts it. The copy already
          // lives under the stable origin id, so connect isn't blocked meanwhile.
          if (saved && copiedToken) clearLegacyToken();
        }),
      );
      unawaited(purgeRetiredSessionOrder(origin.id));
      // Re-read the pins under the id just adopted. `initState`'s
      // `_restorePins` captured the pre-adopt id and bails on its own re-check,
      // so without this the session runs with empty pins and the first drag
      // persists a one-entry list over the stored layout, the same hazard the
      // stale-origin reconcile path above guards against. Reachable whenever a
      // previous launch's `saveServers` did not land, which is exactly when
      // there are already pins stored under this id.
      unawaited(_restorePins());
      unawaited(_restoreCustomLabels());
      _connectWebSocket();
    } else {
      // First run on native: no daemon yet, so ask for one instead of dialing a
      // host we're only guessing at.
      _needsConnectionConfig = true;
      _connectionStatus = 'Not connected';
    }
  }

  /// Adds a daemon and connects to it. Called from the first-run connection
  /// screen and from "Add server".
  Future<void> _addServer(String rawAddress, {String? label}) async {
    final trimmed = rawAddress.trim();
    if (parseDaemonAddress(trimmed) == null) return;
    final named = label?.trim();
    final server = DaemonServer(
      id: newServerId(),
      label: (named == null || named.isEmpty)
          ? DaemonServer.defaultLabelFor(trimmed)
          : named,
      address: trimmed,
    );
    // Apply to state before any await. Computing the new list, awaiting, and
    // only then assigning would let a removal land in the gap and be silently
    // undone by this stale snapshot.
    setState(() => _servers = [..._servers, server]);
    await _selectServer(server.id);
  }

  /// Switches to another daemon.
  ///
  /// This is the same teardown-and-reconnect an address change already did, so
  /// it routes through [_connectWebSocket] rather than growing a parallel path:
  /// that bumps the connect generation, disconnects the old client, and — via
  /// the replay flag — handles a switch requested while a connect is in flight.
  Future<void> _selectServer(String serverId) async {
    if (_disposed) return;
    if (!_servers.any((server) => server.id == serverId)) return;

    await saveServers(_servers, selectedId: serverId);
    if (!mounted) return;

    // Drop the outgoing daemon's socket *before* touching any of its state. While
    // it is still subscribed it keeps delivering events, and those would
    // re-populate the very buffers the purge below exists to clear. Tearing down
    // also bumps the connect generation, which retires any in-flight attempt and
    // any in-flight session load belonging to that daemon.
    await _teardownConnection();
    if (_disposed) return;

    setState(() {
      _selectedServerId = serverId;
      _needsConnectionConfig = false;
      _needsPairing = false;
      _tailscalePairingAvailable = false;
      _reconnectAttempt = 0;
    });

    _purgeDaemonLocalState();
    // The purge cleared the in-memory pins; reload this server's before
    // connecting, or the first load after a switch would come up unpinned and a
    // later drag would then overwrite the good stored pins.
    await _restorePins();
    await _restoreCustomLabels();
    if (_disposed) return;
    unawaited(_connectWebSocket());
  }

  /// Drops everything keyed by a daemon-local identifier.
  ///
  /// Session ids — and the titles built from them — are only unique *within* one
  /// daemon: two of them routinely both have a session called `main`. So every
  /// cache keyed by one is meaningless, and actively dangerous, once we point at
  /// a different daemon. Carrying the pending-event buffers across would replay
  /// one machine's output into the other's terminal; carrying the cached panes
  /// would show the outgoing daemon's scrollback under the incoming daemon's
  /// session of the same name.
  void _purgeDaemonLocalState() {
    setState(() {
      // Retire the outgoing daemon's tiles outright rather than leaving them on
      // screen until the new list lands. They are still marked `attached` and
      // still wired to `_client`, which is about to point at a different daemon —
      // so a keystroke or a resize in that window would be delivered to the *new*
      // daemon under an *old* daemon's session id. The ids collide by
      // construction (both machines have a `main`), so it would land on a real,
      // unrelated session. None of this is salvageable; the new list rebuilds it.
      for (final session in _sessions) {
        // The whole view model, not just its controller: SessionVm also owns a
        // TerminalStore whose synchronized-output timers would otherwise stay
        // armed on an orphaned store and keep flushing into a disposed sink.
        session.dispose();
        TerminalPane.destroySession(session.title);
      }
      _sessions.clear();
      _selectedIndex = 0;
      _resetChatState();
    });
    _pendingEvents.clear();
    _websocketEventQueue.clear();
    _subscriptionIds.clear();
    for (final c in _inFlightRefreshDone.values) {
      if (!c.isCompleted) c.complete();
    }
    _inFlightRefreshDone.clear();
    _refreshClaims.clear();
    _refreshHistoryFollowUp.clear();
    _refreshForceRestoreFollowUp.clear();
    for (final completer in _inFlightRefreshDone.values) {
      if (!completer.isCompleted) {
        completer.complete();
      }
    }
    _inFlightRefreshDone.clear();
    _resubscribeClaims.clear();
    _loadingClaims.clear();
    _pendingInput.clear();
    _leaseAcquisitionClaims.clear();
    _sessionsServerId = null;
    _sessionGroups = const [];
    // Pins are per server and reload with the next session list; keeping the
    // outgoing daemon's would briefly pin the incoming daemon's rail by paths
    // and ids that mean nothing on that machine.
    _pins = SessionPins.none;
    _customLabels = {};
    _railSortMode = SessionRailSortMode.byRepo;
    _stopDaemonStatsPolling();
    _stopRailReconcile();
    _stopHeartbeat();
    _daemonStats = null;
  }

  /// Renames a daemon or re-points it at a new address.
  ///
  /// The token is deliberately kept: it is stored under the server's id, not its
  /// address, so a host that merely moved (a new DHCP lease, LAN → Tailscale)
  /// reconnects without a re-pair. Re-pointing the entry at a genuinely
  /// different daemon instead yields a rejected token, which already routes to
  /// pairing on its own.
  Future<void> _updateServer(DaemonServer updated) async {
    final index = _servers.indexWhere((server) => server.id == updated.id);
    if (index == -1) return;
    final previous = _servers[index];
    final servers = [..._servers]..[index] = updated;
    // Apply to state before the await, for the same reason as _addServer: a
    // removal landing during the save would otherwise be undone by this stale
    // snapshot, resurrecting a daemon whose token has already been cleared.
    setState(() => _servers = servers);
    await saveServers(servers, selectedId: _selectedServerId);
    if (!mounted) return;

    final isActive = updated.id == _selectedServerId;
    if (isActive && updated.address != previous.address) {
      // A new address may well be a different machine. The id is unchanged, so
      // nothing downstream would notice on its own — `_sessionsServerId` still
      // matches and the old daemon's panes, buffers and rail order would all be
      // reused for the new host. Tear down and purge exactly as a switch does.
      await _teardownConnection();
      if (_disposed) return;
      setState(() {
        _reconnectAttempt = 0;
        // A pairing challenge belongs to the daemon that issued it, and we are
        // now dialing a different address. Drop it rather than leave a dead PIN
        // prompt in front of the reconnect.
        _needsPairing = false;
        _tailscalePairingAvailable = false;
      });
      _purgeDaemonLocalState();
      // Same reason as _selectServer: the purge cleared the in-memory pins and
      // this server's id is unchanged, so reload them before reconnecting.
      await _restorePins();
      await _restoreCustomLabels();
      if (_disposed) return;
      unawaited(_connectWebSocket());
    }
  }

  /// Forgets a daemon, including its pairing token and rail order — the entry is
  /// the only thing that names them, so leaving them behind would strand a live
  /// bearer token in the keychain under an id nothing can reach.
  Future<void> _removeServer(String serverId) async {
    if (!_servers.any((server) => server.id == serverId)) return;
    final servers = _servers.where((server) => server.id != serverId).toList();
    final wasActive = serverId == _selectedServerId;
    final nextId = wasActive
        ? (servers.isEmpty ? null : servers.first.id)
        : _selectedServerId;

    // Apply to state before the awaits, as _addServer and _updateServer do: an
    // add landing during the save would otherwise be dropped by this stale
    // snapshot when it is assigned afterwards.
    setState(() => _servers = servers);
    clearTokenFor(serverId);
    await purgeRetiredSessionOrder(serverId);
    await _clearPinsFor(serverId);
    await saveServers(servers, selectedId: nextId);
    if (!mounted) return;

    if (!wasActive) return;
    if (nextId != null) {
      await _selectServer(nextId);
      return;
    }
    // Nothing left to connect to — fall back to the first-run screen rather than
    // leaving the user on a rail attached to a daemon they just forgot.
    await _teardownConnection();
    if (!mounted) return;
    // Drop the forgotten daemon's tiles, buffers, and _sessionsServerId, as
    // every other teardown path does. Skipping it here leaks the undisposed
    // terminal controllers and leaves stale daemon-local state behind the
    // connection screen until the next switch happens to purge it.
    _purgeDaemonLocalState();
    setState(() {
      _selectedServerId = null;
      _needsPairing = false;
      _tailscalePairingAvailable = false;
      _needsConnectionConfig = true;
      _connectionStatus = 'Not connected';
      _connectionStatusColor = const Color(0xff7f8b8d);
    });
  }

  /// Drops the live connection without scheduling a reconnect. Bumping the
  /// generation is what stops one: an in-flight attempt sees it and bails.
  Future<void> _teardownConnection() async {
    _connectGeneration++;
    _isConnecting = false;
    _reconnectRequested = false;
    _reconnectTimer?.cancel();
    _reconnectTimer = null;
    final subscription = _websocketSubscription;
    _websocketSubscription = null;
    try {
      // Bounded, like the connect path's cancel: a cancel that never completes
      // would strand this teardown, and everything waiting on it — including the
      // fall back to the connection screen — never runs.
      await subscription?.cancel().timeout(const Duration(milliseconds: 250));
    } catch (_) {}
    if (_clientInitialized) {
      try {
        await _client.disconnect();
      } catch (_) {}
    }
    // Retire the client too. The resume and wake paths reconnect on the strength
    // of `_clientInitialized` alone, so leaving it set after forgetting the last
    // daemon would have them dial the page-origin fallback — a localhost daemon
    // the user never configured — from behind the connection screen.
    _clientInitialized = false;
    _bearerToken = null;
  }

  /// Opens the server manager (gear icon / connect-failure action).
  Future<void> _openConnectionSettings({
    SettingsTab initialTab = SettingsTab.daemons,
  }) async {
    final selected = (_selectedIndex >= 0 && _selectedIndex < _sessions.length)
        ? _sessions[_selectedIndex]
        : null;
    final workspacePath =
        selected?.repoRoot ?? selected?.worktreeRoot ?? selected?.cwd;
    await showDialog<void>(
      context: context,
      builder: (context) => SettingsDialog(
        client: _clientInitialized ? _client : null,
        workspacePath: workspacePath,
        servers: _servers,
        selectedId: _selectedServerId,
        clientId: _clientId,
        initialTab: initialTab,
        onSelect: _selectServer,
        onAdd: (address, label) => _addServer(address, label: label),
        onUpdate: _updateServer,
        onRemove: _removeServer,
      ),
    );
  }

  // After waking from sleep / un-hiding, the active terminal's buffer is wrapped
  // for a host PTY width that drifted from our view width, so the frame fragments
  // (words split mid-token, lines re-wrapped narrow). A manual resize fixes it
  // because it forces the host program to repaint over the live byte stream at
  // our width. Reproduce that on resume. Gated on prior occlusion so we don't
  // do it on every desktop focus change.
  @override
  void didChangeAppLifecycleState(AppLifecycleState state) {
    super.didChangeAppLifecycleState(state);
    final wasForeground = _clientForeground;
    _clientForeground = foregroundForLifecycle(state);
    switch (state) {
      case AppLifecycleState.hidden:
      case AppLifecycleState.paused:
        _wasOccluded = true;
        break;
      case AppLifecycleState.resumed:
        final regainedFocus = !wasForeground;
        if (_wasOccluded) {
          _wasOccluded = false;
          // The lifecycle event handles this wake; reset the watchdog baseline so
          // its next tick doesn't also see the sleep gap and heal a second time.
          _lastWatchdogTick = DateTime.now();
          // Reattach at once instead of waiting out the reconnect backoff that
          // accrued while we were backgrounded.
          _reconnectNowOnResume();
          _reclaimTerminalSizeIfDrifted();
          _refocusActiveSession();
        } else if (regainedFocus) {
          _reclaimTerminalSizeIfDrifted();
        }
        break;
      case AppLifecycleState.inactive:
      case AppLifecycleState.detached:
        // `foregroundForLifecycle` has already stopped us asserting a size.
        // Neither counts as occluded, so the reconnect/refocus work above stays
        // tied to real backgrounding.
        break;
    }
  }

  /// True when the host has more columns than this device's fit or live grid.
  ///
  /// Width is a total order, so two resumed peers cannot answer each other's
  /// broadcasts. Comparing either axis is not: a wider-shorter grid and a
  /// narrower-taller grid are each "larger" on one axis, and both reclaim.
  /// A shorter host wraps inside this screen and is left alone. The live grid
  /// is checked as well as [SessionVm.ownFittedCols], because a sync can
  /// record the host width as this device's fit before the screen has laid out.
  bool _hostWiderThanDevice(SessionVm session) {
    final hostCols = session.hostSizeCols;
    if (hostCols == null) return false;
    final ownCols = session.ownFittedCols;
    if (ownCols != null && hostCols > ownCols) return true;
    final grid =
        TerminalPane.getLastFittedWorkspaceSize() ??
        TerminalPane.getCachedTerminalSize(session.title);
    return grid != null && hostCols > grid.$2;
  }

  /// Re-assert this device's fit when [session] is the one on screen and the
  /// host PTY is wider than this viewport. The header Refit button is the
  /// same measurement, done after layout, plus the one-row redraw that makes
  /// a full-screen program paint over the torn frame instead of beside it.
  void _reclaimForegroundSessionIfDrifted(SessionVm session) {
    if (!_clientForeground || _disposed || _sessions.isEmpty) return;
    if (_selectedIndex < 0 || _selectedIndex >= _sessions.length) return;
    if (!identical(_sessions[_selectedIndex], session)) return;
    if (session.hostSizeCols == null) return;
    // An idle app does not draw another frame on its own, so a callback
    // registered from a sync would wait until the next tap. Refit works
    // because the tap draws a frame. Ask for one here.
    WidgetsBinding.instance.scheduleFrame();
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (!mounted || _disposed || !_clientForeground) return;
      if (_selectedIndex < 0 || _selectedIndex >= _sessions.length) return;
      if (!identical(_sessions[_selectedIndex], session)) return;
      if (!_hostWiderThanDevice(session)) return;
      _refitActiveSession(forceJiggle: true);
    });
  }

  /// Re-assert this device's terminal size when another device has resized the
  /// shared PTY since we last fitted, or (web) when this device's live grid
  /// disagrees with the host size. No-op when both match, so regaining focus
  /// is free in the common single-device case.
  void _reclaimTerminalSizeIfDrifted() {
    if (_disposed || _sessions.isEmpty) return;
    if (_selectedIndex < 0 || _selectedIndex >= _sessions.length) return;
    if (!_selectedSession.hostSizeDriftedFromOwnFit &&
        !_selectedSessionGridDriftedFromHost()) {
      return;
    }
    _refitAndFocusActiveSession(forceJiggle: false);
  }

  /// Companion to [SessionVm.hostSizeDriftedFromOwnFit]: true when the
  /// selected session's live terminal grid disagrees with the host size.
  /// A fit that applied locally but never reached the host reads as healthy
  /// to the last-sent comparison (term 46, PTY 80, sent 80) while rendering
  /// narrow; this catches it so the foreground reclaim heals it.
  bool _selectedSessionGridDriftedFromHost() {
    final session = _selectedSession;
    final grid =
        TerminalPane.getLastFittedWorkspaceSize() ??
        TerminalPane.getCachedTerminalSize(session.title);
    return cachedGridDriftedFromHost(
      gridRowsCols: grid,
      hostCols: session.hostSizeCols,
      hostRows: session.hostSizeRows,
    );
  }

  /// Fits the active web session locally and only runs the `rows - 1` -> `rows`
  /// jiggle when the host PTY size has drifted from this device's fit or grid.
  void _fitOrReclaimActiveSessionOnWeb() {
    if (_disposed || !_clientInitialized || _sessions.isEmpty) return;
    if (!_client.isConnected) return;
    if (_selectedIndex < 0 || _selectedIndex >= _sessions.length) return;
    final session = _selectedSession;
    if (!session.isRemote ||
        session.isExited ||
        session.status == 'exited' ||
        session.unsupportedSyncDaemon) {
      return;
    }
    if (session.hostSizeDriftedFromOwnFit ||
        _selectedSessionGridDriftedFromHost()) {
      _refitActiveSession();
    } else {
      session.terminalController.fit();
    }
  }

  // Re-fit this device's terminal to its real size and re-assert it on the
  // shared PTY, forcing a repaint. Called on resume-from-occlusion and from the
  // header "refit" button, so a user switching between devices (each with its
  // own width) can reclaim the PTY for the device they are now on.
  //
  // `controller.refit()` reconciles `session.terminal` to the live
  // `RenderTerminalGrid` dimensions first. Because a same-size resize sends no
  // SIGWINCH on the host PTY, the jiggle below (one row shorter, then back)
  // triggers a clean redraw and authoritative `TerminalSync` update.
  void _refitActiveSession({
    bool forceJiggle = true,
    bool redrawLocal = false,
  }) {
    // `_client` is `late` and only assigned by _connectWebSocket; in mock mode it
    // is never set, so guard on _clientInitialized before touching it.
    if (_disposed || !_clientInitialized || _sessions.isEmpty) return;
    if (!_client.isConnected) return;
    if (_selectedIndex < 0 || _selectedIndex >= _sessions.length) return;
    final session = _selectedSession;
    if (!session.isRemote ||
        !session.loaded ||
        session.isExited ||
        session.status == 'exited' ||
        session.unsupportedSyncDaemon) {
      return;
    }
    final sessionId = _sessionIdFor(session);
    if (sessionId == null) return;

    final generation = _connectGeneration;
    // Ask the unified pane to reconcile `session.terminal` to the live
    // `RenderTerminalGrid` size before syncing/jiggling the daemon PTY.
    final beforeCols = session.terminal.viewWidth;
    final beforeRows = session.terminal.viewHeight;
    session.terminalController.refit();
    if (session.refitInFlight) return;

    var cols = session.terminal.viewWidth;
    var rows = session.terminal.viewHeight;
    final refitMoved = cols != beforeCols || rows != beforeRows;
    // `refit()` does not move the view when no pane is listening. If a sync
    // already wrote the host size into that view, a jiggle would SIGWINCH
    // the other device's grid. Use the size this device fitted instead.
    final ownCols = session.ownFittedCols;
    final ownRows = session.ownFittedRows;
    final viewIsHost =
        session.hostSizeCols == cols && session.hostSizeRows == rows;
    // Also when the button forces a jiggle: if refit could not measure the
    // screen, the view is still the host grid, and jiggling that would redraw
    // the other device's width.
    final refitLeftHostSize =
        !refitMoved &&
        viewIsHost &&
        ownCols != null &&
        ownRows != null &&
        (ownCols != cols || ownRows != rows);
    if (refitLeftHostSize) {
      cols = ownCols;
      rows = ownRows;
    }
    if (cols < 2 || rows < 2) return;
    final sizeMatchesHost =
        session.hostSizeCols == cols && session.hostSizeRows == rows;
    // `redrawLocal` is the Refit button's one-row jiggle, used after a wider
    // host has been replaced with this device's fit. It must not run on the
    // host size: that SIGWINCH would redraw the other device's grid.
    final needsJiggle =
        forceJiggle ||
        (redrawLocal && (refitMoved || refitLeftHostSize)) ||
        (sizeMatchesHost && !refitLeftHostSize);
    final reqSeq = ++session.resizeRequestSeq;
    session.refitInFlight = true;
    unawaited(() async {
      bool shouldAbortRefit() =>
          _disposed ||
          _isStale(generation) ||
          !_sessions.contains(session) ||
          session.isExited ||
          session.status == 'exited' ||
          reqSeq != session.resizeRequestSeq;
      try {
        if (needsJiggle) {
          await _client.resizeSession(
            sessionId: sessionId,
            cols: cols,
            rows: rows - 1,
          );
          if (shouldAbortRefit()) return;
          await Future<void>.delayed(const Duration(milliseconds: 60));
          if (shouldAbortRefit()) return;
        }
        await _client.resizeSession(
          sessionId: sessionId,
          cols: cols,
          rows: rows,
        );
        if (!shouldAbortRefit()) {
          session.hostSizeCols = cols;
          session.hostSizeRows = rows;
        }
      } catch (_) {
      } finally {
        session.refitInFlight = false;
      }
    }());
  }

  void _refitAndFocusActiveSession({bool forceJiggle = true}) {
    _refitActiveSession(forceJiggle: forceJiggle);
    if (!isMobilePlatform()) _refocusActiveSession();
  }

  // Resuming from sleep/occlusion drops the terminal's keyboard focus, so the
  // active session silently ignores input until the user switches sessions and
  // back. Re-request focus here through the same channel that the session
  // switch uses: bumping the session's focus revision makes the pane refocus on
  // its next rebuild (honored by both the native and web panes). Kept separate
  // from the resize-heal so it also covers local / not-yet-attached sessions,
  // which that path intentionally skips. Also used by the refit button, via
  // _refitAndFocusActiveSession.
  void _refocusActiveSession() {
    if (_disposed || !mounted || _sessions.isEmpty) return;
    if (_selectedIndex < 0 || _selectedIndex >= _sessions.length) return;
    setState(() {
      _selectedSession.focusCursorOnNextDisplay();
    });
  }

  /// Restores the soft-keyboard kill switch. Global, so no server guards.
  Future<void> _restoreSoftKeyboard() async {
    try {
      final prefs = await SharedPreferences.getInstance();
      if (_disposed) return;
      final enabled = prefs.getBool(softKeyboardEnabledPrefKey) ?? true;
      if (enabled != _softKeyboardEnabled && mounted) {
        setState(() => _softKeyboardEnabled = enabled);
      }
    } catch (_) {
      // Best-effort; a failed read leaves the keyboard enabled.
    }
  }

  /// Flips the soft-keyboard kill switch from the accessory bar's `kbd` key.
  void _toggleSoftKeyboard() {
    setState(() => _softKeyboardEnabled = !_softKeyboardEnabled);
    unawaited(_persistSoftKeyboard(_softKeyboardEnabled));
  }

  Future<void> _persistSoftKeyboard(bool enabled) async {
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.setBool(softKeyboardEnabledPrefKey, enabled);
    } catch (_) {
      // Best-effort; ignore persistence failures.
    }
  }

  String _loadOrCreateClientId() {
    // The watcher compares trimmed values; retrieveClientId trims at the
    // storage boundary, so this is already the trimmed id.
    final storedClientId = retrieveClientId();
    if (storedClientId != null && storedClientId.isNotEmpty) {
      _storageBackedClientId = true;
      return storedClientId;
    }

    final random = Random.secure();
    final suffix = List.generate(
      16,
      (_) => random.nextInt(256).toRadixString(16).padLeft(2, '0'),
    ).join();
    final clientId = 'triage-flutter-client-$suffix';
    persistClientId(clientId);
    _storageBackedClientId = retrieveClientId() == clientId;
    return clientId;
  }

  void _refreshBearerTokenFromStorage() {
    final storedClientId = retrieveClientId();
    // Trim once at the boundary: the storage watcher compares trimmed
    // values, so the credentials in use must be trimmed too, or padded
    // storage would pass the watcher forever while failing every request.
    final storedToken = retrieveTokenFor(_activeServerId)?.trim();
    if (!_storageBackedClientId) {
      if (storedClientId == _clientId) {
        _storageBackedClientId = true;
      }
      if (storedToken != null && storedToken.isNotEmpty) {
        _bearerToken = storedToken;
      }
      return;
    }

    if (storedClientId == null || storedClientId.isEmpty) {
      _bearerToken = null;
      persistClientId(_clientId);
      _storageBackedClientId = retrieveClientId() == _clientId;
      return;
    }
    if (storedClientId != _clientId) {
      _bearerToken = null;
      return;
    }
    _bearerToken = storedToken != null && storedToken.isNotEmpty
        ? storedToken
        : null;
  }

  void _startCredentialStorageWatcher() {
    _credentialStorageTimer = Timer.periodic(const Duration(seconds: 2), (_) {
      _checkCredentialStorageStillMatches();
    });
  }

  void _checkCredentialStorageStillMatches() {
    if (_disposed ||
        !_storageBackedClientId ||
        !_clientInitialized ||
        !_client.isConnected ||
        _needsPairing ||
        _bearerToken == null) {
      return;
    }

    final storedClientId = retrieveClientId();
    final currentToken = _bearerToken?.trim();
    final storedToken = retrieveTokenFor(_activeServerId)?.trim();

    if (storedClientId == _clientId.trim() && storedToken == currentToken) {
      return;
    }

    _bearerToken = null;
    _reconnectAttempt = 0;
    unawaited(_connectWebSocket(isReconnect: true));
  }

  Uri _defaultWebSocketUri() {
    return defaultWebSocketUriForBase(Uri.base);
  }

  bool _isRemoteSession(SessionVm session) {
    return session.isRemote;
  }

  void _markRemoteSessionDisconnected(SessionVm session) {
    if (session.status == 'disconnected') return;
    setState(() {
      session.status = 'disconnected';
      session.statusColor = const Color(0xffff6b6b);
      _connectionStatus = 'Connection Closed';
      _connectionStatusColor = const Color(0xff7f8b8d);
    });
  }

  void _markAttachedSessionsDisconnected() {
    for (final session in _sessions) {
      if (session.status == 'attached') {
        session.status = 'disconnected';
        session.statusColor = const Color(0xffff6b6b);
      }
    }
  }

  void _setupSessionInputListener(SessionVm session) {
    if (session.inputListenerBound) return;
    session.inputListenerBound = true;

    session.terminalController.addInputListener((keys) {
      // Emulator query responses (DSR, DA, Kitty queries) are already filtered
      // with hardware-key provenance in `TerminalController.sendInput`.
      if (_isRemoteSession(session)) {
        if (session.isExited ||
            session.status == 'exited' ||
            session.unsupportedSyncDaemon) {
          return;
        }

        final sessionId = _sessionIdFor(session) ?? session.remoteSessionId;
        if (sessionId == null) return;

        final encoded = utf8.encode(keys);
        if (!_client.isConnected) {
          if (_isFocusReportBytes(encoded) ||
              _isEncodedMouseReportBytes(encoded)) {
            return;
          }
          // Mark, but do not drop user keystrokes: they buffer in
          // `_sendRemoteSessionInput` and flush when reconnect re-acquires the
          // lease.
          _markRemoteSessionDisconnected(session);
        }

        _sendRemoteSessionInput(session, sessionId, encoded);
      } else {
        // Local/demo session: echo keystrokes through the same single write
        // path the remote stream uses, so there is one rendering pipeline.
        if (keys == '\r') {
          session.echoLocalBytes(const [0x0d, 0x0a]); // CR LF
        } else if (keys == '\x7f' || keys == '\x08') {
          session.echoLocalBytes(const [0x08, 0x20, 0x08]); // backspace-erase
        } else {
          session.echoLocalBytes(utf8.encode(keys));
        }
      }
    });

    session.terminalController.addInteractionListener(() {
      unawaited(_ensureSessionInputLease(session));
      _noteLocalInteraction(session);
    });

    session.terminalController.addResizeOutListener((cols, rows) {
      // This device's own fit, recorded whether or not it is forwarded below,
      // so the reclaim on regaining focus knows what size to compare against.
      session.ownFittedCols = cols;
      session.ownFittedRows = rows;
      // A backgrounded client does not get to resize the PTY. Several clients
      // of different widths each asserting their own turns the shared PTY into
      // a tug of war: every change makes a full-screen program repaint, and
      // because the previous frame occupied a different number of rows the new
      // one lands beside it rather than over it, so the scrollback fills with
      // the same text at several widths. The foreground client owns the size;
      // the rest go quiet and reclaim when focused (see the lifecycle handler).
      // Bookkeeping first: this is the only maintainer of `lastFitted*` for an
      // ordinary grid resize on web, and it feeds the replay size. Skipping it
      // with the send would leave a stale size to replay history at.
      session.lastFittedCols = cols;
      session.lastFittedRows = rows;
      if (!_clientForeground) {
        return;
      }
      final sessionId = _sessionIdFor(session) ?? session.remoteSessionId;
      if (_clientInitialized &&
          _client.isConnected &&
          sessionId != null &&
          session.loaded &&
          !session.isExited &&
          session.status != 'exited' &&
          !session.unsupportedSyncDaemon) {
        final reqSeq = ++session.resizeRequestSeq;
        final generation = _connectGeneration;
        // Tell the host its new PTY size; the program repaints and the live
        // byte stream self-heals the view. No history replay on resize.
        unawaited(() async {
          try {
            await _client.resizeSession(
              sessionId: sessionId,
              cols: cols,
              rows: rows,
            );
            if (!_isStale(generation) &&
                _sessions.contains(session) &&
                !session.isExited &&
                session.status != 'exited' &&
                reqSeq == session.resizeRequestSeq) {
              session.hostSizeCols = cols;
              session.hostSizeRows = rows;
            }
          } catch (_) {}
        }());
      }
    });
  }

  Future<void> _ensureSessionInputLease(SessionVm session) async {
    if (!_clientInitialized ||
        !_client.isConnected ||
        !session.loaded ||
        session.isExited ||
        session.unsupportedSyncDaemon) {
      return;
    }
    final sessionId = _sessionIdFor(session) ?? session.remoteSessionId;
    if (sessionId == null) return;
    if (session.hasInputLease) return;
    await _acquireInputLeaseAndFlush(session, sessionId);
  }

  Future<void> _acquireInputLeaseAndFlush(
    SessionVm session,
    String sessionId,
  ) async {
    if (!_clientInitialized ||
        !_client.isConnected ||
        !session.loaded ||
        session.isExited ||
        session.unsupportedSyncDaemon) {
      return;
    }
    final acquireGeneration = _connectGeneration;
    final acquireAttempt = _leaseAcquisitionClaims.claim(
      sessionId,
      acquireGeneration,
    );
    if (acquireAttempt == null) {
      debugPrint('Skipping input lease acquire for $sessionId: claim denied');
      return;
    }
    try {
      final keepSubscribed = _subscriptionIds.containsValue(sessionId);
      final syncRes = await _client.syncTerminalSession(
        sessionId: sessionId,
        clientId: _clientId,
        mode: 'InteractiveController',
        restoreIfExited: false,
        subscribe: keepSubscribed,
        knownFrameSeq: session.terminal.lastFrameSeq,
      );
      // A disconnect in between resets leases: a zombie `true` here would
      // bypass the buffer-and-acquire path and drop input.
      if (_isStale(acquireGeneration) || !_sessions.contains(session)) return;
      final responseObj = _asMap(syncRes['response']) ?? syncRes;
      final snapshot = _asMap(responseObj['snapshot']);
      final exited = snapshot?['exited'] as bool? ?? false;
      if (exited) {
        _subscriptionIds.removeWhere((_, id) => id == sessionId);
        session.syncSubscriptionId = null;
        session.lastSyncedServerFrameSeq = 0;
        session.hasInputLease = false;
        _pendingInput.forget(sessionId);
        session.markExited();
        if (!_disposed && mounted) {
          setState(() {
            session.isExited = true;
            session.status = 'exited';
            session.statusColor = const Color(0xff7f8b8d);
          });
        } else {
          session.isExited = true;
          session.status = 'exited';
          session.statusColor = const Color(0xff7f8b8d);
        }
        return;
      }
      final prevSubId = session.syncSubscriptionId;
      final subId = responseObj['subscription_id']?.toString();
      if (subId != null && subId.isNotEmpty) {
        _subscriptionIds.removeWhere((_, id) => id == sessionId);
        _subscriptionIds[subId] = sessionId;
        session.syncSubscriptionId = subId;
        if (subId != prevSubId) {
          session.lastSyncedServerFrameSeq = 0;
        }
      }
      final frameMap = _asMap(responseObj['frame']);
      if (frameMap != null && frameMap.isNotEmpty) {
        final frame = TerminalSyncFrameData.fromMap(frameMap);
        final subChanged =
            subId != null && subId.isNotEmpty && subId != prevSubId;
        if (!keepSubscribed ||
            subChanged ||
            frame.frameSeq == 0 ||
            frame.frameSeq > session.lastSyncedServerFrameSeq) {
          session.applyTerminalSyncFrame(frame, snapshot: snapshot);
          if (frame.frameSeq > 0 && session.syncSubscriptionId != null) {
            session.lastSyncedServerFrameSeq = frame.frameSeq;
          }
        }
      }
      session.hasInputLease = _attachGrantsInputLease(syncRes);
      final hasLiveSubscription =
          (keepSubscribed && subId != null && subId.isNotEmpty) ||
          _subscriptionIds.containsValue(sessionId);
      if (!_disposed &&
          mounted &&
          hasLiveSubscription &&
          session.status != 'attached' &&
          session.status != 'loading') {
        setState(() {
          session.status = 'attached';
          session.statusColor = const Color(0xff7fd1c7);
        });
      }
      if (session.hasInputLease) {
        await _flushPendingInput(session, sessionId);
      }
    } on TriageAuthException {
      _routeStaleAuthFailure(acquireGeneration);
    } catch (e) {
      if (isUnsupportedTerminalSyncError(e) &&
          !_isStale(acquireGeneration) &&
          _sessions.contains(session)) {
        if (!_disposed && mounted) {
          setState(session.markUnsupportedSyncDaemon);
        } else {
          session.markUnsupportedSyncDaemon();
        }
        return;
      }
      debugPrint('Input lease sync failed for $sessionId: $e');
    } finally {
      _leaseAcquisitionClaims.release(sessionId, acquireAttempt);
    }
  }

  /// Sends the session's buffered pending input via [PendingInputSender],
  /// which owns single-flight and the delivery outcome: denied bytes are
  /// the daemon's to flush (it parked them), other failures keep the
  /// client copy buffered for the next acquire.
  Future<void> _flushPendingInput(SessionVm session, String sessionId) async {
    if (!_isClientConnected || session.isExited) return;
    final outcome = await _pendingSender.flush(
      sessionId,
      send: (bytes) => _client.writeInput(
        sessionId: sessionId,
        clientId: _clientId,
        bytes: bytes,
      ),
      isLeaseDenial: (error) => _leaseErrorSessionId('$error') == sessionId,
    );
    switch (outcome) {
      case PendingFlushOutcome.deniedByDaemon:
        // The daemon parked the denied bytes and will flush them on
        // re-acquire; our copy is already dropped. Clear the stale flag
        // so the next keystroke goes through the acquire path again.
        session.hasInputLease = false;
        debugPrint(
          'Buffered input for $sessionId denied; daemon parked it for '
          're-acquire',
        );
      case PendingFlushOutcome.failed:
        // Clear the lease flag so the next keystroke routes through
        // acquire-and-flush instead of bypassing the unsent prefix.
        session.hasInputLease = false;
        debugPrint(
          'Flushing buffered input failed for $sessionId; '
          'keeping the bytes buffered',
        );
      case PendingFlushOutcome.sent:
      case PendingFlushOutcome.nothingPending:
      case PendingFlushOutcome.alreadyInFlight:
        break;
    }
  }

  /// Whether an attach response reports this client as the live session's
  /// input lease holder. Observing attaches never claim the lease (only a
  /// keystroke does), so the flag follows the daemon's current holder instead
  /// of assuming the attach just granted it: assuming otherwise writes under a
  /// lease held elsewhere, and the daemon drops those bytes.
  bool _attachGrantsInputLease(Map<String, dynamic>? attachRes) =>
      attachGrantsInputLease(attachRes, _clientId);

  String? _leaseErrorSessionId(String message) => leaseErrorSessionId(message);

  bool _isEncodedMouseReportBytes(List<int> bytes) {
    if (bytes.length < 6 || bytes[0] != 0x1b || bytes[1] != 0x5b) {
      return false;
    }
    try {
      return isTerminalMouseReport(utf8.decode(bytes));
    } on FormatException {
      return false;
    }
  }

  bool _isFocusReportBytes(List<int> bytes) {
    return bytes.length == 3 &&
        bytes[0] == 0x1b &&
        bytes[1] == 0x5b &&
        (bytes[2] == 0x49 || bytes[2] == 0x4f);
  }

  bool _isUnpressedMouseHoverBytes(List<int> bytes) {
    if (bytes.length < 6 || bytes[0] != 0x1b || bytes[1] != 0x5b) {
      return false;
    }
    try {
      return isUnpressedTerminalMouseHover(utf8.decode(bytes));
    } on FormatException {
      return false;
    }
  }

  void _sendRemoteSessionInput(
    SessionVm session,
    String sessionId,
    List<int> bytes,
  ) {
    final isFocusReport = _isFocusReportBytes(bytes);
    if (isFocusReport && (!session.hasInputLease || !_client.isConnected)) {
      // Passive observers must not claim the input lease or replay stale
      // focus transitions when local routes or windows focus and blur.
      return;
    }
    final isMouseReport = _isEncodedMouseReportBytes(bytes);
    if (isMouseReport &&
        (!_client.isConnected ||
            (!session.hasInputLease && _isUnpressedMouseHoverBytes(bytes)))) {
      return;
    }
    if (!isMouseReport &&
        !isFocusReport &&
        !session.refitInFlight &&
        _clientForeground &&
        _selectedIndex >= 0 &&
        _selectedIndex < _sessions.length &&
        identical(session, _selectedSession) &&
        (session.hostSizeDriftedFromOwnFit ||
            _selectedSessionGridDriftedFromHost())) {
      _refitActiveSession();
    }
    if (!session.hasInputLease ||
        !_client.isConnected ||
        _pendingInput.hasPending(sessionId)) {
      // Buffer input so keystrokes are never dropped while acquiring the
      // lease or while the socket is down, and so live keystrokes typed
      // while a pending flush is still in flight queue behind the older
      // buffered bytes instead of overtaking them on the wire. Only the
      // excess past the cap drops; the fitting prefix is kept, mirroring
      // the daemon's parked-input cap.
      final dropped = _pendingInput.add(sessionId, bytes);
      if (dropped > 0) {
        debugPrint(
          'Dropping $dropped input bytes for $sessionId: pending buffer full',
        );
      }
      if (session.hasInputLease && _client.isConnected) {
        unawaited(_flushPendingInput(session, sessionId));
      } else {
        // No-ops while offline (its own guard returns first); the reconnect
        // path below flushes proactively, and the next keystroke retries.
        unawaited(_acquireInputLeaseAndFlush(session, sessionId));
      }
    } else {
      _client
          .writeInput(sessionId: sessionId, clientId: _clientId, bytes: bytes)
          .catchError((error) {
            if (!_client.isConnected) {
              _markRemoteSessionDisconnected(session);
            }
          });
    }
  }

  Duration _nextReconnectDelay() {
    final seconds = 1 << _reconnectAttempt.clamp(0, 4);
    _reconnectAttempt += 1;
    return Duration(seconds: seconds);
  }

  /// Reconnect immediately when the app comes back to the foreground.
  ///
  /// Backgrounding drops the socket, and `_scheduleReconnect` then sits on an
  /// exponential backoff (1, 2, 4, 8, 16s). Without this, returning to the app
  /// waits out whatever delay had accrued while we were away — which is what
  /// made re-attaching take seconds even on a fast network. A user-initiated
  /// resume is a fresh start, not a failed retry, so the attempt counter resets.
  void _reconnectNowOnResume() {
    if (_disposed || !_clientInitialized || _client.isConnected) return;
    if (_isConnecting) {
      // A connect is already racing; let it finish rather than tearing it down.
      // Still clear the accrued backoff, so that if it fails we retry at once
      // instead of waiting out a delay that piled up while the app was away —
      // dropping the resume outright is what left it stalling for seconds.
      _reconnectAttempt = 0;
      return;
    }
    _reconnectTimer?.cancel();
    _reconnectTimer = null;
    _reconnectAttempt = 0;
    unawaited(_connectWebSocket(isReconnect: true));
  }

  /// [afterFailedAttempt] when the caller has just *seen* a connect fail. The
  /// pairing guard below assumes `_needsPairing` implies a working socket the
  /// user is pairing over — true only while `hello` is succeeding. If `hello`
  /// itself failed, the socket is open but useless, and honouring that guard
  /// would leave the app with no connection, no pending timer, and nothing to
  /// retry: a dead end on the pairing screen.
  void _scheduleReconnect({bool afterFailedAttempt = false}) {
    if (_disposed ||
        (!afterFailedAttempt && _needsPairing && _client.isConnected) ||
        _reconnectTimer?.isActive == true) {
      return;
    }

    final delay = _nextReconnectDelay();
    setState(() {
      _connectionStatus = 'Reconnecting...';
      _connectionStatusColor = const Color(0xffffc857);
      _markAttachedSessionsDisconnected();
    });
    _reconnectTimer = Timer(delay, () {
      _reconnectTimer = null;
      if (_disposed) return;
      // A retry only wants *a* connection, and an attempt already in flight is
      // one — so let it finish instead of queueing a replay that would tear it
      // back down on success. Dropping this is safe because that attempt is
      // bounded (connect/request/close all have deadlines) and its own failure
      // path schedules the next retry.
      if (_isConnecting) return;
      _connectWebSocket(isReconnect: true);
    });
  }

  /// Polls daemon disk stats for the free-space line while this connection
  /// lives. Guarded by generation and server id like the connect itself, so a
  /// tick that lands after a switch or reconnect never writes the new
  /// connection's reading with the old daemon's.
  void _startDaemonStatsPolling(int generation, String serverId) {
    _daemonStatsTimer?.cancel();
    _daemonStatsTimer = Timer.periodic(_daemonStatsPollInterval, (_) async {
      if (_disposed ||
          generation != _connectGeneration ||
          serverId != _activeServerId ||
          !_clientInitialized ||
          !_client.isConnected) {
        return;
      }
      final stats = await _client.getDaemonStats();
      // No `_clientInitialized` term: the flag flips false only inside
      // teardown, after the generation bump, so the generation check above
      // already subsumes it. `isConnected` is the load-bearing term here.
      if (_disposed ||
          !mounted ||
          generation != _connectGeneration ||
          serverId != _activeServerId ||
          !_client.isConnected ||
          !isUsableDaemonStats(stats)) {
        return;
      }
      // Merge per leg so a transient unknown on one probe (0/0 disk, zero-delta
      // CPU, or failed battery read) keeps its last good reading rather than
      // flickering that line or segment out.
      setState(() => _daemonStats = mergeDaemonStats(_daemonStats, stats!));
    });
  }

  void _stopDaemonStatsPolling() {
    _daemonStatsTimer?.cancel();
    _daemonStatsTimer = null;
  }

  /// Anti-entropy for the rail: lifecycle pushes are fire-and-forget with no
  /// replay, so any miss (a gap the client never noticed, a tab that predates
  /// a handler) leaves rows stale until the next reconnect. Once a minute,
  /// diff the rail against the daemon's list and replay the delta through
  /// the same application paths as the pushes, so a missed push heals
  /// without a refresh. Guarded by generation and server id like the stats
  /// poll, so a tick landing after a switch never files one daemon's
  /// sessions onto another's rail.
  void _startRailReconcile(int generation, String serverId) {
    _railReconcileTimer?.cancel();
    _railReconcileTimer = Timer.periodic(_railReconcileInterval, (_) async {
      if (_disposed ||
          _railReconcileInFlightGeneration != null ||
          _needsPairing ||
          generation != _connectGeneration ||
          serverId != _activeServerId ||
          serverId != _sessionsServerId ||
          !_clientInitialized ||
          !_client.isConnected) {
        return;
      }
      await _reconcileRail(generation, serverId);
    });
  }

  void _stopRailReconcile() {
    _railReconcileTimer?.cancel();
    _railReconcileTimer = null;
    _railReconcileInFlightGeneration = null;
  }

  Future<void> _reconcileRail(int generation, String serverId) async {
    if (_railReconcileInFlightGeneration != null) return;
    _railReconcileInFlightGeneration = generation;
    bool stale() =>
        _disposed ||
        _needsPairing ||
        generation != _connectGeneration ||
        serverId != _activeServerId ||
        serverId != _sessionsServerId ||
        !_client.isConnected;
    try {
      List<String> ids;
      try {
        ids = await _client.listSessions();
      } catch (_) {
        return;
      }
      if (stale()) return;
      final live = ids.toSet();
      final known = <String>{};
      for (final s in _sessions) {
        final sid = s.remoteSessionId;
        if (sid != null) known.add(sid);
      }
      // Removals first: a replaced row keeps its slot when the add lands.
      for (final sid in known.difference(live)) {
        _applySessionTerminated(sid);
      }
      final added = live.difference(known);
      if (added.isNotEmpty) {
        // One batch fetch for the rows' first paint, shaped like the push the
        // application path expects. The bulk response carries no cwd; live cwd
        // arrives via push, as on the connect-time load.
        final contexts = await _fetchSessionContexts();
        if (stale()) return;
        for (final sid in added) {
          final ctx = contexts[sid];
          _applySessionStarted({
            'session_id': sid,
            'repository_root': ctx?.repositoryRoot,
            'worktree_root': ctx?.worktreeRoot,
            'branch': ctx?.branch,
            'last_input_ms': ctx?.lastInputMs,
            'last_activity_ms': ctx?.lastActivityMs,
          }, sid);
        }
      }
      // Labels: once connected (after `_loadDaemonSessions` or
      // `_restoreCustomLabels` has seeded any initial local-only labels to an
      // empty daemon), a non-null `getRailLayout` response is authoritative for
      // both label updates and label clears. A null return means the RPC failed
      // or the daemon predates layouts, so skip label changes on that tick.
      if (_chatOpen && !stale()) {
        unawaited(_refreshChatMembers(generation));
      }
      final RailLayoutRecord? layout;
      try {
        layout = await _client.getRailLayout();
      } catch (_) {
        return;
      }
      if (stale() || layout == null) return;
      final daemonLabels = layout.customLabels;
      for (final entry in daemonLabels.entries) {
        if (_lookupCustomLabel(entry.key) != entry.value) {
          _applyCustomLabelUpdated(entry.key, entry.value);
        }
      }
      for (final key in _customLabels.keys.toList()) {
        final sid = key.startsWith('triage / ')
            ? key.substring('triage / '.length)
            : key;
        if (!daemonLabels.containsKey(sid)) {
          _applyCustomLabelUpdated(sid, null);
        }
      }
    } finally {
      if (_railReconcileInFlightGeneration == generation) {
        _railReconcileInFlightGeneration = null;
      }
    }
  }

  /// Probes socket liveness with a cheap `hello` while this connection
  /// lives. A failed beat alone (timeout, not auth: an unauthenticated
  /// hello still answers) only tears the socket down through the close
  /// path when no frame of any kind has arrived for
  /// [_heartbeatSilenceTolerance]: the beat's job is to solicit traffic
  /// when idle, and any inbound traffic is the liveness proof, not the
  /// beat itself. Guarded like the stats poller, plus foreground (a
  /// throttled background timer must not destroy a connection nobody is
  /// watching) and pairing (nothing to prove before auth).
  void _startHeartbeat(int generation) {
    _heartbeatTimer?.cancel();
    _heartbeatTimer = Timer.periodic(_heartbeatInterval, (_) async {
      if (_disposed ||
          generation != _connectGeneration ||
          !_clientInitialized ||
          !_client.isConnected ||
          _needsPairing ||
          !_clientForeground) {
        return;
      }
      try {
        await _client.hello(clientId: _clientId, token: _bearerToken);
      } catch (e) {
        // Guards are re-checked at failure time (inside the decision):
        // the beat may have started in the foreground and failed only
        // after an up-to-10s timeout, by which time the app can be
        // backgrounded; tearing down then discards exactly what the
        // foreground/pairing guards protect.
        final action = heartbeatFailureAction(
          disposedOrStale: _disposed || generation != _connectGeneration,
          needsPairing: _needsPairing,
          clientForeground: _clientForeground,
          connected: _client.isConnected,
          millisSinceLastInbound: _client.millisSinceLastInbound,
          tolerance: _heartbeatSilenceTolerance,
        );
        switch (action) {
          case HeartbeatFailureAction.ignore:
            return;
          case HeartbeatFailureAction.keepSocket:
            debugPrint(
              'Heartbeat failed but the socket carried traffic recently; '
              'keeping it: $e',
            );
            return;
          case HeartbeatFailureAction.teardown:
            break;
        }
        debugPrint(
          'Heartbeat failed with no inbound traffic for '
          '${_heartbeatSilenceTolerance.inSeconds}s; tearing down: $e',
        );
        try {
          await _client.disconnect();
        } catch (_) {}
        _onWebSocketClosed(generation);
      }
    });
  }

  void _stopHeartbeat() {
    _heartbeatTimer?.cancel();
    _heartbeatTimer = null;
  }

  Future<void> _connectWebSocket({bool isReconnect = false}) async {
    if (_disposed) return;
    // Nothing to dial. Without this, a connect raised while the connection
    // screen is up — the resume/wake path, a retry timer — would fall back to
    // the page-origin URI and pair against a localhost daemon the user never
    // added. Web has no such screen: its daemon is the page origin.
    if (widget.client == null && !kIsWeb && _activeServer == null) return;
    if (_isConnecting) {
      // A connect is already in flight, and it cannot serve this caller: the
      // ones that reach here want a *different* connection (a new daemon
      // address, a token that just rotated), not merely any connection — the
      // retry timer, which does want merely any, returns before calling us.
      // So record the request and replay it once the attempt settles, rather
      // than dropping it and silently staying on the old daemon.
      _reconnectRequested = true;
      return;
    }
    _isConnecting = true;
    _reconnectTimer?.cancel();
    _reconnectTimer = null;
    _stopDaemonStatsPolling();
    _stopRailReconcile();
    _stopHeartbeat();
    final generation = ++_connectGeneration;
    if (_clientInitialized) {
      final subscription = _websocketSubscription;
      _websocketSubscription = null;
      try {
        await subscription?.cancel().timeout(const Duration(milliseconds: 250));
      } catch (_) {}
      try {
        await _client.disconnect();
      } catch (_) {}
    }
    _subscriptionIds.clear();
    for (final c in _inFlightRefreshDone.values) {
      if (!c.isCompleted) c.complete();
    }
    _inFlightRefreshDone.clear();
    // Leases are daemon-side: a reconnected daemon may have dropped them, and
    // a stale `true` bypasses the buffer-and-acquire path and drops input.
    // Re-acquired on the next keystroke; select and refresh only resync the
    // flag from the daemon's current holder.
    for (final s in _sessions) {
      s.hasInputLease = false;
      s.syncSubscriptionId = null;
      s.lastSyncedServerFrameSeq = 0;
    }

    // Disposed, or superseded by a newer generation — which then owns
    // `_isConnecting` (and the replay hook in its own `finally`). Clearing the
    // flag here would let a third connect start alongside the live one.
    if (_disposed || generation != _connectGeneration) {
      return;
    }

    // The attempt commits to an address and a token here. Anything requested
    // before this point is already served by it — it re-reads both — so only a
    // request arriving from now on needs a connection of its own. Clearing the
    // flag exactly here is what makes "requested" mean "not yet served", with no
    // need to compare what changed afterwards.
    _reconnectRequested = false;

    // Read the server, its token, and its address together, with no await in
    // between, so an attempt can never pair one daemon's token with another's
    // address. Reading the token earlier — before the disconnect above — let a
    // switch land in the gap and leave the attempt with a mixed identity.
    final serverId = _activeServerId;
    _refreshBearerTokenFromStorage();
    final client = widget.client ?? TriageWebSocketClient(_activeDaemonUri);
    _client = client;
    _clientInitialized = true;

    setState(() {
      _connectionStatus = 'Connecting...';
      _connectionStatusColor = const Color(0xffffc857);
      // The hello handshake re-seeds this; until then the previous daemon's
      // reading (if any) must not linger under the new status.
      _daemonStats = null;
      _chatLoading = false;
    });

    try {
      await _client.connect();

      // A switch that landed mid-attempt retires it: this socket is open to the
      // daemon we just left. Bailing is safe — the switch set
      // `_reconnectRequested`, so the `finally` replays against the new server.
      if (_disposed ||
          generation != _connectGeneration ||
          serverId != _activeServerId) {
        // Disconnect the client *this* generation opened, not `_client` — a
        // newer generation may already have replaced the field, and tearing
        // down its fresh connection would kill the live one.
        await client.disconnect();
        return;
      }

      _websocketSubscription = _client.events.listen(
        _onWebSocketEvent,
        onError: (error) => _onWebSocketError(error, generation),
        onDone: () => _onWebSocketClosed(generation),
      );

      final helloRes = await _client.hello(
        clientId: _clientId,
        token: _bearerToken,
      );
      final authenticated = helloRes['authenticated'] as bool? ?? false;
      _tailscalePairingAvailable =
          helloRes['tailscale_pairing_available'] == true;

      if (_disposed ||
          generation != _connectGeneration ||
          serverId != _activeServerId) {
        return;
      }

      if (!authenticated) {
        if (_pairingAlreadyShownFor(generation)) return;
        await _showPairingChallenge(generation, serverId);
        return;
      }

      setState(() {
        _needsPairing = false;
        _pairingChallengeLoading = false;
        _pairingChallengeError = null;
        _connectionStatus = 'Connected to Daemon';
        _connectionStatusColor = const Color(0xff7fd1c7);
        _daemonStats = daemonStatsFromResponse(helloRes);
      });
      _startDaemonStatsPolling(generation, serverId);
      _startHeartbeat(generation);

      await _loadDaemonSessions();
      if (_disposed ||
          _needsPairing ||
          generation != _connectGeneration ||
          serverId != _activeServerId ||
          !_client.isConnected) {
        return;
      }
      _startRailReconcile(generation, serverId);
      _reconnectAttempt = 0;
      if (kIsWeb && !_disposed && _sessions.isNotEmpty) {
        WidgetsBinding.instance.addPostFrameCallback((_) {
          if (!_disposed &&
              generation == _connectGeneration &&
              serverId == _activeServerId &&
              _client.isConnected) {
            _fitOrReclaimActiveSessionOnWeb();
          }
        });
      }
    } catch (e) {
      if (_disposed ||
          generation != _connectGeneration ||
          serverId != _activeServerId) {
        return;
      }
      // A rejected token never recovers by retrying, so re-pair instead of
      // falling into the reconnect backoff.
      if (e is TriageAuthException) {
        if (_pairingAlreadyShownFor(generation)) return;
        await _showPairingChallenge(generation, serverId);
      } else {
        setState(() {
          _connectionStatus = isReconnect
              ? 'Reconnect Failed'
              : 'Offline (Local Mock)';
          _connectionStatusColor = const Color(0xff7f8b8d);
          _markAttachedSessionsDisconnected();
        });
        // A queued request is replayed immediately by the `finally`, so don't
        // also burn a backoff step on a delay that would just be cancelled.
        if (!_reconnectRequested) _scheduleReconnect(afterFailedAttempt: true);
      }
    } finally {
      if (generation == _connectGeneration) {
        _isConnecting = false;
        if (_reconnectRequested && !_disposed) {
          _reconnectRequested = false;
          unawaited(_connectWebSocket(isReconnect: true));
        }
      }
    }
  }

  /// True when a challenge is already showing for [generation]: a racing
  /// probe paired it first, and refiring would burn a single-use code.
  bool _pairingAlreadyShownFor(int generation) =>
      _needsPairing && _pairingGeneration == generation;

  /// Drops the token [serverId] rejected and asks that daemon for a fresh
  /// pairing challenge.
  ///
  /// The token cleared is the one the *attempt* used, not whichever server is
  /// active by the time this runs — clearing by "current" would let an attempt
  /// against the daemon we just left un-pair the one we just switched to.
  Future<void> _showPairingChallenge(int generation, String serverId) async {
    clearTokenFor(serverId);
    if (_disposed ||
        generation != _connectGeneration ||
        serverId != _activeServerId) {
      return;
    }
    // After the guard: the in-memory token belongs to the active daemon, and
    // a stale caller must not wipe it.
    _bearerToken = null;
    _pairingGeneration = generation;

    setState(() {
      _needsPairing = true;
      _pairingChallengeLoading = true;
      _pairingChallengeError = null;
      _connectionStatus = 'Awaiting Pairing';
      _connectionStatusColor = const Color(0xffffc857);
    });

    if (_tailscalePairingAvailable) {
      await _pairViaTailscale(generation, serverId);
      return;
    }
    await _requestPairingChallenge(generation: generation);
  }

  /// Pairs by Tailscale identity: the daemon whoises this connection's peer
  /// and mints a token for allowlisted tailnet users — no code, no PIN.
  /// Attempted automatically on the pairing screen when the daemon
  /// advertises it; failures surface with a retry affordance. There is no
  /// code fallback: a daemon that advertises this refuses device codes.
  Future<void> _pairViaTailscale(int generation, String serverId) async {
    if (_disposed ||
        generation != _connectGeneration ||
        serverId != _activeServerId) {
      return;
    }
    if (!_client.isConnected) {
      setState(() {
        _pairingChallengeLoading = false;
        _pairingChallengeError =
            'Connection closed before Tailscale pairing could complete.';
      });
      _scheduleReconnect();
      return;
    }

    setState(() {
      _pairingChallengeLoading = true;
      _pairingChallengeError = null;
    });

    final String token;
    try {
      token = (await _client.pairViaTailscale(clientId: _clientId)).trim();
      if (token.isEmpty) {
        throw Exception('Server $serverId returned empty pairing token');
      }
    } catch (e) {
      if (_disposed || generation != _connectGeneration) return;
      setState(() {
        _pairingChallengeLoading = false;
        _pairingChallengeError = e.toString().replaceFirst('Exception: ', '');
      });
      return;
    }
    // Same store-before-guard ordering as the PIN flow: the token belongs to
    // the captured daemon even if the user switched away mid-attempt.
    persistClientId(_clientId);
    persistTokenFor(serverId, token);
    if (_disposed || serverId != _activeServerId) return;

    setState(() {
      _bearerToken = token;
      _storageBackedClientId = retrieveClientId() == _clientId;
      _pairingChallengeError = null;
    });
    _reconnectAttempt = 0;
    _isConnecting = false;
    await _connectWebSocket();
  }

  /// Re-checks the current token after a stale-context 401, pairing only when
  /// the current daemon confirms the rejection.
  ///
  /// A load that straddles a reconnect re-reads the mutable [_client] per
  /// await, so its RPCs can land on the new daemon after that generation's
  /// hello passed; dropping the result as stale would then swallow a genuine
  /// current-daemon 401 with no other trigger to re-pair. The hello probe
  /// closes that window without reopening the wipe the staleness guard
  /// fixes: pairing fires only when the current daemon rejects the current
  /// token, and the challenge call below re-reads the generation and server
  /// synchronously with the call, so no await can slip a switch between the
  /// check and the clear.
  Future<void> _revalidateTokenAndMaybePair() async {
    if (_disposed || _needsPairing || !_client.isConnected) return;
    final generation = _connectGeneration;
    final token = _bearerToken;
    debugPrint('Stale-context 401: revalidating the current token.');
    try {
      final helloRes = await _client.hello(clientId: _clientId, token: token);
      if (helloRes['authenticated'] as bool? ?? false) return;
    } on TriageAuthException {
      // Fall through to pairing below.
    } catch (e) {
      // Transport failure, not auth: the reconnect path owns it.
      debugPrint('Token revalidation failed (transport): $e');
      return;
    }
    if (_isStale(generation) || _needsPairing || token != _bearerToken) return;
    unawaited(_showPairingChallenge(_connectGeneration, _activeServerId));
  }

  Future<void> _requestPairingChallenge({int? generation}) async {
    if (_disposed || (generation != null && generation != _connectGeneration)) {
      return;
    }

    if (!_client.isConnected) {
      setState(() {
        _pairingChallengeLoading = false;
        _pairingChallengeError = 'Connection closed before the pairing challenge could be requested.';
      });
      _scheduleReconnect();
      return;
    }

    setState(() {
      _pairingChallengeLoading = true;
      _pairingChallengeError = null;
      // Drop the prior challenge so a refresh renders the loading spinner
      // instead of the previous device code. The build shows the spinner only
      // while the code is null.
      _pairingDeviceCode = null;
      _pairingExpiresAt = null;
    });

    try {
      final challenge = await _client.pairingChallenge(clientId: _clientId);
      if (_disposed ||
          (generation != null && generation != _connectGeneration)) {
        return;
      }

      final expiresAtSeconds = challenge['expires_at'];
      setState(() {
        _pairingDeviceCode = challenge['device_code']?.toString();
        _pairingExpiresAt = expiresAtSeconds is int
            ? DateTime.fromMillisecondsSinceEpoch(
                expiresAtSeconds * 1000,
                isUtc: true,
              ).toLocal()
            : null;
        _pairingChallengeLoading = false;
      });
    } catch (e) {
      if (_disposed ||
          (generation != null && generation != _connectGeneration)) {
        return;
      }
      setState(() {
        _pairingChallengeLoading = false;
        _pairingChallengeError = e.toString().replaceFirst('Exception: ', '');
      });
    }
  }

  Future<void> _onPairRequested(String pin) async {
    // The daemon being paired with, captured before the round trip: the token it
    // returns is *its* token, and storing it under whatever server is active by
    // the time the PIN clears would file it against the wrong daemon.
    final serverId = _activeServerId;
    final String token;
    try {
      // Trim at ingress: a whitespace-only token must fail the empty check
      // instead of persisting. The empty check throws inside the try so the
      // consumed single-use challenge refreshes like any other pair failure,
      // instead of stranding a dead code on screen.
      token = (await _client.pair(code: pin, clientId: _clientId)).trim();
      if (token.isEmpty) {
        throw Exception('Server $serverId returned empty pairing token');
      }
    } catch (_) {
      // Best effort: a refresh failure here must not mask the pair error.
      try {
        await _requestPairingChallenge();
      } catch (e, stack) {
        debugPrint('Pairing challenge refresh failed: $e\n$stack');
      }
      rethrow;
    }
    // Store the token before the switched-away guard. It is keyed by the
    // captured serverId, so it belongs to *that* daemon no matter which one is
    // active now — and pairing with a second daemon must not overwrite the
    // first one's. Discarding it because the user switched away mid-PIN would
    // throw away a valid credential and force a needless re-pair on return, the
    // exact loss this feature removes. persistClientId is device-global.
    persistClientId(_clientId);
    persistTokenFor(serverId, token);
    if (_disposed || serverId != _activeServerId) return;

    setState(() {
      _bearerToken = token;
      _storageBackedClientId = retrieveClientId() == _clientId;
      _pairingChallengeError = null;
    });
    _reconnectAttempt = 0;
    _isConnecting = false;
    await _connectWebSocket();
  }

  Future<void> _loadDaemonSessions() async {
    if (!_client.isConnected) return;

    // Pin the connection this load belongs to. A switch landing mid-load bumps
    // the generation; every state mutation below re-checks it so a load started
    // against the outgoing daemon can't rebuild the rail or seed metadata onto
    // the incoming one — session ids are daemon-local and collide (both have a
    // `main`), so a stale continuation would file A's data under B's session.
    final generation = _connectGeneration;
    try {
      final rawSessionIds = await _client.listSessions();
      // Fetch git context + activity *before* building rows, so the rail's first
      // paint is already grouped by repository and ordered by recency. This used
      // to run after the rail was built, which meant every load painted in
      // daemon order and then visibly rearranged itself once context landed.
      // Fetched together rather than in sequence: each `await` here is a window
      // in which a reconnect can bump the generation and a second load can
      // interleave, so the load path keeps its number of suspension points down.
      final contextsFuture = _fetchSessionContexts();
      final layoutFuture = _client.getRailLayout();
      final contexts = await contextsFuture;
      final layout = await layoutFuture;
      if (_disposed || generation != _connectGeneration) return;

      if (layout != null) {
        final daemonHasPins =
            layout.groupKeys.isNotEmpty || layout.sessionIds.isNotEmpty;
        final daemonHasLabels = layout.customLabels.isNotEmpty;

        if (daemonHasPins) {
          _pins = SessionPins(
            groupKeys: layout.groupKeys,
            sessionIds: layout.sessionIds,
          );
          unawaited(_persistPins(_pins));
        } else if (!_pins.isEmpty) {
          unawaited(
            _client
                .setRailPins(
                  groupKeys: _pins.groupKeys,
                  sessionIds: _pins.sessionIds,
                )
                .catchError((_) {}),
          );
        }

        if (daemonHasLabels) {
          _customLabels = Map.of(layout.customLabels);
          unawaited(_persistCustomLabels());
        } else if (_customLabels.isNotEmpty) {
          _seedCustomLabelsToDaemon(_customLabels);
        }
      }

      // Read from the cache primed when the server resolved; never await prefs
      // on this path. `SharedPreferences.getInstance()` does not complete until
      // its platform channel answers, which stalls the whole load behind it.
      final pins = _pins;
      final groups = _groupSessions(rawSessionIds, contexts, pins);
      final sessionIds = flattenGroups(groups);
      final List<String> failedSessionIds = [];
      // Re-anchor the selection on the *session*, not the slot it used to
      // occupy. The rail's order is now derived from activity, so any reconnect
      // (a network blip, an app resume, an address edit) can legitimately
      // re-sort it; carrying the old index across would attach and display
      // whichever session happened to inherit that position.
      final previouslySelected =
          (_selectedIndex >= 0 && _selectedIndex < _sessions.length)
          ? _sessions[_selectedIndex].remoteSessionId
          : null;
      final reselected = previouslySelected == null
          ? -1
          : sessionIds.indexOf(previouslySelected);
      final targetSelectedIndex = reselected != -1
          ? reselected
          : (_selectedIndex >= sessionIds.length
                ? (sessionIds.isEmpty ? 0 : sessionIds.length - 1)
                : _selectedIndex);

      if (_disposed || generation != _connectGeneration) return;
      // Keep a pane only when it is the *same* daemon's session of that name. A
      // title is `triage / <session id>`, and session ids are daemon-local, so
      // after a switch an identical title is a different machine's session — and
      // reusing its cached terminal would show the old daemon's scrollback.
      final sameServer = _sessionsServerId == _activeServerId;
      final sessionIdsSet = sessionIds.toSet();
      final existingSessionsBySid = <String, SessionVm>{};
      if (sameServer) {
        for (final s in _sessions) {
          final sid = s.remoteSessionId;
          if (sid != null && sessionIdsSet.contains(sid)) {
            existingSessionsBySid[sid] = s;
          } else {
            s.dispose();
            TerminalPane.destroySession(s.title);
            if (sid != null) {
              _pendingInput.forget(sid);
              _pendingEvents.remove(sid);
              _subscriptionIds.removeWhere((_, id) => id == sid);
            }
          }
        }
      } else {
        for (final s in _sessions) {
          s.dispose();
          TerminalPane.destroySession(s.title);
        }
        _pendingInput.clear();
        _pendingEvents.clear();
        _subscriptionIds.clear();
      }
      setState(() {
        _sessionsServerId = _activeServerId;
        _sessions.clear();
        _sessionGroups = groups;
        // `_pins` is deliberately *not* reassigned from the local captured above:
        // a background `_restorePins` may have completed during the awaits since,
        // and writing the stale capture back would silently discard it.
        for (var i = 0; i < sessionIds.length; i++) {
          final sid = sessionIds[i];
          final existing = existingSessionsBySid[sid];
          final SessionVm session;
          if (existing != null) {
            session = existing;
          } else {
            session = _loadingDaemonSession(
              sid,
              loading: i == targetSelectedIndex,
            );
            _setupSessionInputListener(session);
          }
          // Apply the context fetched above so the row renders with its final
          // "repo · worktree" title on the first frame, rather than showing a
          // session-id fallback that swaps out a moment later.
          final entry = contexts[sid];
          if (entry != null) {
            session.applyContext(
              repoRoot: entry.repositoryRoot,
              worktreeRoot: entry.worktreeRoot,
              branch: entry.branch,
              // The bulk response carries no cwd; live cwd arrives via push.
              updateCwd: false,
            );
            // Input recency, not output: a noisy background job must not
            // outrank sessions the user actually types in. 0 (unknown)
            // orders last — except the input-unknown tier still orders by
            // output (see [compareRecencyStamps]), so sessions adopted from
            // a daemon predating input tracking keep a plausible position
            // instead of collapsing to creation order.
            session.lastInteractionMs = entry.lastInputMs;
            session.lastOutputMs = entry.lastActivityMs;
          }
          _sessions.add(session);
        }
        // `targetSelectedIndex` already clamps for a list that shrank, so the
        // old bounds check here is not just redundant: taking its branch
        // discards the session-anchored reselection and leaves the rail
        // highlighting a different row than `_loadDaemonSessionInto` attaches.
        _selectedIndex = targetSelectedIndex;
        if (sessionIds.isEmpty) {
          _connectionStatus = 'Connected to Daemon';
          _connectionStatusColor = const Color(0xff7fd1c7);
        } else {
          _connectionStatus = 'Loading ${sessionIds.length} sessions...';
          _connectionStatusColor = const Color(0xffffc857);
        }
      });

      // Lazy-load: subscribe/attach ONLY the selected session on connect. The
      // rest stay as lightweight rail rows (title + snippet + git context from
      // the list calls) and load on demand when selected. Subscribing to every
      // session at once saturates the single WebSocket and the requests time out
      // over a network link, and only one session is ever shown at a time.
      if (sessionIds.isNotEmpty) {
        final selectedSession = _sessions[targetSelectedIndex];
        final selectedSid = sessionIds[targetSelectedIndex];
        if (!selectedSession.loaded) {
          await _loadDaemonSessionInto(
            selectedSid,
            includeHistory: true,
            failedSessionIds: failedSessionIds,
          );
        } else {
          // A racing select owns the identical unit; skip on claim failure.
          final attempt = _resubscribeClaims.claim(selectedSid, generation);
          if (attempt != null) {
            try {
              await _resubscribeAndRefreshHistory(
                selectedSession,
                selectedSid,
                owningGeneration: generation,
              );
              if (_isStale(generation)) return;
              if (_sessions.contains(selectedSession)) {
                _drainPendingEvents(selectedSid);
              }
            } on TriageAuthException {
              rethrow;
            } catch (e, stack) {
              debugPrint(
                'Failed to reload session $selectedSid on reconnect: '
                '$e\n$stack',
              );
              // As in _loadDaemonSessionInto: a failure that outlived its
              // daemon must not paint the session now sitting under that id.
              // Guarded, not returned: the status block and seed wait below
              // make their own generation checks.
              if (!_isStale(generation) &&
                  _sessions.contains(selectedSession)) {
                failedSessionIds.add(selectedSid);
                if (isUnsupportedTerminalSyncError(e)) {
                  setState(selectedSession.markUnsupportedSyncDaemon);
                } else {
                  setState(() {
                    selectedSession.status = 'load failed';
                    selectedSession.statusColor = const Color(0xffff6b6b);
                  });
                }
              }
            } finally {
              _resubscribeClaims.release(selectedSid, attempt);
            }
          } else {
            debugPrint(
              'Skipping resubscribe for $selectedSid on reconnect: '
              'claim denied',
            );
          }
        }
      }

      // Input typed while the socket was down buffered instead of dropping;
      // flush it now that the selected session is re-attached rather than
      // waiting for the next keystroke. Other sessions flush on select.
      if (!_isStale(generation) &&
          sessionIds.isNotEmpty &&
          targetSelectedIndex >= 0 &&
          targetSelectedIndex < sessionIds.length) {
        final targetSid = sessionIds[targetSelectedIndex];
        final targetVmIndex = _sessions.indexWhere(
          (s) => s.remoteSessionId == targetSid,
        );
        if (targetVmIndex != -1 &&
            !failedSessionIds.contains(targetSid) &&
            _pendingInput.hasPending(targetSid)) {
          unawaited(
            _acquireInputLeaseAndFlush(_sessions[targetVmIndex], targetSid),
          );
        }
      }

      if (!_disposed && generation == _connectGeneration) {
        setState(() {
          final loadedCount = _sessions
              .where((s) => s.isRemote && s.status == 'attached')
              .length;
          if (failedSessionIds.isEmpty) {
            _connectionStatus = 'Connected to Daemon';
            _connectionStatusColor = const Color(0xff7fd1c7);
          } else {
            _connectionStatus =
                'Loaded $loadedCount; failed ${failedSessionIds.join(', ')}';
            _connectionStatusColor = const Color(0xffffc857);
          }
        });
      }

      // Git context is already applied: it was fetched before the rail was
      // built so grouping and titles land on the first frame. Only snippets
      // and judge policies remain, and they are purely additive: a row renders fine without one.
      if (_isStale(generation)) return;
      await Future.wait([
        _seedSessionSnippets(generation),
        _seedSessionJudgePolicies(generation),
        _seedChatState(generation),
        _seedAgentActivity(generation),
      ]);

      // The active session re-syncs to its real width on its first view fit
      // (_onSessionViewFit). Doing it here would use an estimated size, since
      // the terminal view has not laid out yet.
    } on TriageAuthException {
      // The token was rejected while loading (revoked, or bound to a client id
      // this install no longer has). Let it reach `_connectWebSocket`, which
      // routes to pairing. Swallowing it here would strand the app on
      // "Connected to Daemon" with no sessions and no way to re-pair.
      rethrow;
    } catch (_) {
      // Fallback
    }
  }

  void _resetChatState() {
    _chatSeedSeq++;
    _chatMembersSeq++;
    _chatLoadSeq++;
    _chatSearchSeq++;
    _chatPushSeq++;
    _chatMessagePushSeq.clear();
    _chatChannelPushSeq.clear();
    _chatMarkedReadIds.clear();
    _chatOpen = false;
    _chatChannels = const [];
    _chatMembers = const [];
    _chatSelectedChannelId = kActivityFeedChannelId;
    _agentActivityStore.dispatch(const AgentActivityCleared());
    _chatMessages = const [];
    _chatThreadRootId = null;
    _chatThreadMessages = const [];
    _chatSearchResults = null;
    _chatSearchQuery = null;
    _chatComposerDraft = '';
    _chatLoading = false;
    _chatError = null;
  }

  void _closeChatWorkspace() {
    _chatOpen = false;
    _chatSearchSeq++;
    _chatSearchResults = null;
    _chatSearchQuery = null;
  }

  Future<bool> _seedChatState(
    int generation, {
    bool loadSelectedChannel = true,
  }) async {
    if (_disposed ||
        generation != _connectGeneration ||
        !_isClientConnected ||
        _needsPairing) {
      return false;
    }
    final seedSeq = ++_chatSeedSeq;
    final membersSeq = ++_chatMembersSeq;
    final pushSeqAtStart = _chatPushSeq;
    try {
      final results = await Future.wait([
        _client.chatListChannels(),
        _client.chatListMembers(),
      ]);
      if (_disposed ||
          !mounted ||
          generation != _connectGeneration ||
          seedSeq != _chatSeedSeq) {
        return false;
      }
      final rawChannels = results[0];
      final rawMembers = results[1];
      var channels = rawChannels.map(ChatChannelVm.fromJson).toList();
      final members = rawMembers.map(ChatMemberVm.fromJson).toList();
      setState(() {
        if (_chatPushSeq != pushSeqAtStart) {
          final newerById = <String, ChatChannelVm>{
            for (final live in _chatChannels)
              if ((_chatChannelPushSeq[live.id] ?? 0) > pushSeqAtStart)
                live.id: live,
          };
          if (newerById.isNotEmpty) {
            channels = [
              for (final ch in channels) newerById.remove(ch.id) ?? ch,
              ...newerById.values,
            ];
          }
        }
        if (_chatError?.startsWith('Failed to load chat:') == true) {
          _chatError = null;
        }
        _chatChannels = channels;
        if (membersSeq == _chatMembersSeq) {
          _chatMembers = members;
        }
        _pruneChatChannelPushSeq(force: true);
        if (_chatSelectedChannelId != kActivityFeedChannelId &&
            !channels.any((c) => c.id == _chatSelectedChannelId) &&
            channels.isNotEmpty) {
          _switchSelectedChatChannel(channels.first.id);
        }
      });
      if (loadSelectedChannel && _chatOpen) {
        await _loadSelectedChatChannel(markRead: _chatSearchResults == null);
      }
      return true;
    } on TriageAuthException {
      if (_disposed || !mounted) {
        return false;
      }
      if (_chatLoading) {
        setState(() => _chatLoading = false);
      }
      _routeStaleAuthFailure(generation);
      return false;
    } catch (error, stack) {
      if (_disposed ||
          !mounted ||
          generation != _connectGeneration ||
          seedSeq != _chatSeedSeq) {
        return false;
      }
      debugPrint(
        'Chat seed failed (pre-chat daemon or transient): $error\n$stack',
      );
      setState(() {
        _chatLoading = false;
        _chatError = 'Failed to load chat: $error';
      });
      return false;
    }
  }

  Future<void> _refreshChatMembers(int generation) async {
    if (_disposed ||
        !mounted ||
        generation != _connectGeneration ||
        !_isClientConnected ||
        _needsPairing) {
      return;
    }
    final membersSeq = ++_chatMembersSeq;
    try {
      final rawMembers = await _client.chatListMembers();
      if (_disposed ||
          !mounted ||
          generation != _connectGeneration ||
          membersSeq != _chatMembersSeq ||
          _needsPairing) {
        return;
      }
      final members = rawMembers.map(ChatMemberVm.fromJson).toList();
      setState(() {
        _chatMembers = members;
      });
    } on TriageAuthException {
      if (_disposed || !mounted) return;
      _routeStaleAuthFailure(generation);
    } catch (error, stack) {
      debugPrint('Chat members refresh failed: $error\n$stack');
    }
  }

  void _openChatWorkspace() {
    setState(() {
      _chatOpen = true;
      _chatError = null;
    });
    if (!_isClientConnected) return;
    unawaited(_openAndSeedChat(_connectGeneration));
  }

  Future<void> _openAndSeedChat(int generation) async {
    final seeded = await _seedChatState(generation, loadSelectedChannel: false);
    if (!seeded ||
        _disposed ||
        !mounted ||
        generation != _connectGeneration ||
        !_chatOpen) {
      return;
    }
    await _loadSelectedChatChannel(markRead: _chatSearchResults == null);
  }

  Future<void> _runChatAction(
    Future<void> Function(int generation) action,
  ) async {
    if (!_isClientConnected) {
      throw StateError('Not connected to daemon');
    }
    final generation = _connectGeneration;
    try {
      await action(generation);
    } on TriageAuthException {
      if (!_disposed && mounted) {
        _routeStaleAuthFailure(generation);
      }
      rethrow;
    }
  }

  Future<void> _activateReturnedChatChannel(
    Map<String, dynamic> raw,
    int generation,
  ) async {
    if (_disposed || !mounted || generation != _connectGeneration) {
      return;
    }
    final vm = ChatChannelVm.fromJson(raw);
    if (vm.id.isEmpty) {
      throw StateError('Daemon returned an empty channel id');
    }
    setState(() {
      _upsertChatChannel(vm);
      _switchSelectedChatChannel(vm.id);
    });
    final seeded = await _seedChatState(generation, loadSelectedChannel: false);
    if (!seeded ||
        _disposed ||
        !mounted ||
        generation != _connectGeneration ||
        _chatSelectedChannelId != vm.id) {
      return;
    }
    await _loadSelectedChatChannel(markRead: _chatSearchResults == null);
  }

  List<ChatMessageVm> _decodeChatMessages(Map<String, dynamic> resp) {
    final raw = resp['messages'] as List<dynamic>? ?? const [];
    return raw
        .whereType<Map<String, dynamic>>()
        .map(ChatMessageVm.fromJson)
        .toList();
  }

  List<ChatMessageVm> _mergeNewerPushedMessages(
    List<ChatMessageVm> snapshot,
    List<ChatMessageVm> liveList,
    int pushSeqAtStart,
  ) {
    final maxId = snapshot.fold<int>(0, (prev, m) => m.id > prev ? m.id : prev);
    final minId = snapshot.isEmpty
        ? 0
        : snapshot.map((m) => m.id).reduce((a, b) => a < b ? a : b);
    final newerById = <int, ChatMessageVm>{};
    for (final m in liveList) {
      final msgSeq = _chatMessagePushSeq[m.id] ?? 0;
      if ((snapshot.isNotEmpty && m.id > maxId) ||
          (m.id >= minId && msgSeq > pushSeqAtStart)) {
        newerById[m.id] = m;
      }
    }
    if (newerById.isEmpty) return snapshot;
    final merged = <ChatMessageVm>[
      for (final m in snapshot) newerById.remove(m.id) ?? m,
    ];
    if (newerById.isNotEmpty) {
      final trailing = newerById.values.toList()
        ..sort((a, b) => a.id.compareTo(b.id));
      merged.addAll(trailing);
      if (snapshot.isNotEmpty && trailing.first.id < maxId) {
        merged.sort((a, b) => a.id.compareTo(b.id));
      }
    }
    return merged;
  }

  Future<void> _seedAgentActivity(int generation) async {
    if (_disposed ||
        generation != _connectGeneration ||
        !_isClientConnected ||
        _needsPairing) {
      return;
    }
    try {
      final results = await Future.wait([
        _client.listAgentActivity(limit: 200),
        _client.listAgentTelemetry(),
      ]);
      if (_disposed || !mounted || generation != _connectGeneration) {
        return;
      }
      final events = results[0].map(AgentActivityEventVm.fromJson).toList();
      final telemetry = results[1]
          .map(SessionAgentTelemetryVm.fromJson)
          .toList();
      _agentActivityStore.dispatch(
        AgentActivitySeeded(events: events, telemetry: telemetry),
      );
    } on TriageAuthException {
      if (_disposed || !mounted) return;
      _routeStaleAuthFailure(generation);
    } catch (error) {
      // Older daemons predating activity RPCs degrade silently to empty live state.
      debugPrint('Agent activity seed skipped: $error');
    }
  }

  Future<void> _loadSelectedChatChannel({required bool markRead}) async {
    if (!_isClientConnected || _needsPairing) return;
    final generation = _connectGeneration;
    final seq = ++_chatLoadSeq;
    final pushSeqAtStart = _chatPushSeq;
    final targetChannelId = _chatSelectedChannelId;
    if (targetChannelId == kActivityFeedChannelId) {
      if (mounted && _chatLoading) {
        setState(() => _chatLoading = false);
      }
      await _seedAgentActivity(generation);
      return;
    }
    final threadRoot = _chatThreadRootId;
    if (mounted) {
      setState(() {
        _chatLoading = true;
        if (_chatError?.startsWith('Failed to load channel:') == true) {
          _chatError = null;
        }
      });
    }
    try {
      final futures = <Future<Map<String, dynamic>>>[
        _client.chatReadMessages(
          channelId: targetChannelId,
          limit: 100,
          markRead: markRead,
        ),
        if (threadRoot != null)
          _client.chatReadMessages(
            channelId: targetChannelId,
            threadRootId: threadRoot,
            limit: 100,
            markRead: markRead,
          ),
      ];
      final responses = await Future.wait(futures);
      if (_disposed ||
          !mounted ||
          generation != _connectGeneration ||
          seq != _chatLoadSeq ||
          targetChannelId != _chatSelectedChannelId) {
        return;
      }
      final resp = responses[0];
      var msgs = _decodeChatMessages(resp);
      final applyThread =
          threadRoot != null &&
          threadRoot == _chatThreadRootId &&
          responses.length > 1;
      var threadMsgs = applyThread
          ? _decodeChatMessages(responses[1])
          : _chatThreadMessages;
      if (_chatPushSeq != pushSeqAtStart) {
        msgs = _mergeNewerPushedMessages(msgs, _chatMessages, pushSeqAtStart);
        if (applyThread) {
          threadMsgs = _mergeNewerPushedMessages(
            threadMsgs,
            _chatThreadMessages,
            pushSeqAtStart,
          );
        }
      }
      var channelMap = resp['channel'] as Map<String, dynamic>?;
      final threadResp = applyThread ? responses[1] : null;
      final rawLastRead = (resp['last_read_id'] as num?)?.toInt() ?? 0;
      final threadLastRead = threadResp == null
          ? 0
          : (threadResp['last_read_id'] as num?)?.toInt() ?? 0;
      final threadChannelMap = threadResp?['channel'] as Map<String, dynamic>?;
      if (threadChannelMap != null &&
          threadChannelMap.isNotEmpty &&
          threadLastRead >= rawLastRead) {
        channelMap = threadChannelMap;
      }
      setState(() {
        if (_chatError?.startsWith('Failed to load channel:') == true) {
          _chatError = null;
        }
        _chatMessages = msgs;
        if (applyThread) {
          _chatThreadMessages = threadMsgs;
        }
        _pruneChatMessagePushSeq();
        if (channelMap != null && channelMap.isNotEmpty) {
          final updated = ChatChannelVm.fromJson(channelMap);
          if (updated.id.isNotEmpty) {
            if (markRead) {
              // Respect the daemon's `has_unread_other` cursor guard from the thread
              // `chatReadMessages(markRead: true)` response instead of forcing `chatMarkRead`.
              final readUpTo = rawLastRead > threadLastRead
                  ? rawLastRead
                  : threadLastRead;
              final prev = _chatMarkedReadIds[updated.id] ?? 0;
              if (readUpTo > prev) {
                _chatMarkedReadIds[updated.id] = readUpTo;
              }
            }
            if ((_chatChannelPushSeq[updated.id] ?? 0) <= pushSeqAtStart) {
              _upsertChatChannel(updated);
            }
          }
        }
      });
    } on TriageAuthException {
      if (_disposed || !mounted) return;
      _routeStaleAuthFailure(generation);
    } catch (error, stack) {
      debugPrint('Chat channel load failed ($targetChannelId): $error\n$stack');
      if (!_disposed &&
          mounted &&
          generation == _connectGeneration &&
          seq == _chatLoadSeq &&
          targetChannelId == _chatSelectedChannelId &&
          _chatError?.startsWith('Failed to load chat:') != true) {
        setState(() => _chatError = 'Failed to load channel: $error');
      }
    } finally {
      if (!_disposed && mounted && seq == _chatLoadSeq) {
        setState(() => _chatLoading = false);
      }
    }
  }

  void _pruneChatChannelPushSeq({bool force = false}) {
    if (!force && _chatChannelPushSeq.length <= _maxChatPushSeqEntries) {
      return;
    }
    final channelIds = {for (final ch in _chatChannels) ch.id};
    _chatChannelPushSeq.removeWhere((id, _) => !channelIds.contains(id));
    _chatMarkedReadIds.removeWhere((id, _) => !channelIds.contains(id));
    if (_chatChannelPushSeq.length > _maxChatPushSeqEntries) {
      final entries = _chatChannelPushSeq.entries.toList()
        ..sort((a, b) => a.value.compareTo(b.value));
      final excess = entries.length - _maxChatPushSeqEntries;
      for (var i = 0; i < excess; i++) {
        _chatChannelPushSeq.remove(entries[i].key);
      }
    }
  }

  void _pruneChatMessagePushSeq() {
    if (_chatMessagePushSeq.length <= _maxChatPushSeqEntries) return;
    final activeIds = <int>{
      for (final m in _chatMessages) m.id,
      for (final m in _chatThreadMessages) m.id,
    };
    _chatMessagePushSeq.removeWhere((id, _) => !activeIds.contains(id));
    if (_chatMessagePushSeq.length > _maxChatPushSeqEntries) {
      final entries = _chatMessagePushSeq.entries.toList()
        ..sort((a, b) => a.value.compareTo(b.value));
      final excess = entries.length - _maxChatPushSeqEntries;
      for (var i = 0; i < excess; i++) {
        _chatMessagePushSeq.remove(entries[i].key);
      }
    }
  }

  ChatChannelVm _channelWithUnread(
    ChatChannelVm base, {
    required int unreadCount,
    required int unreadMentionCount,
  }) {
    return ChatChannelVm(
      id: base.id,
      name: base.name,
      kind: base.kind,
      topic: base.topic,
      repoRoot: base.repoRoot,
      memberIds: base.memberIds,
      lastMessageId: base.lastMessageId,
      lastActivityMs: base.lastActivityMs,
      unreadCount: unreadCount,
      unreadMentionCount: unreadMentionCount,
      archived: base.archived,
    );
  }

  void _upsertChatChannel(ChatChannelVm updated) {
    final idx = _chatChannels.indexWhere((c) => c.id == updated.id);
    if (idx == -1) {
      _chatChannels = [..._chatChannels, updated];
    } else {
      final next = [..._chatChannels];
      next[idx] = updated;
      _chatChannels = next;
    }
  }

  void _switchSelectedChatChannel(String channelId) {
    _chatSearchSeq++;
    _chatSelectedChannelId = channelId;
    _chatMessages = const [];
    _chatThreadRootId = null;
    _chatThreadMessages = const [];
    _chatSearchResults = null;
    _chatSearchQuery = null;
    _chatError = null;
    _pruneChatMessagePushSeq();
  }

  void _applyChatPush(String type, Map<String, dynamic> payload) {
    if (!mounted) return;
    _chatPushSeq++;
    if (type == 'chat_channel_updated') {
      final chMap = payload['channel'] as Map<String, dynamic>?;
      if (chMap == null) return;
      var ch = ChatChannelVm.fromJson(chMap);
      if (ch.id.isNotEmpty) {
        _chatChannelPushSeq[ch.id] = _chatPushSeq;
        if (_chatOpen &&
            ch.id == _chatSelectedChannelId &&
            (ch.unreadCount > 0 || ch.unreadMentionCount > 0) &&
            ch.lastMessageId <= (_chatMarkedReadIds[ch.id] ?? 0)) {
          ch = _channelWithUnread(ch, unreadCount: 0, unreadMentionCount: 0);
        }
      }
      final hasUnknownMember = ch.memberIds.any(
        (id) => !_chatMembers.any((m) => m.actorId == id),
      );
      setState(() {
        _upsertChatChannel(ch);
        _pruneChatChannelPushSeq();
      });
      if (_chatOpen &&
          hasUnknownMember &&
          _isClientConnected &&
          !_disposed &&
          !_needsPairing) {
        unawaited(_refreshChatMembers(_connectGeneration));
      }
      return;
    }

    if (type != 'chat_message_posted' && type != 'chat_message_updated') {
      return;
    }
    final isNewPost = type == 'chat_message_posted';
    final msgMap = payload['message'] as Map<String, dynamic>?;
    if (msgMap == null) return;
    final msg = ChatMessageVm.fromJson(msgMap);
    _chatMessagePushSeq[msg.id] = _chatPushSeq;

    setState(() {
      if (_chatSearchResults != null) {
        final sIdx = _chatSearchResults!.indexWhere(
          (m) => m.id == msg.id && m.channelId == msg.channelId,
        );
        if (sIdx != -1) {
          final nextSearch = [..._chatSearchResults!];
          nextSearch[sIdx] = msg;
          _chatSearchResults = nextSearch;
        }
      }
      if (msg.channelId == _chatSelectedChannelId) {
        if (msg.threadRootId == null || msg.alsoBroadcastToChannel) {
          final idx = _chatMessages.indexWhere((m) => m.id == msg.id);
          if (idx != -1) {
            final next = [..._chatMessages];
            next[idx] = msg;
            _chatMessages = next;
          } else if (isNewPost) {
            final trimmed = _chatMessages.length >= _maxChatPushSeqEntries
                ? _chatMessages.sublist(
                    _chatMessages.length - (_maxChatPushSeqEntries - 1),
                  )
                : _chatMessages;
            _chatMessages = [...trimmed, msg];
          }
        }
        if (_chatThreadRootId != null &&
            (msg.id == _chatThreadRootId ||
                msg.threadRootId == _chatThreadRootId)) {
          final idx = _chatThreadMessages.indexWhere((m) => m.id == msg.id);
          if (idx != -1) {
            final next = [..._chatThreadMessages];
            next[idx] = msg;
            _chatThreadMessages = next;
          } else if (isNewPost) {
            final trimmed = _chatThreadMessages.length >= _maxChatPushSeqEntries
                ? _chatThreadMessages.sublist(
                    _chatThreadMessages.length - (_maxChatPushSeqEntries - 1),
                  )
                : _chatThreadMessages;
            _chatThreadMessages = [...trimmed, msg];
          }
        }
      }
      _pruneChatMessagePushSeq();
    });

    if (isNewPost && _isClientConnected && !_disposed && !_needsPairing) {
      final authorKnownWithCurrentHandle =
          msg.authorId.isEmpty ||
          _chatMembers.any(
            (m) => m.actorId == msg.authorId && m.handle == msg.authorHandle,
          );
      if (!authorKnownWithCurrentHandle && _chatOpen) {
        unawaited(_refreshChatMembers(_connectGeneration));
      }
    }

    final visibleInCurrentView =
        _chatSearchResults == null &&
        (msg.threadRootId == null ||
            msg.alsoBroadcastToChannel ||
            msg.threadRootId == _chatThreadRootId);
    if (isNewPost &&
        visibleInCurrentView &&
        msg.channelId == _chatSelectedChannelId &&
        _chatOpen &&
        _isClientConnected) {
      final generation = _connectGeneration;
      final channelId = msg.channelId;
      final messageId = msg.id;
      final isThreadOnlyPush =
          msg.threadRootId != null && !msg.alsoBroadcastToChannel;
      final Future<({Map<String, dynamic>? rawChannel, int? daemonCursor})>
      ackFuture = isThreadOnlyPush
          ? _client
                .chatReadMessages(
                  channelId: channelId,
                  threadRootId: msg.threadRootId,
                  afterId: messageId > 0 ? messageId - 1 : 0,
                  limit: 1,
                  markRead: true,
                )
                .then(
                  (resp) => (
                    rawChannel: resp['channel'] as Map<String, dynamic>?,
                    daemonCursor: (resp['last_read_id'] as num?)?.toInt(),
                  ),
                )
          : _client
                .chatMarkRead(channelId: channelId, lastReadId: messageId)
                .then((raw) => (rawChannel: raw, daemonCursor: null));
      unawaited(
        ackFuture.then<void>(
          (ack) {
            if (_disposed ||
                !mounted ||
                generation != _connectGeneration ||
                !_chatOpen ||
                _chatSelectedChannelId != channelId) {
              return;
            }
            final rawChannel = ack.rawChannel;
            if (rawChannel == null || rawChannel.isEmpty) return;
            final ch = ChatChannelVm.fromJson(rawChannel);
            if (ch.id.isEmpty) return;
            final ackedId =
                ack.daemonCursor ??
                ((ch.unreadCount == 0 && ch.lastMessageId > messageId)
                    ? ch.lastMessageId
                    : messageId);
            final prevMarked = _chatMarkedReadIds[ch.id] ?? 0;
            if (ackedId > prevMarked) {
              _chatMarkedReadIds[ch.id] = ackedId;
            }
            setState(() {
              _chatChannelPushSeq[ch.id] = ++_chatPushSeq;
              final idx = _chatChannels.indexWhere((c) => c.id == ch.id);
              if (idx != -1) {
                final existing = _chatChannels[idx];
                if (existing.lastMessageId > messageId) {
                  return;
                }
                if (existing.lastMessageId > ch.lastMessageId) {
                  _upsertChatChannel(
                    _channelWithUnread(
                      existing,
                      unreadCount: ch.unreadCount,
                      unreadMentionCount: ch.unreadMentionCount,
                    ),
                  );
                  return;
                }
              }
              _upsertChatChannel(ch);
            });
          },
          onError: (Object error, StackTrace stack) {
            if (error is TriageAuthException && !_disposed && mounted) {
              _routeStaleAuthFailure(generation);
            } else {
              debugPrint('chatMarkRead failed: $error\n$stack');
            }
          },
        ),
      );
    }
  }

  void _jumpToChatSession(String sessionId) {
    final idx = _sessions.indexWhere(
      (s) => s.remoteSessionId == sessionId || s.sessionId == sessionId,
    );
    if (idx != -1) {
      setState(_closeChatWorkspace);
      _selectSession(idx);
      return;
    }
    ScaffoldMessenger.maybeOf(context)?.showSnackBar(
      SnackBar(
        content: Text(
          'No Triage terminal attached for $sessionId (external or closed session).',
        ),
        duration: const Duration(seconds: 3),
      ),
    );
  }

  Future<void> _seedSessionSnippets(int generation) async {
    try {
      final snippets = await _client.listSessionSnippets();
      if (_disposed || generation != _connectGeneration || snippets.isEmpty) {
        return;
      }
      setState(() {
        for (final session in _sessions) {
          final sid = session.remoteSessionId;
          final entry = sid == null ? null : snippets[sid];
          if (entry != null) {
            session.snippet = entry.snippet;
            session.snippetDetail = entry.detail;
          }
        }
      });
    } catch (_) {
      // Snippets are best-effort metadata; ignore failures.
    }
  }

  Future<void> _seedSessionJudgePolicies(int generation) async {
    try {
      final policies = await _client.listSessionJudgePolicies();
      if (_disposed || generation != _connectGeneration) {
        return;
      }
      setState(() {
        for (final session in _sessions) {
          final sid = session.remoteSessionId;
          final entry = sid == null ? null : policies[sid];
          if (entry != null) {
            session.applyJudgePolicy(
              explicit: entry.explicit,
              effective: entry.effective,
            );
          }
        }
      });
    } catch (_) {
      // Judge policies are best-effort metadata; ignore failures.
    }
  }

  /// Every session's git context and last-output time, fetched before the rail
  /// is built so grouping, ordering, and titles are all correct on first paint.
  ///
  /// Best-effort: a daemon without the request (pre-upgrade) yields an empty map,
  /// which leaves the rail ungrouped and on the daemon's own deterministic order
  /// rather than failing the load.
  ///
  /// Takes no connect generation: the caller re-checks its own on the line after
  /// this returns, which is what makes a stale load harmless. The guard that used
  /// to live here was needed by the `setState`-ing seeder this replaced.
  ///
  /// The one thing it does write is [_railGroupingDegraded], and that is
  /// deliberately left ungenerationed. It records whether this daemon answers the
  /// request at all, which is a property of the connection rather than of any one
  /// load, and it drives no rebuild.
  Future<Map<String, SessionContextRecord>> _fetchSessionContexts() async {
    try {
      final contexts = await _client.listSessionContexts();
      _railGroupingDegraded = false;
      return contexts;
    } catch (error) {
      // Logged rather than swallowed silently: this now drives grouping and
      // ordering, not just titles, and an unreported failure here degrades the
      // rail to ungrouped-and-unordered with nothing to explain why. A silent
      // catch on exactly this call is what hid the missing FlatBuffers request
      // case until someone noticed the rail had no repository context at all.
      debugPrint(
        'list_session_contexts failed; rail will be ungrouped: $error',
      );
      // Remembered, not just logged: without repository context every session
      // collapses into the repo-less group and the rail renders headerless,
      // indistinguishable from a genuine single-repository rail. A drag read in
      // that state would pin a prefix spanning sessions that really belong to
      // different repositories, and the next successful load would hoist each of
      // them to the top of its own group.
      _railGroupingDegraded = true;
      return const {};
    }
  }

  /// Primes [_pins] and [_railSortMode] from this server's stored rail state,
  /// in the background.
  ///
  /// Runs off the load path deliberately, which then reads [_pins] synchronously.
  /// `SharedPreferences.getInstance()` completes only once its platform channel
  /// answers, so awaiting it mid-load stalls the entire session load behind it,
  /// including the selected session's attach.
  ///
  /// Best-effort like the rest of the rail's layout state: a failed read leaves
  /// no pins, which orders everything by activity rather than failing the load.
  Future<void> _restorePins() async {
    // The server can change while the read is in flight; capture the one being
    // read for so a slow read cannot apply one daemon's pins to another's rail.
    final serverId = _activeServerId;
    try {
      final prefs = await SharedPreferences.getInstance();
      if (_disposed || serverId != _activeServerId) return;
      final restored = SessionPins(
        groupKeys: prefs.getStringList(pinnedGroupsPrefKeyFor(serverId)) ?? [],
        sessionIds:
            prefs.getStringList(pinnedSessionsPrefKeyFor(serverId)) ?? [],
      );
      // The sort mode restores on the same read. Assigned before the pins
      // branch so a re-group it triggers already orders by the stored mode.
      final restoredMode =
          prefs.getString(railSortModePrefKeyFor(serverId)) == 'byActivity'
          ? SessionRailSortMode.byActivity
          : SessionRailSortMode.byRepo;
      final modeChanged = restoredMode != _railSortMode;
      _railSortMode = restoredMode;
      // A load that finished while this read was in flight grouped the rail with
      // no pins, so assigning the field alone would leave [_pins] describing a
      // layout [_sessionGroups] does not have. `pinPrefixTo` reads the displayed
      // order and assumes the pinned block already leads it, so the next drag
      // would compute its prefix against the wrong list and drop pins. Re-group
      // instead, without persisting, since this is what storage already says.
      // A restored sort mode re-groups on its own too: local pins may be
      // absent while daemon-supplied pins are active (or none are), and the
      // mode must not wait for a pin change to take effect.
      if (_sessionsServerId == serverId) {
        if (!restored.isEmpty) {
          _applyPins(restored, persist: false, syncToDaemon: false);
        } else if (modeChanged) {
          _applyPins(_pins, persist: false, syncToDaemon: false);
        }
      } else if (_pins.isEmpty) {
        _pins = restored;
      }
    } catch (_) {
      // Pinning is a best-effort convenience; ignore load failures.
    }
  }

  Future<void> _persistPins(SessionPins pins) async {
    final serverId = _activeServerId;
    // The rail keeps accepting drags on the outgoing daemon's tiles until the
    // new session list lands; writing those under this server's key would
    // destroy its real pins and then apply them to sessions they don't name.
    if (_sessionsServerId != serverId) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.setStringList(
        pinnedGroupsPrefKeyFor(serverId),
        pins.groupKeys,
      );
      await prefs.setStringList(
        pinnedSessionsPrefKeyFor(serverId),
        pins.sessionIds,
      );
    } catch (_) {
      // Pinning is a best-effort convenience; ignore persistence failures.
    }
  }

  Future<void> _persistRailSortMode() async {
    final serverId = _activeServerId;
    // Same guard as [_persistPins]: never write the outgoing daemon's tiles'
    // mode under the incoming daemon's key.
    if (_sessionsServerId != serverId) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.setString(
        railSortModePrefKeyFor(serverId),
        _railSortMode == SessionRailSortMode.byActivity
            ? 'byActivity'
            : 'byRepo',
      );
    } catch (_) {
      // Best-effort like the pins; ignore persistence failures.
    }
  }

  Future<void> _clearPinsFor(String serverId) async {
    try {
      final prefs = await SharedPreferences.getInstance();
      await prefs.remove(pinnedGroupsPrefKeyFor(serverId));
      await prefs.remove(pinnedSessionsPrefKeyFor(serverId));
      await prefs.remove(sessionCustomLabelsPrefKeyFor(serverId));
      await prefs.remove(railSortModePrefKeyFor(serverId));
    } catch (_) {
      // Best-effort; ignore removal failures.
    }
  }

  String _keyForSession(SessionVm session) {
    final raw = session.remoteSessionId ?? session.sessionId ?? session.title;
    return raw.startsWith('triage / ')
        ? raw.substring('triage / '.length)
        : raw;
  }

  String? _lookupCustomLabel(String id) =>
      _customLabels[id] ?? _customLabels['triage / $id'];

  void _seedCustomLabelsToDaemon(Map<String, String> labels) {
    for (final entry in labels.entries) {
      var rawId = entry.key;
      if (rawId.startsWith('triage / ')) {
        rawId = rawId.substring('triage / '.length);
      }
      if (rawId.trim().isEmpty) continue;
      unawaited(
        _client
            .setSessionCustomLabel(sessionId: rawId, customLabel: entry.value)
            .catchError((_) {}),
      );
    }
  }

  /// Restores this server's custom session labels in the background and applies
  /// them to any matching sessions currently loaded.
  Future<void> _restoreCustomLabels() async {
    final serverId = _activeServerId;
    try {
      final prefs = await SharedPreferences.getInstance();
      if (_disposed || serverId != _activeServerId) return;
      final raw = prefs.getString(sessionCustomLabelsPrefKeyFor(serverId));
      Map<String, String> labels = {};
      if (raw != null && raw.isNotEmpty) {
        final decoded = jsonDecode(raw);
        if (decoded is Map) {
          labels = {
            for (final entry in decoded.entries)
              if (entry.value != null &&
                  entry.value.toString().trim().isNotEmpty)
                (entry.key.toString().startsWith('triage / ')
                    ? entry.key.toString().substring('triage / '.length)
                    : entry.key.toString()): entry.value
                    .toString()
                    .trim(),
          };
        }
      }
      if (_customLabels.isEmpty) {
        _customLabels = labels;
        for (final session in _sessions) {
          final key = _keyForSession(session);
          session.customLabel = _lookupCustomLabel(key);
        }
        if (labels.isNotEmpty &&
            _sessionsServerId == serverId &&
            _clientInitialized &&
            _client.isConnected &&
            !_needsPairing) {
          _seedCustomLabelsToDaemon(labels);
        }
        if (mounted) setState(() {});
      }
    } catch (_) {
      // Custom labels are a best-effort convenience; ignore load failures.
    }
  }

  Future<void> _persistCustomLabels() async {
    final serverId = _activeServerId;
    if (_sessionsServerId != serverId) return;
    try {
      final prefs = await SharedPreferences.getInstance();
      if (_customLabels.isEmpty) {
        await prefs.remove(sessionCustomLabelsPrefKeyFor(serverId));
      } else {
        await prefs.setString(
          sessionCustomLabelsPrefKeyFor(serverId),
          jsonEncode(_customLabels),
        );
      }
    } catch (_) {
      // Custom labels are a best-effort convenience; ignore persistence failures.
    }
  }

  void _setSessionCustomLabel(SessionVm session, String? label) {
    final key = _keyForSession(session);
    final trimmed = label?.trim();
    _customLabels.remove('triage / $key');
    if (trimmed != null && trimmed.isNotEmpty) {
      session.customLabel = trimmed;
      _customLabels[key] = trimmed;
    } else {
      session.customLabel = null;
      _customLabels.remove(key);
    }
    _persistCustomLabels();
    if (session.remoteSessionId != null &&
        _clientInitialized &&
        _client.isConnected) {
      unawaited(
        _client
            .setSessionCustomLabel(
              sessionId: session.remoteSessionId!,
              customLabel: trimmed != null && trimmed.isNotEmpty
                  ? trimmed
                  : null,
            )
            .catchError((_) {}),
      );
    }
    if (mounted) setState(() {});
  }

  /// The rail's sessions as grouping inputs, read back off the view models so a
  /// re-group after a drag needs no daemon round-trip.
  List<SessionOrderingInput> _orderingInputs() => [
    for (final session in _sessions)
      if (session.remoteSessionId != null)
        SessionOrderingInput(
          sessionId: session.remoteSessionId!,
          repoRoot: session.repoRoot,
          lastInteractionMs: session.lastInteractionMs,
          lastOutputMs: session.lastOutputMs,
        ),
  ];

  /// An activity stamp that ranks above every session currently on the rail.
  ///
  /// Deliberately not a wall-clock reading: these stamps come from the daemon,
  /// and a client whose clock trails the daemon's would produce a "newest" value
  /// that sorts below sessions idle for minutes.
  int _nextLocalActivityStamp() {
    var newest = 0;
    for (final session in _sessions) {
      if (session.lastInteractionMs > newest) {
        newest = session.lastInteractionMs;
      }
    }
    return newest + 1;
  }

  // Re-sort pause after a burst of local interaction. The stamp bump is
  // immediate (every view ranks the touched session first from then on) but
  // the regroup waits, so typing re-ranks without reshuffling the rail on
  // every keystroke.
  static const Duration _activityResortDelay = Duration(seconds: 1);
  Timer? _activityResortTimer;
  // A session context menu is showing. The debounced regroup waits for it:
  // re-sorting now would move the row out from under the open menu.
  bool _contextMenuOpen = false;

  /// Records a local interaction with [session]: it outranks every session
  /// for recency-ordered views, and the rail re-sorts once the burst
  /// settles. Stays local: the next daemon context fetch re-asserts the
  /// daemon's stamps.
  void _noteLocalInteraction(SessionVm session) {
    session.lastInteractionMs = _nextLocalActivityStamp();
    _activityResortTimer?.cancel();
    _activityResortTimer = Timer(_activityResortDelay, _fireActivityResort);
  }

  void _fireActivityResort() {
    _activityResortTimer = null;
    if (_contextMenuOpen) {
      _activityResortTimer = Timer(_activityResortDelay, _fireActivityResort);
      return;
    }
    _regroupRail();
  }

  /// Re-derives the rail's grouping from the sessions as they stand now,
  /// leaving the pins alone.
  ///
  /// Needed wherever a session's repository can change after the rail was built:
  /// membership follows [SessionVm.repoRoot], but the groups are a snapshot, so
  /// assigning the field without this leaves the two disagreeing about which
  /// header a row sits under.
  /// Any drag in progress is cancelled first, which is what the framework asks
  /// for: reordering the rows underneath a live drag leaves it holding an index
  /// into a list that no longer describes them, and `ReorderableList` wraps each
  /// child in a `GlobalKey` that a reorder mid-drag duplicates outright, which
  /// throws. The gesture is lost, which the user can see and simply repeat.
  ///
  /// Holding the re-group until the drop instead would save the gesture, but it
  /// cannot be built on the callbacks offered: `onReorderEnd` fires at
  /// pointer-up, several frames before `onReorderItem` delivers the drop, so a
  /// re-group released there still lands mid-drag; and neither a pointer cancel
  /// nor the list's own `cancelReorder` raises either callback, so a flag cleared
  /// on drag end sticks set and freezes re-grouping for the rest of the session.
  void _regroupRail() {
    if (_disposed || !mounted) return;
    _railListKey.currentState?.cancelReorder();
    // Paired with the cancel above, and the reason [_draggingRailGroup] lives on
    // this state: `cancelReorder` raises neither `onReorderEnd` nor
    // `onReorderItem`, so the drag it just ended would otherwise never clear.
    _draggingRailGroup = null;
    _railDragging = false;
    _applyPins(_pins, persist: false, syncToDaemon: false);
  }

  /// Records that a header drag has begun, so the rail can show the group's rows
  /// travelling with it.
  ///
  /// Row drags set nothing: a row moves alone, and the treatment exists to say
  /// "the rest of this group is coming too", which is only true of a header.
  void _railDragStarted(List<RailItem> items, int index) {
    if (index < 0 || index >= items.length) return;
    final item = items[index];
    final group = item.isHeader ? item.groupKey : null;
    if (_draggingRailGroup == group && _railDragging) return;
    setState(() {
      _draggingRailGroup = group;
      _railDragging = true;
    });
  }

  /// Clears the header-drag treatment. Safe to call when nothing is set, which
  /// it routinely is: every row drag ends here too.
  ///
  /// Only one of the ways a drag can end announces itself: `onReorderEnd`, on a
  /// normal drop. The list's own cancel path, the `cancelReorder` in
  /// [_regroupRail], the `cancelReorder` `didUpdateWidget` runs when the item
  /// count changes, and the rail being unmounted under a held gesture all raise
  /// nothing whatsoever.
  ///
  /// The rail covers them by watching raw pointer up and cancel, which reaches
  /// even the unmounted case: the hit-test path is recorded at pointer-down and
  /// dispatched to without checking that its targets are still in the tree, so
  /// the listener hears the pointer that outlived it. Measured, not assumed; the
  /// obvious-looking clears at the call sites that swap the rail out were
  /// written on the opposite assumption and were dead code.
  void _railDragEnded() {
    // Guarded like the rest of this state's mutators, and with more reason than
    // most: this is the one callback documented above as arriving after its
    // widget has gone.
    if (_disposed || !mounted) return;
    if (_draggingRailGroup == null && !_railDragging) return;
    setState(() {
      _draggingRailGroup = null;
      _railDragging = false;
    });
  }

  /// Whether the rail has collapsed into a single contextless group, which it
  /// renders headerless and so indistinguishable from a genuine single-repository
  /// rail. A drag read in that state would pin a prefix spanning sessions that
  /// really belong to different repositories, and the next successful load would
  /// hoist each of them to the top of its own group.
  ///
  /// Both halves are required. [_railGroupingDegraded] alone stays set until a
  /// context fetch succeeds, but `session_context_updated` pushes also supply
  /// repository roots, and once they have produced a second group the rail is
  /// showing real headers over real groups. Rejecting drags there left the user
  /// with a visibly grouped rail whose gestures silently did nothing, which is
  /// the opposite of what the guard is for.
  bool get _railGroupingIsCollapsed =>
      _railSortMode == SessionRailSortMode.byRepo &&
      _railGroupingDegraded &&
      _sessionGroups.length <= 1;

  /// Groups the rail's sessions for the current [_railSortMode].
  List<SessionGroup> _groupRailSessions(SessionPins pins) =>
      _groupOrderingInputs(_orderingInputs(), pins);

  /// Groups [inputs] for the current [_railSortMode].
  List<SessionGroup> _groupOrderingInputs(
    List<SessionOrderingInput> inputs,
    SessionPins pins,
  ) {
    if (_railSortMode == SessionRailSortMode.byRepo) {
      return groupSessionsByRepo(inputs, pins: pins);
    }
    return flatSessionGroups(inputs, pins: pins);
  }

  /// Re-applies [pins], reordering the rail and keeping the selection on the
  /// same session rather than the same index.
  ///
  /// [persist] is false when the caller is applying pins it just read back from
  /// storage, which has nothing to write.
  void _applyPins(
    SessionPins pins, {
    bool persist = true,
    bool syncToDaemon = true,
  }) {
    final groups = _groupRailSessions(pins);
    final order = flattenGroups(groups);
    final byId = <String, SessionVm>{
      for (final session in _sessions)
        if (session.remoteSessionId != null) session.remoteSessionId!: session,
    };
    final selected = (_selectedIndex >= 0 && _selectedIndex < _sessions.length)
        ? _sessions[_selectedIndex]
        : null;
    final reordered = [
      for (final id in order)
        if (byId[id] != null) byId[id]!,
    ];
    // Local sessions carry no remote id and so never appear in a group; keep
    // them rather than letting a re-group silently drop them from the rail.
    final placed = reordered.toSet();
    reordered.addAll(_sessions.where((s) => !placed.contains(s)));

    setState(() {
      _pins = pins;
      _sessionGroups = groups;
      _sessions
        ..clear()
        ..addAll(reordered);
      if (selected != null) {
        final index = _sessions.indexOf(selected);
        if (index != -1) _selectedIndex = index;
      }
    });
    if (persist) unawaited(_persistPins(pins));
    if (syncToDaemon && _clientInitialized && _client.isConnected) {
      unawaited(
        _client
            .setRailPins(groupKeys: pins.groupKeys, sessionIds: pins.sessionIds)
            .catchError((_) {}),
      );
    }
  }

  /// Interprets a rail drag: the moved group or row is pinned where it was put,
  /// and everything still unpinned keeps flowing by activity around it.
  ///
  /// [items] comes from the rail that produced the drag rather than being rebuilt
  /// here. The indices only mean anything against the exact list they were
  /// measured on, and reconstructing it is both redundant work and a way for the
  /// two to drift. It is trustworthy because [_regroupRail] cancels a live drag
  /// before rebuilding, so no drop can arrive measured against a list the rail
  /// has already replaced.
  ///
  /// [newIndex] is in post-removal coordinates, as `onReorderItem` reports it.
  void _reorderRail(List<RailItem> items, int oldIndex, int newIndex) {
    // The rail is showing its degraded, contextless collapse. The drop position
    // cannot be mapped onto anything durable, so let the row spring back rather
    // than persist a pin that means something different once context arrives.
    if (_railGroupingIsCollapsed) return;
    final pins = resolveRailReorder(
      items: items,
      pins: _pins,
      oldIndex: oldIndex,
      newIndex: newIndex,
    );
    // A drag that resolved to no change returns the pins it was given. Applying
    // them anyway would rebuild the rail and write prefs values identical to
    // what is already stored, on every cancelled gesture.
    if (identical(pins, _pins)) return;
    _applyPins(pins);
  }

  /// Drops every pin, returning the whole rail to activity ordering.
  void _resetRailOrder() => _applyPins(SessionPins.none);

  /// Flips the rail between repository grouping and flat activity order.
  ///
  /// Pins are kept: session pins hoist in both modes, and group pins simply
  /// have nothing to hold onto while flat, then apply again on the way back.
  void _toggleRailSortMode() {
    setState(() {
      _railSortMode = _railSortMode == SessionRailSortMode.byRepo
          ? SessionRailSortMode.byActivity
          : SessionRailSortMode.byRepo;
    });
    _regroupRail();
    unawaited(_persistRailSortMode());
  }

  /// Releases one group back to activity ordering, leaving other pins alone.
  void _unpinGroup(String groupKey) =>
      _applyPins(unpin(_pins, groupKey: groupKey));

  /// Releases one session back to activity ordering within its group.
  void _unpinSession(String sessionId) =>
      _applyPins(unpin(_pins, sessionId: sessionId));

  /// Groups [sessionIds] by repository and orders them by activity.
  ///
  /// Sessions missing from [contexts] still appear (as repo-less entries with
  /// unknown activity), so a context response that omits a session can never
  /// drop it from the rail.
  List<SessionGroup> _groupSessions(
    List<String> sessionIds,
    Map<String, SessionContextRecord> contexts,
    SessionPins pins,
  ) {
    return _groupOrderingInputs([
      for (final sessionId in sessionIds)
        SessionOrderingInput(
          sessionId: sessionId,
          repoRoot: contexts[sessionId]?.repositoryRoot,
          lastInteractionMs: contexts[sessionId]?.lastInputMs ?? 0,
          lastOutputMs: contexts[sessionId]?.lastActivityMs ?? 0,
        ),
    ], pins);
  }

  // Placeholder rail row for a daemon session. [loading] true means it is being
  // attached now (the selected session); false is the lazy resting state for
  // sessions not yet opened — a muted row that carries only rail metadata until
  // the user selects it, at which point `_loadDaemonSessionInto` attaches it.
  SessionVm _loadingDaemonSession(String sessionId, {bool loading = true}) {
    final label = _lookupCustomLabel(sessionId);
    return SessionVm(
      title: 'triage / $sessionId',
      sessionId: sessionId,
      customLabel: label,
      status: loading ? 'loading' : 'idle',
      statusColor: loading ? const Color(0xffffc857) : const Color(0xff7f8b8d),
      icon: Icons.terminal,
      rows: (loading && runningUnderFlutterTest())
          ? [_plainRow('Loading session $sessionId...')]
          : const [],
      isRemote: true,
    );
  }

  // Loads the session detached, routing a rejected token to pairing. A stale
  // daemon's 401 must not wipe the new daemon's good token, since pairing
  // clears the stored credential before its own check runs. But a load
  // straddling a reconnect can earn a genuine 401 from the current daemon,
  // so stale context revalidates instead of dropping.
  void _loadSessionWithPairingFallback(String sid) {
    final loadGeneration = _connectGeneration;
    unawaited(
      _loadDaemonSessionInto(
        sid,
        includeHistory: true,
        failedSessionIds: <String>[],
      ).catchError((Object e) {
        if (e is! TriageAuthException) return;
        _routeStaleAuthFailure(loadGeneration);
      }),
    );
  }

  // Attaches one daemon session (subscribe + attach + snapshot) and swaps it into
  // the rail in place, or marks it failed. Guarded against concurrent re-entry so
  // a double-select can't open two subscriptions. Extracted so both the connect
  // path and on-demand selection load a session the same way.
  Future<void> _loadDaemonSessionInto(
    String sid, {
    required bool includeHistory,
    required List<String> failedSessionIds,
  }) async {
    // The daemon this load belongs to. `_client` is a mutable field re-read
    // across every await below, and session ids are daemon-local and collide, so
    // a load still in flight when the user switches would otherwise subscribe and
    // attach against the *new* daemon using the *old* daemon's id — and then
    // stamp its result onto the new daemon's identically-named tile.
    // Captured before claiming: a newer generation evicts a stale holder.
    final generation = _connectGeneration;
    final loadAttempt = _loadingClaims.claim(sid, generation);
    if (loadAttempt == null) {
      debugPrint('Skipping load for $sid: claim denied');
      return;
    }
    // Show the row as loading (covers the on-demand-select case, where the row
    // was resting).
    if (!_disposed) {
      setState(() {
        final i = _sessions.indexWhere((s) => s.remoteSessionId == sid);
        if (i != -1 && !_sessions[i].loaded) {
          _sessions[i].status = 'loading';
          _sessions[i].statusColor = const Color(0xffffc857);
        }
      });
    }
    try {
      final session = await _loadDaemonSession(
        sid,
        includeHistory: includeHistory,
        owningGeneration: generation,
      );
      session.loaded = true;
      // The daemon changed under us: this session belongs to the one we left, and
      // the rail is now a different machine's. Discard it rather than stamp it
      // onto whatever tile happens to share the id.
      if (_disposed || generation != _connectGeneration) {
        session.dispose();
        return;
      }
      // Set inside the `setState` below, acted on after it: the snapshot is
      // allowed to report a repository the rail has not seen (a session that
      // `cd`ed elsewhere since connect), and that moves the row to a different
      // group, which the swap alone does not recompute.
      var regrouped = false;
      var swapped = false;
      setState(() {
        final existingIndex = _sessions.indexWhere(
          (s) => s.remoteSessionId == sid,
        );
        if (existingIndex == -1) return;
        final oldSession = _sessions[existingIndex];
        // The replacement is built fresh, so its activity stamp is 0,
        // "unknown". Carrying the old one forward matters because this runs for
        // every session the user actually opens: without it the next re-group
        // sinks the session, and with it its whole repository (a group is as
        // recent as its most recent member), to the bottom of a rail that is
        // supposed to surface exactly what is being used.
        session.lastInteractionMs = oldSession.lastInteractionMs;
        session.lastOutputMs = oldSession.lastOutputMs;
        session.focusCursorRevision = oldSession.focusCursorRevision;
        // Same reasoning for the repository, which is what decides the session's
        // *group*: the replacement takes its context from the attach snapshot,
        // and a snapshot that omits one (an older daemon, or a session outside
        // the cases the daemon fills in) would move the session out of its
        // repository and into "Other" the moment it was opened. Only filled in
        // when the snapshot said nothing, so a genuine change still wins.
        //
        // Carried as a pair, keyed off the repository. The two are only
        // meaningful together, and filling them in independently let a snapshot
        // that reported a new repository and no worktree keep the *previous*
        // repository's worktree, which the row then rendered as "beta / alpha".
        if (session.repoRoot == null) {
          session.repoRoot = oldSession.repoRoot;
          session.worktreeRoot ??= oldSession.worktreeRoot;
        }
        regrouped = session.repoRoot != oldSession.repoRoot;
        oldSession.dispose();
        if (oldSession.title != session.title) {
          TerminalPane.destroySession(oldSession.title);
        }
        _sessions[existingIndex] = session;
        swapped = true;
        // Rebind the mounted pane to the replacement's TerminalController
        // BEFORE `noteViewFit` flushes staged history so the pane's
        // `_onHistoryReplayed` listener receives the notification, masks the
        // terminal during `term.write`, and jumps directly to bottom before
        // unmasking.
        TerminalPane.rebindSessionController(
          session.title,
          session.terminalController,
        );
        final cachedSize =
            TerminalPane.getLastFittedWorkspaceSize() ??
            TerminalPane.getCachedTerminalSize(session.title);
        if (cachedSize != null) {
          session.hasFitted = true;
          session.lastFittedRows = cachedSize.$1;
          session.lastFittedCols = cachedSize.$2;
          session.ownFittedRows = cachedSize.$1;
          session.ownFittedCols = cachedSize.$2;
          session.hostSizeCols ??= oldSession.hostSizeCols;
          session.hostSizeRows ??= oldSession.hostSizeRows;
          session.noteViewFit(cachedSize.$2, cachedSize.$1);
        } else {
          if (oldSession.hasFitted) {
            session.hasFitted = true;
            session.lastFittedCols = oldSession.lastFittedCols;
            session.lastFittedRows = oldSession.lastFittedRows;
            session.ownFittedCols = oldSession.ownFittedCols;
            session.ownFittedRows = oldSession.ownFittedRows;
            session.hostSizeCols ??= oldSession.hostSizeCols;
            session.hostSizeRows ??= oldSession.hostSizeRows;
          }
          if (oldSession._viewReady) {
            session.noteViewFit(oldSession._viewCols, oldSession._viewRows);
          } else {
            final fallbackCols =
                oldSession.ownFittedCols ??
                (runningUnderFlutterTest() ? oldSession.lastFittedCols : null);
            final fallbackRows =
                oldSession.ownFittedRows ??
                (runningUnderFlutterTest() ? oldSession.lastFittedRows : null);
            if (fallbackCols != null && fallbackRows != null) {
              session.noteViewFit(fallbackCols, fallbackRows);
            }
          }
        }
      });
      if (!swapped) {
        _subscriptionIds.removeWhere((_, id) => id == sid);
        _pendingEvents.remove(sid);
        TerminalPane.destroySession(session.title);
        session.dispose();
        return;
      }
      if (regrouped) _regroupRail();
      _drainPendingEvents(sid);
      if (!session.isExited && _pendingInput.hasPending(sid)) {
        unawaited(_acquireInputLeaseAndFlush(session, sid));
      }
      final postLoadCols = session.ownFittedCols ?? session.lastFittedCols;
      final postLoadRows = session.ownFittedRows ?? session.lastFittedRows;
      if (_clientForeground &&
          !session.isExited &&
          postLoadCols != null &&
          postLoadRows != null &&
          (session.hostSizeCols != postLoadCols ||
              session.hostSizeRows != postLoadRows)) {
        final targetCols = postLoadCols;
        final targetRows = postLoadRows;
        final reqSeq = ++session.resizeRequestSeq;
        unawaited(() async {
          // The swap above settled the generation; a switch since must not
          // resize the new daemon's same-named session.
          if (_isStale(generation) ||
              !_sessions.contains(session) ||
              session.isExited ||
              session.status == 'exited' ||
              reqSeq != session.resizeRequestSeq) {
            return;
          }
          try {
            await _client.resizeSession(
              sessionId: sid,
              cols: targetCols,
              rows: targetRows,
            );
            if (!_isStale(generation) &&
                _sessions.contains(session) &&
                !session.isExited &&
                session.status != 'exited' &&
                reqSeq == session.resizeRequestSeq) {
              session.hostSizeCols = targetCols;
              session.hostSizeRows = targetRows;
            }
          } catch (_) {}
        }());
        session.terminalController.fit();
      }
    } on _StaleLoad {
      return;
    } on TriageAuthException {
      // The daemon refused the attach: this client is no longer paired. Painting
      // the row "load failed" would be a dead end — the same token fails for
      // every session, and the user has no way back. Propagate so the caller
      // re-pairs. It must not be handled here: swallowing it would let the
      // caller finish and report a healthy "Connected to Daemon" over the top of
      // the pairing prompt.
      rethrow;
    } catch (e, stack) {
      // A load that failed because we tore its daemon down is not a failure of
      // the session now sitting under that id on the new daemon: painting that
      // one "load failed" would be a lie about a healthy session.
      if (_disposed || generation != _connectGeneration) return;
      failedSessionIds.add(sid);
      setState(() {
        final existingIndex = _sessions.indexWhere(
          (s) => s.remoteSessionId == sid,
        );
        if (existingIndex == -1) return;
        if (isUnsupportedTerminalSyncError(e)) {
          _sessions[existingIndex].markUnsupportedSyncDaemon();
          return;
        }
        _sessions[existingIndex].status = 'load failed';
        _sessions[existingIndex].statusColor = const Color(0xffff6b6b);
        if (runningUnderFlutterTest()) {
          _sessions[existingIndex].rows
            ..clear()
            ..add(_plainRow('Failed to load session $sid'));
        }
      });
      debugPrint('Failed to load session $sid: $e\n$stack');
    } finally {
      _loadingClaims.release(sid, loadAttempt);
    }
  }

  Future<SessionVm> _loadDaemonSession(
    String sid, {
    required bool includeHistory,
    required int owningGeneration,
  }) async {
    String? subId;
    bool stillPresent() => _sessions.any((s) => s.remoteSessionId == sid);
    try {
      final existing = _sessions.cast<SessionVm?>().firstWhere(
        (s) => s?.remoteSessionId == sid,
        orElse: () => null,
      );
      final sessionTitle = existing?.title ?? 'triage / $sid';
      final initialAttachFrameFuture =
          debugInitialAttachFrameFutureForTest ??
          (!runningUnderFlutterTest()
              ? WidgetsBinding.instance.endOfFrame
              : null);
      if (initialAttachFrameFuture != null &&
          mounted &&
          TerminalPane.getLastFittedWorkspaceSize() == null &&
          TerminalPane.getCachedTerminalSize(sessionTitle) == null) {
        // Wait for the frame scheduled by `_loadDaemonSessions` /
        // `_loadDaemonSessionInto` to lay out `TerminalPane` so
        // `RenderTerminalGrid` measures the real font and viewport cell grid
        // before we synchronize the daemon PTY. Bound the wait so an occluded
        // window cannot block session attach.
        await initialAttachFrameFuture.timeout(
          const Duration(milliseconds: 500),
          onTimeout: () {},
        );
        if (_isStale(owningGeneration) || !stillPresent()) {
          throw const _StaleLoad();
        }
      }

      final cachedSize =
          TerminalPane.getLastFittedWorkspaceSize() ??
          TerminalPane.getCachedTerminalSize(sessionTitle);
      final knownFittedRows =
          cachedSize?.$1 ?? existing?.ownFittedRows ?? existing?.lastFittedRows;
      final knownFittedCols =
          cachedSize?.$2 ?? existing?.ownFittedCols ?? existing?.lastFittedCols;
      final (int, int)? knownTargetSize =
          (knownFittedRows != null && knownFittedCols != null)
          ? (knownFittedRows, knownFittedCols)
          : null;
      final (int, int)? syncSize =
          knownTargetSize ??
          (includeHistory ? _estimatedTerminalRestoreSize(null) : null);
      final shouldResizeLivePty =
          _clientForeground &&
          (knownTargetSize != null ||
              (runningUnderFlutterTest() && syncSize != null));

      if (existing?.isExited == true) {
        _pendingInput.forget(sid);
      }

      if (_isStale(owningGeneration) || !stillPresent()) {
        throw const _StaleLoad();
      }
      final allowAutoRestore = existing?.exitedLive != true;
      final probeExitedFirst =
          allowAutoRestore &&
          existing?.isExited != true &&
          (existing?.loaded != true || _pendingInput.hasPending(sid));
      var syncRes = await _client.syncTerminalSession(
        sessionId: sid,
        clientId: _clientId,
        mode: 'Observer',
        cols: syncSize?.$2,
        rows: syncSize?.$1,
        resizePty: shouldResizeLivePty,
        restoreIfExited: allowAutoRestore && !probeExitedFirst,
        subscribe: true,
        knownFrameSeq: 0,
      );
      if (_isStale(owningGeneration) || !stillPresent()) {
        throw const _StaleLoad();
      }

      var responseObj = _asMap(syncRes['response']) ?? syncRes;
      var snapshot = _asMap(responseObj['snapshot']);
      if (allowAutoRestore &&
          probeExitedFirst &&
          (snapshot?['exited'] as bool? ?? false) &&
          snapshot?['exited_live'] != true) {
        _pendingInput.forget(sid);
        final restoreSize = syncSize ?? _estimatedTerminalRestoreSize(null);
        syncRes = await _client.syncTerminalSession(
          sessionId: sid,
          clientId: _clientId,
          mode: 'Observer',
          cols: restoreSize.$2,
          rows: restoreSize.$1,
          resizePty: shouldResizeLivePty,
          restoreIfExited: true,
          subscribe: true,
          knownFrameSeq: 0,
        );
        if (_isStale(owningGeneration) || !stillPresent()) {
          throw const _StaleLoad();
        }
        responseObj = _asMap(syncRes['response']) ?? syncRes;
        snapshot = _asMap(responseObj['snapshot']);
      }
      final frameMap = _asMap(responseObj['frame']);
      final exited = snapshot?['exited'] as bool? ?? false;
      final rawSubId = responseObj['subscription_id']?.toString() ?? '';
      if (!exited && rawSubId.isEmpty) {
        throw Exception('sync_terminal returned no subscription id for $sid');
      }
      _subscriptionIds.removeWhere((_, id) => id == sid);
      if (rawSubId.isNotEmpty) {
        subId = rawSubId;
        _subscriptionIds[rawSubId] = sid;
      }

      if (exited) {
        _pendingInput.forget(sid);
      }

      final contextObj = _asMap(snapshot?['context']);
      final branch = contextObj?['branch']?.toString();
      final repoRoot = contextObj?['repository_root']?.toString();
      final worktreeRoot = contextObj?['worktree_root']?.toString();
      final cwd = snapshot?['current_working_directory']?.toString();
      final plainRows = _plainRowsFromSnapshot(snapshot);

      final customLabel = _lookupCustomLabel(sid);
      final session = SessionVm(
        title: 'triage / $sid',
        sessionId: sid,
        customLabel: customLabel,
        branch: branch,
        repoRoot: repoRoot,
        worktreeRoot: worktreeRoot,
        cwd: cwd,
        status: exited ? 'exited' : 'attached',
        statusColor: exited ? const Color(0xff7f8b8d) : const Color(0xff7fd1c7),
        icon: Icons.terminal,
        rows: plainRows.isNotEmpty
            ? plainRows
            : (runningUnderFlutterTest()
                  ? [_plainRow('Attached to session $sid')]
                  : const []),
        isRemote: true,
        isExited: exited,
      );
      session.syncSubscriptionId = subId;
      session.hasInputLease = !exited && _attachGrantsInputLease(syncRes);
      if (exited &&
          (existing?.exitedLive == true || snapshot?['exited_live'] == true)) {
        session.exitedLive = true;
      }

      final sizeObj = _asMap(snapshot?['size']);
      final reportedRows = (sizeObj?['rows'] as num?)?.toInt();
      final reportedCols = (sizeObj?['cols'] as num?)?.toInt();
      final drivenSize = (shouldResizeLivePty && !exited) ? syncSize : null;
      final hostSize =
          drivenSize ??
          (reportedCols == null || reportedRows == null
              ? null
              : (reportedRows, reportedCols));
      if (hostSize != null) {
        session.hostSizeCols = hostSize.$2;
        session.hostSizeRows = hostSize.$1;
      }
      session.snippet = snapshot?['snippet'] as String?;
      session.snippetDetail = snapshot?['snippet_detail'] as String?;
      session.agent = _asMap(snapshot?['agent']);
      session.applySnapshotMeta(snapshot);
      final bracketedPaste =
          snapshot?['bracketed_paste_enabled'] as bool? ?? false;
      session.setBracketedPasteEnabled(bracketedPaste);

      if (frameMap != null && frameMap.isNotEmpty) {
        final frame = TerminalSyncFrameData.fromMap(frameMap);
        session.applyTerminalSyncFrame(
          frame,
          notifyReplay: true,
          snapshot: snapshot,
        );
        if (frame.frameSeq > 0 && subId != null) {
          session.lastSyncedServerFrameSeq = frame.frameSeq;
        }
        if (session.hostSizeCols == null && frame.cols > 0 && frame.rows > 0) {
          session.hostSizeCols = frame.cols;
          session.hostSizeRows = frame.rows;
        }
      }
      if (runningUnderFlutterTest() && session.rows.isEmpty) {
        final fallback = _plainRowsFromSnapshot(snapshot);
        session.rows.addAll(
          fallback.isNotEmpty
              ? fallback
              : <StyledRow>[_plainRow('Attached to session $sid')],
        );
      }

      _setupSessionInputListener(session);
      return session;
    } catch (_) {
      if (!_isStale(owningGeneration)) {
        if (subId != null && subId.isNotEmpty) {
          _subscriptionIds.remove(subId);
        }
        _pendingEvents.remove(sid);
      }
      rethrow;
    }
  }

  void _drainPendingEvents(String sid) {
    final pending = _pendingEvents.remove(sid);
    if (pending != null && pending.isNotEmpty) {
      for (final msg in pending.reversed) {
        _websocketEventQueue.addFirst(msg);
      }
      unawaited(_processWebsocketEventQueue());
    }
  }

  (int, int) _estimatedTerminalRestoreSize(Map<String, dynamic>? fallbackSize) {
    final viewportSize = MediaQuery.maybeSizeOf(context);
    if (viewportSize == null) {
      return (
        fallbackSize?['rows'] as int? ?? 24,
        fallbackSize?['cols'] as int? ?? 80,
      );
    }

    const headerHeight = 68.0;
    const padding = 44.0; // 22.0 on each side of the terminal view
    const averageCellWidth = 9.92;
    const averageCellHeight = 18.0;
    final sidebarWidth = _sidebarCollapsed ? 72.0 : 320.0;
    final terminalWidth = viewportSize.width - sidebarWidth - 1 - padding;
    final terminalHeight = viewportSize.height - headerHeight - padding;
    final cols = (terminalWidth / averageCellWidth).floor().clamp(80, 240);
    final rows = (terminalHeight / averageCellHeight).floor().clamp(10, 80);
    return (rows, cols);
  }

  Map<String, dynamic>? _asMap(Object? value) {
    if (value is Map<String, dynamic>) return value;
    if (value is Map) return Map<String, dynamic>.from(value);
    return null;
  }

  void _onWebSocketEvent(Map<String, dynamic> message) {
    if (_disposed) return;
    _websocketEventQueue.add(message);
    unawaited(_processWebsocketEventQueue());
  }

  Future<void> _processWebsocketEventQueue() async {
    if (_websocketProcessingEvent || _websocketEventQueue.isEmpty) return;
    _websocketProcessingEvent = true;
    final sliceWatch = Stopwatch()..start();
    try {
      while (_websocketEventQueue.isNotEmpty && !_disposed) {
        final message = _websocketEventQueue.removeFirst();
        try {
          await _processWebSocketEvent(message);
        } catch (e) {
          tdbg('ws.event', 'error processing websocket event: $e');
        }
        if (!runningUnderFlutterTest() &&
            _websocketEventQueue.isNotEmpty &&
            sliceWatch.elapsedMilliseconds >= 8) {
          await Future<void>.delayed(Duration.zero);
          sliceWatch.reset();
        }
      }
    } finally {
      _websocketProcessingEvent = false;
    }
  }

  /// Applies a custom-label change from a push or the rail reconcile:
  /// updates the cached labels and the row, and persists. Null/blank clears.
  void _applyCustomLabelUpdated(String sessionId, String? rawLabel) {
    final trimmed = rawLabel?.trim();
    final key = sessionId;
    _customLabels.remove('triage / $key');
    if (trimmed != null && trimmed.isNotEmpty) {
      _customLabels[key] = trimmed;
    } else {
      _customLabels.remove(key);
    }
    for (final session in _sessions) {
      if (session.remoteSessionId == sessionId) {
        session.customLabel = (trimmed != null && trimmed.isNotEmpty)
            ? trimmed
            : null;
      }
    }
    unawaited(_persistCustomLabels());
    if (mounted) setState(() {});
  }

  /// Inserts a rail row for a session the daemon reports that this client has
  /// no row for yet (from a `session_started` push or the rail reconcile).
  /// Idempotent: an existing row short-circuits, so a push racing the
  /// reconcile (or a redelivered push) cannot double-insert.
  void _applySessionStarted(Map<String, dynamic> message, String sessionId) {
    final existingIndex = _sessions.indexWhere(
      (s) => s.remoteSessionId == sessionId,
    );
    if (existingIndex != -1) return;

    final wasEmpty = _sessions.isEmpty;
    final session = _loadingDaemonSession(sessionId, loading: wasEmpty);
    session.applyContext(
      repoRoot: message['repository_root']?.toString(),
      worktreeRoot: message['worktree_root']?.toString(),
      branch: message['branch']?.toString(),
      cwd: message['current_working_directory']?.toString(),
      updateCwd: message['current_working_directory'] != null,
    );
    final lastInput = message['last_input_ms'];
    if (lastInput is int) {
      session.lastInteractionMs = lastInput;
    } else if (lastInput is num) {
      session.lastInteractionMs = lastInput.toInt();
    }
    final lastOutput = message['last_activity_ms'];
    if (lastOutput is int) {
      session.lastOutputMs = lastOutput;
    } else if (lastOutput is num) {
      session.lastOutputMs = lastOutput.toInt();
    }
    _setupSessionInputListener(session);

    void apply() {
      _sessions.add(session);
      _regroupRail();
    }

    if (mounted) {
      setState(apply);
    } else {
      apply();
    }

    if (wasEmpty && !_disposed) {
      _loadSessionWithPairingFallback(sessionId);
    }
    if (_chatOpen && _isClientConnected && !_disposed && !_needsPairing) {
      unawaited(_refreshChatMembers(_connectGeneration));
    }
  }

  /// Drops the rail row for a removed session (from a `session_terminated`
  /// push or the rail reconcile), disposing its pane, unpinning it, clearing
  /// its cached label, and attaching the neighbour when it was selected.
  /// Idempotent: an unknown id short-circuits.
  void _applySessionTerminated(String sessionId) {
    final index = _sessions.indexWhere((s) => s.remoteSessionId == sessionId);
    if (index == -1) return;

    final session = _sessions[index];
    session.dispose();
    TerminalPane.destroySession(session.title);
    _pendingInput.forget(sessionId);
    _pendingEvents.remove(sessionId);
    _subscriptionIds.removeWhere((_, id) => id == sessionId);

    final wasSelected = index == _selectedIndex;
    if (index < _selectedIndex) {
      _selectedIndex--;
    }
    _sessions.removeAt(index);
    if (_selectedIndex >= _sessions.length) {
      _selectedIndex = _sessions.isEmpty ? 0 : _sessions.length - 1;
    }

    var newPins = _pins;
    final pinRemoved = _pins.sessionIds.contains(sessionId);
    if (pinRemoved) {
      newPins = unpin(_pins, sessionId: sessionId);
      unawaited(_persistPins(newPins));
    }
    if (_customLabels.containsKey(sessionId) ||
        _customLabels.containsKey('triage / $sessionId')) {
      _customLabels.remove(sessionId);
      _customLabels.remove('triage / $sessionId');
      unawaited(_persistCustomLabels());
    }

    _applyPins(newPins, persist: false, syncToDaemon: pinRemoved);

    if (wasSelected &&
        _sessions.isNotEmpty &&
        _selectedIndex >= 0 &&
        _selectedIndex < _sessions.length) {
      final nextSelected = _sessions[_selectedIndex];
      if (!nextSelected.loaded) {
        final sid = _sessionIdFor(nextSelected);
        if (sid != null) {
          _loadSessionWithPairingFallback(sid);
        }
      }
    }
    if (_chatOpen && _isClientConnected && !_disposed && !_needsPairing) {
      unawaited(_refreshChatMembers(_connectGeneration));
    }
  }

  Future<void> _processWebSocketEvent(Map<String, dynamic> message) async {
    final type = message['type'] as String?;
    if (type == 'connection_closed') {
      _onWebSocketClosed(_connectGeneration);
      return;
    }

    if (type == 'subscription_closed') {
      final subId = message['subscription_id']?.toString();
      if (subId == null || subId.isEmpty) return;
      final closedSid = _subscriptionIds.remove(subId);
      SessionVm? target;
      for (final s in _sessions) {
        if (s.syncSubscriptionId == subId ||
            (closedSid != null && s.remoteSessionId == closedSid)) {
          if (s.syncSubscriptionId == subId) {
            s.syncSubscriptionId = null;
            s.lastSyncedServerFrameSeq = 0;
          }
          target ??= s;
        }
      }
      final sid = closedSid ?? target?.remoteSessionId;
      void markClosedSubscriptionStatus(
        SessionVm session, {
        required bool resyncFailed,
      }) {
        if (session.isExited ||
            (sid != null && _subscriptionIds.containsValue(sid))) {
          return;
        }
        session.hasInputLease = false;
        if (resyncFailed) {
          void applyFailed() {
            session.status = 'load failed';
            session.statusColor = const Color(0xffff6b6b);
          }

          if (!_disposed && mounted) {
            setState(applyFailed);
          } else {
            applyFailed();
          }
        } else if (session.status == 'attached') {
          void applyDetached() {
            session.status = 'idle';
            session.statusColor = const Color(0xff7f8b8d);
          }

          if (!_disposed && mounted) {
            setState(applyDetached);
          } else {
            applyDetached();
          }
        }
      }

      if (target != null &&
          sid != null &&
          target.loaded &&
          !target.isExited &&
          !target.unsupportedSyncDaemon &&
          _clientInitialized &&
          _client.isConnected &&
          _selectedIndex >= 0 &&
          _selectedIndex < _sessions.length &&
          identical(_sessions[_selectedIndex], target)) {
        final generation = _connectGeneration;
        try {
          await _refreshSessionSnapshot(
            target,
            includeHistory: true,
            forceSubscribe: true,
            allowRestore: false,
            owningGeneration: generation,
          );
          if (!_isStale(generation) &&
              _sessions.contains(target) &&
              !_subscriptionIds.containsValue(sid) &&
              !target.isExited) {
            markClosedSubscriptionStatus(target, resyncFailed: false);
          }
        } on TriageAuthException {
          if (!_isStale(generation) && _sessions.contains(target)) {
            markClosedSubscriptionStatus(target, resyncFailed: false);
          }
          _routeStaleAuthFailure(generation);
        } catch (e) {
          if (!_isStale(generation) && _sessions.contains(target)) {
            final stillSelected =
                _selectedIndex >= 0 &&
                _selectedIndex < _sessions.length &&
                identical(_sessions[_selectedIndex], target);
            markClosedSubscriptionStatus(target, resyncFailed: stillSelected);
          }
          tdbg(
            'sync.closed',
            'resync after subscription_closed failed for $sid: $e',
          );
        }
      } else if (target != null) {
        markClosedSubscriptionStatus(target, resyncFailed: false);
      }
      return;
    }

    if (type == 'error') {
      final error = message['error'] as Map<String, dynamic>?;
      final msg = error?['message']?.toString() ?? '';
      if (msg.contains('input lease')) {
        // The daemon names the rejected session in the message; clear and
        // re-acquire THAT one. Clearing the selected session instead flaps an
        // innocent session's lease (stealing it from whoever holds it) while
        // the rejected one stays marked held and keeps dropping writes.
        final namedSid = _leaseErrorSessionId(msg);
        SessionVm? target;
        if (namedSid != null) {
          for (final s in _sessions) {
            if ((_sessionIdFor(s) ?? s.remoteSessionId) == namedSid) {
              target = s;
              break;
            }
          }
        }
        // A named session absent from the rail (terminated, foreign, or
        // stale) gets nothing: falling back to the selected session would
        // steal its lease while the rejected one keeps dropping writes.
        // Unparseable messages keep the legacy fallback below.
        if (namedSid != null && target == null) return;
        target ??=
            (_sessions.isEmpty ||
                _selectedIndex < 0 ||
                _selectedIndex >= _sessions.length)
            ? null
            : _selectedSession;
        final sid = target == null
            ? null
            : (_sessionIdFor(target) ?? target.remoteSessionId);
        if (target != null && sid != null && !target.isExited) {
          target.hasInputLease = false;
          unawaited(_acquireInputLeaseAndFlush(target, sid));
        }
      }
      return;
    }

    if (type == 'session_snippet_updated') {
      final sessionId = message['session_id'] as String?;
      if (sessionId == null) return;
      final snippet = message['snippet'] as String?;
      final detail = message['detail'] as String?;
      final index = _sessions.indexWhere((s) => s.remoteSessionId == sessionId);
      if (index == -1) return;
      void apply() {
        _sessions[index].snippet = snippet;
        // A regeneration always reports the current detail; null means the
        // detail pass produced nothing this round, so clear the stale one.
        _sessions[index].snippetDetail = detail;
        // Stamp only on a real summary. The summarizer re-running and producing
        // nothing is not the session doing something, and dating the row from
        // it would report activity that never happened.
        if (snippet != null && snippet.isNotEmpty) {
          _sessions[index].snippetUpdatedAt = DateTime.now();
        }
      }

      if (mounted) {
        setState(apply);
      } else {
        apply();
      }
      return;
    }

    if (type == 'session_context_updated') {
      final sessionId = message['session_id'] as String?;
      if (sessionId == null) return;
      final index = _sessions.indexWhere((s) => s.remoteSessionId == sessionId);
      if (index == -1) return;
      // Each push carries the full current context, so a null field genuinely
      // means "absent" (e.g. cd'd out of a repo) — assign directly, don't merge.
      final previousRepoRoot = _sessions[index].repoRoot;
      final nextRepoRoot = message['repository_root']?.toString();
      void apply() {
        _sessions[index].applyContext(
          repoRoot: nextRepoRoot,
          worktreeRoot: message['worktree_root']?.toString(),
          branch: message['branch']?.toString(),
          cwd: message['current_working_directory']?.toString(),
        );
      }

      if (mounted) {
        setState(apply);
      } else {
        apply();
      }
      // A `cd` across repositories changes which group the row belongs to, and
      // the grouping is not recomputed by the assignment above. Leaving it stale
      // shows the row under its old repository's header, and, worse, makes a
      // drag on it incoherent: `resolveRailReorder` would resolve the drop
      // against the old group while `_applyPins` immediately re-derives the new
      // one, landing the row somewhere it was not dropped and pinning its former
      // neighbours on the way.
      if (previousRepoRoot != nextRepoRoot) {
        _regroupRail();
      }
      return;
    }

    if (type == 'session_judge_policy_updated') {
      final sessionId = message['session_id'] as String?;
      if (sessionId == null) return;
      final index = _sessions.indexWhere((s) => s.remoteSessionId == sessionId);
      if (index == -1) return;
      final policy = message['policy'] as Map<String, dynamic>?;
      final bool hasExplicit;
      final bool? explicitVal;
      final bool effective;
      if (policy != null) {
        hasExplicit =
            policy.containsKey('explicit') && policy['explicit'] != null;
        explicitVal = policy['explicit'] as bool?;
        effective = policy['effective'] as bool? ?? false;
      } else {
        hasExplicit =
            message['has_pinned'] as bool? ??
            (message.containsKey('explicit') && message['explicit'] != null);
        explicitVal =
            message['pinned'] as bool? ?? (message['explicit'] as bool?);
        effective = message['effective'] as bool? ?? false;
      }
      void apply() {
        _sessions[index].applyJudgePolicy(
          explicit: hasExplicit ? explicitVal : null,
          effective: effective,
        );
      }

      if (mounted) {
        setState(apply);
      } else {
        apply();
      }
      return;
    }

    if (type == 'rail_pins_updated') {
      final rawGroupKeys = message['group_keys'];
      final groupKeys = (rawGroupKeys is List)
          ? rawGroupKeys.map((e) => e.toString()).toList()
          : <String>[];
      final rawSessionIds = message['session_ids'];
      final sessionIds = (rawSessionIds is List)
          ? rawSessionIds.map((e) => e.toString()).toList()
          : <String>[];
      if (listEquals(_pins.groupKeys, groupKeys) &&
          listEquals(_pins.sessionIds, sessionIds)) {
        return;
      }
      final pins = SessionPins(groupKeys: groupKeys, sessionIds: sessionIds);
      _applyPins(pins, persist: true, syncToDaemon: false);
      return;
    }

    if (type == 'session_custom_label_updated') {
      final sessionId = message['session_id'] as String?;
      if (sessionId == null) return;
      _applyCustomLabelUpdated(sessionId, message['custom_label']?.toString());
      return;
    }

    if (type == 'session_started') {
      final sessionId = message['session_id'] as String?;
      if (sessionId == null || sessionId.trim().isEmpty) return;
      _applySessionStarted(message, sessionId);
      return;
    }

    if (type == 'session_terminated') {
      final sessionId = message['session_id'] as String?;
      if (sessionId == null || sessionId.trim().isEmpty) return;
      _agentActivityStore.dispatch(AgentActivitySessionTerminated(sessionId));
      _applySessionTerminated(sessionId);
      return;
    }

    if (type == 'agent_activity_event') {
      final raw = message['event'];
      if (raw is Map<String, dynamic>) {
        _agentActivityStore.dispatch(
          AgentActivityEventPushed(AgentActivityEventVm.fromJson(raw)),
        );
      }
      return;
    }

    if (type == 'agent_telemetry_updated') {
      final raw = message['telemetry'];
      if (raw is Map<String, dynamic>) {
        _agentActivityStore.dispatch(
          AgentTelemetryPushed(SessionAgentTelemetryVm.fromJson(raw)),
        );
      }
      return;
    }

    if (type is String &&
        (type == 'chat_message_posted' ||
            type == 'chat_message_updated' ||
            type == 'chat_channel_updated')) {
      _applyChatPush(type, message);
      return;
    }

    if (type == 'event') {
      final envelope = message['envelope'] as Map<String, dynamic>?;
      final event = envelope?['event'] as Map<String, dynamic>?;
      if (event == null) return;

      String? sessionId;
      if (event.containsKey('TerminalSync')) {
        sessionId = _asMap(event['TerminalSync'])?['session_id'] as String?;
      } else if (event.containsKey('Output')) {
        sessionId = _asMap(event['Output'])?['session_id'] as String?;
      } else if (event.containsKey('Exited')) {
        sessionId = _asMap(event['Exited'])?['session_id'] as String?;
      } else if (event.containsKey('Snapshot')) {
        sessionId = _asMap(event['Snapshot'])?['session_id'] as String?;
      } else if (event.containsKey('ResyncRequired')) {
        sessionId = _asMap(event['ResyncRequired'])?['session_id'] as String?;
      } else if (event.containsKey('LeaseChanged')) {
        sessionId = _asMap(event['LeaseChanged'])?['session_id'] as String?;
      }

      if (sessionId == null) return;

      final sessionIndex = _sessions.indexWhere(
        (s) =>
            s.remoteSessionId == sessionId ||
            s.sessionId == sessionId ||
            s.title == 'triage / $sessionId',
      );

      if (sessionIndex == -1) {
        // Buffer the event for when the session is fully attached/loaded
        _pendingEvents.putIfAbsent(sessionId, () => []).add(message);
        return;
      }

      final session = _sessions[sessionIndex];
      if (session.status == 'loading') {
        _pendingEvents.putIfAbsent(sessionId, () => []).add(message);
        return;
      }

      // Drain any events buffered while this session was loading or resolving.
      final pending = _pendingEvents.remove(sessionId);
      if (pending != null && pending.isNotEmpty) {
        final pendingGen = _connectGeneration;
        for (final msg in pending) {
          await _processWebSocketEvent(msg);
          if (_disposed ||
              pendingGen != _connectGeneration ||
              !_sessions.contains(session)) {
            return;
          }
        }
      }

      if (event.containsKey('TerminalSync')) {
        final eventSubId =
            message['subscription_id']?.toString() ??
            envelope?['subscription_id']?.toString();
        if (eventSubId != null &&
            eventSubId.isNotEmpty &&
            session.syncSubscriptionId != null &&
            session.syncSubscriptionId!.isNotEmpty &&
            eventSubId != session.syncSubscriptionId) {
          return;
        }
        final payload = _asMap(event['TerminalSync']);
        final frameMap = _asMap(payload?['frame']) ?? payload;
        if (frameMap != null) {
          var shouldApply = false;
          var applied = false;
          var appliedSeq = 0;
          var needsResync = false;
          try {
            final rawSeqNum = frameMap['frame_seq'] as num?;
            if (rawSeqNum != null && rawSeqNum.isFinite) {
              appliedSeq = rawSeqNum.toInt();
            }
            final frame = TerminalSyncFrameData.fromMap(frameMap);
            appliedSeq = frame.frameSeq;
            shouldApply =
                frame.frameSeq == 0 ||
                frame.frameSeq > session.lastSyncedServerFrameSeq;
            if (shouldApply) {
              session.applyTerminalSyncFrame(frame);
              if (frame.frameSeq > 0) {
                session.lastSyncedServerFrameSeq = frame.frameSeq;
              }
              if (frame.cols > 0 && frame.rows > 0 && !session.refitInFlight) {
                session.lastFittedCols = frame.cols;
                session.lastFittedRows = frame.rows;
                session.hostSizeCols = frame.cols;
                session.hostSizeRows = frame.rows;
                if (session.ownFittedCols != frame.cols ||
                    session.ownFittedRows != frame.rows) {
                  TerminalPane.invalidateCachedResizeOut(session.title);
                }
                _reclaimForegroundSessionIfDrifted(session);
              }
            }
            applied = true;
          } catch (e) {
            tdbg(
              'sync.frame',
              'malformed TerminalSync frame for $sessionId (seq=$appliedSeq): $e',
            );
            needsResync = true;
          }
          final subId = eventSubId ?? session.syncSubscriptionId ?? '';
          if (applied &&
              subId.isNotEmpty &&
              appliedSeq > 0 &&
              _clientInitialized &&
              _client.isConnected) {
            _client.ackTerminalSync(
              subscriptionId: subId,
              frameSeq: appliedSeq,
            );
          }
          if (shouldApply && applied && runningUnderFlutterTest() && mounted) {
            setState(() {});
          }
          if (needsResync &&
              !_disposed &&
              _clientInitialized &&
              _client.isConnected) {
            final generation = _connectGeneration;
            try {
              await _refreshSessionSnapshot(
                session,
                includeHistory: true,
                allowRestore: false,
                owningGeneration: generation,
              );
              if (_disposed ||
                  generation != _connectGeneration ||
                  !_sessions.contains(session)) {
                return;
              }
            } on TriageAuthException {
              _routeStaleAuthFailure(generation);
            } catch (resyncErr) {
              tdbg(
                'sync.resync',
                'terminal sync resync after malformed frame failed for $sessionId: $resyncErr',
              );
            }
          }
        }
      } else if (event.containsKey('Exited')) {
        _subscriptionIds.removeWhere((_, id) => id == sessionId);
        session.syncSubscriptionId = null;
        session.lastSyncedServerFrameSeq = 0;
        _pendingInput.forget(sessionId);
        session.hasInputLease = false;
        session.exitedLive = true;
        session.restartError = null;
        session.markExited();
        void applyExited() {
          session.status = 'exited';
          session.statusColor = const Color(0xff7f8b8d);
          session.isExited = true;
        }

        if (mounted) {
          setState(applyExited);
        } else {
          applyExited();
        }
      } else if (event.containsKey('Snapshot')) {
        // Track the settled PTY size for cross-device resize drift bookkeeping.
        final snapshot = _asMap(_asMap(event['Snapshot'])?['snapshot']);
        final size = _asMap(snapshot?['size']);
        final cols = (size?['cols'] as num?)?.toInt();
        final rows = (size?['rows'] as num?)?.toInt();
        if (cols != null && rows != null && !session.refitInFlight) {
          session.lastFittedCols = cols;
          session.lastFittedRows = rows;
          session.hostSizeCols = cols;
          session.hostSizeRows = rows;
          if (session.ownFittedCols != cols || session.ownFittedRows != rows) {
            TerminalPane.invalidateCachedResizeOut(session.title);
          }
          _reclaimForegroundSessionIfDrifted(session);
        }
        if ((snapshot?['exited'] as bool? ?? false) && !session.isExited) {
          _subscriptionIds.removeWhere((_, id) => id == sessionId);
          session.syncSubscriptionId = null;
          session.lastSyncedServerFrameSeq = 0;
          _pendingInput.forget(sessionId);
          session.hasInputLease = false;
          session.exitedLive = true;
          session.markExited();
          void applySnapshotExited() {
            session.status = 'exited';
            session.statusColor = const Color(0xff7f8b8d);
            session.isExited = true;
          }

          if (mounted) {
            setState(applySnapshotExited);
          } else {
            applySnapshotExited();
          }
        }
      } else if (event.containsKey('ResyncRequired')) {
        final generation = _connectGeneration;
        try {
          await _refreshSessionSnapshot(
            session,
            includeHistory: true,
            allowRestore: false,
            owningGeneration: generation,
          );
          if (_disposed ||
              generation != _connectGeneration ||
              !_sessions.contains(session)) {
            return;
          }
        } on TriageAuthException {
          _routeStaleAuthFailure(generation);
        } catch (e) {
          tdbg('sync.resync', 'terminal sync resync failed for $sessionId: $e');
        }
      } else if (event.containsKey('LeaseChanged')) {
        final change = _asMap(_asMap(event['LeaseChanged'])?['change']);
        final currentHolder = _asMap(change?['current']);
        final holderClientId = currentHolder?['client_id'] as String?;
        session.hasInputLease = holderClientId?.trim() == _clientId;
        if (session.hasInputLease) {
          unawaited(_flushPendingInput(session, sessionId));
        }
      }
    }
  }

  /// Builds a plain-row mirror of a snapshot, used only by the FLUTTER_TEST
  /// fallback view when a test supplies snapshot rows without a TCG1 frame.
  List<StyledRow> _plainRowsFromSnapshot(Map<String, dynamic>? snapshot) {
    if (snapshot == null || !runningUnderFlutterTest()) {
      return const <StyledRow>[];
    }
    final visible = snapshot['visible_rows'] as List<dynamic>?;
    if (visible != null && visible.isNotEmpty) {
      return visible.map((row) => _plainRow(row?.toString() ?? '')).toList();
    }
    final styled = snapshot['styled_rows'] as List<dynamic>?;
    if (styled != null && styled.isNotEmpty) {
      return styled.map((row) {
        final spans =
            (row as Map<String, dynamic>?)?['spans'] as List<dynamic>?;
        final text =
            spans
                ?.map(
                  (span) =>
                      (span as Map<String, dynamic>?)?['text']?.toString() ??
                      '',
                )
                .join() ??
            '';
        return _plainRow(text);
      }).toList();
    }
    return const <StyledRow>[];
  }

  void _onWebSocketError(dynamic error, int generation) {
    if (_disposed || generation != _connectGeneration) return;
    _stopDaemonStatsPolling();
    _stopRailReconcile();
    _stopHeartbeat();
    setState(() {
      _connectionStatus = 'Error';
      _connectionStatusColor = const Color(0xffff6b6b);
      _daemonStats = null;
      _chatLoading = false;
      _markAttachedSessionsDisconnected();
    });
    _scheduleReconnect();
  }

  void _onWebSocketClosed(int generation) {
    if (_disposed || generation != _connectGeneration) return;
    _stopDaemonStatsPolling();
    _stopRailReconcile();
    _stopHeartbeat();
    setState(() {
      _connectionStatus = 'Connection Closed';
      _connectionStatusColor = const Color(0xff7f8b8d);
      _daemonStats = null;
      _chatLoading = false;
      if (_needsPairing) {
        _pairingChallengeLoading = false;
        _pairingChallengeError = 'Connection closed before the pairing challenge could be requested.';
      }
      _markAttachedSessionsDisconnected();
    });
    _scheduleReconnect();
  }

  @override
  void dispose() {
    _disposed = true;
    unawaited(_agentActivityEffectSub?.cancel());
    _agentActivityStore.dispose();
    WidgetsBinding.instance.removeObserver(this);
    _wakeWatchdogTimer?.cancel();
    _stopDaemonStatsPolling();
    _stopRailReconcile();
    _stopHeartbeat();
    _connectGeneration++;
    _reconnectTimer?.cancel();
    _credentialStorageTimer?.cancel();
    _activityResortTimer?.cancel();
    for (final c in _inFlightRefreshDone.values) {
      if (!c.isCompleted) c.complete();
    }
    _inFlightRefreshDone.clear();
    if (_clientInitialized) {
      _client.disconnect();
      _websocketSubscription?.cancel();
    }
    for (final s in _sessions) {
      s.dispose();
      TerminalPane.destroySession(s.title);
    }
    super.dispose();
  }

  /// The terminal view reported its fitted grid size. On the first fit after a
  /// fresh attach, synchronize the host PTY to our measured grid so the daemon
  /// reflows and pushes an authoritative `TerminalSync` frame at our real width.
  /// Subsequent window resizes flow through `resizeSession` without a full
  /// snapshot refresh.
  void _onSessionViewFit(SessionVm session, int cols, int rows) {
    session.lastFittedCols = cols;
    session.lastFittedRows = rows;
    // This device's own view reporting its size. One half of the drift
    // comparison; the other half (`hostSizeCols`) is only ever written from the
    // host's actual size, so this assignment cannot mask another device's
    // resize.
    session.ownFittedCols = cols;
    session.ownFittedRows = rows;
    session.noteViewFit(cols, rows);
    if (!session.hasFitted) {
      session.hasFitted = true;
      if (_isClientConnected &&
          session.loaded &&
          session.isRemote &&
          !session.unsupportedSyncDaemon) {
        unawaited(
          _refreshSessionSnapshot(
            session,
            includeHistory: false,
            owningGeneration: _connectGeneration,
          ),
        );
      }
    }
  }

  void _selectSession(int index) {
    if (index < 0 || index >= _sessions.length) return;
    FocusManager.instance.primaryFocus?.unfocus();
    final session = _sessions[index];
    // On a session's first load the view-fit handler issues the initial refresh
    // at the real fitted size; refreshing here too would race it (and use an
    // estimated size). Only refresh on re-select of an already-fitted session.
    final canRefresh =
        _isClientConnected &&
        session.isRemote &&
        _sessionIdFor(session) != null;
    setState(() {
      _closeChatWorkspace();
      if (_isClientConnected &&
          session.isRemote &&
          !session.unsupportedSyncDaemon &&
          session.status != 'exited') {
        session.status = 'attached';
        session.statusColor = const Color(0xff7fd1c7);
      }
      session.focusCursorOnNextDisplay();
      _selectedIndex = index;
    });
    // Selecting is interacting: the rail's recency views re-rank it first.
    // (This is the rail tap path only; programmatic selection goes through
    // the load and reselect paths, which must not disturb daemon order.)
    _noteLocalInteraction(session);
    if (!canRefresh || session.unsupportedSyncDaemon) return;
    // Lazy-load: an unopened session has no live subscription yet (the connect
    // path only attached the initially-selected one), so attach it now instead
    // of refreshing a snapshot it never subscribed to.
    if (!session.loaded) {
      final sid = _sessionIdFor(session);
      if (sid != null) {
        // Selecting a session runs outside the connect path, so a rejected token
        // has to be routed to pairing here: nothing upstream will see it.
        _loadSessionWithPairingFallback(sid);
      }
      return;
    }
    final sid = _sessionIdFor(session);
    final subscribed = sid != null && _subscriptionIds.containsValue(sid);
    // Capture before claiming: the tag must name the generation whose work
    // this attempt performs.
    final selectGeneration = _connectGeneration;
    if (sid != null && !subscribed) {
      final resubAttempt = _resubscribeClaims.claim(sid, selectGeneration);
      if (resubAttempt == null) {
        debugPrint('Skipping resubscribe for $sid: claim denied');
      } else {
        unawaited(() async {
          try {
            await _resubscribeAndRefreshHistory(
              session,
              sid,
              owningGeneration: selectGeneration,
            );
            if (_isStale(selectGeneration) || !_sessions.contains(session)) {
              return;
            }
            _drainPendingEvents(sid);
            if (!session.isExited && _pendingInput.hasPending(sid)) {
              await _acquireInputLeaseAndFlush(session, sid);
            }
          } on TriageAuthException {
            // As in the generic catch below: a stale daemon's 401 must not
            // clear the new daemon's good token or steal its pairing.
            _routeStaleAuthFailure(selectGeneration);
          } catch (e, stack) {
            // A select racing a switch or reconnect must not touch the new
            // daemon's maps: session ids collide across daemons, and the
            // reused view model would pass the identity check below.
            if (_isStale(selectGeneration)) return;
            debugPrint(
              'Session $sid resubscribe failed on selection: $e\n$stack',
            );
            if (_selectedIndex >= 0 &&
                _selectedIndex < _sessions.length &&
                identical(_sessions[_selectedIndex], session)) {
              if (isUnsupportedTerminalSyncError(e)) {
                setState(session.markUnsupportedSyncDaemon);
              } else {
                setState(() {
                  session.status = 'load failed';
                  session.statusColor = const Color(0xffff6b6b);
                });
              }
            }
          } finally {
            _resubscribeClaims.release(sid, resubAttempt);
          }
        }());
      }
    }
    if (sid != null &&
        subscribed &&
        !session.isExited &&
        _pendingInput.hasPending(sid)) {
      // Pending input buffered while unselected: flush immediately on select.
      unawaited(_acquireInputLeaseAndFlush(session, sid));
    }
    if (session.hasFitted && (sid == null || subscribed)) {
      // Already fitted and subscribed: refresh metadata and any missed dirty rows.
      unawaited(
        _refreshSessionSnapshot(
          session,
          includeHistory: false,
          owningGeneration: _connectGeneration,
        ),
      );
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!_disposed &&
            _selectedIndex >= 0 &&
            _selectedIndex < _sessions.length &&
            identical(_sessions[_selectedIndex], session) &&
            _isClientConnected) {
          if (kIsWeb) {
            _fitOrReclaimActiveSessionOnWeb();
          } else {
            session.terminalController.fit();
          }
        }
      });
    } else if (sid == null || subscribed) {
      // Not yet fitted: the first view-fit issues the initial refresh at the
      // real size; refreshing here too would race it with an estimated size.
      // Guard against a pane that never reports a fit (zero-size or a reused
      // pane that skips onViewFit) by refreshing after the frame if it still
      // hasn't fitted, so the session can't be stranded on stale content.
      WidgetsBinding.instance.addPostFrameCallback((_) {
        if (!_disposed &&
            !session.hasFitted &&
            _selectedIndex >= 0 &&
            _selectedIndex < _sessions.length &&
            identical(_sessions[_selectedIndex], session) &&
            _isClientConnected) {
          unawaited(
            _refreshSessionSnapshot(
              session,
              includeHistory: false,
              owningGeneration: _connectGeneration,
            ),
          );
        }
      });
    }
  }

  /// Invoked when the viewport scrolls near virtual row `0` (top of scrollback).
  /// Returns `true` when top scrollback pages are still being fetched, or
  /// `false` once virtual row `0` is present (or scrollback is empty) so
  /// [TerminalPane] surfaces [NoOlderScrollbackPill].
  bool _onSessionNearTop(SessionVm session) {
    if (!_isClientConnected ||
        !session.isRemote ||
        !session.loaded ||
        session.isUsingAltBuffer ||
        session.unsupportedSyncDaemon) {
      return false;
    }
    final totalScrollback = session.terminal.totalScrollbackRows;
    if (totalScrollback <= 0) {
      return false;
    }
    final topEnd = min(totalScrollback - 1, kScrollbackPageSize - 1);
    final missingTop = session.terminal.missingScrollbackRanges(0, topEnd);
    final topKey = (
      session.terminal.reflowGen,
      session.terminal.eraseScrollbackGen,
      session.terminal.trimmedTopRows ~/ kScrollbackPageSize,
    );
    if (missingTop.isEmpty &&
        !session.inFlightScrollbackPages.contains(topKey)) {
      return false;
    }
    if (missingTop.isNotEmpty) {
      _fetchScrollbackRowsForSession(session, 0, topEnd);
    }
    return true;
  }

  /// Demand-pages missing 128-row scrollback pages covering
  /// `[firstVirtualRow - 64 .. lastVirtualRow + 64]` from the daemon via
  /// `FetchTerminalRows`.
  void _fetchScrollbackRowsForSession(
    SessionVm session,
    int firstVirtualRow,
    int lastVirtualRow,
  ) {
    if (!_clientInitialized ||
        !_client.isConnected ||
        !session.isRemote ||
        !session.loaded ||
        session.isUsingAltBuffer ||
        session.unsupportedSyncDaemon) {
      return;
    }
    final sessionId = _sessionIdFor(session);
    if (sessionId == null) return;
    final totalScrollback = session.terminal.totalScrollbackRows;
    if (totalScrollback <= 0) return;

    final prefetchStart = max(0, firstVirtualRow - 64);
    final prefetchEnd = min(totalScrollback - 1, lastVirtualRow + 64);
    if (prefetchStart > prefetchEnd) return;

    final missingRanges = session.terminal.missingScrollbackRanges(
      prefetchStart,
      prefetchEnd,
    );
    if (missingRanges.isEmpty) return;

    final generation = _connectGeneration;
    final trimmedBase = session.terminal.trimmedTopRows;
    final expectedReflowGen = session.terminal.reflowGen;
    final expectedEraseGen = session.terminal.eraseScrollbackGen;

    final batchesToFetch = <(int, int, List<(int, int, int)>)>[];
    for (final (startRow, rowCount) in missingRanges) {
      if (rowCount <= 0) continue;
      final firstAbsPage = (trimmedBase + startRow) ~/ kScrollbackPageSize;
      final lastAbsPage =
          (trimmedBase + startRow + rowCount - 1) ~/ kScrollbackPageSize;
      int? runStart;
      var runEnd = 0;
      var runClaims = <(int, int, int)>[];
      void flushRun() {
        if (runStart != null && runEnd > runStart! && runClaims.isNotEmpty) {
          batchesToFetch.add((runStart!, runEnd - runStart!, runClaims));
        }
        runStart = null;
        runClaims = <(int, int, int)>[];
      }

      for (var p = firstAbsPage; p <= lastAbsPage; p++) {
        final key = (expectedReflowGen, expectedEraseGen, p);
        if (session.inFlightScrollbackPages.add(key)) {
          final pageStart = max(
            startRow,
            p * kScrollbackPageSize - trimmedBase,
          );
          final pageEnd = min(
            startRow + rowCount,
            (p + 1) * kScrollbackPageSize - trimmedBase,
          );
          if (pageEnd > pageStart) {
            runStart ??= pageStart;
            runEnd = pageEnd;
            runClaims.add(key);
          } else {
            session.inFlightScrollbackPages.remove(key);
          }
        } else {
          flushRun();
        }
      }
      flushRun();
    }

    for (final (batchStart, batchCount, claimedKeys) in batchesToFetch) {
      unawaited(() async {
        var needsFollowUp = false;
        try {
          final res = await _client.fetchTerminalRows(
            sessionId: sessionId,
            startRow: batchStart,
            rowCount: batchCount,
          );
          if (_isStale(generation) ||
              _disposed ||
              !_sessions.contains(session)) {
            return;
          }
          final page = TerminalRowsPageData.fromMap(res);
          final applied = session.terminal.applyFetchedRows(
            page,
            expectedReflowGen: expectedReflowGen,
            protectFirstVirtualRow: firstVirtualRow,
            protectLastVirtualRow: lastVirtualRow,
          );
          if (!applied &&
              (session.terminal.reflowGen != expectedReflowGen ||
                  session.terminal.eraseScrollbackGen != expectedEraseGen ||
                  session.terminal.trimmedTopRows != trimmedBase)) {
            needsFollowUp = true;
          }
          if (runningUnderFlutterTest() && mounted) {
            setState(() {});
          }
        } on TriageAuthException {
          _routeStaleAuthFailure(generation);
        } catch (e) {
          if (isUnsupportedTerminalSyncError(e) &&
              !_isStale(generation) &&
              !_disposed &&
              _sessions.contains(session)) {
            if (mounted) {
              setState(session.markUnsupportedSyncDaemon);
            } else {
              session.markUnsupportedSyncDaemon();
            }
            return;
          }
          tdbg(
            'scrollback.fetch',
            'fetchTerminalRows failed for $sessionId: $e',
          );
        } finally {
          for (final k in claimedKeys) {
            session.inFlightScrollbackPages.remove(k);
          }
          if (needsFollowUp &&
              !_isStale(generation) &&
              !_disposed &&
              _sessions.contains(session)) {
            _fetchScrollbackRowsForSession(
              session,
              firstVirtualRow,
              lastVirtualRow,
            );
          }
        }
      }());
    }
  }

  Future<void> _refreshSessionSnapshot(
    SessionVm session, {
    bool includeHistory = false,
    bool forceSubscribe = false,
    bool allowRestore = true,
    bool forceRestore = false,
    bool rethrowReviveFailure = false,
    required int owningGeneration,
  }) async {
    if (!_isClientConnected ||
        !session.isRemote ||
        session.unsupportedSyncDaemon) {
      return;
    }
    final sessionId = _sessionIdFor(session);
    if (sessionId == null) return;
    int? refreshAttempt;
    while (true) {
      if (!_clientInitialized ||
          !_client.isConnected ||
          !session.isRemote ||
          session.unsupportedSyncDaemon ||
          _isStale(owningGeneration) ||
          _disposed ||
          !_sessions.contains(session)) {
        return;
      }
      refreshAttempt = _refreshClaims.claim(sessionId, owningGeneration);
      if (refreshAttempt != null) break;
      if (!includeHistory && !forceSubscribe && !forceRestore) {
        debugPrint(
          'Skipping delta terminal sync for $sessionId: sync already in flight',
        );
        return;
      }
      final inflight = _inFlightRefreshDone[sessionId];
      if (inflight == null) {
        _refreshHistoryFollowUp.add(sessionId);
        if (forceRestore) _refreshForceRestoreFollowUp.add(sessionId);
        return;
      }
      await inflight.future;
    }
    final doneCompleter = Completer<void>();
    _inFlightRefreshDone[sessionId] = doneCompleter;
    try {
      final cachedSize = TerminalPane.getCachedTerminalSize(session.title);
      final targetRows =
          session.ownFittedRows ?? cachedSize?.$1 ?? session.lastFittedRows;
      final targetCols =
          session.ownFittedCols ?? cachedSize?.$2 ?? session.lastFittedCols;
      final (int, int)? knownTargetSize =
          (targetRows != null && targetCols != null)
          ? (targetRows, targetCols)
          : null;
      final (int, int)? syncSize =
          knownTargetSize ??
          (session.isExited ? _estimatedTerminalRestoreSize(null) : null);
      final shouldResizeHost =
          _clientForeground &&
          knownTargetSize != null &&
          (session.hostSizeCols != knownTargetSize.$2 ||
              session.hostSizeRows != knownTargetSize.$1);
      final forceFull =
          includeHistory ||
          forceSubscribe ||
          !session.loaded ||
          session.isExited ||
          session.terminal.lastFrameSeq == 0;
      final wantSubscribe =
          forceSubscribe ||
          _subscriptionIds.containsValue(sessionId) ||
          includeHistory ||
          !session.loaded;

      if (session.isExited) {
        _pendingInput.forget(sessionId);
      }

      final canRestore = forceRestore || (allowRestore && !session.exitedLive);
      final probeExitedFirst =
          canRestore &&
          !forceRestore &&
          !session.isExited &&
          (!session.loaded || _pendingInput.hasPending(sessionId));
      var syncRes = await _client.syncTerminalSession(
        sessionId: sessionId,
        clientId: _clientId,
        mode: 'Observer',
        cols: syncSize?.$2,
        rows: syncSize?.$1,
        resizePty: shouldResizeHost,
        restoreIfExited: canRestore && !probeExitedFirst,
        subscribe: wantSubscribe,
        knownFrameSeq: forceFull ? 0 : session.terminal.lastFrameSeq,
      );
      if (_isStale(owningGeneration) ||
          _disposed ||
          !_sessions.contains(session)) {
        return;
      }

      var responseObj = _asMap(syncRes['response']) ?? syncRes;
      var snapshot = _asMap(responseObj['snapshot']);
      var revivedFromProbe = false;
      if (canRestore &&
          probeExitedFirst &&
          (snapshot?['exited'] as bool? ?? false) &&
          snapshot?['exited_live'] != true) {
        _pendingInput.forget(sessionId);
        revivedFromProbe = true;
        final restoreSize = syncSize ?? _estimatedTerminalRestoreSize(null);
        syncRes = await _client.syncTerminalSession(
          sessionId: sessionId,
          clientId: _clientId,
          mode: 'Observer',
          cols: restoreSize.$2,
          rows: restoreSize.$1,
          resizePty: shouldResizeHost,
          restoreIfExited: true,
          subscribe: wantSubscribe,
          knownFrameSeq: 0,
        );
        if (_isStale(owningGeneration) ||
            _disposed ||
            !_sessions.contains(session)) {
          return;
        }
        responseObj = _asMap(syncRes['response']) ?? syncRes;
        snapshot = _asMap(responseObj['snapshot']);
      }
      final frameMap = _asMap(responseObj['frame']);
      final exited = snapshot?['exited'] as bool? ?? false;
      final rawSubId = responseObj['subscription_id']?.toString() ?? '';
      if (wantSubscribe && !exited && rawSubId.isEmpty) {
        throw Exception(
          'sync_terminal returned no subscription id for $sessionId',
        );
      }

      final wasLoaded = session.loaded;
      final prevExited = session.isExited || revivedFromProbe;
      final prevCwd = session.cwd;
      final prevAgent = session.agent;
      final prevBracketedPaste = session.bracketedPasteEnabled;
      final prevPendingApproval = session.pendingApproval;
      final prevPendingApprovalReason = session.pendingApprovalReason;

      final prevSubId = session.syncSubscriptionId;
      if (exited || wantSubscribe) {
        _subscriptionIds.removeWhere((_, id) => id == sessionId);
        if (!exited && rawSubId.isNotEmpty) {
          session.syncSubscriptionId = rawSubId;
          _subscriptionIds[rawSubId] = sessionId;
        } else {
          session.syncSubscriptionId = null;
        }
        if (session.syncSubscriptionId != prevSubId) {
          session.lastSyncedServerFrameSeq = 0;
        }
      }

      var frameApplied = false;
      if (frameMap != null && frameMap.isNotEmpty) {
        final frame = TerminalSyncFrameData.fromMap(frameMap);
        final shouldApplyFrame =
            forceFull ||
            revivedFromProbe ||
            session.syncSubscriptionId != prevSubId ||
            frame.frameSeq == 0 ||
            frame.frameSeq > session.lastSyncedServerFrameSeq;
        if (shouldApplyFrame) {
          session.applyTerminalSyncFrame(
            frame,
            notifyReplay: forceFull || revivedFromProbe,
            snapshot: snapshot,
          );
          if (frame.frameSeq > 0 && session.syncSubscriptionId != null) {
            session.lastSyncedServerFrameSeq = frame.frameSeq;
          }
          frameApplied = true;
        }
      } else if (snapshot != null && runningUnderFlutterTest()) {
        final fallbackRows = _plainRowsFromSnapshot(snapshot);
        if (fallbackRows.isNotEmpty) {
          session.rows
            ..clear()
            ..addAll(fallbackRows);
          frameApplied = true;
        }
      }

      session.unsupportedSyncDaemon = false;
      session.hasInputLease = !exited && _attachGrantsInputLease(syncRes);
      if (exited) {
        _pendingInput.forget(sessionId);
      }

      if (snapshot != null) {
        session.agent = _asMap(snapshot['agent']);
        session.applySnapshotMeta(snapshot);
        final snapshotCwd = snapshot['current_working_directory']?.toString();
        if (snapshotCwd != null) {
          session.cwd = snapshotCwd;
        }
        final contextObj = _asMap(snapshot['context']);
        if (contextObj != null) {
          session.applyContext(
            repoRoot:
                contextObj['repository_root']?.toString() ?? session.repoRoot,
            worktreeRoot:
                contextObj['worktree_root']?.toString() ?? session.worktreeRoot,
            branch: contextObj['branch']?.toString() ?? session.branch,
            cwd: snapshotCwd ?? session.cwd,
          );
        }
        if (!frameApplied) {
          final bracketedPaste =
              snapshot['bracketed_paste_enabled'] as bool? ?? false;
          session.setBracketedPasteEnabled(bracketedPaste);
        }
      }

      final sizeObj = _asMap(snapshot?['size']);
      final reportedCols = (sizeObj?['cols'] as num?)?.toInt();
      final reportedRows = (sizeObj?['rows'] as num?)?.toInt();
      final effectiveSyncSize =
          syncSize ??
          (revivedFromProbe ? _estimatedTerminalRestoreSize(null) : null);
      final drivenSize =
          (!exited &&
              (shouldResizeHost || (prevExited && effectiveSyncSize != null)))
          ? (shouldResizeHost ? knownTargetSize : effectiveSyncSize)
          : null;
      final hostSize =
          drivenSize ??
          (reportedCols == null || reportedRows == null
              ? null
              : (reportedRows, reportedCols));
      if (hostSize != null) {
        session.hostSizeCols = hostSize.$2;
        session.hostSizeRows = hostSize.$1;
        if (session.ownFittedCols != hostSize.$2 ||
            session.ownFittedRows != hostSize.$1) {
          TerminalPane.invalidateCachedResizeOut(session.title);
        }
      }
      final fittedCols =
          drivenSize?.$2 ?? knownTargetSize?.$2 ?? reportedCols ?? 80;
      final fittedRows =
          drivenSize?.$1 ?? knownTargetSize?.$1 ?? reportedRows ?? 24;
      session.lastFittedCols = fittedCols;
      session.lastFittedRows = fittedRows;
      session.inFlightCols = null;
      session.inFlightRows = null;

      session.loaded = true;
      if (exited) {
        if (snapshot?['exited_live'] == true || (wasLoaded && !prevExited)) {
          session.exitedLive = true;
        }
        session.markExited();
      } else {
        session.exitedLive = false;
        session.restartError = null;
      }

      final hasLiveSubscription =
          (!exited && wantSubscribe && rawSubId.isNotEmpty) ||
          _subscriptionIds.containsValue(sessionId);
      final agentChanged = !mapEquals(prevAgent, session.agent);
      final nextStatus = exited
          ? 'exited'
          : (hasLiveSubscription ? 'attached' : session.status);
      final nextStatusColor = exited
          ? const Color(0xff7f8b8d)
          : (hasLiveSubscription
                ? const Color(0xff7fd1c7)
                : session.statusColor);
      final uiChanged =
          !wasLoaded ||
          forceFull ||
          frameApplied ||
          agentChanged ||
          session.cwd != prevCwd ||
          session.bracketedPasteEnabled != prevBracketedPaste ||
          session.pendingApproval != prevPendingApproval ||
          session.pendingApprovalReason != prevPendingApprovalReason ||
          prevExited != exited ||
          session.status != nextStatus ||
          session.statusColor != nextStatusColor;

      void applyUiFields() {
        session.isExited = exited;
        session.status = nextStatus;
        session.statusColor = nextStatusColor;
      }

      if (uiChanged && mounted) {
        setState(applyUiFields);
      } else {
        applyUiFields();
      }
    } on TriageAuthException {
      if (!_isStale(owningGeneration)) {
        session.hasInputLease = false;
      }
      if (includeHistory || forceSubscribe || rethrowReviveFailure) rethrow;
      _routeStaleAuthFailure(owningGeneration);
    } catch (e) {
      if (!_isStale(owningGeneration)) {
        session.hasInputLease = false;
        if (isUnsupportedTerminalSyncError(e) && _sessions.contains(session)) {
          if (mounted) {
            setState(session.markUnsupportedSyncDaemon);
          } else {
            session.markUnsupportedSyncDaemon();
          }
        }
      }
      if (includeHistory || forceSubscribe || rethrowReviveFailure) rethrow;
      debugPrint('Terminal sync refresh failed for $sessionId: $e');
    } finally {
      _refreshClaims.release(sessionId, refreshAttempt);
      if (identical(_inFlightRefreshDone[sessionId], doneCompleter)) {
        _inFlightRefreshDone.remove(sessionId);
      }
      if (!doneCompleter.isCompleted) {
        doneCompleter.complete();
      }
      _scheduleHistoryFollowUp(session, sessionId);
    }
  }

  /// Re-runs a history refresh that coalesce-dropped behind the one that just
  /// landed. Detached: no awaited caller sees a rethrow, so a failure here
  /// would be an unhandled async error and an auth failure would strand the
  /// app "Connected" on a dead token. Route both locally.
  void _scheduleHistoryFollowUp(SessionVm session, String sessionId) {
    // Check-then-remove: a bail below (disconnected, or a session object
    // from a daemon we left) must preserve a flag the current generation
    // set, so the in-flight refresh that owns it still runs the follow-up.
    if (!_refreshHistoryFollowUp.contains(sessionId) ||
        !_isClientConnected ||
        !_sessions.contains(session)) {
      return;
    }
    _refreshHistoryFollowUp.remove(sessionId);
    final forceRestore = _refreshForceRestoreFollowUp.remove(sessionId);
    final followUpGeneration = _connectGeneration;
    unawaited(
      _refreshSessionSnapshot(
        session,
        includeHistory: true,
        forceRestore: forceRestore,
        owningGeneration: followUpGeneration,
      ).catchError((Object e, StackTrace stack) {
        if (e is! TriageAuthException) {
          debugPrint(
            'History follow-up refresh failed for $sessionId: $e\n$stack',
          );
          return;
        }
        // A stale 401 must not wipe the current token, but the follow-up
        // may straddle a reconnect and hold a genuine one: revalidate
        // rather than drop it.
        _routeStaleAuthFailure(followUpGeneration);
      }),
    );
  }

  /// True when the attempt owning [owningGeneration] is stale: the widget is
  /// gone, or a switch or reconnect superseded it.
  bool _isStale(int owningGeneration) =>
      _disposed || owningGeneration != _connectGeneration;

  /// Routes a rejected token: stale context revalidates against the current
  /// daemon (a straddling load may hold a genuine 401), current context pairs.
  void _routeStaleAuthFailure(int owningGeneration) {
    debugPrint(
      'Routing auth failure (owning=$owningGeneration '
      'current=$_connectGeneration pairing=$_needsPairing)',
    );
    if (_needsPairing) return;
    if (_isStale(owningGeneration)) {
      unawaited(_revalidateTokenAndMaybePair());
      return;
    }
    unawaited(_showPairingChallenge(_connectGeneration, _activeServerId));
  }

  /// The resubscribe unit both the select and reconnect paths perform:
  /// atomically subscribe and synchronize full viewport + mode state. Callers
  /// hold a resubscribe claim across it, drain afterwards once they have
  /// confirmed the attempt is still current, and own error routing.
  /// [owningGeneration] bails the unit as soon as a switch or reconnect
  /// supersedes it, so a stale attempt never mutates the new daemon's maps.
  Future<void> _resubscribeAndRefreshHistory(
    SessionVm session,
    String sessionId, {
    required int owningGeneration,
  }) async {
    if (_isStale(owningGeneration)) return;
    await _refreshSessionSnapshot(
      session,
      includeHistory: true,
      forceSubscribe: true,
      owningGeneration: owningGeneration,
    );
  }

  String? _sessionIdFor(SessionVm session) {
    return session.remoteSessionId;
  }

  void _createSession(NewSessionShell preferredShell) async {
    // The daemon this creation belongs to. As in the load path, a switch or
    // reconnect mid-creation must not subscribe, attach, or plant a tile on
    // the new daemon under the old daemon's session id.
    final createGeneration = _connectGeneration;
    if (_isClientConnected) {
      setState(() {
        _newSessionShell = preferredShell;
        _connectionStatus = 'Creating session...';
        _connectionStatusColor = const Color(0xffffc857);
      });
      String sessionId = '';
      String? subId;
      void rollbackPartialCreate() {
        if (_isStale(createGeneration)) return;
        if (subId != null && subId.isNotEmpty) {
          _subscriptionIds.remove(subId);
        }
        if (sessionId.isNotEmpty) {
          _pendingEvents.remove(sessionId);
        }
      }

      try {
        Object? lastSpawnError;
        var spawned = false;
        for (final shell in newSessionShellFallbackChain(preferredShell)) {
          try {
            final startedId = await _client.startSession(
              command: shell.command,
              args: shell.args,
            );
            // `startSession` degrades a response with no `session_id` to '',
            // which there is nothing to subscribe or attach to. Treat it as a
            // failed attempt so the chain keeps going instead of breaking out
            // into a create that silently does nothing and strands the rail on
            // "Creating session...".
            if (startedId.isEmpty) {
              lastSpawnError = Exception(
                'daemon returned no session id for ${shell.command}',
              );
              continue;
            }
            sessionId = startedId;
            spawned = true;
            break;
          } on TriageAuthException {
            // Credentials, not the shell: no other command will fare better,
            // and the pairing screen needs this to propagate.
            rethrow;
          } catch (e) {
            lastSpawnError = e;
          }
        }
        if (!spawned) {
          throw lastSpawnError ?? Exception('no shell could be started');
        }
        if (sessionId.isNotEmpty) {
          // A switch during the spawn above leaves a session id belonging
          // to the daemon we left: bail before subscribing under it.
          if (_isStale(createGeneration)) return;
          final cachedSize = TerminalPane.getLastFittedWorkspaceSize();
          final syncRes = await _client.syncTerminalSession(
            sessionId: sessionId,
            clientId: _clientId,
            mode: 'InteractiveController',
            cols: cachedSize?.$2,
            rows: cachedSize?.$1,
            resizePty: _clientForeground && cachedSize != null,
            restoreIfExited: false,
            subscribe: true,
            knownFrameSeq: 0,
          );
          // The daemon changed under us: this snapshot belongs to the one
          // we left, and the tile below must not land on the new rail.
          if (_isStale(createGeneration)) return;
          final responseObj = _asMap(syncRes['response']) ?? syncRes;
          final snapshot = _asMap(responseObj['snapshot']);
          final frameMap = _asMap(responseObj['frame']);
          final exited = snapshot?['exited'] as bool? ?? false;
          final rawSubId = responseObj['subscription_id']?.toString() ?? '';
          if (!exited && rawSubId.isEmpty) {
            throw Exception(
              'sync_terminal returned no subscription id for $sessionId',
            );
          }
          _subscriptionIds.removeWhere((_, id) => id == sessionId);
          if (rawSubId.isNotEmpty) {
            subId = rawSubId;
            _subscriptionIds[rawSubId] = sessionId;
          }

          final contextObj = _asMap(snapshot?['context']);
          final branch = contextObj?['branch']?.toString();
          final repoRoot = contextObj?['repository_root']?.toString();
          final worktreeRoot = contextObj?['worktree_root']?.toString();
          final cwd = snapshot?['current_working_directory']?.toString();
          final plainRows = _plainRowsFromSnapshot(snapshot);

          final session = SessionVm(
            title: 'triage / $sessionId',
            sessionId: sessionId,
            branch: branch,
            repoRoot: repoRoot,
            worktreeRoot: worktreeRoot,
            cwd: cwd,
            status: exited ? 'exited' : 'attached',
            statusColor: exited
                ? const Color(0xff7f8b8d)
                : const Color(0xff7fd1c7),
            icon: Icons.terminal,
            rows: plainRows.isEmpty
                ? [_plainRow('Attached to session $sessionId')]
                : plainRows,
            isRemote: true,
            isExited: exited,
            loaded: true,
          );
          session.syncSubscriptionId = subId;
          session.hasInputLease = !exited && _attachGrantsInputLease(syncRes);
          final sizeObj = _asMap(snapshot?['size']);
          final reportedRows = (sizeObj?['rows'] as num?)?.toInt();
          final reportedCols = (sizeObj?['cols'] as num?)?.toInt();
          final drivenSize = (_clientForeground && !exited) ? cachedSize : null;
          final hostSize =
              drivenSize ??
              (reportedCols == null || reportedRows == null
                  ? null
                  : (reportedRows, reportedCols));
          if (hostSize != null) {
            session.hostSizeCols = hostSize.$2;
            session.hostSizeRows = hostSize.$1;
          }
          session.snippet = snapshot?['snippet'] as String?;
          session.snippetDetail = snapshot?['snippet_detail'] as String?;
          session.agent = _asMap(snapshot?['agent']);
          session.applySnapshotMeta(snapshot);
          final bracketedPaste =
              snapshot?['bracketed_paste_enabled'] as bool? ?? false;
          session.setBracketedPasteEnabled(bracketedPaste);
          _setupSessionInputListener(session);
          if (frameMap != null && frameMap.isNotEmpty) {
            final frame = TerminalSyncFrameData.fromMap(frameMap);
            session.applyTerminalSyncFrame(
              frame,
              notifyReplay: true,
              snapshot: snapshot,
            );
          }

          // Rank it above everything already on the rail. The daemon has no
          // output for a session it just spawned, so it reports activity 0, and
          // a session left at 0 sorts as "never active", sinking the one just
          // asked for to the bottom on the next re-group. Derived from the
          // stamps already in hand rather than from `DateTime.now()`, which
          // would rank a local clock against daemon-issued ones: a client
          // running behind the daemon would bury the new session, the exact
          // outcome this is here to prevent. The real stamp arrives with the
          // next context fetch and takes over.
          session.lastInteractionMs = _nextLocalActivityStamp();

          setState(() {
            // The daemon broadcasts session_started at spawn, so the push can
            // land while this create was still awaiting subscribe/attach,
            // planting a placeholder the push handler could not yet match to
            // a tile. Replace it in place instead of inserting a second tile
            // for one session: duplicates share one rail key and one input
            // lease, rendering stuck twins that fight over keystrokes.
            final existingIndex = _sessions.indexWhere(
              (s) => s.remoteSessionId == sessionId,
            );
            if (existingIndex != -1) {
              _sessions[existingIndex].dispose();
              _sessions[existingIndex] = session;
              _selectedIndex = existingIndex;
              _closeChatWorkspace();
              // Same controller swap as the load path: a pane mounted for the
              // placeholder keeps listening to its controller otherwise.
              TerminalPane.rebindSessionController(
                session.title,
                session.terminalController,
              );
            } else {
              _sessions.insert(0, session);
              _selectedIndex = 0;
              _closeChatWorkspace();
            }
            _connectionStatus = 'Connected to Daemon';
            _connectionStatusColor = const Color(0xff7fd1c7);
          });
          // Insertion alone leaves it outside every group (rendered under no
          // header, above the first one) until something else triggers a
          // re-group. Place it in its repository now, keeping the selection that
          // was just set on it.
          _regroupRail();

          // Drain and replay any pending events that arrived during attach
          final pending = _pendingEvents.remove(sessionId);
          if (pending != null) {
            for (final msg in pending) {
              _onWebSocketEvent(msg);
            }
          }
          // Host re-sync to our real width is deferred to the first view fit
          // (_onSessionViewFit); doing it here would use an estimated size,
          // since the terminal view has not laid out yet.
        }
      } on TriageAuthException {
        rollbackPartialCreate();
        _routeStaleAuthFailure(createGeneration);
        return;
      } catch (e, stackTrace) {
        // A superseded attempt is not a failure of the new daemon: it bails
        // silently, touching neither map (both now belong to the new
        // generation) nor the status line.
        if (_isStale(createGeneration)) return;
        // Roll back partial state so a failed create doesn't strand a subscription
        // id or accumulate buffered events for a session that will never appear.
        rollbackPartialCreate();
        // The daemon's reason (e.g. "spawning PTY child") is the only clue the
        // user gets; swallowing it left the rail showing a bare failure with
        // nothing to act on. The trace distinguishes a spawn failure from a
        // later subscribe/attach one, which the message alone does not.
        debugPrint('Failed to create session: $e\n$stackTrace');
        if (isUnsupportedTerminalSyncError(e)) {
          setState(() {
            if (sessionId.isNotEmpty) {
              final existingIndex = _sessions.indexWhere(
                (s) => s.remoteSessionId == sessionId,
              );
              if (existingIndex != -1) {
                _sessions[existingIndex].markUnsupportedSyncDaemon();
                _selectedIndex = existingIndex;
              }
            }
            _connectionStatus = kUnsupportedTerminalSyncMessage;
            _connectionStatusColor = const Color(0xffff6b6b);
          });
          return;
        }
        setState(() {
          _connectionStatus = 'Error creating session';
          _connectionStatusColor = const Color(0xffff6b6b);
        });
      }
      return;
    }

    final scratchId = _createdSessionCount + 1;
    final session = SessionVm(
      title: 'triage / scratch-$scratchId',
      branch: 'experiment/flutter-spike',
      status: 'idle',
      statusColor: const Color(0xff7f8b8d),
      icon: Icons.add_circle_outline,
      rows: [
        _promptRow('triage session new'),
        _plainRow('created scratch session $scratchId'),
        _plainRow(''),
        _plainRow('ready'),
      ],
    );
    _setupSessionInputListener(session);

    setState(() {
      _closeChatWorkspace();
      _createdSessionCount = scratchId;
      _sessions.insert(0, session);
      _selectedIndex = 0;
    });
  }

  Future<void> _restartExitedSession(SessionVm session) async {
    if (!_client.isConnected || !session.isRemote || session.restarting) return;
    final sid = _sessionIdFor(session);
    if (sid == null) return;
    final restartGeneration = _connectGeneration;
    setState(() {
      session.restarting = true;
      session.restartError = null;
    });
    try {
      var waited = 0;
      while (waited < 4) {
        final inFlight = _inFlightRefreshDone[sid];
        if (inFlight == null || inFlight.isCompleted) break;
        waited += 1;
        await inFlight.future;
        if (_isStale(restartGeneration) ||
            _disposed ||
            !_client.isConnected ||
            !_sessions.contains(session)) {
          return;
        }
      }
      if (session.isExited) {
        await _refreshSessionSnapshot(
          session,
          includeHistory: true,
          forceRestore: true,
          rethrowReviveFailure: true,
          owningGeneration: restartGeneration,
        );
      }
      if (!_isStale(restartGeneration) &&
          _sessions.contains(session) &&
          !session.isExited) {
        session.exitedLive = false;
        session.restartError = null;
        session.focusCursorOnNextDisplay();
      }
    } on TriageAuthException {
      _routeStaleAuthFailure(restartGeneration);
    } catch (e, stack) {
      if (!_isStale(restartGeneration)) {
        debugPrint('Failed to restart exited session $sid: $e\n$stack');
        session.restartError = 'Failed to restart session';
      }
    } finally {
      if (!_disposed && mounted && _sessions.contains(session)) {
        setState(() {
          session.restarting = false;
        });
      } else {
        session.restarting = false;
      }
    }
  }

  Future<void> _closeSession(SessionVm session) async {
    final confirmed = await _confirmCloseSession(session);
    if (confirmed != true) {
      if (mounted) {
        session.focusCursorOnNextDisplay();
      }
      return;
    }

    final sessionId = session.remoteSessionId;
    final closeGeneration = _connectGeneration;

    if (_isClientConnected && sessionId != null) {
      try {
        await _client.shutdownSession(sessionId: sessionId);
      } on TriageAuthException {
        _routeStaleAuthFailure(closeGeneration);
        return;
      } catch (e) {
        debugPrint('Failed to shutdown session: ${e.toString()}');
      }
    }

    // The dialog and shutdown RPC both await; the State may have been disposed
    // in the meantime, so guard setState to avoid throwing on a dead widget.
    if (!mounted) return;

    setState(() {
      final index = _sessions.indexOf(session);
      if (index != -1) {
        _sessions.removeAt(index);
        session.dispose();
        TerminalPane.destroySession(session.title);
        final removedId = _sessionIdFor(session) ?? session.remoteSessionId;
        if (removedId != null) {
          _pendingInput.forget(removedId);
          _pendingEvents.remove(removedId);
          _subscriptionIds.removeWhere((_, id) => id == removedId);
        }
        if (_selectedIndex >= _sessions.length) {
          _selectedIndex = _sessions.isEmpty ? 0 : _sessions.length - 1;
        }
      }
    });

    // Drop the pin with the session. A pin naming a session that is merely not
    // running is deliberately kept: that is the slot being held for when it
    // comes back, but a session closed on purpose is never coming back under
    // that id, so its pin is dead weight: it would keep the reset control
    // showing with no indicator anywhere to explain it, and sit in this
    // server's preferences forever.
    if (sessionId != null) {
      if (_pins.sessionIds.contains(sessionId)) {
        _applyPins(unpin(_pins, sessionId: sessionId));
      }
      if (_customLabels.containsKey(sessionId) ||
          _customLabels.containsKey('triage / $sessionId')) {
        _customLabels.remove(sessionId);
        _customLabels.remove('triage / $sessionId');
        unawaited(_persistCustomLabels());
        if (_clientInitialized && _client.isConnected) {
          unawaited(
            _client
                .setSessionCustomLabel(sessionId: sessionId, customLabel: null)
                .catchError((_) {}),
          );
        }
      }
    }
  }

  Future<void> _toggleSessionJudgePolicy(SessionVm session) async {
    final sessionId = session.remoteSessionId;
    if (!_isClientConnected || sessionId == null) return;
    final judgeGeneration = _connectGeneration;
    final nextState = !session.judgePolicyEffective;
    try {
      final updated = await _client.setSessionJudgePolicy(sessionId, nextState);
      if (updated != null && mounted) {
        setState(() {
          session.applyJudgePolicy(
            explicit: updated.explicit,
            effective: updated.effective,
          );
        });
      }
    } on TriageAuthException {
      _routeStaleAuthFailure(judgeGeneration);
    } catch (e) {
      debugPrint('Failed to set judge policy for $sessionId: $e');
    }
  }

  Future<bool?> _confirmCloseSession(SessionVm session) {
    return showDialog<bool>(
      context: context,
      barrierColor: Colors.black.withValues(alpha: 0.55),
      builder: (dialogContext) {
        return AlertDialog(
          backgroundColor: const Color(0xff161b1d),
          shape: RoundedRectangleBorder(
            borderRadius: BorderRadius.circular(16),
            side: const BorderSide(color: Color(0xff2a3437)),
          ),
          title: const Text(
            'Close session?',
            style: TextStyle(
              color: Color(0xffcdd7d6),
              fontSize: 18,
              fontWeight: FontWeight.w700,
            ),
          ),
          content: Text(
            session.isRemote
                ? 'This ends the terminal session "${session.title}" and its '
                      'running processes. This cannot be undone.'
                : 'This closes the terminal session "${session.title}". This '
                      'cannot be undone.',
            style: const TextStyle(color: Color(0xff9aa6a8), height: 1.4),
          ),
          actionsPadding: const EdgeInsets.fromLTRB(16, 0, 16, 16),
          actions: [
            TextButton(
              onPressed: () => Navigator.of(dialogContext).pop(false),
              style: TextButton.styleFrom(
                foregroundColor: const Color(0xff7f8b8d),
              ),
              child: const Text('Cancel'),
            ),
            ElevatedButton(
              onPressed: () => Navigator.of(dialogContext).pop(true),
              style: ElevatedButton.styleFrom(
                backgroundColor: const Color(0xffb3443f),
                foregroundColor: Colors.white,
                padding: const EdgeInsets.symmetric(
                  horizontal: 20,
                  vertical: 12,
                ),
                shape: RoundedRectangleBorder(
                  borderRadius: BorderRadius.circular(8),
                ),
              ),
              child: const Text('Close session'),
            ),
          ],
        );
      },
    );
  }

  Future<void> _showSessionContextMenu(
    SessionVm session,
    Offset position,
  ) async {
    final overlay =
        Overlay.of(context).context.findRenderObject() as RenderBox?;
    if (overlay == null) return;
    final rect = RelativeRect.fromRect(
      position & Size.zero,
      Offset.zero & overlay.size,
    );

    final hasLabel = session.trimmedCustomLabel != null;
    _contextMenuOpen = true;
    final String? result;
    try {
      result = await showMenu<String>(
        context: context,
        position: rect,
        color: const Color(0xff1b2327),
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(8),
          side: const BorderSide(color: Color(0xff334044)),
        ),
        items: [
          PopupMenuItem<String>(
            value: 'edit_label',
            height: 38,
            padding: const EdgeInsets.symmetric(horizontal: 14),
            child: Row(
              children: [
                Icon(
                  hasLabel ? Icons.edit_outlined : Icons.label_outline,
                  size: 16,
                  color: const Color(0xff7fd1c7),
                ),
                const SizedBox(width: 10),
                Expanded(
                  child: Text(
                    hasLabel
                        ? 'Edit custom label...'
                        : 'Assign custom label...',
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      color: Color(0xffcdd7d6),
                      fontSize: 13,
                    ),
                  ),
                ),
              ],
            ),
          ),
          if (hasLabel)
            PopupMenuItem<String>(
              value: 'clear_label',
              height: 38,
              padding: const EdgeInsets.symmetric(horizontal: 14),
              child: const Row(
                children: [
                  Icon(
                    Icons.label_off_outlined,
                    size: 16,
                    color: Color(0xffe06c75),
                  ),
                  SizedBox(width: 10),
                  Expanded(
                    child: Text(
                      'Clear custom label',
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(color: Color(0xffcdd7d6), fontSize: 13),
                    ),
                  ),
                ],
              ),
            ),
        ],
      );
    } finally {
      _contextMenuOpen = false;
    }

    if (!mounted || result == null) return;

    if (result == 'edit_label') {
      await _openCustomLabelDialog(session);
    } else if (result == 'clear_label') {
      _setSessionCustomLabel(session, null);
    }
  }

  Future<void> _openCustomLabelDialog(SessionVm session) async {
    final result = await showDialog<String>(
      context: context,
      barrierColor: Colors.black.withValues(alpha: 0.55),
      builder: (dialogContext) =>
          _CustomLabelDialog(initialLabel: session.customLabel),
    );

    if (!mounted) return;
    if (result != null) {
      _setSessionCustomLabel(session, result);
    }
    session.focusCursorOnNextDisplay();
  }

  bool _allowExit = false;
  bool _exitDialogInFlight = false;

  Future<void> _handlePopInvoked(bool didPop, dynamic result) async {
    if (didPop || _allowExit || _exitDialogInFlight || !mounted) return;
    _exitDialogInFlight = true;
    final bool? shouldLeave;
    try {
      shouldLeave = await _showExitConfirmationDialog();
    } finally {
      _exitDialogInFlight = false;
    }
    if (shouldLeave == true && mounted) {
      setState(() => _allowExit = true);
      allowWebExit();
      await SystemNavigator.pop();
      Future.delayed(const Duration(seconds: 1), () {
        resetWebExit();
        if (mounted) {
          setState(() => _allowExit = false);
        }
      });
    }
  }

  Future<bool?> _showExitConfirmationDialog() {
    return showDialog<bool>(
      context: context,
      barrierColor: Colors.black.withValues(alpha: 0.55),
      builder: (dialogContext) => AlertDialog(
        backgroundColor: const Color(0xff161b1d),
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(16),
          side: const BorderSide(color: Color(0xff2a3437)),
        ),
        title: const Text(
          'Exit Triage?',
          style: TextStyle(
            color: Color(0xffcdd7d6),
            fontSize: 18,
            fontWeight: FontWeight.w700,
          ),
        ),
        content: SizedBox(
          width: 360,
          child: Text(
            kIsWeb
                ? 'Are you sure you want to leave Triage and go back to the previous page?'
                : 'Are you sure you want to exit Triage?',
            style: const TextStyle(
              color: Color(0xff8b9799),
              fontSize: 14,
              height: 1.4,
            ),
          ),
        ),
        actionsPadding: const EdgeInsets.fromLTRB(16, 0, 16, 16),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(dialogContext).pop(false),
            style: TextButton.styleFrom(
              foregroundColor: const Color(0xff7f8b8d),
            ),
            child: const Text('Stay'),
          ),
          FilledButton(
            onPressed: () => Navigator.of(dialogContext).pop(true),
            style: FilledButton.styleFrom(
              backgroundColor: const Color(0xffe06c75),
              foregroundColor: const Color(0xff111517),
            ),
            child: const Text('Leave'),
          ),
        ],
      ),
    );
  }

  @override
  Widget build(BuildContext context) {
    Widget content;
    if (_needsConnectionConfig) {
      content = Scaffold(
        body: Center(
          child: SingleChildScrollView(
            padding: const EdgeInsets.all(24),
            child: ConnectionSettingsForm(
              submitLabel: 'Connect',
              title: 'Connect to a Triage daemon',
              subtitle:
                  'Enter the host, IP, or URL of the device running triaged. '
                  'For example 100.64.2.7, 192.168.1.5:7777, or '
                  'wss://my-mac.tailnet:7777.',
              onSubmit: (raw, label) => _addServer(raw, label: label),
            ),
          ),
        ),
      );
    } else if (_needsPairing) {
      content = Scaffold(
        body: Center(
          child: SingleChildScrollView(
            child: Container(
              width: 520,
              padding: const EdgeInsets.symmetric(horizontal: 28, vertical: 20),
              decoration: BoxDecoration(
                color: const Color(0xff161b1d),
                borderRadius: BorderRadius.circular(16),
                border: Border.all(color: const Color(0xff2a3437)),
                boxShadow: [
                  BoxShadow(
                    color: Colors.black.withValues(alpha: 0.4),
                    blurRadius: 24,
                    offset: const Offset(0, 8),
                  ),
                ],
              ),
              child: _PairingView(
                deviceCode: _pairingDeviceCode,
                expiresAt: _pairingExpiresAt,
                isChallengeLoading: _pairingChallengeLoading,
                challengeError: _pairingChallengeError,
                tailscaleAvailable: _tailscalePairingAvailable,
                onRefreshChallenge: () => _requestPairingChallenge(),
                onTailscaleRetry: () =>
                    _pairViaTailscale(_connectGeneration, _activeServerId),
                onPair: _onPairRequested,
                onCancel: () async {
                  try {
                    await _client.disconnect().catchError((_) {});
                    await _websocketSubscription?.cancel().catchError((_) {});
                    _reconnectTimer?.cancel();
                  } catch (_) {}
                  if (!mounted) return;
                  setState(() {
                    _needsPairing = false;
                    _connectionStatus = 'Offline (Local Mock)';
                    _connectionStatusColor = const Color(0xff7f8b8d);
                  });
                },
              ),
            ),
          ),
        ),
      );
    } else {
      final isNarrow =
          !runningUnderFlutterTest() && MediaQuery.sizeOf(context).width < 768;
      final isMobile = isMobilePlatform() || isNarrow;
      final hasSelectedSession =
          _selectedIndex >= 0 && _selectedIndex < _sessions.length;
      if (!hasSelectedSession) {
        if (_sessions.isNotEmpty) {
          _selectedIndex = 0;
        }
      }

      void collapseRail() {
        if (!_sidebarCollapsed || _railDragging || _draggingRailGroup != null) {
          setState(() {
            _sidebarCollapsed = true;
            _draggingRailGroup = null;
            _railDragging = false;
          });
        }
      }

      void openRail() {
        if (!_sidebarCollapsed) return;
        setState(() => _sidebarCollapsed = false);
        WidgetsBinding.instance.addPostFrameCallback((_) {
          final tileContext = _selectedTileKey.currentContext;
          if (tileContext == null) return;
          Scrollable.ensureVisible(
            tileContext,
            alignment: 0,
            duration: _sessionRailAnimationDuration,
            curve: Curves.easeOutCubic,
          );
        });
      }

      final rail = SessionRail(
        sessions: _sessions,
        sessionGroups: _sessionGroups,
        pins: _pins,
        onResetOrder: _resetRailOrder,
        sortMode: _railSortMode,
        onToggleSortMode: _toggleRailSortMode,
        onUnpinGroup: _unpinGroup,
        onUnpinSession: _unpinSession,
        onSessionContextMenu: _showSessionContextMenu,
        selectedIndex: _selectedIndex,
        selectedTileKey: _selectedTileKey,
        onSelectSession: (index) {
          _selectSession(index);
          if (isMobile) collapseRail();
        },
        onReorderSession: _reorderRail,
        railListKey: _railListKey,
        onRailDragStart: _railDragStarted,
        onRailDragEnd: _railDragEnded,
        draggingGroupKey: _draggingRailGroup,
        onCreateSession: (shell) {
          _createSession(shell);
          if (isMobile) collapseRail();
        },
        selectedShell: _newSessionShell,
        shellOptions: newSessionShellMenuOrderForPlatform(
          defaultTargetPlatform,
        ),
        showShellMenu: showNewSessionShellMenuForPlatform(
          defaultTargetPlatform,
        ),
        connectionStatus: _connectionStatus,
        connectionStatusColor: _connectionStatusColor,
        connected: _isClientConnected,
        serverLabel: _activeServer?.label,
        diskStatus: _daemonStats == null
            ? null
            : formatDiskFree(
                _daemonStats!.diskFreeBytes,
                _daemonStats!.diskTotalBytes,
              ),
        hostStatus: _daemonStats == null
            ? null
            : formatHostStats(
                cpuPercent: _daemonStats!.cpuPercent,
                batteryPercent: _daemonStats!.batteryPercent,
                batteryState: _daemonStats!.batteryState,
              ),
        onOpenSettings: _openConnectionSettings,
        onToggleJudgePolicy: _toggleSessionJudgePolicy,
        chatOpen: _chatOpen,
        chatUnreadCount: _chatChannels.fold<int>(
          0,
          (sum, c) => sum + c.unreadCount,
        ),
        onToggleChat: () {
          if (_chatOpen) {
            setState(_closeChatWorkspace);
          } else {
            _openChatWorkspace();
          }
          if (isMobile) collapseRail();
        },
        isCollapsed: isMobile ? false : _sidebarCollapsed,
        onToggleCollapse: isMobile
            ? collapseRail
            : () {
                setState(() {
                  _sidebarCollapsed = !_sidebarCollapsed;
                  if (_sidebarCollapsed) {
                    _draggingRailGroup = null;
                    _railDragging = false;
                  }
                });
              },
      );

      const emptyWorkspace = Center(
        child: Column(
          mainAxisAlignment: MainAxisAlignment.center,
          children: [
            Icon(Icons.terminal, size: 64, color: Color(0xff263033)),
            SizedBox(height: 16),
            Text(
              'No active sessions',
              style: TextStyle(
                fontSize: 18,
                color: Color(0xff7f8b8d),
                fontWeight: FontWeight.w600,
              ),
            ),
            SizedBox(height: 8),
            Text(
              'Create a new session by clicking the "+" button on the sidebar.',
              style: TextStyle(fontSize: 14, color: Color(0xff7f8b8d)),
            ),
          ],
        ),
      );

      final workspaceInteractive =
          (!isMobile || _sidebarCollapsed) && !_railDragging;
      final currentSession = _sessions.isEmpty ? null : _selectedSession;
      final isWorkspaceObscured = isMobile && !_sidebarCollapsed;
      final Widget workspace = _chatOpen
          ? ChatWorkspace(
              connected: _isClientConnected,
              channels: _chatChannels,
              members: _chatMembers,
              selectedChannelId: _chatSelectedChannelId,
              messages: _chatMessages,
              threadRootId: _chatThreadRootId,
              threadMessages: _chatThreadMessages,
              searchResults: _chatSearchResults,
              searchQuery: _chatSearchQuery,
              loading: _chatLoading,
              errorMessage: _chatError,
              draftText: _chatComposerDraft,
              onDraftChanged: (value) => _chatComposerDraft = value,
              onRetry: () {
                if (!_isClientConnected) return;
                if (_chatChannels.isEmpty ||
                    _chatError?.startsWith('Failed to load chat:') == true) {
                  unawaited(_seedChatState(_connectGeneration));
                } else {
                  unawaited(
                    _loadSelectedChatChannel(
                      markRead: _chatSearchResults == null,
                    ),
                  );
                }
              },
              onBackToTerminal: () => setState(_closeChatWorkspace),
              onOpenRail: isMobile ? openRail : null,
              onSelectChannel: (channelId) {
                setState(() => _switchSelectedChatChannel(channelId));
                if (_isClientConnected) {
                  unawaited(_loadSelectedChatChannel(markRead: true));
                }
              },
              onCreateChannel: (name, topic) =>
                  _runChatAction((generation) async {
                    final created = await _client.chatCreateChannel(
                      name: name,
                      topic: topic,
                    );
                    await _activateReturnedChatChannel(created, generation);
                  }),
              onOpenDm: (targetActor) => _runChatAction((generation) async {
                final opened = await _client.chatOpenDm(targets: [targetActor]);
                await _activateReturnedChatChannel(opened, generation);
              }),
              onSendMessage:
                  (
                    body, {
                    threadRootId,
                    alsoBroadcastToChannel = false,
                    wake,
                  }) => _runChatAction((generation) async {
                    final targetChannelId = _chatSelectedChannelId;
                    await _client.chatSendMessage(
                      channelId: targetChannelId,
                      threadRootId: threadRootId,
                      alsoBroadcastToChannel: alsoBroadcastToChannel,
                      body: body,
                      wake: wake,
                    );
                    if (_disposed ||
                        !mounted ||
                        generation != _connectGeneration ||
                        targetChannelId != _chatSelectedChannelId) {
                      return;
                    }
                    await _loadSelectedChatChannel(
                      markRead: _chatSearchResults == null,
                    );
                  }),
              onOpenThread: (message) {
                final rootId = message.threadRootId ?? message.id;
                setState(() {
                  if (message.channelId.isNotEmpty &&
                      message.channelId != _chatSelectedChannelId) {
                    _switchSelectedChatChannel(message.channelId);
                  }
                  _chatThreadRootId = rootId;
                  _chatThreadMessages = const [];
                });
                if (_isClientConnected) {
                  unawaited(
                    _loadSelectedChatChannel(
                      markRead: _chatSearchResults == null,
                    ),
                  );
                }
              },
              onCloseThread: () {
                setState(() {
                  _chatThreadRootId = null;
                  _chatThreadMessages = const [];
                });
              },
              onApplySignal: (message, signal, {exclusiveClaim = false}) =>
                  _runChatAction((generation) async {
                    final messenger = ScaffoldMessenger.maybeOf(context);
                    final alreadySet = message.signals.any(
                      (s) => s.actorId == 'human' && s.kind == signal,
                    );
                    final res = await _client.chatSignal(
                      channelId: message.channelId,
                      messageId: message.id,
                      signal: signal,
                      remove: alreadySet,
                      exclusiveClaim: !alreadySet && exclusiveClaim,
                    );
                    if (_disposed ||
                        !mounted ||
                        generation != _connectGeneration) {
                      return;
                    }
                    final updatedMap = res['message'] as Map<String, dynamic>?;
                    if (updatedMap != null && _chatSearchResults != null) {
                      final updatedMsg = ChatMessageVm.fromJson(updatedMap);
                      setState(() {
                        _chatSearchResults = [
                          for (final m in _chatSearchResults!)
                            if (m.id == updatedMsg.id &&
                                m.channelId == updatedMsg.channelId)
                              updatedMsg
                            else
                              m,
                        ];
                      });
                    }
                    if (res['applied'] == false) {
                      final holder = res['existing_claim_holder'] as String?;
                      final notice = holder != null && holder.isNotEmpty
                          ? 'Already claimed by @$holder'
                          : 'Signal unchanged';
                      messenger?.showSnackBar(SnackBar(content: Text(notice)));
                    }
                    await _loadSelectedChatChannel(markRead: false);
                  }),
              onSearch: (query) => _runChatAction((generation) async {
                final searchSeq = ++_chatSearchSeq;
                final trimmed = query.trim();
                if (trimmed.isEmpty) {
                  setState(() {
                    _chatSearchResults = null;
                    _chatSearchQuery = null;
                  });
                  if (_isClientConnected) {
                    await _loadSelectedChatChannel(
                      markRead: _chatSearchResults == null,
                    );
                  }
                  return;
                }
                final hits = await _client.chatSearch(query: trimmed);
                if (_disposed ||
                    !mounted ||
                    generation != _connectGeneration ||
                    searchSeq != _chatSearchSeq) {
                  return;
                }
                setState(() {
                  _chatSearchQuery = trimmed;
                  _chatSearchResults = hits
                      .map(ChatMessageVm.fromJson)
                      .toList();
                });
              }),
              onClearSearch: () {
                setState(() {
                  _chatSearchSeq++;
                  _chatSearchResults = null;
                  _chatSearchQuery = null;
                });
                if (_isClientConnected && _chatOpen) {
                  unawaited(_loadSelectedChatChannel(markRead: true));
                }
              },
              onJumpToSession: _jumpToChatSession,
              activityStore: _agentActivityStore,
              sessionLabelsById: {
                for (final s in _sessions) ...{
                  if (s.remoteSessionId != null)
                    s.remoteSessionId!: s.displayTitle,
                  if (s.sessionId != null && s.sessionId!.isNotEmpty)
                    s.sessionId!: s.displayTitle,
                },
              },
            )
          : currentSession == null
          ? emptyWorkspace
          : SessionWorkspace(
              session: currentSession,
              connected: _isClientConnected,
              interactionEnabled: workspaceInteractive,
              onCloseSession: () => _closeSession(currentSession),
              onRestartSession: () => _restartExitedSession(currentSession),
              onViewFit: (cols, rows) =>
                  _onSessionViewFit(currentSession, cols, rows),
              onNearTop: () => _onSessionNearTop(currentSession),
              onFetchScrollbackRows: (firstRow, lastRow) =>
                  _fetchScrollbackRowsForSession(
                    currentSession,
                    firstRow,
                    lastRow,
                  ),
              onToggleJudge: () => _toggleSessionJudgePolicy(currentSession),
              onOpenRail: isMobile ? openRail : null,
              onRefit: _refitAndFocusActiveSession,
              isObscured: isWorkspaceObscured,
              softKeyboardEnabled: _softKeyboardEnabled,
              // The header toggle only exists where a soft keyboard can
              // raise and shift the layout (native mobile + mobile web).
              onToggleSoftKeyboard: isMobilePlatform()
                  ? _toggleSoftKeyboard
                  : null,
            );

      if (isMobile) {
        final screenWidth = MediaQuery.sizeOf(context).width;
        final overlayWidth = screenWidth < _sessionRailExpandedWidth
            ? screenWidth
            : _sessionRailExpandedWidth;
        content = Scaffold(
          body: SafeArea(
            child: Stack(
              children: [
                Positioned.fill(
                  child: IgnorePointer(
                    ignoring: isWorkspaceObscured || !workspaceInteractive,
                    child: workspace,
                  ),
                ),
                if (_sidebarCollapsed && _sessions.isEmpty && !_chatOpen)
                  Positioned(
                    top: 4,
                    left: 4,
                    child: IconButton(
                      icon: const Icon(Icons.menu, color: Color(0xffcdd7d6)),
                      tooltip: 'Sessions',
                      onPressed: openRail,
                    ),
                  ),
                Positioned.fill(
                  child: IgnorePointer(
                    ignoring: _sidebarCollapsed,
                    child: AnimatedOpacity(
                      opacity: _sidebarCollapsed ? 0.0 : 1.0,
                      duration: _sessionRailAnimationDuration,
                      child: GestureDetector(
                        behavior: HitTestBehavior.opaque,
                        onTap: collapseRail,
                        onVerticalDragUpdate: (_) {},
                        onHorizontalDragUpdate: (_) {},
                        child: const ColoredBox(color: Color(0x99000000)),
                      ),
                    ),
                  ),
                ),
                AnimatedPositioned(
                  duration: _sessionRailAnimationDuration,
                  curve: Curves.easeOutCubic,
                  top: 0,
                  bottom: 0,
                  left: _sidebarCollapsed ? -overlayWidth : 0,
                  width: overlayWidth,
                  child: Material(
                    elevation: 16,
                    color: const Color(0xff0d1113),
                    child: rail,
                  ),
                ),
              ],
            ),
          ),
        );
      } else {
        content = Scaffold(
          body: SafeArea(
            child: Row(
              children: [
                rail,
                const VerticalDivider(
                  width: 1,
                  thickness: 1,
                  color: Color(0xff263033),
                ),
                Expanded(
                  child: IgnorePointer(
                    ignoring: !workspaceInteractive,
                    child: workspace,
                  ),
                ),
              ],
            ),
          ),
        );
      }
    }

    return PopScope(
      canPop: _allowExit,
      onPopInvokedWithResult: _handlePopInvoked,
      child: content,
    );
  }
}

/// Lifts the row being dragged off the rail with a shadow.
///
/// `ReorderableListView` supplied this for free and `ReorderableList` does not,
/// so it is reproduced here rather than lost in the swap. `Colors.transparent`
/// keeps the row's own background: the rail paints its tiles itself, and an
/// opaque `Material` underneath them would flash the theme's surface colour for
/// the duration of the drag.
/// How the session rail orders its rows.
enum SessionRailSortMode {
  /// Repository groups, each ordered by activity (the default).
  byRepo,

  /// A single flat list ordered by last interaction, ignoring repositories.
  byActivity,
}

Widget _railDragProxyDecorator(
  Widget child,
  int index,
  Animation<double> animation,
) => AnimatedBuilder(
  animation: animation,
  builder: (context, decorated) => Material(
    color: Colors.transparent,
    shadowColor: const Color(0xff000000),
    elevation: Curves.easeInOut.transform(animation.value) * 6,
    child: decorated,
  ),
  child: child,
);

class SessionRail extends StatefulWidget {
  const SessionRail({
    super.key,
    required this.sessions,
    required this.sessionGroups,
    required this.pins,
    required this.onResetOrder,
    required this.sortMode,
    required this.onToggleSortMode,
    required this.onUnpinGroup,
    required this.onUnpinSession,
    required this.selectedIndex,
    required this.onSelectSession,
    required this.onReorderSession,
    required this.railListKey,
    required this.onRailDragStart,
    required this.onRailDragEnd,
    required this.draggingGroupKey,
    required this.onCreateSession,
    required this.selectedShell,
    required this.shellOptions,
    required this.showShellMenu,
    required this.connectionStatus,
    required this.connectionStatusColor,
    required this.connected,
    this.diskStatus,
    this.hostStatus,
    required this.onOpenSettings,
    required this.isCollapsed,
    required this.onToggleCollapse,
    this.onToggleJudgePolicy,
    this.onSessionContextMenu,
    this.serverLabel,
    this.selectedTileKey,
    this.chatOpen = false,
    this.chatUnreadCount = 0,
    this.onToggleChat,
  });

  final bool chatOpen;
  final int chatUnreadCount;
  final VoidCallback? onToggleChat;

  final List<SessionVm> sessions;
  // Repository grouping for [sessions], in the same order. Empty only before the
  // first load, or with no sessions: a daemon that reports no context at all
  // (pre-upgrade) still yields one repo-less group, and `buildRailItems` then
  // suppresses headers because there is only one, so the rail reads as a flat
  // ungrouped run without this list being empty.
  final List<SessionGroup> sessionGroups;
  // Which rows and groups the user placed by hand. Drives the pin indicators and
  // whether the reset action is offered at all.
  final SessionPins pins;
  // Drops every pin, returning the rail to activity ordering.
  final VoidCallback onResetOrder;
  // How the rail orders its rows, and the toggle that flips it. The button
  // shows the mode a tap switches *to*.
  final SessionRailSortMode sortMode;
  final VoidCallback onToggleSortMode;
  // Release a single group or row, leaving the rest of the layout intact. Bound
  // to the pin indicator itself rather than a context menu: on touch, the rail's
  // long-press is already the drag trigger, so a menu would compete with it.
  final ValueChanged<String> onUnpinGroup;
  final ValueChanged<String> onUnpinSession;
  final int selectedIndex;
  // Attached to the selected session's tile so the host can scroll it to the
  // top when the rail (re)opens.
  final Key? selectedTileKey;
  final ValueChanged<int> onSelectSession;
  final ValueChanged<SessionVm>? onToggleJudgePolicy;
  final void Function(List<RailItem> items, int oldIndex, int newIndex)
  onReorderSession;

  /// Lets the host cancel a drag in progress before it re-groups the rail.
  final GlobalKey<ReorderableListState> railListKey;

  /// Drag lifecycle, reported to the host because it owns [draggingGroupKey].
  /// [onRailDragStart] is given the item list the drag was measured against, so
  /// the host can tell a header from a row without rebuilding it.
  final void Function(List<RailItem> items, int index) onRailDragStart;
  final VoidCallback onRailDragEnd;

  /// The group whose header is currently being dragged, or null. Its rows are
  /// drawn as lifted, so that dragging a header reads as moving the whole group
  /// rather than detaching a label from the rows it names.
  ///
  /// The rows are dimmed in place rather than actually moved: `ReorderableList`
  /// lifts exactly one child, and reordering the rest mid-drag is what
  /// duplicates its per-child `GlobalKey` and throws (see `_regroupRail`).
  ///
  /// The dimming is also the only feedback available. The floating proxy is
  /// built from the child captured when the drag began, so it does not rebuild
  /// as this changes: labelling the lifted header with what it carries was
  /// tried and renders nothing. Anything that has to react during a drag has to
  /// live in the list body, as this does.
  final String? draggingGroupKey;
  final ValueChanged<NewSessionShell> onCreateSession;
  final NewSessionShell selectedShell;
  final List<NewSessionShell> shellOptions;
  final bool showShellMenu;
  final String connectionStatus;
  final Color connectionStatusColor;
  // Live socket state: rows read disconnected on a dead socket no matter
  // what their sticky session string says.
  final bool connected;
  // Preformatted free-space line ("12,340 MB free (23%)"), or null while
  // unknown, which hides the line. Rendered below [connectionStatus].
  final String? diskStatus;
  // Preformatted host line ("CPU 12% · Battery 87% (charging)"), or null
  // while unknown, which hides the line. Rendered below [diskStatus].
  final String? hostStatus;
  // Name of the daemon these sessions belong to. Null when none is configured
  // (the injected-client test path).
  final String? serverLabel;
  final VoidCallback onOpenSettings;
  final void Function(SessionVm session, Offset position)? onSessionContextMenu;
  final bool isCollapsed;
  final VoidCallback onToggleCollapse;

  @override
  State<SessionRail> createState() => _SessionRailState();
}

class _SessionRailState extends State<SessionRail> {
  final TextEditingController _searchController = TextEditingController();
  final FocusNode _searchFocusNode = FocusNode();
  final ScrollController _expandedScrollController = ScrollController();
  final ScrollController _collapsedScrollController = ScrollController();
  String _searchQuery = '';
  bool _searchOpen = false;
  Offset _lastTapDownPosition = Offset.zero;

  @override
  void initState() {
    super.initState();
    _searchFocusNode.onKeyEvent = (node, event) {
      if (event is KeyDownEvent &&
          event.logicalKey == LogicalKeyboardKey.escape) {
        _closeSearch();
        return KeyEventResult.handled;
      }
      return KeyEventResult.ignored;
    };
  }

  @override
  void didUpdateWidget(SessionRail oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (widget.isCollapsed && !oldWidget.isCollapsed) {
      _closeSearch();
    }
  }

  @override
  void dispose() {
    _searchController.dispose();
    _searchFocusNode.dispose();
    _expandedScrollController.dispose();
    _collapsedScrollController.dispose();
    super.dispose();
  }

  void _onSearchChanged(String value) {
    if (value.trim().isNotEmpty) {
      widget.onRailDragEnd();
    }
    setState(() {
      _searchQuery = value;
    });
  }

  void _toggleSearch() {
    setState(() {
      _searchOpen = !_searchOpen;
      if (_searchOpen) {
        _searchFocusNode.requestFocus();
      } else {
        _searchController.clear();
        _searchQuery = '';
      }
    });
  }

  void _closeSearch() {
    setState(() {
      _searchOpen = false;
      _searchController.clear();
      _searchQuery = '';
    });
  }

  @override
  Widget build(BuildContext context) {
    final railWidth = widget.isCollapsed
        ? _sessionRailCollapsedWidth
        : _sessionRailExpandedWidth;

    return AnimatedContainer(
      duration: _sessionRailAnimationDuration,
      curve: Curves.easeOutCubic,
      width: railWidth,
      clipBehavior: Clip.hardEdge,
      decoration: const BoxDecoration(color: Color(0xff151a1d)),
      child: AnimatedSwitcher(
        duration: const Duration(milliseconds: 160),
        switchInCurve: Curves.easeOut,
        switchOutCurve: Curves.easeIn,
        layoutBuilder: (currentChild, previousChildren) {
          return Stack(
            alignment: Alignment.topLeft,
            children: [
              ...previousChildren,
              if (currentChild != null) currentChild,
            ],
          );
        },
        child: OverflowBox(
          key: ValueKey<bool>(widget.isCollapsed),
          alignment: Alignment.topLeft,
          minWidth: railWidth,
          maxWidth: railWidth,
          child: SizedBox(
            width: railWidth,
            child: widget.isCollapsed
                ? _buildCollapsedRail()
                : _buildExpandedRail(),
          ),
        ),
      ),
    );
  }

  Widget _buildCollapsedRail() {
    return Column(
      children: [
        const SizedBox(height: 20),
        IconButton(
          onPressed: widget.onToggleCollapse,
          tooltip: 'Expand sidebar',
          icon: const Icon(
            Icons.chevron_right,
            color: Color(0xff7fd1c7),
            size: 26,
          ),
        ),
        const SizedBox(height: 16),
        _NewSessionMenu(
          selectedShell: widget.selectedShell,
          shellOptions: widget.shellOptions,
          showShellMenu: widget.showShellMenu,
          onCreateSession: widget.onCreateSession,
        ),
        const SizedBox(height: 16),
        Tooltip(
          message: [
            if (widget.serverLabel != null) widget.serverLabel!,
            widget.connectionStatus,
            if (widget.diskStatus != null) widget.diskStatus!,
            if (widget.hostStatus != null) widget.hostStatus!,
          ].join(' — '),
          child: Container(
            width: 10,
            height: 10,
            decoration: BoxDecoration(
              shape: BoxShape.circle,
              color: widget.connectionStatusColor,
            ),
          ),
        ),
        const SizedBox(height: 8),
        IconButton(
          onPressed: widget.onToggleChat,
          tooltip: widget.chatUnreadCount > 0
              ? 'Agent Chat (${widget.chatUnreadCount} unread)'
              : 'Agent Chat',
          icon: Badge.count(
            count: widget.chatUnreadCount,
            isLabelVisible: widget.chatUnreadCount > 0,
            child: Icon(
              Icons.forum_outlined,
              color: widget.chatOpen
                  ? const Color(0xff7fd1c7)
                  : const Color(0xff7f8b8d),
              size: 20,
            ),
          ),
        ),
        const SizedBox(height: 4),
        IconButton(
          onPressed: widget.onOpenSettings,
          tooltip: 'Daemons',
          icon: const Icon(Icons.settings, color: Color(0xff7f8b8d), size: 20),
        ),
        const SizedBox(height: 12),
        const Divider(height: 1, color: Color(0xff263033)),
        const SizedBox(height: 8),
        Expanded(
          child: SingleChildScrollView(
            controller: _collapsedScrollController,
            primary: false,
            padding: const EdgeInsets.symmetric(horizontal: 8),
            child: Column(
              children: [
                for (final indexed in widget.sessions.indexed)
                  Padding(
                    padding: const EdgeInsets.symmetric(vertical: 4),
                    child: Tooltip(
                      message: indexed.$2.displayTitle,
                      child: InkWell(
                        onTap: () => widget.onSelectSession(indexed.$1),
                        onTapDown: widget.onSessionContextMenu != null
                            ? (details) =>
                                  _lastTapDownPosition = details.globalPosition
                            : null,
                        onSecondaryTapDown: widget.onSessionContextMenu != null
                            ? (details) => widget.onSessionContextMenu!(
                                indexed.$2,
                                details.globalPosition,
                              )
                            : null,
                        onLongPress: widget.onSessionContextMenu != null
                            ? () => widget.onSessionContextMenu!(
                                indexed.$2,
                                _lastTapDownPosition,
                              )
                            : null,
                        borderRadius: BorderRadius.circular(8),
                        child: Container(
                          width: 48,
                          height: 48,
                          decoration: BoxDecoration(
                            color: indexed.$1 == widget.selectedIndex
                                ? const Color(0xff233033)
                                : Colors.transparent,
                            borderRadius: BorderRadius.circular(8),
                            border: Border.all(
                              color: indexed.$1 == widget.selectedIndex
                                  ? const Color(0xff3b5356)
                                  : Colors.transparent,
                            ),
                          ),
                          child: Icon(
                            indexed.$2.icon,
                            color: indexed.$1 == widget.selectedIndex
                                ? const Color(0xff7fd1c7)
                                : const Color(0xffcdd7d6),
                            size: 22,
                          ),
                        ),
                      ),
                    ),
                  ),
              ],
            ),
          ),
        ),
      ],
    );
  }

  Widget _buildExpandedRail() {
    // Once per build, not once per row: the item builder runs lazily and this
    // is a whole-list property. One clock for the whole frame, captured for the
    // lazy item builder below so grouping and titles resolve the inferred-worktree
    // window at the same instant.
    final now = DateTime.now();
    final indistinguishable = indistinguishableRailRows(widget.sessions, now);
    final rawQuery = _searchQuery.trim();
    final query = rawQuery.toLowerCase();
    final isSearching = query.isNotEmpty;

    final matchingEntries = <({int originalIndex, SessionVm session})>[];
    for (var i = 0; i < widget.sessions.length; i++) {
      final session = widget.sessions[i];
      if (!isSearching || session.matchesSearch(query, now, true)) {
        matchingEntries.add((originalIndex: i, session: session));
      }
    }

    // Headers and rows share one list so there is a single gesture arena;
    // `resolveRailReorder` maps a flat drop index back to the right level. Built
    // from the rail's own sessions, so a session started since the last grouping
    // still gets a row (ungrouped) rather than vanishing until the next load.
    final items = buildRailItems([
      for (final entry in matchingEntries) _rowKeyFor(entry.session),
    ], widget.sessionGroups);
    // Rows appear in `items` in the same order as `sessions`, so the nth
    // non-header item is the nth session.
    var rowIndex = 0;
    final rowIndexFor = <int, int>{};
    for (var i = 0; i < items.length; i++) {
      if (!items[i].isHeader) rowIndexFor[i] = rowIndex++;
    }
    return Column(
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Padding(
          padding: const EdgeInsets.fromLTRB(20, 20, 10, 16),
          child: Row(
            children: [
              const Icon(Icons.terminal, size: 24, color: Color(0xff7fd1c7)),
              const SizedBox(width: 10),
              const Expanded(
                child: Text(
                  'Triage',
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(fontSize: 22, fontWeight: FontWeight.w700),
                ),
              ),
              IconButton(
                onPressed: widget.onToggleCollapse,
                tooltip: 'Minimize sidebar',
                icon: const Icon(
                  Icons.chevron_left,
                  color: Color(0xff7f8b8d),
                  size: 22,
                ),
                padding: EdgeInsets.zero,
                constraints: const BoxConstraints(),
              ),
              const SizedBox(width: 4),
              IconButton(
                onPressed: _toggleSearch,
                tooltip: 'Search sessions',
                icon: Icon(
                  Icons.search,
                  color: _searchOpen || isSearching
                      ? const Color(0xff7fd1c7)
                      : const Color(0xff7f8b8d),
                  size: 20,
                ),
                padding: EdgeInsets.zero,
                constraints: const BoxConstraints(),
              ),
              const SizedBox(width: 4),
              IconButton(
                onPressed: widget.onToggleChat,
                tooltip: widget.chatUnreadCount > 0
                    ? 'Agent Chat (${widget.chatUnreadCount} unread)'
                    : 'Agent Chat',
                icon: Badge.count(
                  count: widget.chatUnreadCount,
                  isLabelVisible: widget.chatUnreadCount > 0,
                  child: Icon(
                    Icons.forum_outlined,
                    color: widget.chatOpen
                        ? const Color(0xff7fd1c7)
                        : const Color(0xff7f8b8d),
                    size: 20,
                  ),
                ),
                padding: EdgeInsets.zero,
                constraints: const BoxConstraints(),
              ),
              const SizedBox(width: 4),
              IconButton(
                onPressed: widget.onOpenSettings,
                tooltip: 'Daemons',
                icon: const Icon(
                  Icons.settings,
                  color: Color(0xff7f8b8d),
                  size: 20,
                ),
                padding: EdgeInsets.zero,
                constraints: const BoxConstraints(),
              ),
              const SizedBox(width: 4),
              _NewSessionMenu(
                selectedShell: widget.selectedShell,
                shellOptions: widget.shellOptions,
                showShellMenu: widget.showShellMenu,
                onCreateSession: widget.onCreateSession,
              ),
            ],
          ),
        ),
        Padding(
          padding: const EdgeInsets.symmetric(horizontal: 20),
          // Tapping the status opens connection settings — the recovery path
          // when a connect attempt fails.
          child: InkWell(
            onTap: widget.onOpenSettings,
            borderRadius: BorderRadius.circular(8),
            child: _ConnectionStatus(
              status: widget.connectionStatus,
              color: widget.connectionStatusColor,
              serverLabel: widget.serverLabel,
              diskStatus: widget.diskStatus,
              hostStatus: widget.hostStatus,
            ),
          ),
        ),
        const SizedBox(height: 18),
        Padding(
          padding: const EdgeInsets.only(left: 20, right: 12),
          child: Row(
            children: [
              const Expanded(
                child: Text(
                  'SESSIONS',
                  style: TextStyle(
                    color: Color(0xff7f8b8d),
                    fontSize: 12,
                    fontWeight: FontWeight.w700,
                    letterSpacing: 0,
                  ),
                ),
              ),
              // Flips between repository grouping and a flat activity-ordered
              // list. The icon names the mode a tap switches to.
              IconButton(
                onPressed: widget.onToggleSortMode,
                icon: Icon(
                  widget.sortMode == SessionRailSortMode.byRepo
                      ? Icons.format_list_bulleted
                      : Icons.account_tree,
                  size: 16,
                ),
                color: const Color(0xff7f8b8d),
                visualDensity: VisualDensity.compact,
                padding: EdgeInsets.zero,
                constraints: const BoxConstraints(minWidth: 28, minHeight: 28),
                tooltip: widget.sortMode == SessionRailSortMode.byRepo
                    ? 'Show sessions by recent activity'
                    : 'Group sessions by repository',
              ),
              // Only offered once something is actually pinned, so it doubles as
              // the signal that the rail is holding a manual order at all.
              if (!widget.pins.isEmpty && !isSearching)
                IconButton(
                  onPressed: widget.onResetOrder,
                  icon: const Icon(Icons.restart_alt, size: 16),
                  color: const Color(0xff7f8b8d),
                  visualDensity: VisualDensity.compact,
                  padding: EdgeInsets.zero,
                  constraints: const BoxConstraints(
                    minWidth: 28,
                    minHeight: 28,
                  ),
                  tooltip: 'Sort by activity (clears pinned order)',
                ),
            ],
          ),
        ),
        if (_searchOpen || isSearching) ...[
          const SizedBox(height: 8),
          Padding(
            padding: const EdgeInsets.symmetric(horizontal: 16),
            child: Container(
              height: 34,
              decoration: BoxDecoration(
                color: const Color(0xff1b2327),
                borderRadius: BorderRadius.circular(8),
                border: Border.all(
                  color: isSearching
                      ? const Color(0xff4a6266)
                      : const Color(0xff2b373a),
                ),
              ),
              padding: const EdgeInsets.symmetric(horizontal: 8),
              child: Row(
                children: [
                  const Icon(Icons.search, size: 16, color: Color(0xff7f8b8d)),
                  const SizedBox(width: 6),
                  Expanded(
                    child: TextField(
                      focusNode: _searchFocusNode,
                      controller: _searchController,
                      autofocus: true,
                      onChanged: _onSearchChanged,
                      style: const TextStyle(
                        color: Color(0xffcdd7d6),
                        fontSize: 12,
                      ),
                      cursorColor: const Color(0xff7fd1c7),
                      decoration: const InputDecoration(
                        hintText: 'Search sessions...',
                        hintStyle: TextStyle(
                          color: Color(0xff607073),
                          fontSize: 12,
                        ),
                        border: InputBorder.none,
                        isDense: true,
                        contentPadding: EdgeInsets.symmetric(vertical: 6),
                      ),
                    ),
                  ),
                  IconButton(
                    onPressed: _closeSearch,
                    icon: const Icon(Icons.close, size: 14),
                    color: const Color(0xff7f8b8d),
                    padding: EdgeInsets.zero,
                    constraints: const BoxConstraints(),
                    tooltip: 'Close search',
                  ),
                ],
              ),
            ),
          ),
        ],
        const SizedBox(height: 8),
        Expanded(
          child: isSearching && matchingEntries.isEmpty
              ? Center(
                  child: Padding(
                    padding: const EdgeInsets.symmetric(horizontal: 20),
                    child: Column(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        const Icon(
                          Icons.search_off,
                          size: 32,
                          color: Color(0xff526366),
                        ),
                        const SizedBox(height: 8),
                        const Text(
                          'No matching sessions',
                          style: TextStyle(
                            color: Color(0xff8b9799),
                            fontSize: 13,
                            fontWeight: FontWeight.w600,
                          ),
                        ),
                        const SizedBox(height: 4),
                        Text(
                          'No session matches "$rawQuery"',
                          textAlign: TextAlign.center,
                          maxLines: 2,
                          overflow: TextOverflow.ellipsis,
                          style: const TextStyle(
                            color: Color(0xff607073),
                            fontSize: 12,
                          ),
                        ),
                      ],
                    ),
                  ),
                )
              : Listener(
                  onPointerUp: (_) => widget.onRailDragEnd(),
                  onPointerCancel: (_) => widget.onRailDragEnd(),
                  child: ReorderableList(
                    key: widget.railListKey,
                    controller: _expandedScrollController,
                    primary: false,
                    padding: const EdgeInsets.fromLTRB(12, 0, 12, 16),
                    proxyDecorator: _railDragProxyDecorator,
                    onReorderItem: (oldIndex, newIndex) => isSearching
                        ? null
                        : widget.onReorderSession(items, oldIndex, newIndex),
                    onReorderStart: (index) => isSearching
                        ? null
                        : widget.onRailDragStart(items, index),
                    onReorderEnd: (_) => widget.onRailDragEnd(),
                    itemCount: items.length,
                    itemBuilder: (context, index) {
                      final item = items[index];
                      if (item.isHeader) {
                        return _SessionGroupHeader(
                          key: ValueKey<String>('group:${item.groupKey}'),
                          index: index,
                          label: _groupLabelFor(item.groupKey),
                          pinned: widget.pins.groupKeys.contains(item.groupKey),
                          onUnpin: () => widget.onUnpinGroup(item.groupKey),
                          isFirst: index == 0,
                          canDrag: !isSearching,
                        );
                      }
                      final matchIndex = rowIndexFor[index]!;
                      final entry = matchingEntries[matchIndex];
                      final session = entry.session;
                      final display = session.displayStatus(
                        connected: widget.connected,
                      );
                      final originalIndex = entry.originalIndex;
                      final key = ValueKey<String>(_rowKeyFor(session));
                      final tile = SessionListTile(
                        key: originalIndex == widget.selectedIndex
                            ? widget.selectedTileKey
                            : null,
                        selected: originalIndex == widget.selectedIndex,
                        title: session.railTitleAt(now),
                        glanceTitle: session.glanceTitleAt(now),
                        subtitle: display.text,
                        statusColor: display.color,
                        icon: session.icon,
                        branch: session.branch,
                        repoName: session.repoName,
                        worktreeName: session.worktreeName,
                        cwd: session.cwd,
                        snippet: session.snippet,
                        snippetDetail: session.snippetDetail,
                        agent: session.agent,
                        activityAt: session.snippetUpdatedAt,
                        pinned: widget.pins.sessionIds.contains(
                          session.remoteSessionId,
                        ),
                        onUnpin: session.remoteSessionId == null
                            ? null
                            : () => widget.onUnpinSession(
                                session.remoteSessionId!,
                              ),
                        indistinguishable: indistinguishable.contains(
                          originalIndex,
                        ),
                        judgeEffective: session.judgePolicyEffective,
                        judgeExplicit: session.judgePolicyExplicit,
                        customLabel: session.trimmedCustomLabel,
                        onToggleJudge: widget.onToggleJudgePolicy != null
                            ? () => widget.onToggleJudgePolicy!(session)
                            : null,
                        onTap: () => widget.onSelectSession(originalIndex),
                        onContextMenu: widget.onSessionContextMenu != null
                            ? (position) => widget.onSessionContextMenu!(
                                session,
                                position,
                              )
                            : null,
                      );
                      final lifted =
                          item.groupKey.isNotEmpty &&
                          item.groupKey == widget.draggingGroupKey;
                      final tileForDrag = Opacity(
                        opacity: lifted ? 0.4 : 1.0,
                        child: tile,
                      );
                      if (isSearching) {
                        return KeyedSubtree(key: key, child: tileForDrag);
                      }
                      final isTouch = isMobilePlatform();
                      return isTouch
                          ? ReorderableDelayedDragStartListener(
                              key: key,
                              index: index,
                              child: tileForDrag,
                            )
                          : ReorderableDragStartListener(
                              key: key,
                              index: index,
                              child: tileForDrag,
                            );
                    },
                  ),
                ),
        ),
      ],
    );
  }

  /// A group's display name: the repository's directory name, or "Other" for the
  /// catch-all holding sessions outside any repository.
  ///
  /// Falls back to the key itself rather than to "Other", so that a repository
  /// with no directory name (`/` is the only one) reads as the path it is
  /// instead of collecting a second header identically labelled to the
  /// genuinely repo-less group.
  String _groupLabelFor(String groupKey) {
    if (groupKey == otherGroupPinKey) return 'Other';
    return leafOf(groupKey) ?? groupKey;
  }
}

/// Names the repository whose sessions follow it, and doubles as the drag handle
/// for moving that whole group.
class _SessionGroupHeader extends StatelessWidget {
  const _SessionGroupHeader({
    super.key,
    required this.index,
    required this.label,
    required this.pinned,
    required this.onUnpin,
    required this.isFirst,
    this.canDrag = true,
  });

  final int index;
  final String label;

  /// Releases this group. Reached by tapping the pin indicator.
  final VoidCallback onUnpin;

  /// Whether this group holds a fixed slot. Shown because otherwise "why isn't
  /// this moving?" has no answer on screen: the reset action alone doesn't
  /// say *which* groups are held.
  final bool pinned;

  /// Suppresses the leading gap on the first header, which already sits directly
  /// below the "SESSIONS" label.
  final bool isFirst;

  /// Whether dragging is enabled on this header (disabled during search).
  final bool canDrag;

  @override
  Widget build(BuildContext context) {
    final header = Padding(
      padding: EdgeInsets.fromLTRB(8, isFirst ? 0 : 14, 8, 6),
      child: Row(
        children: [
          const Icon(Icons.folder_outlined, size: 13, color: Color(0xff5c686b)),
          const SizedBox(width: 6),
          Expanded(
            child: Text(
              label,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(
                color: Color(0xff7f8b8d),
                fontSize: 11,
                fontWeight: FontWeight.w700,
                letterSpacing: 0.4,
              ),
            ),
          ),
          if (pinned) _UnpinButton(onUnpin: onUnpin, what: label),
        ],
      ),
    );
    if (!canDrag) return header;
    // Same drag-start rule as the rows: long-press on touch so a plain drag
    // still scrolls, immediate on mouse.
    return isMobilePlatform()
        ? ReorderableDelayedDragStartListener(index: index, child: header)
        : ReorderableDragStartListener(index: index, child: header);
  }
}

/// The pin indicator, which is also the control that releases the pin.
///
/// Doing both jobs with one affordance keeps the rail out of a gesture conflict:
/// on touch, a long-press already starts a drag, so a context menu would have to
/// compete with it. A tap target this small is acceptable because it is purely
/// corrective: nothing is lost by missing it, and the row's own tap (select) is
/// the far more common action.
class _UnpinButton extends StatelessWidget {
  const _UnpinButton({required this.onUnpin, required this.what});

  final VoidCallback onUnpin;

  /// Name of the thing being unpinned, for the tooltip and screen readers.
  final String what;

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.only(left: 4),
      child: Tooltip(
        message: 'Unpin $what (return it to activity order)',
        child: InkWell(
          onTap: onUnpin,
          borderRadius: BorderRadius.circular(4),
          child: const Padding(
            padding: EdgeInsets.all(2),
            child: Icon(
              Icons.push_pin,
              size: 11,
              color: Color(0xff7fd1c7),
              semanticLabel: 'Pinned',
            ),
          ),
        ),
      ),
    );
  }
}

class _JudgeToggleButton extends StatelessWidget {
  const _JudgeToggleButton({
    required this.effective,
    this.explicit,
    required this.onToggle,
  });

  final bool effective;
  final bool? explicit;
  final VoidCallback onToggle;

  @override
  Widget build(BuildContext context) {
    final tooltip = effective
        ? (explicit == true
              ? 'Auto-Approval: ON (click to disable)'
              : 'Auto-Approval: Default ON (click to disable)')
        : (explicit == false
              ? 'Auto-Approval: OFF (click to enable)'
              : 'Auto-Approval: Default OFF (click to enable)');

    final color = effective ? const Color(0xff7fd1c7) : const Color(0xffffc857);

    return Padding(
      padding: const EdgeInsets.only(left: 6),
      child: Tooltip(
        message: tooltip,
        child: InkWell(
          onTap: onToggle,
          borderRadius: BorderRadius.circular(4),
          child: Container(
            padding: const EdgeInsets.symmetric(horizontal: 4, vertical: 2),
            decoration: BoxDecoration(
              color: color.withValues(alpha: 0.15),
              borderRadius: BorderRadius.circular(4),
              border: Border.all(color: color.withValues(alpha: 0.3)),
            ),
            child: effective
                ? Icon(
                    Icons.auto_awesome,
                    size: 13,
                    color: color,
                    semanticLabel: 'Auto-Approval ON',
                  )
                : Icon(
                    Icons.person_outline,
                    size: 13,
                    color: color,
                    semanticLabel: 'Auto-Approval OFF',
                  ),
          ),
        ),
      ),
    );
  }
}

/// The connection pill: which daemon we are on, and how that connection is
/// doing. Doubles as the switcher's entry point, so it names the daemon even
/// when only one is configured — otherwise there is nothing to tell you *which*
/// machine the sessions below belong to.
class _ConnectionStatus extends StatelessWidget {
  const _ConnectionStatus({
    required this.status,
    required this.color,
    this.serverLabel,
    this.diskStatus,
    this.hostStatus,
  });

  final String status;
  final Color color;
  final String? serverLabel;
  final String? diskStatus;
  final String? hostStatus;

  @override
  Widget build(BuildContext context) {
    final label = serverLabel;
    final disk = diskStatus;
    final host = hostStatus;
    return Container(
      padding: const EdgeInsets.all(12),
      decoration: BoxDecoration(
        color: const Color(0xff1d2528),
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: const Color(0xff2f3b3f)),
      ),
      child: Row(
        children: [
          Icon(Icons.radio_button_checked, size: 16, color: color),
          const SizedBox(width: 8),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              mainAxisSize: MainAxisSize.min,
              children: [
                if (label != null)
                  Text(
                    label,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(fontWeight: FontWeight.w600),
                  ),
                Text(
                  status,
                  overflow: TextOverflow.ellipsis,
                  style: label == null
                      ? const TextStyle(fontWeight: FontWeight.w600)
                      : const TextStyle(color: Color(0xff7f8b8d), fontSize: 12),
                ),
                if (disk != null)
                  Text(
                    disk,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      color: Color(0xff7f8b8d),
                      fontSize: 12,
                    ),
                  ),
                if (host != null)
                  Text(
                    host,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      color: Color(0xff7f8b8d),
                      fontSize: 12,
                    ),
                  ),
              ],
            ),
          ),
          if (label != null)
            const Icon(Icons.unfold_more, size: 16, color: Color(0xff7f8b8d)),
        ],
      ),
    );
  }
}

enum SettingsTab { daemons, judge, preferences }

class _CodeSnippetBox extends StatefulWidget {
  const _CodeSnippetBox({required this.code});

  final String code;

  @override
  State<_CodeSnippetBox> createState() => _CodeSnippetBoxState();
}

class _CodeSnippetBoxState extends State<_CodeSnippetBox> {
  bool _copied = false;

  Future<void> _copy() async {
    await Clipboard.setData(ClipboardData(text: widget.code));
    if (!mounted) return;
    setState(() => _copied = true);
    Future.delayed(const Duration(seconds: 2), () {
      if (mounted) setState(() => _copied = false);
    });
  }

  @override
  Widget build(BuildContext context) {
    return Container(
      width: double.infinity,
      decoration: BoxDecoration(
        color: const Color(0xff101416),
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: const Color(0xff263033)),
      ),
      child: Stack(
        children: [
          SingleChildScrollView(
            scrollDirection: Axis.horizontal,
            padding: const EdgeInsets.fromLTRB(12, 12, 44, 12),
            child: SelectableText(
              widget.code,
              style: const TextStyle(
                fontFamily: 'JetBrains Mono',
                fontSize: 12,
                color: Color(0xffcdd7d6),
                height: 1.45,
              ),
            ),
          ),
          Positioned(
            top: 6,
            right: 6,
            child: Tooltip(
              message: _copied ? 'Copied!' : 'Copy to clipboard',
              child: InkWell(
                onTap: _copy,
                borderRadius: BorderRadius.circular(4),
                child: Container(
                  padding: const EdgeInsets.all(4),
                  decoration: BoxDecoration(
                    color: const Color(0xff1e272a),
                    borderRadius: BorderRadius.circular(4),
                    border: Border.all(color: const Color(0xff334246)),
                  ),
                  child: Icon(
                    _copied ? Icons.check : Icons.content_copy,
                    size: 14,
                    color: _copied
                        ? const Color(0xff7fd1c7)
                        : const Color(0xff9aa6a8),
                  ),
                ),
              ),
            ),
          ),
        ],
      ),
    );
  }
}

/// Settings and server manager dialog: daemons, approval judge guide, and client preferences.
class SettingsDialog extends StatefulWidget {
  const SettingsDialog({
    super.key,
    required this.servers,
    required this.selectedId,
    required this.onSelect,
    required this.onAdd,
    required this.onUpdate,
    required this.onRemove,
    this.client,
    this.workspacePath,
    this.clientId,
    this.initialTab = SettingsTab.daemons,
  });

  final List<DaemonServer> servers;
  final String? selectedId;
  final ValueChanged<String> onSelect;
  final void Function(String address, String? label) onAdd;
  final ValueChanged<DaemonServer> onUpdate;
  final ValueChanged<String> onRemove;
  final TriageWebSocketClient? client;
  final String? workspacePath;
  final String? clientId;
  final SettingsTab initialTab;

  @override
  State<SettingsDialog> createState() => _SettingsDialogState();
}

typedef ServerManagerDialog = SettingsDialog;

class _SettingsDialogState extends State<SettingsDialog> {
  late SettingsTab _currentTab = widget.initialTab;
  late final List<DaemonServer> _servers = List.of(widget.servers);
  late String? _selectedId = widget.selectedId;

  JudgeHookStatusRecord? _hookStatus;
  bool _loadingHookStatus = false;
  bool _savingHookStatus = false;

  JudgeRulesRecord? _judgeRules;
  List<JudgeRecordItem> _judgeHistory = [];
  bool _loadingJudgeData = false;
  bool _showBuiltinAllows = false;
  bool _showBuiltinDenies = false;

  final TextEditingController _allowRuleController = TextEditingController();
  final TextEditingController _denyRuleController = TextEditingController();
  final TextEditingController _historySearchController =
      TextEditingController();
  String _historyFilter = 'all';
  String _historySearchQuery = '';
  int _historyDisplayLimit = 50;

  @override
  void initState() {
    super.initState();
    _loadHookStatus();
    _loadJudgeData();
  }

  @override
  void dispose() {
    _allowRuleController.dispose();
    _denyRuleController.dispose();
    _historySearchController.dispose();
    super.dispose();
  }

  Future<void> _loadJudgeData() async {
    final client = widget.client;
    if (client == null) return;
    setState(() => _loadingJudgeData = true);
    final rules = await client.getJudgeRules();
    final history = await client.getJudgeHistory();
    if (mounted) {
      setState(() {
        _judgeRules = rules;
        _judgeHistory = history;
        _loadingJudgeData = false;
      });
    }
  }

  Future<void> _addAllowRule(String command) async {
    final client = widget.client;
    final cmd = command.trim();
    if (client == null || cmd.isEmpty) return;
    final updated = await client.addJudgeAllowCommand(cmd);
    if (mounted && updated != null) {
      setState(() {
        _judgeRules = updated;
        _allowRuleController.clear();
      });
    }
  }

  Future<void> _removeAllowRule(String command) async {
    final client = widget.client;
    if (client == null) return;
    final updated = await client.removeJudgeAllowCommand(command);
    if (mounted && updated != null) {
      setState(() => _judgeRules = updated);
    }
  }

  Future<void> _addDenyRule(String substring) async {
    final client = widget.client;
    final sub = substring.trim();
    if (client == null || sub.isEmpty) return;
    final updated = await client.addJudgeDenySubstring(sub);
    if (mounted && updated != null) {
      setState(() {
        _judgeRules = updated;
        _denyRuleController.clear();
      });
    }
  }

  Future<void> _removeDenyRule(String substring) async {
    final client = widget.client;
    if (client == null) return;
    final updated = await client.removeJudgeDenySubstring(substring);
    if (mounted && updated != null) {
      setState(() => _judgeRules = updated);
    }
  }

  Future<void> _loadHookStatus() async {
    final client = widget.client;
    if (client == null) return;
    setState(() => _loadingHookStatus = true);
    final status = await client.getJudgeHookStatus(
      workspacePath: widget.workspacePath,
    );
    if (mounted) {
      setState(() {
        _hookStatus = status;
        _loadingHookStatus = false;
      });
    }
  }

  Future<void> _toggleHookConfig(bool enabled) async {
    final client = widget.client;
    if (client == null) return;
    setState(() => _savingHookStatus = true);
    final updated = await client.configureJudgeHook(
      workspacePath: widget.workspacePath,
      enabled: enabled,
    );
    if (mounted) {
      setState(() {
        if (updated != null) {
          _hookStatus = updated;
        }
        _savingHookStatus = false;
      });
    }
  }

  // The server being edited. Null with [_adding] false shows the list.
  DaemonServer? _editing;
  // With nothing to list, open straight to the form — an empty list with an
  // "add" button is a dead end you have to click through.
  late bool _adding = _servers.isEmpty;

  void _startAdd() => setState(() {
    _adding = true;
    _editing = null;
  });

  void _startEdit(DaemonServer server) => setState(() {
    _adding = false;
    _editing = server;
  });

  void _backToList() => setState(() {
    _adding = false;
    _editing = null;
  });

  void _submitForm(String address, String? label) {
    final editing = _editing;
    if (editing == null) {
      widget.onAdd(address, label);
      Navigator.of(context).pop();
      return;
    }
    final updated = editing.copyWith(
      address: address,
      label: label ?? DaemonServer.defaultLabelFor(address),
    );
    setState(() {
      final index = _servers.indexWhere((s) => s.id == updated.id);
      if (index != -1) _servers[index] = updated;
    });
    widget.onUpdate(updated);
    _backToList();
  }

  Future<void> _confirmRemove(DaemonServer server) async {
    final confirmed = await showDialog<bool>(
      context: context,
      builder: (context) => AlertDialog(
        backgroundColor: const Color(0xff161b1d),
        title: Text('Forget ${server.label}?'),
        content: const Text(
          'This device will be un-paired from that daemon. Reconnecting to it '
          'later needs the PIN again.',
        ),
        actions: [
          TextButton(
            onPressed: () => Navigator.of(context).pop(false),
            child: const Text('Cancel'),
          ),
          FilledButton(
            onPressed: () => Navigator.of(context).pop(true),
            style: FilledButton.styleFrom(
              backgroundColor: const Color(0xffff6b6b),
            ),
            child: const Text('Forget'),
          ),
        ],
      ),
    );
    if (confirmed != true || !mounted) return;

    setState(() {
      _servers.removeWhere((s) => s.id == server.id);
      if (_selectedId == server.id) {
        _selectedId = _servers.isEmpty ? null : _servers.first.id;
      }
    });
    widget.onRemove(server.id);
    if (_servers.isEmpty && mounted) Navigator.of(context).pop();
  }

  @override
  Widget build(BuildContext context) {
    return Dialog(
      backgroundColor: const Color(0xff161b1d),
      shape: RoundedRectangleBorder(borderRadius: BorderRadius.circular(16)),
      child: ConstrainedBox(
        constraints: const BoxConstraints(maxWidth: 640, maxHeight: 720),
        child: Padding(
          padding: const EdgeInsets.all(24),
          child: Column(
            mainAxisSize: MainAxisSize.min,
            crossAxisAlignment: CrossAxisAlignment.stretch,
            children: [
              Row(
                children: [
                  const Icon(
                    Icons.settings,
                    color: Color(0xff7fd1c7),
                    size: 22,
                  ),
                  const SizedBox(width: 10),
                  const Expanded(
                    child: Text(
                      'Settings',
                      style: TextStyle(
                        fontSize: 18,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                  ),
                  IconButton(
                    onPressed: () => Navigator.of(context).pop(),
                    tooltip: 'Close',
                    icon: const Icon(
                      Icons.close,
                      color: Color(0xff7f8b8d),
                      size: 20,
                    ),
                    padding: EdgeInsets.zero,
                    constraints: const BoxConstraints(),
                  ),
                ],
              ),
              const SizedBox(height: 16),
              _buildTabBar(),
              const SizedBox(height: 16),
              Flexible(
                child: switch (_currentTab) {
                  SettingsTab.daemons => _buildDaemonsTab(),
                  SettingsTab.judge => _buildJudgeTab(),
                  SettingsTab.preferences => _buildPreferencesTab(),
                },
              ),
            ],
          ),
        ),
      ),
    );
  }

  Widget _buildTabBar() {
    return Container(
      padding: const EdgeInsets.all(3),
      decoration: BoxDecoration(
        color: const Color(0xff121618),
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: const Color(0xff263033)),
      ),
      child: Row(
        children: [
          Expanded(
            child: _tabButton(
              tab: SettingsTab.daemons,
              icon: Icons.dns_outlined,
              label: 'Daemons',
            ),
          ),
          Expanded(
            child: _tabButton(
              tab: SettingsTab.judge,
              icon: Icons.auto_awesome,
              label: 'Approval Judge',
            ),
          ),
          Expanded(
            child: _tabButton(
              tab: SettingsTab.preferences,
              icon: Icons.tune,
              label: 'Preferences',
            ),
          ),
        ],
      ),
    );
  }

  Widget _tabButton({
    required SettingsTab tab,
    required IconData icon,
    required String label,
  }) {
    final isSelected = _currentTab == tab;
    return InkWell(
      onTap: () => setState(() {
        _currentTab = tab;
        _editing = null;
        _adding = false;
      }),
      borderRadius: BorderRadius.circular(6),
      child: Container(
        padding: const EdgeInsets.symmetric(vertical: 8),
        decoration: BoxDecoration(
          color: isSelected ? const Color(0xff233033) : Colors.transparent,
          borderRadius: BorderRadius.circular(6),
          border: isSelected
              ? Border.all(color: const Color(0xff3b5356))
              : Border.all(color: Colors.transparent),
        ),
        child: Row(
          mainAxisAlignment: MainAxisAlignment.center,
          mainAxisSize: MainAxisSize.min,
          children: [
            Icon(
              icon,
              size: 15,
              color: isSelected
                  ? const Color(0xff7fd1c7)
                  : const Color(0xff7f8b8d),
            ),
            const SizedBox(width: 6),
            Flexible(
              child: Text(
                label,
                overflow: TextOverflow.ellipsis,
                maxLines: 1,
                style: TextStyle(
                  fontSize: 13,
                  fontWeight: isSelected ? FontWeight.w600 : FontWeight.w400,
                  color: isSelected
                      ? const Color(0xffcdd7d6)
                      : const Color(0xff7f8b8d),
                ),
              ),
            ),
          ],
        ),
      ),
    );
  }

  Widget _buildDaemonsTab() {
    final editing = _editing;
    if (_adding || editing != null) {
      return ConnectionSettingsForm(
        key: ValueKey<String>(editing?.id ?? '@add'),
        initialAddress: editing?.address,
        initialLabel: editing?.label,
        submitLabel: editing == null ? 'Add' : 'Save',
        title: editing == null ? 'Add a daemon' : 'Edit daemon',
        subtitle:
            'Host, IP, or URL of the device running triaged '
            '(e.g. my-mac.tailnet:7777).',
        onCancel: _backToList,
        onSubmit: _submitForm,
      );
    }

    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.stretch,
      children: [
        Row(
          children: [
            const Expanded(
              child: Text(
                'Connected & Known Daemons',
                style: TextStyle(
                  fontSize: 13,
                  fontWeight: FontWeight.w600,
                  color: Color(0xff9aa6a8),
                ),
              ),
            ),
            IconButton(
              onPressed: _startAdd,
              tooltip: 'Add a daemon',
              icon: const Icon(Icons.add, color: Color(0xff7fd1c7), size: 20),
              padding: EdgeInsets.zero,
              constraints: const BoxConstraints(),
            ),
          ],
        ),
        const SizedBox(height: 8),
        Flexible(
          child: ListView.builder(
            shrinkWrap: true,
            itemCount: _servers.length,
            itemBuilder: (context, index) {
              final server = _servers[index];
              final isSelected = server.id == _selectedId;
              return Padding(
                padding: const EdgeInsets.only(bottom: 6),
                child: Material(
                  color: isSelected
                      ? const Color(0xff1b2426)
                      : const Color(0xff121618),
                  shape: RoundedRectangleBorder(
                    borderRadius: BorderRadius.circular(8),
                    side: BorderSide(
                      color: isSelected
                          ? const Color(0xff3b5356)
                          : const Color(0xff222a2d),
                    ),
                  ),
                  child: ListTile(
                    contentPadding: const EdgeInsets.symmetric(horizontal: 12),
                    leading: Icon(
                      isSelected
                          ? Icons.radio_button_checked
                          : Icons.radio_button_unchecked,
                      color: isSelected
                          ? const Color(0xff7fd1c7)
                          : const Color(0xff7f8b8d),
                      size: 18,
                    ),
                    title: Text(
                      server.label,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: 14,
                        fontWeight: isSelected
                            ? FontWeight.w700
                            : FontWeight.w500,
                      ),
                    ),
                    subtitle: Text(
                      server.address,
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(
                        color: Color(0xff7f8b8d),
                        fontSize: 12,
                      ),
                    ),
                    onTap: () {
                      if (!isSelected) widget.onSelect(server.id);
                      Navigator.of(context).pop();
                    },
                    trailing: Row(
                      mainAxisSize: MainAxisSize.min,
                      children: [
                        IconButton(
                          onPressed: () => _startEdit(server),
                          tooltip: 'Edit',
                          icon: const Icon(
                            Icons.edit_outlined,
                            size: 16,
                            color: Color(0xff7f8b8d),
                          ),
                        ),
                        IconButton(
                          onPressed: () => _confirmRemove(server),
                          tooltip: 'Forget',
                          icon: const Icon(
                            Icons.delete_outline,
                            size: 16,
                            color: Color(0xff7f8b8d),
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
              );
            },
          ),
        ),
      ],
    );
  }

  Widget _buildJudgeTab() {
    final history = _judgeHistory;
    final rules = _judgeRules;

    return SingleChildScrollView(
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Container(
            padding: const EdgeInsets.all(12),
            decoration: BoxDecoration(
              color: const Color(0xff121618),
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: const Color(0xff263033)),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Row(
                  children: [
                    const Icon(
                      Icons.auto_awesome,
                      color: Color(0xff7fd1c7),
                      size: 18,
                    ),
                    const SizedBox(width: 8),
                    const Expanded(
                      child: Text(
                        'Tool-Call Approval Judge',
                        overflow: TextOverflow.ellipsis,
                        style: TextStyle(
                          fontSize: 15,
                          fontWeight: FontWeight.w700,
                        ),
                      ),
                    ),
                    const SizedBox(width: 8),
                    Container(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 6,
                        vertical: 2,
                      ),
                      decoration: BoxDecoration(
                        color: const Color(0xff7fd1c7).withValues(alpha: 0.15),
                        borderRadius: BorderRadius.circular(4),
                        border: Border.all(
                          color: const Color(0xff7fd1c7).withValues(alpha: 0.3),
                        ),
                      ),
                      child: const Text(
                        'Local AI · Liquid d1-2B',
                        style: TextStyle(
                          fontSize: 11,
                          fontWeight: FontWeight.w600,
                          color: Color(0xff7fd1c7),
                        ),
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 8),
                const Text(
                  'Auto-approves routine agent commands (reads, checks, tests) while stopping dangerous ones for manual confirmation. All decisions are evaluated locally in daemon memory with zero cloud telemetry.',
                  style: TextStyle(
                    fontSize: 13,
                    color: Color(0xff9aa6a8),
                    height: 1.4,
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(height: 14),

          // Workspace hook card
          const Text(
            'WORKSPACE HOOK INTEGRATION',
            style: TextStyle(
              fontSize: 11,
              fontWeight: FontWeight.w700,
              letterSpacing: 0.8,
              color: Color(0xff7f8b8d),
            ),
          ),
          const SizedBox(height: 8),
          Material(
            color: const Color(0xff121618),
            shape: RoundedRectangleBorder(
              borderRadius: BorderRadius.circular(8),
              side: BorderSide(
                color: _hookStatus?.enabled == true
                    ? const Color(0xff3b5356)
                    : const Color(0xff222a2d),
              ),
            ),
            child: Padding(
              padding: const EdgeInsets.all(12),
              child: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Row(
                    children: [
                      Icon(
                        _hookStatus?.enabled == true
                            ? Icons.check_circle_outline
                            : Icons.integration_instructions_outlined,
                        color: _hookStatus?.enabled == true
                            ? const Color(0xff7fd1c7)
                            : const Color(0xff9aa6a8),
                        size: 20,
                      ),
                      const SizedBox(width: 10),
                      Expanded(
                        child: Column(
                          crossAxisAlignment: CrossAxisAlignment.start,
                          children: [
                            const Text(
                              'Agent PreToolUse Hook',
                              style: TextStyle(
                                fontSize: 13,
                                fontWeight: FontWeight.w600,
                                color: Color(0xffcdd7d6),
                              ),
                            ),
                            const SizedBox(height: 2),
                            Text(
                              _hookStatus != null &&
                                      _hookStatus!.path.isNotEmpty
                                  ? _hookStatus!.path
                                  : '.agents/hooks.json',
                              style: const TextStyle(
                                fontSize: 11,
                                fontFamily: 'JetBrains Mono',
                                color: Color(0xff7f8b8d),
                              ),
                              overflow: TextOverflow.ellipsis,
                            ),
                          ],
                        ),
                      ),
                      const SizedBox(width: 12),
                      if (_loadingHookStatus || _savingHookStatus)
                        const SizedBox(
                          width: 24,
                          height: 24,
                          child: CircularProgressIndicator(
                            strokeWidth: 2,
                            valueColor: AlwaysStoppedAnimation(
                              Color(0xff7fd1c7),
                            ),
                          ),
                        )
                      else
                        Switch(
                          value: _hookStatus?.enabled ?? false,
                          // ignore: deprecated_member_use
                          activeColor: const Color(0xff7fd1c7),
                          activeTrackColor: const Color(0xff233c3e),
                          inactiveThumbColor: const Color(0xff7f8b8d),
                          inactiveTrackColor: const Color(0xff1b2426),
                          onChanged: widget.client != null
                              ? _toggleHookConfig
                              : null,
                        ),
                    ],
                  ),
                  if (_hookStatus?.enabled == true) ...[
                    const SizedBox(height: 8),
                    Container(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 8,
                        vertical: 4,
                      ),
                      decoration: BoxDecoration(
                        color: const Color(0xff7fd1c7).withValues(alpha: 0.1),
                        borderRadius: BorderRadius.circular(4),
                      ),
                      child: const Row(
                        children: [
                          Icon(Icons.check, size: 13, color: Color(0xff7fd1c7)),
                          SizedBox(width: 4),
                          Expanded(
                            child: Text(
                              'Hook enabled in .agents/hooks.json (auto-approved commands execute immediately).',
                              style: TextStyle(
                                fontSize: 11,
                                fontWeight: FontWeight.w500,
                                color: Color(0xff7fd1c7),
                              ),
                            ),
                          ),
                        ],
                      ),
                    ),
                  ],
                  if (_hookStatus != null && !_hookStatus!.shimInstalled) ...[
                    const SizedBox(height: 8),
                    Container(
                      padding: const EdgeInsets.symmetric(
                        horizontal: 8,
                        vertical: 4,
                      ),
                      decoration: BoxDecoration(
                        color: const Color(0xffffc857).withValues(alpha: 0.1),
                        borderRadius: BorderRadius.circular(4),
                      ),
                      child: const Row(
                        children: [
                          Icon(
                            Icons.warning_amber_rounded,
                            size: 14,
                            color: Color(0xffffc857),
                          ),
                          SizedBox(width: 6),
                          Expanded(
                            child: Text(
                              'triage-hook CLI not detected on PATH. Run the installation command below.',
                              style: TextStyle(
                                fontSize: 11,
                                color: Color(0xffffc857),
                              ),
                            ),
                          ),
                        ],
                      ),
                    ),
                  ],
                ],
              ),
            ),
          ),
          const SizedBox(height: 16),

          // Approval Traffic & Layer Analytics Dashboard
          _buildJudgeDashboard(history),
          const SizedBox(height: 16),

          // Recent Decision History / Traffic Audit
          Builder(
            builder: (context) {
              final filteredHistory = history.reversed.where((item) {
                if (_historyFilter != 'all') {
                  if (item.decision.toLowerCase() != _historyFilter) {
                    return false;
                  }
                }
                if (_historySearchQuery.isNotEmpty) {
                  final q = _historySearchQuery.toLowerCase();
                  final cmd = (item.commandLine ?? '').toLowerCase();
                  final tool = item.toolName.toLowerCase();
                  final rsn = item.reason.toLowerCase();
                  final src = item.source.toLowerCase();
                  if (!cmd.contains(q) &&
                      !tool.contains(q) &&
                      !rsn.contains(q) &&
                      !src.contains(q)) {
                    return false;
                  }
                }
                return true;
              }).toList();

              final allowTotal = history
                  .where((i) => i.decision.toLowerCase() == 'allow')
                  .length;
              final askTotal = history
                  .where((i) => i.decision.toLowerCase() == 'ask')
                  .length;
              final denyTotal = history
                  .where((i) => i.decision.toLowerCase() == 'deny')
                  .length;

              final displayedItems = filteredHistory
                  .take(_historyDisplayLimit)
                  .toList();

              return Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [
                  Row(
                    children: [
                      Expanded(
                        child: Text(
                          'RECENT DECISION HISTORY',
                          style: const TextStyle(
                            fontSize: 11,
                            fontWeight: FontWeight.w700,
                            letterSpacing: 0.8,
                            color: Color(0xff7f8b8d),
                          ),
                        ),
                      ),
                      if (_loadingJudgeData)
                        const SizedBox(
                          width: 14,
                          height: 14,
                          child: CircularProgressIndicator(
                            strokeWidth: 1.5,
                            valueColor: AlwaysStoppedAnimation(
                              Color(0xff7fd1c7),
                            ),
                          ),
                        )
                      else
                        IconButton(
                          onPressed: _loadJudgeData,
                          icon: const Icon(
                            Icons.refresh,
                            size: 16,
                            color: Color(0xff7fd1c7),
                          ),
                          tooltip: 'Refresh History & Rules',
                          padding: EdgeInsets.zero,
                          constraints: const BoxConstraints(),
                        ),
                    ],
                  ),
                  const SizedBox(height: 8),

                  // Filter & search toolbar
                  Row(
                    children: [
                      Expanded(
                        child: SizedBox(
                          height: 32,
                          child: TextField(
                            controller: _historySearchController,
                            onChanged: (val) => setState(
                              () => _historySearchQuery = val.trim(),
                            ),
                            style: const TextStyle(
                              fontSize: 12,
                              fontFamily: 'JetBrains Mono',
                              color: Color(0xffcdd7d6),
                            ),
                            decoration: InputDecoration(
                              hintText: 'Filter decisions by command, tool, or reason...',
                              hintStyle: const TextStyle(
                                fontSize: 11,
                                color: Color(0xff5a686b),
                              ),
                              prefixIcon: const Icon(
                                Icons.search,
                                size: 14,
                                color: Color(0xff7f8b8d),
                              ),
                              prefixIconConstraints: const BoxConstraints(
                                minWidth: 28,
                                minHeight: 28,
                              ),
                              suffixIcon: _historySearchQuery.isNotEmpty
                                  ? IconButton(
                                      icon: const Icon(
                                        Icons.clear,
                                        size: 14,
                                        color: Color(0xff7f8b8d),
                                      ),
                                      onPressed: () {
                                        _historySearchController.clear();
                                        setState(
                                          () => _historySearchQuery = '',
                                        );
                                      },
                                      padding: EdgeInsets.zero,
                                      constraints: const BoxConstraints(),
                                    )
                                  : null,
                              isDense: true,
                              contentPadding: const EdgeInsets.symmetric(
                                horizontal: 8,
                                vertical: 0,
                              ),
                              filled: true,
                              fillColor: const Color(0xff0d1113),
                              border: OutlineInputBorder(
                                borderRadius: BorderRadius.circular(6),
                                borderSide: const BorderSide(
                                  color: Color(0xff222a2d),
                                ),
                              ),
                              enabledBorder: OutlineInputBorder(
                                borderRadius: BorderRadius.circular(6),
                                borderSide: const BorderSide(
                                  color: Color(0xff222a2d),
                                ),
                              ),
                              focusedBorder: OutlineInputBorder(
                                borderRadius: BorderRadius.circular(6),
                                borderSide: const BorderSide(
                                  color: Color(0xff7fd1c7),
                                ),
                              ),
                            ),
                          ),
                        ),
                      ),
                      const SizedBox(width: 8),
                      // Filter pills
                      _buildHistoryFilterPill('all', 'All (${history.length})'),
                      const SizedBox(width: 4),
                      _buildHistoryFilterPill('allow', 'Allow ($allowTotal)'),
                      const SizedBox(width: 4),
                      _buildHistoryFilterPill('ask', 'Ask ($askTotal)'),
                      const SizedBox(width: 4),
                      _buildHistoryFilterPill('deny', 'Deny ($denyTotal)'),
                    ],
                  ),
                  const SizedBox(height: 8),

                  // History list container
                  Container(
                    padding: const EdgeInsets.all(12),
                    decoration: BoxDecoration(
                      color: const Color(0xff121618),
                      borderRadius: BorderRadius.circular(8),
                      border: Border.all(color: const Color(0xff222a2d)),
                    ),
                    child: history.isEmpty
                        ? const Padding(
                            padding: EdgeInsets.symmetric(vertical: 8),
                            child: Text(
                              'No tool calls judged yet. Live decisions evaluated while coding agents run will appear here.',
                              style: TextStyle(
                                fontSize: 12,
                                color: Color(0xff7f8b8d),
                              ),
                            ),
                          )
                        : filteredHistory.isEmpty
                        ? const Padding(
                            padding: EdgeInsets.symmetric(vertical: 8),
                            child: Text(
                              'No decisions match the current filter or search query.',
                              style: TextStyle(
                                fontSize: 12,
                                color: Color(0xff7f8b8d),
                              ),
                            ),
                          )
                        : Column(
                            children: [
                              for (
                                int i = 0;
                                i < displayedItems.length;
                                i++
                              ) ...[
                                _buildHistoryRow(displayedItems[i]),
                                if (i < displayedItems.length - 1)
                                  const Divider(
                                    color: Color(0xff1e2628),
                                    height: 16,
                                  ),
                              ],
                              if (filteredHistory.length >
                                  displayedItems.length) ...[
                                const Divider(
                                  color: Color(0xff1e2628),
                                  height: 16,
                                ),
                                Row(
                                  mainAxisAlignment: MainAxisAlignment.center,
                                  children: [
                                    TextButton(
                                      onPressed: () {
                                        setState(() {
                                          _historyDisplayLimit += 50;
                                        });
                                      },
                                      child: Text(
                                        'Show 50 more (${filteredHistory.length - displayedItems.length} remaining)',
                                        style: const TextStyle(
                                          fontSize: 12,
                                          color: Color(0xff7fd1c7),
                                        ),
                                      ),
                                    ),
                                    const SizedBox(width: 12),
                                    TextButton(
                                      onPressed: () {
                                        setState(() {
                                          _historyDisplayLimit =
                                              filteredHistory.length;
                                        });
                                      },
                                      child: Text(
                                        'Show all (${filteredHistory.length})',
                                        style: const TextStyle(
                                          fontSize: 12,
                                          color: Color(0xff9aa6a8),
                                        ),
                                      ),
                                    ),
                                  ],
                                ),
                              ],
                            ],
                          ),
                  ),
                ],
              );
            },
          ),
          const SizedBox(height: 16),

          // Custom & Built-in Allow Rules
          const Text(
            'AUTO-APPROVED COMMANDS (ALLOWLIST)',
            style: TextStyle(
              fontSize: 11,
              fontWeight: FontWeight.w700,
              letterSpacing: 0.8,
              color: Color(0xff7f8b8d),
            ),
          ),
          const SizedBox(height: 8),
          Container(
            padding: const EdgeInsets.all(12),
            decoration: BoxDecoration(
              color: const Color(0xff121618),
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: const Color(0xff222a2d)),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                const Text(
                  'Commands matching these prefixes execute immediately without prompting:',
                  style: TextStyle(fontSize: 12, color: Color(0xff9aa6a8)),
                ),
                const SizedBox(height: 8),

                // Custom allow rules chips
                if (rules != null && rules.customAllowCommands.isNotEmpty) ...[
                  Wrap(
                    spacing: 6,
                    runSpacing: 6,
                    children: [
                      for (final cmd in rules.customAllowCommands)
                        Chip(
                          backgroundColor: const Color(0xff1b2b2b),
                          side: const BorderSide(color: Color(0xff3b5356)),
                          label: Text(
                            cmd,
                            style: const TextStyle(
                              fontSize: 12,
                              fontFamily: 'JetBrains Mono',
                              color: Color(0xff7fd1c7),
                            ),
                          ),
                          deleteIcon: const Icon(
                            Icons.close,
                            size: 14,
                            color: Color(0xff7fd1c7),
                          ),
                          onDeleted: () => _removeAllowRule(cmd),
                        ),
                    ],
                  ),
                  const SizedBox(height: 10),
                ],

                // Add custom allow rule field
                Row(
                  children: [
                    Expanded(
                      child: TextField(
                        controller: _allowRuleController,
                        style: const TextStyle(
                          fontSize: 12,
                          fontFamily: 'JetBrains Mono',
                          color: Color(0xffcdd7d6),
                        ),
                        decoration: InputDecoration(
                          hintText: 'Add allow prefix (e.g. "pnpm test", "make check")',
                          hintStyle: const TextStyle(
                            fontSize: 11,
                            color: Color(0xff5a686b),
                          ),
                          isDense: true,
                          contentPadding: const EdgeInsets.symmetric(
                            horizontal: 10,
                            vertical: 8,
                          ),
                          filled: true,
                          fillColor: const Color(0xff0d1113),
                          border: OutlineInputBorder(
                            borderRadius: BorderRadius.circular(6),
                            borderSide: const BorderSide(
                              color: Color(0xff222a2d),
                            ),
                          ),
                          enabledBorder: OutlineInputBorder(
                            borderRadius: BorderRadius.circular(6),
                            borderSide: const BorderSide(
                              color: Color(0xff222a2d),
                            ),
                          ),
                          focusedBorder: OutlineInputBorder(
                            borderRadius: BorderRadius.circular(6),
                            borderSide: const BorderSide(
                              color: Color(0xff7fd1c7),
                            ),
                          ),
                        ),
                        onSubmitted: _addAllowRule,
                      ),
                    ),
                    const SizedBox(width: 8),
                    FilledButton.icon(
                      onPressed: () => _addAllowRule(_allowRuleController.text),
                      icon: const Icon(Icons.add, size: 14),
                      label: const Text('Add', style: TextStyle(fontSize: 12)),
                      style: FilledButton.styleFrom(
                        backgroundColor: const Color(0xff233c3e),
                        foregroundColor: const Color(0xff7fd1c7),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 8,
                        ),
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 10),

                // Collapsible built-in allow rules
                InkWell(
                  onTap: () =>
                      setState(() => _showBuiltinAllows = !_showBuiltinAllows),
                  borderRadius: BorderRadius.circular(4),
                  child: Padding(
                    padding: const EdgeInsets.symmetric(vertical: 4),
                    child: Row(
                      children: [
                        Icon(
                          _showBuiltinAllows
                              ? Icons.expand_less
                              : Icons.expand_more,
                          size: 16,
                          color: const Color(0xff7fd1c7),
                        ),
                        const SizedBox(width: 4),
                        Text(
                          '${_showBuiltinAllows ? "Hide" : "Show"} Built-in Allow Rules (${rules?.builtinAllowCommands.length ?? 0})',
                          style: const TextStyle(
                            fontSize: 12,
                            fontWeight: FontWeight.w600,
                            color: Color(0xff7fd1c7),
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
                if (_showBuiltinAllows && rules != null) ...[
                  const SizedBox(height: 8),
                  Container(
                    padding: const EdgeInsets.all(8),
                    decoration: BoxDecoration(
                      color: const Color(0xff0d1113),
                      borderRadius: BorderRadius.circular(6),
                      border: Border.all(color: const Color(0xff1b2426)),
                    ),
                    child: Wrap(
                      spacing: 4,
                      runSpacing: 4,
                      children: [
                        for (final cmd in rules.builtinAllowCommands)
                          Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 6,
                              vertical: 2,
                            ),
                            decoration: BoxDecoration(
                              color: const Color(0xff161e20),
                              borderRadius: BorderRadius.circular(4),
                            ),
                            child: Text(
                              cmd,
                              style: const TextStyle(
                                fontSize: 11,
                                fontFamily: 'JetBrains Mono',
                                color: Color(0xff9aa6a8),
                              ),
                            ),
                          ),
                      ],
                    ),
                  ),
                ],
              ],
            ),
          ),
          const SizedBox(height: 16),

          // Custom & Built-in Deny Rules
          const Text(
            'HARD DENY RULES (BLOCKED IMMEDIATELY)',
            style: TextStyle(
              fontSize: 11,
              fontWeight: FontWeight.w700,
              letterSpacing: 0.8,
              color: Color(0xff7f8b8d),
            ),
          ),
          const SizedBox(height: 8),
          Container(
            padding: const EdgeInsets.all(12),
            decoration: BoxDecoration(
              color: const Color(0xff121618),
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: const Color(0xff222a2d)),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                const Text(
                  'Commands or target paths containing these substrings are blocked immediately:',
                  style: TextStyle(fontSize: 12, color: Color(0xff9aa6a8)),
                ),
                const SizedBox(height: 8),

                // Custom deny rules chips
                if (rules != null && rules.customDenySubstrings.isNotEmpty) ...[
                  Wrap(
                    spacing: 6,
                    runSpacing: 6,
                    children: [
                      for (final sub in rules.customDenySubstrings)
                        Chip(
                          backgroundColor: const Color(0xff2d1717),
                          side: const BorderSide(color: Color(0xff5c2626)),
                          label: Text(
                            sub,
                            style: const TextStyle(
                              fontSize: 12,
                              fontFamily: 'JetBrains Mono',
                              color: Color(0xffff6b6b),
                            ),
                          ),
                          deleteIcon: const Icon(
                            Icons.close,
                            size: 14,
                            color: Color(0xffff6b6b),
                          ),
                          onDeleted: () => _removeDenyRule(sub),
                        ),
                    ],
                  ),
                  const SizedBox(height: 10),
                ],

                // Add custom deny rule field
                Row(
                  children: [
                    Expanded(
                      child: TextField(
                        controller: _denyRuleController,
                        style: const TextStyle(
                          fontSize: 12,
                          fontFamily: 'JetBrains Mono',
                          color: Color(0xffcdd7d6),
                        ),
                        decoration: InputDecoration(
                          hintText: 'Add deny pattern (e.g. "terraform apply", "drop database")',
                          hintStyle: const TextStyle(
                            fontSize: 11,
                            color: Color(0xff5a686b),
                          ),
                          isDense: true,
                          contentPadding: const EdgeInsets.symmetric(
                            horizontal: 10,
                            vertical: 8,
                          ),
                          filled: true,
                          fillColor: const Color(0xff0d1113),
                          border: OutlineInputBorder(
                            borderRadius: BorderRadius.circular(6),
                            borderSide: const BorderSide(
                              color: Color(0xff222a2d),
                            ),
                          ),
                          enabledBorder: OutlineInputBorder(
                            borderRadius: BorderRadius.circular(6),
                            borderSide: const BorderSide(
                              color: Color(0xff222a2d),
                            ),
                          ),
                          focusedBorder: OutlineInputBorder(
                            borderRadius: BorderRadius.circular(6),
                            borderSide: const BorderSide(
                              color: Color(0xffff6b6b),
                            ),
                          ),
                        ),
                        onSubmitted: _addDenyRule,
                      ),
                    ),
                    const SizedBox(width: 8),
                    FilledButton.icon(
                      onPressed: () => _addDenyRule(_denyRuleController.text),
                      icon: const Icon(Icons.add, size: 14),
                      label: const Text('Add', style: TextStyle(fontSize: 12)),
                      style: FilledButton.styleFrom(
                        backgroundColor: const Color(0xff3e1b1b),
                        foregroundColor: const Color(0xffff6b6b),
                        padding: const EdgeInsets.symmetric(
                          horizontal: 12,
                          vertical: 8,
                        ),
                      ),
                    ),
                  ],
                ),
                const SizedBox(height: 10),

                // Collapsible built-in deny rules
                InkWell(
                  onTap: () =>
                      setState(() => _showBuiltinDenies = !_showBuiltinDenies),
                  borderRadius: BorderRadius.circular(4),
                  child: Padding(
                    padding: const EdgeInsets.symmetric(vertical: 4),
                    child: Row(
                      children: [
                        Icon(
                          _showBuiltinDenies
                              ? Icons.expand_less
                              : Icons.expand_more,
                          size: 16,
                          color: const Color(0xffff6b6b),
                        ),
                        const SizedBox(width: 4),
                        Text(
                          '${_showBuiltinDenies ? "Hide" : "Show"} Built-in Deny Rules (${rules?.builtinDenySubstrings.length ?? 0})',
                          style: const TextStyle(
                            fontSize: 12,
                            fontWeight: FontWeight.w600,
                            color: Color(0xffff6b6b),
                          ),
                        ),
                      ],
                    ),
                  ),
                ),
                if (_showBuiltinDenies && rules != null) ...[
                  const SizedBox(height: 8),
                  Container(
                    padding: const EdgeInsets.all(8),
                    decoration: BoxDecoration(
                      color: const Color(0xff0d1113),
                      borderRadius: BorderRadius.circular(6),
                      border: Border.all(color: const Color(0xff1b2426)),
                    ),
                    child: Wrap(
                      spacing: 4,
                      runSpacing: 4,
                      children: [
                        for (final sub in rules.builtinDenySubstrings)
                          Container(
                            padding: const EdgeInsets.symmetric(
                              horizontal: 6,
                              vertical: 2,
                            ),
                            decoration: BoxDecoration(
                              color: const Color(0xff1e1616),
                              borderRadius: BorderRadius.circular(4),
                            ),
                            child: Text(
                              sub,
                              style: const TextStyle(
                                fontSize: 11,
                                fontFamily: 'JetBrains Mono',
                                color: Color(0xffd89696),
                              ),
                            ),
                          ),
                      ],
                    ),
                  ),
                ],
              ],
            ),
          ),
          const SizedBox(height: 16),

          // 3-Layer Decision Engine
          const Text(
            '3-LAYER DECISION ENGINE',
            style: TextStyle(
              fontSize: 11,
              fontWeight: FontWeight.w700,
              letterSpacing: 0.8,
              color: Color(0xff7f8b8d),
            ),
          ),
          const SizedBox(height: 8),
          _buildLayerRow(
            icon: Icons.shield_outlined,
            iconColor: const Color(0xffff6b6b),
            title: 'Layer 1: Deterministic Deny',
            description: 'Destructive commands (rm -rf, git push --force) and credential files (.ssh, .env) are blocked instantly.',
          ),
          const SizedBox(height: 6),
          _buildLayerRow(
            icon: Icons.bolt,
            iconColor: const Color(0xff7fd1c7),
            title: 'Layer 2: Deterministic Allow',
            description: 'Safe read-only commands (git status/diff/log, cargo test, flutter test) auto-approve in <10ms.',
          ),
          const SizedBox(height: 6),
          _buildLayerRow(
            icon: Icons.auto_awesome,
            iconColor: const Color(0xffffc857),
            title: 'Layer 3: Local Model',
            description: 'Ambiguous commands are scored in a single forward pass by the resident Liquid d1 decision model (allow/ask).',
          ),
          const SizedBox(height: 16),

          // Agent setup guide
          const Text(
            'AGENT SETUP GUIDE',
            style: TextStyle(
              fontSize: 11,
              fontWeight: FontWeight.w700,
              letterSpacing: 0.8,
              color: Color(0xff7f8b8d),
            ),
          ),
          const SizedBox(height: 8),
          const Text(
            '1. Install the hook shim on PATH:',
            style: TextStyle(
              fontSize: 13,
              fontWeight: FontWeight.w600,
              color: Color(0xffcdd7d6),
            ),
          ),
          const SizedBox(height: 6),
          const _CodeSnippetBox(
            code: 'TRIAGE_SKIP_FLUTTER_BUILD=1 cargo install --path crates/triage-hook',
          ),
          const SizedBox(height: 12),
          const Text(
            '2. Generated workspace .agents/hooks.json (managed by switch above):',
            style: TextStyle(
              fontSize: 13,
              fontWeight: FontWeight.w600,
              color: Color(0xffcdd7d6),
            ),
          ),
          const SizedBox(height: 6),
          const _CodeSnippetBox(
            code:
                '{\n'
                '  "triage-approval-judge": {\n'
                '    "enabled": true,\n'
                '    "PreToolUse": [\n'
                '      {\n'
                '        "matcher": ".*",\n'
                '        "hooks": [\n'
                '          {\n'
                '            "type": "command",\n'
                '            "command": "triage-hook",\n'
                '            "timeout": 15\n'
                '          }\n'
                '        ]\n'
                '      }\n'
                '    ]\n'
                '  }\n'
                '}',
          ),
          const SizedBox(height: 12),
          const Text(
            '3. Run agent inside Triage:',
            style: TextStyle(
              fontSize: 13,
              fontWeight: FontWeight.w600,
              color: Color(0xffcdd7d6),
            ),
          ),
          const SizedBox(height: 4),
          const Text(
            'Start your agent (agy, claude, etc.) inside any Triage terminal session. Triage automatically injects TRIAGE_SESSION_ID so tool calls associate with your active session.',
            style: TextStyle(
              fontSize: 12,
              color: Color(0xff9aa6a8),
              height: 1.4,
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildHistoryFilterPill(String filterKey, String label) {
    final isSelected = _historyFilter == filterKey;
    return InkWell(
      onTap: () => setState(() => _historyFilter = filterKey),
      borderRadius: BorderRadius.circular(5),
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
        decoration: BoxDecoration(
          color: isSelected ? const Color(0xff1b2b2b) : const Color(0xff0d1113),
          borderRadius: BorderRadius.circular(5),
          border: Border.all(
            color: isSelected
                ? const Color(0xff7fd1c7)
                : const Color(0xff222a2d),
          ),
        ),
        child: Text(
          label,
          style: TextStyle(
            fontSize: 11,
            fontWeight: isSelected ? FontWeight.w700 : FontWeight.w500,
            color: isSelected
                ? const Color(0xff7fd1c7)
                : const Color(0xff9aa6a8),
          ),
        ),
      ),
    );
  }

  Widget _buildHistoryRow(JudgeRecordItem item) {
    final (badgeBg, badgeBorder, badgeText, badgeLabel) = switch (item.decision
        .toLowerCase()) {
      'deny' => (
        const Color(0xffff6b6b).withValues(alpha: 0.15),
        const Color(0xffff6b6b).withValues(alpha: 0.4),
        const Color(0xffff6b6b),
        'DENY',
      ),
      'allow' => (
        const Color(0xff7fd1c7).withValues(alpha: 0.15),
        const Color(0xff7fd1c7).withValues(alpha: 0.4),
        const Color(0xff7fd1c7),
        'ALLOW',
      ),
      _ => (
        const Color(0xffffc857).withValues(alpha: 0.15),
        const Color(0xffffc857).withValues(alpha: 0.4),
        const Color(0xffffc857),
        'ASK',
      ),
    };

    final command = item.commandLine?.trim();
    String? suggestedPrefix;
    if (item.decision.toLowerCase() != 'allow') {
      if (command != null && command.isNotEmpty) {
        final tokens = command.split(' ');
        suggestedPrefix = tokens.take(2).join(' ');
      } else if (item.toolName.isNotEmpty && item.toolName != 'run_command') {
        suggestedPrefix = item.toolName;
      }
    }

    final isAlreadyAllowed =
        suggestedPrefix != null &&
        (_judgeRules?.customAllowCommands.contains(suggestedPrefix) ?? false);

    return Column(
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            Container(
              padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
              decoration: BoxDecoration(
                color: badgeBg,
                borderRadius: BorderRadius.circular(4),
                border: Border.all(color: badgeBorder),
              ),
              child: Text(
                badgeLabel,
                style: TextStyle(
                  fontSize: 10,
                  fontWeight: FontWeight.w700,
                  color: badgeText,
                ),
              ),
            ),
            const SizedBox(width: 8),
            Text(
              item.toolName,
              style: const TextStyle(
                fontSize: 12,
                fontWeight: FontWeight.w600,
                color: Color(0xffcdd7d6),
              ),
            ),
            const Spacer(),
            Text(
              item.timestamp.contains('T')
                  ? item.timestamp.split('T').last.replaceAll('Z', '')
                  : item.timestamp,
              style: const TextStyle(fontSize: 10, color: Color(0xff5a686b)),
            ),
          ],
        ),
        if (command != null && command.isNotEmpty) ...[
          const SizedBox(height: 4),
          Container(
            width: double.infinity,
            padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 4),
            decoration: BoxDecoration(
              color: const Color(0xff0d1113),
              borderRadius: BorderRadius.circular(4),
            ),
            child: Text(
              command,
              style: const TextStyle(
                fontSize: 11,
                fontFamily: 'JetBrains Mono',
                color: Color(0xffcdd7d6),
              ),
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
            ),
          ),
        ],
        const SizedBox(height: 4),
        Row(
          crossAxisAlignment: CrossAxisAlignment.center,
          children: [
            Expanded(
              child: Text(
                item.reason.isNotEmpty ? item.reason : 'Source: ${item.source}',
                style: const TextStyle(fontSize: 11, color: Color(0xff7f8b8d)),
                overflow: TextOverflow.ellipsis,
              ),
            ),
          ],
        ),
        if (suggestedPrefix != null && suggestedPrefix.isNotEmpty) ...[
          const SizedBox(height: 6),
          Row(
            children: [
              if (isAlreadyAllowed) ...[
                Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 8,
                    vertical: 3,
                  ),
                  decoration: BoxDecoration(
                    color: const Color(0xff7fd1c7).withValues(alpha: 0.12),
                    borderRadius: BorderRadius.circular(4),
                    border: Border.all(
                      color: const Color(0xff7fd1c7).withValues(alpha: 0.35),
                    ),
                  ),
                  child: Row(
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      const Icon(
                        Icons.check,
                        size: 12,
                        color: Color(0xff7fd1c7),
                      ),
                      const SizedBox(width: 4),
                      Text(
                        'Allowed via "$suggestedPrefix"',
                        style: const TextStyle(
                          fontSize: 11,
                          fontWeight: FontWeight.w600,
                          color: Color(0xff7fd1c7),
                        ),
                      ),
                    ],
                  ),
                ),
              ] else ...[
                OutlinedButton.icon(
                  onPressed: () => _addAllowRule(suggestedPrefix!),
                  icon: const Icon(
                    Icons.add,
                    size: 13,
                    color: Color(0xff7fd1c7),
                  ),
                  label: Text(
                    'Always Allow "$suggestedPrefix"',
                    style: const TextStyle(
                      fontSize: 11,
                      fontWeight: FontWeight.w600,
                      color: Color(0xff7fd1c7),
                    ),
                  ),
                  style: OutlinedButton.styleFrom(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 10,
                      vertical: 4,
                    ),
                    minimumSize: Size.zero,
                    side: BorderSide(
                      color: const Color(0xff7fd1c7).withValues(alpha: 0.45),
                    ),
                    backgroundColor: const Color(0xff7fd1c7)
                        .withValues(alpha: 0.08),
                    shape: RoundedRectangleBorder(
                      borderRadius: BorderRadius.circular(5),
                    ),
                  ),
                ),
              ],
            ],
          ),
        ],
      ],
    );
  }

  Widget _buildJudgeDashboard(List<JudgeRecordItem> history) {
    final total = history.length;
    final allowCount = history
        .where((i) => i.decision.toLowerCase() == 'allow')
        .length;
    final askCount = history
        .where((i) => i.decision.toLowerCase() == 'ask')
        .length;
    final denyCount = history
        .where((i) => i.decision.toLowerCase() == 'deny')
        .length;

    final allowPct = total == 0 ? 0.0 : (allowCount / total) * 100;
    final askPct = total == 0 ? 0.0 : (askCount / total) * 100;
    final denyPct = total == 0 ? 0.0 : (denyCount / total) * 100;

    int l1Count = 0; // Deterministic allowlist & safe tools
    int l2Count = 0; // Local model decisions
    int l2Allow = 0;
    int l2Ask = 0;
    int l3Count = 0; // Sensitive / guardrails / fallback
    int hardDenyCount = 0;

    for (final item in history) {
      final dec = item.decision.toLowerCase();
      final src = item.source.toLowerCase();
      final rsn = item.reason.toLowerCase();

      if (dec == 'deny' || src.contains('deny')) {
        hardDenyCount++;
      } else if (src.contains('model') || rsn.contains('model')) {
        l2Count++;
        if (dec == 'allow') l2Allow++;
        if (dec == 'ask') l2Ask++;
      } else if (src == 'fallback' ||
          src.contains('sensitive') ||
          rsn.contains('manual approval') ||
          rsn.contains('credential')) {
        l3Count++;
      } else if (src.contains('allow') ||
          rsn.contains('allow') ||
          rsn.contains('read-only') ||
          rsn.contains('edit tool')) {
        l1Count++;
      } else {
        if (dec == 'allow') {
          l1Count++;
        } else {
          l3Count++;
        }
      }
    }

    return Container(
      padding: const EdgeInsets.all(14),
      decoration: BoxDecoration(
        color: const Color(0xff121618),
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: const Color(0xff222a2d)),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              const Icon(
                Icons.analytics_outlined,
                size: 16,
                color: Color(0xff7fd1c7),
              ),
              const SizedBox(width: 6),
              const Text(
                'APPROVAL TRAFFIC DASHBOARD',
                style: TextStyle(
                  fontSize: 11,
                  fontWeight: FontWeight.w700,
                  letterSpacing: 0.8,
                  color: Color(0xff7f8b8d),
                ),
              ),
              const Spacer(),
              Text(
                '$total total evaluated',
                style: const TextStyle(fontSize: 11, color: Color(0xff9aa6a8)),
              ),
            ],
          ),
          const SizedBox(height: 12),

          // 3 Metric Cards Row
          LayoutBuilder(
            builder: (context, constraints) {
              final cardWidth = (constraints.maxWidth - 16) / 3;
              return Row(
                children: [
                  _buildStatCard(
                    title: 'Auto-Approved',
                    count: allowCount,
                    percentage: allowPct,
                    color: const Color(0xff7fd1c7),
                    icon: Icons.check_circle_outline,
                    subtitle: '0 prompts needed',
                    width: cardWidth,
                  ),
                  const SizedBox(width: 8),
                  _buildStatCard(
                    title: 'Prompted (Ask)',
                    count: askCount,
                    percentage: askPct,
                    color: const Color(0xffffc857),
                    icon: Icons.help_outline,
                    subtitle: 'Passed to AI / user',
                    width: cardWidth,
                  ),
                  const SizedBox(width: 8),
                  _buildStatCard(
                    title: 'Hard Denied',
                    count: denyCount,
                    percentage: denyPct,
                    color: const Color(0xffff6b6b),
                    icon: Icons.block,
                    subtitle: 'Blocked by rules',
                    width: cardWidth,
                  ),
                ],
              );
            },
          ),
          const SizedBox(height: 12),

          // Multi-color Ratio Distribution Bar
          ClipRRect(
            borderRadius: BorderRadius.circular(4),
            child: SizedBox(
              height: 6,
              child: Row(
                children: [
                  if (total == 0)
                    Expanded(child: Container(color: const Color(0xff222a2d)))
                  else ...[
                    if (allowCount > 0)
                      Expanded(
                        flex: allowCount,
                        child: Container(color: const Color(0xff7fd1c7)),
                      ),
                    if (askCount > 0)
                      Expanded(
                        flex: askCount,
                        child: Container(color: const Color(0xffffc857)),
                      ),
                    if (denyCount > 0)
                      Expanded(
                        flex: denyCount,
                        child: Container(color: const Color(0xffff6b6b)),
                      ),
                  ],
                ],
              ),
            ),
          ),
          const SizedBox(height: 14),

          // Layer Breakdown Section
          const Text(
            'DECISION LAYERS BREAKDOWN',
            style: TextStyle(
              fontSize: 10,
              fontWeight: FontWeight.w700,
              letterSpacing: 0.6,
              color: Color(0xff5a686b),
            ),
          ),
          const SizedBox(height: 8),

          _buildLayerMetricRow(
            icon: Icons.bolt,
            iconColor: const Color(0xff7fd1c7),
            title: 'Layer 1: Deterministic Allowlist',
            description: 'Safe reads, diffs, formatting, tests, status & custom prefixes',
            countText: '$l1Count calls approved',
            statusColor: const Color(0xff7fd1c7),
          ),
          const SizedBox(height: 6),
          _buildLayerMetricRow(
            icon: Icons.psychology,
            iconColor: const Color(0xffb39ddb),
            title: 'Layer 2: Local AI Neural Model',
            description:
                'Evaluated unclassified shell commands ($l2Allow allowed, $l2Ask escalated)',
            countText: '$l2Count calls evaluated',
            statusColor: const Color(0xffb39ddb),
          ),
          const SizedBox(height: 6),
          _buildLayerMetricRow(
            icon: Icons.shield_outlined,
            iconColor: const Color(0xffffc857),
            title: 'Layer 3: Security & Sensitivity Guardrails',
            description: 'Credential paths, network pipes, destructive flags & remote pushes',
            countText: '$l3Count calls escalated to Ask',
            statusColor: const Color(0xffffc857),
          ),
          if (hardDenyCount > 0) ...[
            const SizedBox(height: 6),
            _buildLayerMetricRow(
              icon: Icons.block,
              iconColor: const Color(0xffff6b6b),
              title: 'Hard Deny Substrings',
              description: 'Blocked immediately via user deny rules',
              countText: '$hardDenyCount calls blocked',
              statusColor: const Color(0xffff6b6b),
            ),
          ],
        ],
      ),
    );
  }

  Widget _buildStatCard({
    required String title,
    required int count,
    required double percentage,
    required Color color,
    required IconData icon,
    required String subtitle,
    required double width,
  }) {
    return Container(
      width: width,
      padding: const EdgeInsets.all(10),
      decoration: BoxDecoration(
        color: const Color(0xff0d1113),
        borderRadius: BorderRadius.circular(6),
        border: Border.all(color: color.withValues(alpha: 0.25)),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Icon(icon, size: 14, color: color),
              const SizedBox(width: 4),
              Expanded(
                child: Text(
                  title,
                  style: TextStyle(
                    fontSize: 11,
                    fontWeight: FontWeight.w600,
                    color: color,
                  ),
                  overflow: TextOverflow.ellipsis,
                ),
              ),
            ],
          ),
          const SizedBox(height: 6),
          Row(
            crossAxisAlignment: CrossAxisAlignment.baseline,
            textBaseline: TextBaseline.alphabetic,
            children: [
              Text(
                '$count',
                style: const TextStyle(
                  fontSize: 18,
                  fontWeight: FontWeight.w700,
                  color: Color(0xffcdd7d6),
                ),
              ),
              const SizedBox(width: 4),
              Text(
                '(${percentage.toStringAsFixed(0)}%)',
                style: TextStyle(
                  fontSize: 11,
                  fontWeight: FontWeight.w600,
                  color: color,
                ),
              ),
            ],
          ),
          const SizedBox(height: 2),
          Text(
            subtitle,
            style: const TextStyle(fontSize: 10, color: Color(0xff5a686b)),
            overflow: TextOverflow.ellipsis,
          ),
        ],
      ),
    );
  }

  Widget _buildLayerMetricRow({
    required IconData icon,
    required Color iconColor,
    required String title,
    required String description,
    required String countText,
    required Color statusColor,
  }) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
      decoration: BoxDecoration(
        color: const Color(0xff0d1113),
        borderRadius: BorderRadius.circular(6),
        border: Border.all(color: const Color(0xff1b2426)),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.center,
        children: [
          Icon(icon, size: 16, color: iconColor),
          const SizedBox(width: 8),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  title,
                  style: const TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                    color: Color(0xffcdd7d6),
                  ),
                ),
                Text(
                  description,
                  style: const TextStyle(
                    fontSize: 10,
                    color: Color(0xff7f8b8d),
                  ),
                ),
              ],
            ),
          ),
          const SizedBox(width: 8),
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
            decoration: BoxDecoration(
              color: statusColor.withValues(alpha: 0.12),
              borderRadius: BorderRadius.circular(4),
              border: Border.all(color: statusColor.withValues(alpha: 0.3)),
            ),
            child: Text(
              countText,
              style: TextStyle(
                fontSize: 10,
                fontWeight: FontWeight.w600,
                color: statusColor,
              ),
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildLayerRow({
    required IconData icon,
    required Color iconColor,
    required String title,
    required String description,
  }) {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
      decoration: BoxDecoration(
        color: const Color(0xff101416),
        borderRadius: BorderRadius.circular(6),
        border: Border.all(color: const Color(0xff222a2d)),
      ),
      child: Row(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Icon(icon, size: 16, color: iconColor),
          const SizedBox(width: 8),
          Expanded(
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                Text(
                  title,
                  style: TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                    color: iconColor,
                  ),
                ),
                const SizedBox(height: 2),
                Text(
                  description,
                  style: const TextStyle(
                    fontSize: 11,
                    color: Color(0xff9aa6a8),
                    height: 1.35,
                  ),
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildPreferencesTab() {
    return SingleChildScrollView(
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.stretch,
        children: [
          Container(
            padding: const EdgeInsets.all(14),
            decoration: BoxDecoration(
              color: const Color(0xff121618),
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: const Color(0xff263033)),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                const Text(
                  'Terminal Settings',
                  style: TextStyle(fontSize: 14, fontWeight: FontWeight.w700),
                ),
                const SizedBox(height: 10),
                const Row(
                  children: [
                    Icon(Icons.terminal, size: 16, color: Color(0xff7fd1c7)),
                    SizedBox(width: 8),
                    Text(
                      'Font Family: JetBrains Mono',
                      style: TextStyle(fontSize: 13, color: Color(0xffcdd7d6)),
                    ),
                  ],
                ),
                const SizedBox(height: 8),
                const Text(
                  'Customized with full unicode symbol support, italic & bold variants.',
                  style: TextStyle(fontSize: 12, color: Color(0xff7f8b8d)),
                ),
              ],
            ),
          ),
          const SizedBox(height: 14),
          Container(
            padding: const EdgeInsets.all(14),
            decoration: BoxDecoration(
              color: const Color(0xff121618),
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: const Color(0xff263033)),
            ),
            child: Column(
              crossAxisAlignment: CrossAxisAlignment.start,
              children: [
                const Text(
                  'Client Identity & Pairing',
                  style: TextStyle(fontSize: 14, fontWeight: FontWeight.w700),
                ),
                const SizedBox(height: 8),
                const Text(
                  'This client authenticates against daemons using a persistent cryptographic token stored in secure storage.',
                  style: TextStyle(
                    fontSize: 12,
                    color: Color(0xff9aa6a8),
                    height: 1.4,
                  ),
                ),
                const SizedBox(height: 10),
                const Text(
                  'Client ID:',
                  style: TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                    color: Color(0xffcdd7d6),
                  ),
                ),
                const SizedBox(height: 4),
                _CodeSnippetBox(
                  code:
                      widget.clientId ??
                      retrieveClientId() ??
                      'Initializing...',
                ),
              ],
            ),
          ),
        ],
      ),
    );
  }
}

/// Form for one daemon: its address, and the name to show it under. Validates
/// the address with [parseDaemonAddress] and calls [onSubmit] with the raw
/// (un-normalized) text, so the caller persists exactly what the user typed.
///
/// The label is optional — left blank it falls back to the host, which is what
/// an unnamed server would have been called anyway.
class ConnectionSettingsForm extends StatefulWidget {
  const ConnectionSettingsForm({
    super.key,
    required this.onSubmit,
    this.onCancel,
    this.initialAddress,
    this.initialLabel,
    this.submitLabel = 'Connect',
    this.title = 'Connect to a Triage daemon',
    this.subtitle,
  });

  /// Called with the raw address and the label — null when left blank.
  final void Function(String address, String? label) onSubmit;
  final VoidCallback? onCancel;
  final String? initialAddress;
  final String? initialLabel;
  final String submitLabel;
  final String title;
  final String? subtitle;

  @override
  State<ConnectionSettingsForm> createState() => _ConnectionSettingsFormState();
}

class _ConnectionSettingsFormState extends State<ConnectionSettingsForm> {
  late final TextEditingController _controller;
  late final TextEditingController _labelController;
  String? _error;

  @override
  void initState() {
    super.initState();
    _controller = TextEditingController(
      text: widget.initialAddress ?? '127.0.0.1',
    );
    _labelController = TextEditingController(text: widget.initialLabel ?? '');
  }

  @override
  void dispose() {
    _controller.dispose();
    _labelController.dispose();
    super.dispose();
  }

  void _submit() {
    final raw = _controller.text.trim();
    final uri = parseDaemonAddress(raw);
    if (uri == null) {
      setState(
        () => _error = 'Enter a valid host, host:port, or ws://, wss://, http://, or https:// URL.',
      );
      return;
    }
    final label = _labelController.text.trim();
    widget.onSubmit(raw, label.isEmpty ? null : label);
  }

  @override
  Widget build(BuildContext context) {
    final preview = parseDaemonAddress(_controller.text.trim());
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            const Icon(Icons.dns_outlined, color: Color(0xff7fd1c7), size: 22),
            const SizedBox(width: 10),
            Expanded(
              child: Text(
                widget.title,
                style: const TextStyle(
                  fontSize: 18,
                  fontWeight: FontWeight.w700,
                ),
              ),
            ),
          ],
        ),
        if (widget.subtitle != null) ...[
          const SizedBox(height: 8),
          Text(
            widget.subtitle!,
            style: const TextStyle(color: Color(0xff9aa6a8), fontSize: 13),
          ),
        ],
        const SizedBox(height: 18),
        TextField(
          controller: _controller,
          autofocus: true,
          onChanged: (_) {
            // Single rebuild: clears any stale error and refreshes the preview.
            setState(() => _error = null);
          },
          onSubmitted: (_) => _submit(),
          decoration: InputDecoration(
            labelText: 'Daemon address',
            hintText: '100.64.2.7  ·  192.168.1.5:7777  ·  wss://host:7777',
            errorText: _error,
            prefixIcon: const Icon(Icons.lan_outlined, size: 20),
            border: const OutlineInputBorder(),
          ),
        ),
        const SizedBox(height: 8),
        Text(
          preview == null ? 'Will connect to: —' : 'Will connect to: $preview',
          style: const TextStyle(color: Color(0xff7f8b8d), fontSize: 12),
        ),
        const SizedBox(height: 16),
        TextField(
          controller: _labelController,
          onSubmitted: (_) => _submit(),
          decoration: InputDecoration(
            labelText: 'Name (optional)',
            hintText: DaemonServer.defaultLabelFor(_controller.text.trim()),
            prefixIcon: const Icon(Icons.label_outline, size: 20),
            border: const OutlineInputBorder(),
          ),
        ),
        const SizedBox(height: 20),
        Row(
          mainAxisAlignment: MainAxisAlignment.end,
          children: [
            if (widget.onCancel != null) ...[
              TextButton(
                onPressed: widget.onCancel,
                child: const Text('Cancel'),
              ),
              const SizedBox(width: 8),
            ],
            FilledButton.icon(
              onPressed: _submit,
              icon: const Icon(Icons.link, size: 18),
              label: Text(widget.submitLabel),
            ),
          ],
        ),
      ],
    );
  }
}

class _NewSessionMenu extends StatelessWidget {
  const _NewSessionMenu({
    required this.selectedShell,
    required this.shellOptions,
    required this.showShellMenu,
    required this.onCreateSession,
  });

  final NewSessionShell selectedShell;
  final List<NewSessionShell> shellOptions;
  final bool showShellMenu;
  final ValueChanged<NewSessionShell> onCreateSession;

  @override
  Widget build(BuildContext context) {
    if (!showShellMenu || shellOptions.length <= 1) {
      final shell = shellOptions.isEmpty ? selectedShell : shellOptions.first;
      return IconButton(
        tooltip: 'New session',
        icon: const Icon(Icons.add, color: Color(0xffcdd7d6)),
        onPressed: () => onCreateSession(shell),
      );
    }

    return PopupMenuButton<NewSessionShell>(
      tooltip: 'New session',
      icon: const Icon(Icons.add, color: Color(0xffcdd7d6)),
      onSelected: onCreateSession,
      itemBuilder: (context) => [
        for (final shell in shellOptions)
          CheckedPopupMenuItem<NewSessionShell>(
            value: shell,
            checked: shell == selectedShell,
            child: Text('${shell.label} (${shell.command})'),
          ),
      ],
    );
  }
}

class _CustomLabelDialog extends StatefulWidget {
  const _CustomLabelDialog({this.initialLabel});

  final String? initialLabel;

  @override
  State<_CustomLabelDialog> createState() => _CustomLabelDialogState();
}

class _CustomLabelDialogState extends State<_CustomLabelDialog> {
  late final TextEditingController _controller;

  @override
  void initState() {
    super.initState();
    _controller = TextEditingController(text: widget.initialLabel ?? '');
    _controller.selection = TextSelection(
      baseOffset: 0,
      extentOffset: _controller.text.length,
    );
  }

  @override
  void dispose() {
    _controller.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    final hasExisting =
        widget.initialLabel != null && widget.initialLabel!.trim().isNotEmpty;
    return AlertDialog(
      backgroundColor: const Color(0xff161b1d),
      shape: RoundedRectangleBorder(
        borderRadius: BorderRadius.circular(16),
        side: const BorderSide(color: Color(0xff2a3437)),
      ),
      title: Text(
        hasExisting ? 'Edit Custom Label' : 'Assign Custom Label',
        style: const TextStyle(
          color: Color(0xffcdd7d6),
          fontSize: 18,
          fontWeight: FontWeight.w700,
        ),
      ),
      content: SizedBox(
        width: 380,
        child: Column(
          mainAxisSize: MainAxisSize.min,
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            const Text(
              'Set a custom label to easily differentiate this session in the side rail.',
              style: TextStyle(color: Color(0xff8b9799), fontSize: 13),
            ),
            const SizedBox(height: 16),
            TextField(
              controller: _controller,
              autofocus: true,
              style: const TextStyle(color: Color(0xffcdd7d6), fontSize: 14),
              decoration: InputDecoration(
                hintText: 'e.g. Frontend Server, Build Agent, DB Migration',
                hintStyle: const TextStyle(color: Color(0xff607073)),
                filled: true,
                fillColor: const Color(0xff111517),
                border: OutlineInputBorder(
                  borderRadius: BorderRadius.circular(8),
                  borderSide: const BorderSide(color: Color(0xff2a3437)),
                ),
                enabledBorder: OutlineInputBorder(
                  borderRadius: BorderRadius.circular(8),
                  borderSide: const BorderSide(color: Color(0xff2a3437)),
                ),
                focusedBorder: OutlineInputBorder(
                  borderRadius: BorderRadius.circular(8),
                  borderSide: const BorderSide(color: Color(0xff7fd1c7)),
                ),
                contentPadding: const EdgeInsets.symmetric(
                  horizontal: 12,
                  vertical: 10,
                ),
              ),
              onSubmitted: (value) => Navigator.of(context).pop(value),
            ),
          ],
        ),
      ),
      actionsPadding: const EdgeInsets.fromLTRB(16, 0, 16, 16),
      actions: [
        if (hasExisting)
          TextButton(
            onPressed: () => Navigator.of(context).pop(''),
            style: TextButton.styleFrom(
              foregroundColor: const Color(0xffe06c75),
            ),
            child: const Text('Clear'),
          ),
        TextButton(
          onPressed: () => Navigator.of(context).pop(null),
          style: TextButton.styleFrom(foregroundColor: const Color(0xff7f8b8d)),
          child: const Text('Cancel'),
        ),
        FilledButton(
          onPressed: () => Navigator.of(context).pop(_controller.text),
          style: FilledButton.styleFrom(
            backgroundColor: const Color(0xff7fd1c7),
            foregroundColor: const Color(0xff111517),
          ),
          child: const Text('Save'),
        ),
      ],
    );
  }
}

/// Rail badge text for an observed agent map: kind plus a short conversation
/// id, or `(recent)` when only the kind is known (restore falls back to the
/// agent's most-recent conversation).
String _agentBadgeText(Map<String, dynamic> agent) {
  // Display names match the TUI badge (`primary_binary` style), not the
  // raw serde kind strings, so both clients render one identity. Unknown
  // kinds render raw on the JSON path, and degrade to a null kind (shown
  // here as 'agent') on the FlatBuffers path, so a future agent stays
  // recognizable on both transports.
  final rawKind = agent['kind'] as String? ?? 'agent';
  final kind = rawKind == 'antigravity' ? 'agy' : rawKind;
  final id = agent['conversation_id'] as String?;
  if (id == null || id.isEmpty) return '$kind (recent)';
  // Rune-based truncation matches the TUI badge's 8 chars exactly, even
  // for non-ASCII ids (substring would count UTF-16 code units).
  final short = String.fromCharCodes(id.runes.take(8));
  return '$kind $short';
}

class SessionListTile extends StatefulWidget {
  const SessionListTile({
    super.key,
    required this.title,
    required this.subtitle,
    required this.statusColor,
    required this.icon,
    required this.onTap,
    this.customLabel,
    this.glanceTitle,
    this.branch,
    this.repoName,
    this.worktreeName,
    this.cwd,
    this.snippet,
    this.snippetDetail,
    this.agent,
    this.activityAt,
    this.pinned = false,
    this.onUnpin,
    this.indistinguishable = false,
    this.judgeEffective = false,
    this.judgeExplicit,
    this.onToggleJudge,
    this.onContextMenu,
    this.selected = false,
  });

  /// Leading line: the workstream (branch/worktree), not the repo — see
  /// [SessionVm.railTitle].
  final String title;

  /// Custom label assigned to this session by the user, if any.
  final String? customLabel;

  /// Repo-first name for the hover card, which describes the session rather
  /// than distinguishing it from its siblings. Falls back to [title].
  final String? glanceTitle;
  final String subtitle;
  final Color statusColor;
  final IconData icon;
  final VoidCallback onTap;
  // Git context for the glance row + hover popover; hidden when null.
  final String? branch;
  final String? repoName;
  final String? worktreeName;
  // Absolute current working directory, shown in place of the git line when the
  // session isn't inside a repo.
  final String? cwd;
  // Local-LLM one-line description of the session; hidden when null/empty.
  final String? snippet;
  // Local-LLM longer-form summary, shown in the hover popover.
  final String? snippetDetail;
  // Foreground AI coding agent observed by the daemon; hidden when null.
  final Map<String, dynamic>? agent;
  // When this session last produced a summary; renders as a compact relative
  // time. Null when unknown, which is the normal state until the session moves
  // (see [SessionVm.snippetUpdatedAt]).
  final DateTime? activityAt;
  // True when the user placed this row by hand, so it holds its slot instead of
  // flowing with activity. Marked because a row sitting still while its
  // neighbours move is otherwise unexplained.
  final bool pinned;
  // Releases this row's pin. Null for a local session, which has no daemon id
  // and so can never be pinned in the first place.
  final VoidCallback? onUnpin;
  // True when another row renders the same title and repo, so the snippet is
  // the only thing telling them apart and gets room to say it.
  final bool indistinguishable;
  final bool judgeEffective;
  final bool? judgeExplicit;
  final VoidCallback? onToggleJudge;
  final ValueChanged<Offset>? onContextMenu;
  final bool selected;

  @override
  State<SessionListTile> createState() => _SessionListTileState();
}

class _SessionListTileState extends State<SessionListTile> {
  OverlayEntry? _popoverEntry;
  final LayerLink _link = LayerLink();
  Offset _lastTapDownPosition = Offset.zero;

  Offset _contextMenuPosition() {
    if (_lastTapDownPosition != Offset.zero) {
      return _lastTapDownPosition;
    }
    final box = context.findRenderObject() as RenderBox?;
    if (box != null && box.hasSize) {
      return box.localToGlobal(box.size.center(Offset.zero));
    }
    return Offset.zero;
  }

  /// Context line beneath the title: the repo, plus the worktree when it says
  /// something the title has not already said.
  ///
  /// Null both when there is no git context *and* when every component was
  /// promoted into the title, so it cannot be used to tell those apart — see
  /// `inRepo` in [build], which keys the cwd fallback off `repoName` instead.
  /// Nothing is lost by omitting a component: the hover glance card states
  /// repo, branch, worktree and cwd in full.
  String? get _gitMeta {
    final hasCustom =
        widget.customLabel != null && widget.customLabel!.trim().isNotEmpty;
    final parts = <String>[
      if (widget.repoName != null && widget.repoName != widget.title)
        widget.repoName!,
      if (hasCustom &&
          widget.branch != null &&
          widget.branch != widget.title &&
          widget.branch != widget.repoName)
        widget.branch!,
      if (widget.worktreeName != null &&
          widget.worktreeName != widget.title &&
          !worktreeEchoesBranch(widget.worktreeName!, widget.branch))
        widget.worktreeName!,
    ];
    return parts.isEmpty ? null : parts.join('  ·  ');
  }

  void _showPopover() {
    if (_popoverEntry != null || !mounted) return;
    final overlay = Overlay.maybeOf(context);
    if (overlay == null) return;
    final entry = OverlayEntry(
      builder: (_) => Positioned(
        width: 320,
        child: CompositedTransformFollower(
          link: _link,
          showWhenUnlinked: false,
          targetAnchor: Alignment.topRight,
          followerAnchor: Alignment.topLeft,
          offset: const Offset(10, 0),
          child: IgnorePointer(
            child: _SessionGlanceCard(
              title: widget.glanceTitle ?? widget.title,
              customLabel: widget.customLabel,
              status: widget.subtitle,
              statusColor: widget.statusColor,
              repoName: widget.repoName,
              branch: widget.branch,
              worktreeName: widget.worktreeName,
              cwd: widget.cwd,
              snippet: widget.snippet,
              detail: widget.snippetDetail,
              agent: widget.agent,
            ),
          ),
        ),
      ),
    );
    // Assign after the insert succeeds: a throwing insert must not leave a
    // dead, never-mounted entry blocking future popovers.
    overlay.insert(entry);
    _popoverEntry = entry;
  }

  void _hidePopover() {
    final entry = _popoverEntry;
    _popoverEntry = null;
    if (entry != null) {
      entry.remove();
      entry.dispose();
    }
  }

  @override
  void didUpdateWidget(SessionListTile oldWidget) {
    super.didUpdateWidget(oldWidget);
    final entry = _popoverEntry;
    if (entry == null || !entry.mounted) return;
    // Unconditional: the card is small and only mounted while hovering, and
    // enumerating its fields here would silently go stale when it gains one.
    // Deferred past the build phase: didUpdateWidget runs mid-build, and the
    // overlay entry sits outside the building subtree.
    WidgetsBinding.instance.addPostFrameCallback((_) {
      if (mounted && identical(_popoverEntry, entry) && entry.mounted) {
        entry.markNeedsBuild();
      }
    });
  }

  @override
  void deactivate() {
    _hidePopover();
    super.deactivate();
  }

  @override
  void dispose() {
    _hidePopover();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    // The rail meta line is the repo, plus a worktree that says something the
    // title has not; it falls back to the working directory outside a repo.
    final gitMeta = _gitMeta;
    final cwd = widget.cwd;
    // An empty meta line is not the same as having no git context: a repo
    // session whose components were all promoted into the title has nothing
    // left to say here. Keying the folder icon and the absolute-cwd fallback
    // off `repoName` keeps them signalling "not in a repo" only when true.
    final inRepo = widget.repoName != null;
    final hasCwdFallback = !inRepo && cwd != null && cwd.isNotEmpty;
    final metaIcon = inRepo
        ? Icons.account_tree_outlined
        : Icons.folder_outlined;
    return CompositedTransformTarget(
      link: _link,
      child: MouseRegion(
        onEnter: (_) => _showPopover(),
        onExit: (_) => _hidePopover(),
        child: Semantics(
          button: true,
          selected: widget.selected,
          // The full repo-first name: the visible title is a bare branch, and
          // a screen reader has no meta line beside it to supply the repo.
          label: widget.glanceTitle ?? widget.title,
          child: InkWell(
            canRequestFocus: false,
            onTap: widget.onTap,
            onTapDown: widget.onContextMenu != null
                ? (details) => _lastTapDownPosition = details.globalPosition
                : null,
            onSecondaryTapDown: widget.onContextMenu != null
                ? (details) => widget.onContextMenu!(details.globalPosition)
                : null,
            onLongPress: widget.onContextMenu != null
                ? () => widget.onContextMenu!(_contextMenuPosition())
                : null,
            borderRadius: BorderRadius.circular(8),
            child: Container(
              margin: const EdgeInsets.only(bottom: 8),
              padding: const EdgeInsets.all(12),
              decoration: BoxDecoration(
                color: widget.selected
                    ? const Color(0xff233033)
                    : Colors.transparent,
                borderRadius: BorderRadius.circular(8),
                border: Border.all(
                  color: widget.selected
                      ? const Color(0xff3b5356)
                      : Colors.transparent,
                ),
              ),
              child: Row(
                children: [
                  Icon(widget.icon, size: 20, color: const Color(0xffcdd7d6)),
                  const SizedBox(width: 10),
                  Expanded(
                    child: Column(
                      crossAxisAlignment: CrossAxisAlignment.start,
                      children: [
                        Row(
                          children: [
                            Expanded(
                              child: Text(
                                widget.title,
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                                style: const TextStyle(
                                  fontWeight: FontWeight.w700,
                                ),
                              ),
                            ),
                            if (widget.pinned && widget.onUnpin != null)
                              _UnpinButton(
                                onUnpin: widget.onUnpin!,
                                what: widget.title,
                              ),
                            if (widget.onToggleJudge != null)
                              _JudgeToggleButton(
                                effective: widget.judgeEffective,
                                explicit: widget.judgeExplicit,
                                onToggle: widget.onToggleJudge!,
                              ),
                          ],
                        ),
                        if (gitMeta != null || hasCwdFallback) ...[
                          const SizedBox(height: 3),
                          Row(
                            children: [
                              Icon(
                                metaIcon,
                                size: 12,
                                color: const Color(0xff7f8b8d),
                              ),
                              const SizedBox(width: 5),
                              Expanded(
                                child: _MetaLineText(
                                  // Git meta is already compact (leaf names);
                                  // the cwd fallback shows the absolute path,
                                  // collapsing to ~/… or scrolling when long.
                                  full: gitMeta ?? cwd!,
                                  abbreviated: gitMeta == null
                                      ? _homeAbbreviatedPath(cwd!)
                                      : null,
                                  // Marquee only the selected row, to keep the
                                  // rail quiet (per design).
                                  animate: widget.selected,
                                  style: const TextStyle(
                                    color: Color(0xff8b9799),
                                    fontSize: 11,
                                  ),
                                ),
                              ),
                            ],
                          ),
                        ],
                        // Foreground agent badge: kind plus a short
                        // conversation id, identifying which agent (and
                        // conversation) the session will resume into.
                        if (widget.agent != null) ...[
                          const SizedBox(height: 3),
                          Row(
                            children: [
                              const Icon(
                                Icons.smart_toy_outlined,
                                size: 12,
                                color: Color(0xff7fd1c7),
                              ),
                              const SizedBox(width: 5),
                              Expanded(
                                child: Text(
                                  _agentBadgeText(widget.agent!),
                                  maxLines: 1,
                                  overflow: TextOverflow.ellipsis,
                                  style: const TextStyle(
                                    color: Color(0xff8b9799),
                                    fontSize: 11,
                                  ),
                                ),
                              ),
                            ],
                          ),
                        ],
                        // Outranks the status line: for two sessions on one
                        // branch this is the only field that differs, where
                        // every row shares a status.
                        if (widget.snippet != null &&
                            widget.snippet!.isNotEmpty) ...[
                          const SizedBox(height: 3),
                          Text(
                            widget.snippet!,
                            // Indistinguishable rows get a second line rather
                            // than ellipsising the one thing that would have
                            // told them apart.
                            maxLines: widget.indistinguishable ? 2 : 1,
                            overflow: TextOverflow.ellipsis,
                            style: const TextStyle(
                              color: Color(0xffc4cecd),
                              fontSize: 12,
                              fontStyle: FontStyle.italic,
                            ),
                          ),
                        ],
                        const SizedBox(height: 3),
                        Row(
                          children: [
                            Container(
                              width: 8,
                              height: 8,
                              decoration: BoxDecoration(
                                color: widget.statusColor,
                                shape: BoxShape.circle,
                              ),
                            ),
                            const SizedBox(width: 6),
                            Expanded(
                              child: Text(
                                widget.subtitle,
                                maxLines: 1,
                                overflow: TextOverflow.ellipsis,
                                style: const TextStyle(
                                  color: Color(0xff9aa6a8),
                                ),
                              ),
                            ),
                            if (widget.activityAt != null) ...[
                              const SizedBox(width: 6),
                              _RelativeActivityText(at: widget.activityAt!),
                            ],
                          ],
                        ),
                      ],
                    ),
                  ),
                ],
              ),
            ),
          ),
        ),
      ),
    );
  }
}

/// Rich hover popover for a session row: full git context + the longer-form
/// LLM detail summary (falls back to the one-liner, then a placeholder).
class _SessionGlanceCard extends StatelessWidget {
  const _SessionGlanceCard({
    required this.title,
    required this.status,
    required this.statusColor,
    required this.repoName,
    required this.branch,
    required this.worktreeName,
    required this.cwd,
    required this.snippet,
    required this.detail,
    required this.agent,
    this.customLabel,
  });

  final String title;
  final String? customLabel;
  final String status;
  final Color statusColor;
  final String? repoName;
  final String? branch;
  final String? worktreeName;
  final String? cwd;
  final String? snippet;
  final String? detail;
  final Map<String, dynamic>? agent;

  @override
  Widget build(BuildContext context) {
    final summary = (detail != null && detail!.isNotEmpty)
        ? detail!
        : (snippet != null && snippet!.isNotEmpty
              ? snippet!
              : 'No summary yet.');
    final custom = customLabel?.trim();
    final hasCustomLabel = custom != null && custom.isNotEmpty;
    final hasBranch = branch != null && branch!.isNotEmpty;
    final hasWorktree = worktreeName != null && worktreeName != branch;
    final hasCwd = cwd != null && cwd!.isNotEmpty;
    final transcriptPath = agent?['transcript_path'] as String?;
    final hasTranscript = transcriptPath != null && transcriptPath.isNotEmpty;
    final showCustomLabelRow = hasCustomLabel && title != custom;
    final hasDetails =
        showCustomLabelRow ||
        repoName != null ||
        hasBranch ||
        hasWorktree ||
        hasCwd ||
        agent != null;
    return Material(
      color: Colors.transparent,
      child: Container(
        padding: const EdgeInsets.all(14),
        decoration: BoxDecoration(
          color: const Color(0xff1b2327),
          borderRadius: BorderRadius.circular(10),
          border: Border.all(color: const Color(0xff334044)),
          boxShadow: const [
            BoxShadow(
              color: Color(0x66000000),
              blurRadius: 16,
              offset: Offset(0, 6),
            ),
          ],
        ),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          mainAxisSize: MainAxisSize.min,
          children: [
            Row(
              children: [
                Container(
                  width: 8,
                  height: 8,
                  decoration: BoxDecoration(
                    color: statusColor,
                    shape: BoxShape.circle,
                  ),
                ),
                const SizedBox(width: 7),
                Expanded(
                  child: Text(
                    title,
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: const TextStyle(
                      fontWeight: FontWeight.w700,
                      fontSize: 13,
                    ),
                  ),
                ),
                Text(
                  status,
                  style: const TextStyle(
                    color: Color(0xff9aa6a8),
                    fontSize: 11,
                  ),
                ),
              ],
            ),
            const SizedBox(height: 10),
            if (showCustomLabelRow)
              _GlanceRow(icon: Icons.label_outline, label: custom),
            if (repoName != null)
              _GlanceRow(icon: Icons.folder_outlined, label: repoName!),
            if (hasBranch)
              _GlanceRow(icon: Icons.account_tree_outlined, label: branch!),
            if (hasWorktree)
              _GlanceRow(icon: Icons.alt_route, label: worktreeName!),
            // The full working directory, wrapping across lines so the whole
            // path is readable here even when the rail line had to truncate it.
            if (hasCwd)
              _GlanceRow(
                icon: Icons.subdirectory_arrow_right,
                label: cwd!,
                wrap: true,
              ),
            // The observed foreground agent and, when known, its transcript.
            if (agent != null)
              _GlanceRow(
                icon: Icons.smart_toy_outlined,
                label: _agentBadgeText(agent!),
              ),
            if (hasTranscript)
              _GlanceRow(
                icon: Icons.description_outlined,
                label: transcriptPath,
                wrap: true,
              ),
            if (hasDetails)
              const Padding(
                padding: EdgeInsets.symmetric(vertical: 8),
                child: Divider(height: 1, color: Color(0xff2b363a)),
              ),
            Text(
              summary,
              style: const TextStyle(
                color: Color(0xffc4cecd),
                fontSize: 12,
                height: 1.35,
              ),
            ),
          ],
        ),
      ),
    );
  }
}

class _GlanceRow extends StatelessWidget {
  const _GlanceRow({
    required this.icon,
    required this.label,
    this.wrap = false,
  });

  final IconData icon;
  final String label;
  // When true the label wraps across lines instead of truncating — used for the
  // full working-directory path so it stays fully readable in the popover.
  final bool wrap;

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.only(bottom: 4),
      child: Row(
        crossAxisAlignment: wrap
            ? CrossAxisAlignment.start
            : CrossAxisAlignment.center,
        children: [
          Icon(icon, size: 13, color: const Color(0xff7f8b8d)),
          const SizedBox(width: 7),
          Expanded(
            child: Text(
              label,
              maxLines: wrap ? null : 1,
              overflow: wrap ? TextOverflow.clip : TextOverflow.ellipsis,
              style: const TextStyle(color: Color(0xffb4bfc0), fontSize: 12),
            ),
          ),
        ],
      ),
    );
  }
}

/// Lowercases [value] and reduces every run of non-alphanumerics to a single
/// `-`, so `feat/rail-row` and `feat-rail-row` compare equal.
String _slugify(String value) => value
    .toLowerCase()
    .replaceAll(RegExp(r'[^a-z0-9]+'), '-')
    .replaceAll(RegExp(r'^-+|-+$'), '');

/// True when [worktree] only restates [branch], under either common naming
/// convention: the whole branch flattened (`feat/rail-row` → `feat-rail-row`),
/// or just its last segment, which is what this project's own
/// `git worktree add worktrees/<name> -b <type>/<name>` recipe produces
/// (`feat/rail-row` → `rail-row`).
///
/// The rail leads with the branch, so an echoing worktree name would spend the
/// tile's second line repeating the first. The hover glance card still shows
/// both, unabbreviated, for the cases where the distinction matters.
@visibleForTesting
bool worktreeEchoesBranch(String worktree, String? branch) {
  if (branch == null) return false;
  final full = _slugify(branch);
  if (full.isEmpty) return false;
  final slug = _slugify(worktree);
  if (slug == full) return true;
  final lastSegment = branch.split('/').last;
  final tail = _slugify(lastSegment);
  return tail.isNotEmpty && slug == tail;
}

/// Indices of rail rows whose title *and* repo both match another row's, so
/// their leading lines are identical and cannot tell them apart.
///
/// This is the two-agents-on-one-branch case. The snippet is then the only
/// differentiator that exists, so the tile gives it a second line rather than
/// ellipsising the one thing that would have distinguished the rows.
///
/// Keyed on the rendered title and the repo rather than on the underlying git
/// fields, since the defect is "these rows read the same". It deliberately
/// ignores the meta line: two rows can share a title and repo yet differ there,
/// which costs a needless second snippet line and nothing else.
/// Separator for the grouping key in [indistinguishableRailRows].
///
/// `\u0000` because it cannot occur in a title or a repo name, so no pair of
/// rows can collide by containing the separator themselves — `a|b` + `c` and
/// `a` + `b|c` would otherwise group together. Written as an escape rather than
/// the literal control character, which is invisible in an editor and can make
/// tooling treat the file as binary.
const String _railGroupSeparator = '\u0000';

@visibleForTesting
Set<int> indistinguishableRailRows(List<SessionVm> sessions, [DateTime? now]) {
  // One clock for the whole pass, and the same one the tiles render against, so
  // the grouping key can never sample the inferred-worktree TTL at a different
  // instant than the rendered [SessionVm.railTitleAt] title it is grouping on.
  final at = now ?? DateTime.now();
  final groups = <String, List<int>>{};
  for (var i = 0; i < sessions.length; i++) {
    final key =
        '${sessions[i].railTitleAt(at)}$_railGroupSeparator${sessions[i].repoName ?? ''}';
    groups.putIfAbsent(key, () => <int>[]).add(i);
  }
  return {
    for (final group in groups.values)
      if (group.length > 1) ...group,
  };
}

/// Compact "how long since this session last did something" label, e.g. `now`,
/// `4m`, `2h`, `3d`.
///
/// Null when [at] is null; see [SessionVm.snippetUpdatedAt] for why a row may
/// legitimately have no stamp.
@visibleForTesting
String? formatRelativeActivity(DateTime? at, DateTime now) {
  if (at == null) return null;
  final elapsed = now.difference(at);
  // A stamp in the future is clock skew between stamping and rendering, not
  // time travel; `inSeconds` going negative lands here and reads as "now".
  if (elapsed.inSeconds < 60) return 'now';
  if (elapsed.inMinutes < 60) return '${elapsed.inMinutes}m';
  if (elapsed.inHours < 24) return '${elapsed.inHours}h';
  return '${elapsed.inDays}d';
}

@visibleForTesting
bool debugHasSessionSubscription(State<TriageHome> state, String sessionId) =>
    (state as _TriageHomeState)._subscriptionIds.containsValue(sessionId);

@visibleForTesting
int debugPendingEventCount(State<TriageHome> state, String sessionId) =>
    (state as _TriageHomeState)._pendingEvents[sessionId]?.length ?? 0;

/// A rail row's identity: the daemon's session id, or a local-only fallback for
/// a scratch session that has none.
///
/// The rail spells this out in three places (the reorder handler, the layout's
/// row list, and the tile's `ValueKey`) and they must agree exactly: the layout
/// maps a drop index back to a row by this key, and a `ValueKey` that disagreed
/// with the list it was built from would reorder the wrong row.
String _rowKeyFor(SessionVm session) =>
    session.remoteSessionId ?? 'local:${session.title}';

/// Collapses a leading local-home prefix to `~` — e.g. `/Users/me/dev` →
/// `~/dev`. Returns null when [path] is not under the local home (e.g. a path
/// from a remote daemon), so callers fall back to showing it in full.
String? _homeAbbreviatedPath(String path) {
  final normalized = trimTrailingSlash(localHomeDir());
  if (normalized == null) return null;
  if (path == normalized) return '~';
  if (path.startsWith('$normalized/') || path.startsWith('$normalized\\')) {
    return '~${path.substring(normalized.length)}';
  }
  return null;
}

/// A relative activity stamp ("4m") that ages in place.
///
/// Owns its ticker instead of having the page drive one: a `setState` on the
/// host rebuilds the workspace and its terminal panes, and re-running that
/// layout on a timer just to age a label is a bad trade. Only this text
/// rebuilds.
class _RelativeActivityText extends StatefulWidget {
  const _RelativeActivityText({required this.at});

  final DateTime at;

  @override
  State<_RelativeActivityText> createState() => _RelativeActivityTextState();
}

class _RelativeActivityTextState extends State<_RelativeActivityText> {
  // Half the label's finest step (a minute), so the visible value is never more
  // than ~30s stale without waking the widget more than twice a minute.
  static const Duration _tickInterval = Duration(seconds: 30);

  Timer? _timer;

  @override
  void initState() {
    super.initState();
    if (!runningUnderFlutterTest()) {
      _timer = Timer.periodic(_tickInterval, (_) {
        if (mounted) setState(() {});
      });
    }
  }

  @override
  void dispose() {
    _timer?.cancel();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    // Non-null: `at` is non-nullable, and the formatter returns null only for a
    // null stamp.
    final label = formatRelativeActivity(widget.at, DateTime.now())!;
    return Text(
      label,
      maxLines: 1,
      style: const TextStyle(color: Color(0xff7f8b8d), fontSize: 11),
    );
  }
}

/// Renders a single-line meta string that adapts to the available width: shows
/// [full] when it fits; else [abbreviated] (e.g. a `~/…` path) when that fits;
/// else scrolls it as a marquee when [animate] is set, or truncates with an
/// ellipsis. The marquee is reserved for the selected row so the rail stays
/// quiet.
class _MetaLineText extends StatelessWidget {
  const _MetaLineText({
    required this.full,
    required this.abbreviated,
    required this.animate,
    required this.style,
  });

  final String full;
  final String? abbreviated;
  final bool animate;
  final TextStyle style;

  bool _fits(String text, double maxWidth) {
    final painter = TextPainter(
      text: TextSpan(text: text, style: style),
      maxLines: 1,
      textDirection: TextDirection.ltr,
    )..layout();
    return painter.width <= maxWidth;
  }

  @override
  Widget build(BuildContext context) {
    return LayoutBuilder(
      builder: (context, constraints) {
        final maxWidth = constraints.maxWidth;
        if (maxWidth.isFinite && _fits(full, maxWidth)) {
          return Text(full, style: style, maxLines: 1, softWrap: false);
        }
        final abbr = abbreviated;
        if (abbr != null && maxWidth.isFinite && _fits(abbr, maxWidth)) {
          return Text(abbr, style: style, maxLines: 1, softWrap: false);
        }
        if (animate && marqueeAnimationsEnabled()) {
          return _MarqueeText(text: full, style: style);
        }
        // Static fallback: prefer the abbreviated form so the most meaningful
        // tail still shows before the ellipsis.
        return Text(
          abbr ?? full,
          style: style,
          maxLines: 1,
          softWrap: false,
          overflow: TextOverflow.ellipsis,
        );
      },
    );
  }
}

/// Horizontally scrolls [text] back and forth so an over-long single line stays
/// fully readable. One there-and-back cycle takes [cyclePeriod] with a brief
/// pause at each end. Renders as static text when the content already fits.
class _MarqueeText extends StatefulWidget {
  const _MarqueeText({required this.text, required this.style});

  final String text;
  final TextStyle style;

  /// One full there-and-back scroll cycle takes roughly this long.
  static const Duration cyclePeriod = Duration(seconds: 15);

  @override
  State<_MarqueeText> createState() => _MarqueeTextState();
}

class _MarqueeTextState extends State<_MarqueeText>
    with SingleTickerProviderStateMixin {
  final ScrollController _scroll = ScrollController();
  late final AnimationController _controller = AnimationController(
    vsync: this,
    // Half a cycle per direction; repeat(reverse:) gives the full there-and-back.
    duration: _MarqueeText.cyclePeriod ~/ 2,
  );

  @override
  void initState() {
    super.initState();
    _controller.addListener(_onTick);
    WidgetsBinding.instance.addPostFrameCallback((_) => _start());
  }

  @override
  void didUpdateWidget(_MarqueeText oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.text != widget.text) {
      WidgetsBinding.instance.addPostFrameCallback((_) => _start());
    }
  }

  void _start() {
    if (!mounted || !_scroll.hasClients) return;
    if (_scroll.position.maxScrollExtent <= 0) {
      _controller
        ..stop()
        ..value = 0;
      return;
    }
    if (!_controller.isAnimating) {
      _controller.repeat(reverse: true);
    }
  }

  void _onTick() {
    if (!_scroll.hasClients) return;
    final max = _scroll.position.maxScrollExtent;
    if (max <= 0) return;
    _scroll.jumpTo(max * _holdEased(_controller.value));
  }

  /// Eases 0→1 with a hold at each end so the scroll pauses before reversing.
  double _holdEased(double v) {
    const hold = 0.12;
    if (v <= hold) return 0;
    if (v >= 1 - hold) return 1;
    return Curves.easeInOut.transform((v - hold) / (1 - 2 * hold));
  }

  @override
  void dispose() {
    _controller.dispose();
    _scroll.dispose();
    super.dispose();
  }

  @override
  Widget build(BuildContext context) {
    return SingleChildScrollView(
      controller: _scroll,
      scrollDirection: Axis.horizontal,
      physics: const NeverScrollableScrollPhysics(),
      child: Text(
        widget.text,
        style: widget.style,
        maxLines: 1,
        softWrap: false,
      ),
    );
  }
}

class SessionWorkspace extends StatelessWidget {
  const SessionWorkspace({
    super.key,
    required this.session,
    required this.connected,
    this.interactionEnabled = true,
    this.onCloseSession,
    this.onRestartSession,
    this.onViewFit,
    this.onNearTop,
    this.onFetchScrollbackRows,
    this.onOpenRail,
    this.onRefit,
    this.onToggleJudge,
    this.isObscured = false,
    this.softKeyboardEnabled = true,
    this.onToggleSoftKeyboard,
  });

  final SessionVm session;
  final bool connected;
  final bool interactionEnabled;
  final VoidCallback? onCloseSession;
  final VoidCallback? onRestartSession;
  final void Function(int cols, int rows)? onViewFit;
  // Invoked when the viewport scrolls near virtual row 0. Returns whether
  // top scrollback pages are still being fetched (`false` once row 0 is loaded).
  final bool Function()? onNearTop;
  // Invoked by RenderTerminalGrid to demand-page missing virtual scrollback rows.
  final void Function(int firstVirtualRow, int lastVirtualRow)?
  onFetchScrollbackRows;
  // Mobile only: opens the session rail overlay from the workspace header.
  final VoidCallback? onOpenRail;
  // Re-asserts this device's terminal size on the shared PTY.
  final VoidCallback? onRefit;
  final VoidCallback? onToggleJudge;
  // True when an overlay (such as the mobile session rail) covers the
  // workspace so gestures on the overlay cannot leak into the terminal.
  final bool isObscured;
  // Mobile soft-keyboard kill switch: the state drives the terminal pane,
  // the toggle lives in the workspace header.
  final bool softKeyboardEnabled;
  final VoidCallback? onToggleSoftKeyboard;

  @override
  Widget build(BuildContext context) {
    final isSessionExited = session.isExited || session.status == 'exited';
    final hasRestartError = !session.restarting && session.restartError != null;
    return Column(
      children: [
        WorkspaceHeader(
          session: session,
          connected: connected,
          onClose: onCloseSession,
          onOpenRail: onOpenRail,
          onRefit: onRefit,
          onToggleJudge: onToggleJudge,
          softKeyboardEnabled: softKeyboardEnabled,
          onToggleSoftKeyboard: onToggleSoftKeyboard,
        ),
        if (session.unsupportedSyncDaemon)
          Container(
            width: double.infinity,
            padding: const EdgeInsets.symmetric(horizontal: 18, vertical: 10),
            decoration: const BoxDecoration(
              color: Color(0xff2c1719),
              border: Border(bottom: BorderSide(color: Color(0xff6b2c32))),
            ),
            child: const Row(
              children: [
                Icon(
                  Icons.warning_amber_rounded,
                  size: 16,
                  color: Color(0xffff8a80),
                ),
                SizedBox(width: 10),
                Expanded(
                  child: Text(
                    'Daemon upgrade required for terminal cell sync',
                    style: TextStyle(
                      color: Color(0xffffb4ab),
                      fontSize: 12,
                      fontWeight: FontWeight.w500,
                    ),
                  ),
                ),
              ],
            ),
          ),
        if (isSessionExited)
          Container(
            key: const ValueKey<String>('exited-session-banner'),
            padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
            decoration: const BoxDecoration(
              color: Color(0xff1e242b),
              border: Border(bottom: BorderSide(color: Color(0xff2c343d))),
            ),
            child: Row(
              children: [
                Icon(
                  hasRestartError
                      ? Icons.error_outline
                      : Icons.stop_circle_outlined,
                  size: 16,
                  color: hasRestartError
                      ? const Color(0xffffb4a9)
                      : const Color(0xff9aa5a7),
                ),
                const SizedBox(width: 8),
                Expanded(
                  child: Text(
                    session.restarting
                        ? 'Restarting session...'
                        : (session.restartError ?? 'Session exited'),
                    maxLines: 1,
                    overflow: TextOverflow.ellipsis,
                    style: TextStyle(
                      color: hasRestartError
                          ? const Color(0xffffb4a9)
                          : const Color(0xffd0d7de),
                      fontSize: 12,
                      fontWeight: FontWeight.w500,
                    ),
                  ),
                ),
                if (connected && session.isRemote && onRestartSession != null)
                  TextButton(
                    onPressed: session.restarting ? null : onRestartSession,
                    child: const Text('Restart'),
                  ),
                if (onCloseSession != null)
                  TextButton(
                    onPressed: session.restarting ? null : onCloseSession,
                    child: const Text('Close'),
                  ),
              ],
            ),
          ),
        Expanded(
          child: TerminalPane(
            terminalId: session.title,
            controller: session.terminalController,
            terminal: session.terminal,
            fallbackRows: session.rows,
            onTerminalResizeBind: (callback) {
              session.onTerminalResize = callback;
            },
            onViewFit: (cols, rows) {
              session.noteViewFit(cols, rows);
              onViewFit?.call(cols, rows);
            },
            onNearTop: onNearTop,
            onFetchScrollbackRows: onFetchScrollbackRows,
            focusCursorRevision: session.focusCursorRevision,
            bracketedPasteEnabled: session.bracketedPasteEnabled,
            pendingApproval: session.pendingApproval,
            pendingApprovalReason: session.pendingApprovalReason,
            isExited: isSessionExited,
            isLoading: session.status == 'loading' || !session.loaded,
            isObscured: isObscured,
            interactionEnabled: interactionEnabled,
            softKeyboardEnabled: softKeyboardEnabled,
          ),
        ),
      ],
    );
  }
}

class WorkspaceHeader extends StatelessWidget {
  const WorkspaceHeader({
    super.key,
    required this.session,
    required this.connected,
    this.onClose,
    this.onOpenRail,
    this.onRefit,
    this.onToggleJudge,
    this.softKeyboardEnabled = true,
    this.onToggleSoftKeyboard,
  });

  final SessionVm session;
  // Live socket state: the status dot reads disconnected on a dead socket
  // no matter what the sticky session string says.
  final bool connected;
  final VoidCallback? onClose;
  // Mobile only: opens the session rail overlay. Null on desktop, where the
  // rail is always visible beside the workspace.
  final VoidCallback? onOpenRail;
  // Re-asserts this device's terminal size on the shared PTY, so switching back
  // to this device reclaims the size from whichever device resized it last.
  final VoidCallback? onRefit;
  final VoidCallback? onToggleJudge;
  // Soft-keyboard kill switch. Null hides the header key (desktop, where no
  // soft keyboard can raise).
  final bool softKeyboardEnabled;
  final VoidCallback? onToggleSoftKeyboard;

  @override
  Widget build(BuildContext context) {
    // Header subtitle: the branch when in a repo, else the working directory
    // (home-abbreviated), so a non-repo session still shows where it is.
    // When a custom label is active, show repo and branch so full git context
    // remains visible under the custom title.
    final cwd = session.cwd;
    final branch = session.branch;
    final inRepo = session.repoName != null;
    final hasBranch = branch != null && branch.trim().isNotEmpty;
    final fallbackCwd = (cwd != null && cwd.isNotEmpty)
        ? (_homeAbbreviatedPath(cwd) ?? cwd)
        : '';
    final String headerMeta;
    if (session.trimmedCustomLabel != null) {
      if (inRepo && hasBranch) {
        headerMeta = '${session.repoName!}  ·  $branch';
      } else if (inRepo) {
        headerMeta = session.repoName!;
      } else {
        headerMeta = fallbackCwd;
      }
    } else {
      headerMeta = hasBranch ? branch : fallbackCwd;
    }
    return LayoutBuilder(
      builder: (context, constraints) {
        final isNarrow = constraints.maxWidth < 600;
        final display = session.displayStatus(connected: connected);
        return Container(
          height: 68,
          padding: EdgeInsets.symmetric(horizontal: isNarrow ? 12 : 22),
          decoration: const BoxDecoration(
            color: Color(0xff151a1d),
            border: Border(bottom: BorderSide(color: Color(0xff263033))),
          ),
          child: Row(
            children: [
              if (onOpenRail != null) ...[
                IconButton(
                  icon: const Icon(Icons.menu, color: Color(0xffcdd7d6)),
                  tooltip: 'Sessions',
                  visualDensity: isNarrow ? VisualDensity.compact : null,
                  padding: isNarrow ? const EdgeInsets.all(4) : null,
                  constraints: isNarrow
                      ? const BoxConstraints(minWidth: 32, minHeight: 32)
                      : null,
                  onPressed: onOpenRail,
                ),
                SizedBox(width: isNarrow ? 2 : 4),
              ],
              Icon(
                session.icon,
                size: isNarrow ? 20 : 24,
                color: const Color(0xff7fd1c7),
              ),
              SizedBox(width: isNarrow ? 8 : 12),
              Expanded(
                child: Column(
                  mainAxisAlignment: MainAxisAlignment.center,
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    Text(
                      session.displayTitle,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: isNarrow ? 15 : 18,
                        fontWeight: FontWeight.w700,
                      ),
                    ),
                    const SizedBox(height: 2),
                    Text(
                      headerMeta,
                      maxLines: 1,
                      overflow: TextOverflow.ellipsis,
                      style: TextStyle(
                        fontSize: isNarrow ? 11 : 14,
                        color: const Color(0xff9aa6a8),
                      ),
                    ),
                  ],
                ),
              ),
              if (onToggleJudge != null) ...[
                IconButton(
                  icon: session.judgePolicyEffective
                      ? Icon(
                          Icons.auto_awesome,
                          size: isNarrow ? 18 : 20,
                          color: const Color(0xff7fd1c7),
                        )
                      : Icon(
                          Icons.person_outline,
                          size: isNarrow ? 18 : 20,
                          color: const Color(0xffffc857),
                        ),
                  tooltip: session.judgePolicyEffective
                      ? (session.judgePolicyExplicit == true
                            ? 'Auto-Approval: ON (click to disable)'
                            : 'Auto-Approval: Default ON (click to disable)')
                      : (session.judgePolicyExplicit == false
                            ? 'Auto-Approval: OFF (click to enable)'
                            : 'Auto-Approval: Default OFF (click to enable)'),
                  visualDensity: isNarrow ? VisualDensity.compact : null,
                  padding: isNarrow ? const EdgeInsets.all(4) : null,
                  constraints: isNarrow
                      ? const BoxConstraints(minWidth: 32, minHeight: 32)
                      : null,
                  onPressed: onToggleJudge,
                ),
                SizedBox(width: isNarrow ? 2 : 4),
              ],
              Tooltip(
                message: display.text,
                child: Icon(
                  Icons.circle,
                  size: isNarrow ? 10 : 12,
                  color: display.color,
                ),
              ),
              if (!isNarrow) ...[
                const SizedBox(width: 8),
                Text(
                  display.text,
                  style: const TextStyle(color: Color(0xffcdd7d6)),
                ),
              ],
              SizedBox(width: isNarrow ? 4 : 8),
              if (onRefit != null) ...[
                IconButton(
                  icon: Icon(
                    Icons.fit_screen,
                    size: isNarrow ? 18 : 24,
                    color: const Color(0xffcdd7d6),
                  ),
                  tooltip: 'Refit terminal to this device',
                  visualDensity: isNarrow ? VisualDensity.compact : null,
                  padding: isNarrow ? const EdgeInsets.all(4) : null,
                  constraints: isNarrow
                      ? const BoxConstraints(minWidth: 32, minHeight: 32)
                      : null,
                  onPressed: onRefit,
                ),
                SizedBox(width: isNarrow ? 4 : 8),
              ],
              if (onToggleSoftKeyboard != null) ...[
                IconButton(
                  icon: Icon(
                    softKeyboardEnabled ? Icons.keyboard : Icons.keyboard_hide,
                    size: isNarrow ? 18 : 24,
                    color: softKeyboardEnabled
                        ? const Color(0xffcdd7d6)
                        : const Color(0xffffc857),
                  ),
                  tooltip: softKeyboardEnabled
                      ? 'Soft keyboard: ON (tap to suppress)'
                      : 'Soft keyboard: suppressed (tap to enable)',
                  visualDensity: isNarrow ? VisualDensity.compact : null,
                  padding: isNarrow ? const EdgeInsets.all(4) : null,
                  constraints: isNarrow
                      ? const BoxConstraints(minWidth: 32, minHeight: 32)
                      : null,
                  onPressed: onToggleSoftKeyboard,
                ),
                SizedBox(width: isNarrow ? 4 : 8),
              ],
              if (onClose != null)
                IconButton(
                  icon: Icon(
                    Icons.close,
                    size: isNarrow ? 18 : 24,
                    color: const Color(0xffcdd7d6),
                  ),
                  tooltip: 'Close session',
                  visualDensity: isNarrow ? VisualDensity.compact : null,
                  padding: isNarrow ? const EdgeInsets.all(4) : null,
                  constraints: isNarrow
                      ? const BoxConstraints(minWidth: 32, minHeight: 32)
                      : null,
                  onPressed: onClose,
                )
              else
                Icon(
                  Icons.more_horiz,
                  size: isNarrow ? 18 : 24,
                  color: const Color(0xffcdd7d6),
                ),
            ],
          ),
        );
      },
    );
  }
}

class _PairingView extends StatefulWidget {
  const _PairingView({
    required this.deviceCode,
    required this.expiresAt,
    required this.isChallengeLoading,
    required this.challengeError,
    required this.tailscaleAvailable,
    required this.onRefreshChallenge,
    required this.onTailscaleRetry,
    required this.onPair,
    required this.onCancel,
  });

  final String? deviceCode;
  final DateTime? expiresAt;
  final bool isChallengeLoading;
  final String? challengeError;
  final bool tailscaleAvailable;
  final Future<void> Function() onRefreshChallenge;
  final Future<void> Function() onTailscaleRetry;
  final Future<void> Function(String pin) onPair;
  final VoidCallback onCancel;

  @override
  State<_PairingView> createState() => _PairingViewState();
}

class _PairingViewState extends State<_PairingView> {
  final TextEditingController _pinController = TextEditingController();
  bool _isLoading = false;
  String? _errorMessage;

  @override
  void dispose() {
    _pinController.dispose();
    super.dispose();
  }

  Future<void> _submit() async {
    final pin = _pinController.text
        .replaceAll(RegExp(r'\s+'), '')
        .toUpperCase()
        .replaceAll(RegExp(r'[IL]'), '1')
        .replaceAll('O', '0');
    final validChars = RegExp(r'^[0-9A-HJ-KM-NP-TV-Z]{8}$');
    if (!validChars.hasMatch(pin)) {
      setState(() {
        _errorMessage =
            'PIN must be 8 characters (letters and digits, excluding U)';
      });
      return;
    }

    setState(() {
      _isLoading = true;
      _errorMessage = null;
    });

    try {
      await widget.onPair(pin);
    } catch (e) {
      setState(() {
        _isLoading = false;
        _errorMessage = e.toString().replaceFirst('Exception: ', '');
      });
    }
  }

  String _expiryLabel(DateTime? expiresAt) {
    if (expiresAt == null) return '';
    final hour = expiresAt.hour.toString().padLeft(2, '0');
    final minute = expiresAt.minute.toString().padLeft(2, '0');
    return 'Expires at $hour:$minute';
  }

  String _cliCommand(String? deviceCode) {
    if (deviceCode == null || deviceCode.trim().isEmpty) {
      return 'triage pair';
    }
    return 'triage pair $deviceCode';
  }

  void _copyText(String label, String value) {
    unawaited(
      Clipboard.setData(ClipboardData(text: value)).catchError((Object _) {}),
    );
    if (!mounted) return;
    final messenger = ScaffoldMessenger.of(context);
    messenger.hideCurrentSnackBar();
    messenger.showSnackBar(
      SnackBar(
        content: Text('$label copied'),
        duration: const Duration(milliseconds: 1400),
      ),
    );
  }

  /// Tailscale-identity pairing: attempted automatically, so this is a status
  /// view — a spinner while the daemon verifies this device's tailnet user,
  /// an error with a retry button when it refuses. No code or PIN exists on
  /// this path: the daemon disables device codes when configured for it.
  Widget _buildTailscale(BuildContext context) {
    final error = widget.challengeError;
    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        const Row(
          children: [
            Icon(Icons.security, color: Color(0xff7fd1c7), size: 28),
            SizedBox(width: 12),
            Text(
              'Pair with Tailscale',
              style: TextStyle(
                fontSize: 20,
                fontWeight: FontWeight.w700,
                color: Colors.white,
              ),
            ),
          ],
        ),
        const SizedBox(height: 12),
        const Text(
          'This daemon pairs by tailnet identity. Verifying this device with the daemon — no code needed.',
          style: TextStyle(color: Color(0xffa5b1b4), fontSize: 14, height: 1.4),
        ),
        const SizedBox(height: 12),
        if (widget.isChallengeLoading)
          const Center(
            child: Padding(
              padding: EdgeInsets.symmetric(vertical: 12),
              child: CircularProgressIndicator(
                strokeWidth: 2.5,
                valueColor: AlwaysStoppedAnimation<Color>(Color(0xff7fd1c7)),
              ),
            ),
          )
        else if (error != null) ...[
          Text(
            error,
            style: const TextStyle(color: Color(0xffff6b6b), fontSize: 13),
          ),
          const SizedBox(height: 16),
          Wrap(
            alignment: WrapAlignment.end,
            spacing: 12,
            runSpacing: 8,
            children: [
              TextButton(
                onPressed: widget.onCancel,
                style: TextButton.styleFrom(
                  foregroundColor: const Color(0xff7f8b8d),
                ),
                child: const Text('Cancel (Offline Mode)'),
              ),
              ElevatedButton(
                onPressed: () => widget.onTailscaleRetry(),
                style: ElevatedButton.styleFrom(
                  backgroundColor: const Color(0xff2b6f6f),
                  foregroundColor: Colors.white,
                  padding: const EdgeInsets.symmetric(
                    horizontal: 20,
                    vertical: 12,
                  ),
                  shape: RoundedRectangleBorder(
                    borderRadius: BorderRadius.circular(8),
                  ),
                ),
                child: const Text('Try Again'),
              ),
            ],
          ),
        ],
      ],
    );
  }

  @override
  Widget build(BuildContext context) {
    if (widget.tailscaleAvailable) return _buildTailscale(context);

    final deviceCode = widget.deviceCode;
    final expiryLabel = _expiryLabel(widget.expiresAt);
    final cliCommand = _cliCommand(deviceCode);

    return Column(
      mainAxisSize: MainAxisSize.min,
      crossAxisAlignment: CrossAxisAlignment.start,
      children: [
        Row(
          children: [
            const Icon(Icons.security, color: Color(0xff7fd1c7), size: 28),
            const SizedBox(width: 12),
            const Text(
              'Pair Remote Device',
              style: TextStyle(
                fontSize: 20,
                fontWeight: FontWeight.w700,
                color: Colors.white,
              ),
            ),
          ],
        ),
        const SizedBox(height: 12),
        const Text(
          'This client is not paired with the Triage daemon. Run the command below on the computer running triaged to approve pairing and receive a PIN, then enter the PIN below.',
          style: TextStyle(color: Color(0xffa5b1b4), fontSize: 14, height: 1.4),
        ),
        const SizedBox(height: 12),
        if (widget.isChallengeLoading && deviceCode == null)
          const Center(
            child: Padding(
              padding: EdgeInsets.symmetric(vertical: 12),
              child: CircularProgressIndicator(
                strokeWidth: 2.5,
                valueColor: AlwaysStoppedAnimation<Color>(Color(0xff7fd1c7)),
              ),
            ),
          )
        else ...[
          const Text(
            'Run on the computer running triaged',
            style: TextStyle(color: Color(0xff7f8b8d), fontSize: 12),
          ),
          const SizedBox(height: 6),
          Container(
            padding: const EdgeInsets.symmetric(horizontal: 14, vertical: 10),
            decoration: BoxDecoration(
              color: const Color(0xff101517),
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: const Color(0xff344145)),
            ),
            child: Row(
              children: [
                Expanded(
                  child: SelectableText(
                    cliCommand,
                    style: const TextStyle(
                      color: Color(0xffcdd7d6),
                      fontFamily: 'monospace',
                      fontSize: 14,
                    ),
                  ),
                ),
                const SizedBox(width: 8),
                IconButton(
                  tooltip: 'Copy CLI command',
                  icon: const Icon(
                    Icons.copy,
                    size: 18,
                    color: Color(0xff7fd1c7),
                  ),
                  onPressed: deviceCode == null
                      ? null
                      : () => _copyText('CLI command', cliCommand),
                  padding: EdgeInsets.zero,
                  constraints: const BoxConstraints(),
                ),
              ],
            ),
          ),
          const SizedBox(height: 10),
          Row(
            children: [
              Expanded(
                child: Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 14,
                    vertical: 8,
                  ),
                  decoration: BoxDecoration(
                    color: const Color(0xff101517),
                    borderRadius: BorderRadius.circular(8),
                    border: Border.all(color: const Color(0xff344145)),
                  ),
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      const Text(
                        'Device Code',
                        style: TextStyle(
                          color: Color(0xff7f8b8d),
                          fontSize: 12,
                        ),
                      ),
                      const SizedBox(height: 6),
                      Row(
                        children: [
                          Expanded(
                            child: SelectableText(
                              deviceCode ?? '--------',
                              style: const TextStyle(
                                color: Color(0xffedf7f6),
                                fontSize: 24,
                                fontWeight: FontWeight.w800,
                                letterSpacing: 4,
                              ),
                            ),
                          ),
                          IconButton(
                            tooltip: 'Copy device code',
                            onPressed: deviceCode == null
                                ? null
                                : () => _copyText('Device code', deviceCode),
                            icon: const Icon(Icons.copy, size: 20),
                            color: const Color(0xff7fd1c7),
                          ),
                        ],
                      ),
                      if (expiryLabel.isNotEmpty) ...[
                        const SizedBox(height: 4),
                        Text(
                          expiryLabel,
                          style: const TextStyle(
                            color: Color(0xff7f8b8d),
                            fontSize: 12,
                          ),
                        ),
                      ],
                    ],
                  ),
                ),
              ),
              const SizedBox(width: 10),
              IconButton(
                onPressed: widget.isChallengeLoading
                    ? null
                    : () => widget.onRefreshChallenge(),
                icon: widget.isChallengeLoading
                    ? const SizedBox(
                        width: 18,
                        height: 18,
                        child: CircularProgressIndicator(
                          strokeWidth: 2.2,
                          valueColor: AlwaysStoppedAnimation<Color>(
                            Color(0xff7fd1c7),
                          ),
                        ),
                      )
                    : const Icon(Icons.refresh),
                tooltip: 'Refresh device code',
                color: const Color(0xffcdd7d6),
              ),
            ],
          ),
        ],
        if (widget.challengeError != null) ...[
          const SizedBox(height: 12),
          Text(
            widget.challengeError!,
            style: const TextStyle(color: Color(0xffff6b6b), fontSize: 13),
          ),
        ],
        const SizedBox(height: 16),
        TextField(
          controller: _pinController,
          maxLength: 8,
          textCapitalization: TextCapitalization.characters,
          style: const TextStyle(
            fontSize: 20,
            letterSpacing: 6,
            fontWeight: FontWeight.bold,
            color: Color(0xff7fd1c7),
          ),
          decoration: const InputDecoration(
            labelText: '8-Character PIN',
            labelStyle: TextStyle(
              fontSize: 14,
              letterSpacing: 0,
              color: Color(0xff7f8b8d),
            ),
            counterText: '',
            border: OutlineInputBorder(),
            enabledBorder: OutlineInputBorder(
              borderSide: BorderSide(color: Color(0xff2a3437)),
            ),
            focusedBorder: OutlineInputBorder(
              borderSide: BorderSide(color: Color(0xff7fd1c7)),
            ),
          ),
          onSubmitted: (_) => _isLoading ? null : _submit(),
        ),
        if (_errorMessage != null) ...[
          const SizedBox(height: 12),
          Text(
            _errorMessage!,
            style: const TextStyle(color: Color(0xffff6b6b), fontSize: 13),
          ),
        ],
        const SizedBox(height: 16),
        Wrap(
          alignment: WrapAlignment.end,
          spacing: 12,
          runSpacing: 8,
          children: [
            TextButton(
              onPressed: _isLoading ? null : widget.onCancel,
              style: TextButton.styleFrom(
                foregroundColor: const Color(0xff7f8b8d),
              ),
              child: const Text('Cancel (Offline Mode)'),
            ),
            ElevatedButton(
              onPressed: _isLoading ? null : _submit,
              style: ElevatedButton.styleFrom(
                backgroundColor: const Color(0xff2b6f6f),
                foregroundColor: Colors.white,
                padding: const EdgeInsets.symmetric(
                  horizontal: 20,
                  vertical: 12,
                ),
                shape: RoundedRectangleBorder(
                  borderRadius: BorderRadius.circular(8),
                ),
              ),
              child: _isLoading
                  ? const SizedBox(
                      width: 20,
                      height: 20,
                      child: CircularProgressIndicator(
                        strokeWidth: 2.5,
                        valueColor: AlwaysStoppedAnimation<Color>(Colors.white),
                      ),
                    )
                  : const Text('Pair Device'),
            ),
          ],
        ),
      ],
    );
  }
}
