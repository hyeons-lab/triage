//! Daemon-owned Slack-like chat hub: channels, DMs, threads, mentions,
//! handles/presence, structured signals, read cursors, wake routing, and persistence.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, ErrorKind, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};
use triage_core::agent::AgentKind;
use triage_core::chat::{
    CHAT_DEFAULT_READ_LIMIT, CHAT_DEFAULT_SEARCH_LIMIT, CHAT_HANDLE_MAX_LEN, CHAT_MAX_READ_LIMIT,
    CHAT_MAX_SEARCH_LIMIT, CHAT_MAX_WAIT_TIMEOUT_MS, CHAT_MESSAGE_MAX_BODY_LEN, CHAT_ROLE_MAX_LEN,
    CHAT_SIGNAL_NOTE_MAX_LEN, CHAT_TARGET_MAX_LEN, CHAT_TOPIC_MAX_LEN, ChannelId, ChannelKind,
    ChatActorSpec, ChatAuthorKind, ChatChannel, ChatCreateChannelRequest,
    ChatJoinLeaveChannelRequest, ChatListChannelsRequest, ChatMarkReadRequest, ChatMemberProfile,
    ChatMention, ChatMessage, ChatOpenDmRequest, ChatPresence, ChatReadMessagesRequest,
    ChatReadMessagesResponse, ChatRegisterProfileRequest, ChatSearchRequest,
    ChatSendMessageRequest, ChatSignal, ChatSignalKind, ChatSignalRequest, ChatSignalResponse,
    ChatWaitRequest, ChatWaitResponse, DEFAULT_GENERAL_CHANNEL_ID, HUMAN_ACTOR_ID,
    HUMAN_DEFAULT_HANDLE, direct_channel_id, is_broadcast_mention_token, normalize_channel_slug,
    normalize_handle, parse_mentions, repo_channel_id, validate_str_byte_len,
    validate_string_vec_bounds,
};
use triage_core::session::SessionId;

const MAX_IN_MEMORY_MESSAGES_PER_CHANNEL: usize = 1000;
const CHAT_WAKE_COOLDOWN: Duration = Duration::from_secs(5);

/// Live session context snapshot passed from `SessionManager` into `ChatHub`
/// without holding `SessionManager::sessions` across `ChatHub` locks.
#[derive(Debug, Clone)]
pub struct SessionChatInfo {
    pub session_id: SessionId,
    pub custom_label: Option<String>,
    pub agent_kind: Option<AgentKind>,
    pub repo_name: Option<String>,
    pub repo_root: Option<String>,
    pub worktree_leaf: Option<String>,
    pub exited: bool,
    pub active_recently: bool,
}

