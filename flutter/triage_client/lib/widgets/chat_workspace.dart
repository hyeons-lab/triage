import 'package:flutter/material.dart';
import 'package:triage_client/models/chat_models.dart';

class ChatWorkspace extends StatefulWidget {
  const ChatWorkspace({
    super.key,
    required this.connected,
    required this.channels,
    required this.members,
    required this.selectedChannelId,
    required this.messages,
    required this.threadRootId,
    required this.threadMessages,
    required this.searchResults,
    required this.searchQuery,
    required this.loading,
    this.errorMessage,
    this.onRetry,
    this.onBackToTerminal,
    this.onOpenRail,
    required this.onSelectChannel,
    required this.onCreateChannel,
    required this.onOpenDm,
    required this.onSendMessage,
    required this.onOpenThread,
    required this.onCloseThread,
    required this.onApplySignal,
    required this.onSearch,
    required this.onClearSearch,
    required this.onJumpToSession,
    this.draftText = '',
    this.onDraftChanged,
  });

  final bool connected;
  final List<ChatChannelVm> channels;
  final List<ChatMemberVm> members;
  final String selectedChannelId;
  final List<ChatMessageVm> messages;
  final int? threadRootId;
  final List<ChatMessageVm> threadMessages;
  final List<ChatMessageVm>? searchResults;
  final String? searchQuery;
  final bool loading;
  final String? errorMessage;
  final VoidCallback? onRetry;
  final VoidCallback? onBackToTerminal;
  final VoidCallback? onOpenRail;
  final ValueChanged<String> onSelectChannel;
  final Future<void> Function(String name, String? topic) onCreateChannel;
  final Future<void> Function(String targetActor) onOpenDm;
  final Future<void> Function(
    String body, {
    int? threadRootId,
    bool alsoBroadcastToChannel,
    bool? wake,
  })
  onSendMessage;
  final ValueChanged<ChatMessageVm> onOpenThread;
  final VoidCallback onCloseThread;
  final Future<void> Function(
    ChatMessageVm message,
    String signal, {
    bool exclusiveClaim,
  })
  onApplySignal;
  final Future<void> Function(String query) onSearch;
  final VoidCallback onClearSearch;
  final ValueChanged<String> onJumpToSession;
  final String draftText;
  final ValueChanged<String>? onDraftChanged;

  @override
  State<ChatWorkspace> createState() => _ChatWorkspaceState();
}

class _ChatWorkspaceState extends State<ChatWorkspace> {
  final TextEditingController _composerController = TextEditingController();
  final TextEditingController _threadComposerController =
      TextEditingController();
  final TextEditingController _searchController = TextEditingController();
  bool _showSearchBar = false;
  bool _mobileThreadOpen = false;
  bool _composerAlsoBroadcast = false;
  bool _forceWake = false;
  bool _submittingMain = false;
  bool _submittingThread = false;
  bool _creatingChannel = false;
  bool _openingDm = false;
  final Set<String> _pendingSignals = <String>{};
  String? _mentionQuery;

  @override
  void initState() {
    super.initState();
    if (widget.draftText.isNotEmpty) {
      _composerController.text = widget.draftText;
    }
    _composerController.addListener(_onMainComposerChanged);
  }

  @override
  void didUpdateWidget(covariant ChatWorkspace oldWidget) {
    super.didUpdateWidget(oldWidget);
    if (oldWidget.threadRootId != widget.threadRootId ||
        oldWidget.selectedChannelId != widget.selectedChannelId) {
      _threadComposerController.clear();
      _composerAlsoBroadcast = false;
    }
    if (widget.threadRootId == null) {
      _mobileThreadOpen = false;
    } else if (oldWidget.threadRootId != widget.threadRootId) {
      _mobileThreadOpen = true;
    }
    if (oldWidget.selectedChannelId != widget.selectedChannelId &&
        widget.searchResults == null) {
      _showSearchBar = false;
      _searchController.clear();
    }
  }

  @override
  void dispose() {
    _composerController.removeListener(_onMainComposerChanged);
    _composerController.dispose();
    _threadComposerController.dispose();
    _searchController.dispose();
    super.dispose();
  }

  void _onMainComposerChanged() {
    widget.onDraftChanged?.call(_composerController.text);
    _syncMentionSuggestions();
  }

  static ({int start, int end, String query})? _activeMentionSpan(
    TextEditingValue value,
  ) {
    final text = value.text;
    if (text.isEmpty) return null;
    final rawOffset = value.selection.baseOffset;
    final caret = rawOffset < 0 ? text.length : rawOffset.clamp(0, text.length);
    final prefix = text.substring(0, caret);
    final match = RegExp(r'(?:^|\s)(@[^\s]*)$').firstMatch(prefix);
    if (match == null) return null;
    final token = match.group(1)!;
    final start = match.end - token.length;
    return (start: start, end: caret, query: token.substring(1).toLowerCase());
  }

