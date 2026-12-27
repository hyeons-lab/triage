use crate::generated::triage::generated as fb;
use crate::session::{
    AttachSessionResponse, CompletedSession, FetchTerminalRowsResponse, InputLeaseHolder,
    InputLeaseState, LeaseChange, SessionContext, SessionSize, SessionSnapshot, StyledRow,
    StyledRowsResponse, StyledSpan, SyncTerminalResponse, TerminalColor, TerminalCursor,
    TerminalStyle, TerminalSyncFrame,
};
use flatbuffers::FlatBufferBuilder;

impl From<&SessionSize> for fb::SessionSize {
    fn from(s: &SessionSize) -> Self {
        fb::SessionSize::new(
            s.rows as u32,
            s.cols as u32,
            s.pixel_width as u32,
            s.pixel_height as u32,
            s.dpi as u32,
        )
    }
}

impl From<&TerminalCursor> for fb::TerminalCursor {
    fn from(c: &TerminalCursor) -> Self {
        fb::TerminalCursor::new(c.row as u32, c.col as u32, c.visible)
    }
}

impl From<TerminalColor> for fb::TerminalColor {
    fn from(c: TerminalColor) -> Self {
        fb::TerminalColor::new(c.red, c.green, c.blue)
    }
}

impl From<&TerminalStyle> for fb::TerminalStyle {
    fn from(s: &TerminalStyle) -> Self {
        let has_fg = s.foreground.is_some();
        let fg = s
            .foreground
            .map(fb::TerminalColor::from)
            .unwrap_or_else(|| fb::TerminalColor::new(0, 0, 0));
        let has_bg = s.background.is_some();
        let bg = s
            .background
            .map(fb::TerminalColor::from)
            .unwrap_or_else(|| fb::TerminalColor::new(0, 0, 0));
        fb::TerminalStyle::new(
            &fg,
            has_fg,
            &bg,
            has_bg,
            s.bold,
            s.dim,
            s.italic,
            s.underline,
            s.reverse,
        )
    }
}

pub fn build_styled_span<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    span: &StyledSpan,
) -> flatbuffers::WIPOffset<fb::StyledSpan<'a>> {
    let text = builder.create_string(&span.text);
    let style = fb::TerminalStyle::from(&span.style);
    fb::StyledSpan::create(
        builder,
        &fb::StyledSpanArgs {
            text: Some(text),
            style: Some(&style),
        },
    )
}

pub fn build_styled_row<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    row: &StyledRow,
) -> flatbuffers::WIPOffset<fb::StyledRow<'a>> {
    let mut spans = Vec::new();
    for span in &row.spans {
        spans.push(build_styled_span(builder, span));
    }
    let spans_vec = builder.create_vector(&spans);
    fb::StyledRow::create(
        builder,
        &fb::StyledRowArgs {
            spans: Some(spans_vec),
        },
    )
}

pub fn build_session_context<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    ctx: &SessionContext,
) -> flatbuffers::WIPOffset<fb::SessionContext<'a>> {
    let repo = ctx
        .repository_root
        .as_ref()
        .map(|p| builder.create_string(&p.to_string_lossy()));
    let wt = ctx
        .worktree_root
        .as_ref()
        .map(|p| builder.create_string(&p.to_string_lossy()));
    let branch = ctx.branch.as_ref().map(|b| builder.create_string(b));
    fb::SessionContext::create(
        builder,
        &fb::SessionContextArgs {
            repository_root: repo,
            worktree_root: wt,
            branch,
        },
    )
}