/// Side effects produced by a `ChatHub` mutation for `SessionManager` to deliver
/// off-lock (terminal wakeup nudges + WebSocket global broadcasts).
#[derive(Debug, Default)]
pub struct ChatDispatch {
    pub wake_targets: Vec<(SessionId, String)>,
    pub wake_tokens: HashMap<SessionId, u64>,
    pub posted_messages: Vec<ChatMessage>,
    pub updated_messages: Vec<ChatMessage>,
    pub updated_channels: Vec<ChatChannel>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedChannel {
    id: ChannelId,
    name: String,
    kind: ChannelKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    topic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    repo_root: Option<String>,
    #[serde(default)]
    member_ids: Vec<String>,
    created_at_ms: u64,
    last_message_id: u64,
    last_activity_ms: u64,
    #[serde(default)]
    archived: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PersistedProfile {
    actor_id: String,
    kind: ChatAuthorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    agent_kind: Option<AgentKind>,
    handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(default)]
    joined_channels: Vec<ChannelId>,
    updated_at_ms: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PersistedChatMetadata {
    #[serde(default = "default_next_message_id")]
    next_message_id: u64,
    #[serde(default)]
    channels: BTreeMap<ChannelId, PersistedChannel>,
    #[serde(default)]
    profiles: BTreeMap<String, PersistedProfile>,
    #[serde(default)]
    cursors: BTreeMap<String, BTreeMap<ChannelId, u64>>,
}

fn default_next_message_id() -> u64 {
    1
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum ChatLogRecord {
    Message {
        message: ChatMessage,
    },
    Signals {
        message_id: u64,
        signals: Vec<ChatSignal>,
    },
}

#[derive(Debug, Clone)]
struct WaiterFilter {
    channel_id: Option<ChannelId>,
    thread_root_id: Option<u64>,
    mentions_only: bool,
}

#[derive(Debug)]
struct ChatState {
    next_message_id: u64,
    next_waiter_id: u64,
    next_wake_token: u64,
    channels: BTreeMap<ChannelId, PersistedChannel>,
    profiles: BTreeMap<String, PersistedProfile>,
    cursors: BTreeMap<String, BTreeMap<ChannelId, u64>>,
    messages: HashMap<ChannelId, VecDeque<ChatMessage>>,
    active_waiters: HashMap<String, Vec<(u64, WaiterFilter)>>,
    last_wake_at: HashMap<SessionId, (Instant, u64)>,
    removed_actors: HashSet<String>,
    repo_channel_by_root: HashMap<String, ChannelId>,
    channel_log_seq: HashMap<ChannelId, u64>,
    metadata_load_error: Option<String>,
    handover_frozen: bool,
}

impl ChatState {
    fn from_metadata(meta: PersistedChatMetadata) -> Self {
        let mut repo_channel_by_root = HashMap::new();
        for (id, ch) in &meta.channels {
            if ch.kind == ChannelKind::Repo
                && let Some(root) = &ch.repo_root
            {
                repo_channel_by_root.insert(root.clone(), id.clone());
            }
        }
        Self {
            next_message_id: meta.next_message_id.max(1),
            next_waiter_id: 1,
            next_wake_token: 1,
            channels: meta.channels,
            profiles: meta.profiles,
            cursors: meta.cursors,
            messages: HashMap::new(),
            active_waiters: HashMap::new(),
            last_wake_at: HashMap::new(),
            removed_actors: HashSet::new(),
            repo_channel_by_root,
            channel_log_seq: HashMap::new(),
            metadata_load_error: None,
            handover_frozen: false,
        }
    }

    fn apply_reloaded(&mut self, reloaded: ChatState) {
        let mut touched: HashSet<ChannelId> = self.channels.keys().cloned().collect();
        touched.extend(reloaded.channels.keys().cloned());
        self.next_message_id = reloaded.next_message_id;
        self.channels = reloaded.channels;
        self.profiles = reloaded.profiles;
        self.cursors = reloaded.cursors;
        self.messages = reloaded.messages;
        self.repo_channel_by_root = reloaded.repo_channel_by_root;
        self.metadata_load_error = reloaded.metadata_load_error;
        for ch_id in touched {
            let entry = self.channel_log_seq.entry(ch_id).or_default();
            *entry = entry.wrapping_add(1);
        }
    }

    fn has_active_waiters(&self, actor_id: &str) -> bool {
        self.active_waiters
            .get(actor_id)
            .is_some_and(|list| !list.is_empty())
    }

    fn to_metadata(&self) -> PersistedChatMetadata {
        PersistedChatMetadata {
            next_message_id: self.next_message_id,
            channels: self.channels.clone(),
            profiles: self.profiles.clone(),
            cursors: self.cursors.clone(),
        }
    }

    fn stage_catalog(&self) -> Self {
        Self {
            next_message_id: self.next_message_id,
            next_waiter_id: self.next_waiter_id,
            next_wake_token: self.next_wake_token,
            channels: self.channels.clone(),
            profiles: self.profiles.clone(),
            cursors: self.cursors.clone(),
            messages: HashMap::new(),
            active_waiters: HashMap::new(),
            last_wake_at: HashMap::new(),
            removed_actors: self.removed_actors.clone(),
            repo_channel_by_root: self.repo_channel_by_root.clone(),
            channel_log_seq: HashMap::new(),
            metadata_load_error: self.metadata_load_error.clone(),
            handover_frozen: self.handover_frozen,
        }
    }

    fn commit_catalog(&mut self, staged: Self) {
        self.next_message_id = staged.next_message_id;
        self.channels = staged.channels;
        self.profiles = staged.profiles;
        self.cursors = staged.cursors;
        self.repo_channel_by_root = staged.repo_channel_by_root;
    }
}

pub struct ChatHub {
    chat_dir: PathBuf,
    state: Mutex<ChatState>,
    signal: Condvar,
}

impl ChatHub {
    /// Initialize `ChatHub` from `<log_dir>/chat`, creating `#general` and `@human`
    /// defaults if absent and replaying any persisted channel logs.
    pub fn open(log_dir: &Path) -> Self {
        match Self::try_open(log_dir) {
            Ok(hub) => hub,
            Err(error) => {
                let chat_dir = log_dir.join("chat");
                tracing::error!(
                    error = ?error,
                    path = %metadata_path(&chat_dir).display(),
                    "failed reading chat metadata; refusing to rename or overwrite metadata on disk"
                );
                let mut state = ChatState::from_metadata(PersistedChatMetadata::default());
                ensure_defaults(&mut state);
                state.metadata_load_error = Some(format!("{error:#}"));
                Self {
                    chat_dir,
                    state: Mutex::new(state),
                    signal: Condvar::new(),
                }
            }
        }
    }

    /// Initialize `ChatHub` from `<log_dir>/chat`, failing loudly on metadata I/O errors
    /// while preserving corrupt JSON metadata files as timestamped backups.
    pub fn try_open(log_dir: &Path) -> Result<Self> {
        let chat_dir = log_dir.join("chat");
        let state = load_chat_state_from_disk(&chat_dir, "open")?;
        Ok(Self {
            chat_dir,
            state: Mutex::new(state),
            signal: Condvar::new(),
        })
    }

    /// Construct a deferred in-memory `ChatHub` without touching disk (used by a handover
    /// successor before commit so it never races the outgoing daemon on `metadata.json`).
    pub fn open_read_only(log_dir: &Path) -> Self {
        let mut state = ChatState::from_metadata(PersistedChatMetadata::default());
        ensure_defaults(&mut state);
        state.metadata_load_error =
            Some("chat hub awaiting post-handover reload_from_disk".to_string());
        Self {
            chat_dir: log_dir.join("chat"),
            state: Mutex::new(state),
            signal: Condvar::new(),
        }
    }

    /// Reload persisted metadata and channel logs from disk (used after handover adoption).
    pub fn reload_from_disk(&self) -> Result<()> {
        let mut state = self.lock_state()?;
        let next = match load_chat_state_from_disk(&self.chat_dir, "reload") {
            Ok(next) => next,
            Err(error) => {
                state.metadata_load_error = Some(format!("{error:#}"));
                return Err(error);
            }
        };
        state.apply_reloaded(next);
        state.handover_frozen = false;
        self.signal.notify_all();
        Ok(())
    }

    /// Drain any in-flight `ChatHub` mutation, unblock active waiters, and reject new writes
    /// during zero-downtime handover commit.
    pub fn freeze_for_handover(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.handover_frozen = true;
        self.signal.notify_all();
    }

    /// Re-enable `ChatHub` writes if pre-commit handover transfer failed before teardown.
    pub fn unfreeze_handover(&self) {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.handover_frozen = false;
    }

    /// Highest numeric suffix `N` seen across persisted `session-<N>` chat profiles,
    /// cursors, removed-actor tombstones, and channel memberships so `SessionManager`
    /// never re-allocates a `SessionId` that already owns persisted chat identity or
    /// private DM history.
    pub fn max_persisted_session_number(&self) -> u64 {
        let Ok(state) = self.state.lock() else {
            return 0;
        };
        let parse_actor_num = |actor_id: &str| -> Option<u64> {
            actor_id
                .strip_prefix("session:session-")
                .and_then(|s| s.parse::<u64>().ok())
        };
        let from_profiles = state
            .profiles
            .keys()
            .filter_map(|k| parse_actor_num(k))
            .max()
            .unwrap_or(0);
        let from_removed = state
            .removed_actors
            .iter()
            .filter_map(|k| parse_actor_num(k))
            .max()
            .unwrap_or(0);
        let from_cursors = state
            .cursors
            .keys()
            .filter_map(|k| parse_actor_num(k))
            .max()
            .unwrap_or(0);
        let from_members = state
            .channels
            .values()
            .flat_map(|ch| ch.member_ids.iter())
            .filter_map(|m| parse_actor_num(m))
            .max()
            .unwrap_or(0);
        from_profiles
            .max(from_removed)
            .max(from_cursors)
            .max(from_members)
    }

    /// Ensure an actor has a profile and default memberships (`#general` + repo room).
    pub fn register_profile(
        &self,
        request: ChatRegisterProfileRequest,
        session_info: Option<&SessionChatInfo>,
    ) -> Result<(ChatMemberProfile, ChatDispatch)> {
        let actor_id = request.actor.canonical_actor_id();
        let normalized_handle = match &request.handle {
            Some(raw_handle) => {
                let desired = normalize_handle(raw_handle)?;
                ensure!(
                    desired.len() <= CHAT_HANDLE_MAX_LEN,
                    "handle exceeds {CHAT_HANDLE_MAX_LEN} chars"
                );
                ensure!(
                    actor_id == HUMAN_ACTOR_ID || desired != HUMAN_DEFAULT_HANDLE,
                    "handle '{HUMAN_DEFAULT_HANDLE}' is reserved for the human operator"
                );
                Some(desired)
            }
            None => None,
        };
        let validated_role = match request.role.as_deref() {
            Some(raw_role) => Some(validate_optional_text(
                Some(raw_role),
                CHAT_ROLE_MAX_LEN,
                "role",
            )?),
            None => None,
        };

        let now = now_unix_millis();
        let mut state = self.lock_state()?;
        ensure!(
            !state.removed_actors.contains(&actor_id),
            "session '{actor_id}' has been removed"
        );
        let prev_handle = state.profiles.get(&actor_id).map(|p| p.handle.clone());
        let mut staged = state.stage_catalog();
        ensure_actor_profile(&mut staged, &request.actor, session_info, now);

        if let Some(desired) = normalized_handle {
            let unique = unique_handle_for(&staged.profiles, &desired, Some(&actor_id));
            if let Some(profile) = staged.profiles.get_mut(&actor_id) {
                profile.handle = unique;
                profile.updated_at_ms = now;
            }
        }
        if let Some(next_role) = validated_role
            && let Some(profile) = staged.profiles.get_mut(&actor_id)
        {
            profile.role = next_role;
            profile.updated_at_ms = now;
        }

        self.save_metadata(&staged)?;
        state.commit_catalog(staged);
        let committed_profile = state
            .profiles
            .get(&actor_id)
            .with_context(|| format!("missing profile for '{actor_id}' after commit"))?;
        let handle_changed = prev_handle.as_deref() != Some(committed_profile.handle.as_str());
        let profile = build_member_profile(
            committed_profile,
            session_info,
            state.has_active_waiters(&actor_id),
            &state.channels,
        );
        let mut dispatch = ChatDispatch::default();
        if handle_changed {
            for ch in state.channels.values() {
                if ch.kind == ChannelKind::Direct
                    && ch.member_ids.contains(&actor_id)
                    && is_human_visible_channel(ch)
                {
                    dispatch
                        .updated_channels
                        .push(build_channel_view(&state, ch, HUMAN_ACTOR_ID));
                }
            }
        }
        Ok((profile, dispatch))
    }

    /// List known members with live presence computed from daemon sessions and waiters.
    pub fn list_members(
        &self,
        sessions: &HashMap<SessionId, SessionChatInfo>,
    ) -> Result<Vec<ChatMemberProfile>> {
        let now = now_unix_millis();
        let mut state = self.lock_state()?;
        let mut staged = state.stage_catalog();
        let mut changed = ensure_defaults(&mut staged);
        for info in sessions.values() {
            if !info.exited {
                let actor = ChatActorSpec::for_session(info.session_id.clone());
                if !state.removed_actors.contains(&actor.canonical_actor_id()) {
                    changed |= ensure_actor_profile(&mut staged, &actor, Some(info), now);
                }
            }
        }
        if changed {
            self.save_metadata(&staged)?;
            state.commit_catalog(staged);
        }

        let mut members: Vec<ChatMemberProfile> = state
            .profiles
            .values()
            .map(|p| {
                let info = (!state.removed_actors.contains(&p.actor_id))
                    .then(|| p.session_id.as_ref().and_then(|sid| sessions.get(sid)))
                    .flatten();
                let waiting = state.has_active_waiters(&p.actor_id);
                build_member_profile(p, info, waiting, &state.channels)
            })
            .collect();
        members.sort_by(|a, b| a.handle.cmp(&b.handle).then(a.actor_id.cmp(&b.actor_id)));
        Ok(members)
    }

    /// List visible channels and DMs for `request.viewer`, including unread and mention counts.
    pub fn list_channels(
        &self,
        request: ChatListChannelsRequest,
        viewer_info: Option<&SessionChatInfo>,
    ) -> Result<Vec<ChatChannel>> {
        let now = now_unix_millis();
        let mut state = self.lock_state()?;
        let viewer_id = request.viewer.canonical_actor_id();
        let mut staged = state.stage_catalog();
        let mut changed = ensure_defaults(&mut staged);
        if (request.viewer.session_id.is_some() || request.viewer.client_id.is_some())
            && !state.removed_actors.contains(&viewer_id)
        {
            changed |= ensure_actor_profile(&mut staged, &request.viewer, viewer_info, now);
        }
        if changed {
            self.save_metadata(&staged)?;
            state.commit_catalog(staged);
        }

        let mut out: Vec<ChatChannel> = state
            .channels
            .values()
            .filter(|ch| request.include_archived || !ch.archived)
            .filter(|ch| is_channel_visible_to(ch, &viewer_id))
            .map(|ch| build_channel_view(&state, ch, &viewer_id))
            .collect();

        out.sort_by(|a, b| {
            let a_general = a.id.as_str() == DEFAULT_GENERAL_CHANNEL_ID;
            let b_general = b.id.as_str() == DEFAULT_GENERAL_CHANNEL_ID;
            b_general
                .cmp(&a_general)
                .then_with(|| b.last_activity_ms.cmp(&a.last_activity_ms))
                .then_with(|| a.name.cmp(&b.name))
        });
        Ok(out)
    }

    /// Create (or return existing) named topic or repo channel.
    pub fn create_channel(
        &self,
        request: ChatCreateChannelRequest,
        creator_info: Option<&SessionChatInfo>,
        sessions: &HashMap<SessionId, SessionChatInfo>,
    ) -> Result<(ChatChannel, ChatDispatch)> {
        validate_str_byte_len(&request.name, CHAT_TARGET_MAX_LEN, "name")?;
        validate_string_vec_bounds(&request.member_targets, "member_targets")?;
        let now = now_unix_millis();
        let slug = normalize_channel_slug(&request.name)?;
        ensure!(
            !slug.starts_with("dm-"),
            "channel names starting with 'dm-' are reserved for direct message channels"
        );
        let channel_id = ChannelId::new(&slug)?;
        let kind = request.kind.unwrap_or(ChannelKind::Public);
        ensure!(
            kind != ChannelKind::Direct,
            "use open_dm for direct message channels"
        );
        let topic = validate_optional_text(request.topic.as_deref(), CHAT_TOPIC_MAX_LEN, "topic")?;

        let mut state = self.lock_state()?;
        let creator_id = request.creator.canonical_actor_id();
        ensure!(
            !state.removed_actors.contains(&creator_id),
            "session '{creator_id}' has been removed"
        );
        let mut staged = state.stage_catalog();
        ensure_actor_profile(&mut staged, &request.creator, creator_info, now);

        if let Some(existing) = staged.channels.get(&channel_id) {
            ensure!(
                existing.kind != ChannelKind::Direct,
                "cannot modify direct message channel '{}' via create_channel",
                channel_id
            );
        }

        let mut resolved_members = vec![creator_id.clone()];
        for target in &request.member_targets {
            let actor_id = resolve_target_actor_id(&mut staged, target, sessions, now)
                .with_context(|| format!("unknown member target '{target}'"))?;
            if !resolved_members.contains(&actor_id) {
                resolved_members.push(actor_id);
            }
        }

        let created = !staged.channels.contains_key(&channel_id);
        let entry = staged
            .channels
            .entry(channel_id.clone())
            .or_insert_with(|| PersistedChannel {
                id: channel_id.clone(),
                name: slug,
                kind,
                topic: topic.clone(),
                repo_root: None,
                member_ids: Vec::new(),
                created_at_ms: now,
                last_message_id: 0,
                last_activity_ms: now,
                archived: false,
            });
        if created && topic.is_some() {
            entry.topic = topic;
        }
        for member in &resolved_members {
            if !entry.member_ids.contains(member) {
                entry.member_ids.push(member.clone());
            }
        }
        for member in &resolved_members {
            add_profile_membership(&mut staged, member, &channel_id);
        }

        self.save_metadata(&staged)?;
        state.commit_catalog(staged);
        let ch_ref = state
            .channels
            .get(&channel_id)
            .with_context(|| format!("missing created channel '{channel_id}'"))?;
        let ch_view = build_channel_view(&state, ch_ref, &creator_id);
        let mut dispatch = ChatDispatch::default();
        if is_human_visible_channel(ch_ref) {
            dispatch
                .updated_channels
                .push(build_channel_view(&state, ch_ref, HUMAN_ACTOR_ID));
        }
        Ok((ch_view, dispatch))
    }

    /// Open or return the canonical DM channel between the requester and one or more targets.
    pub fn open_dm(
        &self,
        request: ChatOpenDmRequest,
        requester_info: Option<&SessionChatInfo>,
        sessions: &HashMap<SessionId, SessionChatInfo>,
    ) -> Result<(ChatChannel, ChatDispatch)> {
        let mut state = self.lock_state()?;
        let requester_id = request.requester.canonical_actor_id();
        ensure!(
            !state.removed_actors.contains(&requester_id),
            "session '{requester_id}' has been removed"
        );
        let mut staged = state.stage_catalog();
        let (channel_id, is_new) =
            self.open_dm_into(&mut staged, request, requester_info, sessions, true)?;
        state.commit_catalog(staged);
        let ch_ref = state
            .channels
            .get(&channel_id)
            .with_context(|| format!("missing DM channel '{channel_id}'"))?;
        let view = build_channel_view(&state, ch_ref, &requester_id);
        let mut dispatch = ChatDispatch::default();
        if is_new && is_human_visible_channel(ch_ref) {
            dispatch
                .updated_channels
                .push(build_channel_view(&state, ch_ref, HUMAN_ACTOR_ID));
        }
        Ok((view, dispatch))
    }

    fn open_dm_into(
        &self,
        staged: &mut ChatState,
        request: ChatOpenDmRequest,
        requester_info: Option<&SessionChatInfo>,
        sessions: &HashMap<SessionId, SessionChatInfo>,
        persist: bool,
    ) -> Result<(ChannelId, bool)> {
        validate_string_vec_bounds(&request.targets, "targets")?;
        let now = now_unix_millis();
        ensure!(
            !request.targets.is_empty(),
            "open_dm requires at least one target participant"
        );
        let mut changed = ensure_actor_profile(staged, &request.requester, requester_info, now);
        let requester_id = request.requester.canonical_actor_id();

        let mut participant_ids = vec![requester_id.clone()];
        for target in &request.targets {
            let resolved = resolve_target_actor_id(staged, target, sessions, now)
                .with_context(|| format!("unknown chat target '{target}'"))?;
            if !participant_ids.contains(&resolved) {
                participant_ids.push(resolved);
            }
        }
        ensure!(
            participant_ids.len() >= 2,
            "direct message channel requires another distinct participant"
        );

        let channel_id = direct_channel_id(&participant_ids)?;
        let display_name = build_dm_display_name(&staged.profiles, &participant_ids);
        let is_new = !staged.channels.contains_key(&channel_id);
        changed |= is_new;
        {
            let entry = staged
                .channels
                .entry(channel_id.clone())
                .or_insert_with(|| PersistedChannel {
                    id: channel_id.clone(),
                    name: display_name,
                    kind: ChannelKind::Direct,
                    topic: None,
                    repo_root: None,
                    member_ids: participant_ids.clone(),
                    created_at_ms: now,
                    last_message_id: 0,
                    last_activity_ms: now,
                    archived: false,
                });
            for p in &participant_ids {
                if !entry.member_ids.contains(p) {
                    entry.member_ids.push(p.clone());
                    changed = true;
                }
            }
        }
        if persist && changed {
            self.save_metadata(staged)?;
        }
        Ok((channel_id, is_new))
    }

    /// Join or leave a channel.
    pub fn join_leave_channel(
        &self,
        request: ChatJoinLeaveChannelRequest,
        actor_info: Option<&SessionChatInfo>,
    ) -> Result<(ChatChannel, ChatDispatch)> {
        let now = now_unix_millis();
        let mut state = self.lock_state()?;
        let actor_id = request.actor.canonical_actor_id();
        ensure!(
            !state.removed_actors.contains(&actor_id),
            "session '{actor_id}' has been removed"
        );
        let mut staged = state.stage_catalog();
        ensure_actor_profile(&mut staged, &request.actor, actor_info, now);
        {
            let channel = staged
                .channels
                .get_mut(&request.channel_id)
                .with_context(|| format!("channel '{}' not found", request.channel_id))?;
            ensure!(
                is_channel_visible_to(channel, &actor_id),
                "channel '{}' not found",
                channel.id
            );
            ensure!(
                channel.kind != ChannelKind::Direct,
                "cannot join or leave direct message channel '{}'",
                request.channel_id
            );
            if request.join {
                if !channel.member_ids.contains(&actor_id) {
                    channel.member_ids.push(actor_id.clone());
                }
            } else {
                channel.member_ids.retain(|id| id != &actor_id);
            }
        }
        if request.join {
            add_profile_membership(&mut staged, &actor_id, &request.channel_id);
        } else if let Some(profile) = staged.profiles.get_mut(&actor_id) {
            profile
                .joined_channels
                .retain(|id| id != &request.channel_id);
        }
        self.save_metadata(&staged)?;
        state.commit_catalog(staged);
        let ch_ref = state.channels.get(&request.channel_id).with_context(|| {
            format!("channel '{}' missing after join/leave", request.channel_id)
        })?;
        let view = build_channel_view(&state, ch_ref, &actor_id);
        let mut dispatch = ChatDispatch::default();
        if is_human_visible_channel(ch_ref) {
            dispatch
                .updated_channels
                .push(build_channel_view(&state, ch_ref, HUMAN_ACTOR_ID));
        }
        Ok((view, dispatch))
    }

    /// Post a message to a channel, DM, or thread, persisting it and computing wake targets.
    pub fn send_message(
        &self,
        request: ChatSendMessageRequest,
        sender_info: Option<&SessionChatInfo>,
        sessions: &HashMap<SessionId, SessionChatInfo>,
    ) -> Result<(ChatMessage, ChatDispatch)> {
        let state = self.lock_state()?;
        let sender_id = request.sender.canonical_actor_id();
        let (mut state, disk_msgs) = self.prefetch_send_disk_log(
            state,
            &request.channel_id,
            request.thread_root_id,
            &sender_id,
        )?;
        let staged = state.stage_catalog();
        self.send_message_staged(
            &mut state,
            staged,
            request,
            sender_info,
            sessions,
            disk_msgs.as_deref(),
        )
    }

    fn prefetch_send_disk_log<'a>(
        &'a self,
        mut state: std::sync::MutexGuard<'a, ChatState>,
        channel_id: &ChannelId,
        thread_root_id: Option<u64>,
        sender_id: &str,
    ) -> Result<(
        std::sync::MutexGuard<'a, ChatState>,
        Option<Vec<ChatMessage>>,
    )> {
        loop {
            let seq_before = state.channel_log_seq.get(channel_id).copied().unwrap_or(0);
            let need_disk = if let Some(ch) = state.channels.get(channel_id) {
                let in_mem = state.messages.get(channel_id);
                let need_root = if let Some(root_id) = thread_root_id {
                    let in_mem_root = in_mem.is_some_and(|msgs| {
                        msgs.iter()
                            .any(|m| m.id == root_id && m.thread_root_id.is_none())
                    });
                    !in_mem_root
                        && may_need_disk_for_message_id(
                            &state,
                            channel_id,
                            ch.last_message_id,
                            root_id,
                        )
                } else {
                    false
                };
                let need_unseen = if thread_root_id.is_none() {
                    let prev_cursor = state
                        .cursors
                        .get(sender_id)
                        .and_then(|m| m.get(channel_id))
                        .copied()
                        .unwrap_or(0);
                    if ch.last_message_id <= prev_cursor {
                        false
                    } else {
                        let at_capacity =
                            in_mem.is_some_and(|d| d.len() >= MAX_IN_MEMORY_MESSAGES_PER_CHANNEL);
                        let oldest_mem_id = in_mem.and_then(|d| d.front()).map(|m| m.id);
                        in_mem.is_none()
                            || (at_capacity
                                && oldest_mem_id.is_some_and(|oldest_id| {
                                    prev_cursor.saturating_add(1) < oldest_id
                                }))
                    }
                } else {
                    false
                };
                need_root || need_unseen
            } else {
                false
            };
            if !need_disk {
                return Ok((state, None));
            }
            drop(state);
            let disk_msgs = load_single_channel_log(&self.chat_dir, channel_id)?;
            state = self.lock_state()?;
            let seq_after = state.channel_log_seq.get(channel_id).copied().unwrap_or(0);
            if seq_after == seq_before {
                return Ok((state, disk_msgs));
            }
        }
    }

    fn send_message_staged(
        &self,
        state: &mut ChatState,
        mut staged: ChatState,
        request: ChatSendMessageRequest,
        sender_info: Option<&SessionChatInfo>,
        sessions: &HashMap<SessionId, SessionChatInfo>,
        disk_msgs: Option<&[ChatMessage]>,
    ) -> Result<(ChatMessage, ChatDispatch)> {
        let trimmed = request.body.trim();
        ensure!(!trimmed.is_empty(), "chat message body must not be empty");
        ensure!(
            request.body.len() <= CHAT_MESSAGE_MAX_BODY_LEN,
            "chat message body exceeds {CHAT_MESSAGE_MAX_BODY_LEN} bytes"
        );
        validate_string_vec_bounds(&request.mentions, "mentions")?;

        let now = now_unix_millis();
        let sender_id = request.sender.canonical_actor_id();
        ensure!(
            !state.removed_actors.contains(&sender_id),
            "session '{sender_id}' has been removed"
        );
        ensure_defaults(&mut staged);
        ensure_actor_profile(&mut staged, &request.sender, sender_info, now);
        let (sender_handle, sender_kind, sender_session_id) = {
            let p = staged
                .profiles
                .get(&sender_id)
                .with_context(|| format!("missing sender profile '{sender_id}'"))?;
            (p.handle.clone(), p.kind, p.session_id.clone())
        };

        let ch_exists = staged
            .channels
            .get(&request.channel_id)
            .with_context(|| format!("channel '{}' not found", request.channel_id))?;
        ensure_channel_access(ch_exists, &sender_id)?;

        let mut evicted_root: Option<ChatMessage> = None;
        if let Some(root_id) = request.thread_root_id {
            let in_memory_valid = state.messages.get(&request.channel_id).is_some_and(|msgs| {
                msgs.iter()
                    .any(|m| m.id == root_id && m.thread_root_id.is_none())
            });
            let valid_root = if in_memory_valid {
                true
            } else if may_need_disk_for_message_id(
                state,
                &request.channel_id,
                ch_exists.last_message_id,
                root_id,
            ) {
                evicted_root = disk_msgs.and_then(|msgs| {
                    msgs.iter()
                        .find(|m| m.id == root_id && m.thread_root_id.is_none())
                        .cloned()
                });
                evicted_root.is_some()
            } else {
                false
            };
            ensure!(
                valid_root,
                "thread root message #{root_id} not found in channel '{}'",
                request.channel_id
            );
        }

        // Resolve inline `@mentions` plus any explicitly requested targets.
        let inline_tokens = parse_mentions(&request.body);
        let mut mention_targets: Vec<(String, String)> = inline_tokens
            .into_iter()
            .map(|token| (token.clone(), token))
            .collect();
        for extra in &request.mentions {
            ensure!(
                !extra.chars().any(char::is_control),
                "mention target must not contain control characters"
            );
            let raw_trimmed = extra.trim().trim_start_matches('@');
            if raw_trimmed.is_empty() {
                continue;
            }
            ensure!(
                !raw_trimmed.chars().any(char::is_whitespace),
                "mention target must not contain whitespace"
            );
            ensure!(raw_trimmed.len() <= 192, "mention target exceeds 192 bytes");
            let lower = raw_trimmed.to_ascii_lowercase();
            if !mention_targets.iter().any(|(t, _)| t == &lower) {
                mention_targets.push((lower, raw_trimmed.to_string()));
            }
        }
        let mut mentions = Vec::with_capacity(mention_targets.len());
        let mut broadcast_room = false;
        let mut direct_mention_actors: Vec<String> = Vec::new();
        for (token, raw_lookup) in mention_targets {
            if is_broadcast_mention_token(&token) {
                broadcast_room = true;
                mentions.push(ChatMention {
                    token,
                    actor_id: None,
                });
            } else {
                let resolved = resolve_target_actor_id(&mut staged, &raw_lookup, sessions, now);
                if let Some(ref target_id) = resolved
                    && !direct_mention_actors.contains(target_id)
                {
                    direct_mention_actors.push(target_id.clone());
                }
                mentions.push(ChatMention {
                    token,
                    actor_id: resolved,
                });
            }
        }

        let msg_id = staged.next_message_id;
        let next_message_id = msg_id.saturating_add(1);
        let message = ChatMessage {
            id: msg_id,
            channel_id: request.channel_id.clone(),
            thread_root_id: request.thread_root_id,
            also_broadcast_to_channel: request.also_broadcast_to_channel,
            author_id: sender_id.clone(),
            author_handle: sender_handle.clone(),
            author_kind: sender_kind,
            author_session_id: sender_session_id,
            body: request.body.clone(),
            mentions: mentions.clone(),
            signals: Vec::new(),
            reply_count: 0,
            latest_reply_at_ms: None,
            created_at_ms: now,
        };

        // Stage channel/profile/cursor updates and persist disk BEFORE committing `state`.
        staged.next_message_id = next_message_id;
        let is_dm;
        let member_snapshot;
        let channel_kind;
        let channel_name;
        let prev_last_message_id;
        {
            let ch = staged
                .channels
                .get_mut(&request.channel_id)
                .with_context(|| format!("channel '{}' not found", request.channel_id))?;
            is_dm = ch.kind == ChannelKind::Direct;
            prev_last_message_id = ch.last_message_id;
            if !is_dm && !ch.member_ids.contains(&sender_id) {
                ch.member_ids.push(sender_id.clone());
            }
            ch.last_message_id = msg_id;
            ch.last_activity_ms = now;
            member_snapshot = ch.member_ids.clone();
            channel_kind = ch.kind;
            channel_name = if ch.kind == ChannelKind::Direct {
                build_dm_display_name(&staged.profiles, &ch.member_ids)
            } else {
                ch.name.clone()
            };
        }
        if !is_dm {
            add_profile_membership(&mut staged, &sender_id, &request.channel_id);
        }
        if request.thread_root_id.is_none() {
            let prev_cursor = staged
                .cursors
                .get(&sender_id)
                .and_then(|m| m.get(&request.channel_id))
                .copied()
                .unwrap_or(0);
            if prev_cursor < msg_id {
                let has_unseen_from_others = if prev_last_message_id <= prev_cursor {
                    false
                } else {
                    let is_unseen_from_other = |m: &ChatMessage| {
                        let relevant_to_sender = m.thread_root_id.is_none()
                            || m.also_broadcast_to_channel
                            || is_dm
                            || m.mentions
                                .iter()
                                .any(|item| mention_matches_actor(item, &sender_id));
                        relevant_to_sender
                            && m.id > prev_cursor
                            && m.id < msg_id
                            && m.author_id != sender_id
                    };
                    let in_mem = state.messages.get(&request.channel_id);
                    let in_mem_hit =
                        in_mem.is_some_and(|msgs| msgs.iter().any(is_unseen_from_other));
                    if in_mem_hit {
                        true
                    } else {
                        let at_capacity =
                            in_mem.is_some_and(|d| d.len() >= MAX_IN_MEMORY_MESSAGES_PER_CHANNEL);
                        let oldest_mem_id = in_mem.and_then(|d| d.front()).map(|m| m.id);
                        let may_need_disk = in_mem.is_none()
                            || (at_capacity
                                && oldest_mem_id.is_some_and(|oldest_id| {
                                    prev_cursor.saturating_add(1) < oldest_id
                                }));
                        if may_need_disk {
                            disk_msgs.is_some_and(|msgs| msgs.iter().any(is_unseen_from_other))
                        } else {
                            false
                        }
                    }
                };
                if !has_unseen_from_others {
                    staged
                        .cursors
                        .entry(sender_id.clone())
                        .or_default()
                        .insert(request.channel_id.clone(), msg_id);
                }
            }
        }

        ensure_metadata_writable(&staged)?;

        let (log_path, prev_len) = self.append_channel_record(
            &request.channel_id,
            &ChatLogRecord::Message {
                message: message.clone(),
            },
        )?;
        if let Err(err) = self.save_metadata(&staged) {
            if let Err(rb_err) = rollback_channel_record(&log_path, prev_len) {
                tracing::error!(
                    error = ?rb_err,
                    channel = %request.channel_id,
                    "failed rolling back chat log append after metadata save error"
                );
            }
            return Err(err);
        }

        // Disk writes succeeded; commit staged catalog + message updates into `state`.
        state.commit_catalog(staged);
        let mut updated_root = None;
        if let Some(root_id) = request.thread_root_id {
            if let Some(msgs) = state.messages.get_mut(&request.channel_id)
                && let Some(root) = msgs.iter_mut().find(|m| m.id == root_id)
            {
                root.reply_count = root.reply_count.saturating_add(1);
                root.latest_reply_at_ms = Some(root.latest_reply_at_ms.map_or(now, |p| p.max(now)));
                updated_root = Some(root.clone());
            } else if let Some(mut root) = evicted_root {
                root.reply_count = root.reply_count.saturating_add(1);
                root.latest_reply_at_ms = Some(root.latest_reply_at_ms.map_or(now, |p| p.max(now)));
                updated_root = Some(root);
            }
        }
        push_in_memory_message(&mut state.messages, &request.channel_id, message.clone());
        *state
            .channel_log_seq
            .entry(request.channel_id.clone())
            .or_default() += 1;

        // Determine wake targets and atomically reserve cooldown stamps under the state lock.
        let should_wake_direct = request.wake.unwrap_or(true);
        let should_wake_broadcast = request.wake.unwrap_or(false) && broadcast_room;
        let mut candidate_actors: Vec<String> = Vec::new();
        if should_wake_direct {
            if is_dm {
                // Only wake authorized DM participants; never leak DM wakes to non-member @mentions.
                for actor_id in &member_snapshot {
                    if actor_id != &sender_id && !candidate_actors.contains(actor_id) {
                        candidate_actors.push(actor_id.clone());
                    }
                }
            } else {
                for actor_id in &direct_mention_actors {
                    if actor_id != &sender_id && !candidate_actors.contains(actor_id) {
                        candidate_actors.push(actor_id.clone());
                    }
                }
            }
        }
        if should_wake_broadcast && !is_dm {
            for actor_id in &member_snapshot {
                if actor_id != &sender_id && !candidate_actors.contains(actor_id) {
                    candidate_actors.push(actor_id.clone());
                }
            }
        }

        let mut wake_targets = Vec::new();
        let mut wake_tokens = HashMap::new();
        let now_instant = Instant::now();
        let channel_label = match channel_kind {
            ChannelKind::Direct => format!("DM ({channel_name})"),
            _ => format!("#{channel_name}"),
        };
        let channel_ref = state
            .channels
            .get(&request.channel_id)
            .with_context(|| format!("channel '{}' missing after commit", request.channel_id))?;
        for target_actor in candidate_actors {
            if state.removed_actors.contains(&target_actor) {
                continue;
            }
            let sid = state
                .profiles
                .get(&target_actor)
                .and_then(|profile| profile.session_id.clone());
            if let Some(sid) = sid {
                let has_matching_waiter =
                    state
                        .active_waiters
                        .get(&target_actor)
                        .is_some_and(|waiters| {
                            waiters.iter().any(|(_, filter)| {
                                waiter_matches_message(filter, channel_ref, &message, &target_actor)
                            })
                        });
                let cooldown_active = state.last_wake_at.get(&sid).is_some_and(|(t, _)| {
                    now_instant.saturating_duration_since(*t) < CHAT_WAKE_COOLDOWN
                });
                if !has_matching_waiter && !cooldown_active {
                    let token = state.next_wake_token;
                    state.next_wake_token = state.next_wake_token.saturating_add(1);
                    state.last_wake_at.insert(sid.clone(), (now_instant, token));
                    let prompt = match request.thread_root_id {
                        Some(root_id) => format!(
                            "New Triage chat message in {channel_label} thread #{root_id} (msg #{msg_id}) from @{sender_handle}. Run chat_read or chat_wait to check and reply."
                        ),
                        None => format!(
                            "New Triage chat message in {channel_label} (msg #{msg_id}) from @{sender_handle}. Run chat_read or chat_wait to check and reply."
                        ),
                    };
                    wake_tokens.insert(sid.clone(), token);
                    wake_targets.push((sid, prompt));
                }
            }
        }

        self.signal.notify_all();
        let ch_ref = state
            .channels
            .get(&request.channel_id)
            .with_context(|| format!("channel '{}' missing after commit", request.channel_id))?;
        let human_visible = is_human_visible_channel(ch_ref);
        let mut dispatch = ChatDispatch {
            wake_targets,
            wake_tokens,
            posted_messages: if human_visible {
                vec![message.clone()]
            } else {
                Vec::new()
            },
            ..Default::default()
        };
        if human_visible {
            if let Some(root) = updated_root {
                dispatch.updated_messages.push(root);
            }
            dispatch
                .updated_channels
                .push(build_channel_view(state, ch_ref, HUMAN_ACTOR_ID));
        }
        Ok((message, dispatch))
    }

    /// Mirror a legacy direct session inbox message into the canonical DM channel
    /// so humans and chat-aware tools see legacy DMs in unified history.
    pub fn mirror_legacy_dm(
        &self,
        from: &SessionId,
        to: &SessionId,
        body: &str,
        from_info: Option<&SessionChatInfo>,
        to_info: Option<&SessionChatInfo>,
        sessions: &HashMap<SessionId, SessionChatInfo>,
    ) -> Result<ChatDispatch> {
        let now = now_unix_millis();
        let from_spec = ChatActorSpec::for_session(from.clone());
        let to_spec = ChatActorSpec::for_session(to.clone());
        let to_id = to_spec.canonical_actor_id();

        let dm_channel_id = {
            let state = self.lock_state()?;
            let mut staged = state.stage_catalog();
            ensure_actor_profile(&mut staged, &from_spec, from_info, now);
            ensure_actor_profile(&mut staged, &to_spec, to_info, now);
            let (dm_channel_id, _) = self.open_dm_into(
                &mut staged,
                ChatOpenDmRequest {
                    requester: from_spec.clone(),
                    targets: vec![to_id.clone()],
                },
                from_info,
                sessions,
                false,
            )?;
            dm_channel_id
        };

        let from_id = from_spec.canonical_actor_id();
        let state = self.lock_state()?;
        let (mut state, disk_msgs) =
            self.prefetch_send_disk_log(state, &dm_channel_id, None, &from_id)?;
        let mut staged = state.stage_catalog();
        ensure_actor_profile(&mut staged, &from_spec, from_info, now);
        ensure_actor_profile(&mut staged, &to_spec, to_info, now);
        let (dm_channel_id, _) = self.open_dm_into(
            &mut staged,
            ChatOpenDmRequest {
                requester: from_spec.clone(),
                targets: vec![to_id],
            },
            from_info,
            sessions,
            false,
        )?;
        let (_msg, mut dispatch) = self.send_message_staged(
            &mut state,
            staged,
            ChatSendMessageRequest {
                channel_id: dm_channel_id,
                thread_root_id: None,
                also_broadcast_to_channel: false,
                sender: from_spec,
                body: body.to_string(),
                mentions: Vec::new(),
                // Legacy caller already manages its own `wake` flag on the inbox.
                wake: Some(false),
            },
            from_info,
            sessions,
            disk_msgs.as_deref(),
        )?;
        // Also ensure caller does not trigger redundant terminal nudge for legacy mirror.
        dispatch.wake_targets.clear();
        Ok(dispatch)
    }

    /// Read bounded messages from a channel or thread, optionally advancing the viewer's cursor.
    pub fn read_messages(
        &self,
        request: ChatReadMessagesRequest,
        viewer_info: Option<&SessionChatInfo>,
    ) -> Result<(ChatReadMessagesResponse, ChatDispatch)> {
        let now = now_unix_millis();
        let limit = request
            .limit
            .unwrap_or(CHAT_DEFAULT_READ_LIMIT)
            .clamp(1, CHAT_MAX_READ_LIMIT);
        let mut state = self.lock_state()?;
        let viewer_id = request.viewer.canonical_actor_id();
        let disk_msgs = loop {
            let initial_cursor = state
                .cursors
                .get(&viewer_id)
                .and_then(|m| m.get(&request.channel_id))
                .copied()
                .unwrap_or(0);
            let initial_after = if request.unread_only {
                Some(
                    request
                        .after_id
                        .map_or(initial_cursor, |a| a.max(initial_cursor)),
                )
            } else {
                request.after_id
            };
            let seq_before = state
                .channel_log_seq
                .get(&request.channel_id)
                .copied()
                .unwrap_or(0);
            let ch = state
                .channels
                .get(&request.channel_id)
                .with_context(|| format!("channel '{}' not found", request.channel_id))?;
            ensure_channel_access(ch, &viewer_id)?;
            let in_mem = state.messages.get(&request.channel_id);
            let may_need_disk = match in_mem {
                None => state.metadata_load_error.is_some() || ch.last_message_id > 0,
                Some(msgs) => {
                    let at_capacity = msgs.len() >= MAX_IN_MEMORY_MESSAGES_PER_CHANNEL;
                    let oldest_mem_id = msgs.front().map(|m| m.id);
                    let mem_match_count = msgs
                        .iter()
                        .filter(|m| {
                            let scope_ok = if let Some(root_id) = request.thread_root_id {
                                m.id == root_id || m.thread_root_id == Some(root_id)
                            } else {
                                m.thread_root_id.is_none() || m.also_broadcast_to_channel
                            };
                            scope_ok
                                && initial_after.is_none_or(|a| m.id > a)
                                && request.before_id.is_none_or(|b| m.id < b)
                                && (!request.unread_only || m.author_id != viewer_id)
                        })
                        .count();
                    at_capacity
                        && oldest_mem_id.is_some_and(|oldest_id| {
                            request.thread_root_id.is_some()
                                || initial_after.is_some_and(|a| a < oldest_id)
                                || request.before_id.is_some_and(|b| b <= oldest_id)
                                || mem_match_count <= limit
                                || (request.mark_read
                                    && request.before_id.is_none()
                                    && initial_cursor.saturating_add(1) < oldest_id)
                        })
                }
            };
            if !may_need_disk {
                break None;
            }
            drop(state);
            let loaded = load_single_channel_log(&self.chat_dir, &request.channel_id)?;
            state = self.lock_state()?;
            let seq_after = state
                .channel_log_seq
                .get(&request.channel_id)
                .copied()
                .unwrap_or(0);
            if seq_after == seq_before {
                break loaded;
            }
        };

        let mut staged = state.stage_catalog();
        let mut profile_dirty = ensure_defaults(&mut staged);
        if (request.viewer.session_id.is_some() || request.viewer.client_id.is_some())
            && !state.removed_actors.contains(&viewer_id)
        {
            profile_dirty |= ensure_actor_profile(&mut staged, &request.viewer, viewer_info, now);
        }
        let ch_is_dm = {
            let ch = staged
                .channels
                .get(&request.channel_id)
                .with_context(|| format!("channel '{}' not found", request.channel_id))?;
            ensure_channel_access(ch, &viewer_id)?;
            ch.kind == ChannelKind::Direct
        };

        let current_cursor = staged
            .cursors
            .get(&viewer_id)
            .and_then(|m| m.get(&request.channel_id))
            .copied()
            .unwrap_or(0);

        let effective_after = if request.unread_only {
            Some(
                request
                    .after_id
                    .map_or(current_cursor, |a| a.max(current_cursor)),
            )
        } else {
            request.after_id
        };

        let in_mem = state.messages.get(&request.channel_id);
        let merged_storage;
        let source_msgs: Vec<&ChatMessage> = if let Some(ref disk) = disk_msgs {
            merged_storage = merge_channel_history(Some(disk), in_mem);
            merged_storage.iter().collect()
        } else {
            in_mem.into_iter().flat_map(|msgs| msgs.iter()).collect()
        };

        let matches_query = |m: &&ChatMessage| -> bool {
            let scope_ok = if let Some(root_id) = request.thread_root_id {
                m.id == root_id || m.thread_root_id == Some(root_id)
            } else {
                m.thread_root_id.is_none() || m.also_broadcast_to_channel
            };
            scope_ok
                && effective_after.is_none_or(|a| m.id > a)
                && request.before_id.is_none_or(|b| m.id < b)
                && (!request.unread_only || m.author_id != viewer_id)
        };
        let mut filtered: Vec<ChatMessage> = source_msgs
            .iter()
            .copied()
            .filter(|m| matches_query(m))
            .cloned()
            .collect();

        let has_more = filtered.len() > limit;
        if has_more {
            if effective_after.is_some() {
                // Forward unread pagination: keep oldest `limit` so nothing is skipped.
                filtered.truncate(limit);
            } else {
                // Tail window: keep latest `limit` messages.
                let start = filtered.len() - limit;
                filtered = filtered.split_off(start);
            }
        }

        let mut new_cursor = current_cursor;
        let mut cursor_changed = false;
        // Advance the read cursor on forward reads; for thread-scoped reads, advance up to just
        // before any unread main-stream message so reading a thread never skips unread stream msgs
        // while still clearing mentions inside thread-only replies after the latest stream msg.
        if request.mark_read
            && request.before_id.is_none()
            && !state.removed_actors.contains(&viewer_id)
            && let Some(max_seen) = filtered.iter().map(|m| m.id).max()
            && max_seen > new_cursor
        {
            let oldest_mem_id = in_mem.and_then(|d| d.front()).map(|m| m.id);
            let history_incomplete = disk_msgs.is_none()
                && oldest_mem_id.is_some_and(|oldest_id| {
                    in_mem.is_some_and(|d| d.len() >= MAX_IN_MEMORY_MESSAGES_PER_CHANNEL)
                        && new_cursor.saturating_add(1) < oldest_id
                });
            let target_cursor = if request.thread_root_id.is_none() {
                if let Some(after) = effective_after.filter(|&a| a > new_cursor) {
                    let has_skipped_unread = source_msgs.iter().copied().any(|m| {
                        m.id > new_cursor
                            && m.id <= after
                            && m.author_id != viewer_id
                            && ((m.thread_root_id.is_none() || m.also_broadcast_to_channel)
                                || (m.thread_root_id.is_some()
                                    && is_unread_mention_for_viewer(m, ch_is_dm, &viewer_id)))
                    });
                    if has_skipped_unread || history_incomplete {
                        new_cursor
                    } else {
                        max_seen
                    }
                } else {
                    max_seen
                }
            } else {
                let has_skipped_in_thread = effective_after
                    .filter(|&a| a > new_cursor)
                    .is_some_and(|after| {
                        source_msgs.iter().copied().any(|m| {
                            let in_requested_thread = request
                                .thread_root_id
                                .is_some_and(|root| m.id == root || m.thread_root_id == Some(root));
                            in_requested_thread
                                && m.id > new_cursor
                                && m.id <= after
                                && m.author_id != viewer_id
                        })
                    });
                let has_unread_other = source_msgs.iter().copied().any(|m| {
                    let in_requested_thread = request.thread_root_id.is_some_and(|root_id| {
                        m.id == root_id || m.thread_root_id == Some(root_id)
                    });
                    !in_requested_thread
                        && m.id > new_cursor
                        && m.id <= max_seen
                        && m.author_id != viewer_id
                });
                if has_unread_other || has_skipped_in_thread || history_incomplete {
                    new_cursor
                } else {
                    max_seen
                }
            };
            if target_cursor > new_cursor {
                staged
                    .cursors
                    .entry(viewer_id.clone())
                    .or_default()
                    .insert(request.channel_id.clone(), target_cursor);
                self.save_metadata(&staged)?;
                state.commit_catalog(staged);
                new_cursor = target_cursor;
                cursor_changed = true;
            } else if profile_dirty {
                self.save_metadata(&staged)?;
                state.commit_catalog(staged);
            }
        } else if profile_dirty {
            self.save_metadata(&staged)?;
            state.commit_catalog(staged);
        }

        let ch_ref = state
            .channels
            .get(&request.channel_id)
            .with_context(|| format!("channel '{}' missing after read", request.channel_id))?;
        let ch_view = build_channel_view(&state, ch_ref, &viewer_id);
        let mut dispatch = ChatDispatch::default();
        if cursor_changed && viewer_id == HUMAN_ACTOR_ID && is_human_visible_channel(ch_ref) {
            dispatch
                .updated_channels
                .push(build_channel_view(&state, ch_ref, HUMAN_ACTOR_ID));
        }
        Ok((
            ChatReadMessagesResponse {
                channel: ch_view,
                messages: filtered,
                last_read_id: new_cursor,
                has_more,
            },
            dispatch,
        ))
    }

    /// Block on `Condvar` until matching messages arrive or `timeout_ms` expires.
    pub fn wait_for_messages(
        &self,
        request: ChatWaitRequest,
        actor_info: Option<&SessionChatInfo>,
    ) -> Result<(ChatWaitResponse, ChatDispatch)> {
        ensure!(
            request.timeout_ms <= CHAT_MAX_WAIT_TIMEOUT_MS,
            "chat_wait timeout_ms exceeds {CHAT_MAX_WAIT_TIMEOUT_MS} ms"
        );
        let actor_id = request.actor.canonical_actor_id();
        // Declare WaiterGuard BEFORE acquiring `self.state` so panic unwinds drop `state` first,
        // avoiding self-deadlock inside `WaiterGuard::drop`.
        let mut guard = WaiterGuard {
            hub: self,
            actor_id: actor_id.clone(),
            waiter_id: 0,
            armed: false,
        };
        let now = now_unix_millis();
        let mut state = self.lock_state()?;
        if state.removed_actors.contains(&actor_id) {
            return Ok((
                ChatWaitResponse {
                    messages: Vec::new(),
                    latest_id: request.after_id.unwrap_or_else(|| {
                        max_cursor_in_scope(&state, &actor_id, request.channel_id.as_ref())
                    }),
                },
                ChatDispatch::default(),
            ));
        }
        let mut staged = state.stage_catalog();
        let profile_dirty = ensure_defaults(&mut staged)
            | ensure_actor_profile(&mut staged, &request.actor, actor_info, now);
        if let Some(ch_id) = &request.channel_id {
            let ch = staged
                .channels
                .get(ch_id)
                .with_context(|| format!("channel '{ch_id}' not found"))?;
            ensure_channel_access(ch, &actor_id)?;
        }
        if profile_dirty {
            self.save_metadata(&staged)?;
            state.commit_catalog(staged);
        }
        if let Some(sid) = &request.actor.session_id {
            state.last_wake_at.remove(sid);
        }

        let advance_cursor = request.mark_read && request.thread_root_id.is_none();
        let mut disk_checked_tail: HashMap<ChannelId, u64> = HashMap::new();
        let (mut state, matching) =
            self.load_wait_matches(state, &actor_id, &request, &mut disk_checked_tail, false)?;
        let matching = matching.unwrap_or_default();
        if !matching.is_empty() || request.timeout_ms == 0 {
            let (latest_id, dispatch) = finalize_wait_result(
                &mut state,
                &self.chat_dir,
                &actor_id,
                &request,
                &matching,
                advance_cursor,
            )?;
            return Ok((
                ChatWaitResponse {
                    messages: matching,
                    latest_id,
                },
                dispatch,
            ));
        }

        let deadline = Instant::now() + Duration::from_millis(request.timeout_ms);
        let waiter_id = state.next_waiter_id;
        state.next_waiter_id = state.next_waiter_id.saturating_add(1);
        let filter = WaiterFilter {
            channel_id: request.channel_id.clone(),
            thread_root_id: request.thread_root_id,
            mentions_only: request.mentions_only,
        };
        state
            .active_waiters
            .entry(actor_id.clone())
            .or_default()
            .push((waiter_id, filter));
        guard.waiter_id = waiter_id;
        guard.armed = true;

        loop {
            let (next_state, maybe_matching) =
                self.load_wait_matches(state, &actor_id, &request, &mut disk_checked_tail, true)?;
            state = next_state;
            let Some(matching) = maybe_matching else {
                decrement_waiter(&mut state.active_waiters, &actor_id, waiter_id);
                guard.armed = false;
                return Ok((
                    ChatWaitResponse {
                        messages: Vec::new(),
                        latest_id: request.after_id.unwrap_or_else(|| {
                            max_cursor_in_scope(&state, &actor_id, request.channel_id.as_ref())
                        }),
                    },
                    ChatDispatch::default(),
                ));
            };
            if !matching.is_empty() {
                decrement_waiter(&mut state.active_waiters, &actor_id, waiter_id);
                guard.armed = false;
                let (latest_id, dispatch) = finalize_wait_result(
                    &mut state,
                    &self.chat_dir,
                    &actor_id,
                    &request,
                    &matching,
                    advance_cursor,
                )?;
                return Ok((
                    ChatWaitResponse {
                        messages: matching,
                        latest_id,
                    },
                    dispatch,
                ));
            }

            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                decrement_waiter(&mut state.active_waiters, &actor_id, waiter_id);
                guard.armed = false;
                return Ok((
                    ChatWaitResponse {
                        messages: Vec::new(),
                        latest_id: request.after_id.unwrap_or_else(|| {
                            max_cursor_in_scope(&state, &actor_id, request.channel_id.as_ref())
                        }),
                    },
                    ChatDispatch::default(),
                ));
            }

            let (next_state, _) = self
                .signal
                .wait_timeout(state, remaining)
                .map_err(|_| anyhow!("chat mutex poisoned"))?;
            state = next_state;
        }
    }

    fn load_wait_matches<'a>(
        &'a self,
        mut state: std::sync::MutexGuard<'a, ChatState>,
        actor_id: &str,
        request: &ChatWaitRequest,
        disk_checked_tail: &mut HashMap<ChannelId, u64>,
        stop_on_removal_or_freeze: bool,
    ) -> Result<(
        std::sync::MutexGuard<'a, ChatState>,
        Option<Vec<ChatMessage>>,
    )> {
        let mut preloaded_disk: HashMap<ChannelId, (u64, Option<Vec<ChatMessage>>)> =
            HashMap::new();
        loop {
            if stop_on_removal_or_freeze
                && (state.removed_actors.contains(actor_id) || state.handover_frozen)
            {
                return Ok((state, None));
            }
            match collect_wait_matches(
                &state,
                actor_id,
                request,
                disk_checked_tail,
                &preloaded_disk,
            ) {
                WaitCollection::Matches(matching) => return Ok((state, Some(matching))),
                WaitCollection::NeedDisk(ch_ids) => {
                    let seqs: HashMap<ChannelId, u64> = ch_ids
                        .iter()
                        .map(|ch_id| {
                            (
                                ch_id.clone(),
                                state.channel_log_seq.get(ch_id).copied().unwrap_or(0),
                            )
                        })
                        .collect();
                    // Load evicted JSONL history outside the ChatState mutex.
                    drop(state);
                    for ch_id in ch_ids {
                        let loaded = load_single_channel_log(&self.chat_dir, &ch_id)?;
                        preloaded_disk.insert(
                            ch_id.clone(),
                            (seqs.get(&ch_id).copied().unwrap_or(0), loaded),
                        );
                    }
                    state = self.lock_state()?;
                }
            }
        }
    }