  static String? _extractMentionQuery(TextEditingValue value) =>
      _activeMentionSpan(value)?.query;

  void _syncMentionSuggestions() {
    final next = _extractMentionQuery(_composerController.value);
    if (next != _mentionQuery) {
      setState(() => _mentionQuery = next);
    }
  }

  List<ChatMemberVm> _matchingMentions() {
    final q = _extractMentionQuery(_composerController.value);
    if (q == null) return const [];
    return widget.members
        .where((m) => m.handle.toLowerCase().startsWith(q))
        .take(5)
        .toList();
  }

  void _insertMention(String handle) {
    if (!widget.connected || _activeChannel() == null) return;
    final value = _composerController.value;
    final span = _activeMentionSpan(value);
    if (span == null) return;
    final text = value.text;
    final replacement = '@$handle ';
    final updated =
        '${text.substring(0, span.start)}$replacement${text.substring(span.end)}';
    final nextOffset = span.start + replacement.length;
    _composerController.value = TextEditingValue(
      text: updated,
      selection: TextSelection.collapsed(offset: nextOffset),
    );
    setState(() => _mentionQuery = null);
  }

  ChatChannelVm? _activeChannel() {
    for (final c in widget.channels) {
      if (c.id == widget.selectedChannelId) return c;
    }
    return null;
  }

  void _showSnack(String message) {
    if (!mounted) return;
    ScaffoldMessenger.maybeOf(context)
      ?..clearSnackBars()
      ..showSnackBar(SnackBar(content: Text(message)));
  }

  Future<void> _runGuarded(
    String actionLabel,
    Future<void> Function() fn,
  ) async {
    try {
      await fn();
    } catch (error, stack) {
      debugPrint('$actionLabel failed: $error\n$stack');
      _showSnack('$actionLabel failed: $error');
    }
  }

  Future<void> _submitComposer(
    TextEditingController controller, {
    required bool isThread,
    int? threadRootId,
    bool alsoBroadcastToChannel = false,
  }) async {
    if (!widget.connected) return;
    if (isThread ? _submittingThread : _submittingMain) return;
    final rawTextAtStart = controller.text;
    final body = rawTextAtStart.trim();
    if (body.isEmpty) return;
    final channelIdAtStart = widget.selectedChannelId;
    final threadRootAtStart = widget.threadRootId;
    setState(() {
      if (isThread) {
        _submittingThread = true;
      } else {
        _submittingMain = true;
      }
    });
    try {
      await widget.onSendMessage(
        body,
        threadRootId: threadRootId,
        alsoBroadcastToChannel: alsoBroadcastToChannel,
        wake: _forceWake ? true : null,
      );
      if (!mounted) return;
      if (widget.selectedChannelId == channelIdAtStart &&
          (!isThread || widget.threadRootId == threadRootAtStart) &&
          controller.text == rawTextAtStart) {
        controller.clear();
      }
    } catch (error, stack) {
      debugPrint('Sending message failed: $error\n$stack');
      _showSnack('Send failed: $error');
    } finally {
      if (mounted) {
        setState(() {
          if (isThread) {
            _submittingThread = false;
          } else {
            _submittingMain = false;
          }
        });
      }
    }
  }

  Future<void> _submitMainComposer() {
    return _submitComposer(_composerController, isThread: false);
  }

  Future<void> _submitThreadComposer() {
    final rootId = widget.threadRootId;
    if (rootId == null) return Future<void>.value();
    return _submitComposer(
      _threadComposerController,
      isThread: true,
      threadRootId: rootId,
      alsoBroadcastToChannel: _composerAlsoBroadcast,
    );
  }

  String _signalKey(ChatMessageVm message, String signal) =>
      '${message.channelId}:${message.id}:$signal';

  bool _isSignalPending(ChatMessageVm message, String signal) =>
      _pendingSignals.contains(_signalKey(message, signal));

  Future<void> _applySignalGuarded(
    ChatMessageVm message,
    String signal, {
    required bool exclusiveClaim,
  }) async {
    if (!widget.connected) return;
    final key = _signalKey(message, signal);
    if (_pendingSignals.contains(key)) return;
    setState(() => _pendingSignals.add(key));
    try {
      await _runGuarded(
        'Apply signal',
        () => widget.onApplySignal(
          message,
          signal,
          exclusiveClaim: exclusiveClaim,
        ),
      );
    } finally {
      if (mounted) {
        setState(() => _pendingSignals.remove(key));
      }
    }
  }