pub fn build_session_snapshot<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    snap: &SessionSnapshot,
) -> flatbuffers::WIPOffset<fb::SessionSnapshot<'a>> {
    let size = fb::SessionSize::from(&snap.size);
    let mut visible = Vec::new();
    for r in &snap.visible_rows {
        visible.push(builder.create_string(r));
    }
    let visible_vec = builder.create_vector(&visible);

    let mut styled = Vec::new();
    for r in &snap.styled_rows {
        styled.push(build_styled_row(builder, r));
    }
    let styled_vec = builder.create_vector(&styled);

    let cursor = fb::TerminalCursor::from(&snap.cursor);
    let cwd = snap
        .current_working_directory
        .as_ref()
        .map(|p| builder.create_string(&p.to_string_lossy()));
    let context = snap
        .context
        .as_ref()
        .map(|c| build_session_context(builder, c));
    let raw_output = (!snap.raw_output.is_empty()).then(|| builder.create_vector(&snap.raw_output));
    let raw_output_prefix = (!snap.raw_output_prefix.is_empty())
        .then(|| builder.create_vector(&snap.raw_output_prefix));
    let snippet = snap.snippet.as_ref().map(|s| builder.create_string(s));
    let snippet_detail = snap
        .snippet_detail
        .as_ref()
        .map(|s| builder.create_string(s));
    let agent = snap
        .agent
        .as_ref()
        .map(|a| build_agent_attachment(builder, a));
    let parent_session_id = snap
        .parent_session_id
        .as_ref()
        .map(|id| builder.create_string(id.as_str()));
    let pending_approval_reason = snap
        .pending_approval_reason
        .as_deref()
        .map(|reason| builder.create_string(reason));

    fb::SessionSnapshot::create(
        builder,
        &fb::SessionSnapshotArgs {
            output_seq: snap.output_seq,
            bytes_logged: snap.bytes_logged,
            size: Some(&size),
            visible_rows: Some(visible_vec),
            styled_rows_start: snap.styled_rows_start as u32,
            styled_rows: Some(styled_vec),
            cursor: Some(&cursor),
            current_working_directory: cwd,
            context,
            bracketed_paste_enabled: snap.bracketed_paste_enabled,
            exited: snap.exited,
            raw_output,
            raw_output_start: snap.raw_output_start,
            raw_output_prefix,
            snippet,
            snippet_detail,
            agent,
            parent_session_id,
            outlive_parent: snap.outlive_parent,
            pending_approval: snap.pending_approval,
            pending_approval_reason,
            exited_live: snap.exited_live,
        },
    )
}

pub fn build_agent_attachment<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    attach: &crate::agent::AgentAttachment,
) -> flatbuffers::WIPOffset<fb::AgentAttachment<'a>> {
    let conversation_id = attach
        .conversation_id
        .as_ref()
        .map(|s| builder.create_string(s));
    let transcript_path = attach
        .transcript_path
        .as_ref()
        .map(|p| builder.create_string(&p.to_string_lossy()));
    let exe_path = attach
        .exe_path
        .as_ref()
        .map(|p| builder.create_string(&p.to_string_lossy()));
    let kind = match attach.kind {
        crate::agent::AgentKind::Claude => fb::AgentKind::Claude,
        crate::agent::AgentKind::Codex => fb::AgentKind::Codex,
        crate::agent::AgentKind::Antigravity => fb::AgentKind::Antigravity,
        crate::agent::AgentKind::Muse => fb::AgentKind::Muse,
        crate::agent::AgentKind::Grok => fb::AgentKind::Grok,
    };
    fb::AgentAttachment::create(
        builder,
        &fb::AgentAttachmentArgs {
            kind,
            conversation_id,
            transcript_path,
            exe_path,
            last_seen_ms: attach.last_seen_ms,
        },
    )
}

pub fn build_completed_session<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    comp: &CompletedSession,
) -> flatbuffers::WIPOffset<fb::CompletedSession<'a>> {
    let mut rows = Vec::new();
    for r in &comp.visible_rows {
        rows.push(builder.create_string(r));
    }
    let rows_vec = builder.create_vector(&rows);
    fb::CompletedSession::create(
        builder,
        &fb::CompletedSessionArgs {
            output_seq: comp.output_seq,
            bytes_logged: comp.bytes_logged,
            visible_rows: Some(rows_vec),
        },
    )
}

pub fn build_input_lease_holder<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    holder: &InputLeaseHolder,
) -> flatbuffers::WIPOffset<fb::InputLeaseHolder<'a>> {
    let cid = builder.create_string(holder.client_id.as_str());
    let kind = match holder.kind {
        crate::session::InputControllerKind::Interactive => fb::InputControllerKind::Interactive,
        crate::session::InputControllerKind::Agent => fb::InputControllerKind::Agent,
    };
    fb::InputLeaseHolder::create(
        builder,
        &fb::InputLeaseHolderArgs {
            client_id: Some(cid),
            kind,
        },
    )
}

pub fn build_input_lease_state<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    state: &InputLeaseState,
) -> flatbuffers::WIPOffset<fb::InputLeaseState<'a>> {
    let holder = state
        .holder
        .as_ref()
        .map(|h| build_input_lease_holder(builder, h));
    fb::InputLeaseState::create(
        builder,
        &fb::InputLeaseStateArgs {
            holder,
            generation: state.generation,
        },
    )
}

