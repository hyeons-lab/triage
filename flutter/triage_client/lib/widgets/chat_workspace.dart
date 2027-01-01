import 'package:material_ui/material_ui.dart';
import 'package:triage_client/models/agent_activity.dart';
import 'package:triage_client/models/chat_models.dart';
import 'package:triage_client/state/agent_activity_store.dart';
import 'package:triage_client/widgets/virtual_office_view.dart';

export 'package:triage_client/models/agent_activity.dart'
    show kActivityFeedChannelId;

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
    this.activityStore,
    this.sessionLabelsById = const <String, String>{},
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
  final AgentActivityStore? activityStore;
  final Map<String, String> sessionLabelsById;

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
  AgentActivityStore? _fallbackActivityStore;

  AgentActivityStore get _effectiveActivityStore =>
      widget.activityStore ?? (_fallbackActivityStore ??= AgentActivityStore());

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
    _fallbackActivityStore?.dispose();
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
                    Expanded(
                      child: _isActivityFeedActive()
                          ? _ActivityFeedView(
                              store: _effectiveActivityStore,
                              sessionLabelsById: widget.sessionLabelsById,
                            )
                          : _buildTimelineAndComposer(activeChannel),
                    ),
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

  bool _isActivityFeedActive() =>
      widget.selectedChannelId == kActivityFeedChannelId &&
      widget.searchResults == null;

  Widget _buildHeader(ChatChannelVm? activeChannel, bool isWide) {
    final isActivity = _isActivityFeedActive();
    final title = widget.searchResults != null
        ? 'Search: "${widget.searchQuery ?? ''}"'
        : isActivity
        ? '#activity'
        : activeChannel == null
        ? 'Agent Chat'
        : _formatChannelDisplay(activeChannel);
    final subtitle = widget.searchResults != null
        ? null
        : isActivity
        ? 'Live agent events, approvals & token telemetry'
        : (activeChannel?.topic != null && activeChannel!.topic!.isNotEmpty)
        ? activeChannel.topic!
        : null;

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
              if (!isWide)
                Expanded(
                  child: DropdownButtonHideUnderline(
                    child: DropdownButton<String>(
                      value: isActivity
                          ? kActivityFeedChannelId
                          : activeChannel?.id,
                      hint: const Text('Select channel'),
                      dropdownColor: const Color(0xff161b1d),
                      isExpanded: true,
                      items: [
                        const DropdownMenuItem(
                          value: kActivityFeedChannelId,
                          child: Text(
                            '#activity (Live Feed)',
                            overflow: TextOverflow.ellipsis,
                          ),
                        ),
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
                      if (subtitle != null)
                        Text(
                          subtitle,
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
        ValueListenableBuilder<AgentActivityState>(
          valueListenable: _effectiveActivityStore,
          builder: (context, activityState, _) => _ActivityNavTile(
            selected: widget.selectedChannelId == kActivityFeedChannelId,
            activeCount: activityState.activeAgentCount,
            waitingApprovalCount: activityState.waitingApprovalCount,
            onTap: () => widget.onSelectChannel(kActivityFeedChannelId),
          ),
        ),
        const SizedBox(height: 8),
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
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              for (final s in message.signals) _buildAppliedSignalChip(s),
              _buildTagMenu(),
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildAppliedSignalChip(ChatSignalVm signal) {
    final (label, tooltip, icon, tint) = switch (signal.kind) {
      'ack' => (
        'Acknowledged',
        'Marked as seen by @${signal.actorHandle}',
        Icons.check_circle_outline,
        const Color(0xff7fd1c7),
      ),
      'claim' => (
        'Claimed',
        'Task ownership claimed by @${signal.actorHandle}',
        Icons.front_hand_outlined,
        const Color(0xffffc857),
      ),
      'approved' => (
        'Signed off',
        'Human review sign-off by @${signal.actorHandle}',
        Icons.verified_outlined,
        const Color(0xff5fd38d),
      ),
      _ => (
        signal.kind,
        'Tag applied by @${signal.actorHandle}',
        Icons.label_outline,
        const Color(0xff9aa6a8),
      ),
    };
    return Tooltip(
      message: tooltip,
      child: Chip(
        visualDensity: VisualDensity.compact,
        avatar: Icon(icon, size: 14, color: tint),
        label: ConstrainedBox(
          constraints: const BoxConstraints(maxWidth: 260),
          child: Text(
            '$label @${signal.actorHandle}'
            '${signal.note != null && signal.note!.isNotEmpty ? ': ${signal.note}' : ''}',
            softWrap: true,
            style: const TextStyle(fontSize: 11),
          ),
        ),
      ),
    );
  }

  Widget _buildTagMenu() {
    bool isApplied(String kind) =>
        message.signals.any((s) => s.actorId == 'human' && s.kind == kind);
    bool isPending(String kind) => isSignalPending?.call(kind) ?? false;

    const specs = [
      (
        kind: 'ack',
        label: 'Acknowledge',
        subtitle: 'Mark this message as seen',
        icon: Icons.check_circle_outline,
      ),
      (
        kind: 'claim',
        label: 'Claim task',
        subtitle: 'Take ownership of this task',
        icon: Icons.front_hand_outlined,
      ),
      (
        kind: 'approved',
        label: 'Sign off',
        subtitle: 'Record human review sign-off',
        icon: Icons.verified_outlined,
      ),
    ];

    final menuButton = PopupMenuButton<String>(
      tooltip: 'Add or update a coordination tag',
      enabled: connected,
      color: const Color(0xff182022),
      onSelected: (sig) => onApplySignal(sig, sig == 'claim'),
      itemBuilder: (context) => [
        for (final spec in specs)
          PopupMenuItem<String>(
            value: spec.kind,
            enabled: connected && !isPending(spec.kind),
            child: Row(
              children: [
                Icon(
                  isApplied(spec.kind) ? Icons.check : spec.icon,
                  size: 16,
                  color: isApplied(spec.kind)
                      ? const Color(0xff7fd1c7)
                      : const Color(0xff9aa6a8),
                ),
                const SizedBox(width: 10),
                Expanded(
                  child: Column(
                    crossAxisAlignment: CrossAxisAlignment.start,
                    mainAxisSize: MainAxisSize.min,
                    children: [
                      Text(
                        spec.label,
                        style: const TextStyle(
                          fontSize: 13,
                          fontWeight: FontWeight.w600,
                        ),
                      ),
                      Text(
                        spec.subtitle,
                        style: const TextStyle(
                          fontSize: 11,
                          color: Color(0xff7f8b8d),
                        ),
                      ),
                    ],
                  ),
                ),
              ],
            ),
          ),
      ],
      child: Container(
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 5),
        decoration: BoxDecoration(
          color: connected ? const Color(0xff1c2427) : const Color(0xff14191b),
          borderRadius: BorderRadius.circular(16),
          border: Border.all(
            color: connected
                ? const Color(0xff2d393d)
                : const Color(0xff20282b),
          ),
        ),
        child: Row(
          mainAxisSize: MainAxisSize.min,
          children: [
            Icon(
              Icons.add_reaction_outlined,
              size: 13,
              color: connected
                  ? const Color(0xff9aa6a8)
                  : const Color(0xff5b6668),
            ),
            const SizedBox(width: 5),
            Text(
              'Tag',
              style: TextStyle(
                fontSize: 11,
                fontWeight: FontWeight.w600,
                color: connected
                    ? const Color(0xffcbd6d8)
                    : const Color(0xff5b6668),
              ),
            ),
          ],
        ),
      ),
    );
    return menuButton;
  }
}

class _ActivityNavTile extends StatelessWidget {
  const _ActivityNavTile({
    required this.selected,
    required this.activeCount,
    required this.waitingApprovalCount,
    required this.onTap,
  });

  final bool selected;
  final int activeCount;
  final int waitingApprovalCount;
  final VoidCallback onTap;

  @override
  Widget build(BuildContext context) {
    return InkWell(
      onTap: onTap,
      child: Container(
        margin: const EdgeInsets.symmetric(horizontal: 8, vertical: 2),
        padding: const EdgeInsets.symmetric(horizontal: 10, vertical: 8),
        decoration: BoxDecoration(
          color: selected ? const Color(0xff233033) : const Color(0xff141a1d),
          borderRadius: BorderRadius.circular(6),
          border: Border.all(
            color: selected ? const Color(0xff3c585c) : const Color(0xff222b2e),
          ),
        ),
        child: Row(
          children: [
            Icon(
              Icons.bolt,
              size: 15,
              color: waitingApprovalCount > 0
                  ? const Color(0xffffc857)
                  : activeCount > 0
                  ? const Color(0xff5fd38d)
                  : const Color(0xff7fd1c7),
            ),
            const SizedBox(width: 6),
            const Expanded(
              child: Text(
                'activity',
                overflow: TextOverflow.ellipsis,
                style: TextStyle(fontSize: 13, fontWeight: FontWeight.w700),
              ),
            ),
            if (waitingApprovalCount > 0)
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 1),
                decoration: BoxDecoration(
                  color: const Color(0xffffc857),
                  borderRadius: BorderRadius.circular(10),
                ),
                child: Text(
                  '$waitingApprovalCount',
                  style: const TextStyle(
                    fontSize: 11,
                    fontWeight: FontWeight.w700,
                    color: Colors.black,
                  ),
                ),
              )
            else if (activeCount > 0)
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 1),
                decoration: BoxDecoration(
                  color: const Color(0xff20473f),
                  borderRadius: BorderRadius.circular(10),
                ),
                child: Text(
                  '$activeCount',
                  style: const TextStyle(
                    fontSize: 11,
                    fontWeight: FontWeight.w700,
                    color: Color(0xff7fd1c7),
                  ),
                ),
              ),
          ],
        ),
      ),
    );
  }
}

