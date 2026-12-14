//! Shared types and validation for Triage's Slack-like agent and human chat system.

use std::collections::HashSet;
use std::fmt;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::agent::AgentKind;
use crate::session::{ClientId, SessionId};

/// Built-in default channel id present in every daemon instance.
pub const DEFAULT_GENERAL_CHANNEL_ID: &str = "general";
/// Canonical actor id for human operators across local TUI and paired clients.
pub const HUMAN_ACTOR_ID: &str = "human";
/// Default handle for human operators.
pub const HUMAN_DEFAULT_HANDLE: &str = "human";
/// Maximum bytes in a chat message body.
pub const CHAT_MESSAGE_MAX_BODY_LEN: usize = 64 * 1024;
/// Maximum bytes in a structured signal tag.
pub const CHAT_SIGNAL_TAG_MAX_LEN: usize = 32;
/// Maximum bytes in an optional structured signal note.
pub const CHAT_SIGNAL_NOTE_MAX_LEN: usize = 512;
/// Maximum length of a member handle (without leading `@`).
pub const CHAT_HANDLE_MAX_LEN: usize = 48;
/// Maximum length of a member role summary.
pub const CHAT_ROLE_MAX_LEN: usize = 96;
/// Maximum length of a channel name or slug.
pub const CHAT_CHANNEL_NAME_MAX_LEN: usize = 64;
/// Maximum bytes in a validated [`ChannelId`].
pub const CHAT_CHANNEL_ID_MAX_LEN: usize = CHAT_CHANNEL_NAME_MAX_LEN * 3;
/// Maximum bytes allowed when normalizing raw channel/handle inputs.
const CHAT_MAX_RAW_SLUG_BYTES: usize = 1024;
const CHAT_DM_READABLE_MAX_LEN: usize = CHAT_CHANNEL_NAME_MAX_LEN * 2;
/// Maximum length of a channel topic.
pub const CHAT_TOPIC_MAX_LEN: usize = 256;
/// Maximum raw input length allowed for target/author/mention fields across transports.
pub const CHAT_TARGET_MAX_LEN: usize = 256;
/// Maximum byte length allowed for `ChatSearchRequest.query`.
pub const CHAT_SEARCH_QUERY_MAX_LEN: usize = 1024;
/// Maximum items allowed in string-vector chat fields (`member_targets`, `targets`, `mentions`).
pub const CHAT_STRING_VEC_MAX_ITEMS: usize = 512;
/// Maximum combined UTF-8 byte length across string-vector chat fields.
pub const CHAT_STRING_VEC_MAX_TOTAL_BYTES: usize = 64 * 1024;
/// Default number of messages returned by `chat_read` when `limit` is omitted.
pub const CHAT_DEFAULT_READ_LIMIT: usize = 50;
/// Maximum number of messages returned by a single `chat_read` call.
pub const CHAT_MAX_READ_LIMIT: usize = 200;
/// Default and maximum results returned by `chat_search`.
pub const CHAT_DEFAULT_SEARCH_LIMIT: usize = 25;
pub const CHAT_MAX_SEARCH_LIMIT: usize = 100;
/// Default timeout (ms) for `wait_for_chat`.
pub const CHAT_DEFAULT_WAIT_TIMEOUT_MS: u64 = 30_000;
/// Maximum timeout (ms) for `wait_for_chat`.
pub const CHAT_MAX_WAIT_TIMEOUT_MS: u64 = 300_000;

/// Validated channel identifier (`general`, `backend`, `repo-triage`, `dm-...`).
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ChannelId(String);

impl ChannelId {
    fn validate_trimmed(id: &str) -> Result<()> {
        ensure!(!id.is_empty(), "channel id must not be empty");
        ensure!(
            id.len() <= CHAT_CHANNEL_ID_MAX_LEN,
            "channel id length {} exceeds maximum {CHAT_CHANNEL_ID_MAX_LEN} bytes",
            id.len()
        );
        ensure!(
            !id.contains('/') && !id.contains('\\') && !id.contains("..") && id != ".",
            "channel id must not contain path separators or traversal segments"
        );
        ensure!(
            !id.chars().any(char::is_whitespace),
            "channel id must not contain whitespace"
        );
        Ok(())
    }