  Future<void> _promptNewChannel() async {
    if (!widget.connected || _creatingChannel) return;
    setState(() => _creatingChannel = true);
    try {
      final result = await showDialog<({String name, String? topic})>(
        context: context,
        builder: (_) => const _CreateChannelDialog(),
      );
      if (!mounted || result == null || !widget.connected) return;
      await _runGuarded(
        'Create channel',
        () => widget.onCreateChannel(result.name, result.topic),
      );
    } finally {
      if (mounted) {
        setState(() => _creatingChannel = false);
      }
    }
  }

  Future<void> _promptNewDm() async {
    if (!widget.connected || _openingDm) return;
    final others = widget.members.where((m) => m.actorId != 'human').toList();
    if (others.isEmpty) {
      _showSnack('No agent sessions available to direct message.');
      return;
    }
    setState(() => _openingDm = true);
    try {
      var dismissed = false;
      final picked = await showDialog<String>(
        context: context,
        builder: (ctx) => SimpleDialog(
          backgroundColor: const Color(0xff161b1d),
          title: const Text('Direct message agent'),
          children: [
            for (final m in others)
              SimpleDialogOption(
                onPressed: () {
                  if (dismissed) return;
                  if (ModalRoute.of(ctx)?.isCurrent != true) return;
                  dismissed = true;
                  Navigator.of(ctx).pop(m.actorId);
                },
                child: Row(
                  children: [
                    _PresenceDot(presence: m.presence),
                    const SizedBox(width: 8),
                    Flexible(
                      flex: 2,
                      child: Text(
                        '@${m.handle}',
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                    if (m.role != null && m.role!.isNotEmpty) ...[
                      const SizedBox(width: 8),
                      Expanded(
                        flex: 3,
                        child: Text(
                          m.role!,
                          overflow: TextOverflow.ellipsis,
                          style: const TextStyle(
                            fontSize: 12,
                            color: Color(0xff7f8b8d),
                          ),
                        ),
                      ),
                    ],
                  ],
                ),
              ),
          ],
        ),
      );
      if (!mounted || picked == null || !widget.connected) return;
      await _runGuarded('Open DM', () => widget.onOpenDm(picked));
    } finally {
      if (mounted) {
        setState(() => _openingDm = false);
      }
    }
  }

  void _closeThread() {
    if (_mobileThreadOpen) {
      setState(() => _mobileThreadOpen = false);
    }
    widget.onCloseThread();
  }

  @override
  Widget build(BuildContext context) {
    final isWide = MediaQuery.sizeOf(context).width >= 860;
    final activeChannel = _activeChannel();

    return ColoredBox(
      color: const Color(0xff0f1416),
      child: Column(
        children: [
          _buildHeader(activeChannel, isWide),
          if (_showSearchBar) _buildSearchBar(),
          const Divider(height: 1, color: Color(0xff263033)),
          if (widget.errorMessage != null)
            Container(
              width: double.infinity,
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
              color: const Color(0xff381c1e),
              child: Row(
                children: [
                  Expanded(
                    child: Text(
                      widget.errorMessage!,
                      style: const TextStyle(
                        fontSize: 12,
                        color: Color(0xffffb4ab),
                      ),
                    ),
                  ),
                  if (widget.onRetry != null)
                    TextButton(
                      onPressed: widget.onRetry,
                      child: const Text('Retry'),
                    ),
                ],
              ),
            ),
          Expanded(
            child: Stack(
              children: [
                Row(
                  children: [
                    if (isWide)
                      SizedBox(
                        width: 240,
                        child: _buildChannelAndMemberSidebar(),
                      ),
                    if (isWide)
                      const VerticalDivider(width: 1, color: Color(0xff263033)),
                    Expanded(child: _buildTimelineAndComposer(activeChannel)),
                    if (isWide && widget.threadRootId != null)
                      const VerticalDivider(width: 1, color: Color(0xff263033)),
                    if (isWide && widget.threadRootId != null)
                      SizedBox(
                        width: 340,
                        child: _buildThreadPane(activeChannel != null),
                      ),
                  ],
                ),
                if (!isWide && widget.threadRootId != null && _mobileThreadOpen)
                  Positioned.fill(
                    child: Material(
                      color: Colors.black54,
                      child: Column(
                        children: [
                          GestureDetector(
                            behavior: HitTestBehavior.opaque,
                            onTap: _closeThread,
                            child: const SizedBox(
                              width: double.infinity,
                              height: 56,
                            ),
                          ),
                          Expanded(
                            child: Container(
                              decoration: const BoxDecoration(
                                color: Color(0xff14191c),
                                borderRadius: BorderRadius.vertical(
                                  top: Radius.circular(14),
                                ),
                              ),
                              child: _buildThreadPane(activeChannel != null),
                            ),
                          ),
                        ],
                      ),
                    ),
                  ),
              ],
            ),
          ),
        ],
      ),
    );
  }

  Widget _buildHeader(ChatChannelVm? activeChannel, bool isWide) {
    final title = widget.searchResults != null
        ? 'Search: "${widget.searchQuery ?? ''}"'
        : activeChannel == null
        ? 'Agent Chat'
        : _formatChannelDisplay(activeChannel);

    return LayoutBuilder(
      builder: (context, constraints) {
        final isCompact = constraints.maxWidth < 600;
        final iconConstraints = isCompact
            ? const BoxConstraints.tightFor(width: 34, height: 34)
            : null;
        final iconPadding = isCompact ? EdgeInsets.zero : null;
        final iconDensity = isCompact ? VisualDensity.compact : null;

        Widget headerIconButton({
          required IconData icon,
          double size = 19,
          Color? color,
          required String tooltip,
          required VoidCallback? onPressed,
        }) {
          return IconButton(
            icon: Icon(icon, size: size, color: color),
            tooltip: tooltip,
            visualDensity: iconDensity,
            padding: iconPadding,
            constraints: iconConstraints,
            onPressed: onPressed,
          );
        }

        return Container(
          padding: EdgeInsets.symmetric(
            horizontal: isCompact ? 8 : 12,
            vertical: 8,
          ),
          color: const Color(0xff14191c),
          child: Row(
            children: [
              if (widget.onOpenRail != null)
                headerIconButton(
                  icon: Icons.menu,
                  size: 20,
                  tooltip: 'Sessions',
                  onPressed: widget.onOpenRail,
                ),
              if (widget.onBackToTerminal != null)
                if (isCompact)
                  headerIconButton(
                    icon: Icons.terminal,
                    tooltip: 'Terminal',
                    onPressed: widget.onBackToTerminal,
                  )
                else
                  TextButton.icon(
                    onPressed: widget.onBackToTerminal,
                    icon: const Icon(Icons.terminal, size: 16),
                    label: const Text('Terminal'),
                  ),
              SizedBox(width: isCompact ? 4 : 8),
              if (!isWide && widget.channels.isNotEmpty)
                Expanded(
                  child: DropdownButtonHideUnderline(
                    child: DropdownButton<String>(
                      value: activeChannel?.id,
                      hint: const Text('Select channel'),
                      dropdownColor: const Color(0xff161b1d),
                      isExpanded: true,
                      items: [
                        for (final c in widget.channels)
                          DropdownMenuItem(
                            value: c.id,
                            child: Text(
                              '${_formatChannelDisplay(c)}'
                              '${c.unreadCount > 0 ? ' (${c.unreadCount})' : ''}',
                              overflow: TextOverflow.ellipsis,
                            ),
                          ),
                      ],
                      onChanged: (v) {
                        if (v != null) widget.onSelectChannel(v);
                      },
                    ),
                  ),
                )
              else
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    children: [
                      Text(
                        title,
                        overflow: TextOverflow.ellipsis,
                        style: const TextStyle(
                          fontSize: 15,
                          fontWeight: FontWeight.w700,
                          color: Color(0xffe6eded),
                        ),
                      ),
                      if (activeChannel?.topic != null &&
                          activeChannel!.topic!.isNotEmpty &&
                          widget.searchResults == null)
                        Text(
                          activeChannel.topic!,
                          overflow: TextOverflow.ellipsis,
                          style: const TextStyle(
                            fontSize: 12,
                            color: Color(0xff7f8b8d),
                          ),
                        ),
                    ],
                  ),
                ),
              if (widget.threadRootId != null && !isWide)
                if (isCompact)
                  headerIconButton(
                    icon: Icons.forum_outlined,
                    size: 18,
                    color: _mobileThreadOpen ? const Color(0xff7fd1c7) : null,
                    tooltip: 'Thread #${widget.threadRootId}',
                    onPressed: () =>
                        setState(() => _mobileThreadOpen = !_mobileThreadOpen),
                  )
                else
                  TextButton.icon(
                    onPressed: () =>
                        setState(() => _mobileThreadOpen = !_mobileThreadOpen),
                    icon: const Icon(Icons.forum_outlined, size: 16),
                    label: Text('Thread #${widget.threadRootId}'),
                  ),
              headerIconButton(
                icon: _showSearchBar ? Icons.search_off : Icons.search,
                tooltip: 'Search chat',
                onPressed: widget.connected || _showSearchBar
                    ? () {
                        setState(() {
                          _showSearchBar = !_showSearchBar;
                          if (!_showSearchBar) {
                            _searchController.clear();
                            widget.onClearSearch();
                          }
                        });
                      }
                    : null,
              ),
              if (!isWide) ...[
                headerIconButton(
                  icon: Icons.add_comment_outlined,
                  tooltip: 'New DM',
                  onPressed: widget.connected && !_openingDm
                      ? _promptNewDm
                      : null,
                ),
                headerIconButton(
                  icon: Icons.tag,
                  tooltip: 'New channel',
                  onPressed: widget.connected && !_creatingChannel
                      ? _promptNewChannel
                      : null,
                ),
              ],
            ],
          ),
        );
      },
    );
  }