class _ActivityFeedView extends StatelessWidget {
  const _ActivityFeedView({
    required this.store,
    required this.sessionLabelsById,
  });

  final AgentActivityStore store;
  final Map<String, String> sessionLabelsById;

  String _labelForSession(String sessionId) {
    final label = sessionLabelsById[sessionId];
    if (label != null && label.trim().isNotEmpty) return label;
    return sessionId;
  }

  @override
  Widget build(BuildContext context) {
    return ValueListenableBuilder<AgentActivityState>(
      valueListenable: store,
      builder: (context, state, _) {
        final telemetryList = state.sortedTelemetry;
        final events = state.filteredEvents;
        final knownSessions = <String>{
          ...state.telemetryBySession.keys,
          for (final ev in state.events) ev.sessionId,
        }.toList()..sort();

        return Column(
          children: [
            _buildSummaryBar(state),
            const Divider(height: 1, color: Color(0xff232c2f)),
            if (state.viewMode == AgentActivityViewMode.office)
              Expanded(
                child: VirtualOfficeView(
                  store: store,
                  sessionLabelsById: sessionLabelsById,
                ),
              )
            else ...[
              if (telemetryList.isNotEmpty) ...[
                SizedBox(
                  height: 152,
                  child: ListView.separated(
                    padding: const EdgeInsets.symmetric(
                      horizontal: 12,
                      vertical: 10,
                    ),
                    scrollDirection: Axis.horizontal,
                    itemCount: telemetryList.length,
                    separatorBuilder: (_, _) => const SizedBox(width: 10),
                    itemBuilder: (context, index) =>
                        _buildTelemetryCard(telemetryList[index]),
                  ),
                ),
                const Divider(height: 1, color: Color(0xff232c2f)),
              ],
              _buildFilterRow(state, knownSessions),
              const Divider(height: 1, color: Color(0xff232c2f)),
              Expanded(
                child: events.isEmpty
                    ? _buildEmptyState(state)
                    : ListView.builder(
                        padding: const EdgeInsets.all(12),
                        itemCount: events.length,
                        itemBuilder: (context, index) =>
                            _buildEventRow(events[index]),
                      ),
              ),
            ],
          ],
        );
      },
    );
  }

