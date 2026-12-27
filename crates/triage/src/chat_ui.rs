use std::borrow::Cow;
use std::time::{Duration, Instant};

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, Paragraph};
use triage::ChatBackend;
use triage_core::chat::{
    CHAT_DEFAULT_SEARCH_LIMIT, CHAT_MESSAGE_MAX_BODY_LEN, ChannelId, ChannelKind, ChatChannel,
    ChatCreateChannelRequest, ChatJoinLeaveChannelRequest, ChatMemberProfile, ChatMessage,
    ChatOpenDmRequest, ChatPresence, ChatReadMessagesRequest, ChatSearchRequest,
    ChatSendMessageRequest, ChatSignalKind, ChatSignalRequest,
};
use triage_core::session::SessionId;
use unicode_width::UnicodeWidthStr;

const ACTIVE_CHAT_POLL_INTERVAL: Duration = Duration::from_millis(800);
const BACKGROUND_BADGE_POLL_INTERVAL: Duration = Duration::from_secs(3);
const MAX_POLL_BACKOFF: Duration = Duration::from_secs(15);
pub(crate) const MAX_DISPLAY_MESSAGES: usize = 100;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatFocus {
    Channels,
    Messages,
    Thread,
    Composer,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChatKeyOutcome {
    Consumed,
    CloseChat,
    JumpToSession(SessionId),
}

pub struct ChatUiState {
    pub open: bool,
    pub focus: ChatFocus,
    pub channels: Vec<ChatChannelSummary>,
    pub members: Vec<ChatMemberProfile>,
    pub selected_channel_id: ChannelId,
    pub messages: Vec<ChatMessage>,
    pub selected_message_idx: Option<usize>,
    pub thread_root_id: Option<u64>,
    pub thread_messages: Vec<ChatMessage>,
    pub selected_thread_idx: Option<usize>,
    pub composer: String,
    pub search_results: Option<(String, Vec<ChatMessage>)>,
    pub search_selected_idx: Option<usize>,
    pub status_note: Option<String>,
    last_poll: Option<Instant>,
    consecutive_poll_errors: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatChannelSummary {
    pub channel: ChatChannel,
}

impl Default for ChatUiState {
    fn default() -> Self {
        Self::new()
    }
}

impl ChatUiState {
    pub fn new() -> Self {
        Self {
            open: false,
            focus: ChatFocus::Messages,
            channels: Vec::new(),
            members: Vec::new(),
            selected_channel_id: ChannelId::default(),
            messages: Vec::new(),
            selected_message_idx: None,
            thread_root_id: None,
            thread_messages: Vec::new(),
            selected_thread_idx: None,
            composer: String::new(),
            search_results: None,
            search_selected_idx: None,
            status_note: None,
            last_poll: None,
            consecutive_poll_errors: 0,
        }
    }

    pub fn unread_totals(&self) -> (u32, u32) {
        self.channels.iter().fold((0, 0), |(unreads, mentions), c| {
            (
                unreads.saturating_add(c.channel.unread_count),
                mentions.saturating_add(c.channel.unread_mention_count),
            )
        })
    }

    fn switch_channel(&mut self, channel_id: ChannelId) {
        self.search_results = None;
        self.search_selected_idx = None;
        if self.selected_channel_id == channel_id {
            return;
        }
        self.selected_channel_id = channel_id;
        self.messages.clear();
        self.selected_message_idx = None;
        self.thread_root_id = None;
        self.thread_messages.clear();
        self.selected_thread_idx = None;
        self.clear_thread_error_note();
        if self.focus == ChatFocus::Thread {
            self.focus = ChatFocus::Messages;
        }
    }

    fn upsert_channel(&mut self, channel: ChatChannel) {
        if let Some(existing) = self
            .channels
            .iter_mut()
            .find(|c| c.channel.id == channel.id)
        {
            existing.channel = channel;
        } else {
            self.channels.push(ChatChannelSummary { channel });
        }
    }

    fn clear_poll_error_note(&mut self) {
        if self
            .status_note
            .as_deref()
            .is_some_and(|n| n.starts_with("chat error:"))
        {
            self.status_note = None;
        }
    }

    fn clear_thread_error_note(&mut self) {
        if self
            .status_note
            .as_deref()
            .is_some_and(|n| n.starts_with("thread error:"))
        {
            self.status_note = None;
        }
    }

    pub fn maybe_poll(&mut self, app: &dyn ChatBackend) -> bool {
        app.sync_chat_poll_target(self.open, &self.selected_channel_id, self.thread_root_id);
        app.set_chat_poll_searching(self.search_results.is_some());

        if app.background_chat_poller_stopped() {
            if self.open && self.status_note.is_none() {
                self.status_note = Some("chat poller stopped; press r to refresh".to_string());
                return true;
            }
            return false;
        }

        if app.has_background_chat_poller() {
            let Some(snapshot) = app.drain_chat_poll() else {
                return false;
            };
            let prev_channels = self.channels.clone();
            let prev_members = self.members.clone();
            let prev_messages = self.messages.clone();
            let prev_thread_messages = self.thread_messages.clone();
            let prev_channel_id = self.selected_channel_id.clone();
            let prev_thread_root = self.thread_root_id;
            let prev_note = self.status_note.clone();

            if let Some(channels) = snapshot.channels {
                if !channels.iter().any(|c| c.id == self.selected_channel_id)
                    && let Some(first) = channels.first()
                {
                    let first_id = first.id.clone();
                    self.switch_channel(first_id);
                }
                self.channels = channels
                    .into_iter()
                    .map(|channel| ChatChannelSummary { channel })
                    .collect();
            }
            if let Some(members) = snapshot.members {
                self.members = members;
            }
            let main_error = snapshot.error.is_some();
            if let Some(err) = snapshot.error {
                if self.open {
                    self.status_note = Some(err);
                } else {
                    tracing::warn!("{err}");
                }
            } else if !self.open || snapshot.channel_id == self.selected_channel_id {
                self.clear_poll_error_note();
            }
            if self.open && snapshot.channel_id == self.selected_channel_id {
                if let Some(msgs) = snapshot.messages {
                    replace_messages_preserving_selection(
                        &mut self.messages,
                        &mut self.selected_message_idx,
                        msgs,
                    );
                }
                if !main_error
                    && self.thread_root_id.is_some()
                    && snapshot.thread_root_id == self.thread_root_id
                {
                    if let Some(thread_err) = snapshot.thread_error {
                        self.status_note = Some(thread_err);
                    } else if let Some(t_msgs) = snapshot.thread_messages {
                        replace_messages_preserving_selection(
                            &mut self.thread_messages,
                            &mut self.selected_thread_idx,
                            t_msgs,
                        );
                        self.clear_thread_error_note();
                    }
                }
            }

            return self.channels != prev_channels
                || self.members != prev_members
                || self.messages != prev_messages
                || self.thread_messages != prev_thread_messages
                || self.selected_channel_id != prev_channel_id
                || self.thread_root_id != prev_thread_root
                || self.status_note != prev_note;
        }

        let base_interval = if self.open {
            ACTIVE_CHAT_POLL_INTERVAL
        } else {
            BACKGROUND_BADGE_POLL_INTERVAL
        };
        let wait = if self.consecutive_poll_errors == 0 {
            base_interval
        } else {
            let shift = self.consecutive_poll_errors.min(4);
            base_interval
                .saturating_mul(1u32 << shift)
                .min(MAX_POLL_BACKOFF)
        };
        if let Some(last) = self.last_poll
            && last.elapsed() < wait
        {
            return false;
        }

        let prev_channels = self.channels.clone();
        let prev_members = self.members.clone();
        let prev_messages = self.messages.clone();
        let prev_thread_messages = self.thread_messages.clone();
        let prev_channel_id = self.selected_channel_id.clone();
        let prev_thread_root = self.thread_root_id;
        let prev_note = self.status_note.clone();

        if self.open {
            self.refresh_active_internal(app, self.search_results.is_none());
        } else {
            let ok = self.refresh_summary_with_members(app, false);
            if ok {
                self.consecutive_poll_errors = 0;
            } else {
                self.consecutive_poll_errors = self.consecutive_poll_errors.saturating_add(1);
            }
        }
        self.last_poll = Some(Instant::now());

        self.channels != prev_channels
            || self.members != prev_members
            || self.messages != prev_messages
            || self.thread_messages != prev_thread_messages
            || self.selected_channel_id != prev_channel_id
            || self.thread_root_id != prev_thread_root
            || self.status_note != prev_note
    }

    pub fn open_chat(&mut self, app: &dyn ChatBackend) {
        self.open = true;
        self.focus = ChatFocus::Messages;
        self.refresh_active(app, true);
    }

    pub fn close_chat(&mut self, app: &dyn ChatBackend) {
        self.open = false;
        self.search_results = None;
        self.search_selected_idx = None;
        self.status_note = None;
        app.sync_chat_poll_target(self.open, &self.selected_channel_id, self.thread_root_id);
        app.set_chat_poll_searching(false);
    }

    fn refresh_summary_with_members(&mut self, app: &dyn ChatBackend, fetch_members: bool) -> bool {
        let mut all_ok = true;
        match app.chat_list_channels() {
            Ok(channels) => {
                if !channels.iter().any(|c| c.id == self.selected_channel_id)
                    && let Some(first) = channels.first()
                {
                    let first_id = first.id.clone();
                    self.switch_channel(first_id);
                }
                self.channels = channels
                    .into_iter()
                    .map(|channel| ChatChannelSummary { channel })
                    .collect();
            }
            Err(err) => {
                all_ok = false;
                if self.open {
                    self.status_note = Some(format!("chat error: {err:#}"));
                } else {
                    tracing::warn!("chat channel refresh failed: {err:#}");
                }
            }
        }
        if fetch_members {
            match app.chat_list_members() {
                Ok(members) => {
                    self.members = members;
                }
                Err(err) => {
                    all_ok = false;
                    if self.open {
                        self.status_note = Some(format!("chat error: {err:#}"));
                    } else {
                        tracing::warn!("chat member refresh failed: {err:#}");
                    }
                }
            }
        }
        all_ok
    }

    pub fn refresh_active(&mut self, app: &dyn ChatBackend, mark_read: bool) {
        self.refresh_active_internal(app, mark_read);
        self.last_poll = Some(Instant::now());
        app.sync_chat_poll_target(self.open, &self.selected_channel_id, self.thread_root_id);
        app.set_chat_poll_searching(self.search_results.is_some());
    }

    fn refresh_active_internal(&mut self, app: &dyn ChatBackend, mark_read: bool) {
        let summary_ok = self.refresh_summary_with_members(app, true);
        let ch_id = self.selected_channel_id.clone();
        let mut had_error = !summary_ok;
        let mut main_read_ok = false;

        match app.chat_read_messages(ChatReadMessagesRequest {
            channel_id: ch_id.clone(),
            thread_root_id: None,
            viewer: app.human_chat_actor(),
            after_id: None,
            before_id: None,
            unread_only: false,
            limit: Some(MAX_DISPLAY_MESSAGES),
            mark_read,
        }) {
            Ok(resp) => {
                main_read_ok = true;
                replace_messages_preserving_selection(
                    &mut self.messages,
                    &mut self.selected_message_idx,
                    resp.messages,
                );
                self.upsert_channel(resp.channel);
                if summary_ok {
                    self.clear_poll_error_note();
                }
            }
            Err(err) => {
                had_error = true;
                self.status_note = Some(format!("chat error: {err:#}"));
            }
        }

        if main_read_ok && let Some(root_id) = self.thread_root_id {
            match app.chat_read_messages(ChatReadMessagesRequest {
                channel_id: ch_id,
                thread_root_id: Some(root_id),
                viewer: app.human_chat_actor(),
                after_id: None,
                before_id: None,
                unread_only: false,
                limit: Some(MAX_DISPLAY_MESSAGES),
                mark_read,
            }) {
                Ok(resp) => {
                    replace_messages_preserving_selection(
                        &mut self.thread_messages,
                        &mut self.selected_thread_idx,
                        resp.messages,
                    );
                    self.upsert_channel(resp.channel);
                    self.clear_thread_error_note();
                }
                Err(err) => {
                    had_error = true;
                    self.status_note = Some(format!("thread error: {err:#}"));
                }
            }
        }

        if had_error {
            self.consecutive_poll_errors = self.consecutive_poll_errors.saturating_add(1);
        } else {
            self.consecutive_poll_errors = 0;
        }
    }

    pub fn active_channel(&self) -> Option<&ChatChannel> {
        self.channels
            .iter()
            .find(|c| c.channel.id == self.selected_channel_id)
            .map(|c| &c.channel)
    }

    fn active_timeline(&self) -> (&[ChatMessage], Option<usize>) {
        match &self.search_results {
            Some((_, hits)) => (hits, self.search_selected_idx),
            None => (&self.messages, self.selected_message_idx),
        }
    }

    pub fn selected_message(&self) -> Option<&ChatMessage> {
        if self.focus == ChatFocus::Thread {
            return self
                .selected_thread_idx
                .and_then(|i| self.thread_messages.get(i));
        }
        let (msgs, idx) = self.active_timeline();
        idx.and_then(|i| msgs.get(i))
    }

    pub fn handle_paste(&mut self, text: &str) -> bool {
        if !self.open || self.focus != ChatFocus::Composer {
            return false;
        }
        let before_len = self.composer.len();
        for ch in text.chars() {
            let mapped = match ch {
                '\r' | '\n' | '\t' => ' ',
                c if c.is_control() => continue,
                c => c,
            };
            if self.composer.len() + mapped.len_utf8() > CHAT_MESSAGE_MAX_BODY_LEN {
                break;
            }
            self.composer.push(mapped);
        }
        self.composer.len() != before_len
    }

    fn active_mention_span(&self) -> Option<(usize, &str)> {
        let token_start = self
            .composer
            .rfind([' ', '\t', '\n'])
            .map_or(0, |idx| idx + 1);
        let token = &self.composer[token_start..];
        let query = token.strip_prefix('@')?;
        Some((token_start, query))
    }

    pub fn active_mention_query(&self) -> Option<&str> {
        self.active_mention_span().map(|(_, query)| query)
    }

    pub fn mention_suggestions(&self) -> Vec<&ChatMemberProfile> {
        let Some(query) = self.active_mention_query() else {
            return Vec::new();
        };
        let lower = query.to_ascii_lowercase();
        self.members
            .iter()
            .filter(|m| m.handle.to_ascii_lowercase().starts_with(&lower))
            .take(5)
            .collect()
    }

    pub fn complete_first_mention(&mut self) -> bool {
        let Some((at_pos, _)) = self.active_mention_span() else {
            return false;
        };
        let Some(first_handle) = self.mention_suggestions().first().map(|m| m.handle.clone())
        else {
            return false;
        };
        if at_pos + 1 + first_handle.len() + 1 > CHAT_MESSAGE_MAX_BODY_LEN {
            return false;
        }
        self.composer.truncate(at_pos);
        self.composer.push('@');
        self.composer.push_str(&first_handle);
        self.composer.push(' ');
        true
    }

    fn step_focus(&mut self, forward: bool) {
        self.focus = match (self.focus, forward) {
            (ChatFocus::Channels, true) => ChatFocus::Messages,
            (ChatFocus::Messages, true) => {
                if self.thread_root_id.is_some() {
                    ChatFocus::Thread
                } else {
                    ChatFocus::Composer
                }
            }
            (ChatFocus::Thread, true) => ChatFocus::Composer,
            (ChatFocus::Composer, true) => ChatFocus::Channels,
            (ChatFocus::Channels, false) => ChatFocus::Composer,
            (ChatFocus::Messages, false) => ChatFocus::Channels,
            (ChatFocus::Thread, false) => ChatFocus::Messages,
            (ChatFocus::Composer, false) => {
                if self.thread_root_id.is_some() {
                    ChatFocus::Thread
                } else {
                    ChatFocus::Messages
                }
            }
        };
    }

    pub fn handle_key(&mut self, key: KeyEvent, app: &mut dyn ChatBackend) -> ChatKeyOutcome {
        if key.code == KeyCode::F(6) {
            self.close_chat(app);
            return ChatKeyOutcome::CloseChat;
        }

        if self.focus == ChatFocus::Composer {
            return self.handle_composer_key(key, app);
        }

        let no_ctrl_alt = !key
            .modifiers
            .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT);

        match key.code {
            KeyCode::Esc => {
                if self.search_results.is_some() {
                    self.search_results = None;
                    self.search_selected_idx = None;
                } else if self.thread_root_id.is_some() {
                    self.thread_root_id = None;
                    self.thread_messages.clear();
                    self.selected_thread_idx = None;
                    self.clear_thread_error_note();
                    if self.focus == ChatFocus::Thread {
                        self.focus = ChatFocus::Messages;
                    }
                } else {
                    self.close_chat(app);
                    return ChatKeyOutcome::CloseChat;
                }
            }
            KeyCode::Tab => self.step_focus(!key.modifiers.contains(KeyModifiers::SHIFT)),
            KeyCode::BackTab => self.step_focus(false),
            KeyCode::Char('i') if no_ctrl_alt => {
                self.focus = ChatFocus::Composer;
            }
            KeyCode::Char('/') if no_ctrl_alt => {
                self.focus = ChatFocus::Composer;
                if self.composer.is_empty() {
                    self.composer.push('/');
                }
            }
            KeyCode::Char('r') if no_ctrl_alt => {
                self.status_note = None;
                self.refresh_active(app, true);
            }
            KeyCode::Up => self.move_selection(-1, app),
            KeyCode::Char('k') if no_ctrl_alt => self.move_selection(-1, app),
            KeyCode::Down => self.move_selection(1, app),
            KeyCode::Char('j') if no_ctrl_alt => self.move_selection(1, app),
            KeyCode::Enter => {
                if self.focus == ChatFocus::Channels {
                    self.search_results = None;
                    self.search_selected_idx = None;
                    self.status_note = None;
                    self.focus = ChatFocus::Messages;
                    self.refresh_active(app, true);
                } else if self.focus == ChatFocus::Messages {
                    self.open_selected_thread(app);
                }
            }
            KeyCode::Char('t') if no_ctrl_alt && self.focus == ChatFocus::Messages => {
                self.open_selected_thread(app);
            }
            KeyCode::Char('g') if no_ctrl_alt => {
                if let Some(sid) = self
                    .selected_message()
                    .and_then(|m| m.author_session_id.clone())
                    && app.select_session_by_id(&sid)
                {
                    self.close_chat(app);
                    return ChatKeyOutcome::JumpToSession(sid);
                }
                self.status_note = Some("Selected message has no live session".to_string());
            }
            KeyCode::Char(ch) if no_ctrl_alt => {
                if let Some((signal, exclusive_claim)) = match ch {
                    'a' => Some((ChatSignalKind::Ack, false)),
                    'c' => Some((ChatSignalKind::Claim, true)),
                    'w' => Some((ChatSignalKind::Working, false)),
                    'b' => Some((ChatSignalKind::Blocked, false)),
                    'd' => Some((ChatSignalKind::Done, false)),
                    'y' => Some((ChatSignalKind::Approved, false)),
                    _ => None,
                } {
                    self.send_signal_to_selected(app, signal, exclusive_claim);
                }
            }
            _ => {}
        }
        ChatKeyOutcome::Consumed
    }

    fn handle_composer_key(&mut self, key: KeyEvent, app: &mut dyn ChatBackend) -> ChatKeyOutcome {
        match key.code {
            KeyCode::Esc => {
                self.focus = ChatFocus::Messages;
            }
            KeyCode::BackTab => {
                self.step_focus(false);
            }
            KeyCode::Tab if key.modifiers.contains(KeyModifiers::SHIFT) => {
                self.step_focus(false);
            }
            KeyCode::Tab => {
                if !self.complete_first_mention() {
                    self.step_focus(true);
                }
            }
            KeyCode::Backspace => {
                self.composer.pop();
            }
            KeyCode::Enter => {
                let text = self.composer.trim().to_string();
                if !text.is_empty() && self.submit_composer_text(text, app) {
                    self.composer.clear();
                }
            }
            KeyCode::Char(c)
                if !c.is_control()
                    && !key
                        .modifiers
                        .intersects(KeyModifiers::CONTROL | KeyModifiers::ALT)
                    && self.composer.len() + c.len_utf8() <= CHAT_MESSAGE_MAX_BODY_LEN =>
            {
                self.composer.push(c);
            }
            _ => {}
        }
        ChatKeyOutcome::Consumed
    }

    fn move_selection(&mut self, delta: isize, app: &dyn ChatBackend) {
        match self.focus {
            ChatFocus::Channels => {
                if self.channels.is_empty() {
                    return;
                }
                let current = self
                    .channels
                    .iter()
                    .position(|c| c.channel.id == self.selected_channel_id)
                    .unwrap_or(0);
                let next = if delta.is_negative() {
                    current.saturating_sub(1)
                } else {
                    (current + 1).min(self.channels.len().saturating_sub(1))
                };
                if next != current {
                    let target_id = self.channels[next].channel.id.clone();
                    self.switch_channel(target_id);
                    self.refresh_active(app, true);
                }
            }
            ChatFocus::Messages => {
                if let Some((_, ref hits)) = self.search_results {
                    if hits.is_empty() {
                        return;
                    }
                    let current = self.search_selected_idx.unwrap_or(0);
                    let next = if delta.is_negative() {
                        current.saturating_sub(1)
                    } else {
                        (current + 1).min(hits.len() - 1)
                    };
                    self.search_selected_idx = Some(next);
                } else {
                    if self.messages.is_empty() {
                        return;
                    }
                    let current = self
                        .selected_message_idx
                        .unwrap_or_else(|| self.messages.len() - 1);
                    let next = if delta.is_negative() {
                        current.saturating_sub(1)
                    } else {
                        (current + 1).min(self.messages.len() - 1)
                    };
                    self.selected_message_idx = Some(next);
                }
            }
            ChatFocus::Thread => {
                if self.thread_messages.is_empty() {
                    return;
                }
                let current = self
                    .selected_thread_idx
                    .unwrap_or_else(|| self.thread_messages.len() - 1);
                let next = if delta.is_negative() {
                    current.saturating_sub(1)
                } else {
                    (current + 1).min(self.thread_messages.len() - 1)
                };
                self.selected_thread_idx = Some(next);
            }
            ChatFocus::Composer => {}
        }
    }

    fn open_selected_thread(&mut self, app: &dyn ChatBackend) {
        let Some(msg) = self.selected_message().cloned() else {
            return;
        };
        let root_id = msg.thread_root_id.unwrap_or(msg.id);
        if msg.channel_id != self.selected_channel_id {
            self.switch_channel(msg.channel_id);
        } else {
            self.search_results = None;
            self.search_selected_idx = None;
        }
        self.thread_root_id = Some(root_id);
        self.thread_messages.clear();
        self.selected_thread_idx = None;
        self.focus = ChatFocus::Composer;
        self.refresh_active(app, true);
    }

    fn send_signal_to_selected(
        &mut self,
        app: &dyn ChatBackend,
        signal: ChatSignalKind,
        exclusive_claim: bool,
    ) {
        let actor = app.human_chat_actor();
        let actor_id = actor.canonical_actor_id();
        let Some((channel_id, msg_id, already_applied)) = self.selected_message().map(|m| {
            (
                m.channel_id.clone(),
                m.id,
                m.signals
                    .iter()
                    .any(|s| s.actor_id == actor_id && s.kind == signal),
            )
        }) else {
            return;
        };
        match app.chat_signal(ChatSignalRequest {
            channel_id,
            message_id: msg_id,
            actor,
            signal,
            note: None,
            remove: already_applied,
            exclusive_claim,
        }) {
            Ok(resp) => {
                if let Some((_, ref mut hits)) = self.search_results
                    && let Some(hit) = hits.iter_mut().find(|m| m.id == resp.message.id)
                {
                    *hit = resp.message.clone();
                }
                let note = if !resp.applied {
                    resp.existing_claim_holder
                        .map(|h| format!("Already claimed by @{h}"))
                        .or_else(|| Some("Signal unchanged".to_string()))
                } else {
                    None
                };
                self.status_note = None;
                self.refresh_active(app, false);
                if note.is_some()
                    && !self.status_note.as_deref().is_some_and(|n| {
                        n.starts_with("chat error:") || n.starts_with("thread error:")
                    })
                {
                    self.status_note = note;
                }
            }
            Err(err) => {
                self.status_note = Some(format!("signal failed: {err:#}"));
            }
        }
    }

    fn submit_composer_text(&mut self, text: String, app: &dyn ChatBackend) -> bool {
        if let Some(after_slash) = text.strip_prefix('/') {
            let (cmd, rest) = after_slash
                .split_once(char::is_whitespace)
                .unwrap_or((after_slash, ""));
            let rest = rest.trim();

            match cmd {
                "join" => {
                    let name = rest.trim_start_matches('#');
                    if name.is_empty() {
                        self.status_note = Some("Usage: /join #<channel>".to_string());
                        return false;
                    }
                    match app.chat_create_channel(ChatCreateChannelRequest {
                        name: name.to_string(),
                        kind: None,
                        topic: None,
                        creator: app.human_chat_actor(),
                        member_targets: Vec::new(),
                    }) {
                        Ok(ch) => {
                            if let Err(err) =
                                app.chat_join_leave_channel(ChatJoinLeaveChannelRequest {
                                    channel_id: ch.id.clone(),
                                    actor: app.human_chat_actor(),
                                    join: true,
                                })
                            {
                                self.status_note = Some(format!("join failed: {err:#}"));
                                return false;
                            }
                            self.switch_channel(ch.id);
                            self.status_note = None;
                            self.refresh_active(app, true);
                            return true;
                        }
                        Err(err) => {
                            self.status_note = Some(format!("join failed: {err:#}"));
                            return false;
                        }
                    }
                }
                "dm" => {
                    let targets: Vec<String> = rest
                        .split(|c: char| c.is_whitespace() || c == ',')
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if targets.is_empty() {
                        self.status_note = Some("Usage: /dm @<handle>".to_string());
                        return false;
                    }
                    match app.chat_open_dm(ChatOpenDmRequest {
                        requester: app.human_chat_actor(),
                        targets,
                    }) {
                        Ok(ch) => {
                            self.switch_channel(ch.id);
                            self.status_note = None;
                            self.refresh_active(app, true);
                            return true;
                        }
                        Err(err) => {
                            self.status_note = Some(format!("dm failed: {err:#}"));
                            return false;
                        }
                    }
                }
                "search" => {
                    if rest.is_empty() {
                        self.search_results = None;
                        self.search_selected_idx = None;
                        self.status_note = None;
                        return true;
                    }
                    let query = rest.to_string();
                    match app.chat_search(ChatSearchRequest {
                        viewer: app.human_chat_actor(),
                        query: Some(query.clone()),
                        limit: Some(CHAT_DEFAULT_SEARCH_LIMIT),
                        ..Default::default()
                    }) {
                        Ok(results) => {
                            self.search_selected_idx = (!results.is_empty()).then_some(0);
                            self.search_results = Some((query, results));
                            self.status_note = None;
                            return true;
                        }
                        Err(err) => {
                            self.status_note = Some(format!("search failed: {err:#}"));
                            return false;
                        }
                    }
                }
                "clear" | "close-search" => {
                    self.search_results = None;
                    self.search_selected_idx = None;
                    self.status_note = None;
                    return true;
                }
                "wake" => {
                    if rest.is_empty() {
                        self.status_note = Some("Usage: /wake <message>".to_string());
                        return false;
                    }
                    return self.post_message(app, rest.to_string(), Some(true));
                }
                _ => {
                    self.status_note = Some(format!("Unknown command '/{cmd}'"));
                    return false;
                }
            }
        }

        self.post_message(app, text, None)
    }

    fn post_message(&mut self, app: &dyn ChatBackend, body: String, wake: Option<bool>) -> bool {
        match app.chat_send_message(ChatSendMessageRequest {
            channel_id: self.selected_channel_id.clone(),
            thread_root_id: self.thread_root_id,
            also_broadcast_to_channel: false,
            sender: app.human_chat_actor(),
            body,
            mentions: Vec::new(),
            wake,
        }) {
            Ok(resp) => {
                let wake_note = if !resp.woke_session_ids.is_empty() {
                    let list = resp
                        .woke_session_ids
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join(", ");
                    Some(format!("Woke {list}"))
                } else {
                    None
                };
                self.search_results = None;
                self.search_selected_idx = None;
                self.status_note = None;
                self.refresh_active(app, true);
                if wake_note.is_some()
                    && !self.status_note.as_deref().is_some_and(|n| {
                        n.starts_with("chat error:") || n.starts_with("thread error:")
                    })
                {
                    self.status_note = wake_note;
                }
                true
            }
            Err(err) => {
                self.status_note = Some(format!("send failed: {err:#}"));
                false
            }
        }
    }

    pub fn draw_chat(&self, frame: &mut Frame<'_>, area: Rect) {
        frame.render_widget(Clear, area);
        if area.width < 20 || area.height < 6 {
            return;
        }

        let columns = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Length(26), Constraint::Min(30)])
            .split(area);

        self.draw_channel_rail(frame, columns[0]);

        let right = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(5), Constraint::Length(3)])
            .split(columns[1]);

        if self.thread_root_id.is_some() {
            if right[0].width >= 60 {
                let panes = Layout::default()
                    .direction(Direction::Horizontal)
                    .constraints([Constraint::Percentage(58), Constraint::Percentage(42)])
                    .split(right[0]);
                self.draw_timeline(frame, panes[0]);
                self.draw_thread(frame, panes[1]);
            } else if right[0].height >= 10 {
                let panes = Layout::default()
                    .direction(Direction::Vertical)
                    .constraints([Constraint::Percentage(52), Constraint::Percentage(48)])
                    .split(right[0]);
                self.draw_timeline(frame, panes[0]);
                self.draw_thread(frame, panes[1]);
            } else {
                self.draw_thread(frame, right[0]);
            }
        } else {
            self.draw_timeline(frame, right[0]);
        }

        self.draw_composer(frame, right[1]);
    }

    fn draw_channel_rail(&self, frame: &mut Frame<'_>, area: Rect) {
        let inner_width = usize::from(area.width.saturating_sub(2)).max(1);
        let inner_height = usize::from(area.height.saturating_sub(2));
        let mut visual_lines: Vec<Line<'static>> = Vec::new();
        let mut selected_span: Option<(usize, usize)> = None;
        let mut push_wrapped = |line: Line<'static>, is_selected: bool| {
            let start_row = visual_lines.len();
            if line.width() <= inner_width {
                visual_lines.push(line);
            } else {
                visual_lines.extend(wrap_styled_line(line, inner_width));
            }
            if is_selected {
                selected_span = Some((start_row, visual_lines.len()));
            }
        };

        push_wrapped(
            Line::from(Span::styled(
                "CHANNELS & DMs",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )),
            false,
        );

        for entry in &self.channels {
            let ch = &entry.channel;
            let selected = ch.id == self.selected_channel_id;
            let clean_name = sanitize_terminal_text(&ch.name);
            let name_display = if ch.kind == ChannelKind::Direct {
                if clean_name.starts_with('@') {
                    clean_name
                } else {
                    Cow::Owned(format!("@{clean_name}"))
                }
            } else {
                Cow::Owned(format!("#{clean_name}"))
            };
            let badge = if ch.unread_mention_count > 0 {
                format!(" @{}", ch.unread_mention_count)
            } else if ch.unread_count > 0 {
                format!(" ({})", ch.unread_count)
            } else {
                String::new()
            };
            let style = if selected {
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else if ch.unread_count > 0 {
                Style::default()
                    .fg(Color::White)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(Color::Gray)
            };
            push_wrapped(
                Line::from(Span::styled(
                    format!(
                        "{}{name_display}{badge}",
                        if selected { "> " } else { "  " }
                    ),
                    style,
                )),
                selected,
            );
        }

        push_wrapped(Line::from(""), false);
        push_wrapped(
            Line::from(Span::styled(
                "MEMBERS",
                Style::default()
                    .fg(Color::Cyan)
                    .add_modifier(Modifier::BOLD),
            )),
            false,
        );
        for member in &self.members {
            let (dot, dot_color) = match member.presence {
                ChatPresence::Waiting => ("*", Color::Green),
                ChatPresence::Active => ("+", Color::Cyan),
                ChatPresence::IdleReady => ("o", Color::Yellow),
                ChatPresence::Offline => (".", Color::DarkGray),
            };
            let status_word = match member.presence {
                ChatPresence::Waiting => "wait",
                ChatPresence::Active => "busy",
                ChatPresence::IdleReady => "idle",
                ChatPresence::Offline => "off",
            };
            push_wrapped(
                Line::from(vec![
                    Span::styled(format!("  {dot} "), Style::default().fg(dot_color)),
                    Span::raw(format!("@{} ", sanitize_terminal_text(&member.handle))),
                    Span::styled(status_word, Style::default().fg(Color::DarkGray)),
                ]),
                false,
            );
        }

        let raw_scroll = if let Some((sel_start, sel_end)) = selected_span {
            if inner_height == 0 {
                0
            } else if sel_end > inner_height {
                sel_end.saturating_sub(inner_height).min(sel_start)
            } else {
                0
            }
        } else {
            0
        };
        let kept_lines: Vec<Line<'static>> = visual_lines
            .into_iter()
            .skip(raw_scroll)
            .take(inner_height.max(1))
            .collect();

        let border_style = pane_border_style(self.focus == ChatFocus::Channels, Color::Yellow);
        let widget = Paragraph::new(kept_lines).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(border_style)
                .title(" Triage Chat "),
        );
        frame.render_widget(widget, area);
    }

    fn draw_timeline(&self, frame: &mut Frame<'_>, area: Rect) {
        let title = if let Some((ref query, _)) = self.search_results {
            format!(
                " Search: '{}' (/clear to exit) ",
                sanitize_terminal_text(query)
            )
        } else if let Some(ch) = self.active_channel() {
            let sigil = if ch.kind == ChannelKind::Direct {
                ""
            } else {
                "#"
            };
            let clean_name = sanitize_terminal_text(&ch.name);
            match &ch.topic {
                Some(t) if !t.is_empty() => {
                    format!(" {sigil}{clean_name} - {} ", sanitize_terminal_text(t))
                }
                _ => format!(" {sigil}{clean_name} "),
            }
        } else {
            " Timeline ".to_string()
        };

        let (source_msgs, selected_idx) = self.active_timeline();
        draw_message_pane(
            frame,
            area,
            title,
            source_msgs,
            selected_idx,
            self.focus == ChatFocus::Messages,
            "No messages yet. Press 'i' to compose, /dm @agent, or /join #topic.",
        );
    }

    fn draw_thread(&self, frame: &mut Frame<'_>, area: Rect) {
        let Some(root_id) = self.thread_root_id else {
            return;
        };
        draw_message_pane(
            frame,
            area,
            format!(" Thread #{root_id} (Esc close) "),
            &self.thread_messages,
            self.selected_thread_idx,
            self.focus == ChatFocus::Thread,
            "No replies in thread yet.",
        );
    }

    fn draw_composer(&self, frame: &mut Frame<'_>, area: Rect) {
        let mode_hint = if let Some(note) = &self.status_note {
            let clean_note = sanitize_terminal_text(note);
            if self.focus == ChatFocus::Composer {
                let suggestions = self.mention_suggestions();
                if !suggestions.is_empty() {
                    let names = suggestions
                        .iter()
                        .map(|m| format!("@{}", sanitize_terminal_text(&m.handle)))
                        .collect::<Vec<_>>()
                        .join(" ");
                    format!(" {clean_note} | Tab: {names} ")
                } else {
                    format!(" {clean_note} | Enter send | Esc nav ")
                }
            } else {
                format!(" {clean_note} ")
            }
        } else if self.focus == ChatFocus::Composer {
            let suggestions = self.mention_suggestions();
            if !suggestions.is_empty() {
                let names = suggestions
                    .iter()
                    .map(|m| format!("@{}", sanitize_terminal_text(&m.handle)))
                    .collect::<Vec<_>>()
                    .join(" ");
                format!(" Tab: {names} | Enter send | Esc nav ")
            } else if let Some(root) = self.thread_root_id {
                format!(" Replying thread #{root} (Enter send, Esc nav) ")
            } else {
                " Enter send | /join /dm /search /wake | Esc nav ".to_string()
            }
        } else {
            " i compose | Enter thread | a ack c claim w work b block d done y ok g session | Tab focus ".to_string()
        };

        let border_style = pane_border_style(self.focus == ChatFocus::Composer, Color::Green);
        let clean_composer = sanitize_terminal_text(&self.composer);
        let prompt = if self.focus == ChatFocus::Composer {
            format!("> {clean_composer}_")
        } else {
            format!("  {clean_composer}")
        };
        let inner_width = usize::from(area.width.saturating_sub(2));
        let prompt_width = UnicodeWidthStr::width(prompt.as_str());
        let h_scroll = if self.focus == ChatFocus::Composer && inner_width > 0 {
            u16::try_from(prompt_width.saturating_sub(inner_width)).unwrap_or(u16::MAX)
        } else {
            0
        };
        let widget = Paragraph::new(prompt).scroll((0, h_scroll)).block(
            Block::default()
                .borders(Borders::ALL)
                .border_style(border_style)
                .title(mode_hint),
        );
        frame.render_widget(widget, area);
    }
}