  Widget _buildSearchBar() {
    return Container(
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 6),
      color: const Color(0xff111618),
      child: Row(
        children: [
          Expanded(
            child: TextField(
              controller: _searchController,
              enabled: widget.connected,
              decoration: const InputDecoration(
                isDense: true,
                hintText: 'Search all channels & threads...',
                border: OutlineInputBorder(),
              ),
              onSubmitted: (q) =>
                  _runGuarded('Search', () => widget.onSearch(q.trim())),
            ),
          ),
          const SizedBox(width: 8),
          FilledButton(
            onPressed: widget.connected
                ? () => _runGuarded(
                    'Search',
                    () => widget.onSearch(_searchController.text.trim()),
                  )
                : null,
            child: const Text('Search'),
          ),
          if (widget.searchResults != null) ...[
            const SizedBox(width: 6),
            TextButton(
              onPressed: () {
                _searchController.clear();
                widget.onClearSearch();
              },
              child: const Text('Clear'),
            ),
          ],
        ],
      ),
    );
  }

  Widget _buildChannelAndMemberSidebar() {
    final rooms = widget.channels.where((c) => !c.isDirect).toList();
    final dms = widget.channels.where((c) => c.isDirect).toList();

    return ListView(
      padding: const EdgeInsets.symmetric(vertical: 8),
      children: [
        _SidebarSectionHeader(
          label: 'CHANNELS',
          actionTooltip: 'New channel',
          onAction: widget.connected && !_creatingChannel
              ? _promptNewChannel
              : null,
        ),
        for (final ch in rooms)
          _ChannelTile(
            channel: ch,
            selected: ch.id == widget.selectedChannelId,
            onTap: () => widget.onSelectChannel(ch.id),
          ),
        const SizedBox(height: 12),
        _SidebarSectionHeader(
          label: 'DIRECT MESSAGES',
          actionTooltip: 'New DM',
          onAction: widget.connected && !_openingDm ? _promptNewDm : null,
        ),
        for (final dm in dms)
          _ChannelTile(
            channel: dm,
            selected: dm.id == widget.selectedChannelId,
            onTap: () => widget.onSelectChannel(dm.id),
          ),
        const SizedBox(height: 12),
        const Padding(
          padding: EdgeInsets.symmetric(horizontal: 12, vertical: 4),
          child: Text(
            'MEMBERS',
            style: TextStyle(
              fontSize: 11,
              fontWeight: FontWeight.w700,
              color: Color(0xff7f8b8d),
            ),
          ),
        ),
        for (final member in widget.members)
          InkWell(
            onTap: member.sessionId == null
                ? null
                : () => widget.onJumpToSession(member.sessionId!),
            child: Padding(
              padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 5),
              child: Row(
                children: [
                  _PresenceDot(presence: member.presence),
                  const SizedBox(width: 8),
                  Expanded(
                    child: Text(
                      '@${member.handle}',
                      overflow: TextOverflow.ellipsis,
                      style: const TextStyle(fontSize: 13),
                    ),
                  ),
                  Text(
                    member.presence.replaceAll('_', ' '),
                    style: const TextStyle(
                      fontSize: 11,
                      color: Color(0xff7f8b8d),
                    ),
                  ),
                ],
              ),
            ),
          ),
      ],
    );
  }

  Widget _buildTimelineAndComposer(ChatChannelVm? activeChannel) {
    final displayed = widget.searchResults ?? widget.messages;
    final canCompose = widget.connected && activeChannel != null;
    final mentionMatches = canCompose
        ? _matchingMentions()
        : const <ChatMemberVm>[];

    return Column(
      children: [
        Expanded(
          child: widget.loading && displayed.isEmpty
              ? const Center(child: CircularProgressIndicator())
              : displayed.isEmpty
              ? Center(
                  child: Text(
                    widget.errorMessage != null
                        ? 'Unable to load channel messages.'
                        : widget.searchResults != null
                        ? 'No matching messages.'
                        : 'No messages yet. Mention an @agent or start a thread.',
                    style: const TextStyle(color: Color(0xff7f8b8d)),
                  ),
                )
              : ListView.builder(
                  padding: const EdgeInsets.all(12),
                  itemCount: displayed.length,
                  itemBuilder: (ctx, idx) => _MessageCard(
                    message: displayed[idx],
                    connected: widget.connected,
                    isSignalPending: (sig) =>
                        _isSignalPending(displayed[idx], sig),
                    onOpenThread: () {
                      if (!_mobileThreadOpen) {
                        setState(() => _mobileThreadOpen = true);
                      }
                      widget.onOpenThread(displayed[idx]);
                    },
                    onApplySignal: (sig, exclusive) => _applySignalGuarded(
                      displayed[idx],
                      sig,
                      exclusiveClaim: exclusive,
                    ),
                    onJumpToSession: displayed[idx].authorSessionId == null
                        ? null
                        : () => widget.onJumpToSession(
                            displayed[idx].authorSessionId!,
                          ),
                  ),
                ),
        ),
        if (mentionMatches.isNotEmpty)
          Container(
            margin: const EdgeInsets.symmetric(horizontal: 12),
            padding: const EdgeInsets.symmetric(horizontal: 8, vertical: 6),
            decoration: BoxDecoration(
              color: const Color(0xff192023),
              borderRadius: BorderRadius.circular(8),
              border: Border.all(color: const Color(0xff2c383c)),
            ),
            child: Wrap(
              spacing: 8,
              children: [
                for (final m in mentionMatches)
                  ActionChip(
                    avatar: _PresenceDot(presence: m.presence),
                    label: Text('@${m.handle}'),
                    onPressed: () => _insertMention(m.handle),
                  ),
              ],
            ),
          ),
        Padding(
          padding: const EdgeInsets.all(12),
          child: Row(
            children: [
              Expanded(
                child: TextField(
                  controller: _composerController,
                  enabled: canCompose,
                  minLines: 1,
                  maxLines: 4,
                  textInputAction: TextInputAction.send,
                  onSubmitted: (_) => _submitMainComposer(),
                  decoration: InputDecoration(
                    hintText: activeChannel == null
                        ? 'Select a channel...'
                        : 'Message ${_formatChannelDisplay(activeChannel)} (@mention to notify idle agents)',
                    border: const OutlineInputBorder(),
                    isDense: true,
                  ),
                ),
              ),
              const SizedBox(width: 8),
              FilterChip(
                label: const Text('Wake'),
                selected: _forceWake,
                onSelected: widget.connected
                    ? (v) => setState(() => _forceWake = v)
                    : null,
              ),
              const SizedBox(width: 6),
              IconButton.filled(
                onPressed: canCompose && !_submittingMain
                    ? _submitMainComposer
                    : null,
                icon: const Icon(Icons.send),
                tooltip: 'Send message',
              ),
            ],
          ),
        ),
      ],
    );
  }

  Widget _buildThreadPane(bool hasActiveChannel) {
    final canCompose = widget.connected && hasActiveChannel;
    return Column(
      children: [
        Container(
          padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
          color: const Color(0xff161b1d),
          child: Row(
            children: [
              Text(
                'Thread #${widget.threadRootId}',
                style: const TextStyle(fontWeight: FontWeight.w700),
              ),
              const Spacer(),
              IconButton(
                icon: const Icon(Icons.close, size: 18),
                tooltip: 'Close thread',
                onPressed: _closeThread,
              ),
            ],
          ),
        ),
        const Divider(height: 1, color: Color(0xff263033)),
        Expanded(
          child: ListView.builder(
            padding: const EdgeInsets.all(12),
            itemCount: widget.threadMessages.length,
            itemBuilder: (ctx, idx) => _MessageCard(
              message: widget.threadMessages[idx],
              connected: widget.connected,
              inThread: true,
              isSignalPending: (sig) =>
                  _isSignalPending(widget.threadMessages[idx], sig),
              onApplySignal: (sig, exclusive) => _applySignalGuarded(
                widget.threadMessages[idx],
                sig,
                exclusiveClaim: exclusive,
              ),
              onJumpToSession:
                  widget.threadMessages[idx].authorSessionId == null
                  ? null
                  : () => widget.onJumpToSession(
                      widget.threadMessages[idx].authorSessionId!,
                    ),
            ),
          ),
        ),
        Padding(
          padding: const EdgeInsets.all(10),
          child: Column(
            children: [
              Row(
                children: [
                  Checkbox(
                    value: _composerAlsoBroadcast,
                    onChanged: canCompose
                        ? (v) => setState(
                            () => _composerAlsoBroadcast = v ?? false,
                          )
                        : null,
                  ),
                  const Expanded(
                    child: Text(
                      'Also send to channel',
                      style: TextStyle(fontSize: 12, color: Color(0xff9aa6a8)),
                    ),
                  ),
                ],
              ),
              Row(
                children: [
                  Expanded(
                    child: TextField(
                      controller: _threadComposerController,
                      enabled: canCompose,
                      onSubmitted: (_) => _submitThreadComposer(),
                      decoration: const InputDecoration(
                        hintText: 'Reply in thread...',
                        border: OutlineInputBorder(),
                        isDense: true,
                      ),
                    ),
                  ),
                  const SizedBox(width: 6),
                  IconButton.filled(
                    onPressed: canCompose && !_submittingThread
                        ? _submitThreadComposer
                        : null,
                    icon: const Icon(Icons.send, size: 18),
                    tooltip: 'Send reply',
                  ),
                ],
              ),
            ],
          ),
        ),
      ],
    );
  }
}