  Widget _buildSummaryBar(AgentActivityState state) {
    return Container(
      width: double.infinity,
      color: const Color(0xff12181a),
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
      child: Wrap(
        spacing: 16,
        runSpacing: 8,
        alignment: WrapAlignment.spaceBetween,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: [
          Wrap(
            spacing: 16,
            runSpacing: 8,
            children: [
              _SummaryMetric(
                label: 'Active Agents',
                value: '${state.activeAgentCount}',
                color: state.activeAgentCount > 0
                    ? const Color(0xff7fd1c7)
                    : const Color(0xff9aa6a8),
              ),
              _SummaryMetric(
                label: 'Waiting Approval',
                value: '${state.waitingApprovalCount}',
                color: state.waitingApprovalCount > 0
                    ? const Color(0xffffc857)
                    : const Color(0xff9aa6a8),
              ),
              _SummaryMetric(
                label: 'Tokens',
                value: formatCompactTokens(state.totalTokens),
                color: const Color(0xffe6eded),
              ),
              _SummaryMetric(
                label: 'Est. Cost',
                value: formatUsdMicros(state.totalCostUsdMicros),
                color: const Color(0xff5fd38d),
              ),
            ],
          ),
          _ActivityModeToggle(
            mode: state.viewMode,
            onSelected: (mode) =>
                store.dispatch(AgentActivityViewModeSelected(mode)),
          ),
        ],
      ),
    );
  }