pub(crate) fn sanitize_terminal_text(raw: &str) -> Cow<'_, str> {
    if !raw.chars().any(|ch| ch == '\t' || ch.is_control()) {
        return Cow::Borrowed(raw);
    }
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch == '\t' {
            out.push(' ');
        } else if !ch.is_control() {
            out.push(ch);
        }
    }
    Cow::Owned(out)
}

fn replace_messages_preserving_selection(
    target: &mut Vec<ChatMessage>,
    selected_idx: &mut Option<usize>,
    next: Vec<ChatMessage>,
) {
    let prev_selected_id = selected_idx.and_then(|i| target.get(i)).map(|m| m.id);
    *target = next;
    *selected_idx = prev_selected_id
        .and_then(|id| target.iter().position(|m| m.id == id))
        .or_else(|| target.len().checked_sub(1));
}

fn pane_border_style(focused: bool, active_color: Color) -> Style {
    if focused {
        Style::default().fg(active_color)
    } else {
        Style::default().fg(Color::DarkGray)
    }
}

/// Word-wrap `line` into pre-wrapped visual rows bounded to `max_width` display columns so
/// measured row heights and selected-message scroll bounds match rendered output identically.
fn wrap_styled_line(line: Line<'static>, max_width: usize) -> Vec<Line<'static>> {
    if max_width == 0 || line.width() <= max_width {
        return vec![line];
    }

    let mut tokens: Vec<(String, Style)> = Vec::new();
    for span in line.spans {
        let style = span.style;
        let text = span.content.into_owned();
        if text.is_empty() {
            continue;
        }
        let mut iter = text.char_indices().peekable();
        while let Some(&(start, first)) = iter.peek() {
            let is_ws = first.is_whitespace();
            let mut end = text.len();
            while let Some(&(idx, ch)) = iter.peek() {
                if ch.is_whitespace() != is_ws {
                    end = idx;
                    break;
                }
                iter.next();
            }
            tokens.push((text[start..end].to_string(), style));
        }
    }
    if tokens.is_empty() {
        return vec![Line::default()];
    }

    let mut rows: Vec<Line<'static>> = Vec::new();
    let mut cur_spans: Vec<Span<'static>> = Vec::new();
    let mut cur_w = 0usize;

    let flush = |rows: &mut Vec<Line<'static>>, spans: &mut Vec<Span<'static>>, w: &mut usize| {
        if !spans.is_empty() {
            rows.push(Line::from(std::mem::take(spans)));
            *w = 0;
        }
    };

    for (tok, style) in tokens {
        let tok_w = Span::raw(tok.as_str()).width();
        if cur_w + tok_w <= max_width {
            cur_spans.push(Span::styled(tok, style));
            cur_w += tok_w;
            continue;
        }
        if tok_w <= max_width {
            flush(&mut rows, &mut cur_spans, &mut cur_w);
            cur_spans.push(Span::styled(tok, style));
            cur_w = tok_w;
            continue;
        }
        let mut chunk_start = 0usize;
        for (idx, ch) in tok.char_indices() {
            let ch_w = unicode_width::UnicodeWidthChar::width(ch).unwrap_or(0);
            if cur_w > 0 && cur_w + ch_w > max_width {
                if idx > chunk_start {
                    cur_spans.push(Span::styled(tok[chunk_start..idx].to_string(), style));
                }
                flush(&mut rows, &mut cur_spans, &mut cur_w);
                chunk_start = idx;
            }
            cur_w += ch_w;
        }
        if chunk_start < tok.len() {
            cur_spans.push(Span::styled(tok[chunk_start..].to_string(), style));
        }
    }
    flush(&mut rows, &mut cur_spans, &mut cur_w);
    if rows.is_empty() {
        rows.push(Line::default());
    }
    rows
}

fn draw_message_pane(
    frame: &mut Frame<'_>,
    area: Rect,
    title: String,
    msgs: &[ChatMessage],
    selected_idx: Option<usize>,
    focused: bool,
    empty_hint: &str,
) {
    let mut visual_lines: Vec<Line<'static>> = Vec::new();
    let inner_width = usize::from(area.width.saturating_sub(2)).max(1);
    let inner_height = usize::from(area.height.saturating_sub(2));
    let mut selected_span: Option<(usize, usize)> = None;

    if msgs.is_empty() {
        visual_lines.extend(wrap_styled_line(
            Line::from(Span::styled(
                empty_hint.to_string(),
                Style::default().fg(Color::DarkGray),
            )),
            inner_width,
        ));
    } else {
        for (idx, msg) in msgs.iter().enumerate() {
            let is_sel = selected_idx == Some(idx);
            let msg_lines = render_chat_message_lines(msg, is_sel);
            let start_row = visual_lines.len();
            for line in msg_lines {
                if line.width() <= inner_width {
                    visual_lines.push(line);
                } else {
                    visual_lines.extend(wrap_styled_line(line, inner_width));
                }
            }
            if is_sel {
                selected_span = Some((start_row, visual_lines.len()));
            }
        }
    }

    let visual_rows_total = visual_lines.len();
    let raw_scroll = if let Some((sel_start, sel_end)) = selected_span {
        if inner_height == 0 {
            0
        } else if sel_end > inner_height {
            sel_end.saturating_sub(inner_height).min(sel_start)
        } else {
            0
        }
    } else {
        visual_rows_total.saturating_sub(inner_height)
    };

    // Window pre-wrapped 1-row visual lines to the viewport so scroll offsets and
    // Ratatui rendering agree even across huge message bodies or wrapped words.
    let kept_lines: Vec<Line<'static>> = visual_lines
        .into_iter()
        .skip(raw_scroll)
        .take(inner_height.max(1))
        .collect();

    let border_style = pane_border_style(focused, Color::Yellow);
    let widget = Paragraph::new(kept_lines).block(
        Block::default()
            .borders(Borders::ALL)
            .border_style(border_style)
            .title(title),
    );
    frame.render_widget(widget, area);
}

fn render_chat_message_lines(msg: &ChatMessage, selected: bool) -> Vec<Line<'static>> {
    let marker = if selected { "> " } else { "  " };
    let author_color = match msg.author_kind {
        triage_core::chat::ChatAuthorKind::Human => Color::Green,
        triage_core::chat::ChatAuthorKind::Agent => Color::Cyan,
        triage_core::chat::ChatAuthorKind::Shell => Color::Blue,
        triage_core::chat::ChatAuthorKind::System => Color::Magenta,
    };
    let mut header = vec![
        Span::styled(
            marker,
            if selected {
                Style::default()
                    .fg(Color::Yellow)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            },
        ),
        Span::styled(
            format!("@{}", sanitize_terminal_text(&msg.author_handle)),
            Style::default()
                .fg(author_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  #{}", msg.id),
            Style::default().fg(Color::DarkGray),
        ),
    ];
    if msg.reply_count > 0 {
        header.push(Span::styled(
            format!("  [{} replies]", msg.reply_count),
            Style::default().fg(Color::Yellow),
        ));
    }
    if msg.also_broadcast_to_channel && msg.thread_root_id.is_some() {
        header.push(Span::styled(
            "  [to channel]",
            Style::default().fg(Color::Magenta),
        ));
    }

    let mut out = vec![Line::from(header)];
    for body_line in msg.body.lines() {
        out.push(Line::from(format!(
            "    {}",
            sanitize_terminal_text(body_line)
        )));
    }
    if !msg.signals.is_empty() {
        let badges: Vec<Span<'static>> = msg
            .signals
            .iter()
            .map(|s| {
                let kind = sanitize_terminal_text(s.kind.as_str());
                let actor = sanitize_terminal_text(&s.actor_handle);
                let badge = match s.note.as_deref() {
                    Some(n) if !n.is_empty() => {
                        format!("[{kind} @{actor}: {}] ", sanitize_terminal_text(n))
                    }
                    _ => format!("[{kind} @{actor}] "),
                };
                Span::styled(badge, Style::default().fg(Color::Yellow))
            })
            .collect();
        let mut sig_line = vec![Span::raw("    ")];
        sig_line.extend(badges);
        out.push(Line::from(sig_line));
    }
    out.push(Line::from(""));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::bail;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use triage::ChatPollSnapshot;
    use triage_core::chat::{
        ChatActorSpec, ChatAuthorKind, ChatChannel, ChatMention, ChatReadMessagesResponse,
        ChatSendMessageResponse, ChatSignal, ChatSignalResponse,
    };

    struct MockChatBackend {
        channels: RefCell<Vec<ChatChannel>>,
        members: RefCell<Vec<ChatMemberProfile>>,
        messages: RefCell<Vec<ChatMessage>>,
        sent_requests: RefCell<Vec<ChatSendMessageRequest>>,
        read_requests: RefCell<Vec<ChatReadMessagesRequest>>,
        signal_requests: RefCell<Vec<ChatSignalRequest>>,
        list_channels_error: RefCell<Option<&'static str>>,
        read_error: RefCell<Option<&'static str>>,
        thread_read_error: RefCell<Option<&'static str>>,
        send_error: RefCell<Option<&'static str>>,
        create_error: RefCell<Option<&'static str>>,
        join_error: RefCell<Option<&'static str>>,
        claim_conflict_holder: RefCell<Option<String>>,
        selected_session: RefCell<Option<SessionId>>,
        valid_session: Option<SessionId>,
        has_poller: bool,
        poller_stopped: bool,
        polled_snapshots: RefCell<VecDeque<ChatPollSnapshot>>,
        poll_targets: RefCell<Vec<(bool, ChannelId, Option<u64>)>>,
    }

    impl MockChatBackend {
        fn new(state: &ChatUiState) -> Self {
            Self {
                channels: RefCell::new(state.channels.iter().map(|c| c.channel.clone()).collect()),
                members: RefCell::new(state.members.clone()),
                messages: RefCell::new(state.messages.clone()),
                sent_requests: RefCell::new(Vec::new()),
                read_requests: RefCell::new(Vec::new()),
                signal_requests: RefCell::new(Vec::new()),
                list_channels_error: RefCell::new(None),
                read_error: RefCell::new(None),
                thread_read_error: RefCell::new(None),
                send_error: RefCell::new(None),
                create_error: RefCell::new(None),
                join_error: RefCell::new(None),
                claim_conflict_holder: RefCell::new(None),
                selected_session: RefCell::new(None),
                valid_session: Some(SessionId::new("s1").unwrap()),
                has_poller: false,
                poller_stopped: false,
                polled_snapshots: RefCell::new(VecDeque::new()),
                poll_targets: RefCell::new(Vec::new()),
            }
        }
    }

    impl ChatBackend for MockChatBackend {
        fn human_chat_actor(&self) -> ChatActorSpec {
            ChatActorSpec::for_human(None)
        }

        fn select_session_by_id(&mut self, session_id: &SessionId) -> bool {
            if self.valid_session.as_ref() == Some(session_id) {
                *self.selected_session.borrow_mut() = Some(session_id.clone());
                true
            } else {
                false
            }
        }

        fn chat_list_channels(&self) -> anyhow::Result<Vec<ChatChannel>> {
            if let Some(msg) = *self.list_channels_error.borrow() {
                bail!(msg);
            }
            Ok(self.channels.borrow().clone())
        }

        fn chat_list_members(&self) -> anyhow::Result<Vec<ChatMemberProfile>> {
            Ok(self.members.borrow().clone())
        }

        fn chat_read_messages(
            &self,
            request: ChatReadMessagesRequest,
        ) -> anyhow::Result<ChatReadMessagesResponse> {
            self.read_requests.borrow_mut().push(request.clone());
            if request.thread_root_id.is_none()
                && let Some(msg) = *self.read_error.borrow()
            {
                bail!(msg);
            }
            if request.thread_root_id.is_some()
                && let Some(msg) = *self.thread_read_error.borrow()
            {
                bail!(msg);
            }
            let msgs: Vec<ChatMessage> = self
                .messages
                .borrow()
                .iter()
                .filter(|m| m.channel_id == request.channel_id)
                .filter(|m| {
                    request
                        .thread_root_id
                        .is_none_or(|root| m.id == root || m.thread_root_id == Some(root))
                })
                .cloned()
                .collect();
            let channel = self
                .channels
                .borrow()
                .iter()
                .find(|c| c.id == request.channel_id)
                .cloned()
                .unwrap_or_else(|| ChatChannel {
                    id: request.channel_id,
                    name: "general".to_string(),
                    kind: ChannelKind::Public,
                    topic: None,
                    repo_root: None,
                    member_ids: vec!["human".to_string()],
                    last_message_id: 0,
                    last_activity_ms: 0,
                    unread_count: 0,
                    unread_mention_count: 0,
                    archived: false,
                });
            Ok(ChatReadMessagesResponse {
                channel,
                messages: msgs,
                last_read_id: 1,
                has_more: false,
            })
        }

        fn chat_send_message(
            &self,
            request: ChatSendMessageRequest,
        ) -> anyhow::Result<ChatSendMessageResponse> {
            if let Some(msg) = *self.send_error.borrow() {
                bail!(msg);
            }
            self.sent_requests.borrow_mut().push(request.clone());
            let id = self.messages.borrow().len() as u64 + 1;
            let msg = ChatMessage {
                id,
                channel_id: request.channel_id,
                thread_root_id: request.thread_root_id,
                also_broadcast_to_channel: request.also_broadcast_to_channel,
                author_id: "human".to_string(),
                author_handle: "human".to_string(),
                author_kind: ChatAuthorKind::Human,
                author_session_id: None,
                body: request.body,
                mentions: Vec::new(),
                signals: Vec::new(),
                reply_count: 0,
                latest_reply_at_ms: None,
                created_at_ms: 200,
            };
            self.messages.borrow_mut().push(msg.clone());
            Ok(ChatSendMessageResponse {
                message: msg,
                woke_session_ids: if request.wake.unwrap_or(false) {
                    vec![SessionId::new("s1").unwrap()]
                } else {
                    Vec::new()
                },
            })
        }

        fn chat_signal(&self, request: ChatSignalRequest) -> anyhow::Result<ChatSignalResponse> {
            self.signal_requests.borrow_mut().push(request);
            let msg = self.messages.borrow()[0].clone();
            if let Some(holder) = self.claim_conflict_holder.borrow().clone() {
                return Ok(ChatSignalResponse {
                    applied: false,
                    message: msg,
                    existing_claim_holder: Some(holder),
                });
            }
            Ok(ChatSignalResponse {
                applied: true,
                message: msg,
                existing_claim_holder: None,
            })
        }

        fn chat_create_channel(
            &self,
            request: ChatCreateChannelRequest,
        ) -> anyhow::Result<ChatChannel> {
            if let Some(msg) = *self.create_error.borrow() {
                bail!(msg);
            }
            let id = ChannelId::new(triage_core::chat::normalize_channel_slug(&request.name)?)?;
            let ch = ChatChannel {
                id: id.clone(),
                name: id.as_str().to_string(),
                kind: ChannelKind::Public,
                topic: request.topic,
                repo_root: None,
                member_ids: vec!["human".to_string()],
                last_message_id: 0,
                last_activity_ms: 100,
                unread_count: 0,
                unread_mention_count: 0,
                archived: false,
            };
            self.channels.borrow_mut().push(ch.clone());
            Ok(ch)
        }

        fn chat_open_dm(&self, request: ChatOpenDmRequest) -> anyhow::Result<ChatChannel> {
            let mut p = vec!["human".to_string()];
            p.extend(request.targets);
            let id = triage_core::chat::direct_channel_id(&p)?;
            let ch = ChatChannel {
                id,
                name: "@backend, @human".to_string(),
                kind: ChannelKind::Direct,
                topic: None,
                repo_root: None,
                member_ids: p,
                last_message_id: 0,
                last_activity_ms: 100,
                unread_count: 0,
                unread_mention_count: 0,
                archived: false,
            };
            self.channels.borrow_mut().push(ch.clone());
            Ok(ch)
        }

        fn chat_join_leave_channel(
            &self,
            request: ChatJoinLeaveChannelRequest,
        ) -> anyhow::Result<ChatChannel> {
            if let Some(msg) = *self.join_error.borrow() {
                bail!(msg);
            }
            Ok(self
                .channels
                .borrow()
                .iter()
                .find(|c| c.id == request.channel_id)
                .cloned()
                .unwrap())
        }

        fn chat_search(&self, request: ChatSearchRequest) -> anyhow::Result<Vec<ChatMessage>> {
            let needle = request.query.unwrap_or_default().to_ascii_lowercase();
            Ok(self
                .messages
                .borrow()
                .iter()
                .filter(|m| m.body.to_ascii_lowercase().contains(&needle))
                .cloned()
                .collect())
        }

        fn has_background_chat_poller(&self) -> bool {
            self.has_poller
        }

        fn background_chat_poller_stopped(&self) -> bool {
            self.poller_stopped
        }

        fn sync_chat_poll_target(
            &self,
            open: bool,
            channel_id: &ChannelId,
            thread_root_id: Option<u64>,
        ) {
            self.poll_targets
                .borrow_mut()
                .push((open, channel_id.clone(), thread_root_id));
        }

        fn drain_chat_poll(&self) -> Option<ChatPollSnapshot> {
            self.polled_snapshots.borrow_mut().pop_front()
        }
    }

    fn sample_state() -> ChatUiState {
        let mut state = ChatUiState::new();
        state.open = true;
        state.channels = vec![
            ChatChannelSummary {
                channel: ChatChannel {
                    id: ChannelId::default(),
                    name: "general".to_string(),
                    kind: ChannelKind::Public,
                    topic: Some("Coordination".to_string()),
                    repo_root: None,
                    member_ids: vec!["human".to_string(), "session:s1".to_string()],
                    last_message_id: 2,
                    last_activity_ms: 100,
                    unread_count: 2,
                    unread_mention_count: 1,
                    archived: false,
                },
            },
            ChatChannelSummary {
                channel: ChatChannel {
                    id: ChannelId::new("dm-human-session-s1").unwrap(),
                    name: "@backend, @human".to_string(),
                    kind: ChannelKind::Direct,
                    topic: None,
                    repo_root: None,
                    member_ids: vec!["human".to_string(), "session:s1".to_string()],
                    last_message_id: 1,
                    last_activity_ms: 90,
                    unread_count: 3,
                    unread_mention_count: 0,
                    archived: false,
                },
            },
        ];
        state.members = vec![ChatMemberProfile {
            actor_id: "session:s1".to_string(),
            kind: ChatAuthorKind::Agent,
            session_id: Some(SessionId::new("s1").unwrap()),
            agent_kind: None,
            handle: "backend".to_string(),
            role: Some("Rust".to_string()),
            presence: ChatPresence::IdleReady,
            joined_channels: vec![ChannelId::default()],
            updated_at_ms: 100,
        }];
        state.messages = vec![ChatMessage {
            id: 1,
            channel_id: ChannelId::default(),
            thread_root_id: None,
            also_broadcast_to_channel: false,
            author_id: "session:s1".to_string(),
            author_handle: "backend".to_string(),
            author_kind: ChatAuthorKind::Agent,
            author_session_id: Some(SessionId::new("s1").unwrap()),
            body: "@human PR ready for review".to_string(),
            mentions: vec![ChatMention {
                token: "human".to_string(),
                actor_id: Some("human".to_string()),
            }],
            signals: vec![ChatSignal {
                kind: ChatSignalKind::Claim,
                actor_id: "session:s1".to_string(),
                actor_handle: "backend".to_string(),
                note: None,
                updated_at_ms: 101,
            }],
            reply_count: 1,
            latest_reply_at_ms: Some(102),
            created_at_ms: 100,
        }];
        state.selected_message_idx = Some(0);
        state
    }

    #[test]
    fn renders_channels_timeline_thread_and_completes_mentions() {
        let mut state = sample_state();
        state.thread_root_id = Some(1);
        state.thread_messages = vec![ChatMessage {
            id: 2,
            channel_id: ChannelId::default(),
            thread_root_id: Some(1),
            also_broadcast_to_channel: true,
            author_id: "human".to_string(),
            author_handle: "human".to_string(),
            author_kind: ChatAuthorKind::Human,
            author_session_id: None,
            body: "Thread reply distinct text".to_string(),
            mentions: Vec::new(),
            signals: Vec::new(),
            reply_count: 0,
            latest_reply_at_ms: None,
            created_at_ms: 102,
        }];
        state.focus = ChatFocus::Composer;
        state.composer = "hello @ba".to_string();

        assert!(state.complete_first_mention());
        assert_eq!(state.composer, "hello @backend ");

        // Edge case: multiple @ inside trailing token still replaces from the token's @ offset.
        state.composer = "ping @foo@ba".to_string();
        assert_eq!(state.active_mention_query(), Some("foo@ba"));
        state.composer = "ping @ba".to_string();
        assert_eq!(state.active_mention_query(), Some("ba"));

        let mut bare_dm = state.channels[1].channel.clone();
        bare_dm.id = ChannelId::new("dm-alice-bob").unwrap();
        bare_dm.name = "alice, bob".to_string();
        state.channels.push(ChatChannelSummary { channel: bare_dm });

        let backend = TestBackend::new(110, 28);
        let mut terminal = Terminal::new(backend).unwrap();
        terminal.draw(|f| state.draw_chat(f, f.area())).unwrap();
        let buffer = terminal.backend().buffer().clone();
        let flat: String = buffer
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<Vec<_>>()
            .join("");
        assert!(flat.contains("CHANNELS & DMs"));
        assert!(flat.contains("#general"));
        assert!(flat.contains("@backend, @human"));
        assert!(flat.contains("@alice, bob"));
        assert!(!flat.contains("@@backend"));
        assert!(flat.contains("PR ready for review"));
        assert!(flat.contains("Thread #1"));
        assert!(flat.contains("Thread reply distinct text"));
        assert!(flat.contains("[to channel]"));
        assert!(flat.contains("[claim @backend]"));
        assert!(flat.contains("[1 replies]"));

        // Narrow viewport still renders open thread instead of hiding it.
        let narrow = TestBackend::new(72, 24);
        let mut narrow_term = Terminal::new(narrow).unwrap();
        narrow_term.draw(|f| state.draw_chat(f, f.area())).unwrap();
        let narrow_flat: String = narrow_term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<Vec<_>>()
            .join("");
        assert!(narrow_flat.contains("Thread #1"));
        assert!(narrow_flat.contains("Thread reply distinct text"));
    }

    #[test]
    fn unread_totals_aggregate_channels() {
        let state = sample_state();
        assert_eq!(state.unread_totals(), (5, 1));
    }

    #[test]
    fn status_note_survives_refresh_and_renders_when_composer_focused() {
        let mut state = sample_state();
        let mut backend = MockChatBackend::new(&state);
        *backend.claim_conflict_holder.borrow_mut() = Some("backend".to_string());

        state.focus = ChatFocus::Messages;
        state.handle_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
            &mut backend,
        );
        assert_eq!(
            state.status_note.as_deref(),
            Some("Already claimed by @backend")
        );

        // Sending a wake command keeps Woke notice even after refresh_active, and renders while focused in Composer.
        state.focus = ChatFocus::Composer;
        for ch in "/wake check this".chars() {
            state.handle_key(
                KeyEvent::new(KeyCode::Char(ch), KeyModifiers::NONE),
                &mut backend,
            );
        }
        state.handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut backend,
        );
        assert_eq!(state.status_note.as_deref(), Some("Woke s1"));
        assert_eq!(backend.sent_requests.borrow().len(), 1);
        assert_eq!(backend.sent_requests.borrow()[0].wake, Some(true));

        let tb = TestBackend::new(100, 24);
        let mut term = Terminal::new(tb).unwrap();
        term.draw(|f| state.draw_chat(f, f.area())).unwrap();
        let rendered: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect::<Vec<_>>()
            .join("");
        assert!(rendered.contains("Woke s1"));
    }

    #[test]
    fn interactive_keys_commands_modifiers_and_error_paths() {
        let mut state = sample_state();
        let mut backend = MockChatBackend::new(&state);

        // Control shortcuts must not trigger signal or navigation handlers.
        state.focus = ChatFocus::Messages;
        state.handle_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &mut backend,
        );
        state.handle_key(
            KeyEvent::new(KeyCode::Char('t'), KeyModifiers::NONE),
            &mut backend,
        );
        assert_eq!(state.thread_root_id, Some(1));
        assert_eq!(state.focus, ChatFocus::Composer);

        // BackTab works inside Composer to navigate back to Thread.
        state.handle_key(
            KeyEvent::new(KeyCode::BackTab, KeyModifiers::SHIFT),
            &mut backend,
        );
        assert_eq!(state.focus, ChatFocus::Thread);

        // Esc closes thread, then second Esc closes chat.
        assert_eq!(
            state.handle_key(
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                &mut backend
            ),
            ChatKeyOutcome::Consumed
        );
        assert_eq!(state.thread_root_id, None);
        assert_eq!(state.focus, ChatFocus::Messages);

        // Bare slash commands & unknown commands set status_note without posting chat messages,
        // and control characters are ignored by handle_composer_key.
        state.handle_key(
            KeyEvent::new(KeyCode::Char('i'), KeyModifiers::NONE),
            &mut backend,
        );
        for ctrl in ['\x1b', '\r', '\n', '\t', '\u{009b}'] {
            state.handle_key(
                KeyEvent::new(KeyCode::Char(ctrl), KeyModifiers::NONE),
                &mut backend,
            );
        }
        assert!(state.composer.is_empty());
        for (cmd, expected) in [
            ("/join", "Usage: /join"),
            ("/dm", "Usage: /dm"),
            ("/wake", "Usage: /wake"),
            ("/bogus", "Unknown command '/bogus'"),
        ] {
            state.status_note = None;
            state.composer = cmd.to_string();
            state.handle_key(
                KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
                &mut backend,
            );
            assert!(
                state
                    .status_note
                    .as_deref()
                    .is_some_and(|n| n.starts_with(expected)),
                "expected {expected} for {cmd}, got {:?}",
                state.status_note
            );
        }
        assert!(backend.sent_requests.borrow().is_empty());

        // Switching channel when read fails clears stale messages and surfaces error.
        *backend.read_error.borrow_mut() = Some("read timeout");
        state.focus = ChatFocus::Channels;
        state.handle_key(
            KeyEvent::new(KeyCode::Down, KeyModifiers::NONE),
            &mut backend,
        );
        assert!(state.messages.is_empty());
        assert!(
            state
                .status_note
                .as_deref()
                .is_some_and(|s| s.contains("read timeout"))
        );

        // 'g' jumps to author session when live.
        *backend.read_error.borrow_mut() = None;
        state.focus = ChatFocus::Channels;
        state.handle_key(KeyEvent::new(KeyCode::Up, KeyModifiers::NONE), &mut backend);
        state.focus = ChatFocus::Messages;
        let outcome = state.handle_key(
            KeyEvent::new(KeyCode::Char('g'), KeyModifiers::NONE),
            &mut backend,
        );
        assert_eq!(
            outcome,
            ChatKeyOutcome::JumpToSession(SessionId::new("s1").unwrap())
        );
        assert!(!state.open);
    }

    #[test]
    fn poll_returns_false_when_state_unchanged_and_scroll_clamps_huge_body() {
        let mut state = sample_state();
        state.open = false;
        let backend = MockChatBackend::new(&state);
        // Closed poll returns true once if channels changed, then false when unchanged.
        state.channels.clear();
        assert!(state.maybe_poll(&backend));
        state.last_poll = None;
        assert!(!state.maybe_poll(&backend));

        // Large newline-heavy body (> u16::MAX) does not panic or blank Ratatui scroll_y,
        // and renders both top-selected head and bottom-pinned tail accurately.
        let mut big = sample_state();
        big.messages[0].body = "sentinel_head_marker".to_string();
        let mut huge_msg = big.messages[0].clone();
        huge_msg.id = 2;
        huge_msg.body = format!("{}sentinel_tail_marker", "x\n".repeat(66_000));
        big.messages.push(huge_msg);
        big.selected_message_idx = Some(0);
        let tb = TestBackend::new(80, 24);
        let mut term = Terminal::new(tb).unwrap();
        term.draw(|f| big.draw_chat(f, f.area())).unwrap();
        let head_text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(head_text.contains("sentinel_head_marker"));

        big.selected_message_idx = None;
        term.draw(|f| big.draw_chat(f, f.area())).unwrap();
        let tail_text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(tail_text.contains("sentinel_tail_marker"));
    }

    #[test]
    fn background_poller_error_isolation_ctrl_c_esc_draft_and_search_edge_cases() {
        // Background poller preserves thread errors when main snapshot.error is None, ignores
        // mismatched thread_root_id, falls back on missing channels, and returns false when unchanged.
        let mut state = sample_state();
        state.thread_root_id = Some(1);
        state.focus = ChatFocus::Composer;
        state.composer = "draft reply".to_string();
        let mut backend = MockChatBackend::new(&state);
        backend.has_poller = true;

        // Main-channel error must not be overwritten by thread_error and keeps thread intact.
        backend
            .polled_snapshots
            .borrow_mut()
            .push_back(ChatPollSnapshot {
                generation: 1,
                channel_id: ChannelId::default(),
                thread_root_id: Some(1),
                channels: None,
                members: None,
                messages: None,
                thread_messages: None,
                error: Some("chat error: offline".to_string()),
                thread_error: Some("thread error: ignored".to_string()),
            });
        assert!(state.maybe_poll(&backend));
        assert_eq!(state.thread_root_id, Some(1));
        assert_eq!(state.focus, ChatFocus::Composer);
        assert_eq!(state.status_note.as_deref(), Some("chat error: offline"));

        // Thread error with healthy main snapshot preserves thread_root_id and Composer focus.
        backend
            .polled_snapshots
            .borrow_mut()
            .push_back(ChatPollSnapshot {
                generation: 2,
                channel_id: ChannelId::default(),
                thread_root_id: Some(1),
                channels: Some(state.channels.iter().map(|c| c.channel.clone()).collect()),
                members: Some(state.members.clone()),
                messages: Some(state.messages.clone()),
                thread_messages: None,
                error: None,
                thread_error: Some("thread error: root vanished".to_string()),
            });
        assert!(state.maybe_poll(&backend));
        assert_eq!(state.thread_root_id, Some(1));
        assert_eq!(state.focus, ChatFocus::Composer);
        assert_eq!(
            state.status_note.as_deref(),
            Some("thread error: root vanished")
        );

        // Mismatched thread_root_id is ignored cleanly without clearing thread error.
        let mut stale_thread_msg = state.messages[0].clone();
        stale_thread_msg.id = 99;
        backend
            .polled_snapshots
            .borrow_mut()
            .push_back(ChatPollSnapshot {
                generation: 3,
                channel_id: ChannelId::default(),
                thread_root_id: Some(999),
                channels: Some(state.channels.iter().map(|c| c.channel.clone()).collect()),
                members: Some(state.members.clone()),
                messages: Some(state.messages.clone()),
                thread_messages: Some(vec![stale_thread_msg]),
                error: None,
                thread_error: None,
            });
        state.last_poll = None;
        assert!(!state.maybe_poll(&backend));
        assert!(state.thread_messages.is_empty());
        assert_eq!(
            state.status_note.as_deref(),
            Some("thread error: root vanished")
        );

        // Matching healthy poll clears active thread error, and identical follow-up returns false.
        backend
            .polled_snapshots
            .borrow_mut()
            .push_back(ChatPollSnapshot {
                generation: 4,
                channel_id: ChannelId::default(),
                thread_root_id: Some(1),
                channels: Some(state.channels.iter().map(|c| c.channel.clone()).collect()),
                members: Some(state.members.clone()),
                messages: Some(state.messages.clone()),
                thread_messages: Some(state.messages.clone()),
                error: None,
                thread_error: None,
            });
        state.last_poll = None;
        assert!(state.maybe_poll(&backend));
        assert_eq!(state.status_note, None);
        assert_eq!(state.thread_messages.len(), 1);

        backend
            .polled_snapshots
            .borrow_mut()
            .push_back(ChatPollSnapshot {
                generation: 5,
                channel_id: ChannelId::default(),
                thread_root_id: Some(1),
                channels: Some(state.channels.iter().map(|c| c.channel.clone()).collect()),
                members: Some(state.members.clone()),
                messages: Some(state.messages.clone()),
                thread_messages: Some(state.messages.clone()),
                error: None,
                thread_error: None,
            });
        state.last_poll = None;
        assert!(!state.maybe_poll(&backend));

        // Background poll success preserves active action failures ("send failed:").
        state.status_note = Some("send failed: timeout".to_string());
        backend
            .polled_snapshots
            .borrow_mut()
            .push_back(ChatPollSnapshot {
                generation: 6,
                channel_id: ChannelId::default(),
                thread_root_id: Some(1),
                channels: Some(state.channels.iter().map(|c| c.channel.clone()).collect()),
                members: Some(state.members.clone()),
                messages: Some(state.messages.clone()),
                thread_messages: Some(state.messages.clone()),
                error: None,
                thread_error: None,
            });
        state.last_poll = None;
        assert!(!state.maybe_poll(&backend));
        assert_eq!(state.status_note.as_deref(), Some("send failed: timeout"));

        // Closing thread with Esc clears any stranded thread error, and channel disappearance falls back.
        state.status_note = Some("thread error: closing soon".to_string());
        state.focus = ChatFocus::Messages;
        state.handle_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut backend,
        );
        assert_eq!(state.thread_root_id, None);
        assert_eq!(state.status_note, None);

        let fallback_only = vec![state.channels[1].channel.clone()];
        backend
            .polled_snapshots
            .borrow_mut()
            .push_back(ChatPollSnapshot {
                generation: 7,
                channel_id: ChannelId::default(),
                thread_root_id: None,
                channels: Some(fallback_only),
                members: None,
                messages: None,
                thread_messages: None,
                error: None,
                thread_error: None,
            });
        state.last_poll = None;
        assert!(state.maybe_poll(&backend));
        assert_eq!(
            state.selected_channel_id,
            ChannelId::new("dm-human-session-s1").unwrap()
        );
        state.switch_channel(ChannelId::default());

        // ctrl+c sends 0 signals; search active handles j/k, /join clears search;
        // Esc cascades search -> thread -> chat; composer preserves draft on error.
        backend.has_poller = false;
        state.handle_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::CONTROL),
            &mut backend,
        );
        assert!(backend.signal_requests.borrow().is_empty());

        state.focus = ChatFocus::Composer;
        state.composer = "important draft PR".to_string();
        *backend.send_error.borrow_mut() = Some("write timed out");
        state.handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut backend,
        );
        assert_eq!(state.composer, "important draft PR");
        assert!(
            state
                .status_note
                .as_deref()
                .is_some_and(|n| n.contains("send failed:"))
        );

        *backend.send_error.borrow_mut() = None;
        state.handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut backend,
        );
        assert!(state.composer.is_empty());
        assert_eq!(state.status_note, None);

        // Search -> j/k navigation -> /join #general via handle_key clears search cleanly.
        state.composer = "/search PR".to_string();
        state.handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut backend,
        );
        let (_, sel) = state.search_results.as_ref().unwrap();
        assert_eq!(sel.len(), 2);
        assert_eq!(state.search_selected_idx, Some(0));
        state.focus = ChatFocus::Messages;
        state.handle_key(
            KeyEvent::new(KeyCode::Char('j'), KeyModifiers::NONE),
            &mut backend,
        );
        assert_eq!(state.search_selected_idx, Some(1));
        state.handle_key(
            KeyEvent::new(KeyCode::Char('k'), KeyModifiers::NONE),
            &mut backend,
        );
        assert_eq!(state.search_selected_idx, Some(0));
        state.handle_key(
            KeyEvent::new(KeyCode::Char('a'), KeyModifiers::NONE),
            &mut backend,
        );
        assert_eq!(backend.signal_requests.borrow().len(), 1);
        state.focus = ChatFocus::Composer;
        state.composer = "/join #general".to_string();
        state.handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut backend,
        );
        assert!(state.search_results.is_none());

        // Open both thread and search so Esc cascades cleanly: search -> thread -> chat.
        state.thread_root_id = Some(1);
        state.composer = "/search PR".to_string();
        state.handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut backend,
        );
        assert!(state.search_results.is_some());
        state.focus = ChatFocus::Messages;
        assert_eq!(
            state.handle_key(
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                &mut backend
            ),
            ChatKeyOutcome::Consumed
        );
        assert!(state.search_results.is_none());
        assert_eq!(state.thread_root_id, Some(1));
        assert_eq!(
            state.handle_key(
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                &mut backend
            ),
            ChatKeyOutcome::Consumed
        );
        assert_eq!(state.thread_root_id, None);
        assert_eq!(
            state.handle_key(
                KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
                &mut backend
            ),
            ChatKeyOutcome::CloseChat
        );
    }

    #[test]
    fn word_wrapping_keeps_selected_long_message_visible() {
        let mut state = sample_state();
        state.messages[0].body = "alpha beta gamma".to_string();
        let mut long_msg = state.messages[0].clone();
        long_msg.id = 2;
        long_msg.body = "word1 word2 word3 wrapped_tail_token".to_string();
        state.messages.push(long_msg);
        state.selected_message_idx = Some(1);

        let tb = TestBackend::new(42, 10);
        let mut term = Terminal::new(tb).unwrap();
        term.draw(|f| state.draw_chat(f, f.area())).unwrap();
        let text: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(text.contains("wrapped_tail_token"));
    }

    #[test]
    fn summary_and_refresh_errors_stay_visible_across_timeline_success() {
        let mut state = sample_state();
        let mut backend = MockChatBackend::new(&state);

        // Summary failure + timeline success must keep chat error visible while updating messages.
        let mut msg2 = state.messages[0].clone();
        msg2.id = 2;
        msg2.body = "refreshed after summary failure".to_string();
        backend.messages.borrow_mut().push(msg2);
        *backend.list_channels_error.borrow_mut() = Some("summary rpc timeout");
        state.refresh_active(&backend, false);
        assert_eq!(
            state.status_note.as_deref(),
            Some("chat error: summary rpc timeout")
        );
        assert_eq!(state.messages.len(), 2);
        assert_eq!(state.messages[1].id, 2);

        // Sending /wake succeeds while follow-up refresh_active read fails -> keep refresh chat error
        // without letting "Woke ..." overwrite it.
        *backend.list_channels_error.borrow_mut() = None;
        state.status_note = None;
        *backend.read_error.borrow_mut() = Some("post-send read timeout");
        state.focus = ChatFocus::Composer;
        state.composer = "/wake ping agent".to_string();
        state.handle_key(
            KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE),
            &mut backend,
        );
        assert!(state.composer.is_empty());
        assert_eq!(backend.sent_requests.borrow().len(), 1);
        assert_eq!(
            state.status_note.as_deref(),
            Some("chat error: post-send read timeout")
        );

        // Signaling with claim conflict succeeds while follow-up refresh_active read fails -> keep
        // distinct refresh chat error without letting "Already claimed by ..." overwrite it.
        state.status_note = None;
        *backend.read_error.borrow_mut() = Some("post-signal read timeout");
        *backend.claim_conflict_holder.borrow_mut() = Some("agent-b".to_string());
        state.focus = ChatFocus::Messages;
        state.handle_key(
            KeyEvent::new(KeyCode::Char('c'), KeyModifiers::NONE),
            &mut backend,
        );
        assert_eq!(backend.signal_requests.borrow().len(), 1);
        assert_eq!(
            state.status_note.as_deref(),
            Some("chat error: post-signal read timeout")
        );
    }

    #[test]
    fn draw_chat_strips_control_and_escape_sequences() {
        let mut state = sample_state();
        state.channels[0].channel.name = "gen\x1b[2J\x07eral".to_string();
        state.channels[0].channel.topic = Some("top\x1b]52;c;xx\x07ic".to_string());
        state.members[0].handle = "back\x08end".to_string();
        state.messages[0].author_handle = "back\x1b[31mend".to_string();
        state.messages[0].body = "hi\x1b]52;c;QQ==\x07\x08\r\t\u{009b}there".to_string();
        state.messages[0].signals[0].note = Some("bad\x1b[2Jnote".to_string());
        state.status_note = Some("chat error:\x1b[31mboom\x07".to_string());
        state.composer = "txt\x1b".to_string();

        let tb = TestBackend::new(100, 24);
        let mut term = Terminal::new(tb).unwrap();
        term.draw(|f| state.draw_chat(f, f.area())).unwrap();
        for cell in term.backend().buffer().content() {
            assert!(
                !cell.symbol().chars().any(char::is_control),
                "buffer cell leaked control char: {:?}",
                cell.symbol()
            );
        }
    }

    #[test]
    fn sync_refresh_and_channel_switch_preserve_and_clear_error_siblings() {
        let mut state = sample_state();
        let backend = MockChatBackend::new(&state);
        state.open = true;
        state.thread_root_id = Some(1);
        state.focus = ChatFocus::Thread;

        // Synchronous refresh clears "chat error:" / "thread error:" on success while preserving
        // unrelated action errors like "send failed:".
        state.status_note = Some("send failed: timeout".to_string());
        state.refresh_active(&backend, false);
        assert_eq!(state.status_note.as_deref(), Some("send failed: timeout"));
        let expected_thread_len = state.thread_messages.len();
        assert!(expected_thread_len > 0);

        // Thread read failure on synchronous refresh sets "thread error:" while preserving
        // thread_root_id, thread_messages, and Thread focus.
        *backend.thread_read_error.borrow_mut() = Some("thread rpc timeout");
        state.refresh_active(&backend, false);
        assert_eq!(
            state.status_note.as_deref(),
            Some("thread error: thread rpc timeout")
        );
        assert_eq!(state.thread_root_id, Some(1));
        assert_eq!(state.focus, ChatFocus::Thread);
        assert_eq!(state.thread_messages.len(), expected_thread_len);

        // Healthy sync refresh clears active "thread error:" notes (`clear_thread_error_note`).
        *backend.thread_read_error.borrow_mut() = None;
        state.refresh_active(&backend, false);
        assert_eq!(state.status_note, None);

        // When main channel read fails, thread read is skipped so "chat error:" is shown.
        *backend.thread_read_error.borrow_mut() = Some("thread rpc timeout");
        *backend.read_error.borrow_mut() = Some("main rpc timeout");
        state.refresh_active(&backend, false);
        assert_eq!(
            state.status_note.as_deref(),
            Some("chat error: main rpc timeout")
        );
        assert_eq!(state.thread_root_id, Some(1));
        assert_eq!(state.focus, ChatFocus::Thread);
        assert_eq!(state.thread_messages.len(), expected_thread_len);

        // Healthy sync refresh clears active "chat error:" notes (`clear_poll_error_note`).
        *backend.read_error.borrow_mut() = None;
        *backend.thread_read_error.borrow_mut() = None;
        state.refresh_active(&backend, false);
        assert_eq!(state.status_note, None);

        // Switching channels clears active "thread error:" notes when exiting the thread.
        state.status_note = Some("thread error: closing soon".to_string());
        let dm_id = state.channels[1].channel.id.clone();
        state.switch_channel(dm_id);
        assert_eq!(state.thread_root_id, None);
        assert_eq!(state.focus, ChatFocus::Messages);
        assert_eq!(state.status_note, None);
    }

    #[test]
    fn close_chat_syncs_poll_target_and_reopen_resyncs() {
        let mut state = sample_state();
        state.open = false;
        let mut backend = MockChatBackend::new(&state);

        state.open_chat(&backend);
        assert!(state.open);
        assert_eq!(
            backend.poll_targets.borrow().last().cloned(),
            Some((true, ChannelId::default(), None))
        );

        let outcome = state.handle_key(
            KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE),
            &mut backend,
        );
        assert_eq!(outcome, ChatKeyOutcome::CloseChat);
        assert!(!state.open);
        assert_eq!(
            backend.poll_targets.borrow().last().cloned(),
            Some((false, ChannelId::default(), None))
        );

        state.open_chat(&backend);
        assert!(state.open);
        assert_eq!(
            backend.poll_targets.borrow().last().cloned(),
            Some((true, ChannelId::default(), None))
        );

        state.close_chat(&backend);
        assert!(!state.open);
        assert_eq!(
            backend.poll_targets.borrow().last().cloned(),
            Some((false, ChannelId::default(), None))
        );
    }

    #[test]
    fn composer_error_note_precedes_mention_suggestions_on_80_cols() {
        let mut state = sample_state();
        state.members = [
            "agent_alpha",
            "agent_bravo",
            "agent_charlie",
            "agent_delta",
            "agent_echo",
        ]
        .into_iter()
        .enumerate()
        .map(|(i, handle)| ChatMemberProfile {
            actor_id: format!("session:s{}", i + 1),
            kind: ChatAuthorKind::Agent,
            session_id: Some(SessionId::new(format!("s{}", i + 1)).unwrap()),
            agent_kind: None,
            handle: handle.to_string(),
            role: None,
            presence: ChatPresence::IdleReady,
            joined_channels: vec![ChannelId::default()],
            updated_at_ms: 100,
        })
        .collect();
        state.focus = ChatFocus::Composer;
        state.composer = "@agent_".to_string();
        state.status_note = Some("send failed: timeout".to_string());

        let tb = TestBackend::new(80, 24);
        let mut term = Terminal::new(tb).unwrap();
        term.draw(|f| state.draw_chat(f, f.area())).unwrap();
        let rendered: String = term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        let err_pos = rendered
            .find("send failed: timeout")
            .expect("error note must remain visible on 80-col terminal");
        let tab_pos = rendered.find("Tab:").expect("mention hint should follow");
        assert!(err_pos < tab_pos);
    }

    #[test]
    fn maybe_poll_only_clears_poll_error_for_selected_channel_when_open() {
        let mut state = sample_state();
        state.open = true;
        state.selected_channel_id = ChannelId::default();
        state.status_note = Some("chat error: selected channel failed".to_string());

        let mut backend = MockChatBackend::new(&state);
        backend.has_poller = true;

        // Healthy snapshot for a different channel must NOT clear the active channel's error.
        backend
            .polled_snapshots
            .borrow_mut()
            .push_back(ChatPollSnapshot {
                generation: 1,
                channel_id: ChannelId::new("other").unwrap(),
                thread_root_id: None,
                channels: None,
                members: None,
                messages: None,
                thread_messages: None,
                error: None,
                thread_error: None,
            });
        assert!(!state.maybe_poll(&backend));
        assert_eq!(
            state.status_note.as_deref(),
            Some("chat error: selected channel failed")
        );

        // Healthy snapshot for the selected channel clears the poll error.
        backend
            .polled_snapshots
            .borrow_mut()
            .push_back(ChatPollSnapshot {
                generation: 2,
                channel_id: ChannelId::default(),
                thread_root_id: None,
                channels: None,
                members: None,
                messages: None,
                thread_messages: None,
                error: None,
                thread_error: None,
            });
        assert!(state.maybe_poll(&backend));
        assert_eq!(state.status_note, None);
    }

    #[test]
    fn handle_paste_and_thread_focus_navigation_and_signals() {
        let mut state = sample_state();
        state.open = true;
        let mut backend = MockChatBackend::new(&state);

        // Non-composer focus ignores paste.
        state.focus = ChatFocus::Messages;
        assert!(!state.handle_paste("ignored"));
        assert!(state.composer.is_empty());

        // Composer paste normalizes whitespace/newlines and strips CSI control escapes.
        state.focus = ChatFocus::Composer;
        assert!(state.handle_paste("hello\r\n@agent\x1b[31m\tworld"));
        assert_eq!(state.composer, "hello  @agent[31m world");

        // Focusing Thread lets Up/Down scroll replies and routes signal hotkeys to selected reply.
        let reply1 = ChatMessage {
            id: 10,
            channel_id: ChannelId::default(),
            thread_root_id: Some(1),
            also_broadcast_to_channel: false,
            author_id: "session:session-s1".to_string(),
            author_handle: "backend".to_string(),
            author_kind: ChatAuthorKind::Agent,
            author_session_id: Some(SessionId::new("session-s1").unwrap()),
            body: "first reply".to_string(),
            mentions: Vec::new(),
            signals: Vec::new(),
            reply_count: 0,
            latest_reply_at_ms: None,
            created_at_ms: 2,
        };
        let reply2 = ChatMessage {
            id: 11,
            author_handle: "frontend".to_string(),
            author_session_id: None,
            body: "second reply".to_string(),
            created_at_ms: 3,
            ..reply1.clone()
        };
        state.thread_root_id = Some(1);
        state.thread_messages = vec![reply1, reply2];
        state.selected_thread_idx = Some(1);
        state.focus = ChatFocus::Thread;

        state.handle_key(KeyEvent::from(KeyCode::Up), &mut backend);
        assert_eq!(state.selected_thread_idx, Some(0));
        state.handle_key(KeyEvent::from(KeyCode::Char('a')), &mut backend);
        let req = backend.signal_requests.borrow().last().unwrap().clone();
        assert_eq!(req.message_id, 10);
        assert!(!req.remove);
    }

    #[test]
    fn draw_scrolls_long_composer_and_tall_channel_rail_and_fallback_poll_marks_read() {
        let mut state = sample_state();
        state.open = true;
        state.focus = ChatFocus::Composer;
        state.composer = format!("{} @tailagent", "a".repeat(120));
        state.channels = (0..20)
            .map(|i| ChatChannelSummary {
                channel: ChatChannel {
                    id: ChannelId::new(format!("room-{i:02}")).unwrap(),
                    name: format!("room-{i:02}"),
                    kind: ChannelKind::Public,
                    topic: None,
                    repo_root: None,
                    member_ids: vec!["human".to_string()],
                    last_message_id: 0,
                    last_activity_ms: 0,
                    unread_count: 0,
                    unread_mention_count: 0,
                    archived: false,
                },
            })
            .collect();
        state.selected_channel_id = ChannelId::new("room-19").unwrap();

        let backend_buf = ratatui::backend::TestBackend::new(80, 16);
        let mut terminal = ratatui::Terminal::new(backend_buf).unwrap();
        terminal
            .draw(|frame| state.draw_chat(frame, Rect::new(0, 0, 80, 16)))
            .unwrap();
        let mut rendered = String::new();
        for y in 0..16 {
            for x in 0..80 {
                rendered.push_str(terminal.backend().buffer()[(x, y)].symbol());
            }
            rendered.push('\n');
        }
        assert!(
            rendered.contains("@tailagent_"),
            "long composer tail + cursor should scroll into view: {rendered}"
        );
        assert!(
            rendered.contains("> #room-19"),
            "tall channel rail should scroll selected room into view: {rendered}"
        );

        let backend = MockChatBackend::new(&state);
        assert!(state.maybe_poll(&backend));
        let req = backend.read_requests.borrow().last().unwrap().clone();
        assert_eq!(req.channel_id.as_str(), "room-19");
        assert!(req.mark_read);
    }

    #[test]
    fn comma_separated_dm_search_clear_and_search_mark_read_guard() {
        let mut state = sample_state();
        state.open = true;
        state.status_note = Some("Usage: old note".to_string());
        state.search_results = Some(("needle".to_string(), Vec::new()));
        let mut backend = MockChatBackend::new(&state);

        // Background/fallback poll while search overlay is visible passes `mark_read: false`.
        state.maybe_poll(&backend);
        assert!(!backend.read_requests.borrow().last().unwrap().mark_read);

        // `/dm @alpha, @beta` accepts comma-separated handles and clears prior info notice.
        state.focus = ChatFocus::Composer;
        state.composer = "/dm @alpha, @beta".to_string();
        state.handle_key(KeyEvent::from(KeyCode::Enter), &mut backend);
        assert_eq!(state.status_note, None);

        // Posting a normal message clears search overlay so the new message is visible.
        state.search_results = Some(("needle".to_string(), Vec::new()));
        state.composer = "fresh timeline post".to_string();
        state.handle_key(KeyEvent::from(KeyCode::Enter), &mut backend);
        assert!(state.search_results.is_none());

        // Stopped background poller surfaces a refresh notice instead of falling back to sync IPC.
        backend.poller_stopped = true;
        state.status_note = None;
        assert!(state.maybe_poll(&backend));
        assert_eq!(
            state.status_note.as_deref(),
            Some("chat poller stopped; press r to refresh")
        );
    }
}