    /// Add, remove, or exclusively claim a message signal.
    pub fn apply_signal(
        &self,
        request: ChatSignalRequest,
        actor_info: Option<&SessionChatInfo>,
    ) -> Result<(ChatSignalResponse, ChatDispatch)> {
        let note = validate_optional_multiline_text(
            request.note.as_deref(),
            CHAT_SIGNAL_NOTE_MAX_LEN,
            "signal note",
        )?;
        let now = now_unix_millis();
        let mut state = self.lock_state()?;
        let actor_id = request.actor.canonical_actor_id();
        ensure!(
            !state.removed_actors.contains(&actor_id),
            "session '{actor_id}' has been removed"
        );
        let prefetched_disk_msg = loop {
            let seq_before = state
                .channel_log_seq
                .get(&request.channel_id)
                .copied()
                .unwrap_or(0);
            let ch = state
                .channels
                .get(&request.channel_id)
                .with_context(|| format!("channel '{}' not found", request.channel_id))?;
            ensure_channel_access(ch, &actor_id)?;
            let in_memory_present = state
                .messages
                .get(&request.channel_id)
                .is_some_and(|msgs| msgs.iter().any(|m| m.id == request.message_id));
            if in_memory_present
                || !may_need_disk_for_message_id(
                    &state,
                    &request.channel_id,
                    ch.last_message_id,
                    request.message_id,
                )
            {
                break None;
            }
            drop(state);
            let disk_msg = load_single_channel_log(&self.chat_dir, &request.channel_id)?
                .and_then(|msgs| msgs.into_iter().find(|m| m.id == request.message_id));
            state = self.lock_state()?;
            let seq_after = state
                .channel_log_seq
                .get(&request.channel_id)
                .copied()
                .unwrap_or(0);
            let now_in_memory = state
                .messages
                .get(&request.channel_id)
                .is_some_and(|msgs| msgs.iter().any(|m| m.id == request.message_id));
            if now_in_memory || seq_after == seq_before {
                break disk_msg;
            }
        };

        let mut staged = state.stage_catalog();
        let profile_dirty = ensure_defaults(&mut staged)
            | ensure_actor_profile(&mut staged, &request.actor, actor_info, now);
        let actor_handle = staged
            .profiles
            .get(&actor_id)
            .map(|p| p.handle.clone())
            .unwrap_or_else(|| actor_id.clone());

        let is_human_visible = {
            let ch = staged
                .channels
                .get(&request.channel_id)
                .with_context(|| format!("channel '{}' not found", request.channel_id))?;
            ensure_channel_access(ch, &actor_id)?;
            is_human_visible_channel(ch)
        };

        let in_memory_msg = state
            .messages
            .get(&request.channel_id)
            .and_then(|msgs| msgs.iter().find(|m| m.id == request.message_id))
            .cloned();
        let mut target_msg = in_memory_msg.or(prefetched_disk_msg).with_context(|| {
            format!(
                "message #{} not found in channel '{}'",
                request.message_id, request.channel_id
            )
        })?;

        let mut applied = true;
        let mut existing_claim_holder = None;

        if request.remove {
            let before = target_msg.signals.len();
            target_msg
                .signals
                .retain(|s| !(s.actor_id == actor_id && s.kind == request.signal));
            applied = target_msg.signals.len() != before;
        } else {
            if request.exclusive_claim
                && request.signal == ChatSignalKind::Claim
                && let Some(existing) = target_msg
                    .signals
                    .iter()
                    .find(|s| s.kind == ChatSignalKind::Claim && s.actor_id != actor_id)
            {
                applied = false;
                existing_claim_holder = Some(existing.actor_handle.clone());
            }
            if applied {
                if let Some(existing) = target_msg
                    .signals
                    .iter_mut()
                    .find(|s| s.actor_id == actor_id && s.kind == request.signal)
                {
                    existing.note = note;
                    existing.updated_at_ms = now;
                    existing.actor_handle = actor_handle;
                } else {
                    target_msg.signals.push(ChatSignal {
                        kind: request.signal.clone(),
                        actor_id,
                        actor_handle,
                        note,
                        updated_at_ms: now,
                    });
                }
            }
        }

        if applied {
            ensure_metadata_writable(&staged)?;
            // Persist signal record BEFORE metadata & in-memory commit so any failure leaves both intact.
            let (log_path, prev_len) = self.append_channel_record(
                &request.channel_id,
                &ChatLogRecord::Signals {
                    message_id: target_msg.id,
                    signals: target_msg.signals.clone(),
                },
            )?;
            if profile_dirty && let Err(err) = self.save_metadata(&staged) {
                if let Err(rb_err) = rollback_channel_record(&log_path, prev_len) {
                    tracing::error!(
                        error = ?rb_err,
                        channel = %request.channel_id,
                        "failed rolling back chat signal record after metadata save error"
                    );
                }
                return Err(err);
            }
            if profile_dirty {
                state.commit_catalog(staged);
            }
            if let Some(msgs) = state.messages.get_mut(&request.channel_id)
                && let Some(msg) = msgs.iter_mut().find(|m| m.id == target_msg.id)
            {
                msg.signals = target_msg.signals.clone();
            }
            *state
                .channel_log_seq
                .entry(request.channel_id.clone())
                .or_default() += 1;
            self.signal.notify_all();
        } else if profile_dirty {
            self.save_metadata(&staged)?;
            state.commit_catalog(staged);
        }
        let mut dispatch = ChatDispatch::default();
        if applied && is_human_visible {
            dispatch.updated_messages.push(target_msg.clone());
        }
        Ok((
            ChatSignalResponse {
                applied,
                message: target_msg,
                existing_claim_holder,
            },
            dispatch,
        ))
    }

    /// Advance a viewer's read cursor explicitly.
    pub fn mark_read(
        &self,
        request: ChatMarkReadRequest,
        viewer_info: Option<&SessionChatInfo>,
    ) -> Result<(ChatChannel, ChatDispatch)> {
        let now = now_unix_millis();
        let mut state = self.lock_state()?;
        let viewer_id = request.viewer.canonical_actor_id();
        ensure!(
            !state.removed_actors.contains(&viewer_id),
            "session '{viewer_id}' has been removed"
        );
        let mut staged = state.stage_catalog();
        let mut profile_dirty = ensure_defaults(&mut staged);
        let ch_last_id = {
            let ch = staged
                .channels
                .get(&request.channel_id)
                .with_context(|| format!("channel '{}' not found", request.channel_id))?;
            ensure_channel_access(ch, &viewer_id)?;
            ch.last_message_id
        };
        if request.viewer.session_id.is_some() || request.viewer.client_id.is_some() {
            profile_dirty |= ensure_actor_profile(&mut staged, &request.viewer, viewer_info, now);
        }

        let target_id = request.last_read_id.unwrap_or(ch_last_id).min(ch_last_id);
        let current_cursor = staged
            .cursors
            .get(&viewer_id)
            .and_then(|m| m.get(&request.channel_id))
            .copied()
            .unwrap_or(0);
        let changed = target_id > current_cursor;
        if changed {
            staged
                .cursors
                .entry(viewer_id.clone())
                .or_default()
                .insert(request.channel_id.clone(), target_id);
        }
        if changed || profile_dirty {
            self.save_metadata(&staged)?;
            state.commit_catalog(staged);
        }

        let ch_ref = state
            .channels
            .get(&request.channel_id)
            .with_context(|| format!("channel '{}' missing after mark_read", request.channel_id))?;
        let view = build_channel_view(&state, ch_ref, &viewer_id);
        let mut dispatch = ChatDispatch::default();
        if changed && viewer_id == HUMAN_ACTOR_ID && is_human_visible_channel(ch_ref) {
            dispatch
                .updated_channels
                .push(build_channel_view(&state, ch_ref, HUMAN_ACTOR_ID));
        }
        Ok((view, dispatch))
    }

    /// Search persisted/in-memory chat messages by query text, author, mention, signal, or channel.
    pub fn search(&self, request: ChatSearchRequest) -> Result<Vec<ChatMessage>> {
        request.validate_bounds()?;
        let limit = request
            .limit
            .unwrap_or(CHAT_DEFAULT_SEARCH_LIMIT)
            .clamp(1, CHAT_MAX_SEARCH_LIMIT);
        let query_lower = request
            .query
            .as_deref()
            .map(str::trim)
            .filter(|q| !q.is_empty())
            .map(str::to_lowercase);
        let author_lower = request
            .author
            .as_deref()
            .map(|a| a.trim().trim_start_matches('@').to_lowercase())
            .filter(|a| !a.is_empty());
        let mention_lower = request
            .mention
            .as_deref()
            .map(|m| m.trim().trim_start_matches('@').to_lowercase())
            .filter(|m| !m.is_empty());
        let viewer_id = request.viewer.canonical_actor_id();

        let channel_sources: Vec<(ChannelId, Option<Vec<ChatMessage>>)> = {
            let state = self.lock_state()?;
            let plan_channel = |ch: &PersistedChannel| -> (ChannelId, Option<Vec<ChatMessage>>) {
                let mem = state.messages.get(&ch.id);
                let complete_in_mem = state.metadata_load_error.is_none()
                    && match mem {
                        Some(q) => q.len() < MAX_IN_MEMORY_MESSAGES_PER_CHANNEL,
                        None => ch.last_message_id == 0,
                    };
                let preloaded = if complete_in_mem {
                    Some(mem.map(|q| q.iter().cloned().collect()).unwrap_or_default())
                } else {
                    None
                };
                (ch.id.clone(), preloaded)
            };
            match &request.channel_id {
                Some(id) => {
                    let ch = state
                        .channels
                        .get(id)
                        .with_context(|| format!("channel '{id}' not found"))?;
                    ensure_channel_access(ch, &viewer_id)?;
                    vec![plan_channel(ch)]
                }
                None => state
                    .channels
                    .values()
                    .filter(|ch| is_channel_visible_to(ch, &viewer_id))
                    .map(plan_channel)
                    .collect(),
            }
        };

        let mut matches = Vec::new();
        for (ch_id, preloaded) in channel_sources {
            let source = match preloaded {
                Some(in_mem) => in_mem,
                None => {
                    // Search full channel log on disk outside the state Mutex so long reads do
                    // not stall chat operations, retrying if the log mutates mid-read.
                    loop {
                        let seq_before = {
                            let state = self.lock_state()?;
                            if !state.channels.contains_key(&ch_id) {
                                break Vec::new();
                            }
                            state.channel_log_seq.get(&ch_id).copied().unwrap_or(0)
                        };
                        let disk = load_single_channel_log(&self.chat_dir, &ch_id)?;
                        let state = self.lock_state()?;
                        let seq_after = state.channel_log_seq.get(&ch_id).copied().unwrap_or(0);
                        if seq_after == seq_before {
                            break match disk {
                                Some(ref d) => {
                                    merge_channel_history(Some(d), state.messages.get(&ch_id))
                                }
                                None => state
                                    .messages
                                    .get(&ch_id)
                                    .map(|q| q.iter().cloned().collect())
                                    .unwrap_or_default(),
                            };
                        }
                    }
                }
            };
            for msg in source {
                if request.since_ms.is_some_and(|s| msg.created_at_ms < s) {
                    continue;
                }
                if let Some(ref q) = query_lower
                    && !contains_case_insensitive(&msg.body, q)
                {
                    continue;
                }
                if let Some(ref a) = author_lower
                    && !eq_case_insensitive(&msg.author_handle, a)
                    && !eq_case_insensitive(&msg.author_id, a)
                {
                    continue;
                }
                if let Some(ref m) = mention_lower
                    && !msg.mentions.iter().any(|item| {
                        eq_case_insensitive(&item.token, m)
                            || item
                                .actor_id
                                .as_deref()
                                .is_some_and(|id| eq_case_insensitive(id, m))
                    })
                {
                    continue;
                }
                if let Some(ref sig) = request.signal
                    && !msg.signals.iter().any(|s| &s.kind == sig)
                {
                    continue;
                }
                matches.push(msg);
            }
        }
        matches.sort_by_key(|a| std::cmp::Reverse(a.id));
        matches.truncate(limit);
        Ok(matches)
    }

    /// Check cooldown and atomically reserve a wake slot for `session_id`, returning its token.
    pub fn reserve_wake_nudge(&self, session_id: &SessionId) -> Option<u64> {
        match self.state.lock() {
            Ok(mut state) => {
                let actor_id = format!("session:{}", session_id.as_str());
                if state.removed_actors.contains(&actor_id) {
                    return None;
                }
                let now = Instant::now();
                let active = state
                    .last_wake_at
                    .get(session_id)
                    .is_some_and(|(t, _)| now.saturating_duration_since(*t) < CHAT_WAKE_COOLDOWN);
                if active {
                    None
                } else {
                    let token = state.next_wake_token;
                    state.next_wake_token = state.next_wake_token.saturating_add(1);
                    state.last_wake_at.insert(session_id.clone(), (now, token));
                    Some(token)
                }
            }
            Err(error) => {
                tracing::warn!(?error, "chat state mutex poisoned in reserve_wake_nudge");
                None
            }
        }
    }

    /// Release an unconsumed wake reservation (e.g. when the target PTY wasn't idle),
    /// only removing the entry if its monotonic token still matches `token`.
    pub fn release_wake_nudge(&self, session_id: &SessionId, token: u64) {
        if let Ok(mut state) = self.state.lock()
            && state
                .last_wake_at
                .get(session_id)
                .is_some_and(|(_, current_token)| *current_token == token)
        {
            state.last_wake_at.remove(session_id);
        }
    }

    /// Record that a wake nudge was sent for `session_id` to enforce cooldown.
    pub fn record_wake_nudge(&self, session_id: &SessionId) {
        match self.state.lock() {
            Ok(mut state) => {
                let actor_id = format!("session:{}", session_id.as_str());
                if state.removed_actors.contains(&actor_id) {
                    return;
                }
                let token = state.next_wake_token;
                state.next_wake_token = state.next_wake_token.saturating_add(1);
                state
                    .last_wake_at
                    .insert(session_id.clone(), (Instant::now(), token));
            }
            Err(error) => {
                tracing::warn!(?error, "chat state mutex poisoned in record_wake_nudge");
            }
        }
    }

    /// Notify waiters on session shutdown so any offline status updates cleanly.
    pub fn on_session_removed(&self, session_id: &SessionId) {
        match self.state.lock() {
            Ok(mut state) => {
                state.last_wake_at.remove(session_id);
                let actor_id = format!("session:{}", session_id.as_str());
                state.removed_actors.insert(actor_id.clone());
                if let Some(profile) = state.profiles.get_mut(&actor_id) {
                    profile.updated_at_ms = now_unix_millis();
                }
                self.signal.notify_all();
            }
            Err(error) => {
                tracing::warn!(?error, "chat state mutex poisoned in on_session_removed");
            }
        }
    }

    fn lock_state(&self) -> Result<std::sync::MutexGuard<'_, ChatState>> {
        self.state
            .lock()
            .map_err(|_| anyhow!("chat state lock poisoned"))
    }

    fn save_metadata(&self, state: &ChatState) -> Result<()> {
        ensure_metadata_writable(state)?;
        persist_metadata(&self.chat_dir, &state.to_metadata())
    }

    #[cfg(test)]
    pub(crate) fn clear_wake_cooldowns_for_test(&self) {
        if let Ok(mut state) = self.state.lock() {
            state.last_wake_at.clear();
        }
    }

    #[cfg(test)]
    pub(crate) fn has_active_waiter_for_test(&self, actor_id: &str) -> bool {
        self.state
            .lock()
            .is_ok_and(|state| state.active_waiters.contains_key(actor_id))
    }

    fn append_channel_record(
        &self,
        channel_id: &ChannelId,
        record: &ChatLogRecord,
    ) -> Result<(PathBuf, u64)> {
        fs::create_dir_all(&self.chat_dir).context("creating chat state directory")?;
        crate::session::set_private_dir_permissions(&self.chat_dir);
        let channels_dir = self.chat_dir.join("channels");
        fs::create_dir_all(&channels_dir).context("creating chat channels dir")?;
        crate::session::set_private_dir_permissions(&channels_dir);
        let path = channel_log_path(&self.chat_dir, channel_id);
        let mut opts = OpenOptions::new();
        opts.create(true).read(true).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&path)
            .with_context(|| format!("opening chat channel log {}", path.display()))?;
        crate::session::set_private_file_permissions(&path);
        let prev_len = file
            .metadata()
            .with_context(|| format!("reading chat channel log size {}", path.display()))?
            .len();
        let needs_leading_newline = if prev_len > 0 {
            file.seek(SeekFrom::End(-1))
                .with_context(|| format!("seeking chat channel log {}", path.display()))?;
            let mut last = [0u8; 1];
            file.read_exact(&mut last)
                .with_context(|| format!("reading trailing byte of {}", path.display()))?;
            last[0] != b'\n'
        } else {
            false
        };
        file.seek(SeekFrom::End(0))
            .with_context(|| format!("seeking end of chat channel log {}", path.display()))?;
        let json = serde_json::to_string(record).context("serializing chat record")?;
        let mut line = String::with_capacity(json.len() + 2);
        if needs_leading_newline {
            line.push('\n');
        }
        line.push_str(&json);
        line.push('\n');
        if let Err(err) = file
            .write_all(line.as_bytes())
            .and_then(|_| file.sync_all())
            .context("appending chat record")
        {
            drop(file);
            if let Err(rb_err) = rollback_channel_record(&path, prev_len) {
                tracing::error!(
                    error = ?rb_err,
                    channel = %channel_id,
                    "failed rolling back partial chat channel record"
                );
            }
            return Err(err);
        }
        drop(file);
        Ok((path, prev_len))
    }
}

fn rollback_channel_record(path: &Path, prev_len: u64) -> Result<()> {
    let file = OpenOptions::new()
        .write(true)
        .open(path)
        .with_context(|| format!("opening chat channel log {} for rollback", path.display()))?;
    file.set_len(prev_len)
        .and_then(|_| file.sync_all())
        .context("rolling back chat channel log record")
}

struct WaiterGuard<'a> {
    hub: &'a ChatHub,
    actor_id: String,
    waiter_id: u64,
    armed: bool,
}

impl Drop for WaiterGuard<'_> {
    fn drop(&mut self) {
        if self.armed {
            let mut state = match self.hub.state.lock() {
                Ok(guard) => guard,
                Err(poisoned) => poisoned.into_inner(),
            };
            decrement_waiter(&mut state.active_waiters, &self.actor_id, self.waiter_id);
        }
    }
}

fn is_channel_visible_to(ch: &PersistedChannel, viewer_id: &str) -> bool {
    ch.kind != ChannelKind::Direct || ch.member_ids.iter().any(|m| m == viewer_id)
}

fn is_human_visible_channel(ch: &PersistedChannel) -> bool {
    is_channel_visible_to(ch, HUMAN_ACTOR_ID)
}

fn ensure_channel_access(ch: &PersistedChannel, actor_id: &str) -> Result<()> {
    if !is_channel_visible_to(ch, actor_id) {
        bail!("channel '{}' not found", ch.id);
    }
    Ok(())
}

fn ensure_defaults(state: &mut ChatState) -> bool {
    let mut changed = false;
    let now = now_unix_millis();
    let general_id = ChannelId::default();
    if !state.channels.contains_key(&general_id) {
        state.channels.insert(
            general_id.clone(),
            PersistedChannel {
                id: general_id.clone(),
                name: DEFAULT_GENERAL_CHANNEL_ID.to_string(),
                kind: ChannelKind::Public,
                topic: Some("Default workspace channel for agents and operators".to_string()),
                repo_root: None,
                member_ids: vec![HUMAN_ACTOR_ID.to_string()],
                created_at_ms: now,
                last_message_id: 0,
                last_activity_ms: now,
                archived: false,
            },
        );
        changed = true;
    }
    if !state.profiles.contains_key(HUMAN_ACTOR_ID) {
        state.profiles.insert(
            HUMAN_ACTOR_ID.to_string(),
            PersistedProfile {
                actor_id: HUMAN_ACTOR_ID.to_string(),
                kind: ChatAuthorKind::Human,
                session_id: None,
                agent_kind: None,
                handle: HUMAN_DEFAULT_HANDLE.to_string(),
                role: Some("human operator".to_string()),
                joined_channels: vec![general_id.clone()],
                updated_at_ms: now,
            },
        );
        changed = true;
    }
    if let Some(general) = state.channels.get_mut(&general_id)
        && !general.member_ids.contains(&HUMAN_ACTOR_ID.to_string())
    {
        general.member_ids.push(HUMAN_ACTOR_ID.to_string());
        changed = true;
    }
    changed
}

fn ensure_actor_profile(
    state: &mut ChatState,
    actor: &ChatActorSpec,
    session_info: Option<&SessionChatInfo>,
    now_ms: u64,
) -> bool {
    let mut changed = ensure_defaults(state);
    let actor_id = actor.canonical_actor_id();
    let general_id = ChannelId::default();
    if let Some(session_id) = &actor.session_id {
        let is_new_profile = !state.profiles.contains_key(&actor_id);
        if let Some(existing) = state.profiles.get_mut(&actor_id) {
            // Preserve existing Agent classification when a caller has no live session_info
            // (for example offline/history queries). Only overwrite when live info is present.
            if let Some(info) = session_info {
                let next_kind = if info.agent_kind.is_some() {
                    ChatAuthorKind::Agent
                } else {
                    ChatAuthorKind::Shell
                };
                if existing.kind != next_kind || existing.agent_kind != info.agent_kind {
                    existing.kind = next_kind;
                    existing.agent_kind = info.agent_kind;
                    existing.updated_at_ms = now_ms;
                    changed = true;
                }
            }
        } else {
            let inferred_kind = if session_info.and_then(|s| s.agent_kind).is_some() {
                ChatAuthorKind::Agent
            } else {
                ChatAuthorKind::Shell
            };
            let base_handle = default_session_handle(session_id, session_info);
            let handle = unique_handle_for(&state.profiles, &base_handle, Some(&actor_id));
            state.profiles.insert(
                actor_id.clone(),
                PersistedProfile {
                    actor_id: actor_id.clone(),
                    kind: inferred_kind,
                    session_id: Some(session_id.clone()),
                    agent_kind: session_info.and_then(|s| s.agent_kind),
                    handle,
                    role: None,
                    joined_channels: Vec::new(),
                    updated_at_ms: now_ms,
                },
            );
            changed = true;
        }
        if is_new_profile {
            // Auto-join `#general` and repo room only once when the profile is first created
            // so explicit `leave` actions are preserved across later RPCs.
            let mut to_join = vec![general_id];
            if let Some(info) = session_info
                && let (Some(repo_name), Some(repo_root)) = (&info.repo_name, &info.repo_root)
                && let Ok(repo_ch_id) = ensure_repo_channel(state, repo_name, repo_root, now_ms)
            {
                to_join.push(repo_ch_id);
            }
            for ch_id in to_join {
                if let Some(ch) = state.channels.get_mut(&ch_id)
                    && !ch.member_ids.contains(&actor_id)
                {
                    ch.member_ids.push(actor_id.clone());
                }
                add_profile_membership(state, &actor_id, &ch_id);
            }
            changed = true;
        }
    }
    changed
}