  Widget _buildTelemetryCard(SessionAgentTelemetryVm item) {
    final isWaiting = item.workState == 'waiting_approval';
    final isRunning = item.workState == 'running_tool';
    final isThinking = item.workState == 'thinking';
    final borderColor = isWaiting
        ? const Color(0xffffc857)
        : (isRunning || isThinking)
        ? const Color(0xff3c7570)
        : const Color(0xff263033);
    final (stateLabel, stateColor) = switch (item.workState) {
      'waiting_approval' => ('Waiting Approval', const Color(0xffffc857)),
      'running_tool' => (
        item.currentTool != null
            ? 'Running ${item.currentTool}'
            : 'Running tool',
        const Color(0xff7fd1c7),
      ),
      'thinking' => ('Thinking', const Color(0xff5fd38d)),
      'completed' => ('Completed', const Color(0xff9aa6a8)),
      _ => ('Idle', const Color(0xff7f8b8d)),
    };

    return Container(
      width: 268,
      padding: const EdgeInsets.all(10),
      decoration: BoxDecoration(
        color: const Color(0xff151c1f),
        borderRadius: BorderRadius.circular(8),
        border: Border.all(color: borderColor),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Row(
            children: [
              Expanded(
                child: Text(
                  _labelForSession(item.sessionId),
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: const TextStyle(
                    fontSize: 13,
                    fontWeight: FontWeight.w700,
                    color: Color(0xffe6eded),
                  ),
                ),
              ),
              if (item.agentKind != null) ...[
                const SizedBox(width: 6),
                Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 6,
                    vertical: 2,
                  ),
                  decoration: BoxDecoration(
                    color: const Color(0xff222d30),
                    borderRadius: BorderRadius.circular(4),
                  ),
                  child: Text(
                    item.agentKind!,
                    style: const TextStyle(
                      fontSize: 10,
                      color: Color(0xff9bb0b3),
                    ),
                  ),
                ),
              ],
            ],
          ),
          const SizedBox(height: 4),
          Row(
            children: [
              Expanded(
                child: Text(
                  stateLabel,
                  maxLines: 1,
                  overflow: TextOverflow.ellipsis,
                  style: TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                    color: stateColor,
                  ),
                ),
              ),
              if (item.activeSubagents.isNotEmpty)
                Text(
                  '+${item.activeSubagents.length} sub',
                  style: const TextStyle(
                    fontSize: 11,
                    color: Color(0xffffc857),
                  ),
                ),
            ],
          ),
          const SizedBox(height: 4),
          Text(
            '${item.model ?? 'model pending'}  |  ${formatCompactTokens(item.totalTokens)} tok  |  ${formatUsdMicros(item.estimatedCostUsdMicros)}',
            maxLines: 1,
            overflow: TextOverflow.ellipsis,
            style: const TextStyle(fontSize: 11, color: Color(0xff8e9b9d)),
          ),
          const Spacer(),
          Row(
            children: [
              Expanded(
                child: Column(
                  crossAxisAlignment: CrossAxisAlignment.start,
                  children: [
                    LinearProgressIndicator(
                      value: item.contextFillFraction,
                      minHeight: 4,
                      backgroundColor: const Color(0xff222b2e),
                      valueColor: AlwaysStoppedAnimation<Color>(
                        item.contextFillFraction > 0.85
                            ? const Color(0xffffc857)
                            : const Color(0xff7fd1c7),
                      ),
                    ),
                    const SizedBox(height: 2),
                    Text(
                      item.contextWindowTokens > 0
                          ? '${formatCompactTokens(item.contextUsedTokens)} / ${formatCompactTokens(item.contextWindowTokens)}'
                          : '${formatCompactTokens(item.contextUsedTokens)} ctx',
                      style: const TextStyle(
                        fontSize: 10,
                        color: Color(0xff7f8b8d),
                      ),
                    ),
                  ],
                ),
              ),
              const SizedBox(width: 8),
              FilledButton.tonal(
                style: FilledButton.styleFrom(
                  visualDensity: VisualDensity.compact,
                  backgroundColor: isWaiting
                      ? const Color(0xffffc857)
                      : const Color(0xff223236),
                  foregroundColor: isWaiting
                      ? Colors.black
                      : const Color(0xffe6eded),
                  padding: const EdgeInsets.symmetric(
                    horizontal: 10,
                    vertical: 4,
                  ),
                ),
                onPressed: () => store.dispatch(
                  AgentActivityJumpToSessionRequested(item.sessionId),
                ),
                child: Text(
                  isWaiting ? 'Review' : 'Jump',
                  style: const TextStyle(
                    fontSize: 11,
                    fontWeight: FontWeight.w700,
                  ),
                ),
              ),
            ],
          ),
        ],
      ),
    );
  }

  Widget _buildFilterRow(AgentActivityState state, List<String> knownSessions) {
    final activeSessionFilter = knownSessions.contains(state.sessionFilter)
        ? state.sessionFilter
        : null;
    return Container(
      width: double.infinity,
      padding: const EdgeInsets.symmetric(horizontal: 12, vertical: 8),
      color: const Color(0xff101517),
      child: Wrap(
        spacing: 6,
        runSpacing: 6,
        crossAxisAlignment: WrapCrossAlignment.center,
        children: [
          for (final category in AgentActivityCategory.values)
            ChoiceChip(
              label: Text(category.label, style: const TextStyle(fontSize: 12)),
              visualDensity: VisualDensity.compact,
              selected: state.categoryFilter == category,
              onSelected: (_) =>
                  store.dispatch(AgentActivityCategorySelected(category)),
            ),
          if (knownSessions.isNotEmpty) ...[
            const SizedBox(width: 8),
            DropdownButtonHideUnderline(
              child: DropdownButton<String?>(
                value: activeSessionFilter,
                dropdownColor: const Color(0xff161b1d),
                style: const TextStyle(fontSize: 12, color: Color(0xffd5e0e1)),
                items: [
                  const DropdownMenuItem<String?>(
                    value: null,
                    child: Text('All sessions'),
                  ),
                  for (final sid in knownSessions)
                    DropdownMenuItem<String?>(
                      value: sid,
                      child: Text(
                        _labelForSession(sid),
                        overflow: TextOverflow.ellipsis,
                      ),
                    ),
                ],
                onChanged: (sid) =>
                    store.dispatch(AgentActivitySessionFilterSelected(sid)),
              ),
            ),
          ],
        ],
      ),
    );
  }

  Widget _buildEmptyState(AgentActivityState state) {
    final hasAnyEvents = state.events.isNotEmpty;
    return Center(
      child: Padding(
        padding: const EdgeInsets.all(24),
        child: Column(
          mainAxisSize: MainAxisSize.min,
          children: [
            const Icon(Icons.bolt_outlined, size: 36, color: Color(0xff5b6668)),
            const SizedBox(height: 10),
            Text(
              hasAnyEvents
                  ? 'No events match the current filter.'
                  : 'No agent activity yet',
              style: const TextStyle(
                fontSize: 15,
                fontWeight: FontWeight.w600,
                color: Color(0xffc3cfd0),
              ),
            ),
            const SizedBox(height: 6),
            Text(
              hasAnyEvents
                  ? 'Select All or clear the session filter to view earlier events.'
                  : 'Tool calls, approval requests, subagents, prompts, and live token stats appear here automatically while agents run.',
              textAlign: TextAlign.center,
              style: const TextStyle(fontSize: 12, color: Color(0xff7f8b8d)),
            ),
          ],
        ),
      ),
    );
  }

  Widget _buildEventRow(AgentActivityEventVm event) {
    final (badgeLabel, badgeColor) = switch (event.kind) {
      'approval_requested' => ('Approval', const Color(0xffffc857)),
      'approval_decided' => ('Decision', const Color(0xff5fd38d)),
      'tool_use' => ('Tool', const Color(0xff7fd1c7)),
      'tool_result' => ('Result', const Color(0xff67b7d1)),
      'prompt_submitted' => ('Prompt', const Color(0xffb5a7ff)),
      'subagent_started' => ('Subagent+', const Color(0xffffb86c)),
      'subagent_stopped' => ('Subagent-', const Color(0xff9aa6a8)),
      'turn_completed' => ('Done', const Color(0xff5fd38d)),
      'agent_attached' => ('Attached', const Color(0xff7fd1c7)),
      'agent_detached' => ('Detached', const Color(0xff7f8b8d)),
      _ => ('Notice', const Color(0xff9aa6a8)),
    };

    return Container(
      margin: const EdgeInsets.only(bottom: 8),
      padding: const EdgeInsets.all(10),
      decoration: BoxDecoration(
        color: const Color(0xff151a1d),
        borderRadius: BorderRadius.circular(8),
        border: Border.all(
          color: event.kind == 'approval_requested'
              ? const Color(0xff705725)
              : const Color(0xff232d30),
        ),
      ),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        children: [
          Wrap(
            spacing: 8,
            runSpacing: 4,
            crossAxisAlignment: WrapCrossAlignment.center,
            children: [
              Text(
                formatTimestampHms(event.timestampMs),
                style: const TextStyle(
                  fontSize: 11,
                  fontFamily: 'JetBrains Mono',
                  color: Color(0xff6b7779),
                ),
              ),
              Container(
                padding: const EdgeInsets.symmetric(horizontal: 6, vertical: 2),
                decoration: BoxDecoration(
                  color: badgeColor.withValues(alpha: 0.16),
                  borderRadius: BorderRadius.circular(4),
                ),
                child: Text(
                  badgeLabel,
                  style: TextStyle(
                    fontSize: 11,
                    fontWeight: FontWeight.w700,
                    color: badgeColor,
                  ),
                ),
              ),
              InkWell(
                onTap: () => store.dispatch(
                  AgentActivityJumpToSessionRequested(event.sessionId),
                ),
                child: Text(
                  _labelForSession(event.sessionId),
                  style: const TextStyle(
                    fontSize: 12,
                    fontWeight: FontWeight.w600,
                    color: Color(0xff7fd1c7),
                    decoration: TextDecoration.underline,
                  ),
                ),
              ),
              if (event.toolName != null && event.toolName!.isNotEmpty)
                Container(
                  padding: const EdgeInsets.symmetric(
                    horizontal: 6,
                    vertical: 2,
                  ),
                  decoration: BoxDecoration(
                    color: const Color(0xff1e272a),
                    borderRadius: BorderRadius.circular(4),
                  ),
                  child: Text(
                    event.toolName!,
                    style: const TextStyle(
                      fontSize: 11,
                      fontFamily: 'JetBrains Mono',
                      color: Color(0xffc9d5d6),
                    ),
                  ),
                ),
              if (event.decision != null && event.decision!.isNotEmpty)
                Text(
                  event.decision!,
                  style: const TextStyle(
                    fontSize: 11,
                    fontWeight: FontWeight.w600,
                    color: Color(0xff9aa6a8),
                  ),
                ),
            ],
          ),
          const SizedBox(height: 5),
          SelectableText(
            event.summary,
            style: const TextStyle(fontSize: 13, color: Color(0xffe6eded)),
          ),
          if (event.detail != null && event.detail!.isNotEmpty) ...[
            const SizedBox(height: 3),
            Text(
              event.detail!,
              maxLines: 2,
              overflow: TextOverflow.ellipsis,
              style: const TextStyle(fontSize: 11, color: Color(0xff7f8b8d)),
            ),
          ],
        ],
      ),
    );
  }
}