pub fn build_lease_change<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    change: &LeaseChange,
) -> flatbuffers::WIPOffset<fb::LeaseChange<'a>> {
    let prev = change
        .previous
        .as_ref()
        .map(|h| build_input_lease_holder(builder, h));
    let cur = change
        .current
        .as_ref()
        .map(|h| build_input_lease_holder(builder, h));
    let action = match change.action {
        crate::session::LeaseChangeAction::Acquired => fb::LeaseChangeAction::Acquired,
        crate::session::LeaseChangeAction::Released => fb::LeaseChangeAction::Released,
        crate::session::LeaseChangeAction::TakenOver => fb::LeaseChangeAction::TakenOver,
    };
    fb::LeaseChange::create(
        builder,
        &fb::LeaseChangeArgs {
            generation: change.generation,
            previous: prev,
            current: cur,
            action,
        },
    )
}

pub fn build_attach_session_response<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    res: &AttachSessionResponse,
) -> flatbuffers::WIPOffset<fb::AttachSessionResponse<'a>> {
    let snap = build_session_snapshot(builder, &res.snapshot);
    let lease = build_input_lease_state(builder, &res.lease);
    fb::AttachSessionResponse::create(
        builder,
        &fb::AttachSessionResponseArgs {
            snapshot: Some(snap),
            lease: Some(lease),
        },
    )
}

pub fn build_styled_rows_response<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    res: &StyledRowsResponse,
) -> flatbuffers::WIPOffset<fb::StyledRowsResponse<'a>> {
    let mut rows = Vec::new();
    for r in &res.rows {
        rows.push(build_styled_row(builder, r));
    }
    let rows_vec = builder.create_vector(&rows);
    fb::StyledRowsResponse::create(
        builder,
        &fb::StyledRowsResponseArgs {
            output_seq: res.output_seq,
            start: res.start as u32,
            rows: Some(rows_vec),
        },
    )
}

pub fn build_terminal_sync_frame<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    frame: &TerminalSyncFrame,
) -> flatbuffers::WIPOffset<fb::TerminalSyncFrame<'a>> {
    let title = frame.title.as_deref().map(|t| builder.create_string(t));
    let viewport_payload = if frame.viewport_payload.is_empty() {
        None
    } else {
        Some(builder.create_vector(&frame.viewport_payload))
    };
    let pushed_scrollback_payload = if frame.pushed_scrollback_payload.is_empty() {
        None
    } else {
        Some(builder.create_vector(&frame.pushed_scrollback_payload))
    };
    fb::TerminalSyncFrame::create(
        builder,
        &fb::TerminalSyncFrameArgs {
            frame_seq: frame.frame_seq,
            rows: frame.rows,
            cols: frame.cols,
            total_scrollback_rows: frame.total_scrollback_rows,
            trimmed_top_rows: frame.trimmed_top_rows,
            erase_scrollback_gen: frame.erase_scrollback_gen,
            cursor_x: frame.cursor_x,
            cursor_y: frame.cursor_y,
            cursor_style: frame.cursor_style,
            mode_flags: frame.mode_flags,
            mouse_mode: frame.mouse_mode,
            mouse_report_mode: frame.mouse_report_mode,
            kitty_keyboard_flags: frame.kitty_keyboard_flags,
            title,
            viewport_compression: frame.viewport_compression,
            viewport_payload,
            pushed_scrollback_start_row: frame.pushed_scrollback_start_row,
            pushed_scrollback_row_count: frame.pushed_scrollback_row_count,
            pushed_scrollback_compression: frame.pushed_scrollback_compression,
            pushed_scrollback_payload,
        },
    )
}

pub fn build_sync_terminal_result<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    res: &SyncTerminalResponse,
) -> flatbuffers::WIPOffset<fb::SyncTerminalResult<'a>> {
    let subscription_id = res
        .subscription_id
        .as_deref()
        .map(|s| builder.create_string(s));
    let snapshot = build_session_snapshot(builder, &res.snapshot);
    let lease = build_input_lease_state(builder, &res.lease);
    let frame = build_terminal_sync_frame(builder, &res.frame);
    fb::SyncTerminalResult::create(
        builder,
        &fb::SyncTerminalResultArgs {
            subscription_id,
            snapshot: Some(snapshot),
            lease: Some(lease),
            frame: Some(frame),
        },
    )
}

