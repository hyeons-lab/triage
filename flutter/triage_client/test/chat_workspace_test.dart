import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:triage_client/models/agent_activity.dart';
import 'package:triage_client/models/chat_models.dart';
import 'package:triage_client/state/agent_activity_store.dart';
import 'package:triage_client/widgets/chat_workspace.dart';

void main() {
  const sampleChannels = [
    ChatChannelVm(
      id: 'general',
      name: 'general',
      kind: 'public',
      topic: 'Coordination',
      unreadCount: 2,
      unreadMentionCount: 1,
    ),
    ChatChannelVm(
      id: 'dm-human-session-s1',
      name: '@backend, @human',
      kind: 'direct',
      unreadCount: 1,
    ),
  ];

  const sampleMembers = [
    ChatMemberVm(
      actorId: 'session:s1',
      kind: 'agent',
      handle: 'backend',
      presence: 'idle_ready',
      sessionId: 's1',
    ),
  ];

  const sampleMessages = [
    ChatMessageVm(
      id: 1,
      channelId: 'general',
      authorId: 'session:s1',
      authorHandle: 'backend',
      authorKind: 'agent',
      authorSessionId: 's1',
      body: 'Timeline distinct msg',
      signals: [
        ChatSignalVm(
          kind: 'claim',
          actorId: 'session:s1',
          actorHandle: 'backend',
        ),
      ],
      replyCount: 1,
    ),
  ];

  const sampleThreadMessages = [
    ChatMessageVm(
      id: 2,
      channelId: 'general',
      threadRootId: 1,
      authorId: 'human',
      authorHandle: 'human',
      authorKind: 'human',
      body: 'Thread distinct reply',
    ),
  ];

  testWidgets(
    'ChatWorkspace renders distinct panes, mention autocomplete, signals, and composers',
    (tester) async {
      tester.view.physicalSize = const Size(1200, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final sentBodies =
          <({String body, int? threadRootId, bool broadcast, bool? wake})>[];
      final appliedSignals = <({String signal, bool exclusive})>[];
      String? jumpedSessionId;
      bool threadClosed = false;
      String? searchedQuery;

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: SizedBox(
              width: 1100,
              height: 700,
              child: ChatWorkspace(
                connected: true,
                channels: sampleChannels,
                members: sampleMembers,
                selectedChannelId: 'general',
                messages: sampleMessages,
                threadRootId: 1,
                threadMessages: sampleThreadMessages,
                searchResults: null,
                searchQuery: null,
                loading: false,
                onSelectChannel: (_) {},
                onCreateChannel: (_, _) async {},
                onOpenDm: (_) async {},
                onSendMessage:
                    (
                      body, {
                      threadRootId,
                      alsoBroadcastToChannel = false,
                      wake,
                    }) async {
                      sentBodies.add((
                        body: body,
                        threadRootId: threadRootId,
                        broadcast: alsoBroadcastToChannel,
                        wake: wake,
                      ));
                    },
                onOpenThread: (_) {},
                onCloseThread: () => threadClosed = true,
                onApplySignal: (_, sig, {exclusiveClaim = false}) async {
                  appliedSignals.add((signal: sig, exclusive: exclusiveClaim));
                },
                onSearch: (q) async => searchedQuery = q,
                onClearSearch: () {},
                onJumpToSession: (sid) => jumpedSessionId = sid,
              ),
            ),
          ),
        ),
      );

      expect(find.text('Timeline distinct msg'), findsOneWidget);
      expect(find.text('Thread distinct reply'), findsOneWidget);
      expect(find.text('Thread #1'), findsOneWidget);
      expect(find.text('@1'), findsOneWidget);
      expect(find.text('backend, @human'), findsOneWidget);
      expect(find.text('@@backend, @human'), findsNothing);

      // Mention autocomplete opens on '@ba', inserts '@backend ', and clears cleanly when '@' deleted.
      final mainComposer = find.widgetWithText(
        TextField,
        'Message #general (@mention to notify idle agents)',
      );
      await tester.enterText(mainComposer, '@ba');
      await tester.pump();
      expect(find.widgetWithText(ActionChip, '@backend'), findsOneWidget);
      await tester.tap(find.widgetWithText(ActionChip, '@backend'));
      await tester.pump();
      expect(find.widgetWithText(ActionChip, '@backend'), findsNothing);

      // Toggle Wake chip and send main message.
      await tester.tap(find.widgetWithText(FilterChip, 'Wake'));
      await tester.pump();
      await tester.enterText(mainComposer, '@backend check PR');
      await tester.tap(find.byTooltip('Send message'));
      await tester.pump();
      expect(sentBodies.last.body, '@backend check PR');
      expect(sentBodies.last.wake, isTrue);

      // Thread reply forwards Wake + Also send to channel.
      await tester.tap(find.byType(Checkbox));
      await tester.pump();
      final threadComposer = find.widgetWithText(
        TextField,
        'Reply in thread...',
      );
      await tester.enterText(threadComposer, 'Thread answer');
      await tester.tap(find.byTooltip('Send reply'));
      await tester.pump();
      expect(sentBodies.last.body, 'Thread answer');
      expect(sentBodies.last.threadRootId, 1);
      expect(sentBodies.last.broadcast, isTrue);
      expect(sentBodies.last.wake, isTrue);

      // Tag menu forwards exact exclusiveClaim flag cleanly.
      await tester.tap(find.text('Tag').first);
      await tester.pumpAndSettle();
      await tester.tap(find.text('Claim task').last);
      await tester.pumpAndSettle();
      expect(appliedSignals.last.signal, 'claim');
      expect(appliedSignals.last.exclusive, isTrue);

      // Search bar opens and submits query.
      await tester.tap(find.byTooltip('Search chat'));
      await tester.pump();
      await tester.enterText(
        find.widgetWithText(TextField, 'Search all channels & threads...'),
        'distinct',
      );
      await tester.tap(find.widgetWithText(FilledButton, 'Search'));
      await tester.pump();
      expect(searchedQuery, 'distinct');

      // Close thread invokes callback; author tap jumps to session.
      await tester.tap(find.byTooltip('Close thread'));
      await tester.pump();
      expect(threadClosed, isTrue);
      await tester.tap(find.text('@backend').first);
      await tester.pump();
      expect(jumpedSessionId, 's1');
    },
  );

  testWidgets(
    'ChatWorkspace preserves draft on send error, disposes dialog cleanly, gates disconnected, and works on narrow viewport',
    (tester) async {
      tester.view.physicalSize = const Size(640, 720);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      Widget buildHarness({
        required bool connected,
        Future<void> Function(
          String, {
          int? threadRootId,
          bool alsoBroadcastToChannel,
          bool? wake,
        })?
        onSend,
        Future<void> Function(String, String?)? onCreate,
      }) {
        return MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: ChatWorkspace(
              connected: connected,
              channels: sampleChannels,
              members: sampleMembers,
              selectedChannelId: 'general',
              messages: sampleMessages,
              threadRootId: 1,
              threadMessages: sampleThreadMessages,
              searchResults: null,
              searchQuery: null,
              loading: false,
              errorMessage: connected ? null : 'Connection lost',
              onSelectChannel: (_) {},
              onCreateChannel: onCreate ?? (_, _) async {},
              onOpenDm: (_) async {},
              onSendMessage:
                  onSend ??
                  (
                    _, {
                    threadRootId,
                    alsoBroadcastToChannel = false,
                    wake,
                  }) async {},
              onOpenThread: (_) {},
              onCloseThread: () {},
              onApplySignal: (_, _, {exclusiveClaim = false}) async {},
              onSearch: (_) async {},
              onClearSearch: () {},
              onJumpToSession: (_) {},
            ),
          ),
        );
      }

      // Send failure preserves draft text & surfaces SnackBar.
      await tester.pumpWidget(
        buildHarness(
          connected: true,
          onSend:
              (_, {threadRootId, alsoBroadcastToChannel = false, wake}) async {
                throw Exception('socket timeout');
              },
        ),
      );
      await tester.enterText(
        find.widgetWithText(
          TextField,
          'Message #general (@mention to notify idle agents)',
        ),
        'unsent important text',
      );
      await tester.tap(find.byTooltip('Send message'));
      await tester.pumpAndSettle();
      expect(find.text('unsent important text'), findsOneWidget);
      expect(find.textContaining('Send failed:'), findsOneWidget);

      // Narrow viewport opens in-tree thread sheet and updates/closes cleanly without route leak.
      await tester.tap(find.text('Thread #1'));
      await tester.pump();
      expect(find.text('Thread distinct reply'), findsOneWidget);
      await tester.tap(find.byTooltip('Close thread'));
      await tester.pump();
      expect(find.text('Thread distinct reply'), findsNothing);

      // Create channel dialog failure surfaces SnackBar without leaking controllers.
      await tester.pumpWidget(
        buildHarness(
          connected: true,
          onCreate: (_, _) async => throw Exception('duplicate slug'),
        ),
      );
      await tester.tap(find.byTooltip('New channel'));
      await tester.pumpAndSettle();
      await tester.enterText(
        find.widgetWithText(TextField, 'Channel name'),
        'ops',
      );
      await tester.tap(find.widgetWithText(FilledButton, 'Create'));
      await tester.pumpAndSettle();
      expect(find.textContaining('Create channel failed:'), findsOneWidget);

      // Disconnected state disables composers & signal actions and renders error banner.
      await tester.pumpWidget(buildHarness(connected: false));
      expect(find.text('Connection lost'), findsOneWidget);
      final sendBtn = tester.widget<IconButton>(
        find.ancestor(
          of: find.byTooltip('Send message'),
          matching: find.byType(IconButton),
        ),
      );
      expect(sendBtn.onPressed, isNull);
      final tagBtn = tester.widget<PopupMenuButton<String>>(
        find.byType(PopupMenuButton<String>).first,
      );
      expect(tagBtn.enabled, isFalse);
    },
  );

  testWidgets(
    'ChatWorkspace mobile overlay exposes error banner, scrim closes thread, and send guards prevent double-submit or stale clear',
    (tester) async {
      tester.view.physicalSize = const Size(520, 760);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      var closeCount = 0;
      var retryCount = 0;
      var createCount = 0;
      final sentCalls = <String>[];
      final mainCompleter = Completer<void>();

      Widget buildMobile({
        required bool connected,
        required String selectedChannelId,
        int? threadRootId = 1,
        String? errorMessage = 'Transient load error',
      }) {
        return MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: ChatWorkspace(
              connected: connected,
              channels: sampleChannels,
              members: sampleMembers,
              selectedChannelId: selectedChannelId,
              messages: sampleMessages,
              threadRootId: threadRootId,
              threadMessages: threadRootId == null
                  ? const []
                  : sampleThreadMessages,
              searchResults: null,
              searchQuery: null,
              loading: false,
              errorMessage: errorMessage,
              onRetry: () => retryCount++,
              onSelectChannel: (_) {},
              onCreateChannel: (_, _) async => createCount++,
              onOpenDm: (_) async {},
              onSendMessage:
                  (body, {threadRootId, alsoBroadcastToChannel = false, wake}) {
                    sentCalls.add(body);
                    return mainCompleter.future;
                  },
              onOpenThread: (_) {},
              onCloseThread: () => closeCount++,
              onApplySignal: (_, _, {exclusiveClaim = false}) async {},
              onSearch: (_) async {},
              onClearSearch: () {},
              onJumpToSession: (_) {},
            ),
          ),
        );
      }

      // Open mobile thread sheet (threadRootId transitions null -> 1).
      await tester.pumpWidget(
        buildMobile(
          connected: true,
          selectedChannelId: 'general',
          threadRootId: null,
        ),
      );
      await tester.pumpWidget(
        buildMobile(
          connected: true,
          selectedChannelId: 'general',
          threadRootId: 1,
        ),
      );
      await tester.pump();
      expect(find.text('Thread distinct reply'), findsOneWidget);

      // Error banner stays visible & clickable above the open mobile thread sheet.
      expect(find.text('Transient load error'), findsOneWidget);
      await tester.tap(find.widgetWithText(TextButton, 'Retry'));
      await tester.pump();
      expect(retryCount, 1);

      // Tapping scrim closes thread consistently via _closeThread -> onCloseThread.
      final scrimFinder = find.ancestor(
        of: find.byWidgetPredicate((w) => w is SizedBox && w.height == 56),
        matching: find.byType(GestureDetector),
      );
      await tester.tap(scrimFinder);
      await tester.pump();
      expect(closeCount, 1);
      expect(find.text('Thread distinct reply'), findsNothing);

      // Rapid second submit is ignored while first is in-flight; switching channel
      // before send settles must not clear text entered on the destination channel.
      await tester.pumpWidget(
        buildMobile(
          connected: true,
          selectedChannelId: 'general',
          threadRootId: null,
          errorMessage: null,
        ),
      );
      final composerFinder = find.widgetWithText(
        TextField,
        'Message #general (@mention to notify idle agents)',
      );
      await tester.enterText(composerFinder, 'in-flight msg');
      await tester.tap(find.byTooltip('Send message'));
      await tester.pump();
      await tester.tap(find.byTooltip('Send message'));
      await tester.pump();
      expect(sentCalls, ['in-flight msg']);

      await tester.pumpWidget(
        buildMobile(
          connected: true,
          selectedChannelId: 'dm-human-session-s1',
          threadRootId: null,
          errorMessage: null,
        ),
      );
      mainCompleter.complete();
      await tester.pumpAndSettle();
      expect(find.text('in-flight msg'), findsOneWidget);

      // Opening Create channel dialog and disconnecting before confirming aborts onCreateChannel.
      await tester.tap(find.byTooltip('New channel'));
      await tester.pumpAndSettle();
      await tester.enterText(
        find.widgetWithText(TextField, 'Channel name'),
        'late-room',
      );
      await tester.pumpWidget(
        buildMobile(
          connected: false,
          selectedChannelId: 'general',
          threadRootId: null,
        ),
      );
      await tester.tap(find.widgetWithText(FilledButton, 'Create'));
      await tester.pumpAndSettle();
      expect(createCount, 0);
    },
  );

  testWidgets(
    'ChatWorkspace reopens mobile thread on Reply when threadRootId matches, clears thread draft/broadcast on switch, and fits 360px/412px headers',
    (tester) async {
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final openedThreadIds = <int>[];
      Widget buildNarrow({
        required String selectedChannelId,
        required int? threadRootId,
      }) {
        return MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: ChatWorkspace(
              connected: true,
              channels: sampleChannels,
              members: sampleMembers,
              selectedChannelId: selectedChannelId,
              messages: sampleMessages,
              threadRootId: threadRootId,
              threadMessages: threadRootId == null
                  ? const []
                  : sampleThreadMessages,
              searchResults: null,
              searchQuery: null,
              loading: false,
              onOpenRail: () {},
              onBackToTerminal: () {},
              onSelectChannel: (_) {},
              onCreateChannel: (_, _) async {},
              onOpenDm: (_) async {},
              onSendMessage:
                  (
                    _, {
                    threadRootId,
                    alsoBroadcastToChannel = false,
                    wake,
                  }) async {},
              onOpenThread: (m) => openedThreadIds.add(m.id),
              onCloseThread: () {},
              onApplySignal: (_, _, {exclusiveClaim = false}) async {},
              onSearch: (_) async {},
              onClearSearch: () {},
              onJumpToSession: (_) {},
            ),
          ),
        );
      }

      // Narrow 360px and 412px phone viewports with onOpenRail + onBackToTerminal + threadRootId != null must not overflow.
      for (final width in [360.0, 412.0]) {
        tester.view.physicalSize = Size(width, 780);
        await tester.pumpWidget(
          buildNarrow(selectedChannelId: 'general', threadRootId: 1),
        );
        await tester.pump();
        expect(tester.takeException(), isNull);
        expect(find.byTooltip('Sessions'), findsOneWidget);
        expect(find.byTooltip('Terminal'), findsOneWidget);
        expect(find.byTooltip('Thread #1'), findsOneWidget);
        expect(find.byTooltip('Search chat'), findsOneWidget);
        expect(find.byTooltip('New DM'), findsOneWidget);
        expect(find.byTooltip('New channel'), findsOneWidget);
      }

      // Remounted mobile ChatWorkspace with threadRootId=1 starts with the thread sheet hidden;
      // tapping Reply opens the sheet even though widget.threadRootId does not change.
      tester.view.physicalSize = const Size(520, 760);
      await tester.pumpWidget(
        buildNarrow(selectedChannelId: 'general', threadRootId: 1),
      );
      await tester.pump();
      expect(find.text('Thread distinct reply'), findsNothing);
      await tester.tap(find.widgetWithText(TextButton, '1 replies'));
      await tester.pump();
      expect(openedThreadIds, [1]);
      expect(find.text('Thread distinct reply'), findsOneWidget);

      // Type a thread draft and toggle broadcast checkbox, hide via header Thread #1, then tap Reply again.
      await tester.enterText(
        find.widgetWithText(TextField, 'Reply in thread...'),
        'thread 1 draft',
      );
      await tester.tap(find.byType(Checkbox));
      await tester.pump();
      expect(tester.widget<Checkbox>(find.byType(Checkbox)).value, isTrue);

      await tester.tap(find.byTooltip('Thread #1'));
      await tester.pump();
      expect(find.text('Thread distinct reply'), findsNothing);
      await tester.tap(find.widgetWithText(TextButton, '1 replies'));
      await tester.pump();
      expect(find.text('Thread distinct reply'), findsOneWidget);

      // Switching threadRootId clears thread composer draft and resets _composerAlsoBroadcast.
      await tester.pumpWidget(
        buildNarrow(selectedChannelId: 'general', threadRootId: 2),
      );
      await tester.pump();
      expect(find.text('thread 1 draft'), findsNothing);
      expect(tester.widget<Checkbox>(find.byType(Checkbox)).value, isFalse);

      // Re-enter draft and check broadcast, then switch selectedChannelId keeping threadRootId=2.
      await tester.enterText(
        find.widgetWithText(TextField, 'Reply in thread...'),
        'thread 2 draft',
      );
      await tester.tap(find.byType(Checkbox));
      await tester.pump();
      expect(tester.widget<Checkbox>(find.byType(Checkbox)).value, isTrue);

      await tester.pumpWidget(
        buildNarrow(selectedChannelId: 'dm-human-session-s1', threadRootId: 2),
      );
      await tester.pump();
      expect(find.text('thread 2 draft'), findsNothing);
      expect(tester.widget<Checkbox>(find.byType(Checkbox)).value, isFalse);

      // Opening the mobile search bar, typing a query, and switching channels hides
      // the bar and clears the stale search text.
      await tester.tap(find.byTooltip('Search chat'));
      await tester.pump();
      await tester.enterText(
        find.widgetWithText(TextField, 'Search all channels & threads...'),
        'stale query',
      );
      expect(find.text('stale query'), findsOneWidget);
      await tester.pumpWidget(
        buildNarrow(selectedChannelId: 'general', threadRootId: null),
      );
      await tester.pump();
      expect(
        find.widgetWithText(TextField, 'Search all channels & threads...'),
        findsNothing,
      );
      await tester.tap(find.byTooltip('Search chat'));
      await tester.pump();
      expect(find.text('stale query'), findsNothing);
    },
  );

  testWidgets(
    'ChatWorkspace gates mention chips when disconnected/no channel, prevents dialog double-pop, and guards async actions',
    (tester) async {
      tester.view.physicalSize = const Size(1200, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final draftChanges = <String>[];
      var createCount = 0;
      var dmCount = 0;
      var signalCount = 0;
      Completer<void>? createCompleter;
      Completer<void>? dmCompleter;
      Completer<void>? signalCompleter;

      Widget buildWorkspace({
        required bool connected,
        required String selectedChannelId,
      }) {
        return ChatWorkspace(
          connected: connected,
          channels: sampleChannels,
          members: sampleMembers,
          selectedChannelId: selectedChannelId,
          messages: sampleMessages,
          threadRootId: null,
          threadMessages: const [],
          searchResults: null,
          searchQuery: null,
          loading: false,
          onDraftChanged: draftChanges.add,
          onSelectChannel: (_) {},
          onCreateChannel: (_, _) {
            createCount++;
            return (createCompleter ?? (Completer<void>()..complete())).future;
          },
          onOpenDm: (_) {
            dmCount++;
            return (dmCompleter ?? (Completer<void>()..complete())).future;
          },
          onSendMessage:
              (
                _, {
                threadRootId,
                alsoBroadcastToChannel = false,
                wake,
              }) async {},
          onOpenThread: (_) {},
          onCloseThread: () {},
          onApplySignal: (_, _, {exclusiveClaim = false}) {
            signalCount++;
            return (signalCompleter ?? (Completer<void>()..complete())).future;
          },
          onSearch: (_) async {},
          onClearSearch: () {},
          onJumpToSession: (_) {},
        );
      }

      late StateSetter hostSetState;
      var hostConnected = true;
      var hostChannelId = 'general';

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Builder(
            builder: (rootCtx) => Scaffold(
              body: Center(
                child: ElevatedButton(
                  onPressed: () {
                    Navigator.of(rootCtx).push(
                      MaterialPageRoute<void>(
                        builder: (_) => StatefulBuilder(
                          builder: (_, setState) {
                            hostSetState = setState;
                            return Scaffold(
                              body: buildWorkspace(
                                connected: hostConnected,
                                selectedChannelId: hostChannelId,
                              ),
                            );
                          },
                        ),
                      ),
                    );
                  },
                  child: const Text('Root Page'),
                ),
              ),
            ),
          ),
        ),
      );

      await tester.tap(find.text('Root Page'));
      await tester.pumpAndSettle();
      expect(find.byType(ChatWorkspace), findsOneWidget);

      // Mention chips show while connected with an active channel, and hide when disconnected or no active channel.
      final composerFinder = find.widgetWithText(
        TextField,
        'Message #general (@mention to notify idle agents)',
      );
      await tester.enterText(composerFinder, '@ba');
      await tester.pump();
      expect(find.widgetWithText(ActionChip, '@backend'), findsOneWidget);

      hostSetState(() => hostConnected = false);
      await tester.pump();
      expect(find.widgetWithText(ActionChip, '@backend'), findsNothing);
      expect(draftChanges.last, '@ba');

      hostSetState(() {
        hostConnected = true;
        hostChannelId = 'missing-channel';
      });
      await tester.pump();
      expect(find.widgetWithText(ActionChip, '@backend'), findsNothing);

      hostSetState(() => hostChannelId = 'general');
      await tester.pump();

      // Double-pop guards on Cancel, Create, and DM SimpleDialogOption keep ChatWorkspace route intact.
      await tester.tap(find.byTooltip('New channel'));
      await tester.pumpAndSettle();
      final cancelBtn = tester.widget<TextButton>(
        find.widgetWithText(TextButton, 'Cancel'),
      );
      cancelBtn.onPressed!();
      cancelBtn.onPressed!();
      await tester.pumpAndSettle();
      expect(find.byType(ChatWorkspace), findsOneWidget);
      expect(find.text('Root Page'), findsNothing);

      await tester.tap(find.byTooltip('New channel'));
      await tester.pumpAndSettle();
      await tester.enterText(
        find.widgetWithText(TextField, 'Channel name'),
        'ops',
      );
      createCompleter = Completer<void>();
      final createBtn = tester.widget<FilledButton>(
        find.widgetWithText(FilledButton, 'Create'),
      );
      createBtn.onPressed!();
      createBtn.onPressed!();
      await tester.pump();
      expect(find.byType(ChatWorkspace), findsOneWidget);
      expect(find.text('Root Page'), findsNothing);
      expect(createCount, 1);

      // In-flight create-channel disables the New channel button and re-enables it after error.
      final newChannelBtnWhileInFlight = tester.widget<IconButton>(
        find.ancestor(
          of: find.byTooltip('New channel'),
          matching: find.byType(IconButton),
        ),
      );
      expect(newChannelBtnWhileInFlight.onPressed, isNull);
      createCompleter.completeError(Exception('boom'));
      await tester.pumpAndSettle();
      final newChannelBtnAfter = tester.widget<IconButton>(
        find.ancestor(
          of: find.byTooltip('New channel'),
          matching: find.byType(IconButton),
        ),
      );
      expect(newChannelBtnAfter.onPressed, isNotNull);

      // DM dialog double-pop guard and in-flight New DM button disable/re-enable.
      await tester.tap(find.byTooltip('New DM'));
      await tester.pumpAndSettle();
      dmCompleter = Completer<void>();
      final dmOption = tester.widget<SimpleDialogOption>(
        find
            .ancestor(
              of: find.text('@backend'),
              matching: find.byType(SimpleDialogOption),
            )
            .last,
      );
      dmOption.onPressed!();
      dmOption.onPressed!();
      await tester.pump();
      expect(find.byType(ChatWorkspace), findsOneWidget);
      expect(find.text('Root Page'), findsNothing);
      expect(dmCount, 1);
      final newDmBtnWhileInFlight = tester.widget<IconButton>(
        find.ancestor(
          of: find.byTooltip('New DM'),
          matching: find.byType(IconButton),
        ),
      );
      expect(newDmBtnWhileInFlight.onPressed, isNull);
      dmCompleter.complete();
      await tester.pumpAndSettle();
      final newDmBtnAfter = tester.widget<IconButton>(
        find.ancestor(
          of: find.byTooltip('New DM'),
          matching: find.byType(IconButton),
        ),
      );
      expect(newDmBtnAfter.onPressed, isNotNull);

      // In-flight signal disables only that menu option and blocks duplicate RPCs.
      signalCompleter = Completer<void>();
      await tester.tap(find.text('Tag'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Acknowledge'));
      await tester.pump();

      await tester.tap(find.text('Tag'));
      await tester.pumpAndSettle();
      final ackMenuItem = tester.widget<PopupMenuItem<String>>(
        find.ancestor(
          of: find.text('Acknowledge'),
          matching: find.byType(PopupMenuItem<String>),
        ),
      );
      final claimMenuItem = tester.widget<PopupMenuItem<String>>(
        find.ancestor(
          of: find.text('Claim task'),
          matching: find.byType(PopupMenuItem<String>),
        ),
      );
      expect(ackMenuItem.enabled, isFalse);
      expect(claimMenuItem.enabled, isTrue);
      await tester.tap(find.text('Acknowledge'), warnIfMissed: false);
      await tester.pump();
      expect(signalCount, 1);
      Navigator.of(tester.element(find.text('Claim task'))).pop();
      await tester.pumpAndSettle();

      signalCompleter.complete();
      await tester.pumpAndSettle();
      await tester.tap(find.text('Tag'));
      await tester.pumpAndSettle();
      final ackAfter = tester.widget<PopupMenuItem<String>>(
        find.ancestor(
          of: find.text('Acknowledge'),
          matching: find.byType(PopupMenuItem<String>),
        ),
      );
      expect(ackAfter.enabled, isTrue);
      Navigator.of(tester.element(find.text('Acknowledge'))).pop();
      await tester.pumpAndSettle();

      // Mid-draft @mention autocomplete replaces at the caret without disturbing trailing text.
      final mainComposer = tester.widget<TextField>(composerFinder);
      final controller = mainComposer.controller!;
      controller.value = const TextEditingValue(
        text: 'Ask @back about logs',
        selection: TextSelection.collapsed(offset: 9),
      );
      await tester.pump();
      await tester.tap(find.widgetWithText(ActionChip, '@backend').first);
      await tester.pump();
      expect(controller.text, 'Ask @backend  about logs');
    },
  );

  testWidgets(
    'ChatWorkspace handles long handles/notes without overflow, gates thread on activeChannel, and shows empty search copy',
    (tester) async {
      tester.view.physicalSize = const Size(360, 720);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final longMsg = ChatMessageVm(
        id: 11,
        channelId: 'general',
        authorId: 'session:long',
        authorHandle: 'a' * 48,
        authorKind: 'agent',
        authorSessionId: 'long',
        body: 'Overflow check body',
        signals: [
          ChatSignalVm(
            kind: 'blocked',
            actorId: 'session:long',
            actorHandle: 'b' * 48,
            note: 'note ' * 60,
          ),
        ],
      );

      Widget buildTest({
        required String selectedChannelId,
        int? threadRootId,
        List<ChatMessageVm>? searchResults,
      }) {
        return MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: ChatWorkspace(
              connected: true,
              channels: sampleChannels,
              members: sampleMembers,
              selectedChannelId: selectedChannelId,
              messages: [longMsg],
              threadRootId: threadRootId,
              threadMessages: [longMsg],
              searchResults: searchResults,
              searchQuery: searchResults == null ? null : 'missing',
              loading: false,
              errorMessage: null,
              onBackToTerminal: () {},
              onSelectChannel: (_) {},
              onCreateChannel: (_, _) async {},
              onOpenDm: (_) async {},
              onSendMessage:
                  (
                    _, {
                    threadRootId,
                    alsoBroadcastToChannel = false,
                    wake,
                  }) async {},
              onOpenThread: (_) {},
              onCloseThread: () {},
              onApplySignal: (_, _, {exclusiveClaim = false}) async {},
              onSearch: (_) async {},
              onClearSearch: () {},
              onJumpToSession: (_) {},
            ),
          ),
        );
      }

      // 360px mobile card with 48-byte handle and 300-byte signal note renders cleanly.
      await tester.pumpWidget(buildTest(selectedChannelId: 'general'));
      await tester.pump();
      expect(tester.takeException(), isNull);

      // Empty search results shows search-specific copy.
      await tester.pumpWidget(
        buildTest(selectedChannelId: 'general', searchResults: const []),
      );
      await tester.pump();
      expect(find.text('No matching messages.'), findsOneWidget);

      // Thread composer is disabled when selectedChannelId has no matching activeChannel.
      await tester.pumpWidget(
        buildTest(selectedChannelId: 'missing-room', threadRootId: 11),
      );
      await tester.pump();
      final threadField = tester.widget<TextField>(
        find.widgetWithText(TextField, 'Reply in thread...'),
      );
      expect(threadField.enabled, isFalse);

      // Long member role and handle in New DM dialog render without overflow on 360px mobile.
      final longRoleMember = ChatMemberVm(
        actorId: 'session:long',
        kind: 'agent',
        handle: 'h' * 48,
        role: 'role-segment ' * 7,
        presence: 'idle_ready',
        sessionId: 'long',
      );
      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: ChatWorkspace(
              connected: true,
              channels: sampleChannels,
              members: [longRoleMember],
              selectedChannelId: 'general',
              messages: [longMsg],
              threadRootId: null,
              threadMessages: const [],
              searchResults: null,
              searchQuery: null,
              errorMessage: null,
              loading: false,
              onBackToTerminal: () {},
              onSelectChannel: (_) {},
              onCreateChannel: (_, _) async {},
              onOpenDm: (_) async {},
              onSendMessage:
                  (
                    _, {
                    threadRootId,
                    alsoBroadcastToChannel = false,
                    wake,
                  }) async {},
              onOpenThread: (_) {},
              onCloseThread: () {},
              onApplySignal: (_, _, {exclusiveClaim = false}) async {},
              onSearch: (_) async {},
              onClearSearch: () {},
              onJumpToSession: (_) {},
            ),
          ),
        ),
      );
      await tester.pump();
      await tester.tap(find.byTooltip('New DM'));
      await tester.pumpAndSettle();
      expect(tester.takeException(), isNull);
    },
  );

  testWidgets(
    'ChatWorkspace renders #activity live feed, filters events, and dispatches jump-to-session effect',
    (tester) async {
      tester.view.physicalSize = const Size(1200, 800);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);

      final store = AgentActivityStore();
      addTearDown(store.dispose);
      final effects = <AgentActivityEffect>[];
      final sub = store.effects.listen(effects.add);
      addTearDown(sub.cancel);

      store.dispatch(
        AgentActivitySeeded(
          events: const [
            AgentActivityEventVm(
              id: 10,
              timestampMs: 1_700_000_000_000,
              sessionId: 's1',
              agentKind: 'claude',
              kind: 'approval_requested',
              toolName: 'Bash',
              summary: 'Approval needed for Bash: rm -rf /tmp/x',
              decision: 'ask',
            ),
            AgentActivityEventVm(
              id: 11,
              timestampMs: 1_700_000_001_000,
              sessionId: 's2',
              agentKind: 'antigravity',
              kind: 'tool_use',
              toolName: 'read_file',
              summary: 'read_file: lib/main.dart',
            ),
          ],
          telemetry: const [
            SessionAgentTelemetryVm(
              sessionId: 's1',
              agentKind: 'claude',
              model: 'claude-sonnet-4-5',
              workState: 'waiting_approval',
              currentTool: 'Bash',
              activeSubagents: ['researcher'],
              inputTokens: 12000,
              outputTokens: 3000,
              contextUsedTokens: 40000,
              contextWindowTokens: 200000,
              estimatedCostUsdMicros: 81000,
              lastEventMs: 1_700_000_000_000,
            ),
          ],
        ),
      );

      await tester.pumpWidget(
        MaterialApp(
          theme: ThemeData.dark(),
          home: Scaffold(
            body: ChatWorkspace(
              connected: true,
              channels: sampleChannels,
              members: sampleMembers,
              selectedChannelId: kActivityFeedChannelId,
              messages: const [],
              threadRootId: null,
              threadMessages: const [],
              searchResults: null,
              searchQuery: null,
              loading: false,
              activityStore: store,
              sessionLabelsById: const {
                's1': 'triage / auth',
                's2': 'triage / api',
              },
              onSelectChannel: (_) {},
              onCreateChannel: (_, _) async {},
              onOpenDm: (_) async {},
              onSendMessage:
                  (
                    _, {
                    threadRootId,
                    alsoBroadcastToChannel = false,
                    wake,
                  }) async {},
              onOpenThread: (_) {},
              onCloseThread: () {},
              onApplySignal: (_, _, {exclusiveClaim = false}) async {},
              onSearch: (_) async {},
              onClearSearch: () {},
              onJumpToSession: (_) {},
            ),
          ),
        ),
      );

      expect(find.text('Active Agents: '), findsOneWidget);
      expect(find.text('Waiting Approval'), findsOneWidget);
      expect(
        find.text('Approval needed for Bash: rm -rf /tmp/x'),
        findsOneWidget,
      );
      expect(find.text('read_file: lib/main.dart'), findsOneWidget);
      expect(find.text('Review'), findsOneWidget);

      // Filter to Approvals -> hides tool_use row.
      await tester.tap(find.widgetWithText(ChoiceChip, 'Approvals'));
      await tester.pump();
      expect(
        find.text('Approval needed for Bash: rm -rf /tmp/x'),
        findsOneWidget,
      );
      expect(find.text('read_file: lib/main.dart'), findsNothing);

      // Clicking Review dispatches JumpToSessionEffect for s1.
      await tester.tap(find.text('Review'));
      await tester.pump();
      expect(
        effects.single,
        isA<JumpToSessionEffect>().having(
          (e) => e.sessionId,
          'sessionId',
          's1',
        ),
      );

      // Switching between Feed and Office toggles VirtualOfficeView via MVI store.
      expect(find.text('Office'), findsOneWidget);
      await tester.tap(find.text('Office'));
      await tester.pump();
      expect(store.value.viewMode, AgentActivityViewMode.office);
      expect(find.text('Ambient On'), findsOneWidget);

      await tester.tap(find.text('Feed'));
      await tester.pump();
      expect(store.value.viewMode, AgentActivityViewMode.feed);
      expect(find.text('Ambient On'), findsNothing);
    },
  );
}