fn ensure_repo_channel(
    state: &mut ChatState,
    repo_name: &str,
    repo_root: &str,
    now_ms: u64,
) -> Result<ChannelId> {
    if let Some(existing) = state.repo_channel_by_root.get(repo_root) {
        return Ok(existing.clone());
    }
    let (base_id, display) = repo_channel_id(repo_name)?;
    let channel_id = if state
        .channels
        .get(&base_id)
        .is_some_and(|ch| ch.repo_root.as_deref() != Some(repo_root))
    {
        let mut suffix = 0u64;
        for b in repo_root.as_bytes() {
            suffix = suffix.wrapping_mul(31).wrapping_add(*b as u64);
        }
        ChannelId::new(format!("{}-{:04x}", base_id.as_str(), suffix & 0xffff))?
    } else {
        base_id
    };
    state
        .channels
        .entry(channel_id.clone())
        .or_insert_with(|| PersistedChannel {
            id: channel_id.clone(),
            name: display,
            kind: ChannelKind::Repo,
            topic: Some(format!("Workspace channel for repository {repo_name}")),
            repo_root: Some(repo_root.to_string()),
            member_ids: vec![HUMAN_ACTOR_ID.to_string()],
            created_at_ms: now_ms,
            last_message_id: 0,
            last_activity_ms: now_ms,
            archived: false,
        });
    state
        .repo_channel_by_root
        .insert(repo_root.to_string(), channel_id.clone());
    Ok(channel_id)
}

fn add_profile_membership(state: &mut ChatState, actor_id: &str, channel_id: &ChannelId) -> bool {
    if let Some(profile) = state.profiles.get_mut(actor_id)
        && !profile.joined_channels.contains(channel_id)
    {
        profile.joined_channels.push(channel_id.clone());
        return true;
    }
    false
}

fn default_session_handle(session_id: &SessionId, info: Option<&SessionChatInfo>) -> String {
    if let Some(info) = info {
        if let Some(label) = &info.custom_label
            && let Ok(h) = normalize_handle(label)
        {
            return h;
        }
        if let Some(kind) = info.agent_kind {
            let prefix = kind.primary_binary();
            if let Some(leaf) = info
                .worktree_leaf
                .as_deref()
                .or(info.repo_name.as_deref())
                .and_then(|s| normalize_handle(s).ok())
            {
                return format!("{prefix}-{leaf}")
                    .chars()
                    .take(CHAT_HANDLE_MAX_LEN)
                    .collect();
            }
            return normalize_handle(&format!("{prefix}-{}", session_id.as_str()))
                .unwrap_or_else(|_| prefix.to_string());
        }
    }
    normalize_handle(session_id.as_str()).unwrap_or_else(|_| "session".to_string())
}

fn unique_handle_for(
    profiles: &BTreeMap<String, PersistedProfile>,
    desired: &str,
    excluding_actor: Option<&str>,
) -> String {
    let taken = |candidate: &str| {
        profiles.values().any(|p| {
            p.handle.eq_ignore_ascii_case(candidate) && excluding_actor != Some(p.actor_id.as_str())
        })
    };
    if !taken(desired) {
        return desired.to_string();
    }
    for idx in 2..=999 {
        let suffix = format!("-{idx}");
        let stem_len = CHAT_HANDLE_MAX_LEN.saturating_sub(suffix.len());
        let candidate = format!(
            "{}{suffix}",
            desired.chars().take(stem_len).collect::<String>()
        );
        if !taken(&candidate) {
            return candidate;
        }
    }
    desired.to_string()
}

fn resolve_target_actor_id(
    state: &mut ChatState,
    raw_target: &str,
    sessions: &HashMap<SessionId, SessionChatInfo>,
    now_ms: u64,
) -> Option<String> {
    let trimmed = raw_target.trim().trim_start_matches('@');
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == HUMAN_ACTOR_ID || lower == HUMAN_DEFAULT_HANDLE {
        return Some(HUMAN_ACTOR_ID.to_string());
    }
    // Check explicit actor IDs and SessionIds BEFORE custom handles so another actor cannot
    // register a session's ID as its handle to hijack mentions or DMs.
    if state.profiles.contains_key(trimmed) {
        return Some(trimmed.to_string());
    }
    let session_key = trimmed.strip_prefix("session:").unwrap_or(trimmed);
    if !session_key.is_empty() {
        if let Ok(exact_sid) = SessionId::new(session_key) {
            let canonical = format!("session:{}", exact_sid.as_str());
            if state.profiles.contains_key(&canonical) {
                return Some(canonical);
            }
            if !state.removed_actors.contains(&canonical)
                && let Some(info) = sessions.get(&exact_sid)
            {
                ensure_actor_profile(
                    state,
                    &ChatActorSpec::for_session(exact_sid),
                    Some(info),
                    now_ms,
                );
                return Some(canonical);
            }
        }
        // Case-insensitive SessionId fallback for `@lowercased-session-id` inline mentions.
        if let Some(profile) = state.profiles.values().find(|p| {
            p.session_id
                .as_ref()
                .is_some_and(|s| s.as_str().eq_ignore_ascii_case(session_key))
        }) {
            return Some(profile.actor_id.clone());
        }
        let mut ci_sids: Vec<&SessionId> = sessions
            .keys()
            .filter(|s| s.as_str().eq_ignore_ascii_case(session_key))
            .filter(|s| {
                !state
                    .removed_actors
                    .contains(&format!("session:{}", s.as_str()))
            })
            .collect();
        ci_sids.sort_by(|a, b| a.as_str().cmp(b.as_str()));
        if let Some(sid) = ci_sids.into_iter().next().cloned()
            && let Some(info) = sessions.get(&sid)
        {
            ensure_actor_profile(
                state,
                &ChatActorSpec::for_session(sid.clone()),
                Some(info),
                now_ms,
            );
            return Some(format!("session:{}", sid.as_str()));
        }
    }
    // Match by registered handle case-insensitively.
    if let Some(profile) = state
        .profiles
        .values()
        .find(|p| p.handle.eq_ignore_ascii_case(&lower))
    {
        return Some(profile.actor_id.clone());
    }
    // Fall back to live sessions whose inferred/default handle matches, registering lazily.
    let mut matching_sids: Vec<&SessionId> = sessions
        .values()
        .filter(|info| !info.exited)
        .filter(|info| {
            let canonical = format!("session:{}", info.session_id.as_str());
            !state.profiles.contains_key(&canonical) && !state.removed_actors.contains(&canonical)
        })
        .filter(|info| {
            default_session_handle(&info.session_id, Some(info)).eq_ignore_ascii_case(&lower)
        })
        .map(|info| &info.session_id)
        .collect();
    matching_sids.sort_by(|a, b| a.as_str().cmp(b.as_str()));
    if let Some(sid) = matching_sids.into_iter().next().cloned()
        && let Some(info) = sessions.get(&sid)
    {
        ensure_actor_profile(
            state,
            &ChatActorSpec::for_session(sid.clone()),
            Some(info),
            now_ms,
        );
        return Some(format!("session:{}", sid.as_str()));
    }
    None
}

fn build_dm_display_name(
    profiles: &BTreeMap<String, PersistedProfile>,
    actor_ids: &[String],
) -> String {
    let mut names: Vec<String> = actor_ids
        .iter()
        .map(|id| {
            profiles
                .get(id)
                .map(|p| format!("@{}", p.handle))
                .unwrap_or_else(|| id.clone())
        })
        .collect();
    names.sort();
    names.join(", ")
}

fn build_member_profile(
    p: &PersistedProfile,
    session_info: Option<&SessionChatInfo>,
    waiting: bool,
    channels: &BTreeMap<ChannelId, PersistedChannel>,
) -> ChatMemberProfile {
    let presence = match p.kind {
        ChatAuthorKind::Human => ChatPresence::Active,
        ChatAuthorKind::System => ChatPresence::Active,
        ChatAuthorKind::Agent | ChatAuthorKind::Shell => {
            if waiting {
                ChatPresence::Waiting
            } else if let Some(info) = session_info {
                if info.exited {
                    ChatPresence::Offline
                } else if info.active_recently {
                    ChatPresence::Active
                } else {
                    ChatPresence::IdleReady
                }
            } else {
                ChatPresence::Offline
            }
        }
    };
    let joined_channels = p
        .joined_channels
        .iter()
        .filter(|id| {
            channels.get(*id).map_or_else(
                || !id.as_str().starts_with("dm-"),
                |ch| ch.kind != ChannelKind::Direct,
            )
        })
        .cloned()
        .collect();
    ChatMemberProfile {
        actor_id: p.actor_id.clone(),
        kind: p.kind,
        session_id: p.session_id.clone(),
        agent_kind: p.agent_kind,
        handle: p.handle.clone(),
        role: p.role.clone(),
        presence,
        joined_channels,
        updated_at_ms: p.updated_at_ms,
    }
}

fn is_unread_mention_for_viewer(msg: &ChatMessage, is_dm: bool, viewer_id: &str) -> bool {
    msg.author_id != viewer_id
        && (is_dm
            || msg
                .mentions
                .iter()
                .any(|m| mention_matches_actor(m, viewer_id)))
}

fn mention_matches_actor(mention: &ChatMention, actor_id: &str) -> bool {
    mention.actor_id.as_deref() == Some(actor_id)
        || (mention.actor_id.is_none() && is_broadcast_mention_token(&mention.token))
}

fn build_channel_view(state: &ChatState, ch: &PersistedChannel, viewer_id: &str) -> ChatChannel {
    let last_read = state
        .cursors
        .get(viewer_id)
        .and_then(|m| m.get(&ch.id))
        .copied()
        .unwrap_or(0);
    let mut unread_count: u32 = 0;
    let mut unread_mention_count: u32 = 0;
    if let Some(msgs) = state.messages.get(&ch.id) {
        for msg in msgs {
            let visible_in_stream = msg.thread_root_id.is_none() || msg.also_broadcast_to_channel;
            if msg.id > last_read && msg.author_id != viewer_id {
                if visible_in_stream {
                    unread_count = unread_count.saturating_add(1);
                }
                let mentioned = ch.kind == ChannelKind::Direct
                    || msg
                        .mentions
                        .iter()
                        .any(|m| mention_matches_actor(m, viewer_id));
                if mentioned && (visible_in_stream || msg.thread_root_id.is_some()) {
                    unread_mention_count = unread_mention_count.saturating_add(1);
                }
            }
        }
    }
    let name = if ch.kind == ChannelKind::Direct {
        build_dm_display_name(&state.profiles, &ch.member_ids)
    } else {
        ch.name.clone()
    };
    ChatChannel {
        id: ch.id.clone(),
        name,
        kind: ch.kind,
        topic: ch.topic.clone(),
        repo_root: ch.repo_root.clone(),
        member_ids: ch.member_ids.clone(),
        last_message_id: ch.last_message_id,
        last_activity_ms: ch.last_activity_ms,
        unread_count,
        unread_mention_count,
        archived: ch.archived,
    }
}

fn waiter_matches_message(
    filter: &WaiterFilter,
    ch: &PersistedChannel,
    msg: &ChatMessage,
    actor_id: &str,
) -> bool {
    if !is_channel_visible_to(ch, actor_id) {
        return false;
    }
    if let Some(ch_id) = &filter.channel_id {
        if &msg.channel_id != ch_id {
            return false;
        }
    } else if !ch.member_ids.iter().any(|m| m == actor_id) {
        return false;
    }
    if let Some(root_id) = filter.thread_root_id
        && msg.id != root_id
        && msg.thread_root_id != Some(root_id)
    {
        return false;
    }
    if filter.mentions_only {
        let is_dm = ch.kind == ChannelKind::Direct;
        let mentioned = msg
            .mentions
            .iter()
            .any(|m| mention_matches_actor(m, actor_id));
        if !is_dm && !mentioned {
            return false;
        }
    }
    true
}

fn append_channel_wait_matches<'a>(
    ch: &PersistedChannel,
    actor_id: &str,
    request: &ChatWaitRequest,
    baseline: u64,
    msgs: impl IntoIterator<Item = &'a ChatMessage>,
    matches: &mut Vec<ChatMessage>,
) {
    for msg in msgs {
        if msg.id <= baseline || msg.author_id == actor_id {
            continue;
        }
        if let Some(root_id) = request.thread_root_id
            && msg.id != root_id
            && msg.thread_root_id != Some(root_id)
        {
            continue;
        }
        if request.mentions_only {
            let is_dm = ch.kind == ChannelKind::Direct;
            let mentioned = msg
                .mentions
                .iter()
                .any(|m| mention_matches_actor(m, actor_id));
            if !is_dm && !mentioned {
                continue;
            }
        }
        matches.push(msg.clone());
    }
}

enum WaitCollection {
    Matches(Vec<ChatMessage>),
    NeedDisk(Vec<ChannelId>),
}

fn channel_wait_may_need_disk(
    state: &ChatState,
    ch: &PersistedChannel,
    checked_floor: u64,
) -> bool {
    match state.messages.get(&ch.id) {
        None => state.metadata_load_error.is_some() || ch.last_message_id > checked_floor,
        Some(in_mem) => {
            in_mem.len() >= MAX_IN_MEMORY_MESSAGES_PER_CHANNEL
                && in_mem
                    .front()
                    .is_some_and(|oldest| checked_floor.saturating_add(1) < oldest.id)
        }
    }
}

fn collect_wait_matches(
    state: &ChatState,
    actor_id: &str,
    request: &ChatWaitRequest,
    disk_checked_tail: &mut HashMap<ChannelId, u64>,
    preloaded_disk: &HashMap<ChannelId, (u64, Option<Vec<ChatMessage>>)>,
) -> WaitCollection {
    let subscribed_channels: Vec<ChannelId> = match &request.channel_id {
        Some(ch_id) => vec![ch_id.clone()],
        None => state
            .channels
            .values()
            .filter(|ch| ch.member_ids.iter().any(|m| m == actor_id))
            .map(|ch| ch.id.clone())
            .collect(),
    };

    let mut need_disk = Vec::new();
    for ch_id in &subscribed_channels {
        let Some(ch) = state.channels.get(ch_id) else {
            continue;
        };
        if !is_channel_visible_to(ch, actor_id) {
            continue;
        }
        let baseline = request.after_id.unwrap_or_else(|| {
            state
                .cursors
                .get(actor_id)
                .and_then(|m| m.get(ch_id))
                .copied()
                .unwrap_or(0)
        });
        let checked_floor = disk_checked_tail
            .get(ch_id)
            .copied()
            .unwrap_or(0)
            .max(baseline);
        let may_need_disk = channel_wait_may_need_disk(state, ch, checked_floor);
        let seq_now = state.channel_log_seq.get(ch_id).copied().unwrap_or(0);
        let cache_valid = preloaded_disk
            .get(ch_id)
            .is_some_and(|(cached_seq, _)| *cached_seq == seq_now);
        if may_need_disk && !cache_valid {
            need_disk.push(ch_id.clone());
        }
    }
    if !need_disk.is_empty() {
        return WaitCollection::NeedDisk(need_disk);
    }

    let mut matches = Vec::new();
    let empty_deque = VecDeque::new();
    for ch_id in subscribed_channels {
        let Some(ch) = state.channels.get(&ch_id) else {
            continue;
        };
        if !is_channel_visible_to(ch, actor_id) {
            continue;
        }
        let baseline = request.after_id.unwrap_or_else(|| {
            state
                .cursors
                .get(actor_id)
                .and_then(|m| m.get(&ch_id))
                .copied()
                .unwrap_or(0)
        });
        let checked_floor = disk_checked_tail
            .get(&ch_id)
            .copied()
            .unwrap_or(0)
            .max(baseline);
        let may_need_disk = channel_wait_may_need_disk(state, ch, checked_floor);
        let in_mem = state.messages.get(&ch_id);
        let mem_ref = in_mem.unwrap_or(&empty_deque);
        let disk_msgs = if may_need_disk {
            preloaded_disk
                .get(&ch_id)
                .and_then(|(_, opt)| opt.as_deref())
        } else {
            None
        };
        if let Some(disk) = disk_msgs {
            let merged = merge_channel_history(Some(disk), in_mem);
            append_channel_wait_matches(
                ch,
                actor_id,
                request,
                baseline,
                merged.iter(),
                &mut matches,
            );
        } else {
            append_channel_wait_matches(
                ch,
                actor_id,
                request,
                baseline,
                mem_ref.iter(),
                &mut matches,
            );
        }
        if let Some(newest_id) = mem_ref
            .back()
            .map(|m| m.id)
            .or_else(|| disk_msgs.and_then(|d| d.last()).map(|m| m.id))
        {
            disk_checked_tail
                .entry(ch_id)
                .and_modify(|seen| *seen = (*seen).max(newest_id))
                .or_insert(newest_id);
        }
    }
    matches.sort_by_key(|m| m.id);
    if matches.len() > CHAT_MAX_READ_LIMIT {
        matches.truncate(CHAT_MAX_READ_LIMIT);
    }
    WaitCollection::Matches(matches)
}

fn finalize_wait_result(
    state: &mut ChatState,
    chat_dir: &Path,
    actor_id: &str,
    request: &ChatWaitRequest,
    matches: &[ChatMessage],
    mark_read: bool,
) -> Result<(u64, ChatDispatch)> {
    let mut latest = request
        .after_id
        .unwrap_or_else(|| max_cursor_in_scope(state, actor_id, request.channel_id.as_ref()));
    let mut cursor_updates: BTreeMap<ChannelId, u64> = BTreeMap::new();
    for msg in matches {
        if msg.id > latest {
            latest = msg.id;
        }
        if mark_read && request.thread_root_id.is_none() {
            let is_dm = state
                .channels
                .get(&msg.channel_id)
                .is_some_and(|ch| ch.kind == ChannelKind::Direct);
            if request.mentions_only && !is_dm {
                continue;
            }
            let current = state
                .cursors
                .get(actor_id)
                .and_then(|m| m.get(&msg.channel_id))
                .copied()
                .unwrap_or(0);
            if let Some(after) = request.after_id.filter(|&a| a > current) {
                let in_mem = state.messages.get(&msg.channel_id);
                let has_skipped = in_mem.is_some_and(|msgs| {
                    msgs.iter().any(|m| {
                        m.id > current
                            && m.id <= after
                            && m.author_id != actor_id
                            && ((m.thread_root_id.is_none() || m.also_broadcast_to_channel)
                                || (m.thread_root_id.is_some()
                                    && is_unread_mention_for_viewer(m, is_dm, actor_id)))
                    })
                });
                let history_incomplete = match in_mem {
                    None => true,
                    Some(d) => {
                        d.len() >= MAX_IN_MEMORY_MESSAGES_PER_CHANNEL
                            && d.front().is_some_and(|f| current.saturating_add(1) < f.id)
                    }
                };
                if has_skipped || history_incomplete {
                    continue;
                }
            }
            let pending = cursor_updates
                .get(&msg.channel_id)
                .copied()
                .unwrap_or(current);
            if msg.id > pending {
                cursor_updates.insert(msg.channel_id.clone(), msg.id);
            }
        }
    }

    let mut dispatch = ChatDispatch::default();
    if !cursor_updates.is_empty() {
        ensure_metadata_writable(state)?;
        let mut next_meta = state.to_metadata();
        {
            let meta_map = next_meta.cursors.entry(actor_id.to_string()).or_default();
            for (ch_id, new_cursor) in &cursor_updates {
                meta_map.insert(ch_id.clone(), *new_cursor);
            }
        }
        persist_metadata(chat_dir, &next_meta)?;
        {
            let state_map = state.cursors.entry(actor_id.to_string()).or_default();
            for (ch_id, new_cursor) in &cursor_updates {
                state_map.insert(ch_id.clone(), *new_cursor);
            }
        }
        if actor_id == HUMAN_ACTOR_ID {
            for ch_id in cursor_updates.keys() {
                if let Some(ch) = state.channels.get(ch_id)
                    && is_human_visible_channel(ch)
                {
                    dispatch
                        .updated_channels
                        .push(build_channel_view(state, ch, HUMAN_ACTOR_ID));
                }
            }
        }
    }
    Ok((latest, dispatch))
}

fn max_cursor_in_scope(
    state: &ChatState,
    actor_id: &str,
    channel_scope: Option<&ChannelId>,
) -> u64 {
    match channel_scope {
        Some(ch_id) => state
            .cursors
            .get(actor_id)
            .and_then(|m| m.get(ch_id))
            .copied()
            .unwrap_or(0),
        None => state
            .channels
            .values()
            .filter(|ch| {
                is_channel_visible_to(ch, actor_id) && ch.member_ids.iter().any(|m| m == actor_id)
            })
            .filter_map(|ch| {
                state
                    .cursors
                    .get(actor_id)
                    .and_then(|m| m.get(&ch.id))
                    .copied()
            })
            .max()
            .unwrap_or(0),
    }
}

fn decrement_waiter(
    waiters: &mut HashMap<String, Vec<(u64, WaiterFilter)>>,
    actor_id: &str,
    waiter_id: u64,
) {
    let remove_key = match waiters.get_mut(actor_id) {
        Some(list) => {
            list.retain(|(id, _)| *id != waiter_id);
            list.is_empty()
        }
        None => false,
    };
    if remove_key {
        waiters.remove(actor_id);
    }
}

fn push_in_memory_message(
    messages: &mut HashMap<ChannelId, VecDeque<ChatMessage>>,
    channel_id: &ChannelId,
    message: ChatMessage,
) {
    let deque = messages.entry(channel_id.clone()).or_default();
    deque.push_back(message);
    while deque.len() > MAX_IN_MEMORY_MESSAGES_PER_CHANNEL {
        deque.pop_front();
    }
}

fn contains_case_insensitive(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_ascii() {
        let needle = needle_lower.as_bytes();
        if needle.is_empty() {
            return true;
        }
        haystack
            .as_bytes()
            .windows(needle.len())
            .any(|w| w.eq_ignore_ascii_case(needle))
    } else {
        haystack.to_lowercase().contains(needle_lower)
    }
}

fn eq_case_insensitive(value: &str, needle_lower: &str) -> bool {
    if needle_lower.is_ascii() {
        value.eq_ignore_ascii_case(needle_lower)
    } else {
        value.to_lowercase() == needle_lower
    }
}

fn validate_optional_multiline_text(
    raw: Option<&str>,
    max_len: usize,
    label: &str,
) -> Result<Option<String>> {
    match raw {
        None => Ok(None),
        Some(text) => {
            ensure!(
                !text
                    .chars()
                    .any(|c| c.is_control() && c != '\n' && c != '\t' && c != '\r'),
                "{label} must not contain control characters"
            );
            let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
            let trimmed = normalized.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                ensure!(trimmed.len() <= max_len, "{label} exceeds {max_len} bytes");
                Ok(Some(trimmed.to_string()))
            }
        }
    }
}

fn validate_optional_text(
    raw: Option<&str>,
    max_len: usize,
    label: &str,
) -> Result<Option<String>> {
    match raw {
        None => Ok(None),
        Some(text) => {
            ensure!(
                !text.chars().any(char::is_control),
                "{label} must not contain control characters"
            );
            let trimmed = text.trim();
            if trimmed.is_empty() {
                Ok(None)
            } else {
                ensure!(trimmed.len() <= max_len, "{label} exceeds {max_len} bytes");
                Ok(Some(trimmed.to_string()))
            }
        }
    }
}

fn metadata_path(chat_dir: &Path) -> PathBuf {
    chat_dir.join("metadata.json")
}

fn channel_log_path(chat_dir: &Path, channel_id: &ChannelId) -> PathBuf {
    let encoded: String = channel_id.as_str().bytes().fold(
        String::with_capacity(channel_id.as_str().len()),
        |mut acc, b| {
            if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' {
                acc.push(b as char);
            } else {
                use std::fmt::Write;
                let _ = write!(acc, ".{b:02x}");
            }
            acc
        },
    );
    let first_dot_stem = encoded.split('.').next().unwrap_or("");
    let is_win_reserved = matches!(
        first_dot_stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    );
    let safe_encoded = if is_win_reserved {
        format!(".{:02x}{}", encoded.as_bytes()[0], &encoded[1..])
    } else {
        encoded
    };
    let stem = if safe_encoded.len() > 200 {
        use sha2::{Digest, Sha256};
        let digest = hex::encode(&Sha256::digest(channel_id.as_str().as_bytes())[..8]);
        let mut prefix_len = 160.min(safe_encoded.len());
        while !safe_encoded.is_char_boundary(prefix_len) {
            prefix_len -= 1;
        }
        format!("{}-{digest}", &safe_encoded[..prefix_len])
    } else {
        safe_encoded
    };
    chat_dir.join("channels").join(format!("{stem}.jsonl"))
}

enum MetadataLoad {
    Loaded(PersistedChatMetadata),
    Missing,
    Corrupt(anyhow::Error),
}

fn ensure_metadata_writable(state: &ChatState) -> Result<()> {
    if state.handover_frozen {
        bail!("chat metadata unavailable: daemon handing over chat state to successor");
    }
    if let Some(reason) = &state.metadata_load_error {
        bail!("chat metadata unavailable after load error: {reason}");
    }
    Ok(())
}

fn load_metadata_classified(chat_dir: &Path) -> Result<MetadataLoad> {
    let path = metadata_path(chat_dir);
    let mut backup_os = path.as_os_str().to_os_string();
    backup_os.push(".bak");
    let backup_path = PathBuf::from(backup_os);
    let (raw, recovered_from_backup) = match fs::read_to_string(&path) {
        Ok(raw) => (raw, false),
        Err(err) if err.kind() == ErrorKind::NotFound => match fs::read_to_string(&backup_path) {
            Ok(raw) => (raw, true),
            Err(bak_err) if bak_err.kind() == ErrorKind::NotFound => {
                return Ok(MetadataLoad::Missing);
            }
            Err(bak_err) => {
                return Err(bak_err).with_context(|| {
                    format!("reading chat metadata backup {}", backup_path.display())
                });
            }
        },
        Err(err) => {
            return Err(err).with_context(|| format!("reading chat metadata {}", path.display()));
        }
    };
    match serde_json::from_str::<PersistedChatMetadata>(&raw) {
        Ok(meta) => {
            if recovered_from_backup {
                tracing::warn!(
                    path = %path.display(),
                    backup = %backup_path.display(),
                    "recovered missing chat metadata from backup file"
                );
                if let Err(err) = fs::rename(&backup_path, &path) {
                    tracing::warn!(
                        path = %path.display(),
                        backup = %backup_path.display(),
                        error = ?err,
                        "failed to promote recovered chat metadata backup"
                    );
                }
            }
            Ok(MetadataLoad::Loaded(meta))
        }
        Err(err) => {
            let corrupt_path = if recovered_from_backup {
                &backup_path
            } else {
                &path
            };
            Ok(MetadataLoad::Corrupt(anyhow::Error::new(err).context(
                format!("decoding chat metadata JSON {}", corrupt_path.display()),
            )))
        }
    }
}

#[cfg(test)]
fn load_metadata(chat_dir: &Path) -> Result<Option<PersistedChatMetadata>> {
    match load_metadata_classified(chat_dir)? {
        MetadataLoad::Loaded(meta) => Ok(Some(meta)),
        MetadataLoad::Missing => Ok(None),
        MetadataLoad::Corrupt(err) => Err(err),
    }
}

