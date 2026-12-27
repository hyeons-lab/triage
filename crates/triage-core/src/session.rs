use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::mpsc::Receiver;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::agent::AgentAttachment;

const MAX_SESSION_OR_CLIENT_ID_LEN: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct SessionId(String);

impl SessionId {
    pub fn new(id: impl Into<String>) -> Result<Self> {
        let id = id.into();
        ensure!(
            id.len() <= MAX_SESSION_OR_CLIENT_ID_LEN,
            "session id exceeds {MAX_SESSION_OR_CLIENT_ID_LEN} bytes"
        );
        let trimmed = id.trim();
        ensure!(!trimmed.is_empty(), "session id must be set");
        ensure!(
            !id.chars().any(char::is_control),
            "session id must not contain control characters"
        );
        ensure!(
            !id.contains('/') && !id.contains('\\') && trimmed != "." && !id.contains(".."),
            "session id must not contain path separators or traversal segments"
        );
        Ok(Self(id))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for SessionId {
    type Error = anyhow::Error;

    fn try_from(value: String) -> Result<Self> {
        Self::new(value)
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self("external".to_string())
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String")]
pub struct ClientId(String);

impl ClientId {
    pub fn new(id: impl Into<String>) -> Result<Self> {
        let id = id.into();
        ensure!(
            id.len() <= MAX_SESSION_OR_CLIENT_ID_LEN,
            "client id exceeds {MAX_SESSION_OR_CLIENT_ID_LEN} bytes"
        );
        ensure!(!id.trim().is_empty(), "client id must be set");
        ensure!(
            !id.chars().any(|c| c.is_control()),
            "client id must not contain control characters"
        );
        Ok(Self(id))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for ClientId {
    type Error = anyhow::Error;

    fn try_from(value: String) -> Result<Self> {
        Self::new(value)
    }
}

impl fmt::Display for ClientId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSize {
    pub rows: usize,
    pub cols: usize,
    pub pixel_width: usize,
    pub pixel_height: usize,
    pub dpi: usize,
}

impl Default for SessionSize {
    fn default() -> Self {
        Self {
            rows: 24,
            cols: 80,
            pixel_width: 800,
            pixel_height: 480,
            dpi: 96,
        }
    }
}

impl SessionSize {
    pub fn validate(&self) -> Result<()> {
        ensure!(self.rows > 0, "session PTY rows must be greater than zero");
        ensure!(self.cols > 0, "session PTY cols must be greater than zero");
        ensure!(
            self.rows <= u16::MAX as usize,
            "session PTY rows must fit in u16"
        );
        ensure!(
            self.cols <= u16::MAX as usize,
            "session PTY cols must fit in u16"
        );
        ensure!(
            self.pixel_width <= u16::MAX as usize,
            "session PTY pixel width must fit in u16"
        );
        ensure!(
            self.pixel_height <= u16::MAX as usize,
            "session PTY pixel height must fit in u16"
        );
        ensure!(
            self.dpi <= u32::MAX as usize,
            "session terminal DPI must fit in u32"
        );
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    /// Sequence this snapshot's state covers. On history-bearing snapshots
    /// (those carrying [`Self::raw_output`]) it is the sequence of the last
    /// chunk fully persisted in the log — the tail's coverage claim — and
    /// can lag the live sequence while log writes are failing; chunks past
    /// it may exist live but are not in the tail. Once writes recover the
    /// claim again covers the tail's end; a chunk dropped mid-episode stays
    /// absent from the middle of the tail, which re-emulation tolerates
    /// like a truncation.
    pub output_seq: u64,
    pub bytes_logged: u64,
    pub size: SessionSize,
    pub visible_rows: Vec<String>,
    pub styled_rows_start: usize,
    pub styled_rows: Vec<StyledRow>,
    pub cursor: TerminalCursor,
    pub current_working_directory: Option<PathBuf>,
    pub context: Option<SessionContext>,
    pub bracketed_paste_enabled: bool,
    pub exited: bool,
    /// Raw (untranslated) PTY output tail for client-side re-emulation (the
    /// single source of truth for history). Identical to the live Output
    /// stream while log writes are healthy; after a write-failure episode it
    /// permanently lacks the failed bytes, and [`Self::output_seq`] then
    /// claims coverage only through the last fully persisted chunk. Empty
    /// when history is not carried (e.g. resize broadcasts) or from old hosts.
    #[serde(default, with = "compressed_bytes")]
    pub raw_output: Vec<u8>,
    /// Byte offset of the first byte of [`Self::raw_output`] within the
    /// session's full output log. `raw_output` ends at the last fully
    /// persisted chunk (the [`Self::output_seq`] claim); [`Self::bytes_logged`]
    /// remains the full log length, including any partially persisted prefix
    /// past that end.
    #[serde(default)]
    pub raw_output_start: u64,
    /// Journaled scrollback lines at or older than the raw window seam
    /// (SGR-encoded, reset-prefixed, oldest-first). A record stamped
    /// exactly [`Self::raw_output_start`] is included: its chunk bytes
    /// lie entirely below the window. Unaddressed: not part of the output
    /// log and not covered by [`Self::raw_output_start`]. Full replays
    /// prepend these bytes ahead of [`Self::raw_output`], while delta
    /// merges ignore them and run byte accounting on [`Self::raw_output`]
    /// alone. Empty when the journal has nothing at or below the seam.
    #[serde(default, with = "compressed_bytes")]
    pub raw_output_prefix: Vec<u8>,
    /// Local-LLM one-line description of what the session is doing, if one has
    /// been generated. `None` when summarization is disabled or not yet produced.
    #[serde(default)]
    pub snippet: Option<String>,
    /// Local-LLM longer-form summary (a few sentences) for the side-rail hover
    /// popover and future search. `None` until the detail pass produces it.
    #[serde(default)]
    pub snippet_detail: Option<String>,
    /// The AI coding agent in the session's foreground, if the daemon
    /// observed one. `None` for plain shells, for agents that exited, and
    /// from old hosts.
    #[serde(default)]
    pub agent: Option<AgentAttachment>,
    /// Optional parent session that spawned this worker.
    #[serde(default)]
    pub parent_session_id: Option<SessionId>,
    /// When true, this child session stays running if its parent exits or shuts down.
    #[serde(default)]
    pub outlive_parent: bool,
    /// True when the session appears blocked on a tool-call approval or prompt.
    #[serde(default)]
    pub pending_approval: bool,
    /// Short description of the pending approval prompt, when known.
    #[serde(default)]
    pub pending_approval_reason: Option<String>,
    /// True when the snapshot comes from a live session actor whose child
    /// process already exited during this daemon's lifetime (`false` for cold
    /// `Historical` sessions and older daemons). Clients use this to distinguish
    /// a session that just exited in the background from a post-restart
    /// historical session eligible for automatic restore on selection.
    #[serde(default)]
    pub exited_live: bool,
}

mod compressed_bytes {
    use base64::Engine;
    use flate2::Compression;
    use flate2::read::GzDecoder;
    use flate2::write::GzEncoder;
    use serde::{Deserializer, Serializer, de};
    use std::io::{Read, Write};

    pub fn serialize<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if bytes.is_empty() {
            return serializer.serialize_str("");
        }

        // Fast compression provides low latency with minimal ratio difference on terminal text.
        let estimated_capacity = (bytes.len() / 2).clamp(1024, 256 * 1024);
        let mut encoder =
            GzEncoder::new(Vec::with_capacity(estimated_capacity), Compression::fast());
        encoder
            .write_all(bytes)
            .map_err(serde::ser::Error::custom)?;
        let compressed = encoder.finish().map_err(serde::ser::Error::custom)?;
        let encoded = base64::engine::general_purpose::STANDARD.encode(&compressed);
        serializer.serialize_str(&encoded)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct BytesVisitor;

        impl<'de> de::Visitor<'de> for BytesVisitor {
            type Value = Vec<u8>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a base64 gzipped string or an array of byte values")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                if value.is_empty() {
                    return Ok(Vec::new());
                }
                let decoded = base64::engine::general_purpose::STANDARD
                    .decode(value)
                    .map_err(de::Error::custom)?;

                const GZIP_MAGIC: [u8; 2] = [0x1f, 0x8b];
                const MAX_DECOMPRESSED_BYTES: u64 = 16 * 1024 * 1024; // 16 MiB ceiling

                if decoded.starts_with(&GZIP_MAGIC) {
                    let decoder = GzDecoder::new(&decoded[..]);
                    let estimated_capacity = decoded
                        .len()
                        .saturating_mul(4)
                        .clamp(1024, MAX_DECOMPRESSED_BYTES as usize);
                    let mut decompressed = Vec::with_capacity(estimated_capacity);
                    let mut limited = decoder.take(MAX_DECOMPRESSED_BYTES + 1);
                    limited
                        .read_to_end(&mut decompressed)
                        .map_err(|e| de::Error::custom(format!("corrupted gzip payload: {e}")))?;
                    if decompressed.len() as u64 > MAX_DECOMPRESSED_BYTES {
                        return Err(de::Error::custom(
                            "decompressed raw_output exceeds maximum size limit (16 MiB)",
                        ));
                    }
                    Ok(decompressed)
                } else {
                    // Genuine uncompressed base64 payload
                    Ok(decoded)
                }
            }

            fn visit_bytes<E>(self, v: &[u8]) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(v.to_vec())
            }

            fn visit_byte_buf<E>(self, v: Vec<u8>) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(v)
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: de::SeqAccess<'de>,
            {
                let capacity = seq.size_hint().unwrap_or(0).min(1024 * 1024);
                let mut bytes = Vec::with_capacity(capacity);
                while let Some(b) = seq.next_element()? {
                    bytes.push(b);
                }
                Ok(bytes)
            }
        }

        deserializer.deserialize_any(BytesVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionContext {
    pub repository_root: Option<PathBuf>,
    pub worktree_root: Option<PathBuf>,
    pub branch: Option<String>,
}

/// One session's rail metadata, as returned by [`SessionApi::list_session_contexts`].
///
/// Carries context and activity together because a client needs both to build its
/// session list: grouping sessions by repository and ordering them by recency.
/// Fetching them separately would leave the list momentarily grouped by one and
/// ordered by the other, so it would visibly rearrange itself after first paint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionContextRow {
    pub session_id: SessionId,
    /// `None` when the session's working directory is outside any repository,
    /// or when a live session's actor is shutting down or does not answer
    /// within the `list_session_contexts` batch timeout.
    pub context: Option<SessionContext>,
    /// Milliseconds since the Unix epoch of the session's most recent output.
    ///
    /// 0 means unknown: a session that has produced no output, or a daemon that
    /// predates activity tracking. Consumers order unknown last rather than
    /// treating it as the epoch, which would rank it as infinitely stale.
    pub last_activity_ms: u64,
    /// Milliseconds since the Unix epoch of the most recent input written to
    /// the session by any client. The rail's activity sort orders by this.
    /// 0 means unknown: no input yet, or a daemon predating input tracking.
    pub last_input_ms: u64,
}

/// User-defined pinning configuration for the session rail.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionPins {
    #[serde(default)]
    pub group_keys: Vec<String>,
    #[serde(default)]
    pub session_ids: Vec<String>,
}

impl SessionPins {
    pub fn is_empty(&self) -> bool {
        self.group_keys.is_empty() && self.session_ids.is_empty()
    }
}

/// Synchronized layout state for the session rail, combining pinning and custom labels.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RailLayout {
    #[serde(default)]
    pub group_keys: Vec<String>,
    #[serde(default)]
    pub session_ids: Vec<String>,
    #[serde(default)]
    pub custom_labels: std::collections::HashMap<String, String>,
}

/// Separator between the parts of [`SessionContext::localization_label`].
const LABEL_SEPARATOR: &str = "  ·  ";

impl SessionContext {
    /// The repository root's directory name (its last path component), if known.
    pub fn repository_name(&self) -> Option<String> {
        self.repository_root.as_deref().and_then(path_leaf_name)
    }

    /// The worktree root, but only when it is a *distinct* linked worktree —
    /// set and not equal to the repository root. Returns `None` when the
    /// worktree is unset or merely echoes the repository root (the common
    /// "working in the main checkout" case), so callers never render the same
    /// directory as both repo and worktree.
    pub fn distinct_worktree_root(&self) -> Option<&Path> {
        let worktree = self.worktree_root.as_deref()?;
        if Some(worktree) == self.repository_root.as_deref() {
            None
        } else {
            Some(worktree)
        }
    }

    /// The distinct worktree's directory name, if any. See
    /// [`Self::distinct_worktree_root`].
    pub fn worktree_name(&self) -> Option<String> {
        self.distinct_worktree_root().and_then(path_leaf_name)
    }

    /// The branch name, treating an empty string as absent.
    pub fn branch_name(&self) -> Option<&str> {
        self.branch.as_deref().filter(|branch| !branch.is_empty())
    }

    /// A compact one-line `repo · branch · worktree` localization label for the
    /// session. Omits absent parts, and hides the worktree leaf when it merely
    /// echoes the repository root (handled by [`Self::distinct_worktree_root`])
    /// or the branch name, so the label never repeats itself. Returns `None`
    /// when no part is known.
    ///
    /// This is the single source of truth for how a session's git location is
    /// rendered as one line — the daemon's detail-summary header and any other
    /// consumer share it so the format can't drift.
    pub fn localization_label(&self) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        if let Some(repo) = self.repository_name() {
            parts.push(repo);
        }
        let branch = self.branch_name();
        if let Some(branch) = branch {
            parts.push(branch.to_string());
        }
        if let Some(worktree) = self.worktree_name()
            && Some(worktree.as_str()) != branch
        {
            parts.push(worktree);
        }
        (!parts.is_empty()).then(|| parts.join(LABEL_SEPARATOR))
    }
}

/// Last path component of `path` as a display string, or `None` when the path
/// has no final component (e.g. `/`). Lossy on non-UTF-8 components.
pub fn path_leaf_name(path: &Path) -> Option<String> {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalCursor {
    pub row: usize,
    pub col: usize,
    pub visible: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyledRow {
    pub spans: Vec<StyledSpan>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyledSpan {
    pub text: String,
    pub style: TerminalStyle,
}

#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalStyle {
    pub foreground: Option<TerminalColor>,
    pub background: Option<TerminalColor>,
    pub bold: bool,
    pub dim: bool,
    pub italic: bool,
    pub underline: bool,
    pub reverse: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalColor {
    pub red: u8,
    pub green: u8,
    pub blue: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CompletedSession {
    pub output_seq: u64,
    pub bytes_logged: u64,
    pub visible_rows: Vec<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AttachMode {
    #[default]
    Observer,
    InteractiveController,
    AgentController,
}

impl AttachMode {
    pub fn grants_input(self) -> bool {
        !matches!(self, Self::Observer)
    }

    pub fn controller_kind(self) -> Option<InputControllerKind> {
        match self {
            AttachMode::Observer => None,
            AttachMode::InteractiveController => Some(InputControllerKind::Interactive),
            AttachMode::AgentController => Some(InputControllerKind::Agent),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum InputControllerKind {
    Interactive,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputLeaseHolder {
    pub client_id: ClientId,
    pub kind: InputControllerKind,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputLeaseState {
    pub holder: Option<InputLeaseHolder>,
    pub generation: u64,
}

impl InputLeaseState {
    pub fn observer_only() -> Self {
        Self {
            holder: None,
            generation: 0,
        }
    }

    pub fn acquire(&mut self, client_id: ClientId, kind: InputControllerKind) -> LeaseChange {
        let previous = self.holder.replace(InputLeaseHolder { client_id, kind });
        self.generation += 1;
        let action = if previous.is_some() {
            LeaseChangeAction::TakenOver
        } else {
            LeaseChangeAction::Acquired
        };
        LeaseChange {
            generation: self.generation,
            previous,
            current: self.holder.clone(),
            action,
        }
    }

    pub fn release(&mut self, client_id: &ClientId) -> Option<LeaseChange> {
        let current = self.holder.as_ref()?;
        if &current.client_id != client_id {
            return None;
        }

        let previous = self.holder.take();
        self.generation += 1;
        Some(LeaseChange {
            generation: self.generation,
            previous,
            current: None,
            action: LeaseChangeAction::Released,
        })
    }
}

impl Default for InputLeaseState {
    fn default() -> Self {
        Self::observer_only()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LeaseChangeAction {
    Acquired,
    Released,
    TakenOver,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LeaseChange {
    pub generation: u64,
    pub previous: Option<InputLeaseHolder>,
    pub current: Option<InputLeaseHolder>,
    pub action: LeaseChangeAction,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StartSessionRequest {
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub size: SessionSize,
    #[serde(default)]
    pub parent_session_id: Option<SessionId>,
    #[serde(default)]
    pub outlive_parent: bool,
}

impl StartSessionRequest {
    pub fn new(command: impl Into<String>) -> Self {
        Self {
            command: command.into(),
            args: Vec::new(),
            cwd: None,
            size: SessionSize::default(),
            parent_session_id: None,
            outlive_parent: false,
        }
    }

    pub fn with_parent(mut self, parent_session_id: SessionId) -> Self {
        self.parent_session_id = Some(parent_session_id);
        self
    }

    pub fn with_outlive_parent(mut self, outlive_parent: bool) -> Self {
        self.outlive_parent = outlive_parent;
        self
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.command.trim().is_empty(),
            "session command must be set"
        );
        self.size.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachSessionRequest {
    pub session_id: SessionId,
    pub client_id: ClientId,
    pub mode: AttachMode,
    /// Maximum raw-history bytes to carry in the attach snapshot.
    /// `None` (and old clients, via the serde default) keeps the legacy
    /// full-tail cap; `Some(n)` ships at most `n` bytes so first paint
    /// waits on the viewport instead of the whole tail. Clients page older
    /// scrollback by re-attaching with a larger window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_bytes: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttachSessionResponse {
    pub snapshot: SessionSnapshot,
    pub lease: InputLeaseState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WriteInputRequest {
    pub session_id: SessionId,
    pub client_id: ClientId,
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResizeSessionRequest {
    pub session_id: SessionId,
    pub size: SessionSize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreSessionRequest {
    pub session_id: SessionId,
    pub size: SessionSize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyledRowsRequest {
    pub session_id: SessionId,
    pub start: usize,
    pub end: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyledRowsResponse {
    pub output_seq: u64,
    pub start: usize,
    pub rows: Vec<StyledRow>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InputLeaseRequest {
    pub session_id: SessionId,
    pub client_id: ClientId,
    pub kind: InputControllerKind,
}

pub mod base64_bytes {
    use base64::Engine;
    use serde::{Deserializer, Serializer, de};

    pub fn serialize<S>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if bytes.is_empty() {
            return serializer.serialize_str("");
        }
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        serializer.serialize_str(&encoded)
    }

    pub fn deserialize<'de, D>(deserializer: D) -> Result<Vec<u8>, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct Visitor;

        impl<'de> de::Visitor<'de> for Visitor {
            type Value = Vec<u8>;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a base64 string or byte sequence")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                if value.is_empty() {
                    return Ok(Vec::new());
                }
                base64::engine::general_purpose::STANDARD
                    .decode(value)
                    .map_err(de::Error::custom)
            }

            fn visit_bytes<E>(self, v: &[u8]) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(v.to_vec())
            }

            fn visit_byte_buf<E>(self, v: Vec<u8>) -> Result<Self::Value, E>
            where
                E: de::Error,
            {
                Ok(v)
            }

            fn visit_seq<A>(self, mut seq: A) -> Result<Self::Value, A::Error>
            where
                A: de::SeqAccess<'de>,
            {
                let mut out = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(1024 * 1024));
                while let Some(b) = seq.next_element()? {
                    out.push(b);
                }
                Ok(out)
            }
        }

        deserializer.deserialize_any(Visitor)
    }
}

/// Authoritative server-computed terminal cell-grid update (full viewport on
/// attach/resize/mode switch, or dirty-row diff + boundary scrollback push on
/// incremental live updates).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TerminalSyncFrame {
    pub frame_seq: u64,
    pub rows: u16,
    pub cols: u16,
    pub total_scrollback_rows: u64,
    pub trimmed_top_rows: u64,
    pub erase_scrollback_gen: u64,
    pub cursor_x: u16,
    pub cursor_y: u16,
    pub cursor_style: u8,
    pub mode_flags: u32,
    pub mouse_mode: u8,
    pub mouse_report_mode: u8,
    pub kitty_keyboard_flags: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    pub viewport_compression: u8,
    #[serde(default, with = "base64_bytes")]
    pub viewport_payload: Vec<u8>,
    pub pushed_scrollback_start_row: u64,
    pub pushed_scrollback_row_count: u32,
    pub pushed_scrollback_compression: u8,
    #[serde(default, with = "base64_bytes")]
    pub pushed_scrollback_payload: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncTerminalRequest {
    pub session_id: SessionId,
    pub client_id: ClientId,
    #[serde(default)]
    pub mode: AttachMode,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<SessionSize>,
    #[serde(default)]
    pub resize_pty: bool,
    #[serde(default)]
    pub restore_if_exited: bool,
    #[serde(default)]
    pub subscribe: bool,
    #[serde(default)]
    pub known_frame_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncTerminalResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription_id: Option<String>,
    pub snapshot: SessionSnapshot,
    pub lease: InputLeaseState,
    pub frame: TerminalSyncFrame,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchTerminalRowsRequest {
    pub session_id: SessionId,
    pub start_row: u64,
    pub row_count: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FetchTerminalRowsResponse {
    pub session_id: SessionId,
    pub start_row: u64,
    pub row_count: u32,
    pub total_scrollback_rows: u64,
    pub trimmed_top_rows: u64,
    pub erase_scrollback_gen: u64,
    pub compression: u8,
    #[serde(default, with = "base64_bytes")]
    pub payload: Vec<u8>,
}

/// Per-screen server-side diff cursor for one remote terminal subscriber.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct TerminalScreenCursor {
    pub initialized: bool,
    pub synced_seqno: usize,
    pub first_visible_stable: isize,
    pub physical_rows: usize,
    pub physical_cols: usize,
}

/// Per-subscriber server-side diff baseline stored in `WebSocketSessionConnection`.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TerminalSyncCursor {
    pub primary: TerminalScreenCursor,
    pub alt: TerminalScreenCursor,
    pub last_alt_screen: Option<bool>,
    pub last_erase_scrollback_gen: u64,
    pub last_erase_display_gen: u64,
    pub last_bell_gen: u64,
    pub last_title_gen: u64,
    pub last_mode_flags: u32,
    pub last_mouse_mode: u32,
    pub last_mouse_report_mode: u32,
    pub last_kitty_flags: u32,
    pub last_cursor_x: u32,
    pub last_cursor_y: u32,
    pub last_cursor_style: u32,
    pub last_total_scrollback_rows: u64,
    pub last_trimmed_top_rows: u64,
    pub next_frame_seq: u64,
}

impl TerminalSyncCursor {
    pub fn reset_keep_seq(&mut self) {
        let next_seq = self.next_frame_seq;
        *self = Self::default();
        self.next_frame_seq = next_seq;
    }

    pub fn reset_viewport_keep_generations(&mut self) {
        self.primary = TerminalScreenCursor::default();
        self.alt = TerminalScreenCursor::default();
        if self.last_alt_screen.is_some() {
            self.last_title_gen = self.last_title_gen.wrapping_add(u64::MAX);
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PollTerminalSyncOutcome {
    Idle,
    HoldForSynchronizedUpdate,
    Frame(Box<TerminalSyncFrame>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SessionEvent {
    ResyncRequired {
        session_id: SessionId,
        latest_event_seq: u64,
        snapshot: SessionSnapshot,
    },
    Output {
        session_id: SessionId,
        output_seq: u64,
        bytes: Vec<u8>,
    },
    Snapshot {
        session_id: SessionId,
        snapshot: SessionSnapshot,
    },
    LeaseChanged {
        session_id: SessionId,
        change: LeaseChange,
    },
    Exited {
        session_id: SessionId,
        completed: CompletedSession,
    },
    TerminalSync {
        session_id: SessionId,
        frame: Box<TerminalSyncFrame>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionEventEnvelope {
    pub event_seq: u64,
    pub event: SessionEvent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SubscribeSessionEventsRequest {
    pub session_id: SessionId,
    pub after_event_seq: Option<u64>,
}

pub type SessionEventReceiver = Receiver<SessionEventEnvelope>;

/// The server's self-reported version and update status, surfaced to clients on
/// the `Hello` handshake (Phase 1–2 of self-update) and over the local IPC
/// control protocol (Phase 4, the TUI banner). `latest_version` is `None` until
/// the daemon's background check has seen a published release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerUpdateInfo {
    /// The running daemon's version (its compiled `CARGO_PKG_VERSION`).
    pub server_version: String,
    /// Whether a strictly newer stable release has been observed.
    pub update_available: bool,
    /// The newest release tag seen, normalized without a leading `v`.
    pub latest_version: Option<String>,
}

/// Maximum bytes in one session message body.
pub const SESSION_MESSAGE_MAX_BODY_LEN: usize = 64 * 1024;
/// Maximum queued messages per session inbox; past this the send is rejected.
pub const SESSION_INBOX_CAPACITY: usize = 256;
/// Default timeout (in milliseconds) for `wait_for_session_messages`.
pub const SESSION_MESSAGE_DEFAULT_WAIT_TIMEOUT_MS: u64 = 30_000;
/// Maximum timeout (in milliseconds) for `wait_for_session_messages`.
pub const SESSION_MESSAGE_MAX_WAIT_TIMEOUT_MS: u64 = 300_000;

/// One direct message between sessions, queued in the target's side inbox.
/// Agents coordinate through these over MCP; delivery is poll-based
/// (`receive_session_messages` peeks unacked mail, `ack_session_messages`
/// confirms it, unacked mail redelivers).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMessage {
    /// Daemon-monotonic id, unique across all inboxes.
    pub id: u64,
    /// Sender session, caller-asserted: MCP has no caller session identity,
    /// and the daemon already trusts MCP clients with full read access.
    pub from: SessionId,
    pub body: String,
    /// Unix millis when the daemon queued the message.
    pub sent_at_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendSessionMessageRequest {
    pub from: SessionId,
    pub to: SessionId,
    pub body: String,
    #[serde(default)]
    pub wake: bool,
}

impl SendSessionMessageRequest {
    pub fn new(from: SessionId, to: SessionId, body: String) -> Self {
        Self {
            from,
            to,
            body,
            wake: false,
        }
    }

    pub fn with_wake(mut self, wake: bool) -> Self {
        self.wake = wake;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SendSessionMessageResponse {
    pub message_id: u64,
    #[serde(default)]
    pub woke: bool,
}

/// Default idle quiet period (in milliseconds) for `wait_for_sessions`.
pub const SESSION_WAIT_DEFAULT_IDLE_MS: u64 = 2_000;

fn default_wait_idle_ms() -> u64 {
    SESSION_WAIT_DEFAULT_IDLE_MS
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitForSessionsMode {
    #[default]
    Any,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionWaitOutcome {
    Exited,
    Blocked,
    MatchedOutput,
    Idle,
    InboxMessage,
    Running,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitForSessionsRequest {
    pub session_ids: Vec<SessionId>,
    #[serde(default)]
    pub mode: WaitForSessionsMode,
    #[serde(default)]
    pub output_contains: Option<String>,
    #[serde(default = "default_wait_idle_ms")]
    pub idle_ms: u64,
    #[serde(default)]
    pub for_inbox_session_id: Option<SessionId>,
    pub timeout_ms: u64,
}

impl WaitForSessionsRequest {
    pub fn new(session_ids: Vec<SessionId>, timeout_ms: u64) -> Self {
        Self {
            session_ids,
            mode: WaitForSessionsMode::Any,
            output_contains: None,
            idle_ms: SESSION_WAIT_DEFAULT_IDLE_MS,
            for_inbox_session_id: None,
            timeout_ms,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitedSessionStatus {
    pub session_id: SessionId,
    pub outcome: SessionWaitOutcome,
    pub exited: bool,
    pub pending_approval: bool,
    #[serde(default)]
    pub pending_approval_reason: Option<String>,
    pub quiet_ms: u64,
    pub output_seq: u64,
    #[serde(default)]
    pub snippet: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitForSessionsResponse {
    pub timed_out: bool,
    pub interrupted_by_inbox: bool,
    pub ready_sessions: Vec<WaitedSessionStatus>,
    pub sessions: Vec<WaitedSessionStatus>,
    #[serde(default)]
    pub inbox_messages: Vec<SessionMessage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WaitForSessionMessagesRequest {
    pub session_id: SessionId,
    pub timeout_ms: u64,
}

impl WaitForSessionMessagesRequest {
    pub fn new(session_id: SessionId, timeout_ms: u64) -> Self {
        Self {
            session_id,
            timeout_ms,
        }
    }
}

pub trait SessionApi {
    fn worker_operation(
        &self,
        _request: crate::workers::WorkerRequest,
    ) -> Result<crate::workers::WorkerResponse> {
        anyhow::bail!("managed workers are not supported by this session API")
    }
    fn list_sessions(&self) -> Result<Vec<SessionId>>;
    fn start_session(&self, request: StartSessionRequest) -> Result<SessionId>;
    fn attach_session(&self, request: AttachSessionRequest) -> Result<AttachSessionResponse>;
    fn subscribe_session_events(&self, session_id: SessionId) -> Result<SessionEventReceiver>;
    fn subscribe_session_events_from(
        &self,
        request: SubscribeSessionEventsRequest,
    ) -> Result<SessionEventReceiver> {
        if request.after_event_seq.is_some() {
            anyhow::bail!("event replay is not supported by this session API");
        }
        self.subscribe_session_events(request.session_id)
    }
    fn acquire_input_lease(&self, request: InputLeaseRequest) -> Result<LeaseChange>;
    fn release_input_lease(
        &self,
        session_id: SessionId,
        client_id: ClientId,
    ) -> Result<LeaseChange>;
    fn write_input(&self, request: WriteInputRequest) -> Result<()>;
    fn resize_session(&self, request: ResizeSessionRequest) -> Result<SessionSnapshot>;
    fn restore_session(&self, _request: RestoreSessionRequest) -> Result<SessionSnapshot> {
        anyhow::bail!("session restore is not supported by this session API")
    }
    fn snapshot_session(&self, session_id: SessionId) -> Result<SessionSnapshot>;
    fn styled_rows(&self, request: StyledRowsRequest) -> Result<StyledRowsResponse>;
    /// Queue a direct message in another session's side inbox, returning its
    /// id. Both ids must be known sessions; the body must be non-empty and
    /// within [`SESSION_MESSAGE_MAX_BODY_LEN`]; a full inbox rejects the
    /// send. Default: unsupported.
    fn send_session_message(&self, _from: SessionId, _to: SessionId, _body: String) -> Result<u64> {
        anyhow::bail!("session messaging is not supported by this session API")
    }
    /// Queue a direct message in another session's side inbox and optionally
    /// nudge the target session if it is currently idle or waiting for input.
    fn send_session_message_with_options(
        &self,
        request: SendSessionMessageRequest,
    ) -> Result<SendSessionMessageResponse> {
        let message_id = self.send_session_message(request.from, request.to, request.body)?;
        Ok(SendSessionMessageResponse {
            message_id,
            woke: false,
        })
    }
    /// Peek a session's unacked inbox mail (oldest first) without clearing
    /// it. Unknown sessions error; no unacked mail returns an empty vec.
    /// Default: unsupported.
    fn receive_session_messages(&self, _session_id: SessionId) -> Result<Vec<SessionMessage>> {
        anyhow::bail!("session messaging is not supported by this session API")
    }
    /// Wait up to `request.timeout_ms` for at least one unacked message in the
    /// session's inbox, returning all unacked messages (oldest first) or an
    /// empty vec on timeout.
    fn wait_for_session_messages(
        &self,
        _request: WaitForSessionMessagesRequest,
    ) -> Result<Vec<SessionMessage>> {
        anyhow::bail!("session messaging is not supported by this session API")
    }
    /// Wait up to `request.timeout_ms` for any or all target sessions to
    /// exit, hit an approval block, match output, become idle, or (optionally)
    /// for a coordinator inbox to receive a message. Default: unsupported.
    fn wait_for_sessions(
        &self,
        _request: WaitForSessionsRequest,
    ) -> Result<WaitForSessionsResponse> {
        anyhow::bail!("wait_for_sessions is not supported by this session API")
    }
    /// Confirm receipt, removing the ids from the session's inbox. Unknown
    /// ids are ignored (idempotent). Default: unsupported.
    fn ack_session_messages(&self, _session_id: SessionId, _message_ids: Vec<u64>) -> Result<()> {
        anyhow::bail!("session messaging is not supported by this session API")
    }
    fn shutdown_session(&self, session_id: SessionId) -> Result<CompletedSession>;
    /// Current snippet for every session (id, one-liner, detail). Sessions
    /// without a snippet yet carry `None`. Default: no snippets (summarization
    /// unsupported).
    #[allow(clippy::type_complexity)]
    fn list_session_snippets(&self) -> Result<Vec<(SessionId, Option<String>, Option<String>)>> {
        Ok(Vec::new())
    }
    /// Every session's rail metadata (git context plus last-output time), so a
    /// client can build its whole session list from one request without
    /// subscribing to each session's event stream. Default: no rows.
    fn list_session_contexts(&self) -> Result<Vec<SessionContextRow>> {
        Ok(Vec::new())
    }
    /// Sets whether this session auto-approves agent tool calls, or clears the
    /// override with `None` so the session follows the configured default.
    ///
    /// Deliberately three-state rather than a plain bool: a session that has
    /// never been touched must keep tracking the config default when that
    /// default changes, which a bool cannot express. Default: unsupported.
    fn set_session_judge_policy(
        &self,
        session_id: SessionId,
        enabled: Option<bool>,
    ) -> Result<crate::judge::SessionJudgePolicy> {
        let _ = (session_id, enabled);
        anyhow::bail!("per-session judge policy is not supported by this session API")
    }
    /// One session's judge policy.
    ///
    /// Targeted rather than reading it out of
    /// [`Self::list_session_contexts`]: that call fans out to a round trip per
    /// live session to build rows a caller asking about one session does not
    /// want. Default: unsupported.
    fn session_judge_policy(
        &self,
        session_id: SessionId,
    ) -> Result<crate::judge::SessionJudgePolicy> {
        let _ = session_id;
        anyhow::bail!("per-session judge policy is not supported by this session API")
    }
    /// Returns the judge policy for every active session. Implementations can override this
    /// to read all policies under a single lock rather than iterating.
    fn list_session_judge_policies(&self) -> Result<Vec<crate::judge::SessionJudgePolicyEntry>> {
        let ids = self.list_sessions()?;
        let mut entries = Vec::with_capacity(ids.len());
        for id in ids {
            if let Ok(policy) = self.session_judge_policy(id.clone()) {
                entries.push(crate::judge::SessionJudgePolicyEntry {
                    session_id: id,
                    policy,
                });
            }
        }
        Ok(entries)
    }
    /// Inspects the status of the tool-call approval judge hook in the given workspace.
    fn get_judge_hook_status(
        &self,
        workspace_path: Option<String>,
    ) -> Result<crate::judge::JudgeHookStatus> {
        let _ = workspace_path;
        anyhow::bail!("judge hook status is not supported by this session API")
    }
    /// Creates or updates `.agents/hooks.json` in the given workspace.
    fn configure_judge_hook(
        &self,
        workspace_path: Option<String>,
        enabled: bool,
    ) -> Result<crate::judge::JudgeHookStatus> {
        let _ = (workspace_path, enabled);
        anyhow::bail!("configuring judge hook is not supported by this session API")
    }
    /// Returns the recent decision history from the approval judge.
    fn get_judge_history(&self) -> Result<Vec<crate::judge::JudgeRecord>> {
        Ok(Vec::new())
    }
    /// Returns active judge rules including both builtins and custom rules.
    fn get_judge_rules(&self) -> Result<crate::judge::JudgeRulesInfo> {
        anyhow::bail!("get_judge_rules is not supported by this session API")
    }
    /// Adds a custom command prefix to the allow rules.
    fn add_judge_allow_command(&self, command: String) -> Result<crate::judge::JudgeRulesInfo> {
        let _ = command;
        anyhow::bail!("add_judge_allow_command is not supported by this session API")
    }
    /// Removes a custom command prefix from the allow rules.
    fn remove_judge_allow_command(&self, command: String) -> Result<crate::judge::JudgeRulesInfo> {
        let _ = command;
        anyhow::bail!("remove_judge_allow_command is not supported by this session API")
    }
    /// Adds a custom substring to the deny rules.
    fn add_judge_deny_substring(&self, substring: String) -> Result<crate::judge::JudgeRulesInfo> {
        let _ = substring;
        anyhow::bail!("add_judge_deny_substring is not supported by this session API")
    }
    /// Removes a custom substring from the deny rules.
    fn remove_judge_deny_substring(
        &self,
        substring: String,
    ) -> Result<crate::judge::JudgeRulesInfo> {
        let _ = substring;
        anyhow::bail!("remove_judge_deny_substring is not supported by this session API")
    }
    /// Update status to embed in the `Hello` handshake. Defaults to "this build,
    /// nothing newer known" so non-daemon implementors (test mocks, the MCP
    /// recorder) need not care; the daemon's `SessionManager` overrides it.
    fn server_update_info(&self) -> ServerUpdateInfo {
        ServerUpdateInfo {
            server_version: env!("CARGO_PKG_VERSION").to_string(),
            update_available: false,
            latest_version: None,
        }
    }
    /// Returns the synchronized session rail layout (pins and custom labels).
    fn get_rail_layout(&self) -> Result<RailLayout> {
        Ok(RailLayout::default())
    }
    /// Updates the pinned group and session ordering on the session rail.
    fn set_rail_pins(&self, group_keys: Vec<String>, session_ids: Vec<String>) -> Result<()> {
        let _ = (group_keys, session_ids);
        Ok(())
    }
    /// Sets or clears a custom human-readable label for a session.
    fn set_session_custom_label(&self, session_id: SessionId, label: Option<String>) -> Result<()> {
        let _ = (session_id, label);
        Ok(())
    }
    /// Performs a 1-RTT terminal state sync (optional restore, optional PTY
    /// resize, lease check/grant, metadata snapshot, and compressed viewport
    /// cell frame).
    fn sync_terminal_session(
        &self,
        _request: SyncTerminalRequest,
        _cursor: &mut TerminalSyncCursor,
    ) -> Result<(SessionSnapshot, InputLeaseState, TerminalSyncFrame)> {
        anyhow::bail!("terminal cell sync is not supported by this session API")
    }
    /// Polls a session's authoritative terminal grid against `cursor` to emit
    /// an incremental dirty-row diff when changes are pending.
    fn poll_terminal_sync(
        &self,
        _session_id: SessionId,
        _cursor: &mut TerminalSyncCursor,
        _force_full: bool,
    ) -> Result<PollTerminalSyncOutcome> {
        anyhow::bail!("terminal cell sync is not supported by this session API")
    }
    /// Fetches a random-access `[start_row .. start_row + row_count)` slice of
    /// packed scrollback rows for a session.
    fn fetch_terminal_rows(
        &self,
        _request: FetchTerminalRowsRequest,
    ) -> Result<FetchTerminalRowsResponse> {
        anyhow::bail!("terminal row fetching is not supported by this session API")
    }
    /// Register or update a session or human chat profile (handle, role).
    fn chat_register_profile(
        &self,
        _request: crate::chat::ChatRegisterProfileRequest,
    ) -> Result<crate::chat::ChatMemberProfile> {
        anyhow::bail!("agent chat is not supported by this session API")
    }
    /// List chat members and live presence.
    fn chat_list_members(&self) -> Result<Vec<crate::chat::ChatMemberProfile>> {
        anyhow::bail!("agent chat is not supported by this session API")
    }
    /// List channels and DMs visible to the caller, with unread and mention counts.
    fn chat_list_channels(
        &self,
        _request: crate::chat::ChatListChannelsRequest,
    ) -> Result<Vec<crate::chat::ChatChannel>> {
        anyhow::bail!("agent chat is not supported by this session API")
    }
    /// Create a named public or repo channel (idempotent if slug already exists).
    fn chat_create_channel(
        &self,
        _request: crate::chat::ChatCreateChannelRequest,
    ) -> Result<crate::chat::ChatChannel> {
        anyhow::bail!("agent chat is not supported by this session API")
    }
    /// Open or return the canonical direct-message channel between participants.
    fn chat_open_dm(
        &self,
        _request: crate::chat::ChatOpenDmRequest,
    ) -> Result<crate::chat::ChatChannel> {
        anyhow::bail!("agent chat is not supported by this session API")
    }
    /// Join or leave a chat channel.
    fn chat_join_leave_channel(
        &self,
        _request: crate::chat::ChatJoinLeaveChannelRequest,
    ) -> Result<crate::chat::ChatChannel> {
        anyhow::bail!("agent chat is not supported by this session API")
    }
    /// Post a message to a channel, DM, or thread, resolving `@mentions` and wake nudges.
    fn chat_send_message(
        &self,
        _request: crate::chat::ChatSendMessageRequest,
    ) -> Result<crate::chat::ChatSendMessageResponse> {
        anyhow::bail!("agent chat is not supported by this session API")
    }
    /// Read bounded channel or thread history and optionally advance the viewer's read cursor.
    fn chat_read_messages(
        &self,
        _request: crate::chat::ChatReadMessagesRequest,
    ) -> Result<crate::chat::ChatReadMessagesResponse> {
        anyhow::bail!("agent chat is not supported by this session API")
    }
    /// Block up to `request.timeout_ms` waiting for matching chat messages.
    fn chat_wait(
        &self,
        _request: crate::chat::ChatWaitRequest,
    ) -> Result<crate::chat::ChatWaitResponse> {
        anyhow::bail!("agent chat is not supported by this session API")
    }
    /// Add, remove, update, or exclusively claim a structured workflow signal on a message.
    fn chat_signal(
        &self,
        _request: crate::chat::ChatSignalRequest,
    ) -> Result<crate::chat::ChatSignalResponse> {
        anyhow::bail!("agent chat is not supported by this session API")
    }
    /// Advance the viewer's read cursor in a channel without returning message bodies.
    fn chat_mark_read(
        &self,
        _request: crate::chat::ChatMarkReadRequest,
    ) -> Result<crate::chat::ChatChannel> {
        anyhow::bail!("agent chat is not supported by this session API")
    }
    /// Search retained chat history across channels.
    fn chat_search(
        &self,
        _request: crate::chat::ChatSearchRequest,
    ) -> Result<Vec<crate::chat::ChatMessage>> {
        anyhow::bail!("agent chat is not supported by this session API")
    }
    /// List recent buffered agent activity events.
    fn list_agent_activity(
        &self,
        _request: crate::activity::ListAgentActivityRequest,
    ) -> Result<Vec<crate::activity::AgentActivityEvent>> {
        Ok(Vec::new())
    }
    /// List live per-session agent telemetry snapshots.
    fn list_agent_telemetry(&self) -> Result<Vec<crate::activity::SessionAgentTelemetry>> {
        Ok(Vec::new())
    }
}

impl<T: SessionApi + ?Sized> SessionApi for std::sync::Arc<T> {
    fn worker_operation(
        &self,
        request: crate::workers::WorkerRequest,
    ) -> Result<crate::workers::WorkerResponse> {
        (**self).worker_operation(request)
    }
    fn list_sessions(&self) -> Result<Vec<SessionId>> {
        (**self).list_sessions()
    }
    fn start_session(&self, request: StartSessionRequest) -> Result<SessionId> {
        (**self).start_session(request)
    }
    fn attach_session(&self, request: AttachSessionRequest) -> Result<AttachSessionResponse> {
        (**self).attach_session(request)
    }
    fn subscribe_session_events(&self, session_id: SessionId) -> Result<SessionEventReceiver> {
        (**self).subscribe_session_events(session_id)
    }
    fn subscribe_session_events_from(
        &self,
        request: SubscribeSessionEventsRequest,
    ) -> Result<SessionEventReceiver> {
        (**self).subscribe_session_events_from(request)
    }
    fn acquire_input_lease(&self, request: InputLeaseRequest) -> Result<LeaseChange> {
        (**self).acquire_input_lease(request)
    }
    fn release_input_lease(
        &self,
        session_id: SessionId,
        client_id: ClientId,
    ) -> Result<LeaseChange> {
        (**self).release_input_lease(session_id, client_id)
    }
    fn write_input(&self, request: WriteInputRequest) -> Result<()> {
        (**self).write_input(request)
    }
    fn resize_session(&self, request: ResizeSessionRequest) -> Result<SessionSnapshot> {
        (**self).resize_session(request)
    }
    fn restore_session(&self, request: RestoreSessionRequest) -> Result<SessionSnapshot> {
        (**self).restore_session(request)
    }
    fn snapshot_session(&self, session_id: SessionId) -> Result<SessionSnapshot> {
        (**self).snapshot_session(session_id)
    }
    fn styled_rows(&self, request: StyledRowsRequest) -> Result<StyledRowsResponse> {
        (**self).styled_rows(request)
    }
    fn send_session_message(&self, from: SessionId, to: SessionId, body: String) -> Result<u64> {
        (**self).send_session_message(from, to, body)
    }
    fn send_session_message_with_options(
        &self,
        request: SendSessionMessageRequest,
    ) -> Result<SendSessionMessageResponse> {
        (**self).send_session_message_with_options(request)
    }
    fn receive_session_messages(&self, session_id: SessionId) -> Result<Vec<SessionMessage>> {
        (**self).receive_session_messages(session_id)
    }
    fn wait_for_session_messages(
        &self,
        request: WaitForSessionMessagesRequest,
    ) -> Result<Vec<SessionMessage>> {
        (**self).wait_for_session_messages(request)
    }
    fn wait_for_sessions(
        &self,
        request: WaitForSessionsRequest,
    ) -> Result<WaitForSessionsResponse> {
        (**self).wait_for_sessions(request)
    }
    fn ack_session_messages(&self, session_id: SessionId, message_ids: Vec<u64>) -> Result<()> {
        (**self).ack_session_messages(session_id, message_ids)
    }
    fn shutdown_session(&self, session_id: SessionId) -> Result<CompletedSession> {
        (**self).shutdown_session(session_id)
    }
    #[allow(clippy::type_complexity)]
    fn list_session_snippets(&self) -> Result<Vec<(SessionId, Option<String>, Option<String>)>> {
        (**self).list_session_snippets()
    }
    fn list_session_contexts(&self) -> Result<Vec<SessionContextRow>> {
        (**self).list_session_contexts()
    }
    fn set_session_judge_policy(
        &self,
        session_id: SessionId,
        enabled: Option<bool>,
    ) -> Result<crate::judge::SessionJudgePolicy> {
        (**self).set_session_judge_policy(session_id, enabled)
    }
    fn list_session_judge_policies(&self) -> Result<Vec<crate::judge::SessionJudgePolicyEntry>> {
        (**self).list_session_judge_policies()
    }
    fn session_judge_policy(
        &self,
        session_id: SessionId,
    ) -> Result<crate::judge::SessionJudgePolicy> {
        (**self).session_judge_policy(session_id)
    }
    fn get_judge_hook_status(
        &self,
        workspace_path: Option<String>,
    ) -> Result<crate::judge::JudgeHookStatus> {
        (**self).get_judge_hook_status(workspace_path)
    }
    fn configure_judge_hook(
        &self,
        workspace_path: Option<String>,
        enabled: bool,
    ) -> Result<crate::judge::JudgeHookStatus> {
        (**self).configure_judge_hook(workspace_path, enabled)
    }
    fn get_judge_history(&self) -> Result<Vec<crate::judge::JudgeRecord>> {
        (**self).get_judge_history()
    }
    fn get_judge_rules(&self) -> Result<crate::judge::JudgeRulesInfo> {
        (**self).get_judge_rules()
    }
    fn add_judge_allow_command(&self, command: String) -> Result<crate::judge::JudgeRulesInfo> {
        (**self).add_judge_allow_command(command)
    }
    fn remove_judge_allow_command(&self, command: String) -> Result<crate::judge::JudgeRulesInfo> {
        (**self).remove_judge_allow_command(command)
    }
    fn add_judge_deny_substring(&self, substring: String) -> Result<crate::judge::JudgeRulesInfo> {
        (**self).add_judge_deny_substring(substring)
    }
    fn remove_judge_deny_substring(
        &self,
        substring: String,
    ) -> Result<crate::judge::JudgeRulesInfo> {
        (**self).remove_judge_deny_substring(substring)
    }
    fn server_update_info(&self) -> ServerUpdateInfo {
        (**self).server_update_info()
    }
    fn get_rail_layout(&self) -> Result<RailLayout> {
        (**self).get_rail_layout()
    }
    fn set_rail_pins(&self, group_keys: Vec<String>, session_ids: Vec<String>) -> Result<()> {
        (**self).set_rail_pins(group_keys, session_ids)
    }
    fn set_session_custom_label(&self, session_id: SessionId, label: Option<String>) -> Result<()> {
        (**self).set_session_custom_label(session_id, label)
    }
    fn sync_terminal_session(
        &self,
        request: SyncTerminalRequest,
        cursor: &mut TerminalSyncCursor,
    ) -> Result<(SessionSnapshot, InputLeaseState, TerminalSyncFrame)> {
        (**self).sync_terminal_session(request, cursor)
    }
    fn poll_terminal_sync(
        &self,
        session_id: SessionId,
        cursor: &mut TerminalSyncCursor,
        force_full: bool,
    ) -> Result<PollTerminalSyncOutcome> {
        (**self).poll_terminal_sync(session_id, cursor, force_full)
    }
    fn fetch_terminal_rows(
        &self,
        request: FetchTerminalRowsRequest,
    ) -> Result<FetchTerminalRowsResponse> {
        (**self).fetch_terminal_rows(request)
    }
    fn chat_register_profile(
        &self,
        request: crate::chat::ChatRegisterProfileRequest,
    ) -> Result<crate::chat::ChatMemberProfile> {
        (**self).chat_register_profile(request)
    }
    fn chat_list_members(&self) -> Result<Vec<crate::chat::ChatMemberProfile>> {
        (**self).chat_list_members()
    }
    fn chat_list_channels(
        &self,
        request: crate::chat::ChatListChannelsRequest,
    ) -> Result<Vec<crate::chat::ChatChannel>> {
        (**self).chat_list_channels(request)
    }
    fn chat_create_channel(
        &self,
        request: crate::chat::ChatCreateChannelRequest,
    ) -> Result<crate::chat::ChatChannel> {
        (**self).chat_create_channel(request)
    }
    fn chat_open_dm(
        &self,
        request: crate::chat::ChatOpenDmRequest,
    ) -> Result<crate::chat::ChatChannel> {
        (**self).chat_open_dm(request)
    }
    fn chat_join_leave_channel(
        &self,
        request: crate::chat::ChatJoinLeaveChannelRequest,
    ) -> Result<crate::chat::ChatChannel> {
        (**self).chat_join_leave_channel(request)
    }
    fn chat_send_message(
        &self,
        request: crate::chat::ChatSendMessageRequest,
    ) -> Result<crate::chat::ChatSendMessageResponse> {
        (**self).chat_send_message(request)
    }
    fn chat_read_messages(
        &self,
        request: crate::chat::ChatReadMessagesRequest,
    ) -> Result<crate::chat::ChatReadMessagesResponse> {
        (**self).chat_read_messages(request)
    }
    fn chat_wait(
        &self,
        request: crate::chat::ChatWaitRequest,
    ) -> Result<crate::chat::ChatWaitResponse> {
        (**self).chat_wait(request)
    }
    fn chat_signal(
        &self,
        request: crate::chat::ChatSignalRequest,
    ) -> Result<crate::chat::ChatSignalResponse> {
        (**self).chat_signal(request)
    }
    fn chat_mark_read(
        &self,
        request: crate::chat::ChatMarkReadRequest,
    ) -> Result<crate::chat::ChatChannel> {
        (**self).chat_mark_read(request)
    }
    fn chat_search(
        &self,
        request: crate::chat::ChatSearchRequest,
    ) -> Result<Vec<crate::chat::ChatMessage>> {
        (**self).chat_search(request)
    }
    fn list_agent_activity(
        &self,
        request: crate::activity::ListAgentActivityRequest,
    ) -> Result<Vec<crate::activity::AgentActivityEvent>> {
        (**self).list_agent_activity(request)
    }
    fn list_agent_telemetry(&self) -> Result<Vec<crate::activity::SessionAgentTelemetry>> {
        (**self).list_agent_telemetry()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observer_attach_is_default_and_does_not_grant_input() {
        assert_eq!(AttachMode::default(), AttachMode::Observer);
        assert!(!AttachMode::Observer.grants_input());
        assert!(AttachMode::InteractiveController.grants_input());
        assert!(AttachMode::AgentController.grants_input());
    }

    #[test]
    fn input_lease_tracks_acquire_takeover_and_release() {
        let mut lease = InputLeaseState::default();
        let tui = ClientId::new("local-tui").expect("client id");
        let agent = ClientId::new("agent").expect("client id");

        let acquired = lease.acquire(tui.clone(), InputControllerKind::Interactive);
        assert_eq!(acquired.action, LeaseChangeAction::Acquired);
        assert_eq!(acquired.generation, 1);
        assert_eq!(lease.holder.as_ref().unwrap().client_id, tui);

        let takeover = lease.acquire(agent.clone(), InputControllerKind::Agent);
        assert_eq!(takeover.action, LeaseChangeAction::TakenOver);
        assert_eq!(takeover.generation, 2);
        assert_eq!(takeover.previous.unwrap().client_id, tui);
        assert_eq!(lease.holder.as_ref().unwrap().client_id, agent);

        assert!(lease.release(&tui).is_none());
        let released = lease.release(&agent).expect("release current holder");
        assert_eq!(released.action, LeaseChangeAction::Released);
        assert_eq!(released.generation, 3);
        assert!(lease.holder.is_none());
    }

    #[test]
    fn session_size_validates_transport_bounds() {
        SessionSize::default().validate().expect("default size");

        let size = SessionSize {
            rows: 0,
            ..SessionSize::default()
        };
        assert!(size.validate().is_err());

        let size = SessionSize {
            cols: u16::MAX as usize + 1,
            ..SessionSize::default()
        };
        assert!(size.validate().is_err());
    }

    #[test]
    fn start_session_request_requires_command_and_valid_size() {
        let request = StartSessionRequest::new("/bin/sh");
        request.validate().expect("valid request");

        let request = StartSessionRequest::new(" ");
        assert!(request.validate().is_err());
    }

    fn ctx(repo: Option<&str>, worktree: Option<&str>, branch: Option<&str>) -> SessionContext {
        SessionContext {
            repository_root: repo.map(PathBuf::from),
            worktree_root: worktree.map(PathBuf::from),
            branch: branch.map(str::to_string),
        }
    }

    #[test]
    fn path_leaf_name_takes_the_last_component() {
        assert_eq!(
            path_leaf_name(Path::new("/home/dev/triage")).as_deref(),
            Some("triage")
        );
        // A path with no final component has no leaf.
        assert_eq!(path_leaf_name(Path::new("/")), None);
    }

    #[test]
    fn distinct_worktree_root_hides_the_repo_root() {
        // Worktree equal to the repo root is not distinct.
        assert_eq!(
            ctx(Some("/home/dev/triage"), Some("/home/dev/triage"), None).distinct_worktree_root(),
            None
        );
        // A linked worktree under the repo is distinct.
        assert_eq!(
            ctx(
                Some("/home/dev/triage"),
                Some("/home/dev/triage/worktrees/feat-summary"),
                None,
            )
            .distinct_worktree_root(),
            Some(Path::new("/home/dev/triage/worktrees/feat-summary"))
        );
        // Worktree set without a repo root is still distinct.
        assert_eq!(
            ctx(None, Some("/tmp/scratch"), None).distinct_worktree_root(),
            Some(Path::new("/tmp/scratch"))
        );
    }

    #[test]
    fn branch_name_treats_empty_as_absent() {
        assert_eq!(ctx(None, None, Some("main")).branch_name(), Some("main"));
        assert_eq!(ctx(None, None, Some("")).branch_name(), None);
        assert_eq!(ctx(None, None, None).branch_name(), None);
    }

    #[test]
    fn localization_label_joins_repo_branch_worktree() {
        // Linked worktree: all three parts, worktree leaf distinct from branch.
        assert_eq!(
            ctx(
                Some("/home/dev/triage"),
                Some("/home/dev/triage/worktrees/feat-summary"),
                Some("feat/summary"),
            )
            .localization_label()
            .as_deref(),
            Some("triage  ·  feat/summary  ·  feat-summary")
        );

        // Working in the repo root itself: worktree leaf is hidden.
        assert_eq!(
            ctx(
                Some("/home/dev/triage"),
                Some("/home/dev/triage"),
                Some("main"),
            )
            .localization_label()
            .as_deref(),
            Some("triage  ·  main")
        );

        // Worktree leaf that merely echoes the branch is suppressed.
        assert_eq!(
            ctx(
                Some("/home/dev/triage"),
                Some("/home/dev/triage/worktrees/feature"),
                Some("feature"),
            )
            .localization_label()
            .as_deref(),
            Some("triage  ·  feature")
        );

        // No git context at all: no label.
        assert_eq!(ctx(None, None, None).localization_label(), None);
    }

    #[test]
    fn session_snapshot_json_compresses_raw_output() {
        let original_bytes =
            b"Hello world! Terminal scrollback line 1\nTerminal scrollback line 2\n".to_vec();
        let snapshot = SessionSnapshot {
            output_seq: 10,
            bytes_logged: 100,
            size: SessionSize::default(),
            visible_rows: vec!["row1".to_string()],
            styled_rows_start: 0,
            styled_rows: Vec::new(),
            cursor: TerminalCursor {
                row: 0,
                col: 0,
                visible: true,
            },
            current_working_directory: None,
            context: None,
            bracketed_paste_enabled: false,
            exited: false,
            raw_output: original_bytes.clone(),
            raw_output_start: 0,
            raw_output_prefix: original_bytes.clone(),
            snippet: None,
            snippet_detail: None,
            agent: None,
            parent_session_id: None,
            outlive_parent: false,
            pending_approval: false,
            pending_approval_reason: None,
            exited_live: false,
        };

        let json_str = serde_json::to_string(&snapshot).expect("serialize snapshot");
        let json_val: serde_json::Value = serde_json::from_str(&json_str).expect("parse json");

        // Verify it was serialized as a base64 string, not an array of numbers
        assert!(json_val["raw_output"].is_string());
        assert!(json_val["raw_output_prefix"].is_string());
        let encoded_str = json_val["raw_output"].as_str().unwrap();
        assert!(!encoded_str.is_empty());

        let round_trip: SessionSnapshot =
            serde_json::from_str(&json_str).expect("deserialize snapshot");
        assert_eq!(round_trip.raw_output, original_bytes);
        assert_eq!(round_trip.raw_output_prefix, original_bytes);
    }

    #[test]
    fn session_snapshot_json_handles_empty_raw_output() {
        let snapshot = SessionSnapshot {
            output_seq: 0,
            bytes_logged: 0,
            size: SessionSize::default(),
            visible_rows: Vec::new(),
            styled_rows_start: 0,
            styled_rows: Vec::new(),
            cursor: TerminalCursor {
                row: 0,
                col: 0,
                visible: true,
            },
            current_working_directory: None,
            context: None,
            bracketed_paste_enabled: false,
            exited: false,
            raw_output: Vec::new(),
            raw_output_start: 0,
            raw_output_prefix: Vec::new(),
            snippet: None,
            snippet_detail: None,
            agent: None,
            parent_session_id: None,
            outlive_parent: false,
            pending_approval: false,
            pending_approval_reason: None,
            exited_live: false,
        };

        let json_str = serde_json::to_string(&snapshot).expect("serialize snapshot");
        let json_val: serde_json::Value = serde_json::from_str(&json_str).expect("parse json");
        assert_eq!(json_val["raw_output"], "");

        let round_trip: SessionSnapshot =
            serde_json::from_str(&json_str).expect("deserialize snapshot");
        assert!(round_trip.raw_output.is_empty());
    }

    #[test]
    fn session_snapshot_json_deserializes_legacy_array() {
        let size = serde_json::to_value(SessionSize::default()).unwrap();
        let legacy_json = serde_json::json!({
            "output_seq": 1,
            "bytes_logged": 4,
            "size": size,
            "visible_rows": [],
            "styled_rows_start": 0,
            "styled_rows": [],
            "cursor": { "col": 0, "row": 0, "visible": true },
            "current_working_directory": null,
            "context": null,
            "bracketed_paste_enabled": false,
            "exited": false,
            "raw_output": [65, 66, 67, 68],
            "raw_output_start": 0
        });

        let deserialized: SessionSnapshot =
            serde_json::from_value(legacy_json).expect("deserialize legacy snapshot");
        assert_eq!(deserialized.raw_output, b"ABCD");
    }

    #[test]
    fn session_snapshot_json_deserializes_uncompressed_base64() {
        let size = serde_json::to_value(SessionSize::default()).unwrap();
        // "QUJDRA==" is standard base64 for b"ABCD" without gzip compression
        let base64_json = serde_json::json!({
            "output_seq": 1,
            "bytes_logged": 4,
            "size": size,
            "visible_rows": [],
            "styled_rows_start": 0,
            "styled_rows": [],
            "cursor": { "col": 0, "row": 0, "visible": true },
            "current_working_directory": null,
            "context": null,
            "bracketed_paste_enabled": false,
            "exited": false,
            "raw_output": "QUJDRA==",
            "raw_output_start": 0
        });

        let deserialized: SessionSnapshot =
            serde_json::from_value(base64_json).expect("deserialize uncompressed base64 snapshot");
        assert_eq!(deserialized.raw_output, b"ABCD");
    }

    #[test]
    fn session_snapshot_json_rejects_corrupted_gzip() {
        use base64::Engine;
        let size = serde_json::to_value(SessionSize::default()).unwrap();
        // Starts with gzip magic bytes 0x1f, 0x8b but has corrupt payload
        let corrupt_bytes = vec![0x1f, 0x8b, 0x08, 0x00, 0xff, 0xff, 0xff];
        let encoded = base64::engine::general_purpose::STANDARD.encode(&corrupt_bytes);
        let corrupt_json = serde_json::json!({
            "output_seq": 1,
            "bytes_logged": 4,
            "size": size,
            "visible_rows": [],
            "styled_rows_start": 0,
            "styled_rows": [],
            "cursor": { "col": 0, "row": 0, "visible": true },
            "current_working_directory": null,
            "context": null,
            "bracketed_paste_enabled": false,
            "exited": false,
            "raw_output": encoded,
            "raw_output_start": 0
        });

        let result: Result<SessionSnapshot, _> = serde_json::from_value(corrupt_json);
        assert!(result.is_err());
    }

    #[test]
    fn session_snapshot_json_rejects_oversized_decompression() {
        use base64::Engine;
        use flate2::Compression;
        use flate2::write::GzEncoder;
        use std::io::Write;

        let size = serde_json::to_value(SessionSize::default()).unwrap();
        // 17.4 MiB of zeroes (> 16 MiB limit) compresses to ~17 KiB
        let chunk = [0u8; 64 * 1024];
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        for _ in 0..272 {
            encoder.write_all(&chunk).unwrap();
        }
        let compressed = encoder.finish().unwrap();
        let encoded = base64::engine::general_purpose::STANDARD.encode(&compressed);

        let bomb_json = serde_json::json!({
            "output_seq": 1,
            "bytes_logged": 4,
            "size": size,
            "visible_rows": [],
            "styled_rows_start": 0,
            "styled_rows": [],
            "cursor": { "col": 0, "row": 0, "visible": true },
            "current_working_directory": null,
            "context": null,
            "bracketed_paste_enabled": false,
            "exited": false,
            "raw_output": encoded,
            "raw_output_start": 0
        });

        let result: Result<SessionSnapshot, _> = serde_json::from_value(bomb_json);
        assert!(result.is_err());
        let err_msg = result.unwrap_err().to_string();
        assert!(err_msg.contains("exceeds maximum size limit"));
    }

    #[test]
    fn session_snapshot_json_deserializes_raw_byte_buf() {
        struct RawBytesDeserializer<'a>(&'a [u8]);

        impl<'de, 'a> serde::Deserializer<'de> for RawBytesDeserializer<'a> {
            type Error = serde::de::value::Error;

            fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
            where
                V: serde::de::Visitor<'de>,
            {
                visitor.visit_bytes(self.0)
            }

            serde::forward_to_deserialize_any! {
                bool i8 i16 i32 i64 u8 u16 u32 u64 f32 f64 char str string
                bytes byte_buf option unit unit_struct newtype_struct seq tuple
                tuple_struct map struct enum identifier ignored_any
            }
        }

        let raw = b"native binary bytes";
        let deserialized = compressed_bytes::deserialize(RawBytesDeserializer(raw))
            .expect("deserialize raw bytes");
        assert_eq!(deserialized, raw);
    }

    #[test]
    fn session_id_rejects_path_separators_and_traversal_components() {
        for (invalid, expected_err) in [
            ("", "session id must be set"),
            ("   ", "session id must be set"),
            (" . ", "path separators or traversal segments"),
            (".", "path separators or traversal segments"),
            ("..", "path separators or traversal segments"),
            ("../etc/passwd", "path separators or traversal segments"),
            ("session/1", "path separators or traversal segments"),
            ("session\\1", "path separators or traversal segments"),
            ("session\0id", "control characters"),
            ("session\nid", "control characters"),
            ("session\x1b[31mid", "control characters"),
        ] {
            let err = SessionId::new(invalid).expect_err("expected SessionId::new to fail");
            assert!(
                err.to_string().contains(expected_err),
                "expected SessionId::new({invalid:?}) error to contain {expected_err:?}, got: {err}"
            );
            let json = serde_json::to_string(invalid).unwrap();
            let de_err = serde_json::from_str::<SessionId>(&json)
                .expect_err("expected serde Deserialize SessionId to fail");
            assert!(
                de_err.to_string().contains(expected_err),
                "expected serde Deserialize SessionId({invalid:?}) error to contain {expected_err:?}, got: {de_err}"
            );
        }
        assert!(SessionId::new("session-1").is_ok());
        assert!(SessionId::new("session.v1").is_ok());
        assert_eq!(
            serde_json::from_str::<SessionId>("\"session-1\"")
                .unwrap()
                .as_str(),
            "session-1"
        );

        for (invalid, expected_err) in [
            ("", "client id must be set"),
            ("   ", "client id must be set"),
            ("client\0id", "control characters"),
            ("client\nid", "control characters"),
            ("client\x1b[31m", "control characters"),
        ] {
            let err = ClientId::new(invalid).expect_err("expected ClientId::new to fail");
            assert!(
                err.to_string().contains(expected_err),
                "expected ClientId::new({invalid:?}) error to contain {expected_err:?}, got: {err}"
            );
            let json = serde_json::to_string(invalid).unwrap();
            let de_err = serde_json::from_str::<ClientId>(&json)
                .expect_err("expected serde Deserialize ClientId to fail");
            assert!(
                de_err.to_string().contains(expected_err),
                "expected serde Deserialize ClientId({invalid:?}) error to contain {expected_err:?}, got: {de_err}"
            );
        }
        assert_eq!(
            serde_json::from_str::<ClientId>("\"client-1\"")
                .unwrap()
                .as_str(),
            "client-1"
        );
    }

    #[test]
    fn session_message_serde_round_trip() {
        let message = SessionMessage {
            id: 7,
            from: SessionId::new("agent-a").unwrap(),
            body: "handoff: build is green".to_string(),
            sent_at_ms: 1_700_000_000_000,
        };
        let json = serde_json::to_string(&message).unwrap();
        assert_eq!(
            serde_json::from_str::<SessionMessage>(&json).unwrap(),
            message
        );
    }
}