pub fn build_fetch_terminal_rows_result<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    res: &FetchTerminalRowsResponse,
) -> flatbuffers::WIPOffset<fb::FetchTerminalRowsResult<'a>> {
    let session_id = builder.create_string(res.session_id.as_str());
    let payload = if res.payload.is_empty() {
        None
    } else {
        Some(builder.create_vector(&res.payload))
    };
    fb::FetchTerminalRowsResult::create(
        builder,
        &fb::FetchTerminalRowsResultArgs {
            session_id: Some(session_id),
            start_row: res.start_row,
            row_count: res.row_count,
            total_scrollback_rows: res.total_scrollback_rows,
            trimmed_top_rows: res.trimmed_top_rows,
            erase_scrollback_gen: res.erase_scrollback_gen,
            compression: res.compression,
            payload,
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::{SessionSize, TerminalCursor};

    fn sample(
        raw_output: Vec<u8>,
        raw_output_start: u64,
        raw_output_prefix: Vec<u8>,
    ) -> SessionSnapshot {
        SessionSnapshot {
            output_seq: 7,
            bytes_logged: 100,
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
            raw_output,
            raw_output_start,
            raw_output_prefix,
            snippet: None,
            snippet_detail: None,
            agent: None,
            parent_session_id: None,
            outlive_parent: false,
            pending_approval: false,
            pending_approval_reason: None,
            exited_live: false,
        }
    }

    #[test]
    fn session_snapshot_round_trips_raw_output() {
        let mut builder = FlatBufferBuilder::new();
        let off = build_session_snapshot(
            &mut builder,
            &sample(vec![1, 2, 3, 0xff], 96, vec![9, 8, 7]),
        );
        builder.finish(off, None);
        let snap = flatbuffers::root::<fb::SessionSnapshot>(builder.finished_data()).unwrap();
        assert_eq!(snap.raw_output_start(), 96);
        assert_eq!(snap.raw_output().unwrap().bytes(), &[1, 2, 3, 0xff]);
        assert_eq!(snap.raw_output_prefix().unwrap().bytes(), &[9, 8, 7]);
    }

    #[test]
    fn empty_raw_output_is_omitted_for_old_client_compat() {
        let mut builder = FlatBufferBuilder::new();
        let off = build_session_snapshot(&mut builder, &sample(Vec::new(), 0, Vec::new()));
        builder.finish(off, None);
        let snap = flatbuffers::root::<fb::SessionSnapshot>(builder.finished_data()).unwrap();
        // Append-only field absent when empty: old clients see a missing vector.
        assert!(snap.raw_output().is_none());
        assert!(snap.raw_output_prefix().is_none());
        assert_eq!(snap.raw_output_start(), 0);
    }

    #[test]
    fn snapshot_field_ids_stay_append_only() {
        // snippet/detail ids predate raw_output_prefix: FlatBuffers ids
        // follow declaration order, so a mid-table insert silently
        // renumbers them and corrupts both skew directions (old readers
        // decode prefix bytes as snippet; new readers decode an old
        // snippet string as prefix). The prefix and agent must stay last.
        assert_eq!(fb::SessionSnapshot::VT_SNIPPET, 30);
        assert_eq!(fb::SessionSnapshot::VT_SNIPPET_DETAIL, 32);
        assert_eq!(fb::SessionSnapshot::VT_RAW_OUTPUT_PREFIX, 34);
        assert_eq!(fb::SessionSnapshot::VT_AGENT, 36);
        assert_eq!(fb::SessionSnapshot::VT_PARENT_SESSION_ID, 38);
        assert_eq!(fb::SessionSnapshot::VT_OUTLIVE_PARENT, 40);
        assert_eq!(fb::SessionSnapshot::VT_PENDING_APPROVAL, 42);
        assert_eq!(fb::SessionSnapshot::VT_PENDING_APPROVAL_REASON, 44);
        assert_eq!(fb::SessionSnapshot::VT_EXITED_LIVE, 46);
    }

    #[test]
    fn session_snapshot_round_trips_agent_attachment() {
        let mut snap = sample(Vec::new(), 0, Vec::new());
        snap.agent = Some(crate::agent::AgentAttachment {
            kind: crate::agent::AgentKind::Muse,
            conversation_id: Some("abc".to_string()),
            transcript_path: Some(std::path::PathBuf::from("/tmp/t.jsonl")),
            exe_path: Some(std::path::PathBuf::from("/bin/muse")),
            last_seen_ms: 42,
        });
        let mut builder = FlatBufferBuilder::new();
        let off = build_session_snapshot(&mut builder, &snap);
        builder.finish(off, None);
        let decoded = flatbuffers::root::<fb::SessionSnapshot>(builder.finished_data()).unwrap();
        let agent = decoded.agent().expect("agent table");
        assert_eq!(agent.kind(), fb::AgentKind::Muse);
        assert_eq!(agent.conversation_id(), Some("abc"));
        assert_eq!(agent.transcript_path(), Some("/tmp/t.jsonl"));
        assert_eq!(agent.exe_path(), Some("/bin/muse"));
        assert_eq!(agent.last_seen_ms(), 42);
    }

    #[test]
    fn absent_agent_is_omitted_for_old_client_compat() {
        let mut builder = FlatBufferBuilder::new();
        let off = build_session_snapshot(&mut builder, &sample(Vec::new(), 0, Vec::new()));
        builder.finish(off, None);
        let snap = flatbuffers::root::<fb::SessionSnapshot>(builder.finished_data()).unwrap();
        assert!(snap.agent().is_none());
        assert!(!snap.exited_live());
    }

    #[test]
    fn session_snapshot_round_trips_exited_live() {
        let mut snap = sample(Vec::new(), 0, Vec::new());
        snap.exited = true;
        snap.exited_live = true;
        let mut builder = FlatBufferBuilder::new();
        let off = build_session_snapshot(&mut builder, &snap);
        builder.finish(off, None);
        let decoded = flatbuffers::root::<fb::SessionSnapshot>(builder.finished_data()).unwrap();
        assert!(decoded.exited());
        assert!(decoded.exited_live());
    }

    #[test]
    fn chat_union_discriminants_and_vtables_stay_append_only() {
        assert_eq!(
            fb::ClientRequestPayload::ChatRegisterProfileRequestTable.0,
            37
        );
        assert_eq!(fb::ClientRequestPayload::ChatListMembersRequestTable.0, 38);
        assert_eq!(fb::ClientRequestPayload::ChatListChannelsRequestTable.0, 39);
        assert_eq!(
            fb::ClientRequestPayload::ChatCreateChannelRequestTable.0,
            40
        );
        assert_eq!(fb::ClientRequestPayload::ChatOpenDmRequestTable.0, 41);
        assert_eq!(
            fb::ClientRequestPayload::ChatJoinLeaveChannelRequestTable.0,
            42
        );
        assert_eq!(fb::ClientRequestPayload::ChatSendMessageRequestTable.0, 43);
        assert_eq!(fb::ClientRequestPayload::ChatReadMessagesRequestTable.0, 44);
        assert_eq!(fb::ClientRequestPayload::ChatSignalRequestTable.0, 45);
        assert_eq!(fb::ClientRequestPayload::ChatMarkReadRequestTable.0, 46);
        assert_eq!(fb::ClientRequestPayload::ChatSearchRequestTable.0, 47);

        assert_eq!(fb::ServerResultPayload::ChatMemberProfileResult.0, 24);
        assert_eq!(fb::ServerResultPayload::ChatMembersResult.0, 25);
        assert_eq!(fb::ServerResultPayload::ChatChannelsResult.0, 26);
        assert_eq!(fb::ServerResultPayload::ChatChannelResult.0, 27);
        assert_eq!(fb::ServerResultPayload::ChatSendMessageResult.0, 28);
        assert_eq!(fb::ServerResultPayload::ChatReadMessagesResult.0, 29);
        assert_eq!(fb::ServerResultPayload::ChatSignalResult.0, 30);
        assert_eq!(fb::ServerResultPayload::ChatMessagesResult.0, 31);

        assert_eq!(fb::ServerMessagePayload::ChatMessagePostedPayload.0, 13);
        assert_eq!(fb::ServerMessagePayload::ChatMessageUpdatedPayload.0, 14);
        assert_eq!(fb::ServerMessagePayload::ChatChannelUpdatedPayload.0, 15);

        assert_eq!(fb::ChatReadMessagesRequestTable::VT_LIMIT, 22);
        assert_eq!(fb::ChatReadMessagesRequestTable::VT_MARK_READ, 24);
        assert_eq!(fb::ChatReadMessagesRequestTable::VT_HAS_LIMIT, 26);
        assert_eq!(fb::ChatSearchRequestTable::VT_LIMIT, 18);
        assert_eq!(fb::ChatSearchRequestTable::VT_VIEWER, 20);
        assert_eq!(fb::ChatSearchRequestTable::VT_HAS_LIMIT, 22);

        assert_eq!(fb::ClientRequestPayload::ListAgentActivityParams.0, 48);
        assert_eq!(fb::ClientRequestPayload::ListAgentTelemetryParams.0, 49);
        assert_eq!(fb::ServerResultPayload::ListAgentActivityResult.0, 32);
        assert_eq!(fb::ServerResultPayload::ListAgentTelemetryResult.0, 33);
        assert_eq!(fb::ServerMessagePayload::AgentActivityEventPayload.0, 16);
        assert_eq!(fb::ServerMessagePayload::AgentTelemetryUpdatedPayload.0, 17);
    }
}