    fn normalize_and_validate(raw: &str) -> Result<&str> {
        ensure!(
            raw.len() <= CHAT_TARGET_MAX_LEN,
            "channel id input exceeds maximum {CHAT_TARGET_MAX_LEN} bytes"
        );
        ensure!(
            !raw.chars().any(char::is_control),
            "channel id must not contain control characters"
        );
        let trimmed = raw.trim();
        Self::validate_trimmed(trimmed)?;
        Ok(trimmed)
    }

    /// Validate a borrowed channel identifier before allocating.
    pub fn parse(id: &str) -> Result<Self> {
        let trimmed = Self::normalize_and_validate(id)?;
        Ok(Self(trimmed.to_string()))
    }

    /// Validate and construct a [`ChannelId`].
    pub fn new(id: impl Into<String>) -> Result<Self> {
        let raw = id.into();
        let trimmed = Self::normalize_and_validate(&raw)?;
        if trimmed.len() == raw.len() {
            Ok(Self(raw))
        } else {
            Ok(Self(trimmed.to_string()))
        }
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ChannelId {
    type Error = anyhow::Error;

    fn try_from(value: String) -> Result<Self> {
        Self::new(value)
    }
}

impl Default for ChannelId {
    fn default() -> Self {
        Self(DEFAULT_GENERAL_CHANNEL_ID.to_string())
    }
}

impl fmt::Display for ChannelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

fn is_chat_token_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_chat_token_char(c: char) -> bool {
    c.is_ascii() && is_chat_token_byte(c as u8)
}

/// Replace any character outside `[A-Za-z0-9_-]` with `'_'` for safe segments/filenames.
pub fn sanitize_id_segment(raw: &str) -> String {
    raw.chars()
        .map(|c| if is_chat_token_char(c) { c } else { '_' })
        .collect()
}

fn normalize_slug_token(raw: &str, prefix: char, max_len: usize, label: &str) -> Result<String> {
    ensure!(
        raw.len() <= CHAT_MAX_RAW_SLUG_BYTES,
        "{label} input exceeds {CHAT_MAX_RAW_SLUG_BYTES} bytes"
    );
    ensure!(
        !raw.chars().any(char::is_control),
        "{label} must not contain control characters"
    );
    let trimmed = raw.trim().trim_start_matches(prefix);
    ensure!(!trimmed.is_empty(), "{label} must not be empty");
    let mut slug = String::with_capacity(trimmed.len().min(max_len));
    let mut last_dash = false;
    for ch in trimmed.chars() {
        let lower = ch.to_ascii_lowercase();
        if is_chat_token_char(lower) {
            // Skip leading dashes so leading punctuation never consumes the length cap.
            if lower != '-' || !slug.is_empty() {
                slug.push(lower);
                last_dash = lower == '-';
            }
        } else if !last_dash && !slug.is_empty() {
            slug.push('-');
            last_dash = true;
        }
        if slug.len() >= max_len {
            break;
        }
    }
    let trimmed_end = slug.trim_end_matches('-').len();
    slug.truncate(trimmed_end);
    ensure!(
        slug.chars().any(|c| c.is_ascii_alphanumeric()),
        "{label} must contain at least one alphanumeric character"
    );
    Ok(slug)
}

/// Normalize a human-provided channel name (`#Backend API` -> `backend-api`).
pub fn normalize_channel_slug(raw: &str) -> Result<String> {
    normalize_slug_token(raw, '#', CHAT_CHANNEL_NAME_MAX_LEN, "channel name")
}

/// Return whether a normalized `@token` is a reserved broadcast mention (`channel`, `all`, `here`).
pub fn is_broadcast_mention_token(token: &str) -> bool {
    matches!(token, "channel" | "all" | "here")
}

/// Normalize a handle token (`@Reviewer 1` -> `reviewer-1`).
pub fn normalize_handle(raw: &str) -> Result<String> {
    let handle = normalize_slug_token(raw, '@', CHAT_HANDLE_MAX_LEN, "handle")?;
    ensure!(
        !is_broadcast_mention_token(&handle),
        "handle '{handle}' is reserved for broadcast mentions"
    );
    Ok(handle)
}

/// Build the canonical `ChannelId` for a repo-scoped room (`repo-<slug>`).
pub fn repo_channel_id(repo_name: &str) -> Result<(ChannelId, String)> {
    let slug = normalize_channel_slug(repo_name)?;
    let id = ChannelId::new(format!("repo-{slug}"))?;
    Ok((id, format!("repo/{slug}")))
}

/// Build a canonical sorted DM `ChannelId` from two or more canonical actor ids.
pub fn direct_channel_id(actor_ids: &[String]) -> Result<ChannelId> {
    let mut sorted: Vec<&str> = actor_ids
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    sorted.sort_unstable();
    sorted.dedup();
    ensure!(
        sorted.len() >= 2,
        "direct message channel requires at least two distinct participants"
    );
    let digest = dm_participants_digest(&sorted);
    // Append a digest suffix so lossy segment sanitization and "--" inside actor ids never collide.
    let readable_prefix_len = sorted
        .iter()
        .try_fold(3usize + 2 * (sorted.len() - 1), |acc, id| {
            acc.checked_add(id.chars().count())
        })
        .unwrap_or(usize::MAX);
    if readable_prefix_len.saturating_add(17) <= CHAT_DM_READABLE_MAX_LEN {
        let mut out = String::with_capacity(readable_prefix_len + 17);
        out.push_str("dm-");
        for (idx, id) in sorted.iter().enumerate() {
            if idx > 0 {
                out.push_str("--");
            }
            for ch in id.chars() {
                out.push(if is_chat_token_char(ch) { ch } else { '_' });
            }
        }
        out.push('-');
        out.push_str(&digest[..16]);
        ChannelId::new(out)
    } else {
        ChannelId::new(format!("dm-{digest}"))
    }
}

fn fnv1a_step(mut hash: u64, bytes: &[u8]) -> u64 {
    for b in bytes {
        hash ^= *b as u64;
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn dm_participants_digest(sorted: &[&str]) -> String {
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0xaf63bd4c8601b7df;
    let count_bytes = (sorted.len() as u64).to_le_bytes();
    h1 = fnv1a_step(h1, &count_bytes);
    h2 = fnv1a_step(h2, b"dm-v1");
    h2 = fnv1a_step(h2, &count_bytes);
    for id in sorted {
        let len_bytes = (id.len() as u64).to_le_bytes();
        h1 = fnv1a_step(h1, &len_bytes);
        h1 = fnv1a_step(h1, id.as_bytes());
        h2 = fnv1a_step(h2, id.as_bytes());
        h2 = fnv1a_step(h2, &len_bytes);
    }
    format!("{h1:016x}{h2:016x}")
}

/// Extract deduplicated lowercase `@mention` tokens from a message body.
pub fn parse_mentions(body: &str) -> Vec<String> {
    let bytes = body.as_bytes();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'@' {
            let preceded_by_ident = i > 0 && is_chat_token_byte(bytes[i - 1]);
            if !preceded_by_ident {
                let start = i + 1;
                let mut end = start;
                while end < bytes.len() && is_chat_token_byte(bytes[end]) {
                    end += 1;
                }
                if end > start {
                    let token = body[start..end].to_ascii_lowercase();
                    if seen.insert(token.clone()) {
                        out.push(token);
                    }
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

/// Identifies the caller or target actor on chat API calls.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChatActorSpec {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<ClientId>,
}

impl ChatActorSpec {
    pub fn for_session(session_id: SessionId) -> Self {
        Self {
            session_id: Some(session_id),
            client_id: None,
        }
    }

    pub fn for_human(client_id: Option<ClientId>) -> Self {
        Self {
            session_id: None,
            client_id,
        }
    }

    /// Resolve to a canonical daemon actor id (`session:<id>` or `human`).
    pub fn canonical_actor_id(&self) -> String {
        if let Some(session_id) = &self.session_id {
            format!("session:{}", session_id.as_str())
        } else {
            HUMAN_ACTOR_ID.to_string()
        }
    }
}

/// Kind of participant authoring a chat message or holding a profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatAuthorKind {
    Human,
    Agent,
    Shell,
    System,
}

/// Real-time availability of a chat participant inferred by the daemon.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChatPresence {
    Waiting,
    Active,
    IdleReady,
    Offline,
}

/// Profile and live presence for an agent session or human operator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMemberProfile {
    pub actor_id: String,
    pub kind: ChatAuthorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<SessionId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_kind: Option<AgentKind>,
    pub handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    pub presence: ChatPresence,
    #[serde(default)]
    pub joined_channels: Vec<ChannelId>,
    pub updated_at_ms: u64,
}

/// Kind of chat channel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChannelKind {
    Public,
    Repo,
    Direct,
}

/// Channel summary including unread counters scoped to the requesting viewer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatChannel {
    pub id: ChannelId,
    pub name: String,
    pub kind: ChannelKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo_root: Option<String>,
    #[serde(default)]
    pub member_ids: Vec<String>,
    pub last_message_id: u64,
    pub last_activity_ms: u64,
    pub unread_count: u32,
    pub unread_mention_count: u32,
    #[serde(default)]
    pub archived: bool,
}

/// Typed coordination signal or custom reaction attached to a message.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ChatSignalKind {
    Ack,
    Claim,
    Working,
    Blocked,
    Done,
    Approved,
    Rejected,
    Custom(String),
}

impl Serialize for ChatSignalKind {
    fn serialize<S>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        serializer.serialize_str(self.as_str())
    }
}

