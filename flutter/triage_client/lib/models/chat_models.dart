class ChatMemberVm {
  const ChatMemberVm({
    required this.actorId,
    required this.kind,
    required this.handle,
    required this.presence,
    this.sessionId,
    this.agentKind,
    this.role,
    this.joinedChannels = const [],
  });

  final String actorId;
  final String kind;
  final String handle;
  final String presence;
  final String? sessionId;
  final String? agentKind;
  final String? role;
  final List<String> joinedChannels;

  factory ChatMemberVm.fromJson(Map<String, dynamic> json) {
    return ChatMemberVm(
      actorId: json['actor_id']?.toString() ?? '',
      kind: json['kind']?.toString() ?? 'human',
      handle: json['handle']?.toString() ?? 'unknown',
      presence: json['presence']?.toString() ?? 'offline',
      sessionId: json['session_id']?.toString(),
      agentKind: json['agent_kind']?.toString(),
      role: json['role']?.toString(),
      joinedChannels: (json['joined_channels'] as List<dynamic>? ?? const [])
          .map((e) => e.toString())
          .toList(),
    );
  }
}

class ChatChannelVm {
  const ChatChannelVm({
    required this.id,
    required this.name,
    required this.kind,
    this.topic,
    this.repoRoot,
    this.memberIds = const [],
    this.lastMessageId = 0,
    this.lastActivityMs = 0,
    this.unreadCount = 0,
    this.unreadMentionCount = 0,
    this.archived = false,
  });

  final String id;
  final String name;
  final String kind;
  final String? topic;
  final String? repoRoot;
  final List<String> memberIds;
  final int lastMessageId;
  final int lastActivityMs;
  final int unreadCount;
  final int unreadMentionCount;
  final bool archived;

  bool get isDirect => kind == 'direct';
  bool get isRepo => kind == 'repo';

  factory ChatChannelVm.fromJson(Map<String, dynamic> json) {
    return ChatChannelVm(
      id: json['id']?.toString() ?? '',
      name: json['name']?.toString() ?? '',
      kind: json['kind']?.toString() ?? 'public',
      topic: json['topic']?.toString(),
      repoRoot: json['repo_root']?.toString(),
      memberIds: (json['member_ids'] as List<dynamic>? ?? const [])
          .map((e) => e.toString())
          .toList(),
      lastMessageId: (json['last_message_id'] as num?)?.toInt() ?? 0,
      lastActivityMs: (json['last_activity_ms'] as num?)?.toInt() ?? 0,
      unreadCount: (json['unread_count'] as num?)?.toInt() ?? 0,
      unreadMentionCount: (json['unread_mention_count'] as num?)?.toInt() ?? 0,
      archived: json['archived'] as bool? ?? false,
    );
  }
}

class ChatMentionVm {
  const ChatMentionVm({required this.token, this.actorId});

  final String token;
  final String? actorId;

  factory ChatMentionVm.fromJson(Map<String, dynamic> json) {
    return ChatMentionVm(
      token: json['token']?.toString() ?? '',
      actorId: json['actor_id']?.toString(),
    );
  }
}

class ChatSignalVm {
  const ChatSignalVm({
    required this.kind,
    required this.actorId,
    required this.actorHandle,
    this.note,
    this.updatedAtMs = 0,
  });

  final String kind;
  final String actorId;
  final String actorHandle;
  final String? note;
  final int updatedAtMs;

  factory ChatSignalVm.fromJson(Map<String, dynamic> json) {
    final rawKind = json['kind'];
    final String parsedKind;
    if (rawKind is Map && rawKind['custom'] != null) {
      parsedKind = rawKind['custom'].toString();
    } else {
      parsedKind = rawKind?.toString() ?? 'ack';
    }
    return ChatSignalVm(
      kind: parsedKind.toLowerCase(),
      actorId: json['actor_id']?.toString() ?? '',
      actorHandle: json['actor_handle']?.toString() ?? '',
      note: json['note']?.toString(),
      updatedAtMs: (json['updated_at_ms'] as num?)?.toInt() ?? 0,
    );
  }
}

class ChatMessageVm {
  const ChatMessageVm({
    required this.id,
    required this.channelId,
    this.threadRootId,
    this.alsoBroadcastToChannel = false,
    required this.authorId,
    required this.authorHandle,
    required this.authorKind,
    this.authorSessionId,
    required this.body,
    this.mentions = const [],
    this.signals = const [],
    this.replyCount = 0,
    this.latestReplyAtMs,
    this.createdAtMs = 0,
  });

  final int id;
  final String channelId;
  final int? threadRootId;
  final bool alsoBroadcastToChannel;
  final String authorId;
  final String authorHandle;
  final String authorKind;
  final String? authorSessionId;
  final String body;
  final List<ChatMentionVm> mentions;
  final List<ChatSignalVm> signals;
  final int replyCount;
  final int? latestReplyAtMs;
  final int createdAtMs;

  factory ChatMessageVm.fromJson(Map<String, dynamic> json) {
    return ChatMessageVm(
      id: (json['id'] as num?)?.toInt() ?? 0,
      channelId: json['channel_id']?.toString() ?? '',
      threadRootId: (json['thread_root_id'] as num?)?.toInt(),
      alsoBroadcastToChannel:
          json['also_broadcast_to_channel'] as bool? ?? false,
      authorId: json['author_id']?.toString() ?? '',
      authorHandle: json['author_handle']?.toString() ?? 'unknown',
      authorKind: json['author_kind']?.toString() ?? 'human',
      authorSessionId: json['author_session_id']?.toString(),
      body: json['body']?.toString() ?? '',
      mentions: (json['mentions'] as List<dynamic>? ?? const [])
          .whereType<Map<String, dynamic>>()
          .map(ChatMentionVm.fromJson)
          .toList(),
      signals: (json['signals'] as List<dynamic>? ?? const [])
          .whereType<Map<String, dynamic>>()
          .map(ChatSignalVm.fromJson)
          .toList(),
      replyCount: (json['reply_count'] as num?)?.toInt() ?? 0,
      latestReplyAtMs: (json['latest_reply_at_ms'] as num?)?.toInt(),
      createdAtMs: (json['created_at_ms'] as num?)?.toInt() ?? 0,
    );
  }
}