class _SummaryMetric extends StatelessWidget {
  const _SummaryMetric({
    required this.label,
    required this.value,
    required this.color,
  });

  final String label;
  final String value;
  final Color color;

  @override
  Widget build(BuildContext context) {
    return Row(
      mainAxisSize: MainAxisSize.min,
      children: [
        Text(
          '$label: ',
          style: const TextStyle(fontSize: 12, color: Color(0xff7f8b8d)),
        ),
        Text(
          value,
          style: TextStyle(
            fontSize: 12,
            fontWeight: FontWeight.w700,
            color: color,
          ),
        ),
      ],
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

class _ActivityModeToggle extends StatelessWidget {
  const _ActivityModeToggle({required this.mode, required this.onSelected});

  final AgentActivityViewMode mode;
  final ValueChanged<AgentActivityViewMode> onSelected;

  @override
  Widget build(BuildContext context) {
    return SegmentedButton<AgentActivityViewMode>(
      showSelectedIcon: false,
      style: ButtonStyle(
        visualDensity: VisualDensity.compact,
        tapTargetSize: MaterialTapTargetSize.shrinkWrap,
        backgroundColor: WidgetStateProperty.resolveWith((states) {
          if (states.contains(WidgetState.selected)) {
            return const Color(0xff233a3d);
          }
          return const Color(0xff141c1f);
        }),
        foregroundColor: WidgetStateProperty.resolveWith((states) {
          if (states.contains(WidgetState.selected)) {
            return const Color(0xff7fd1c7);
          }
          return const Color(0xff9aa6a8);
        }),
        side: WidgetStateProperty.all(
          const BorderSide(color: Color(0xff2b383b)),
        ),
        textStyle: WidgetStateProperty.all(
          const TextStyle(fontSize: 11, fontWeight: FontWeight.w600),
        ),
      ),
      segments: const [
        ButtonSegment<AgentActivityViewMode>(
          value: AgentActivityViewMode.feed,
          icon: Icon(Icons.view_agenda_outlined, size: 14),
          label: Text('Feed'),
        ),
        ButtonSegment<AgentActivityViewMode>(
          value: AgentActivityViewMode.office,
          icon: Icon(Icons.apartment_outlined, size: 14),
          label: Text('Office'),
        ),
      ],
      selected: <AgentActivityViewMode>{mode},
      onSelectionChanged: (selection) {
        if (selection.isNotEmpty) {
          onSelected(selection.first);
        }
      },
    );
  }
}