impl<'de> Deserialize<'de> for ChatSignalKind {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum WireSignalKind {
            Str(String),
            Tagged { custom: String },
        }
        let raw = match WireSignalKind::deserialize(deserializer)? {
            WireSignalKind::Str(raw) | WireSignalKind::Tagged { custom: raw } => raw,
        };
        Self::parse(&raw).map_err(serde::de::Error::custom)
    }
}

impl ChatSignalKind {
    /// Stable lowercase wire/display representation (for built-in and `parse`-normalized signals).
    pub fn as_str(&self) -> &str {
        match self {
            Self::Ack => "ack",
            Self::Claim => "claim",
            Self::Working => "working",
            Self::Blocked => "blocked",
            Self::Done => "done",
            Self::Approved => "approved",
            Self::Rejected => "rejected",
            Self::Custom(tag) => tag.as_str(),
        }
    }

    /// Parse a typed signal or validate and lowercase a custom tag (`1..=CHAT_SIGNAL_TAG_MAX_LEN` bytes).
    pub fn parse(raw: &str) -> Result<Self> {
        ensure!(
            raw.len() <= CHAT_TARGET_MAX_LEN,
            "signal tag input exceeds maximum {CHAT_TARGET_MAX_LEN} bytes"
        );
        ensure!(
            !raw.chars().any(|c| c.is_control()),
            "signal tag must not contain control characters"
        );
        let trimmed = raw.trim();
        ensure!(!trimmed.is_empty(), "signal kind must not be empty");
        ensure!(
            trimmed.len() <= CHAT_SIGNAL_TAG_MAX_LEN,
            "signal tag length {} exceeds {CHAT_SIGNAL_TAG_MAX_LEN} bytes",
            trimmed.len()
        );
        if trimmed.eq_ignore_ascii_case("ack") {
            Ok(Self::Ack)
        } else if trimmed.eq_ignore_ascii_case("claim") {
            Ok(Self::Claim)
        } else if trimmed.eq_ignore_ascii_case("working") {
            Ok(Self::Working)
        } else if trimmed.eq_ignore_ascii_case("blocked") {
            Ok(Self::Blocked)
        } else if trimmed.eq_ignore_ascii_case("done") {
            Ok(Self::Done)
        } else if trimmed.eq_ignore_ascii_case("approved") {
            Ok(Self::Approved)
        } else if trimmed.eq_ignore_ascii_case("rejected") {
            Ok(Self::Rejected)
        } else {
            Ok(Self::Custom(trimmed.to_ascii_lowercase()))
        }
    }
}