class _CreateChannelDialog extends StatefulWidget {
  const _CreateChannelDialog();

  @override
  State<_CreateChannelDialog> createState() => _CreateChannelDialogState();
}

class _CreateChannelDialogState extends State<_CreateChannelDialog> {
  final TextEditingController _nameCtrl = TextEditingController();
  final TextEditingController _topicCtrl = TextEditingController();
  bool _dismissed = false;

  @override
  void dispose() {
    _nameCtrl.dispose();
    _topicCtrl.dispose();
    super.dispose();
  }

  void _popResult([({String name, String? topic})? result]) {
    if (_dismissed || !mounted) return;
    if (ModalRoute.of(context)?.isCurrent != true) return;
    _dismissed = true;
    Navigator.of(context).pop(result);
  }

  void _submit() {
    final name = _nameCtrl.text.trim();
    if (name.isEmpty) return;
    final topic = _topicCtrl.text.trim();
    _popResult((name: name, topic: topic.isEmpty ? null : topic));
  }

  @override
  Widget build(BuildContext context) {
    return AlertDialog(
      scrollable: true,
      backgroundColor: const Color(0xff161b1d),
      title: const Text('Create channel'),
      content: Column(
        mainAxisSize: MainAxisSize.min,
        children: [
          TextField(
            controller: _nameCtrl,
            autofocus: true,
            onSubmitted: (_) => _submit(),
            decoration: const InputDecoration(
              labelText: 'Channel name',
              hintText: 'backend-api',
            ),
          ),
          const SizedBox(height: 12),
          TextField(
            controller: _topicCtrl,
            onSubmitted: (_) => _submit(),
            decoration: const InputDecoration(labelText: 'Topic (optional)'),
          ),
        ],
      ),
      actions: [
        TextButton(onPressed: () => _popResult(), child: const Text('Cancel')),
        FilledButton(onPressed: _submit, child: const Text('Create')),
      ],
    );
  }
}

