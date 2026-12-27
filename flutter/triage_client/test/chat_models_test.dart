import 'package:flutter_test/flutter_test.dart';
import 'package:triage_client/models/chat_models.dart';

void main() {
  group('Chat view model parsing', () {
    test('ChatMemberVm.fromJson decodes full payload and defaults cleanly', () {
      final full = ChatMemberVm.fromJson({
        'actor_id': 'session:s1',
        'kind': 'agent',
        'session_id': 's1',
        'agent_kind': 'claude',
        'handle': 'backend',
        'role': 'Rust API',
        'presence': 'idle_ready',
      });
      expect(full.actorId, 'session:s1');
      expect(full.kind, 'agent');
      expect(full.sessionId, 's1');
      expect(full.agentKind, 'claude');
      expect(full.handle, 'backend');
      expect(full.role, 'Rust API');
      expect(full.presence, 'idle_ready');

      final minimal = ChatMemberVm.fromJson(const {});
      expect(minimal.actorId, '');
      expect(minimal.kind, 'human');
      expect(minimal.handle, 'unknown');
      expect(minimal.presence, 'offline');
    });

    test(
      'ChatChannelVm.fromJson decodes fields and classifies direct/repo',
      () {
        final dm = ChatChannelVm.fromJson({
          'id': 'dm-human-session-s1',
          'name': '@backend, @human',
          'kind': 'direct',
          'topic': 'Private sync',
          'member_ids': ['human', 'session:s1'],
          'last_message_id': 9,
          'unread_count': 4,
          'unread_mention_count': 2,
        });
        expect(dm.isDirect, isTrue);
        expect(dm.isRepo, isFalse);
        expect(dm.memberIds, ['human', 'session:s1']);
        expect(dm.lastMessageId, 9);
        expect(dm.unreadCount, 4);
        expect(dm.unreadMentionCount, 2);

        final repo = ChatChannelVm.fromJson({
          'id': 'repo-triage',
          'name': 'repo/triage',
          'kind': 'repo',
        });
        expect(repo.isDirect, isFalse);
        expect(repo.isRepo, isTrue);
        expect(repo.unreadCount, 0);
      },
    );

    test('ChatSignalVm.fromJson handles string, custom map, and null', () {
      final plain = ChatSignalVm.fromJson({
        'kind': 'claim',
        'actor_id': 'session:s1',
        'actor_handle': 'backend',
        'note': 'working on PR',
      });
      expect(plain.kind, 'claim');
      expect(plain.note, 'working on PR');

      final custom = ChatSignalVm.fromJson({
        'kind': {'custom': 'Verified'},
        'actor_id': 'human',
        'actor_handle': 'human',
      });
      expect(custom.kind, 'verified');

      final defaulted = ChatSignalVm.fromJson(const {});
      expect(defaulted.kind, 'ack');
      expect(defaulted.actorHandle, '');
    });

    test(
      'ChatMessageVm.fromJson filters mentions/signals and coerces fields',
      () {
        final msg = ChatMessageVm.fromJson({
          'id': 42,
          'channel_id': 'general',
          'thread_root_id': 10,
          'also_broadcast_to_channel': true,
          'author_id': 'session:s1',
          'author_handle': 'backend',
          'author_kind': 'agent',
          'author_session_id': 's1',
          'body': 'Done',
          'mentions': [
            {'token': 'human', 'actor_id': 'human'},
            'ignored-non-map',
          ],
          'signals': [
            {
              'kind': 'done',
              'actor_id': 'session:s1',
              'actor_handle': 'backend',
            },
          ],
          'reply_count': 3,
          'created_at_ms': 1700000000000,
        });
        expect(msg.id, 42);
        expect(msg.threadRootId, 10);
        expect(msg.alsoBroadcastToChannel, isTrue);
        expect(msg.mentions.single.token, 'human');
        expect(msg.mentions.single.actorId, 'human');
        expect(msg.signals.single.kind, 'done');
        expect(msg.replyCount, 3);
        expect(msg.createdAtMs, 1700000000000);
      },
    );
  });
}