/// One signal or reaction entry on a chat message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSignal {
    pub kind: ChatSignalKind,
    pub actor_id: String,
    pub actor_handle: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    pub updated_at_ms: u64,
}

/// Parsed `@mention` carried on a chat message; `actor_id` is `None` for broadcast or unresolved mentions.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMention {
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor_id: Option<String>,
}

/// One message in a Triage channel or DM thread.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub id: u64,
    pub channel_id: ChannelId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_root_id: Option<u64>,
    #[serde(default)]
    pub also_broadcast_to_channel: bool,
    pub author_id: String,
    pub author_handle: String,
    pub author_kind: ChatAuthorKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author_session_id: Option<SessionId>,
    pub body: String,
    #[serde(default)]
    pub mentions: Vec<ChatMention>,
    #[serde(default)]
    pub signals: Vec<ChatSignal>,
    #[serde(default)]
    pub reply_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_reply_at_ms: Option<u64>,
    pub created_at_ms: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatRegisterProfileRequest {
    #[serde(default)]
    pub actor: ChatActorSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handle: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatListChannelsRequest {
    #[serde(default)]
    pub viewer: ChatActorSpec,
    #[serde(default)]
    pub include_archived: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatCreateChannelRequest {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<ChannelKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub topic: Option<String>,
    #[serde(default)]
    pub creator: ChatActorSpec,
    #[serde(default)]
    pub member_targets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatOpenDmRequest {
    #[serde(default)]
    pub requester: ChatActorSpec,
    pub targets: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatJoinLeaveChannelRequest {
    pub channel_id: ChannelId,
    #[serde(default)]
    pub actor: ChatActorSpec,
    pub join: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSendMessageRequest {
    pub channel_id: ChannelId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_root_id: Option<u64>,
    #[serde(default)]
    pub also_broadcast_to_channel: bool,
    #[serde(default)]
    pub sender: ChatActorSpec,
    pub body: String,
    #[serde(default)]
    pub mentions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSendMessageResponse {
    pub message: ChatMessage,
    #[serde(default)]
    pub woke_session_ids: Vec<SessionId>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatReadMessagesRequest {
    pub channel_id: ChannelId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_root_id: Option<u64>,
    #[serde(default)]
    pub viewer: ChatActorSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_id: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub before_id: Option<u64>,
    #[serde(default)]
    pub unread_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default)]
    pub mark_read: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatReadMessagesResponse {
    pub channel: ChatChannel,
    pub messages: Vec<ChatMessage>,
    pub last_read_id: u64,
    pub has_more: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatWaitRequest {
    #[serde(default)]
    pub actor: ChatActorSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<ChannelId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_root_id: Option<u64>,
    #[serde(default)]
    pub mentions_only: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub after_id: Option<u64>,
    #[serde(default)]
    pub mark_read: bool,
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatWaitResponse {
    pub messages: Vec<ChatMessage>,
    pub latest_id: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSignalRequest {
    pub channel_id: ChannelId,
    pub message_id: u64,
    #[serde(default)]
    pub actor: ChatActorSpec,
    pub signal: ChatSignalKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default)]
    pub remove: bool,
    #[serde(default)]
    pub exclusive_claim: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSignalResponse {
    pub applied: bool,
    pub message: ChatMessage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub existing_claim_holder: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatMarkReadRequest {
    pub channel_id: ChannelId,
    #[serde(default)]
    pub viewer: ChatActorSpec,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_read_id: Option<u64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChatSearchRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_id: Option<ChannelId>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mention: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signal: Option<ChatSignalKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub since_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(default)]
    pub viewer: ChatActorSpec,
}

/// Validates that a string value does not exceed `max_bytes` UTF-8 bytes.
pub fn validate_str_byte_len(value: &str, max_bytes: usize, field: &str) -> Result<()> {
    ensure!(
        value.len() <= max_bytes,
        "{field} exceeds maximum length of {max_bytes} bytes"
    );
    Ok(())
}

/// Validates item count and total UTF-8 bytes for string-vector request fields.
pub fn validate_string_vec_bounds(strings: &[String], field: &str) -> Result<()> {
    ensure!(
        strings.len() <= CHAT_STRING_VEC_MAX_ITEMS,
        "{field} exceeds maximum item count of {CHAT_STRING_VEC_MAX_ITEMS}"
    );
    let mut total_bytes = 0usize;
    for s in strings {
        total_bytes = total_bytes
            .checked_add(s.len())
            .filter(|&n| n <= CHAT_STRING_VEC_MAX_TOTAL_BYTES)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "{field} exceeds maximum total size of {CHAT_STRING_VEC_MAX_TOTAL_BYTES} bytes"
                )
            })?;
    }
    Ok(())
}

impl ChatSearchRequest {
    /// Validates search query, author, and mention filter byte bounds uniformly across transports.
    pub fn validate_bounds(&self) -> Result<()> {
        if let Some(query) = &self.query {
            validate_str_byte_len(query, CHAT_SEARCH_QUERY_MAX_LEN, "query")?;
        }
        if let Some(author) = &self.author {
            validate_str_byte_len(author, CHAT_TARGET_MAX_LEN, "author")?;
        }
        if let Some(mention) = &self.mention {
            validate_str_byte_len(mention, CHAT_TARGET_MAX_LEN, "mention")?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mentions_ignoring_emails_and_edge_cases() {
        let parsed = parse_mentions(
            "@Reviewer please check auth@example.com with @claude-auth @Claude_Auth-2 @! foo_@bar foo-@baz @reviewer",
        );
        assert_eq!(
            parsed,
            vec![
                "reviewer".to_string(),
                "claude-auth".to_string(),
                "claude_auth-2".to_string(),
            ]
        );
        assert!(parse_mentions("").is_empty());
    }

    #[test]
    fn normalizes_channel_and_handle_slugs_with_boundaries() {
        assert_eq!(
            normalize_channel_slug("#API Contract!").unwrap(),
            "api-contract"
        );
        assert_eq!(
            normalize_channel_slug("---Leading---API").unwrap(),
            "leading---api"
        );
        assert_eq!(
            normalize_channel_slug(&format!("{}api", "-".repeat(CHAT_CHANNEL_NAME_MAX_LEN)))
                .unwrap(),
            "api"
        );
        assert_eq!(normalize_handle("@Claude_Auth 1").unwrap(), "claude_auth-1");

        for bad_slug in ["", "   ", "#", "---", "___", "!!!"] {
            assert!(
                normalize_channel_slug(bad_slug).is_err(),
                "expected slug {bad_slug:?} to fail"
            );
        }
        for bad_handle in ["", " ", "@", "---", "___", "@all", "@channel", "@here"] {
            assert!(
                normalize_handle(bad_handle).is_err(),
                "expected handle {bad_handle:?} to fail"
            );
        }

        let long_slug =
            normalize_channel_slug(&format!("{} !", "a".repeat(CHAT_CHANNEL_NAME_MAX_LEN + 10)))
                .unwrap();
        assert_eq!(long_slug.len(), CHAT_CHANNEL_NAME_MAX_LEN);
        assert!(!long_slug.ends_with('-'));

        let long_handle =
            normalize_handle(&format!("{} !", "b".repeat(CHAT_HANDLE_MAX_LEN + 10))).unwrap();
        assert_eq!(long_handle.len(), CHAT_HANDLE_MAX_LEN);
        assert!(!long_handle.ends_with('-'));

        let (repo_id, repo_name) = repo_channel_id("Triage Core").unwrap();
        assert_eq!(repo_id.as_str(), "repo-triage-core");
        assert_eq!(repo_name, "repo/triage-core");
        assert!(repo_channel_id("___").is_err());
    }

    #[test]
    fn channel_id_validates_bounds_and_deserializes_checked() {
        assert_eq!(ChannelId::parse("  general  ").unwrap().as_str(), "general");
        assert_eq!(ChannelId::new("  general  ").unwrap().as_str(), "general");
        assert_eq!(ChannelId::new("v1.2").unwrap().as_str(), "v1.2");
        assert!(ChannelId::new("a".repeat(CHAT_CHANNEL_ID_MAX_LEN)).is_ok());

        for bad in [
            "",
            "   ",
            &"a".repeat(CHAT_CHANNEL_ID_MAX_LEN + 1),
            ".",
            "..",
            "a..b",
            "a/b",
            "a\\b",
            "a\0b",
            "a b",
            "a\nb",
            "general\n",
            "\tgeneral\r",
            "\n",
            "\x1bgeneral",
        ] {
            assert!(
                ChannelId::new(bad).is_err(),
                "expected ChannelId::new({bad:?}) to fail"
            );
            assert!(
                ChannelId::parse(bad).is_err(),
                "expected ChannelId::parse({bad:?}) to fail"
            );
            let json = serde_json::to_string(bad).unwrap();
            assert!(
                serde_json::from_str::<ChannelId>(&json).is_err(),
                "expected serde deserialize {json} to fail"
            );
        }
        assert!(serde_json::from_str::<ChannelId>(r#""general\n""#).is_err());
    }

    #[test]
    fn direct_channel_id_prevents_collisions_and_handles_large_groups() {
        let a = direct_channel_id(&["human".to_string(), "session:session-2".to_string()]).unwrap();
        let b = direct_channel_id(&["session:session-2".to_string(), "human".to_string()]).unwrap();
        assert_eq!(a, b);
        assert!(a.as_str().starts_with("dm-"));

        let c1 = direct_channel_id(&["human".to_string(), "session:a:b".to_string()]).unwrap();
        let c2 = direct_channel_id(&["human".to_string(), "session:a_b".to_string()]).unwrap();
        assert_ne!(c1, c2);

        let d1 = direct_channel_id(&["session:a--session:b".to_string(), "session:c".to_string()])
            .unwrap();
        let d2 = direct_channel_id(&[
            "session:a".to_string(),
            "session:b".to_string(),
            "session:c".to_string(),
        ])
        .unwrap();
        assert_ne!(d1, d2);

        let mut g1: Vec<String> = (1..=8).map(|i| format!("session:agent-{i}")).collect();
        let mut g2 = g1.clone();
        g2[7] = "session:agent-9".to_string();
        let dm1 = direct_channel_id(&g1).unwrap();
        g1.reverse();
        assert_eq!(dm1, direct_channel_id(&g1).unwrap());
        assert_ne!(dm1, direct_channel_id(&g2).unwrap());

        for bad in [
            vec![],
            vec!["human".to_string()],
            vec!["human".to_string(), "   ".to_string()],
            vec!["human".to_string(), " human ".to_string()],
        ] {
            assert!(direct_channel_id(&bad).is_err());
        }
    }

    #[test]
    fn chat_signal_kind_parses_and_roundtrips_json_uniformly() {
        for (raw, expected_kind, expected_str) in [
            (" ACK ", ChatSignalKind::Ack, "ack"),
            ("Claim", ChatSignalKind::Claim, "claim"),
            ("working", ChatSignalKind::Working, "working"),
            ("Blocked", ChatSignalKind::Blocked, "blocked"),
            ("DONE", ChatSignalKind::Done, "done"),
            ("approved", ChatSignalKind::Approved, "approved"),
            ("rejected", ChatSignalKind::Rejected, "rejected"),
            (" LGTM ", ChatSignalKind::Custom("lgtm".to_string()), "lgtm"),
        ] {
            let parsed = ChatSignalKind::parse(raw).unwrap();
            assert_eq!(parsed, expected_kind);
            assert_eq!(parsed.as_str(), expected_str);
            assert_eq!(
                serde_json::to_string(&parsed).unwrap(),
                format!("\"{expected_str}\"")
            );
            let from_plain: ChatSignalKind = serde_json::from_str(&format!("\"{raw}\"")).unwrap();
            assert_eq!(from_plain, expected_kind);
        }

        // Legacy {"custom": ...} form still decodes through parse() canonicalization.
        let legacy_claim: ChatSignalKind = serde_json::from_str(r#"{"custom":"CLAIM"}"#).unwrap();
        assert_eq!(legacy_claim, ChatSignalKind::Claim);
        let legacy_custom: ChatSignalKind = serde_json::from_str(r#"{"custom":"LGTM"}"#).unwrap();
        assert_eq!(legacy_custom, ChatSignalKind::Custom("lgtm".to_string()));

        assert!(ChatSignalKind::parse(&"x".repeat(CHAT_SIGNAL_TAG_MAX_LEN)).is_ok());
        assert!(ChatSignalKind::parse("").is_err());
        assert!(ChatSignalKind::parse("   ").is_err());
        assert!(ChatSignalKind::parse("\x1b[31mack").is_err());
        assert!(ChatSignalKind::parse("ack\nnext").is_err());
        assert!(ChatSignalKind::parse("ack\0id").is_err());
        assert!(ChatSignalKind::parse(&"x".repeat(CHAT_SIGNAL_TAG_MAX_LEN + 1)).is_err());
        assert!(serde_json::from_str::<ChatSignalKind>(r#""   ""#).is_err());
        assert!(serde_json::from_str::<ChatSignalKind>(r#""ack\nnext""#).is_err());
        assert!(serde_json::from_str::<ChatSignalKind>(r#""\u001b[31mack""#).is_err());
        assert!(serde_json::from_str::<ChatSignalKind>(r#"{"custom":""}"#).is_err());
        assert!(serde_json::from_str::<ChatSignalKind>(r#"{"custom":"bad\n"}"#).is_err());
        assert!(ChannelId::parse(&format!("{}general", " ".repeat(CHAT_TARGET_MAX_LEN))).is_err());
        assert!(ChatSignalKind::parse(&format!("{}ack", " ".repeat(CHAT_TARGET_MAX_LEN))).is_err());
        assert!(normalize_channel_slug("ops\n").is_err());
        assert!(normalize_handle("agent\x1b[31m").is_err());
    }
}