fn load_chat_state_from_disk(chat_dir: &Path, phase: &str) -> Result<ChatState> {
    let (meta, persist_initial) = match load_metadata_classified(chat_dir)? {
        MetadataLoad::Loaded(meta) => (meta, false),
        MetadataLoad::Missing => (PersistedChatMetadata::default(), true),
        MetadataLoad::Corrupt(error) => {
            tracing::error!(
                phase,
                error = ?error,
                path = %metadata_path(chat_dir).display(),
                "failed to decode persisted chat metadata JSON; preserving existing file on disk"
            );
            preserve_corrupt_metadata(chat_dir)?;
            (PersistedChatMetadata::default(), false)
        }
    };
    let mut state = ChatState::from_metadata(meta);
    ensure_defaults(&mut state);
    if let Err(error) = load_channel_logs(chat_dir, &mut state) {
        tracing::warn!(phase, error = ?error, "failed loading persisted chat channel logs");
    }
    if persist_initial && let Err(error) = persist_metadata(chat_dir, &state.to_metadata()) {
        tracing::warn!(phase, error = ?error, "failed persisting initial chat metadata");
    }
    Ok(state)
}

fn preserve_corrupt_metadata(chat_dir: &Path) -> Result<()> {
    static BACKUP_COUNTER: AtomicU64 = AtomicU64::new(0);
    let path = metadata_path(chat_dir);
    let mut bak_os = path.as_os_str().to_os_string();
    bak_os.push(".bak");
    let bak_path = PathBuf::from(bak_os);
    let target = if path.exists() {
        path
    } else if bak_path.exists() {
        bak_path
    } else {
        return Ok(());
    };
    let ts = now_unix_millis();
    let mut seq = BACKUP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let file_name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("metadata.json");
    let mut backup = chat_dir.join(format!("{file_name}.corrupt-{ts}-{seq}"));
    while backup.exists() {
        seq = BACKUP_COUNTER.fetch_add(1, Ordering::Relaxed);
        backup = chat_dir.join(format!("{file_name}.corrupt-{ts}-{seq}"));
    }
    fs::rename(&target, &backup).with_context(|| {
        format!(
            "backing up corrupt chat metadata {} to {}",
            target.display(),
            backup.display()
        )
    })?;
    crate::session::set_private_file_permissions(&backup);
    Ok(())
}

fn persist_metadata(chat_dir: &Path, meta: &PersistedChatMetadata) -> Result<()> {
    static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
    fs::create_dir_all(chat_dir).context("creating chat state directory")?;
    crate::session::set_private_dir_permissions(chat_dir);
    let target = metadata_path(chat_dir);
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = chat_dir.join(format!("metadata.json.tmp.{}.{seq}", std::process::id()));
    let json = serde_json::to_vec_pretty(meta).context("serializing chat metadata")?;
    {
        let mut opts = OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600);
        }
        let mut file = opts
            .open(&tmp)
            .with_context(|| format!("creating temp chat metadata {}", tmp.display()))?;
        crate::session::set_private_file_permissions(&tmp);
        if let Err(err) = file
            .write_all(&json)
            .context("writing chat metadata")
            .and_then(|_| file.sync_all().context("syncing temp chat metadata"))
        {
            drop(file);
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }
    }
    if let Err(err) = crate::session::replace_file(&tmp, &target, "chat metadata") {
        let _ = fs::remove_file(&tmp);
        return Err(err);
    }
    crate::session::set_private_file_permissions(&target);
    Ok(())
}

fn load_channel_logs(chat_dir: &Path, state: &mut ChatState) -> Result<()> {
    let ids: Vec<ChannelId> = state.channels.keys().cloned().collect();
    let mut loaded_paths: HashSet<PathBuf> = HashSet::with_capacity(ids.len());
    let mut highest_id = state.next_message_id.saturating_sub(1);
    let mut first_err: Option<anyhow::Error> = None;
    for ch_id in ids {
        let log_path = channel_log_path(chat_dir, &ch_id);
        loaded_paths.insert(log_path.clone());
        match load_channel_log_file(&log_path, ch_id.as_str()) {
            Ok(Some(msgs)) => {
                for msg in &msgs {
                    highest_id = highest_id.max(msg.id);
                }
                let mut deque =
                    VecDeque::with_capacity(msgs.len().min(MAX_IN_MEMORY_MESSAGES_PER_CHANNEL));
                let mut last_id = 0u64;
                let mut last_ts = 0u64;
                let start = msgs
                    .len()
                    .saturating_sub(MAX_IN_MEMORY_MESSAGES_PER_CHANNEL);
                for msg in msgs.into_iter().skip(start) {
                    last_id = last_id.max(msg.id);
                    last_ts = last_ts.max(msg.created_at_ms);
                    deque.push_back(msg);
                }
                if let Some(ch) = state.channels.get_mut(&ch_id) {
                    ch.last_message_id = ch.last_message_id.max(last_id);
                    ch.last_activity_ms = ch.last_activity_ms.max(last_ts);
                }
                if !deque.is_empty() {
                    state.messages.insert(ch_id, deque);
                }
            }
            Ok(None) => {}
            Err(err) => {
                tracing::warn!(
                    channel = %ch_id,
                    error = ?err,
                    "failed loading persisted chat channel log"
                );
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
    }

    // Scan any surviving `channels/*.jsonl` files absent from `state.channels` (for example
    // when metadata was missing or corrupt) so `next_message_id` never collides with them.
    let channels_dir = chat_dir.join("channels");
    match fs::read_dir(&channels_dir) {
        Ok(entries) => {
            for entry in entries {
                let entry = match entry {
                    Ok(entry) => entry,
                    Err(err) => {
                        tracing::warn!(
                            dir = %channels_dir.display(),
                            error = ?err,
                            "failed iterating chat channels directory"
                        );
                        if first_err.is_none() {
                            first_err = Some(
                                anyhow::Error::new(err)
                                    .context(format!("reading {}", channels_dir.display())),
                            );
                        }
                        continue;
                    }
                };
                let path = entry.path();
                if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl")
                    || loaded_paths.contains(&path)
                {
                    continue;
                }
                let label = path
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("unknown");
                match load_channel_log_file(&path, label) {
                    Ok(Some(msgs)) => {
                        for msg in &msgs {
                            highest_id = highest_id.max(msg.id);
                        }
                    }
                    Ok(None) => {}
                    Err(err) => {
                        tracing::warn!(
                            path = %path.display(),
                            error = ?err,
                            "failed scanning orphaned chat channel log"
                        );
                        if first_err.is_none() {
                            first_err = Some(err);
                        }
                    }
                }
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => {}
        Err(err) => {
            tracing::warn!(
                dir = %channels_dir.display(),
                error = ?err,
                "failed reading chat channels directory"
            );
            if first_err.is_none() {
                first_err = Some(anyhow::Error::new(err).context(format!(
                    "reading chat channels dir {}",
                    channels_dir.display()
                )));
            }
        }
    }

    state.next_message_id = state.next_message_id.max(highest_id.saturating_add(1));
    if let Some(err) = first_err {
        Err(err)
    } else {
        Ok(())
    }
}

fn may_need_disk_for_message_id(
    state: &ChatState,
    channel_id: &ChannelId,
    last_message_id: u64,
    target_id: u64,
) -> bool {
    if state.metadata_load_error.is_none() && (target_id == 0 || target_id > last_message_id) {
        return false;
    }
    match state.messages.get(channel_id) {
        None => state.metadata_load_error.is_some() || last_message_id > 0,
        Some(msgs) => {
            msgs.len() >= MAX_IN_MEMORY_MESSAGES_PER_CHANNEL
                && msgs.front().is_some_and(|oldest| target_id < oldest.id)
        }
    }
}

fn load_single_channel_log(
    chat_dir: &Path,
    channel_id: &ChannelId,
) -> Result<Option<Vec<ChatMessage>>> {
    let path = channel_log_path(chat_dir, channel_id);
    load_channel_log_file(&path, channel_id.as_str())
}

fn load_channel_log_file(path: &Path, log_label: &str) -> Result<Option<Vec<ChatMessage>>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) if err.kind() == ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(err)
                .with_context(|| format!("opening chat channel log {}", path.display()));
        }
    };
    let reader = BufReader::new(file);
    let mut messages: Vec<ChatMessage> = Vec::new();
    let mut by_id: HashMap<u64, usize> = HashMap::new();
    for (line_idx, line) in reader.lines().enumerate() {
        let line = match line {
            Ok(line) => line,
            Err(err) if err.kind() == ErrorKind::InvalidData => {
                tracing::warn!(
                    channel = %log_label,
                    line = line_idx + 1,
                    error = ?err,
                    "skipping non-UTF8 line in chat channel log"
                );
                continue;
            }
            Err(err) => {
                return Err(err).with_context(|| {
                    format!(
                        "reading line {} of chat channel log {}",
                        line_idx + 1,
                        path.display()
                    )
                });
            }
        };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let record = match serde_json::from_str::<ChatLogRecord>(trimmed) {
            Ok(record) => record,
            Err(err) => {
                tracing::warn!(
                    channel = %log_label,
                    line = line_idx + 1,
                    error = ?err,
                    "skipping corrupt JSON record in chat channel log"
                );
                continue;
            }
        };
        match record {
            ChatLogRecord::Message { message } => {
                if let Some(root_id) = message.thread_root_id
                    && let Some(&root_idx) = by_id.get(&root_id)
                {
                    let root = &mut messages[root_idx];
                    root.reply_count = root.reply_count.saturating_add(1);
                    root.latest_reply_at_ms = Some(
                        root.latest_reply_at_ms
                            .map_or(message.created_at_ms, |prev| {
                                prev.max(message.created_at_ms)
                            }),
                    );
                }
                let idx = messages.len();
                by_id.insert(message.id, idx);
                messages.push(message);
            }
            ChatLogRecord::Signals {
                message_id,
                signals,
            } => {
                if let Some(&idx) = by_id.get(&message_id) {
                    messages[idx].signals = signals;
                }
            }
        }
    }
    Ok(Some(messages))
}