class _SidebarSectionHeader extends StatelessWidget {
  const _SidebarSectionHeader({
    required this.label,
    required this.actionTooltip,
    required this.onAction,
  });

  final String label;
  final String actionTooltip;
  final VoidCallback? onAction;

  @override
  Widget build(BuildContext context) {
    return Padding(
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 2),
      child: Row(
        children: [
          Expanded(
            child: Text(
              label,
              style: const TextStyle(
                fontSize: 11,
                fontWeight: FontWeight.w700,
                color: Color(0xff7f8b8d),
              ),
            ),
          ),
          IconButton(
            icon: const Icon(Icons.add, size: 16),
            tooltip: actionTooltip,
            visualDensity: VisualDensity.compact,
            onPressed: onAction,
          ),
        ],
      ),
    );
  }
}

({String prefix, String name}) _channelDisplayParts(ChatChannelVm ch) {
  if (ch.isDirect) {
    final bare = ch.name.startsWith('@') ? ch.name.substring(1) : ch.name;
    return (prefix: '@', name: bare);
  }
  return (prefix: '#', name: ch.name);
}

String _formatChannelDisplay(ChatChannelVm ch) {
  final parts = _channelDisplayParts(ch);
  return '${parts.prefix}${parts.name}';
}

class _ChannelTile extends StatelessWidget {
  const _ChannelTile({
    required this.channel,
    required this.selected,
    required this.onTap,
  });