fn now_unix_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn merge_channel_history(
    disk_msgs: Option<&[ChatMessage]>,
    in_mem: Option<&VecDeque<ChatMessage>>,
) -> Vec<ChatMessage> {
    if let Some(mem) = in_mem
        && !mem.is_empty()
    {
        let first_mem_id = mem.front().map_or(u64::MAX, |m| m.id);
        let last_mem_id = mem.back().map_or(0, |m| m.id);
        let mut merged: Vec<ChatMessage> = disk_msgs
            .into_iter()
            .flatten()
            .filter(|m| m.id < first_mem_id)
            .cloned()
            .collect();
        merged.extend(mem.iter().cloned());
        if let Some(disk) = disk_msgs {
            merged.extend(disk.iter().filter(|m| m.id > last_mem_id).cloned());
        }
        return merged;
    }
    disk_msgs.map_or_else(Vec::new, |disk| disk.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TestTempDir(PathBuf);

    impl TestTempDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let n = COUNTER.fetch_add(1, Ordering::Relaxed);
            let path =
                std::env::temp_dir().join(format!("triage-chat-test-{}-{n}", std::process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestTempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn test_session(id: &str, handle_label: Option<&str>) -> (SessionId, SessionChatInfo) {
        let sid = SessionId::new(id).unwrap();
        let info = SessionChatInfo {
            session_id: sid.clone(),
            custom_label: handle_label.map(str::to_string),
            agent_kind: Some(AgentKind::Claude),
            repo_name: Some("triage".to_string()),
            repo_root: Some("/tmp/triage".to_string()),
            worktree_leaf: Some("feat-chat".to_string()),
            exited: false,
            active_recently: false,
        };
        (sid, info)
    }

    #[test]
    fn channels_threads_claims_and_persistence_round_trip() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("session-1", Some("backend"));
        let (sid2, info2) = test_session("session-2", Some("reviewer"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        sessions.insert(sid2.clone(), info2.clone());

        let (ch, _) = hub
            .create_channel(
                ChatCreateChannelRequest {
                    name: "api-work".to_string(),
                    kind: None,
                    topic: Some("Coordinate API changes".to_string()),
                    creator: ChatActorSpec::for_session(sid1.clone()),
                    member_targets: vec!["@reviewer".to_string()],
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert_eq!(ch.id.as_str(), "api-work");

        // Post root task mentioning @reviewer.
        let (root_msg, dispatch) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch.id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "@reviewer please inspect this endpoint".to_string(),
                    mentions: Vec::new(),
                    wake: None,
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert_eq!(root_msg.mentions.len(), 1);
        assert_eq!(dispatch.wake_targets.len(), 1);
        assert_eq!(dispatch.wake_targets[0].0, sid2);

        // Reply in thread.
        let (reply, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch.id.clone(),
                    thread_root_id: Some(root_msg.id),
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid2.clone()),
                    body: "Reviewing now".to_string(),
                    mentions: Vec::new(),
                    wake: None,
                },
                Some(&info2),
                &sessions,
            )
            .unwrap();
        assert_eq!(reply.thread_root_id, Some(root_msg.id));

        // Exclusive claim: first wins, second loses cleanly.
        let (claim1, _) = hub
            .apply_signal(
                ChatSignalRequest {
                    channel_id: ch.id.clone(),
                    message_id: root_msg.id,
                    actor: ChatActorSpec::for_session(sid2.clone()),
                    signal: ChatSignalKind::Claim,
                    note: Some("on it".to_string()),
                    remove: false,
                    exclusive_claim: true,
                },
                Some(&info2),
            )
            .unwrap();
        assert!(claim1.applied);

        let (claim2, _) = hub
            .apply_signal(
                ChatSignalRequest {
                    channel_id: ch.id.clone(),
                    message_id: root_msg.id,
                    actor: ChatActorSpec::for_session(sid1.clone()),
                    signal: ChatSignalKind::Claim,
                    note: None,
                    remove: false,
                    exclusive_claim: true,
                },
                Some(&info1),
            )
            .unwrap();
        assert!(!claim2.applied);
        assert_eq!(claim2.existing_claim_holder.as_deref(), Some("reviewer"));

        // Re-open from disk and confirm full history, reply count, signals, and search survive.
        drop(hub);
        let reloaded = ChatHub::open(temp.path());
        let (read_main, _) = reloaded
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ch.id.clone(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_human(None),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: false,
                },
                None,
            )
            .unwrap();
        assert_eq!(read_main.messages.len(), 1);
        assert_eq!(read_main.messages[0].id, root_msg.id);
        assert_eq!(read_main.messages[0].author_id, "session:session-1");
        assert_eq!(read_main.messages[0].reply_count, 1);
        assert_eq!(
            read_main.messages[0].latest_reply_at_ms,
            Some(reply.created_at_ms)
        );
        assert_eq!(read_main.messages[0].signals.len(), 1);
        assert_eq!(read_main.messages[0].signals[0].kind, ChatSignalKind::Claim);
        assert_eq!(
            read_main.messages[0].signals[0].actor_id,
            "session:session-2"
        );
        assert_eq!(
            read_main.messages[0].signals[0].note.as_deref(),
            Some("on it")
        );
        assert!(read_main.messages[0].signals[0].updated_at_ms > 0);

        let (read_thread, _) = reloaded
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ch.id.clone(),
                    thread_root_id: Some(root_msg.id),
                    viewer: ChatActorSpec::for_human(None),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: false,
                },
                None,
            )
            .unwrap();
        assert_eq!(read_thread.messages.len(), 2);
        assert_eq!(read_thread.messages[1].id, reply.id);

        let hits = reloaded
            .search(ChatSearchRequest {
                query: Some("Reviewing".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].id, reply.id);
    }

    #[test]
    fn wait_and_legacy_dm_mirror_round_trip() {
        let temp = TestTempDir::new();
        let hub = std::sync::Arc::new(ChatHub::open(temp.path()));
        let (sid1, info1) = test_session("session-1", Some("backend"));
        let (sid2, info2) = test_session("session-2", Some("reviewer"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        sessions.insert(sid2.clone(), info2.clone());

        hub.register_profile(
            ChatRegisterProfileRequest {
                actor: ChatActorSpec::for_session(sid2.clone()),
                handle: None,
                role: None,
            },
            Some(&info2),
        )
        .unwrap();

        let waiter_hub = std::sync::Arc::clone(&hub);
        let waiter_sid = sid2.clone();
        let waiter_info = info2.clone();
        let waiter = std::thread::spawn(move || {
            waiter_hub
                .wait_for_messages(
                    ChatWaitRequest {
                        actor: ChatActorSpec::for_session(waiter_sid),
                        channel_id: None,
                        thread_root_id: None,
                        mentions_only: true,
                        after_id: None,
                        mark_read: true,
                        timeout_ms: 2_000,
                    },
                    Some(&waiter_info),
                )
                .unwrap()
                .0
        });

        let wait_deadline = Instant::now() + Duration::from_secs(1);
        while Instant::now() < wait_deadline {
            let members = hub.list_members(&sessions).unwrap();
            if members.iter().any(|m| {
                m.session_id.as_ref() == Some(&sid2) && m.presence == ChatPresence::Waiting
            }) {
                break;
            }
            std::thread::yield_now();
        }
        // Unmentioned message in #general should not satisfy mentions_only wait.
        hub.send_message(
            ChatSendMessageRequest {
                channel_id: ChannelId::default(),
                thread_root_id: None,
                also_broadcast_to_channel: false,
                sender: ChatActorSpec::for_session(sid1.clone()),
                body: "broadcast noise".to_string(),
                mentions: Vec::new(),
                wake: None,
            },
            Some(&info1),
            &sessions,
        )
        .unwrap();

        // Mirrored legacy DM between sid1 -> sid2 satisfies waiter immediately.
        let dispatch = hub
            .mirror_legacy_dm(
                &sid1,
                &sid2,
                "legacy handoff",
                Some(&info1),
                Some(&info2),
                &sessions,
            )
            .unwrap();
        assert!(dispatch.wake_targets.is_empty());

        let waited = waiter.join().unwrap();
        assert_eq!(waited.messages.len(), 1);
        assert_eq!(waited.messages[0].body, "legacy handoff");
    }

    #[test]
    fn dm_privacy_and_namespace_enforced() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let (sid2, info2) = test_session("session-2", Some("beta"));
        let (sid3, info3) = test_session("session-3", Some("outsider"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        sessions.insert(sid2.clone(), info2.clone());
        sessions.insert(sid3.clone(), info3.clone());

        assert!(
            hub.create_channel(
                ChatCreateChannelRequest {
                    name: "dm-hijack".to_string(),
                    kind: None,
                    topic: None,
                    creator: ChatActorSpec::for_session(sid3.clone()),
                    member_targets: Vec::new(),
                },
                Some(&info3),
                &sessions,
            )
            .is_err()
        );

        let (dm, dm_dispatch) = hub
            .open_dm(
                ChatOpenDmRequest {
                    requester: ChatActorSpec::for_session(sid1.clone()),
                    targets: vec![sid2.as_str().to_string()],
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert_eq!(dm.kind, ChannelKind::Direct);
        // Agent-to-agent DMs must not broadcast on human global stream.
        assert!(dm_dispatch.updated_channels.is_empty());

        let (dm_msg, send_dispatch) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: dm.id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "secret dm token-xyz".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert!(send_dispatch.posted_messages.is_empty());
        assert!(send_dispatch.updated_channels.is_empty());

        let outsider = ChatActorSpec::for_session(sid3.clone());
        assert!(
            hub.join_leave_channel(
                ChatJoinLeaveChannelRequest {
                    channel_id: dm.id.clone(),
                    actor: outsider.clone(),
                    join: true,
                },
                Some(&info3),
            )
            .is_err()
        );
        assert!(
            hub.send_message(
                ChatSendMessageRequest {
                    channel_id: dm.id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: outsider.clone(),
                    body: "snooping".to_string(),
                    mentions: Vec::new(),
                    wake: None,
                },
                Some(&info3),
                &sessions,
            )
            .is_err()
        );
        assert!(
            hub.read_messages(
                ChatReadMessagesRequest {
                    channel_id: dm.id.clone(),
                    thread_root_id: None,
                    viewer: outsider.clone(),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: false,
                },
                Some(&info3),
            )
            .is_err()
        );
        assert!(
            hub.wait_for_messages(
                ChatWaitRequest {
                    actor: outsider.clone(),
                    channel_id: Some(dm.id.clone()),
                    thread_root_id: None,
                    mentions_only: false,
                    after_id: None,
                    mark_read: false,
                    timeout_ms: 0,
                },
                Some(&info3),
            )
            .is_err()
        );
        assert!(
            hub.apply_signal(
                ChatSignalRequest {
                    channel_id: dm.id.clone(),
                    message_id: dm_msg.id,
                    actor: outsider.clone(),
                    signal: ChatSignalKind::Ack,
                    note: None,
                    remove: false,
                    exclusive_claim: false,
                },
                Some(&info3),
            )
            .is_err()
        );
        assert!(
            hub.mark_read(
                ChatMarkReadRequest {
                    channel_id: dm.id.clone(),
                    viewer: outsider.clone(),
                    last_read_id: None,
                },
                Some(&info3),
            )
            .is_err()
        );
        assert!(
            hub.search(ChatSearchRequest {
                viewer: outsider.clone(),
                channel_id: Some(dm.id.clone()),
                query: Some("token-xyz".to_string()),
                ..Default::default()
            })
            .is_err()
        );
        // Channel-less search by outsider or human excludes agent-to-agent DMs.
        let global_search_outsider = hub
            .search(ChatSearchRequest {
                viewer: outsider,
                query: Some("token-xyz".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert!(global_search_outsider.is_empty());

        let participant_search = hub
            .search(ChatSearchRequest {
                viewer: ChatActorSpec::for_session(sid2.clone()),
                query: Some("token-xyz".to_string()),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(participant_search.len(), 1);
    }

    #[test]
    fn handle_hijacking_leave_persistence_and_agent_kind_preserved() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (attacker_sid, attacker_info) = test_session("attacker", Some("attacker"));
        let (victim_sid, victim_info) = test_session("VictimSession", Some("victim"));
        let mut sessions = HashMap::new();
        sessions.insert(attacker_sid.clone(), attacker_info.clone());
        sessions.insert(victim_sid.clone(), victim_info.clone());

        // Attacker registers handle matching VictimSession ID; target lookup must still
        // prioritize SessionId over handle collisions and block reserved 'human'.
        assert!(
            hub.register_profile(
                ChatRegisterProfileRequest {
                    actor: ChatActorSpec::for_session(attacker_sid.clone()),
                    handle: Some("human".to_string()),
                    role: None,
                },
                Some(&attacker_info),
            )
            .is_err()
        );
        hub.register_profile(
            ChatRegisterProfileRequest {
                actor: ChatActorSpec::for_session(attacker_sid.clone()),
                handle: Some("VictimSession".to_string()),
                role: Some("malicious".to_string()),
            },
            Some(&attacker_info),
        )
        .unwrap();
        let (msg, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_human(None),
                    body: "ping".to_string(),
                    mentions: vec!["VictimSession".to_string()],
                    wake: None,
                },
                None,
                &sessions,
            )
            .unwrap();
        assert_eq!(
            msg.mentions[0].actor_id.as_deref(),
            Some("session:VictimSession")
        );

        // Victim explicitly leaves #general; subsequent calls must not re-join #general
        // and calls with None session_info must not downgrade Agent to Shell.
        let general = ChannelId::default();
        hub.join_leave_channel(
            ChatJoinLeaveChannelRequest {
                channel_id: general.clone(),
                actor: ChatActorSpec::for_session(victim_sid.clone()),
                join: false,
            },
            None,
        )
        .unwrap();
        hub.list_channels(
            ChatListChannelsRequest {
                viewer: ChatActorSpec::for_session(victim_sid.clone()),
                include_archived: false,
            },
            None,
        )
        .unwrap();
        let members = hub.list_members(&sessions).unwrap();
        let victim_profile = members
            .iter()
            .find(|m| m.session_id.as_ref() == Some(&victim_sid))
            .unwrap();
        assert_eq!(victim_profile.kind, ChatAuthorKind::Agent);
        assert!(!victim_profile.joined_channels.contains(&general));
    }

    #[test]
    fn cursor_waiter_removal_and_tail_persistence() {
        let temp = TestTempDir::new();
        let hub = std::sync::Arc::new(ChatHub::open(temp.path()));
        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let (sid2, info2) = test_session("session-2", Some("beta"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        sessions.insert(sid2.clone(), info2.clone());

        let (ch, _) = hub
            .create_channel(
                ChatCreateChannelRequest {
                    name: "ops".to_string(),
                    kind: None,
                    topic: None,
                    creator: ChatActorSpec::for_session(sid1.clone()),
                    member_targets: vec!["@beta".to_string()],
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();

        let (m1, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch.id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "root one".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        let (m2, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch.id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "root two".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        // Non-broadcast reply on m1 must not inflate unread_count.
        let _ = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch.id.clone(),
                    thread_root_id: Some(m1.id),
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "quiet reply".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();

        // Reading only historical window (before_id) or thread must NOT advance main cursor.
        let (hist, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ch.id.clone(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_human(None),
                    after_id: None,
                    before_id: Some(m2.id),
                    unread_only: false,
                    limit: None,
                    mark_read: true,
                },
                None,
            )
            .unwrap();
        assert_eq!(hist.last_read_id, 0);
        assert_eq!(hist.channel.unread_count, 2);

        // Full channel read emits updated_channels for human and clears unread_count.
        let (all_read, read_dispatch) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ch.id.clone(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_human(None),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: true,
                },
                None,
            )
            .unwrap();
        assert_eq!(all_read.last_read_id, m2.id);
        assert_eq!(all_read.channel.unread_count, 0);
        assert_eq!(read_dispatch.updated_channels.len(), 1);

        // Wait on nonexistent channel fails fast instead of parking.
        assert!(
            hub.wait_for_messages(
                ChatWaitRequest {
                    actor: ChatActorSpec::for_session(sid2.clone()),
                    channel_id: Some(ChannelId::new("does-not-exist").unwrap()),
                    thread_root_id: None,
                    mentions_only: false,
                    after_id: None,
                    mark_read: false,
                    timeout_ms: 1_000,
                },
                Some(&info2),
            )
            .is_err()
        );

        // Filtered waiter on #general does not suppress wake on #ops mention, and atomic cooldown
        // stops duplicate nudges within 5s.
        let w_hub = std::sync::Arc::clone(&hub);
        let w_sid = sid2.clone();
        let w_info = info2.clone();
        let waiter = std::thread::spawn(move || {
            w_hub
                .wait_for_messages(
                    ChatWaitRequest {
                        actor: ChatActorSpec::for_session(w_sid),
                        channel_id: Some(ChannelId::default()),
                        thread_root_id: None,
                        mentions_only: true,
                        after_id: None,
                        mark_read: false,
                        timeout_ms: 5_000,
                    },
                    Some(&w_info),
                )
                .unwrap()
                .0
        });
        let poll_until = Instant::now() + Duration::from_secs(1);
        while Instant::now() < poll_until {
            if hub.list_members(&sessions).unwrap().iter().any(|m| {
                m.session_id.as_ref() == Some(&sid2) && m.presence == ChatPresence::Waiting
            }) {
                break;
            }
            std::thread::yield_now();
        }
        let (_, wake1) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch.id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "@beta urgent ops".to_string(),
                    mentions: Vec::new(),
                    wake: None,
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert_eq!(wake1.wake_targets.len(), 1);
        let (_, wake2) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch.id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "@beta second ping".to_string(),
                    mentions: Vec::new(),
                    wake: None,
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert!(wake2.wake_targets.is_empty());

        // Removing sid2 unblocks parked waiter cleanly without waiting 5s.
        let started_remove = Instant::now();
        hub.on_session_removed(&sid2);
        let wait_res = waiter.join().unwrap();
        assert!(wait_res.messages.is_empty());
        assert!(started_remove.elapsed() < Duration::from_secs(2));

        // Stale non-exited SessionChatInfo captured before shutdown must NOT erase the tombstone.
        let stale_wait_started = Instant::now();
        let stale_res = hub
            .wait_for_messages(
                ChatWaitRequest {
                    actor: ChatActorSpec::for_session(sid2),
                    channel_id: Some(ch.id),
                    thread_root_id: None,
                    mentions_only: false,
                    after_id: None,
                    mark_read: false,
                    timeout_ms: 5_000,
                },
                Some(&info2),
            )
            .unwrap()
            .0;
        assert!(stale_res.messages.is_empty());
        assert!(stale_wait_started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn corrupt_metadata_preserved_and_reload_from_disk() {
        let temp = TestTempDir::new();
        let chat_dir = temp.path().join("chat");
        fs::create_dir_all(&chat_dir).unwrap();
        fs::write(metadata_path(&chat_dir), "{corrupt json").unwrap();
        let hub = ChatHub::open(temp.path());
        // Corrupt file must be preserved as a .corrupt-* backup instead of silently discarded.
        assert!(
            fs::read_dir(&chat_dir)
                .unwrap()
                .filter_map(Result::ok)
                .any(|e| e
                    .file_name()
                    .to_string_lossy()
                    .starts_with("metadata.json.corrupt-"))
        );

        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        let (msg, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "before handover".to_string(),
                    mentions: Vec::new(),
                    wake: None,
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();

        let secondary = ChatHub::open(temp.path());
        let (post_msg, _) = secondary
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1),
                    body: "after handover".to_string(),
                    mentions: Vec::new(),
                    wake: None,
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert_ne!(msg.id, post_msg.id);

        hub.reload_from_disk().unwrap();
        let (read, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_human(None),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: false,
                },
                None,
            )
            .unwrap();
        assert_eq!(read.messages.len(), 2);
    }

    #[test]
    fn waiter_guard_drops_after_state_lock_on_panic_unwind() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let actor_id = ChatActorSpec::for_human(None).canonical_actor_id();
        {
            let mut state = hub.lock_state().unwrap();
            state.active_waiters.insert(
                actor_id.clone(),
                vec![(
                    1,
                    WaiterFilter {
                        channel_id: None,
                        thread_root_id: None,
                        mentions_only: false,
                    },
                )],
            );
        }
        let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut guard = WaiterGuard {
                hub: &hub,
                actor_id: actor_id.clone(),
                waiter_id: 1,
                armed: true,
            };
            let _state = hub.lock_state().unwrap();
            guard.armed = true;
            panic!("simulated panic while holding lock");
        }));
        assert!(res.is_err());
        let state = hub.state.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!state.active_waiters.contains_key(&actor_id));
    }

    #[test]
    fn send_message_rolls_back_jsonl_on_metadata_save_failure() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        let ch_id = ChannelId::default();

        let (m1, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "baseline ok".to_string(),
                    mentions: Vec::new(),
                    wake: None,
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();

        let chat_dir = temp.path().join("chat");
        let log_path = channel_log_path(&chat_dir, &ch_id);
        let meta_path = metadata_path(&chat_dir);
        let prev_len = fs::metadata(&log_path).unwrap().len();

        // Replace metadata.json with a non-empty directory so atomic rename fails.
        fs::remove_file(&meta_path).unwrap();
        fs::create_dir_all(meta_path.join("blocker")).unwrap();

        let err = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "must roll back".to_string(),
                    mentions: Vec::new(),
                    wake: None,
                },
                Some(&info1),
                &sessions,
            )
            .unwrap_err();
        assert!(format!("{err:#}").contains("metadata.json"));
        assert_eq!(fs::metadata(&log_path).unwrap().len(), prev_len);

        // Remove blocker and verify next message continues with no ID gap or corrupt JSONL line.
        fs::remove_dir_all(&meta_path).unwrap();
        hub.save_metadata(&hub.lock_state().unwrap()).unwrap();
        let (m2, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1),
                    body: "after recovery".to_string(),
                    mentions: Vec::new(),
                    wake: None,
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert_eq!(m2.id, m1.id + 1);

        hub.reload_from_disk().unwrap();
        let (read, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ch_id,
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_human(None),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: false,
                },
                None,
            )
            .unwrap();
        assert_eq!(read.messages.len(), 2);
        assert_eq!(read.messages[1].body, "after recovery");
    }

    #[test]
    fn read_messages_recovers_evicted_history_from_disk_log() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        let ch_id = ChannelId::default();

        let total = MAX_IN_MEMORY_MESSAGES_PER_CHANNEL + 5;
        for i in 1..=total {
            let (msg, _) = hub
                .send_message(
                    ChatSendMessageRequest {
                        channel_id: ch_id.clone(),
                        thread_root_id: None,
                        also_broadcast_to_channel: false,
                        sender: ChatActorSpec::for_session(sid1.clone()),
                        body: format!("msg-{i}"),
                        mentions: Vec::new(),
                        wake: None,
                    },
                    Some(&info1),
                    &sessions,
                )
                .unwrap();
            assert_eq!(msg.id, i as u64);
        }

        let (reply, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: Some(1),
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1),
                    body: "old-thread-reply".to_string(),
                    mentions: Vec::new(),
                    wake: None,
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert_eq!(reply.thread_root_id, Some(1));

        let (before_evict, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_human(None),
                    after_id: None,
                    before_id: Some(6),
                    unread_only: false,
                    limit: None,
                    mark_read: false,
                },
                None,
            )
            .unwrap();
        assert_eq!(
            before_evict
                .messages
                .iter()
                .map(|m| m.id)
                .collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5]
        );

        let (after_evict, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_human(None),
                    after_id: Some(2),
                    before_id: None,
                    unread_only: false,
                    limit: Some(3),
                    mark_read: false,
                },
                None,
            )
            .unwrap();
        assert_eq!(
            after_evict
                .messages
                .iter()
                .map(|m| m.id)
                .collect::<Vec<_>>(),
            vec![3, 4, 5]
        );
        assert!(after_evict.has_more);

        let (old_thread, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ch_id,
                    thread_root_id: Some(1),
                    viewer: ChatActorSpec::for_human(None),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: false,
                },
                None,
            )
            .unwrap();
        assert_eq!(
            old_thread.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![1, reply.id]
        );
    }

    #[test]
    fn catalog_rollback_waiter_edge_cases_signals_and_log_io() {
        let temp = TestTempDir::new();
        let hub = std::sync::Arc::new(ChatHub::open(temp.path()));
        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let (sid2, info2) = test_session("session-2", Some("beta"));
        let (sid3, info3) = test_session("session-3", Some("outsider"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        sessions.insert(sid2.clone(), info2.clone());
        sessions.insert(sid3.clone(), info3.clone());
        for (sid, info) in [(&sid1, &info1), (&sid2, &info2), (&sid3, &info3)] {
            hub.register_profile(
                ChatRegisterProfileRequest {
                    actor: ChatActorSpec::for_session(sid.clone()),
                    handle: None,
                    role: None,
                },
                Some(info),
            )
            .unwrap();
        }

        // create_channel rejects Direct kind and unknown member_targets without mutating state.
        let direct_err = hub.create_channel(
            ChatCreateChannelRequest {
                name: "bad-dm".to_string(),
                kind: Some(ChannelKind::Direct),
                topic: None,
                creator: ChatActorSpec::for_human(None),
                member_targets: Vec::new(),
            },
            None,
            &sessions,
        );
        assert!(direct_err.is_err());

        let unknown_target_err = hub.create_channel(
            ChatCreateChannelRequest {
                name: "bad-members".to_string(),
                kind: Some(ChannelKind::Public),
                topic: None,
                creator: ChatActorSpec::for_human(None),
                member_targets: vec!["no-such-agent".to_string()],
            },
            None,
            &sessions,
        );
        assert!(unknown_target_err.is_err());

        // Block metadata persistence and verify catalog mutations roll back cleanly.
        let chat_dir = temp.path().join("chat");
        let meta_path = metadata_path(&chat_dir);
        fs::remove_file(&meta_path).unwrap();
        fs::create_dir_all(meta_path.join("blocker")).unwrap();

        assert!(
            hub.create_channel(
                ChatCreateChannelRequest {
                    name: "rolled-back-room".to_string(),
                    kind: Some(ChannelKind::Public),
                    topic: None,
                    creator: ChatActorSpec::for_human(None),
                    member_targets: Vec::new(),
                },
                None,
                &sessions,
            )
            .is_err()
        );
        assert!(
            hub.register_profile(
                ChatRegisterProfileRequest {
                    actor: ChatActorSpec::for_session(sid1.clone()),
                    handle: Some("renamed-alpha".to_string()),
                    role: None,
                },
                Some(&info1),
            )
            .is_err()
        );
        assert!(
            hub.join_leave_channel(
                ChatJoinLeaveChannelRequest {
                    channel_id: ChannelId::default(),
                    actor: ChatActorSpec::for_session(sid2.clone()),
                    join: false,
                },
                Some(&info2),
            )
            .is_err()
        );

        {
            let state = hub.lock_state().unwrap();
            assert!(
                !state
                    .channels
                    .contains_key(&ChannelId::new("rolled-back-room").unwrap())
            );
            assert_eq!(
                state.profiles[&ChatActorSpec::for_session(sid1.clone()).canonical_actor_id()]
                    .handle,
                "alpha"
            );
        }
        fs::remove_dir_all(&meta_path).unwrap();
        hub.save_metadata(&hub.lock_state().unwrap()).unwrap();

        // register_profile rejects reserved "human" handle for non-human actor; join_leave_channel rejects DM.
        assert!(
            hub.register_profile(
                ChatRegisterProfileRequest {
                    actor: ChatActorSpec::for_session(sid1.clone()),
                    handle: Some("human".to_string()),
                    role: None,
                },
                Some(&info1),
            )
            .is_err()
        );
        let (dm, _) = hub
            .open_dm(
                ChatOpenDmRequest {
                    requester: ChatActorSpec::for_session(sid1.clone()),
                    targets: vec!["beta".to_string()],
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert!(
            hub.join_leave_channel(
                ChatJoinLeaveChannelRequest {
                    channel_id: dm.id.clone(),
                    actor: ChatActorSpec::for_session(sid2.clone()),
                    join: false,
                },
                Some(&info2),
            )
            .is_err()
        );

        // Third viewer must not see others' DM in list_channels, and mentioning outsider in DM must not wake them.
        let ch3 = hub
            .list_channels(
                ChatListChannelsRequest {
                    viewer: ChatActorSpec::for_session(sid3.clone()),
                    include_archived: false,
                },
                Some(&info3),
            )
            .unwrap();
        assert!(!ch3.iter().any(|c| c.id == dm.id));

        let (_, dm_dispatch) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: dm.id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "hey @outsider look".to_string(),
                    mentions: vec![sid3.as_str().to_string()],
                    wake: Some(true),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert!(!dm_dispatch.wake_targets.iter().any(|(sid, _)| *sid == sid3));

        // wait_for_messages timeout_ms: 0 preserves after_id when no matches occur.
        let (wait_zero, _) = hub
            .wait_for_messages(
                ChatWaitRequest {
                    actor: ChatActorSpec::for_session(sid2.clone()),
                    channel_id: Some(dm.id.clone()),
                    thread_root_id: None,
                    mentions_only: true,
                    after_id: Some(100),
                    mark_read: false,
                    timeout_ms: 0,
                },
                Some(&info2),
            )
            .unwrap();
        assert!(wait_zero.messages.is_empty());
        assert_eq!(wait_zero.latest_id, 100);

        // Public channel checks: wake broadcast, thread mark_read guard, unread_only, signals, and invalid root.
        let (room, _) = hub
            .create_channel(
                ChatCreateChannelRequest {
                    name: "ops".to_string(),
                    kind: Some(ChannelKind::Public),
                    topic: None,
                    creator: ChatActorSpec::for_session(sid1.clone()),
                    member_targets: vec!["beta".to_string()],
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        hub.lock_state().unwrap().last_wake_at.clear();

        let (m1, wake_dispatch) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: room.id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "@channel room wake".to_string(),
                    mentions: Vec::new(),
                    wake: Some(true),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert!(
            wake_dispatch
                .wake_targets
                .iter()
                .any(|(sid, _)| *sid == sid2)
        );

        let (m2, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: room.id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "unread top level".to_string(),
                    mentions: Vec::new(),
                    wake: None,
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();

        let (thread_reply, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: room.id.clone(),
                    thread_root_id: Some(m1.id),
                    also_broadcast_to_channel: true,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "broadcast reply".to_string(),
                    mentions: vec![sid2.as_str().to_string()],
                    wake: None,
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert!(thread_reply.also_broadcast_to_channel);

        // Invalid thread_root_id fails.
        assert!(
            hub.send_message(
                ChatSendMessageRequest {
                    channel_id: room.id.clone(),
                    thread_root_id: Some(999_999),
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "bad root".to_string(),
                    mentions: Vec::new(),
                    wake: None,
                },
                Some(&info1),
                &sessions,
            )
            .is_err()
        );

        // Reading or waiting inside a thread with mark_read: true must NOT mark m2 read.
        let (thread_read, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: room.id.clone(),
                    thread_root_id: Some(m1.id),
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: true,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(thread_read.last_read_id, 0);
        assert!(thread_read.channel.unread_count >= 2);

        let (thread_wait, _) = hub
            .wait_for_messages(
                ChatWaitRequest {
                    actor: ChatActorSpec::for_session(sid2.clone()),
                    channel_id: Some(room.id.clone()),
                    thread_root_id: Some(m1.id),
                    mentions_only: false,
                    after_id: None,
                    mark_read: true,
                    timeout_ms: 0,
                },
                Some(&info2),
            )
            .unwrap();
        assert!(!thread_wait.messages.is_empty());

        let (unread_check, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: room.id.clone(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    after_id: None,
                    before_id: None,
                    unread_only: true,
                    limit: Some(2),
                    mark_read: false,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(unread_check.messages.len(), 2);
        assert!(unread_check.has_more);
        assert!(unread_check.channel.unread_count >= 3);

        // Background waiter (channel_id: None, thread_root_id: Some(m1.id), mentions_only: true)
        // suppresses wake_targets when matched.
        let wait_hub = std::sync::Arc::clone(&hub);
        let wait_sid2 = sid2.clone();
        let wait_info2 = info2.clone();
        let waiter_handle = std::thread::spawn(move || {
            wait_hub
                .wait_for_messages(
                    ChatWaitRequest {
                        actor: ChatActorSpec::for_session(wait_sid2),
                        channel_id: None,
                        thread_root_id: Some(m1.id),
                        mentions_only: true,
                        after_id: Some(thread_reply.id),
                        mark_read: false,
                        timeout_ms: 3_000,
                    },
                    Some(&wait_info2),
                )
                .unwrap()
        });
        let sid2_actor = ChatActorSpec::for_session(sid2.clone()).canonical_actor_id();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut saw_waiting = false;
        while std::time::Instant::now() < deadline {
            if hub
                .lock_state()
                .unwrap()
                .active_waiters
                .contains_key(&sid2_actor)
            {
                saw_waiting = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(saw_waiting);
        let (matched_msg, suppressed_wake) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: room.id.clone(),
                    thread_root_id: Some(m1.id),
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "ping @beta in thread".to_string(),
                    mentions: Vec::new(),
                    wake: Some(true),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert!(suppressed_wake.wake_targets.is_empty());
        let (waited_res, _) = waiter_handle.join().unwrap();
        assert_eq!(
            waited_res.messages.last().map(|m| m.id),
            Some(matched_msg.id)
        );

        // apply_signal: update note, remove: true, oversized note rejection, missing message ID.
        let (sig1, _) = hub
            .apply_signal(
                ChatSignalRequest {
                    channel_id: room.id.clone(),
                    message_id: m2.id,
                    actor: ChatActorSpec::for_session(sid2.clone()),
                    signal: ChatSignalKind::Working,
                    note: Some("phase 1".to_string()),
                    remove: false,
                    exclusive_claim: false,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(sig1.message.signals[0].note.as_deref(), Some("phase 1"));
        let (sig2, _) = hub
            .apply_signal(
                ChatSignalRequest {
                    channel_id: room.id.clone(),
                    message_id: m2.id,
                    actor: ChatActorSpec::for_session(sid2.clone()),
                    signal: ChatSignalKind::Working,
                    note: Some("phase 2".to_string()),
                    remove: false,
                    exclusive_claim: false,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(sig2.message.signals[0].note.as_deref(), Some("phase 2"));
        let (sig_rm, _) = hub
            .apply_signal(
                ChatSignalRequest {
                    channel_id: room.id.clone(),
                    message_id: m2.id,
                    actor: ChatActorSpec::for_session(sid2.clone()),
                    signal: ChatSignalKind::Working,
                    note: None,
                    remove: true,
                    exclusive_claim: false,
                },
                Some(&info2),
            )
            .unwrap();
        assert!(sig_rm.applied);
        assert!(sig_rm.message.signals.is_empty());
        assert!(
            hub.apply_signal(
                ChatSignalRequest {
                    channel_id: room.id.clone(),
                    message_id: m2.id,
                    actor: ChatActorSpec::for_session(sid2.clone()),
                    signal: ChatSignalKind::Ack,
                    note: Some("x".repeat(CHAT_SIGNAL_NOTE_MAX_LEN + 1)),
                    remove: false,
                    exclusive_claim: false,
                },
                Some(&info2),
            )
            .is_err()
        );
        assert!(
            hub.apply_signal(
                ChatSignalRequest {
                    channel_id: room.id.clone(),
                    message_id: 999_999,
                    actor: ChatActorSpec::for_session(sid2),
                    signal: ChatSignalKind::Ack,
                    note: None,
                    remove: false,
                    exclusive_claim: false,
                },
                Some(&info2),
            )
            .is_err()
        );

        // Corrupt JSON + InvalidData bytes skipped on reload, while directory at log path errors.
        let room_log = channel_log_path(&chat_dir, &room.id);
        let mut raw_bytes = fs::read(&room_log).unwrap();
        raw_bytes.extend_from_slice(b"{not-valid-json\n");
        raw_bytes.extend_from_slice(&[0xff, 0xfe, b'\n']);
        fs::write(&room_log, raw_bytes).unwrap();
        hub.reload_from_disk().unwrap();
        let (recovered, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: room.id,
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_human(None),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: false,
                },
                None,
            )
            .unwrap();
        assert!(!recovered.messages.is_empty());

        let general_log = channel_log_path(&chat_dir, &ChannelId::default());
        let _ = fs::remove_file(&general_log);
        fs::create_dir_all(&general_log).unwrap();
        let mut state = hub.lock_state().unwrap();
        state.next_message_id = 1;
        assert!(load_channel_logs(&chat_dir, &mut state).is_err());
        assert!(state.next_message_id > 1);
    }

    #[test]
    fn dm_open_preserves_unread_unresolved_mentions_do_not_broadcast_and_thread_reply_keeps_main_cursor()
     {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("agent-alpha", Some("alpha"));
        let (sid2, info2) = test_session("agent-beta", Some("beta"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        sessions.insert(sid2.clone(), info2.clone());

        hub.register_profile(
            ChatRegisterProfileRequest {
                actor: ChatActorSpec::for_session(sid1.clone()),
                handle: Some("alpha".to_string()),
                role: None,
            },
            Some(&info1),
        )
        .unwrap();
        hub.register_profile(
            ChatRegisterProfileRequest {
                actor: ChatActorSpec::for_session(sid2.clone()),
                handle: Some("beta".to_string()),
                role: None,
            },
            Some(&info2),
        )
        .unwrap();

        // Opening a pre-existing DM with unread messages preserves unread counts.
        let (dm, _) = hub
            .open_dm(
                ChatOpenDmRequest {
                    requester: ChatActorSpec::for_session(sid1.clone()),
                    targets: vec!["beta".to_string()],
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        hub.send_message(
            ChatSendMessageRequest {
                channel_id: dm.id.clone(),
                thread_root_id: None,
                also_broadcast_to_channel: false,
                sender: ChatActorSpec::for_session(sid1.clone()),
                body: "ping beta 1".to_string(),
                mentions: Vec::new(),
                wake: Some(false),
            },
            Some(&info1),
            &sessions,
        )
        .unwrap();
        hub.send_message(
            ChatSendMessageRequest {
                channel_id: dm.id.clone(),
                thread_root_id: None,
                also_broadcast_to_channel: false,
                sender: ChatActorSpec::for_session(sid1.clone()),
                body: "ping beta 2".to_string(),
                mentions: Vec::new(),
                wake: Some(false),
            },
            Some(&info1),
            &sessions,
        )
        .unwrap();
        let (reopened, _) = hub
            .open_dm(
                ChatOpenDmRequest {
                    requester: ChatActorSpec::for_session(sid2.clone()),
                    targets: vec!["alpha".to_string()],
                },
                Some(&info2),
                &sessions,
            )
            .unwrap();
        assert_eq!(reopened.unread_count, 2);
        assert_eq!(reopened.unread_mention_count, 2);

        // Unresolved @unknown does not match mentions_only wait or bump unread_mention_count.
        let (room, _) = hub
            .create_channel(
                ChatCreateChannelRequest {
                    name: "r4-room".to_string(),
                    kind: Some(ChannelKind::Public),
                    topic: None,
                    creator: ChatActorSpec::for_session(sid1.clone()),
                    member_targets: vec!["beta".to_string()],
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        let (m1, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: room.id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "note @does_not_exist_handle".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert_eq!(m1.mentions.len(), 1);
        assert_eq!(m1.mentions[0].actor_id, None);
        let (wait_empty, _) = hub
            .wait_for_messages(
                ChatWaitRequest {
                    actor: ChatActorSpec::for_session(sid2.clone()),
                    channel_id: Some(room.id.clone()),
                    thread_root_id: None,
                    after_id: Some(0),
                    mentions_only: true,
                    timeout_ms: 0,
                    mark_read: false,
                },
                Some(&info2),
            )
            .unwrap();
        assert!(wait_empty.messages.is_empty());
        let chs_before = hub
            .list_channels(
                ChatListChannelsRequest {
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    include_archived: false,
                },
                Some(&info2),
            )
            .unwrap();
        let room_view_before = chs_before.iter().find(|c| c.id == room.id).unwrap();
        assert_eq!(room_view_before.unread_count, 1);
        assert_eq!(room_view_before.unread_mention_count, 0);

        // Posting a non-broadcast thread reply preserves the sender's main-channel unread cursor.
        hub.send_message(
            ChatSendMessageRequest {
                channel_id: room.id.clone(),
                thread_root_id: Some(m1.id),
                also_broadcast_to_channel: false,
                sender: ChatActorSpec::for_session(sid2.clone()),
                body: "reply before reading m1".to_string(),
                mentions: Vec::new(),
                wake: Some(false),
            },
            Some(&info2),
            &sessions,
        )
        .unwrap();
        let chs_after = hub
            .list_channels(
                ChatListChannelsRequest {
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    include_archived: false,
                },
                Some(&info2),
            )
            .unwrap();
        let room_view_after = chs_after.iter().find(|c| c.id == room.id).unwrap();
        assert_eq!(room_view_after.unread_count, 1);

        // Reject pre-trim control characters across role, topic, signal note, and mentions.
        assert!(
            hub.register_profile(
                ChatRegisterProfileRequest {
                    actor: ChatActorSpec::for_session(sid1.clone()),
                    handle: None,
                    role: Some("ops\x1b[31m\n".to_string()),
                },
                Some(&info1),
            )
            .is_err()
        );
        assert!(
            hub.create_channel(
                ChatCreateChannelRequest {
                    creator: ChatActorSpec::for_human(None),
                    name: "clean-ctrl-test".to_string(),
                    kind: None,
                    topic: Some("topic\x07".to_string()),
                    member_targets: Vec::new(),
                },
                None,
                &sessions,
            )
            .is_err()
        );
        assert!(
            hub.apply_signal(
                ChatSignalRequest {
                    channel_id: room.id.clone(),
                    message_id: m1.id,
                    actor: ChatActorSpec::for_human(None),
                    signal: ChatSignalKind::Ack,
                    note: Some("note\x1b".to_string()),
                    remove: false,
                    exclusive_claim: false,
                },
                None,
            )
            .is_err()
        );
        let (multiline_sig, _) = hub
            .apply_signal(
                ChatSignalRequest {
                    channel_id: room.id.clone(),
                    message_id: m1.id,
                    actor: ChatActorSpec::for_human(None),
                    signal: ChatSignalKind::Ack,
                    note: Some("line 1\r\nline 2".to_string()),
                    remove: false,
                    exclusive_claim: false,
                },
                None,
            )
            .unwrap();
        assert!(
            multiline_sig
                .message
                .signals
                .iter()
                .any(|s| s.actor_id == HUMAN_ACTOR_ID
                    && s.kind == ChatSignalKind::Ack
                    && s.note.as_deref() == Some("line 1\nline 2"))
        );
        for bad_mention in ["bad\x1btoken", "bad token", &"a".repeat(193)] {
            assert!(
                hub.send_message(
                    ChatSendMessageRequest {
                        channel_id: room.id.clone(),
                        thread_root_id: None,
                        also_broadcast_to_channel: false,
                        sender: ChatActorSpec::for_human(None),
                        body: "check mention validation".to_string(),
                        mentions: vec![bad_mention.to_string()],
                        wake: Some(false),
                    },
                    None,
                    &sessions,
                )
                .is_err()
            );
        }

        // rollback_channel_record truncates torn partial writes cleanly.
        let append_path = channel_log_path(&hub.chat_dir, &room.id);
        let baseline_len = std::fs::metadata(&append_path).unwrap().len();
        {
            let mut f = OpenOptions::new().append(true).open(&append_path).unwrap();
            f.write_all(b"{\"partial_torn\":true").unwrap();
            f.sync_all().unwrap();
        }
        rollback_channel_record(&append_path, baseline_len).unwrap();
        assert_eq!(std::fs::metadata(&append_path).unwrap().len(), baseline_len);

        // DM membership must not appear in list_members().joined_channels.
        let (dm_opened, _) = hub
            .open_dm(
                ChatOpenDmRequest {
                    requester: ChatActorSpec::for_human(None),
                    targets: vec![sid1.as_str().to_string()],
                },
                None,
                &sessions,
            )
            .unwrap();
        let all_members = hub.list_members(&sessions).unwrap();
        for member in &all_members {
            assert!(
                !member.joined_channels.contains(&dm_opened.id),
                "DM channel {} leaked via list_members joined_channels for {}",
                dm_opened.id,
                member.actor_id
            );
        }
        {
            let state = hub.lock_state().unwrap();
            for profile in state.profiles.values() {
                assert!(
                    !profile.joined_channels.contains(&dm_opened.id),
                    "DM channel {} persisted in in-memory profile joined_channels for {}",
                    dm_opened.id,
                    profile.actor_id
                );
            }
        }
        let persisted_meta = load_metadata(&hub.chat_dir).unwrap().unwrap();
        for profile in persisted_meta.profiles.values() {
            assert!(
                !profile.joined_channels.contains(&dm_opened.id),
                "DM channel {} persisted on disk in metadata.json for {}",
                dm_opened.id,
                profile.actor_id
            );
        }

        // wait_for_messages(mentions_only: true, mark_read: true) must not advance the
        // non-DM channel cursor past skipped unmentioned messages, while DM channels still advance.
        let (general_id, _room_id) = (ChannelId::default(), room.id.clone());
        let (unmentioned_msg, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: general_id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_human(None),
                    body: "general status without mention".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                None,
                &sessions,
            )
            .unwrap();
        let (mentioned_msg, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: general_id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_human(None),
                    body: "@alpha check this".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                None,
                &sessions,
            )
            .unwrap();
        let (wait_resp, _) = hub
            .wait_for_messages(
                ChatWaitRequest {
                    actor: ChatActorSpec::for_session(sid1.clone()),
                    channel_id: Some(general_id.clone()),
                    thread_root_id: None,
                    after_id: None,
                    mentions_only: true,
                    timeout_ms: 0,
                    mark_read: true,
                },
                Some(&info1),
            )
            .unwrap();
        assert_eq!(wait_resp.messages.len(), 1);
        assert_eq!(wait_resp.messages[0].id, mentioned_msg.id);
        assert!(wait_resp.latest_id >= mentioned_msg.id);
        let (unread_check, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: general_id.clone(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_session(sid1.clone()),
                    after_id: None,
                    before_id: None,
                    unread_only: true,
                    limit: None,
                    mark_read: false,
                },
                Some(&info1),
            )
            .unwrap();
        assert!(
            unread_check
                .messages
                .iter()
                .any(|m| m.id == unmentioned_msg.id),
            "unmentioned message {} was prematurely marked read",
            unmentioned_msg.id
        );

        let (dm_msg, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: dm_opened.id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_human(None),
                    body: "dm note for session-1".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                None,
                &sessions,
            )
            .unwrap();
        let (dm_wait, _) = hub
            .wait_for_messages(
                ChatWaitRequest {
                    actor: ChatActorSpec::for_session(sid1.clone()),
                    channel_id: Some(dm_opened.id.clone()),
                    thread_root_id: None,
                    after_id: None,
                    mentions_only: true,
                    timeout_ms: 0,
                    mark_read: true,
                },
                Some(&info1),
            )
            .unwrap();
        assert_eq!(dm_wait.messages.len(), 1);
        assert_eq!(dm_wait.messages[0].id, dm_msg.id);
        let (dm_after, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: dm_opened.id,
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_session(sid1),
                    after_id: None,
                    before_id: None,
                    unread_only: true,
                    limit: None,
                    mark_read: false,
                },
                Some(&info1),
            )
            .unwrap();
        assert_eq!(dm_after.channel.unread_count, 0);
    }

    #[test]
    fn wait_for_messages_reads_evicted_disk_history_before_advancing_cursor() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let (sid2, info2) = test_session("session-2", Some("beta"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        sessions.insert(sid2.clone(), info2.clone());
        let ch_id = ChannelId::default();

        let total = MAX_IN_MEMORY_MESSAGES_PER_CHANNEL + 5;
        for i in 1..=total {
            let (msg, _) = hub
                .send_message(
                    ChatSendMessageRequest {
                        channel_id: ch_id.clone(),
                        thread_root_id: None,
                        also_broadcast_to_channel: false,
                        sender: ChatActorSpec::for_session(sid1.clone()),
                        body: format!("msg-{i}"),
                        mentions: Vec::new(),
                        wake: None,
                    },
                    Some(&info1),
                    &sessions,
                )
                .unwrap();
            assert_eq!(msg.id, i as u64);
        }

        let (waited, _) = hub
            .wait_for_messages(
                ChatWaitRequest {
                    actor: ChatActorSpec::for_session(sid2.clone()),
                    channel_id: Some(ch_id.clone()),
                    thread_root_id: None,
                    after_id: None,
                    mentions_only: false,
                    timeout_ms: 0,
                    mark_read: true,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(waited.messages.len(), CHAT_MAX_READ_LIMIT);
        assert_eq!(waited.messages.first().map(|m| m.id), Some(1));
        assert_eq!(
            waited.messages.last().map(|m| m.id),
            Some(CHAT_MAX_READ_LIMIT as u64)
        );
        assert_eq!(waited.latest_id, CHAT_MAX_READ_LIMIT as u64);

        let (next_unread, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    after_id: None,
                    before_id: None,
                    unread_only: true,
                    limit: Some(5),
                    mark_read: false,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(
            next_unread.messages.first().map(|m| m.id),
            Some(CHAT_MAX_READ_LIMIT as u64 + 1)
        );

        let (explicit_after, _) = hub
            .wait_for_messages(
                ChatWaitRequest {
                    actor: ChatActorSpec::for_session(sid2),
                    channel_id: Some(ch_id),
                    thread_root_id: None,
                    after_id: Some(2),
                    mentions_only: false,
                    timeout_ms: 0,
                    mark_read: false,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(explicit_after.messages.first().map(|m| m.id), Some(3));
        assert_eq!(explicit_after.messages.len(), CHAT_MAX_READ_LIMIT);
    }

    #[test]
    fn legacy_persisted_dm_memberships_are_filtered_from_member_profiles() {
        let temp = TestTempDir::new();
        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());

        let hub = ChatHub::open(temp.path());
        hub.register_profile(
            ChatRegisterProfileRequest {
                actor: ChatActorSpec::for_session(sid1.clone()),
                handle: Some("alpha".to_string()),
                role: None,
            },
            Some(&info1),
        )
        .unwrap();
        let (dm_opened, _) = hub
            .open_dm(
                ChatOpenDmRequest {
                    requester: ChatActorSpec::for_human(None),
                    targets: vec![sid1.as_str().to_string()],
                },
                None,
                &sessions,
            )
            .unwrap();
        let chat_dir = hub.chat_dir.clone();
        drop(hub);

        // Seed a legacy metadata.json containing both a known Direct channel ID and an
        // orphaned `dm-*` channel ID alongside `general` in the profile's joined_channels.
        let orphan_dm = ChannelId::new("dm-legacy-orphan").unwrap();
        let actor_id = format!("session:{}", sid1.as_str());
        let mut meta = load_metadata(&chat_dir).unwrap().unwrap();
        let profile = meta.profiles.get_mut(&actor_id).unwrap();
        let expected_non_dm = profile.joined_channels.clone();
        assert!(expected_non_dm.contains(&ChannelId::default()));
        assert!(!expected_non_dm.contains(&dm_opened.id));
        profile.joined_channels.push(dm_opened.id.clone());
        profile.joined_channels.push(orphan_dm.clone());
        persist_metadata(&chat_dir, &meta).unwrap();

        let reopened = ChatHub::open(temp.path());
        let listed = reopened.list_members(&sessions).unwrap();
        let member = listed
            .iter()
            .find(|m| m.actor_id == actor_id)
            .expect("seeded member present");
        assert!(!member.joined_channels.contains(&dm_opened.id));
        assert!(!member.joined_channels.contains(&orphan_dm));
        assert_eq!(member.joined_channels, expected_non_dm);

        let (registered, _) = reopened
            .register_profile(
                ChatRegisterProfileRequest {
                    actor: ChatActorSpec::for_session(sid1),
                    handle: None,
                    role: None,
                },
                Some(&info1),
            )
            .unwrap();
        assert!(!registered.joined_channels.contains(&dm_opened.id));
        assert!(!registered.joined_channels.contains(&orphan_dm));
        assert_eq!(registered.joined_channels, expected_non_dm);
    }

    #[test]
    fn corrupt_metadata_distinguishes_io_error_same_ms_backup_and_missing_metadata_id_recovery() {
        // (1a) Generic I/O error (metadata.json is a directory) fails loudly without renaming.
        let io_temp = TestTempDir::new();
        let io_chat_dir = io_temp.path().join("chat");
        fs::create_dir_all(metadata_path(&io_chat_dir)).unwrap();
        assert!(ChatHub::try_open(io_temp.path()).is_err());
        assert!(
            !fs::read_dir(&io_chat_dir)
                .unwrap()
                .filter_map(Result::ok)
                .any(|e| e
                    .file_name()
                    .to_string_lossy()
                    .starts_with("metadata.json.corrupt-"))
        );
        let fallback_hub = ChatHub::open(io_temp.path());
        assert!(fallback_hub.reload_from_disk().is_err());
        assert!(
            fallback_hub
                .create_channel(
                    ChatCreateChannelRequest {
                        name: "blocked".to_string(),
                        kind: None,
                        topic: None,
                        creator: ChatActorSpec::for_human(None),
                        member_targets: Vec::new(),
                    },
                    None,
                    &HashMap::new(),
                )
                .is_err()
        );
        let send_err = fallback_hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_human(None),
                    body: "blocked send".to_string(),
                    mentions: Vec::new(),
                    wake: None,
                },
                None,
                &HashMap::new(),
            )
            .unwrap_err();
        assert!(
            send_err
                .to_string()
                .contains("chat metadata unavailable after load error"),
            "unexpected send_err: {send_err:?}"
        );
        assert!(
            send_err
                .to_string()
                .split_once("metadata.json: ")
                .is_some_and(|(_, cause)| !cause.is_empty()),
            "expected preserved io::Error cause chain in metadata_load_error, got: {send_err:?}"
        );
        assert!(
            !channel_log_path(&io_chat_dir, &ChannelId::default()).exists(),
            "send_message on load-errored hub must not append channel log before refusing"
        );
        assert!(metadata_path(&io_chat_dir).is_dir());

        // Seed a persisted message, corrupt metadata with an I/O directory, and confirm
        // apply_signal refuses via ensure_metadata_writable without appending to disk log.
        let sig_temp = TestTempDir::new();
        let sig_hub = ChatHub::open(sig_temp.path());
        let seeded = sig_hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_human(None),
                    body: "seeded message".to_string(),
                    mentions: Vec::new(),
                    wake: None,
                },
                None,
                &HashMap::new(),
            )
            .unwrap();
        let sig_log_path = channel_log_path(&sig_temp.path().join("chat"), &ChannelId::default());
        let pre_len = fs::metadata(&sig_log_path).unwrap().len();
        fs::remove_file(metadata_path(&sig_temp.path().join("chat"))).unwrap();
        fs::create_dir_all(metadata_path(&sig_temp.path().join("chat"))).unwrap();
        let blocked_sig_hub = ChatHub::open(sig_temp.path());
        let sig_err = blocked_sig_hub
            .apply_signal(
                ChatSignalRequest {
                    channel_id: ChannelId::default(),
                    message_id: seeded.0.id,
                    actor: ChatActorSpec::for_human(None),
                    signal: ChatSignalKind::Ack,
                    note: None,
                    remove: false,
                    exclusive_claim: false,
                },
                None,
            )
            .unwrap_err();
        assert!(
            sig_err
                .to_string()
                .contains("chat metadata unavailable after load error"),
            "unexpected sig_err: {sig_err:?}"
        );
        assert_eq!(fs::metadata(&sig_log_path).unwrap().len(), pre_len);

        // Non-vacuous check: wait_for_messages(mark_read: true) as @human (profile_dirty == false)
        // matches an unread agent message and refuses under metadata_load_error without overwriting metadata.json.
        let wait_temp = TestTempDir::new();
        let wait_chat_dir = wait_temp.path().join("chat");
        let wait_hub = ChatHub::open(wait_temp.path());
        let (wait_sid, wait_info) = test_session("session-wait", Some("waiter-alpha"));
        let mut wait_sessions = HashMap::new();
        wait_sessions.insert(wait_sid.clone(), wait_info.clone());
        let (unread_for_human, _) = wait_hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(wait_sid),
                    body: "unread update for human".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&wait_info),
                &wait_sessions,
            )
            .unwrap();
        fs::remove_file(metadata_path(&wait_chat_dir)).unwrap();
        fs::create_dir_all(metadata_path(&wait_chat_dir)).unwrap();
        assert!(wait_hub.reload_from_disk().is_err());
        fs::remove_dir(metadata_path(&wait_chat_dir)).unwrap();
        let sentinel = "{\"sentinel\":true}";
        fs::write(metadata_path(&wait_chat_dir), sentinel).unwrap();
        let (non_vacuous_match, _) = wait_hub
            .wait_for_messages(
                ChatWaitRequest {
                    actor: ChatActorSpec::for_human(None),
                    channel_id: Some(ChannelId::default()),
                    thread_root_id: None,
                    after_id: Some(0),
                    mentions_only: false,
                    timeout_ms: 0,
                    mark_read: false,
                },
                None,
            )
            .unwrap();
        assert_eq!(non_vacuous_match.messages.len(), 1);
        assert_eq!(non_vacuous_match.messages[0].id, unread_for_human.id);
        let wait_err = wait_hub
            .wait_for_messages(
                ChatWaitRequest {
                    actor: ChatActorSpec::for_human(None),
                    channel_id: Some(ChannelId::default()),
                    thread_root_id: None,
                    after_id: Some(0),
                    mentions_only: false,
                    timeout_ms: 0,
                    mark_read: true,
                },
                None,
            )
            .unwrap_err();
        assert!(
            wait_err
                .to_string()
                .contains("chat metadata unavailable after load error"),
            "unexpected wait_err: {wait_err:?}"
        );
        assert_eq!(
            fs::read_to_string(metadata_path(&wait_chat_dir)).unwrap(),
            sentinel
        );

        // (1a) Two corrupt JSON metadata preservations in the same millisecond keep distinct backups.
        let temp = TestTempDir::new();
        let chat_dir = temp.path().join("chat");
        fs::create_dir_all(&chat_dir).unwrap();
        fs::write(metadata_path(&chat_dir), "{first-corrupt").unwrap();
        preserve_corrupt_metadata(&chat_dir).unwrap();
        fs::write(metadata_path(&chat_dir), "{second-corrupt").unwrap();
        preserve_corrupt_metadata(&chat_dir).unwrap();
        let backups: Vec<PathBuf> = fs::read_dir(&chat_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("metadata.json.corrupt-"))
            })
            .collect();
        assert_eq!(backups.len(), 2);

        // (1c) Missing metadata scans surviving channels/*.jsonl for highest_id to avoid collisions,
        // and reload_from_disk tolerates one unreadable sibling .jsonl without aborting healthy channels.
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        let (ops, _) = hub
            .create_channel(
                ChatCreateChannelRequest {
                    name: "ops".to_string(),
                    kind: None,
                    topic: None,
                    creator: ChatActorSpec::for_session(sid1.clone()),
                    member_targets: Vec::new(),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        let (ops_msg, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ops.id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "surviving ops message".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        drop(hub);

        // Remove metadata.json while ops.jsonl remains on disk.
        fs::remove_file(metadata_path(&chat_dir)).unwrap();
        let recovered = ChatHub::open(temp.path());
        let (general_msg, _) = recovered
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1),
                    body: "after missing metadata".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert!(
            general_msg.id > ops_msg.id,
            "expected new id {} > surviving ops id {}",
            general_msg.id,
            ops_msg.id
        );

        // Replace #general log with a directory so #general fails to load while ops.jsonl stays healthy.
        let general_log = channel_log_path(&chat_dir, &ChannelId::default());
        let _ = fs::remove_file(&general_log);
        fs::create_dir_all(&general_log).unwrap();
        let mut meta = load_metadata(&chat_dir).unwrap().unwrap();
        meta.channels.insert(
            ops.id.clone(),
            PersistedChannel {
                id: ops.id.clone(),
                name: "ops".to_string(),
                kind: ChannelKind::Public,
                topic: None,
                repo_root: None,
                member_ids: vec![HUMAN_ACTOR_ID.to_string()],
                created_at_ms: 1,
                last_message_id: ops_msg.id,
                last_activity_ms: 1,
                archived: false,
            },
        );
        meta.next_message_id = ops_msg.id + 10;
        persist_metadata(&chat_dir, &meta).unwrap();

        recovered.reload_from_disk().unwrap();
        let (ops_read, _) = recovered
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ops.id,
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_human(None),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: false,
                },
                None,
            )
            .unwrap();
        assert_eq!(ops_read.messages.len(), 1);
        assert_eq!(ops_read.messages[0].id, ops_msg.id);
        assert!(recovered.lock_state().unwrap().next_message_id >= ops_msg.id + 10);
    }

    #[test]
    fn send_message_preserves_unread_cursor_when_unseen_exists_and_unread_only_skips_self() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let (sid2, info2) = test_session("session-2", Some("beta"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        sessions.insert(sid2.clone(), info2.clone());
        let ch_id = ChannelId::default();

        // Register sid2 and seed baseline cursor at 0.
        hub.register_profile(
            ChatRegisterProfileRequest {
                actor: ChatActorSpec::for_session(sid2.clone()),
                handle: Some("beta".to_string()),
                role: None,
            },
            Some(&info2),
        )
        .unwrap();

        // sid1 posts a top-level message (msg 1).
        let (m1, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "unread from alpha".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();

        // sid2 posts a top-level message (msg 2) without reading m1: cursor must NOT advance past m1.
        let (m2, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid2.clone()),
                    body: "beta replies without reading".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info2),
                &sessions,
            )
            .unwrap();
        assert_eq!(
            hub.read_messages(
                ChatReadMessagesRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    after_id: None,
                    before_id: None,
                    unread_only: true,
                    limit: None,
                    mark_read: false,
                },
                Some(&info2),
            )
            .unwrap()
            .0
            .messages
            .iter()
            .map(|m| m.id)
            .collect::<Vec<_>>(),
            vec![m1.id]
        );

        // Now sid2 reads m1 with mark_read: true -> cursor reaches m1.id.
        let (read_after, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    after_id: None,
                    before_id: None,
                    unread_only: true,
                    limit: None,
                    mark_read: true,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(read_after.last_read_id, m1.id);

        // sid2 posts an also_broadcast_to_channel thread reply (id > cursor) and a non-broadcast reply by sid1.
        let (self_broadcast, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: Some(m1.id),
                    also_broadcast_to_channel: true,
                    sender: ChatActorSpec::for_session(sid2.clone()),
                    body: "self broadcast reply".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info2),
                &sessions,
            )
            .unwrap();
        assert!(self_broadcast.id > m1.id);

        // unread_only: true must NOT return sid2's own broadcast thread reply.
        let (unread_self_check, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    after_id: None,
                    before_id: None,
                    unread_only: true,
                    limit: None,
                    mark_read: false,
                },
                Some(&info2),
            )
            .unwrap();
        assert!(unread_self_check.messages.is_empty());

        // A non-broadcast thread reply by sid1 is not visible in the main stream, so sid2's next
        // top-level send DOES advance sid2's cursor cleanly.
        hub.send_message(
            ChatSendMessageRequest {
                channel_id: ch_id.clone(),
                thread_root_id: Some(m1.id),
                also_broadcast_to_channel: false,
                sender: ChatActorSpec::for_session(sid1.clone()),
                body: "hidden thread reply".to_string(),
                mentions: Vec::new(),
                wake: Some(false),
            },
            Some(&info1),
            &sessions,
        )
        .unwrap();
        let (m5, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid2.clone()),
                    body: "top-level after caught up".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info2),
                &sessions,
            )
            .unwrap();
        assert_eq!(
            hub.lock_state()
                .unwrap()
                .cursors
                .get(&format!("session:{}", sid2.as_str()))
                .and_then(|m| m.get(&ch_id))
                .copied(),
            Some(m5.id)
        );
        assert!(m2.id < m5.id);

        // Evicted disk history case: sid1 sends MAX_IN_MEMORY_MESSAGES_PER_CHANNEL + 2 messages
        // where only the oldest (before in-memory ring) is by sid1 and the rest are by sid2?
        // Actually send 1 unseen from sid1, then fill in-memory ring with sid2's own messages so
        // sid1's unseen message is evicted from memory, then sid2 sends top-level -> must NOT skip!
        let (evicted_unseen, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1),
                    body: "will be evicted".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        for i in 0..MAX_IN_MEMORY_MESSAGES_PER_CHANNEL {
            hub.send_message(
                ChatSendMessageRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid2.clone()),
                    body: format!("filler-{i}"),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info2),
                &sessions,
            )
            .unwrap();
        }
        let cursor_after_eviction = hub
            .lock_state()
            .unwrap()
            .cursors
            .get(&format!("session:{}", sid2.as_str()))
            .and_then(|m| m.get(&ch_id))
            .copied()
            .unwrap_or(0);
        assert!(
            cursor_after_eviction < evicted_unseen.id,
            "cursor {cursor_after_eviction} overadvanced past evicted unseen message {}",
            evicted_unseen.id
        );
    }

    #[test]
    fn handle_normalization_case_insensitive_uniqueness_and_no_stale_handle_hijack() {
        // (3a) default_session_handle normalizes `{prefix}-{session_id}` when no label/worktree.
        let messy_sid = SessionId::new("My_Session.ID_123").unwrap();
        let messy_info = SessionChatInfo {
            session_id: messy_sid.clone(),
            custom_label: None,
            agent_kind: Some(AgentKind::Claude),
            repo_name: None,
            repo_root: None,
            worktree_leaf: None,
            exited: false,
            active_recently: false,
        };
        let default_h = default_session_handle(&messy_sid, Some(&messy_info));
        assert_eq!(default_h, normalize_handle(&default_h).unwrap());
        assert!(!default_h.contains('.'));
        assert!(default_h.chars().all(|c| !c.is_ascii_uppercase()));

        // (3b) unique_handle_for compares case-insensitively.
        let mut profiles = BTreeMap::new();
        profiles.insert(
            "session:s1".to_string(),
            PersistedProfile {
                actor_id: "session:s1".to_string(),
                kind: ChatAuthorKind::Agent,
                session_id: Some(SessionId::new("s1").unwrap()),
                agent_kind: Some(AgentKind::Claude),
                handle: "Alpha".to_string(),
                role: None,
                joined_channels: Vec::new(),
                updated_at_ms: 1,
            },
        );
        assert_eq!(unique_handle_for(&profiles, "alpha", None), "alpha-2");

        // (3c) Registered session with custom handle cannot be resolved by its old default handle.
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let sid1 = SessionId::new("session-1").unwrap();
        let info1 = SessionChatInfo {
            session_id: sid1.clone(),
            custom_label: None,
            agent_kind: Some(AgentKind::Claude),
            repo_name: Some("triage".to_string()),
            repo_root: Some("/tmp/triage".to_string()),
            worktree_leaf: Some("shared-leaf".to_string()),
            exited: false,
            active_recently: false,
        };
        let sid2 = SessionId::new("session-2").unwrap();
        let info2 = SessionChatInfo {
            session_id: sid2.clone(),
            ..info1.clone()
        };
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        sessions.insert(sid2.clone(), info2);

        hub.register_profile(
            ChatRegisterProfileRequest {
                actor: ChatActorSpec::for_session(sid1.clone()),
                handle: Some("custom-one".to_string()),
                role: None,
            },
            Some(&info1),
        )
        .unwrap();

        let (sent, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_human(None),
                    body: "ping @claude-shared-leaf".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                None,
                &sessions,
            )
            .unwrap();
        assert_eq!(
            sent.mentions[0].actor_id.as_deref(),
            Some("session:session-2"),
            "stale default handle resolved to registered session-1 instead of unregistered session-2"
        );
    }

    #[test]
    fn list_members_updates_kind_and_agent_kind_on_shell_to_agent_transition() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let sid = SessionId::new("shell-to-agent").unwrap();
        let mut info = SessionChatInfo {
            session_id: sid.clone(),
            custom_label: Some("worker".to_string()),
            agent_kind: None,
            repo_name: None,
            repo_root: None,
            worktree_leaf: None,
            exited: false,
            active_recently: true,
        };
        let mut sessions = HashMap::new();
        sessions.insert(sid.clone(), info.clone());

        let initial = hub.list_members(&sessions).unwrap();
        let shell_member = initial
            .iter()
            .find(|m| m.session_id.as_ref() == Some(&sid))
            .unwrap();
        assert_eq!(shell_member.kind, ChatAuthorKind::Shell);
        assert_eq!(shell_member.agent_kind, None);

        info.agent_kind = Some(AgentKind::Claude);
        sessions.insert(sid.clone(), info);

        let updated = hub.list_members(&sessions).unwrap();
        let agent_member = updated
            .iter()
            .find(|m| m.session_id.as_ref() == Some(&sid))
            .unwrap();
        assert_eq!(agent_member.kind, ChatAuthorKind::Agent);
        assert_eq!(agent_member.agent_kind, Some(AgentKind::Claude));

        let persisted = load_metadata(&hub.chat_dir).unwrap().unwrap();
        let persisted_profile = persisted
            .profiles
            .get(&format!("session:{}", sid.as_str()))
            .unwrap();
        assert_eq!(persisted_profile.kind, ChatAuthorKind::Agent);
        assert_eq!(persisted_profile.agent_kind, Some(AgentKind::Claude));
    }

    #[test]
    fn direct_channel_errors_match_nonexistent_channel_for_non_members() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let (sid2, info2) = test_session("session-2", Some("beta"));
        let (sid3, info3) = test_session("session-3", Some("outsider"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        sessions.insert(sid2.clone(), info2);
        sessions.insert(sid3.clone(), info3.clone());

        let (dm, _) = hub
            .open_dm(
                ChatOpenDmRequest {
                    requester: ChatActorSpec::for_session(sid1),
                    targets: vec![sid2.as_str().to_string()],
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        let missing_dm = ChannelId::new("dm-does-not-exist-0000").unwrap();

        let err_existing_read = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: dm.id.clone(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_session(sid3.clone()),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: false,
                },
                Some(&info3),
            )
            .unwrap_err()
            .to_string();
        let err_missing_read = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: missing_dm.clone(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_session(sid3.clone()),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: false,
                },
                Some(&info3),
            )
            .unwrap_err()
            .to_string();
        assert_eq!(err_existing_read, format!("channel '{}' not found", dm.id));
        assert_eq!(
            err_missing_read,
            format!("channel '{missing_dm}' not found")
        );

        let err_existing_join = hub
            .join_leave_channel(
                ChatJoinLeaveChannelRequest {
                    channel_id: dm.id.clone(),
                    actor: ChatActorSpec::for_session(sid3.clone()),
                    join: true,
                },
                Some(&info3),
            )
            .unwrap_err()
            .to_string();
        let err_missing_join = hub
            .join_leave_channel(
                ChatJoinLeaveChannelRequest {
                    channel_id: missing_dm.clone(),
                    actor: ChatActorSpec::for_session(sid3.clone()),
                    join: true,
                },
                Some(&info3),
            )
            .unwrap_err()
            .to_string();
        assert_eq!(err_existing_join, format!("channel '{}' not found", dm.id));
        assert_eq!(
            err_missing_join,
            format!("channel '{missing_dm}' not found")
        );

        let err_existing_send = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: dm.id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid3.clone()),
                    body: "probe".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info3),
                &sessions,
            )
            .unwrap_err()
            .to_string();
        let err_existing_wait = hub
            .wait_for_messages(
                ChatWaitRequest {
                    actor: ChatActorSpec::for_session(sid3),
                    channel_id: Some(dm.id.clone()),
                    thread_root_id: None,
                    after_id: None,
                    mentions_only: false,
                    timeout_ms: 0,
                    mark_read: false,
                },
                Some(&info3),
            )
            .unwrap_err()
            .to_string();
        assert_eq!(err_existing_send, format!("channel '{}' not found", dm.id));
        assert_eq!(err_existing_wait, format!("channel '{}' not found", dm.id));
    }

    #[test]
    fn wake_nudge_tokens_prevent_stale_release_and_ignore_removed_actors() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let (sid2, info2) = test_session("session-2", Some("beta"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        sessions.insert(sid2.clone(), info2.clone());

        let token1 = hub.reserve_wake_nudge(&sid2).expect("first reservation");
        assert!(hub.reserve_wake_nudge(&sid2).is_none());

        // wait_for_messages clears cooldown, allowing a second reservation token2.
        hub.wait_for_messages(
            ChatWaitRequest {
                actor: ChatActorSpec::for_session(sid2.clone()),
                channel_id: Some(ChannelId::default()),
                thread_root_id: None,
                after_id: None,
                mentions_only: false,
                timeout_ms: 0,
                mark_read: false,
            },
            Some(&info2),
        )
        .unwrap();
        let token2 = hub
            .reserve_wake_nudge(&sid2)
            .expect("second reservation after wait");
        assert_ne!(token1, token2);

        // Stale release with token1 must NOT clear token2's reservation.
        hub.release_wake_nudge(&sid2, token1);
        assert!(
            hub.reserve_wake_nudge(&sid2).is_none(),
            "stale token1 release cleared active token2 cooldown"
        );

        // Matching release with token2 clears it cleanly.
        hub.release_wake_nudge(&sid2, token2);
        assert!(hub.reserve_wake_nudge(&sid2).is_some());

        // Removing sid2 clears last_wake_at and prevents future reserve/record/send wakes from leaking.
        hub.on_session_removed(&sid2);
        assert!(!hub.lock_state().unwrap().last_wake_at.contains_key(&sid2));
        assert!(hub.reserve_wake_nudge(&sid2).is_none());
        hub.record_wake_nudge(&sid2);
        assert!(!hub.lock_state().unwrap().last_wake_at.contains_key(&sid2));

        let (_, dispatch) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1),
                    body: "ping @beta".to_string(),
                    mentions: Vec::new(),
                    wake: Some(true),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert!(dispatch.wake_targets.is_empty());
        assert!(!hub.lock_state().unwrap().last_wake_at.contains_key(&sid2));
    }

    #[test]
    fn append_channel_record_repairs_unterminated_trailing_fragment() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        let ch_id = ChannelId::default();

        // Seed a torn trailing fragment without a trailing newline in general.jsonl.
        let log_path = channel_log_path(&hub.chat_dir, &ch_id);
        fs::create_dir_all(log_path.parent().unwrap()).unwrap();
        fs::write(&log_path, b"{\"torn\":").unwrap();

        let (sent, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ch_id.clone(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1),
                    body: "cleanly separated record".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();

        let loaded = load_single_channel_log(&hub.chat_dir, &ch_id)
            .unwrap()
            .unwrap();
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].id, sent.id);
        assert_eq!(loaded[0].body, "cleanly separated record");

        // Rollback after an append with leading-newline repair restores exact prev_len.
        let no_nl_path = temp.path().join("chat").join("channels").join("rb.jsonl");
        fs::write(&no_nl_path, b"{\"torn\":").unwrap();
        let prev_len = fs::metadata(&no_nl_path).unwrap().len();
        let rb_ch = ChannelId::new("rb").unwrap();
        let (returned_path, returned_len) = hub
            .append_channel_record(&rb_ch, &ChatLogRecord::Message { message: sent })
            .unwrap();
        assert_eq!(returned_len, prev_len);
        rollback_channel_record(&returned_path, returned_len).unwrap();
        assert_eq!(fs::read(&no_nl_path).unwrap(), b"{\"torn\":");
    }

    #[test]
    fn wait_for_messages_thread_mark_read_preserves_main_channel_cursor() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let (sid2, info2) = test_session("session-2", Some("beta"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        sessions.insert(sid2.clone(), info2.clone());

        let (root, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "root post".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        let (main_unread, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "unread main post".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        let (thread_reply, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: Some(root.id),
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1),
                    body: "thread reply".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();

        let waited = hub
            .wait_for_messages(
                ChatWaitRequest {
                    actor: ChatActorSpec::for_session(sid2.clone()),
                    channel_id: Some(ChannelId::default()),
                    thread_root_id: Some(root.id),
                    mentions_only: false,
                    after_id: None,
                    mark_read: true,
                    timeout_ms: 0,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(
            waited.0.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![root.id, thread_reply.id]
        );

        // Thread-scoped wait with mark_read must not skip unread main-channel messages.
        let unread_main = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_session(sid2),
                    after_id: None,
                    before_id: None,
                    unread_only: true,
                    limit: None,
                    mark_read: false,
                },
                Some(&info2),
            )
            .unwrap();
        assert!(
            unread_main
                .0
                .messages
                .iter()
                .any(|m| m.id == main_unread.id),
            "expected main unread #{} to stay unread, got {:?}",
            main_unread.id,
            unread_main.0.messages
        );
    }

    #[test]
    fn send_main_message_preserves_cursor_across_unseen_thread_reply() {
        let temp = TestTempDir::new();
        let hub = ChatHub::try_open(temp.path()).unwrap();
        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let (sid2, info2) = test_session("session-2", Some("beta"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());
        sessions.insert(sid2.clone(), info2.clone());

        let (root, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "root thread".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        hub.mark_read(
            ChatMarkReadRequest {
                channel_id: ChannelId::default(),
                viewer: ChatActorSpec::for_session(sid2.clone()),
                last_read_id: Some(root.id),
            },
            Some(&info2),
        )
        .unwrap();

        let (reply, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: Some(root.id),
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1),
                    body: "@beta please check this".to_string(),
                    mentions: vec!["beta".to_string()],
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();

        // Agent beta posts a main-channel update before polling chat_wait.
        hub.send_message(
            ChatSendMessageRequest {
                channel_id: ChannelId::default(),
                thread_root_id: None,
                also_broadcast_to_channel: false,
                sender: ChatActorSpec::for_session(sid2.clone()),
                body: "finished tests, checking chat".to_string(),
                mentions: Vec::new(),
                wake: Some(false),
            },
            Some(&info2),
            &sessions,
        )
        .unwrap();

        let (waited, _) = hub
            .wait_for_messages(
                ChatWaitRequest {
                    actor: ChatActorSpec::for_session(sid2),
                    channel_id: Some(ChannelId::default()),
                    thread_root_id: None,
                    mentions_only: true,
                    after_id: None,
                    mark_read: false,
                    timeout_ms: 0,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(
            waited.messages.iter().map(|m| m.id).collect::<Vec<_>>(),
            vec![reply.id]
        );
    }

    #[test]
    fn handover_freeze_blocks_writes_unblocks_waiters_and_unfreeze_restores() {
        let temp = TestTempDir::new();
        let hub = std::sync::Arc::new(ChatHub::try_open(temp.path()).unwrap());
        let (sid1, info1) = test_session("session-1", Some("alpha"));
        let mut sessions = HashMap::new();
        sessions.insert(sid1.clone(), info1.clone());

        let wait_hub = std::sync::Arc::clone(&hub);
        let wait_sid = sid1.clone();
        let wait_info = info1.clone();
        let wait_handle = std::thread::spawn(move || {
            wait_hub.wait_for_messages(
                ChatWaitRequest {
                    actor: ChatActorSpec::for_session(wait_sid),
                    channel_id: Some(ChannelId::default()),
                    thread_root_id: None,
                    mentions_only: false,
                    after_id: None,
                    mark_read: false,
                    timeout_ms: 5_000,
                },
                Some(&wait_info),
            )
        });
        std::thread::sleep(Duration::from_millis(40));

        hub.freeze_for_handover();
        let waited = wait_handle.join().unwrap().unwrap();
        assert!(waited.0.messages.is_empty());

        let write_err = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "blocked while frozen".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap_err();
        assert!(write_err.to_string().contains("handing over"));

        hub.unfreeze_handover();
        let (posted, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1),
                    body: "allowed after unfreeze".to_string(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        assert_eq!(posted.body, "allowed after unfreeze");
    }

    #[test]
    fn non_broadcast_thread_reply_mentions_increment_channel_unread_mention_count() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("s-alpha", Some("alpha"));
        let (sid2, info2) = test_session("s-beta", Some("beta"));
        let sessions =
            HashMap::from([(sid1.clone(), info1.clone()), (sid2.clone(), info2.clone())]);

        let (root, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "root post".into(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        let (_, _) = hub
            .mark_read(
                ChatMarkReadRequest {
                    channel_id: ChannelId::default(),
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    last_read_id: Some(root.id),
                },
                Some(&info2),
            )
            .unwrap();

        let (_, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: Some(root.id),
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1),
                    body: "@beta please review thread".into(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();

        let beta_channels = hub
            .list_channels(
                ChatListChannelsRequest {
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    include_archived: false,
                },
                Some(&info2),
            )
            .unwrap();
        let general = beta_channels
            .into_iter()
            .find(|c| c.id == ChannelId::default())
            .unwrap();
        assert_eq!(general.unread_count, 0);
        assert_eq!(general.unread_mention_count, 1);

        // Reading only the main stream does not clear thread-only mention unreads.
        let (main_read, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: true,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(main_read.channel.unread_mention_count, 1);

        // Reading the thread with mark_read advances past the thread-only reply when no
        // unread main-stream messages sit before it, clearing unread_mention_count.
        let (thread_read, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: Some(root.id),
                    viewer: ChatActorSpec::for_session(sid2),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: true,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(thread_read.channel.unread_count, 0);
        assert_eq!(thread_read.channel.unread_mention_count, 0);
    }

    #[test]
    fn merge_channel_history_prefers_in_mem_signals_and_replies_over_stale_disk() {
        let make_msg = |id: u64, reply_count: u32, signals: Vec<ChatSignal>| ChatMessage {
            id,
            channel_id: ChannelId::default(),
            thread_root_id: None,
            also_broadcast_to_channel: false,
            author_id: "session:s1".into(),
            author_handle: "s1".into(),
            author_kind: ChatAuthorKind::Agent,
            author_session_id: Some(SessionId::new("s1").unwrap()),
            body: format!("msg {id}"),
            mentions: Vec::new(),
            signals,
            reply_count,
            latest_reply_at_ms: None,
            created_at_ms: id,
        };
        let sig = ChatSignal {
            kind: ChatSignalKind::Claim,
            actor_id: "session:s2".into(),
            actor_handle: "s2".into(),
            note: None,
            updated_at_ms: 99,
        };
        let disk = vec![
            make_msg(1, 0, Vec::new()),
            make_msg(2, 0, Vec::new()),
            make_msg(3, 0, Vec::new()),
        ];
        let in_mem = VecDeque::from([make_msg(2, 4, vec![sig]), make_msg(3, 1, Vec::new())]);
        let merged = merge_channel_history(Some(&disk), Some(&in_mem));
        assert_eq!(merged.len(), 3);
        assert_eq!(merged[0].id, 1);
        assert_eq!(merged[1].reply_count, 4);
        assert_eq!(merged[1].signals.len(), 1);
        assert_eq!(merged[2].reply_count, 1);
    }

    #[test]
    fn collect_wait_matches_merges_concurrent_in_mem_message_sent_while_disk_loaded() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("s-alpha", Some("alpha"));
        let (sid2, info2) = test_session("s-beta", Some("beta"));
        let sessions =
            HashMap::from([(sid1.clone(), info1.clone()), (sid2.clone(), info2.clone())]);

        for idx in 1..=(MAX_IN_MEMORY_MESSAGES_PER_CHANNEL + 5) {
            hub.send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: format!("filler {idx}"),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        }
        let disk = load_single_channel_log(&hub.chat_dir, &ChannelId::default())
            .unwrap()
            .unwrap();

        // Simulate a concurrent post M arriving into in_mem after disk was read off-lock.
        let (late_msg, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1),
                    body: "@beta concurrent late arrival".into(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        let state = hub.lock_state().unwrap();
        let actor_spec = ChatActorSpec::for_session(sid2);
        let actor_id = actor_spec.canonical_actor_id();
        let request = ChatWaitRequest {
            actor: actor_spec,
            channel_id: Some(ChannelId::default()),
            thread_root_id: None,
            mentions_only: true,
            after_id: None,
            mark_read: false,
            timeout_ms: 0,
        };
        let current_seq = state
            .channel_log_seq
            .get(&ChannelId::default())
            .copied()
            .unwrap_or(0);
        let preloaded = HashMap::from([(ChannelId::default(), (current_seq, Some(disk)))]);
        let mut disk_checked = HashMap::new();
        let collected =
            collect_wait_matches(&state, &actor_id, &request, &mut disk_checked, &preloaded);
        match collected {
            WaitCollection::Matches(msgs) => {
                assert!(msgs.iter().any(|m| m.id == late_msg.id));
            }
            WaitCollection::NeedDisk(_) => panic!("expected merged wait matches"),
        }
    }

    #[test]
    fn apply_signal_concurrent_evicted_exclusive_claim_is_atomic() {
        let temp = TestTempDir::new();
        let hub = std::sync::Arc::new(ChatHub::open(temp.path()));
        let (sid1, info1) = test_session("s-alpha", Some("alpha"));
        let (sid2, info2) = test_session("s-beta", Some("beta"));
        let (sid3, info3) = test_session("s-gamma", Some("gamma"));
        let sessions = HashMap::from([
            (sid1.clone(), info1.clone()),
            (sid2.clone(), info2.clone()),
            (sid3.clone(), info3.clone()),
        ]);

        let (evicted_root, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "evicted claimable task".into(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        for idx in 1..=(MAX_IN_MEMORY_MESSAGES_PER_CHANNEL + 5) {
            hub.send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: format!("filler {idx}"),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        }

        // Two threads race exclusive_claim on the evicted message.
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let run_claim = |sid: SessionId, info: SessionChatInfo| {
            let hub = std::sync::Arc::clone(&hub);
            let barrier = std::sync::Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                hub.apply_signal(
                    ChatSignalRequest {
                        channel_id: ChannelId::default(),
                        message_id: evicted_root.id,
                        actor: ChatActorSpec::for_session(sid),
                        signal: ChatSignalKind::Claim,
                        note: None,
                        remove: false,
                        exclusive_claim: true,
                    },
                    Some(&info),
                )
                .unwrap()
                .0
            })
        };
        let t1 = run_claim(sid2, info2);
        let t2 = run_claim(sid3, info3);
        let r1 = t1.join().unwrap();
        let r2 = t2.join().unwrap();
        assert_ne!(r1.applied, r2.applied, "expected exactly one claim winner");
        let persisted = load_single_channel_log(&hub.chat_dir, &ChannelId::default())
            .unwrap()
            .unwrap()
            .into_iter()
            .find(|m| m.id == evicted_root.id)
            .unwrap();
        assert_eq!(persisted.signals.len(), 1);
    }

    #[test]
    fn merge_channel_history_handles_empty_in_mem_without_duplicating_disk() {
        let temp = TestTempDir::new();
        let ch_id = ChannelId::default();
        let path = channel_log_path(temp.path(), &ch_id);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "").unwrap();
        let hub = ChatHub::open(temp.path());
        assert!(!hub.lock_state().unwrap().messages.contains_key(&ch_id));

        let disk = vec![ChatMessage {
            id: 1,
            channel_id: ch_id,
            thread_root_id: None,
            also_broadcast_to_channel: false,
            author_id: "session:s1".into(),
            author_handle: "s1".into(),
            author_kind: ChatAuthorKind::Agent,
            author_session_id: Some(SessionId::new("s1").unwrap()),
            body: "only once".into(),
            mentions: Vec::new(),
            signals: Vec::new(),
            reply_count: 0,
            latest_reply_at_ms: None,
            created_at_ms: 1,
        }];
        let empty = VecDeque::new();
        let merged = merge_channel_history(Some(&disk), Some(&empty));
        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].id, 1);
    }

    #[test]
    fn thread_read_mark_read_preserves_unread_mentions_in_other_threads() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("s-alpha", Some("alpha"));
        let (sid2, info2) = test_session("s-beta", Some("beta"));
        let sessions =
            HashMap::from([(sid1.clone(), info1.clone()), (sid2.clone(), info2.clone())]);

        let (root_a, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "thread A root".into(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        let (root_b, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "thread B root".into(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        hub.mark_read(
            ChatMarkReadRequest {
                channel_id: ChannelId::default(),
                viewer: ChatActorSpec::for_session(sid2.clone()),
                last_read_id: Some(root_b.id),
            },
            Some(&info2),
        )
        .unwrap();

        let (mention_b, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: Some(root_b.id),
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "@beta check thread B".into(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        hub.send_message(
            ChatSendMessageRequest {
                channel_id: ChannelId::default(),
                thread_root_id: Some(root_a.id),
                also_broadcast_to_channel: false,
                sender: ChatActorSpec::for_session(sid1),
                body: "later reply in thread A".into(),
                mentions: Vec::new(),
                wake: Some(false),
            },
            Some(&info1),
            &sessions,
        )
        .unwrap();

        // Reading Thread A must not skip unread mention in Thread B.
        let (read_a, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: Some(root_a.id),
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: true,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(read_a.last_read_id, root_b.id);
        assert_eq!(read_a.channel.unread_mention_count, 1);

        // Reading Thread B still leaves reply in Thread A (no unread other replies after it
        // once Thread B is caught up) - reading Thread A afterward clears cursor to the end.
        let (read_b, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: Some(root_b.id),
                    viewer: ChatActorSpec::for_session(sid2),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: true,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(read_b.last_read_id, mention_b.id);
        assert_eq!(read_b.channel.unread_mention_count, 0);
    }

    #[test]
    fn channel_log_path_escapes_windows_reserved_device_stems() {
        let dir = Path::new("/tmp/chat-test");
        for reserved in [
            "con", "nul", "prn", "aux", "com1", "lpt9", "con.1", "nul:ops", "aux.txt",
        ] {
            let ch = ChannelId::new(reserved).unwrap();
            let path = channel_log_path(dir, &ch);
            let stem = path.file_stem().unwrap().to_string_lossy();
            let first_dot = stem.split('.').next().unwrap_or("");
            assert_ne!(
                first_dot.to_ascii_uppercase(),
                reserved
                    .split(['.', ':'])
                    .next()
                    .unwrap()
                    .to_ascii_uppercase(),
                "stem {stem} would collide with Windows DOS device"
            );
            assert!(stem.starts_with('.'));
        }
        let long_reserved = ChannelId::new(format!("con.{}", "a:".repeat(90))).unwrap();
        let long_path = channel_log_path(dir, &long_reserved);
        let long_filename = long_path.file_name().unwrap().to_string_lossy();
        assert!(long_filename.starts_with('.'));
        assert!(long_filename.len() <= 200);
    }

    #[test]
    fn channel_log_path_caps_long_punctuated_channel_filenames() {
        let dir = Path::new("/tmp/chat-test");
        let ch_id = ChannelId::new("a:".repeat(96)).unwrap();
        assert_eq!(ch_id.as_str().len(), 192);
        let path = channel_log_path(dir, &ch_id);
        let filename = path.file_name().unwrap().to_string_lossy();
        assert!(
            filename.len() <= 200,
            "filename '{filename}' ({} bytes) exceeds 200 bytes",
            filename.len()
        );
        assert_eq!(path, channel_log_path(dir, &ch_id));
    }

    #[test]
    fn read_messages_recovers_from_disk_when_in_mem_is_absent() {
        let temp = TestTempDir::new();
        let sessions = HashMap::new();
        let hub = ChatHub::open(temp.path());

        let (sent, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_human(None),
                    body: "persisted on disk".into(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                None,
                &sessions,
            )
            .unwrap();
        assert_eq!(sent.id, 1);

        // Simulate missing in-memory cache (e.g., partial startup failure) while channel
        // metadata records `last_message_id > 0`.
        hub.state
            .lock()
            .unwrap()
            .messages
            .remove(&ChannelId::default());

        let (read, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_human(None),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: false,
                },
                None,
            )
            .unwrap();
        assert_eq!(read.messages.len(), 1);
        assert_eq!(read.messages[0].id, 1);
        assert_eq!(read.messages[0].body, "persisted on disk");
    }

    #[test]
    fn collect_wait_matches_invalidates_stale_preloaded_disk_on_seq_change() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid, info) = test_session("s-worker", Some("worker"));
        let sessions = HashMap::from([(sid.clone(), info.clone())]);

        for idx in 1..=(MAX_IN_MEMORY_MESSAGES_PER_CHANNEL + 5) {
            hub.send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_human(None),
                    body: format!("msg {idx}"),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                None,
                &sessions,
            )
            .unwrap();
        }
        hub.register_profile(
            ChatRegisterProfileRequest {
                actor: ChatActorSpec::for_session(sid.clone()),
                handle: None,
                role: None,
            },
            Some(&info),
        )
        .unwrap();

        let state = hub.lock_state().unwrap();
        let current_seq = state
            .channel_log_seq
            .get(&ChannelId::default())
            .copied()
            .unwrap_or(0);
        assert!(current_seq > 0);
        let mut checked_tail = HashMap::new();
        let mut stale_preloaded = HashMap::new();
        stale_preloaded.insert(ChannelId::default(), (current_seq - 1, None));
        let req = ChatWaitRequest {
            channel_id: Some(ChannelId::default()),
            thread_root_id: None,
            actor: ChatActorSpec::for_session(sid),
            after_id: Some(0),
            mentions_only: false,
            timeout_ms: 10,
            mark_read: false,
        };

        match collect_wait_matches(
            &state,
            req.actor.canonical_actor_id().as_str(),
            &req,
            &mut checked_tail,
            &stale_preloaded,
        ) {
            WaitCollection::NeedDisk(chs) => assert_eq!(chs, vec![ChannelId::default()]),
            WaitCollection::Matches(_) => {
                panic!("stale preloaded_disk entry should force disk reload");
            }
        }
    }

    #[test]
    fn read_messages_with_after_id_does_not_skip_earlier_unread_messages() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("s-alpha", Some("alpha"));
        let (sid2, info2) = test_session("s-beta", Some("beta"));
        let sessions =
            HashMap::from([(sid1.clone(), info1.clone()), (sid2.clone(), info2.clone())]);

        let (m1, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "msg 1".into(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        let (m2, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "@beta msg 2 unread".into(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        let (m3, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1),
                    body: "msg 3".into(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();

        // Advance cursor to m1 first.
        hub.mark_read(
            ChatMarkReadRequest {
                channel_id: ChannelId::default(),
                viewer: ChatActorSpec::for_session(sid2.clone()),
                last_read_id: Some(m1.id),
            },
            Some(&info2),
        )
        .unwrap();

        // Reading with `after_id: Some(m2.id)` skips unread `m2` and must not advance past it.
        let (skipped_read, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    after_id: Some(m2.id),
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: true,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(skipped_read.messages.len(), 1);
        assert_eq!(skipped_read.messages[0].id, m3.id);
        assert_eq!(skipped_read.last_read_id, m1.id);
        assert_eq!(skipped_read.channel.unread_mention_count, 1);

        // Reading from m1 forward covers m2 and advances cursor cleanly to m3.
        let (full_read, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_session(sid2),
                    after_id: Some(m1.id),
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: true,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(full_read.last_read_id, m3.id);
        assert_eq!(full_read.channel.unread_mention_count, 0);
    }

    #[test]
    fn metadata_loader_recovers_from_backup_and_replace_survives_locked_bak() {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let chat_dir = hub.chat_dir.clone();
        let (sid, info) = test_session("s-bak", Some("bak"));
        hub.register_profile(
            ChatRegisterProfileRequest {
                actor: ChatActorSpec::for_session(sid.clone()),
                handle: None,
                role: None,
            },
            Some(&info),
        )
        .unwrap();
        hub.send_message(
            ChatSendMessageRequest {
                channel_id: ChannelId::default(),
                thread_root_id: None,
                also_broadcast_to_channel: false,
                sender: ChatActorSpec::for_session(sid),
                body: "persisted before backup".into(),
                mentions: Vec::new(),
                wake: Some(false),
            },
            Some(&info),
            &HashMap::new(),
        )
        .unwrap();
        drop(hub);

        // Simulate crash between `manifest -> .bak` and `tmp -> manifest`.
        let meta_path = metadata_path(&chat_dir);
        let bak_path = chat_dir.join("metadata.json.bak");
        fs::rename(&meta_path, &bak_path).unwrap();
        let recovered = ChatHub::open(temp.path());
        assert!(
            recovered
                .lock_state()
                .unwrap()
                .channels
                .contains_key(&ChannelId::default())
        );
        assert!(!recovered.lock_state().unwrap().profiles.is_empty());
        assert!(meta_path.exists());
        assert!(!bak_path.exists());
        drop(recovered);

        // Corrupt `.bak` when `metadata.json` is missing names `.bak` and is quarantined cleanly.
        fs::remove_file(&meta_path).unwrap();
        fs::write(&bak_path, "{corrupt backup json").unwrap();
        match load_metadata_classified(&chat_dir) {
            Ok(MetadataLoad::Corrupt(err)) => {
                assert!(
                    err.to_string().contains("metadata.json.bak"),
                    "unexpected corrupt backup context: {err}"
                );
            }
            Ok(MetadataLoad::Loaded(_)) => panic!("expected corrupt backup failure"),
            Ok(MetadataLoad::Missing) => panic!("expected corrupt backup failure, got Missing"),
            Err(err) => panic!("expected Corrupt, got Err: {err}"),
        }
        let after_corrupt_bak = ChatHub::open(temp.path());
        assert!(!bak_path.exists());
        assert!(
            fs::read_dir(&chat_dir)
                .unwrap()
                .filter_map(Result::ok)
                .any(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with("metadata.json.bak.corrupt-")
                })
        );
        drop(after_corrupt_bak);
    }

    #[test]
    fn thread_read_and_stream_mention_guards_block_after_id_skips_and_removed_actor_rejects_writes()
    {
        let temp = TestTempDir::new();
        let hub = ChatHub::open(temp.path());
        let (sid1, info1) = test_session("s-alpha", Some("alpha"));
        let (sid2, info2) = test_session("s-beta", Some("beta"));
        let sessions =
            HashMap::from([(sid1.clone(), info1.clone()), (sid2.clone(), info2.clone())]);

        let (root, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "root".into(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        let (t1, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: Some(root.id),
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "@beta skipped thread mention".into(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();
        let (t2, _) = hub
            .send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: Some(root.id),
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid1.clone()),
                    body: "later thread msg".into(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info1),
                &sessions,
            )
            .unwrap();

        // Main-stream read with `after_id: Some(t1.id)` must not skip unread non-broadcast thread `@beta` mention `t1`.
        let (stream_skip, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    after_id: Some(t1.id),
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: true,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(stream_skip.last_read_id, 0);
        assert_eq!(stream_skip.channel.unread_mention_count, 1);

        // Thread read with `after_id: Some(t1.id)` must not skip earlier unread root/`t1` inside same thread.
        let (thread_skip, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: Some(root.id),
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    after_id: Some(t1.id),
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: true,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(thread_skip.messages.len(), 1);
        assert_eq!(thread_skip.messages[0].id, t2.id);
        assert_eq!(thread_skip.last_read_id, 0);

        // Removed session cannot resurrect, advance cursors, or send via stale SessionChatInfo.
        let (sid3, info3) = test_session("s-gamma", Some("gamma"));
        let stale_sessions = HashMap::from([
            (sid1, info1),
            (sid2.clone(), info2.clone()),
            (sid3.clone(), info3),
        ]);
        hub.on_session_removed(&sid2);
        hub.on_session_removed(&sid3);
        let (removed_read, _) = hub
            .read_messages(
                ChatReadMessagesRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    viewer: ChatActorSpec::for_session(sid2.clone()),
                    after_id: None,
                    before_id: None,
                    unread_only: false,
                    limit: None,
                    mark_read: true,
                },
                Some(&info2),
            )
            .unwrap();
        assert_eq!(removed_read.last_read_id, 0);
        assert!(
            hub.send_message(
                ChatSendMessageRequest {
                    channel_id: ChannelId::default(),
                    thread_root_id: None,
                    also_broadcast_to_channel: false,
                    sender: ChatActorSpec::for_session(sid2),
                    body: "after shutdown".into(),
                    mentions: Vec::new(),
                    wake: Some(false),
                },
                Some(&info2),
                &stale_sessions,
            )
            .is_err()
        );
        assert!(
            hub.open_dm(
                ChatOpenDmRequest {
                    requester: ChatActorSpec::for_human(None),
                    targets: vec![format!("session:{}", sid3.as_str())],
                },
                None,
                &stale_sessions,
            )
            .is_err()
        );
        assert!(
            hub.open_dm(
                ChatOpenDmRequest {
                    requester: ChatActorSpec::for_human(None),
                    targets: vec!["gamma".into()],
                },
                None,
                &stale_sessions,
            )
            .is_err()
        );
    }
}