  final ChatChannelVm channel;
  final bool selected;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    final parts = _channelDisplayParts(channel);
    return InkWell(
      onTap: onTap,
      child: Container(
        margin: const EdgeInsets.symmetric(horizontal: 8, vertical: 1),
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 7),
        decoration: BoxDecoration(
          color: selected ? const Color(0xff233033) : Colors.transparent,
          borderRadius: BorderRadius.circular(6),
        ),
        child: Row(
          children: [
            Text(
              parts.prefix,
              style: TextStyle(
                color: selected
                    ? const Color(0xff7fd1c7)
                    : const Color(0xff7f8b8d),
                fontWeight: FontWeight.w700,
              ),
            ),
            const SizedBox(width: 6),
            Expanded(
              child: Text(
                parts.name,
                overflow: TextOverflow.ellipsis,
                style: TextStyle(
                  fontSize: 13,
                  fontWeight: channel.unreadCount > 0 || selected
                      ? FontWeight.w700
                      : FontWeight.w400,
                ),
              ),
            ),
            if (channel.unreadMentionCount > 0)
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 1),
                decoration: BoxDecoration(
                  color: const Color(0xffff6b6b),
                  borderRadius: BorderRadius.circular(10),
                ),
                child: Text(
                  '@${channel.unreadMentionCount}',
                  style: const TextStyle(
                    fontSize: 11,
                    fontWeight: FontWeight.w700,
                    color: Colors.black,
                  ),
                ),
              )
            else if (channel.unreadCount > 0)
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 1),
                decoration: BoxDecoration(
                  color: const Color(0xffffc857),
                  borderRadius: BorderRadius.circular(10),
                ),
                child: Text(
                  '${channel.unreadCount}',
                  style: const TextStyle(
                    fontSize: 11,
                    fontWeight: FontWeight.w700,
                    color: Colors.black,
                  ),
                ),
              ),
          ],
        ),
      ),
    );
  }
}

class _MessageCard extends StatelessWidget {
  const _MessageCard({
    required this.message,
    required this.connected,
    this.inThread = false,
    this.isSignalPending,
    this.onOpenThread,
    required this.onApplySignal,
    this.onJumpToSession,
  });

  final ChatMessageVm message;
  final bool connected;
  final bool inThread;
  final bool Function(String signal)? isSignalPending;
  final VoidCallback? onOpenThread;
  final void Function(String signal, bool exclusiveClaim) onApplySignal;
  final VoidCallback? onJumpToSession;

  @override
  Widget build(BuildContext context) {
    return Container(
      margin: const EdgeInsets.only(bottom: 10),
      padding: const EdgeInsets.all(10),
      decoration: BoxDecoration(
        color: const Color(0xff151a1d),
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: const Color(0xff232d30)),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Expanded(
                child: Row(
                  children: [
                    Flexible(
                      child: InkWell(
                        onTap: onJumpToSession,
                        child: Text(
                          '@${message.authorHandle}',
                          overflow: TextOverflow.ellipsis,
                          style: TextStyle(
                            fontWeight: FontWeight.w700,
                            color: message.authorKind == 'human'
                                ? const Color(0xff7fd1c7)
                                : const Color(0xffffc857),
                            decoration: onJumpToSession != null
                                ? TextDecoration.underline
                                : null,
                          ),
                        ),
                      ),
                    ),
                    const SizedBox(width: 8),
                    Text(
                      '#${message.id}',
                      style: const TextStyle(
                        fontSize: 11,
                        color: Color(0xff6b7779),
                      ),
                    ),
                  ],
                ),
              ),
              if (!inThread && onOpenThread != null)
                TextButton.icon(
                  onPressed: onOpenThread,
                  icon: const Icon(Icons.forum_outlined, size: 14),
                  label: Text(
                    message.replyCount > 0
                        ? '${message.replyCount} replies'
                        : 'Reply',
                    style: const TextStyle(fontSize: 12),
                  ),
                ),
            ],
          ),
          const SizedBox(height: 4),
          SelectableText(message.body, style: const TextStyle(fontSize: 14)),
          const SizedBox(height: 6),
          Wrap(
            spacing: 6,
            runSpacing: 4,
            children: [
              for (final s in message.signals)
                Chip(
                  visualDensity: VisualDensity.compact,
                  label: ConstrainedBox(
                    constraints: const BoxConstraints(maxWidth: 260),
                    child: Text(
                      '${s.kind} @${s.actorHandle}'
                      '${s.note != null && s.note!.isNotEmpty ? ': ${s.note}' : ''}',
                      softWrap: true,
                      style: const TextStyle(fontSize: 11),
                    ),
                  ),
                ),
              ActionChip(
                label: const Text('+ack', style: TextStyle(fontSize: 11)),
                onPressed: connected && !(isSignalPending?.call('ack') ?? false)
                    ? () => onApplySignal('ack', false)
                    : null,
              ),
              ActionChip(
                label: const Text('+claim', style: TextStyle(fontSize: 11)),
                onPressed:
                    connected && !(isSignalPending?.call('claim') ?? false)
                    ? () => onApplySignal('claim', true)
                    : null,
              ),
              ActionChip(
                label: const Text('+approved', style: TextStyle(fontSize: 11)),
                onPressed:
                    connected && !(isSignalPending?.call('approved') ?? false)
                    ? () => onApplySignal('approved', false)
                    : null,
              ),
            ],
          ),
        ],
      ),
    );
  }
}

class _PresenceDot extends StatelessWidget {
  const _PresenceDot({required this.presence});

  final String presence;

  @override
  Widget build(BuildContext context) {
    final color = switch (presence) {
      'waiting' => const Color(0xff5fd38d),
      'active' => const Color(0xff7fd1c7),
      'idle_ready' => const Color(0xffffc857),
      _ => const Color(0xff5b6668),
    };
    return Container(
      width: 8,
      height: 8,
      decoration: BoxDecoration(shape: BoxShape.circle, color: color),
    );
  }
}
