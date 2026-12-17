use crate::{ClientMessage, ClientRequest, ServerMessage, ServerResult, SubscriptionId};
use flatbuffers::FlatBufferBuilder;
use triage_core::activity::{
    AgentActivityEvent, AgentActivityKind, AgentWorkState, ListAgentActivityRequest,
    SessionAgentTelemetry,
};
use triage_core::agent::AgentKind;
use triage_core::chat::{
    CHAT_HANDLE_MAX_LEN, CHAT_MESSAGE_MAX_BODY_LEN, CHAT_ROLE_MAX_LEN, CHAT_SEARCH_QUERY_MAX_LEN,
    CHAT_SIGNAL_NOTE_MAX_LEN, CHAT_STRING_VEC_MAX_ITEMS as MAX_FB_STRING_VEC_ITEMS,
    CHAT_STRING_VEC_MAX_TOTAL_BYTES as MAX_FB_STRING_VEC_TOTAL_BYTES, CHAT_TARGET_MAX_LEN,
    CHAT_TOPIC_MAX_LEN, ChannelId, ChannelKind, ChatActorSpec, ChatAuthorKind, ChatChannel,
    ChatCreateChannelRequest, ChatJoinLeaveChannelRequest, ChatListChannelsRequest,
    ChatMarkReadRequest, ChatMemberProfile, ChatMention, ChatMessage, ChatOpenDmRequest,
    ChatPresence, ChatReadMessagesRequest, ChatRegisterProfileRequest, ChatSearchRequest,
    ChatSendMessageRequest, ChatSignal, ChatSignalKind, ChatSignalRequest, validate_str_byte_len,
    validate_string_vec_bounds,
};
use triage_core::generated::triage::generated as fb;
use triage_core::session::{
    AttachMode, AttachSessionRequest, ClientId, FetchTerminalRowsRequest, InputControllerKind,
    InputLeaseRequest, ResizeSessionRequest, RestoreSessionRequest, SessionEvent, SessionId,
    StartSessionRequest, StyledRowsRequest, SyncTerminalRequest, WriteInputRequest,
};

const CHAT_CHANNEL_RAW_NAME_MAX_LEN: usize = CHAT_TARGET_MAX_LEN;

/// Host percent to the wire: unknown encodes as -1 (0 is a valid reading).
fn percent_to_wire(percent: Option<u8>) -> i16 {
    percent.map_or(-1, |percent| percent as i16)
}

/// Wire percent back to a reading. Negative is unknown; above 100 clamps
/// rather than failing the whole result on one corrupt field.
fn percent_from_wire(raw: i16) -> Option<u8> {
    if raw < 0 {
        None
    } else {
        Some(raw.min(100) as u8)
    }
}

fn battery_state_to_fb(state: triage_core::host::BatteryState) -> fb::BatteryState {
    match state {
        triage_core::host::BatteryState::Unknown => fb::BatteryState::Unknown,
        triage_core::host::BatteryState::Charging => fb::BatteryState::Charging,
        triage_core::host::BatteryState::Discharging => fb::BatteryState::Discharging,
        triage_core::host::BatteryState::Full => fb::BatteryState::Full,
    }
}

/// Wire battery state back to a reading. A value from a newer daemon maps
/// to Unknown rather than failing the handshake: a stats enum must never
/// break older clients.
fn battery_state_from_fb(state: fb::BatteryState) -> triage_core::host::BatteryState {
    match state {
        fb::BatteryState::Unknown => triage_core::host::BatteryState::Unknown,
        fb::BatteryState::Charging => triage_core::host::BatteryState::Charging,
        fb::BatteryState::Discharging => triage_core::host::BatteryState::Discharging,
        fb::BatteryState::Full => triage_core::host::BatteryState::Full,
        _ => triage_core::host::BatteryState::Unknown,
    }
}

pub fn parse_client_message(
    msg: fb::ClientMessage<'_>,
) -> Result<ClientMessage, crate::ProtocolError> {
    let id = msg
        .id()
        .filter(|s| !s.is_empty())
        .map(|s| serde_json::Value::String(s.to_string()));
    let request = match msg.payload_type() {
        fb::ClientRequestPayload::HelloRequest => {
            let req = msg.payload_as_hello_request().ok_or_else(|| {
                crate::ProtocolError::new("invalid_flatbuffer", "HelloRequest payload is missing")
            })?;
            let client_id =
                match req.client_id() {
                    Some(s) => Some(ClientId::new(s).map_err(|e| {
                        crate::ProtocolError::new("invalid_client_id", e.to_string())
                    })?),
                    None => None,
                };
            let token = req.token().map(|s| s.to_string());
            ClientRequest::Hello { client_id, token }
        }
        fb::ClientRequestPayload::PairRequest => {
            let req = msg.payload_as_pair_request().ok_or_else(|| {
                crate::ProtocolError::new("invalid_flatbuffer", "PairRequest payload is missing")
            })?;
            let code = req.code().unwrap_or("").to_string();
            let client_id_str = req.client_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "client_id is missing")
            })?;
            let client_id = ClientId::new(client_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_client_id", e.to_string()))?;
            ClientRequest::Pair { code, client_id }
        }
        fb::ClientRequestPayload::PairingChallengeRequest => {
            let req = msg.payload_as_pairing_challenge_request().ok_or_else(|| {
                crate::ProtocolError::new(
                    "invalid_flatbuffer",
                    "PairingChallengeRequest payload is missing",
                )
            })?;
            let client_id_str = req.client_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "client_id is missing")
            })?;
            let client_id = ClientId::new(client_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_client_id", e.to_string()))?;
            ClientRequest::PairingChallenge { client_id }
        }
        fb::ClientRequestPayload::PairViaTailscaleRequest => {
            let req = msg.payload_as_pair_via_tailscale_request().ok_or_else(|| {
                crate::ProtocolError::new(
                    "invalid_flatbuffer",
                    "PairViaTailscaleRequest payload is missing",
                )
            })?;
            let client_id_str = req.client_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "client_id is missing")
            })?;
            let client_id = ClientId::new(client_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_client_id", e.to_string()))?;
            ClientRequest::PairViaTailscale { client_id }
        }
        fb::ClientRequestPayload::ListSessionsRequest => ClientRequest::ListSessions,
        fb::ClientRequestPayload::StartSessionRequestTable => {
            let req = msg
                .payload_as_start_session_request_table()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "StartSessionRequestTable payload is missing",
                    )
                })?;
            let command_str = req
                .command()
                .ok_or_else(|| crate::ProtocolError::new("missing_field", "command is missing"))?;
            let command = check_fb_str_len(command_str, 4096, "command")?;
            let args = parse_fb_string_vec(req.args(), "args")?;
            let cwd = match req.cwd() {
                Some(raw) if !raw.is_empty() => Some(std::path::PathBuf::from(check_fb_str_len(
                    raw, 4096, "cwd",
                )?)),
                _ => None,
            };
            let fb_size = req
                .size()
                .ok_or_else(|| crate::ProtocolError::new("missing_field", "size is missing"))?;
            let size = triage_core::session::SessionSize {
                rows: fb_size.rows() as usize,
                cols: fb_size.cols() as usize,
                pixel_width: fb_size.pixel_width() as usize,
                pixel_height: fb_size.pixel_height() as usize,
                dpi: fb_size.dpi() as usize,
            };
            let parent_session_id = req
                .parent_session_id()
                .filter(|id| !id.is_empty())
                .map(SessionId::new)
                .transpose()
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
            ClientRequest::StartSession {
                request: StartSessionRequest {
                    command,
                    args,
                    cwd,
                    size,
                    parent_session_id,
                    outlive_parent: req.outlive_parent(),
                },
            }
        }
        fb::ClientRequestPayload::AttachSessionRequestTable => {
            let req = msg
                .payload_as_attach_session_request_table()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "AttachSessionRequestTable payload is missing",
                    )
                })?;
            let session_id_str = req.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            let session_id = SessionId::new(session_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
            let client_id_str = req.client_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "client_id is missing")
            })?;
            let client_id = ClientId::new(client_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_client_id", e.to_string()))?;
            let mode = match req.mode() {
                fb::AttachMode::Observer => AttachMode::Observer,
                fb::AttachMode::InteractiveController => AttachMode::InteractiveController,
                fb::AttachMode::AgentController => AttachMode::AgentController,
                other => {
                    return Err(crate::ProtocolError::new(
                        "invalid_enum",
                        format!("invalid AttachMode value: {:?}", other.0),
                    ));
                }
            };
            let history_bytes = if req.history_bytes() == 0 {
                None
            } else {
                Some(req.history_bytes())
            };
            ClientRequest::AttachSession {
                request: AttachSessionRequest {
                    history_bytes,
                    session_id,
                    client_id,
                    mode,
                },
            }
        }
        fb::ClientRequestPayload::SubscribeSessionEventsRequestTable => {
            let req = msg
                .payload_as_subscribe_session_events_request_table()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "SubscribeSessionEventsRequestTable payload is missing",
                    )
                })?;
            let session_id_str = req.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            let session_id = SessionId::new(session_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
            let after_event_seq = if req.after_event_seq() == 0 {
                None
            } else {
                Some(req.after_event_seq())
            };
            ClientRequest::SubscribeSessionEvents {
                request: triage_core::session::SubscribeSessionEventsRequest {
                    session_id,
                    after_event_seq,
                },
            }
        }
        fb::ClientRequestPayload::AcquireInputLeaseRequest => {
            let req = msg
                .payload_as_acquire_input_lease_request()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "AcquireInputLeaseRequest payload is missing",
                    )
                })?;
            let session_id_str = req.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            let session_id = SessionId::new(session_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
            let client_id_str = req.client_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "client_id is missing")
            })?;
            let client_id = ClientId::new(client_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_client_id", e.to_string()))?;
            let kind = match req.kind() {
                fb::InputControllerKind::Interactive => InputControllerKind::Interactive,
                fb::InputControllerKind::Agent => InputControllerKind::Agent,
                other => {
                    return Err(crate::ProtocolError::new(
                        "invalid_enum",
                        format!("invalid InputControllerKind value: {:?}", other.0),
                    ));
                }
            };
            ClientRequest::AcquireInputLease {
                request: InputLeaseRequest {
                    session_id,
                    client_id,
                    kind,
                },
            }
        }
        fb::ClientRequestPayload::ReleaseInputLeaseRequest => {
            let req = msg
                .payload_as_release_input_lease_request()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "ReleaseInputLeaseRequest payload is missing",
                    )
                })?;
            let session_id_str = req.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            let session_id = SessionId::new(session_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
            let client_id_str = req.client_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "client_id is missing")
            })?;
            let client_id = ClientId::new(client_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_client_id", e.to_string()))?;
            ClientRequest::ReleaseInputLease {
                session_id,
                client_id,
            }
        }
        fb::ClientRequestPayload::WriteInputRequestTable => {
            let req = msg.payload_as_write_input_request_table().ok_or_else(|| {
                crate::ProtocolError::new(
                    "invalid_flatbuffer",
                    "WriteInputRequestTable payload is missing",
                )
            })?;
            let session_id_str = req.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            let session_id = SessionId::new(session_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
            let client_id_str = req.client_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "client_id is missing")
            })?;
            let client_id = ClientId::new(client_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_client_id", e.to_string()))?;
            let mut bytes = Vec::new();
            if let Some(fb_bytes) = req.bytes() {
                bytes.extend_from_slice(fb_bytes.bytes());
            }
            ClientRequest::WriteInput {
                request: WriteInputRequest {
                    session_id,
                    client_id,
                    bytes,
                },
            }
        }
        fb::ClientRequestPayload::ResizeSessionRequestTable => {
            let req = msg
                .payload_as_resize_session_request_table()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "ResizeSessionRequestTable payload is missing",
                    )
                })?;
            let session_id_str = req.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            let session_id = SessionId::new(session_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
            let fb_size = req
                .size()
                .ok_or_else(|| crate::ProtocolError::new("missing_field", "size is missing"))?;
            let size = triage_core::session::SessionSize {
                rows: fb_size.rows() as usize,
                cols: fb_size.cols() as usize,
                pixel_width: fb_size.pixel_width() as usize,
                pixel_height: fb_size.pixel_height() as usize,
                dpi: fb_size.dpi() as usize,
            };
            ClientRequest::ResizeSession {
                request: ResizeSessionRequest { session_id, size },
            }
        }
        fb::ClientRequestPayload::RestoreSessionRequestTable => {
            let req = msg
                .payload_as_restore_session_request_table()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "RestoreSessionRequestTable payload is missing",
                    )
                })?;
            let session_id_str = req.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            let session_id = SessionId::new(session_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
            let fb_size = req
                .size()
                .ok_or_else(|| crate::ProtocolError::new("missing_field", "size is missing"))?;
            let size = triage_core::session::SessionSize {
                rows: fb_size.rows() as usize,
                cols: fb_size.cols() as usize,
                pixel_width: fb_size.pixel_width() as usize,
                pixel_height: fb_size.pixel_height() as usize,
                dpi: fb_size.dpi() as usize,
            };
            ClientRequest::RestoreSession {
                request: RestoreSessionRequest { session_id, size },
            }
        }
        fb::ClientRequestPayload::SnapshotSessionRequest => {
            let req = msg.payload_as_snapshot_session_request().ok_or_else(|| {
                crate::ProtocolError::new(
                    "invalid_flatbuffer",
                    "SnapshotSessionRequest payload is missing",
                )
            })?;
            let session_id_str = req.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            let session_id = SessionId::new(session_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
            ClientRequest::SnapshotSession { session_id }
        }
        fb::ClientRequestPayload::StyledRowsRequestTable => {
            let req = msg.payload_as_styled_rows_request_table().ok_or_else(|| {
                crate::ProtocolError::new(
                    "invalid_flatbuffer",
                    "StyledRowsRequestTable payload is missing",
                )
            })?;
            let session_id_str = req.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            let session_id = SessionId::new(session_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
            let start = req.start() as usize;
            let end = req.end() as usize;
            ClientRequest::StyledRows {
                request: StyledRowsRequest {
                    session_id,
                    start,
                    end,
                },
            }
        }
        fb::ClientRequestPayload::ShutdownSessionRequest => {
            let req = msg.payload_as_shutdown_session_request().ok_or_else(|| {
                crate::ProtocolError::new(
                    "invalid_flatbuffer",
                    "ShutdownSessionRequest payload is missing",
                )
            })?;
            let session_id_str = req.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            let session_id = SessionId::new(session_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
            ClientRequest::ShutdownSession { session_id }
        }
        fb::ClientRequestPayload::ListSessionSnippetsRequest => ClientRequest::ListSessionSnippets,
        fb::ClientRequestPayload::ListSessionContextsRequest => ClientRequest::ListSessionContexts,
        fb::ClientRequestPayload::GetSessionJudgePolicyRequest => {
            let req = msg
                .payload_as_get_session_judge_policy_request()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "GetSessionJudgePolicyRequest payload is missing",
                    )
                })?;
            let session_id_str = req.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            let session_id = SessionId::new(session_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
            ClientRequest::GetSessionJudgePolicy { session_id }
        }
        fb::ClientRequestPayload::SetSessionJudgePolicyRequest => {
            let req = msg
                .payload_as_set_session_judge_policy_request()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "SetSessionJudgePolicyRequest payload is missing",
                    )
                })?;
            let session_id_str = req.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            let session_id = SessionId::new(session_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
            let enabled = if req.has_enabled() {
                Some(req.enabled())
            } else {
                None
            };
            ClientRequest::SetSessionJudgePolicy {
                session_id,
                enabled,
            }
        }
        fb::ClientRequestPayload::ListSessionJudgePoliciesRequest => {
            ClientRequest::ListSessionJudgePolicies
        }
        fb::ClientRequestPayload::GetJudgeHookStatusRequest => {
            let req = msg
                .payload_as_get_judge_hook_status_request()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "GetJudgeHookStatusRequest payload is missing",
                    )
                })?;
            let workspace_path = req.workspace_path().map(str::to_string);
            ClientRequest::GetJudgeHookStatus { workspace_path }
        }
        fb::ClientRequestPayload::ConfigureJudgeHookRequest => {
            let req = msg
                .payload_as_configure_judge_hook_request()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "ConfigureJudgeHookRequest payload is missing",
                    )
                })?;
            let workspace_path = req.workspace_path().map(str::to_string);
            let enabled = req.enabled();
            ClientRequest::ConfigureJudgeHook {
                workspace_path,
                enabled,
            }
        }
        fb::ClientRequestPayload::GetJudgeHistoryRequest => ClientRequest::GetJudgeHistory,
        fb::ClientRequestPayload::GetJudgeRulesRequest => ClientRequest::GetJudgeRules,
        fb::ClientRequestPayload::AddJudgeAllowCommandRequest => {
            let req = msg
                .payload_as_add_judge_allow_command_request()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "AddJudgeAllowCommandRequest payload is missing",
                    )
                })?;
            let command = req
                .command()
                .ok_or_else(|| crate::ProtocolError::new("missing_field", "command is missing"))?
                .to_string();
            ClientRequest::AddJudgeAllowCommand { command }
        }
        fb::ClientRequestPayload::RemoveJudgeAllowCommandRequest => {
            let req = msg
                .payload_as_remove_judge_allow_command_request()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "RemoveJudgeAllowCommandRequest payload is missing",
                    )
                })?;
            let command = req
                .command()
                .ok_or_else(|| crate::ProtocolError::new("missing_field", "command is missing"))?
                .to_string();
            ClientRequest::RemoveJudgeAllowCommand { command }
        }
        fb::ClientRequestPayload::AddJudgeDenySubstringRequest => {
            let req = msg
                .payload_as_add_judge_deny_substring_request()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "AddJudgeDenySubstringRequest payload is missing",
                    )
                })?;
            let substring = req
                .substring()
                .ok_or_else(|| crate::ProtocolError::new("missing_field", "substring is missing"))?
                .to_string();
            ClientRequest::AddJudgeDenySubstring { substring }
        }
        fb::ClientRequestPayload::RemoveJudgeDenySubstringRequest => {
            let req = msg
                .payload_as_remove_judge_deny_substring_request()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "RemoveJudgeDenySubstringRequest payload is missing",
                    )
                })?;
            let substring = req
                .substring()
                .ok_or_else(|| crate::ProtocolError::new("missing_field", "substring is missing"))?
                .to_string();
            ClientRequest::RemoveJudgeDenySubstring { substring }
        }
        fb::ClientRequestPayload::GetRailLayoutRequest => ClientRequest::GetRailLayout,
        fb::ClientRequestPayload::GetDaemonStatsRequest => ClientRequest::GetDaemonStats,
        fb::ClientRequestPayload::SetRailPinsRequest => {
            let req = msg.payload_as_set_rail_pins_request().ok_or_else(|| {
                crate::ProtocolError::new(
                    "invalid_flatbuffer",
                    "SetRailPinsRequest payload is missing",
                )
            })?;
            let group_keys = parse_fb_string_vec(req.group_keys(), "group_keys")?;
            let session_ids = parse_fb_string_vec(req.session_ids(), "session_ids")?;
            ClientRequest::SetRailPins {
                group_keys,
                session_ids,
            }
        }
        fb::ClientRequestPayload::SetSessionCustomLabelRequest => {
            let req = msg
                .payload_as_set_session_custom_label_request()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "SetSessionCustomLabelRequest payload is missing",
                    )
                })?;
            let session_id = parse_fb_session_id(req.session_id(), "session_id")?;
            let label = if req.has_label() {
                req.label().map(|s| s.to_string())
            } else {
                None
            };
            ClientRequest::SetSessionCustomLabel { session_id, label }
        }
        fb::ClientRequestPayload::SyncTerminalRequestTable => {
            let req = msg
                .payload_as_sync_terminal_request_table()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "SyncTerminalRequestTable payload is missing",
                    )
                })?;
            let session_id_str = req.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            let session_id = SessionId::new(session_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
            let client_id_str = req.client_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "client_id is missing")
            })?;
            let client_id = ClientId::new(client_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_client_id", e.to_string()))?;
            let mode = match req.mode() {
                fb::AttachMode::Observer => AttachMode::Observer,
                fb::AttachMode::InteractiveController => AttachMode::InteractiveController,
                fb::AttachMode::AgentController => AttachMode::AgentController,
                other => {
                    return Err(crate::ProtocolError::new(
                        "invalid_enum",
                        format!("invalid AttachMode value: {:?}", other.0),
                    ));
                }
            };
            let size = if req.has_size() {
                let fb_size = req
                    .size()
                    .ok_or_else(|| crate::ProtocolError::new("missing_field", "size is missing"))?;
                Some(triage_core::session::SessionSize {
                    rows: fb_size.rows() as usize,
                    cols: fb_size.cols() as usize,
                    pixel_width: fb_size.pixel_width() as usize,
                    pixel_height: fb_size.pixel_height() as usize,
                    dpi: fb_size.dpi() as usize,
                })
            } else {
                None
            };
            ClientRequest::SyncTerminal {
                request: SyncTerminalRequest {
                    session_id,
                    client_id,
                    mode,
                    size,
                    resize_pty: req.resize_pty(),
                    restore_if_exited: req.restore_if_exited(),
                    subscribe: req.subscribe(),
                    known_frame_seq: req.known_frame_seq(),
                },
            }
        }
        fb::ClientRequestPayload::FetchTerminalRowsRequestTable => {
            let req = msg
                .payload_as_fetch_terminal_rows_request_table()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "FetchTerminalRowsRequestTable payload is missing",
                    )
                })?;
            let session_id_str = req.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            let session_id = SessionId::new(session_id_str)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
            ClientRequest::FetchTerminalRows {
                request: FetchTerminalRowsRequest {
                    session_id,
                    start_row: req.start_row(),
                    row_count: req.row_count(),
                },
            }
        }
        fb::ClientRequestPayload::AckTerminalSyncRequestTable => {
            let req = msg
                .payload_as_ack_terminal_sync_request_table()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "AckTerminalSyncRequestTable payload is missing",
                    )
                })?;
            let sub_str = req.subscription_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "subscription_id is missing")
            })?;
            let subscription_id = SubscriptionId::new(sub_str)
                .map_err(|e| crate::ProtocolError::new("invalid_subscription_id", e.to_string()))?;
            ClientRequest::AckTerminalSync {
                subscription_id,
                frame_seq: req.frame_seq(),
            }
        }
        fb::ClientRequestPayload::ChatRegisterProfileRequestTable => {
            let req = msg
                .payload_as_chat_register_profile_request_table()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "ChatRegisterProfileRequestTable payload is missing",
                    )
                })?;
            let actor = parse_chat_actor_spec(req.actor())?;
            let handle = req
                .handle()
                .map(|s| check_fb_str_len(s, CHAT_HANDLE_MAX_LEN * 4, "handle"))
                .transpose()?;
            let role = if req.has_role() {
                req.role()
                    .map(|s| check_fb_str_len(s, CHAT_ROLE_MAX_LEN * 4, "role"))
                    .transpose()?
            } else {
                None
            };
            ClientRequest::ChatRegisterProfile {
                request: ChatRegisterProfileRequest {
                    actor,
                    handle,
                    role,
                },
            }
        }
        fb::ClientRequestPayload::ChatListMembersRequestTable => ClientRequest::ChatListMembers,
        fb::ClientRequestPayload::ChatListChannelsRequestTable => {
            let req = msg
                .payload_as_chat_list_channels_request_table()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "ChatListChannelsRequestTable payload is missing",
                    )
                })?;
            ClientRequest::ChatListChannels {
                request: ChatListChannelsRequest {
                    viewer: parse_chat_actor_spec(req.viewer())?,
                    include_archived: req.include_archived(),
                },
            }
        }
        fb::ClientRequestPayload::ChatCreateChannelRequestTable => {
            let req = msg
                .payload_as_chat_create_channel_request_table()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "ChatCreateChannelRequestTable payload is missing",
                    )
                })?;
            let raw_name = req
                .name()
                .ok_or_else(|| crate::ProtocolError::new("missing_field", "name is missing"))?;
            let name = check_fb_str_len(raw_name, CHAT_CHANNEL_RAW_NAME_MAX_LEN, "name")?;
            let kind = if req.has_kind() {
                Some(try_channel_kind_from_fb(req.kind())?)
            } else {
                None
            };
            let topic = req
                .topic()
                .map(|s| check_fb_str_len(s, CHAT_TOPIC_MAX_LEN * 4, "topic"))
                .transpose()?;
            ClientRequest::ChatCreateChannel {
                request: ChatCreateChannelRequest {
                    name,
                    kind,
                    topic,
                    creator: parse_chat_actor_spec(req.creator())?,
                    member_targets: parse_fb_string_vec(req.member_targets(), "member_targets")?,
                },
            }
        }
        fb::ClientRequestPayload::ChatOpenDmRequestTable => {
            let req = msg.payload_as_chat_open_dm_request_table().ok_or_else(|| {
                crate::ProtocolError::new(
                    "invalid_flatbuffer",
                    "ChatOpenDmRequestTable payload is missing",
                )
            })?;
            ClientRequest::ChatOpenDm {
                request: ChatOpenDmRequest {
                    requester: parse_chat_actor_spec(req.requester())?,
                    targets: parse_fb_string_vec(req.targets(), "targets")?,
                },
            }
        }
        fb::ClientRequestPayload::ChatJoinLeaveChannelRequestTable => {
            let req = msg
                .payload_as_chat_join_leave_channel_request_table()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "ChatJoinLeaveChannelRequestTable payload is missing",
                    )
                })?;
            let channel_id = parse_fb_channel_id(req.channel_id(), "channel_id")?;
            ClientRequest::ChatJoinLeaveChannel {
                request: ChatJoinLeaveChannelRequest {
                    channel_id,
                    actor: parse_chat_actor_spec(req.actor())?,
                    join: req.join(),
                },
            }
        }
        fb::ClientRequestPayload::ChatSendMessageRequestTable => {
            let req = msg
                .payload_as_chat_send_message_request_table()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "ChatSendMessageRequestTable payload is missing",
                    )
                })?;
            let channel_id = parse_fb_channel_id(req.channel_id(), "channel_id")?;
            let raw_body = req
                .body()
                .ok_or_else(|| crate::ProtocolError::new("missing_field", "body is missing"))?;
            let body = check_fb_str_len(raw_body, CHAT_MESSAGE_MAX_BODY_LEN, "body")?;
            ClientRequest::ChatSendMessage {
                request: ChatSendMessageRequest {
                    channel_id,
                    thread_root_id: req.has_thread_root_id().then(|| req.thread_root_id()),
                    also_broadcast_to_channel: req.also_broadcast_to_channel(),
                    sender: parse_chat_actor_spec(req.sender())?,
                    body,
                    mentions: parse_fb_string_vec(req.mentions(), "mentions")?,
                    wake: req.has_wake().then(|| req.wake()),
                },
            }
        }
        fb::ClientRequestPayload::ChatReadMessagesRequestTable => {
            let req = msg
                .payload_as_chat_read_messages_request_table()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "ChatReadMessagesRequestTable payload is missing",
                    )
                })?;
            let channel_id = parse_fb_channel_id(req.channel_id(), "channel_id")?;
            ClientRequest::ChatReadMessages {
                request: ChatReadMessagesRequest {
                    channel_id,
                    thread_root_id: req.has_thread_root_id().then(|| req.thread_root_id()),
                    viewer: parse_chat_actor_spec(req.viewer())?,
                    after_id: req.has_after_id().then(|| req.after_id()),
                    before_id: req.has_before_id().then(|| req.before_id()),
                    unread_only: req.unread_only(),
                    limit: req.has_limit().then(|| req.limit() as usize),
                    mark_read: req.mark_read(),
                },
            }
        }
        fb::ClientRequestPayload::ChatSignalRequestTable => {
            let req = msg.payload_as_chat_signal_request_table().ok_or_else(|| {
                crate::ProtocolError::new(
                    "invalid_flatbuffer",
                    "ChatSignalRequestTable payload is missing",
                )
            })?;
            let channel_id = parse_fb_channel_id(req.channel_id(), "channel_id")?;
            let sig_str = req
                .signal()
                .ok_or_else(|| crate::ProtocolError::new("missing_field", "signal is missing"))?;
            let signal = ChatSignalKind::parse(sig_str)
                .map_err(|e| crate::ProtocolError::new("invalid_signal", e.to_string()))?;
            let note = req
                .note()
                .map(|s| check_fb_str_len(s, CHAT_SIGNAL_NOTE_MAX_LEN * 4, "note"))
                .transpose()?;
            ClientRequest::ChatSignal {
                request: ChatSignalRequest {
                    channel_id,
                    message_id: req.message_id(),
                    actor: parse_chat_actor_spec(req.actor())?,
                    signal,
                    note,
                    remove: req.remove(),
                    exclusive_claim: req.exclusive_claim(),
                },
            }
        }
        fb::ClientRequestPayload::ChatMarkReadRequestTable => {
            let req = msg
                .payload_as_chat_mark_read_request_table()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "ChatMarkReadRequestTable payload is missing",
                    )
                })?;
            let channel_id = parse_fb_channel_id(req.channel_id(), "channel_id")?;
            ClientRequest::ChatMarkRead {
                request: ChatMarkReadRequest {
                    channel_id,
                    viewer: parse_chat_actor_spec(req.viewer())?,
                    last_read_id: req.has_last_read_id().then(|| req.last_read_id()),
                },
            }
        }
        fb::ClientRequestPayload::ChatSearchRequestTable => {
            let req = msg.payload_as_chat_search_request_table().ok_or_else(|| {
                crate::ProtocolError::new(
                    "invalid_flatbuffer",
                    "ChatSearchRequestTable payload is missing",
                )
            })?;
            let channel_id = req
                .channel_id()
                .map(|ch| parse_fb_channel_id(Some(ch), "channel_id"))
                .transpose()?;
            let signal = req
                .signal()
                .map(|raw| {
                    ChatSignalKind::parse(raw)
                        .map_err(|e| crate::ProtocolError::new("invalid_signal", e.to_string()))
                })
                .transpose()?;
            ClientRequest::ChatSearch {
                request: ChatSearchRequest {
                    viewer: parse_chat_actor_spec(req.viewer())?,
                    query: req
                        .query()
                        .map(|s| check_fb_str_len(s, CHAT_SEARCH_QUERY_MAX_LEN, "query"))
                        .transpose()?,
                    channel_id,
                    author: req
                        .author()
                        .map(|s| check_fb_str_len(s, CHAT_TARGET_MAX_LEN, "author"))
                        .transpose()?,
                    mention: req
                        .mention()
                        .map(|s| check_fb_str_len(s, CHAT_TARGET_MAX_LEN, "mention"))
                        .transpose()?,
                    signal,
                    since_ms: req.has_since_ms().then(|| req.since_ms()),
                    limit: req.has_limit().then(|| req.limit() as usize),
                },
            }
        }
        fb::ClientRequestPayload::ListAgentActivityParams => {
            let req = msg.payload_as_list_agent_activity_params().ok_or_else(|| {
                crate::ProtocolError::new(
                    "invalid_flatbuffer",
                    "ListAgentActivityParams payload is missing",
                )
            })?;
            let session_id =
                match req.session_id() {
                    Some(raw) if !raw.is_empty() => Some(SessionId::new(raw).map_err(|e| {
                        crate::ProtocolError::new("invalid_session_id", e.to_string())
                    })?),
                    _ => None,
                };
            ClientRequest::ListAgentActivity {
                request: ListAgentActivityRequest {
                    session_id,
                    limit: req.has_limit().then(|| req.limit() as usize),
                    after_id: req.has_after_id().then(|| req.after_id()),
                },
            }
        }
        fb::ClientRequestPayload::ListAgentTelemetryParams => ClientRequest::ListAgentTelemetry,
        _ => {
            return Err(crate::ProtocolError::new(
                "unsupported_payload",
                "The provided FlatBuffers payload type is not recognized or supported by Triage",
            ));
        }
    };
    Ok(ClientMessage { id, request })
}

pub fn serialize_client_message(msg: &ClientMessage) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let offset = build_client_message(&mut builder, msg);
    builder.finish(offset, None);
    builder.finished_data().to_vec()
}

pub fn build_client_message<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    msg: &ClientMessage,
) -> flatbuffers::WIPOffset<fb::ClientMessage<'a>> {
    let id_str = msg.id.as_ref().map(|v| match v {
        serde_json::Value::String(s) => s.clone(),
        v => v.to_string(),
    });
    let id_val = id_str.as_ref().map(|s| builder.create_string(s));

    let (payload_type, payload_offset) = match &msg.request {
        ClientRequest::Hello { client_id, token } => {
            let client_id_str = client_id
                .as_ref()
                .map(|id| builder.create_string(id.as_str()));
            let token_str = token.as_ref().map(|tok| builder.create_string(tok));
            let req = fb::HelloRequest::create(
                builder,
                &fb::HelloRequestArgs {
                    client_id: client_id_str,
                    token: token_str,
                },
            );
            (fb::ClientRequestPayload::HelloRequest, req.as_union_value())
        }
        ClientRequest::Pair { code, client_id } => {
            let code_str = builder.create_string(code);
            let client_id_str = builder.create_string(client_id.as_str());
            let req = fb::PairRequest::create(
                builder,
                &fb::PairRequestArgs {
                    code: Some(code_str),
                    client_id: Some(client_id_str),
                },
            );
            (fb::ClientRequestPayload::PairRequest, req.as_union_value())
        }
        ClientRequest::PairingChallenge { client_id } => {
            let client_id_str = builder.create_string(client_id.as_str());
            let req = fb::PairingChallengeRequest::create(
                builder,
                &fb::PairingChallengeRequestArgs {
                    client_id: Some(client_id_str),
                },
            );
            (
                fb::ClientRequestPayload::PairingChallengeRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::PairViaTailscale { client_id } => {
            let client_id_str = builder.create_string(client_id.as_str());
            let req = fb::PairViaTailscaleRequest::create(
                builder,
                &fb::PairViaTailscaleRequestArgs {
                    client_id: Some(client_id_str),
                },
            );
            (
                fb::ClientRequestPayload::PairViaTailscaleRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::ListSessions => {
            let req = fb::ListSessionsRequest::create(builder, &fb::ListSessionsRequestArgs {});
            (
                fb::ClientRequestPayload::ListSessionsRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::StartSession { request } => {
            let cmd_str = builder.create_string(&request.command);
            let args_offset = build_fb_string_vec(builder, &request.args);
            let cwd_str = request
                .cwd
                .as_ref()
                .map(|path| builder.create_string(&path.to_string_lossy()));
            let size = fb::SessionSize::new(
                request.size.rows as u32,
                request.size.cols as u32,
                request.size.pixel_width as u32,
                request.size.pixel_height as u32,
                request.size.dpi as u32,
            );
            let parent_session_id = request
                .parent_session_id
                .as_ref()
                .map(|id| builder.create_string(id.as_str()));
            let req = fb::StartSessionRequestTable::create(
                builder,
                &fb::StartSessionRequestTableArgs {
                    command: Some(cmd_str),
                    args: Some(args_offset),
                    cwd: cwd_str,
                    size: Some(&size),
                    parent_session_id,
                    outlive_parent: request.outlive_parent,
                },
            );
            (
                fb::ClientRequestPayload::StartSessionRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::AttachSession { request } => {
            let sess_id_str = builder.create_string(request.session_id.as_str());
            let client_id_str = builder.create_string(request.client_id.as_str());
            let mode = match request.mode {
                AttachMode::Observer => fb::AttachMode::Observer,
                AttachMode::InteractiveController => fb::AttachMode::InteractiveController,
                AttachMode::AgentController => fb::AttachMode::AgentController,
            };
            let req = fb::AttachSessionRequestTable::create(
                builder,
                &fb::AttachSessionRequestTableArgs {
                    session_id: Some(sess_id_str),
                    client_id: Some(client_id_str),
                    mode,
                    history_bytes: request.history_bytes.unwrap_or(0),
                },
            );
            (
                fb::ClientRequestPayload::AttachSessionRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::SubscribeSessionEvents { request } => {
            let sess_id_str = builder.create_string(request.session_id.as_str());
            let req = fb::SubscribeSessionEventsRequestTable::create(
                builder,
                &fb::SubscribeSessionEventsRequestTableArgs {
                    session_id: Some(sess_id_str),
                    after_event_seq: request.after_event_seq.unwrap_or(0),
                },
            );
            (
                fb::ClientRequestPayload::SubscribeSessionEventsRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::AcquireInputLease { request } => {
            let sess_id_str = builder.create_string(request.session_id.as_str());
            let client_id_str = builder.create_string(request.client_id.as_str());
            let kind = match request.kind {
                InputControllerKind::Interactive => fb::InputControllerKind::Interactive,
                InputControllerKind::Agent => fb::InputControllerKind::Agent,
            };
            let req = fb::AcquireInputLeaseRequest::create(
                builder,
                &fb::AcquireInputLeaseRequestArgs {
                    session_id: Some(sess_id_str),
                    client_id: Some(client_id_str),
                    kind,
                },
            );
            (
                fb::ClientRequestPayload::AcquireInputLeaseRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::ReleaseInputLease {
            session_id,
            client_id,
        } => {
            let sess_id_str = builder.create_string(session_id.as_str());
            let client_id_str = builder.create_string(client_id.as_str());
            let req = fb::ReleaseInputLeaseRequest::create(
                builder,
                &fb::ReleaseInputLeaseRequestArgs {
                    session_id: Some(sess_id_str),
                    client_id: Some(client_id_str),
                },
            );
            (
                fb::ClientRequestPayload::ReleaseInputLeaseRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::WriteInput { request } => {
            let sess_id_str = builder.create_string(request.session_id.as_str());
            let client_id_str = builder.create_string(request.client_id.as_str());
            let bytes_offset = builder.create_vector(&request.bytes);
            let req = fb::WriteInputRequestTable::create(
                builder,
                &fb::WriteInputRequestTableArgs {
                    session_id: Some(sess_id_str),
                    client_id: Some(client_id_str),
                    bytes: Some(bytes_offset),
                },
            );
            (
                fb::ClientRequestPayload::WriteInputRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::ResizeSession { request } => {
            let sess_id_str = builder.create_string(request.session_id.as_str());
            let size = fb::SessionSize::new(
                request.size.rows as u32,
                request.size.cols as u32,
                request.size.pixel_width as u32,
                request.size.pixel_height as u32,
                request.size.dpi as u32,
            );
            let req = fb::ResizeSessionRequestTable::create(
                builder,
                &fb::ResizeSessionRequestTableArgs {
                    session_id: Some(sess_id_str),
                    size: Some(&size),
                },
            );
            (
                fb::ClientRequestPayload::ResizeSessionRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::RestoreSession { request } => {
            let sess_id_str = builder.create_string(request.session_id.as_str());
            let size = fb::SessionSize::new(
                request.size.rows as u32,
                request.size.cols as u32,
                request.size.pixel_width as u32,
                request.size.pixel_height as u32,
                request.size.dpi as u32,
            );
            let req = fb::RestoreSessionRequestTable::create(
                builder,
                &fb::RestoreSessionRequestTableArgs {
                    session_id: Some(sess_id_str),
                    size: Some(&size),
                },
            );
            (
                fb::ClientRequestPayload::RestoreSessionRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::SnapshotSession { session_id } => {
            let sess_id_str = builder.create_string(session_id.as_str());
            let req = fb::SnapshotSessionRequest::create(
                builder,
                &fb::SnapshotSessionRequestArgs {
                    session_id: Some(sess_id_str),
                },
            );
            (
                fb::ClientRequestPayload::SnapshotSessionRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::StyledRows { request } => {
            let sess_id_str = builder.create_string(request.session_id.as_str());
            let req = fb::StyledRowsRequestTable::create(
                builder,
                &fb::StyledRowsRequestTableArgs {
                    session_id: Some(sess_id_str),
                    start: request.start as u32,
                    end: request.end as u32,
                },
            );
            (
                fb::ClientRequestPayload::StyledRowsRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::ShutdownSession { session_id } => {
            let sess_id_str = builder.create_string(session_id.as_str());
            let req = fb::ShutdownSessionRequest::create(
                builder,
                &fb::ShutdownSessionRequestArgs {
                    session_id: Some(sess_id_str),
                },
            );
            (
                fb::ClientRequestPayload::ShutdownSessionRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::ListSessionSnippets => {
            let req = fb::ListSessionSnippetsRequest::create(
                builder,
                &fb::ListSessionSnippetsRequestArgs {},
            );
            (
                fb::ClientRequestPayload::ListSessionSnippetsRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::ListSessionContexts => {
            let req = fb::ListSessionContextsRequest::create(
                builder,
                &fb::ListSessionContextsRequestArgs {},
            );
            (
                fb::ClientRequestPayload::ListSessionContextsRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::GetSessionJudgePolicy { session_id } => {
            let sess_id_str = builder.create_string(session_id.as_str());
            let req = fb::GetSessionJudgePolicyRequest::create(
                builder,
                &fb::GetSessionJudgePolicyRequestArgs {
                    session_id: Some(sess_id_str),
                },
            );
            (
                fb::ClientRequestPayload::GetSessionJudgePolicyRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::SetSessionJudgePolicy {
            session_id,
            enabled,
        } => {
            let sess_id_str = builder.create_string(session_id.as_str());
            let req = fb::SetSessionJudgePolicyRequest::create(
                builder,
                &fb::SetSessionJudgePolicyRequestArgs {
                    session_id: Some(sess_id_str),
                    has_enabled: enabled.is_some(),
                    enabled: enabled.unwrap_or(false),
                },
            );
            (
                fb::ClientRequestPayload::SetSessionJudgePolicyRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::ListSessionJudgePolicies => {
            let req = fb::ListSessionJudgePoliciesRequest::create(
                builder,
                &fb::ListSessionJudgePoliciesRequestArgs {},
            );
            (
                fb::ClientRequestPayload::ListSessionJudgePoliciesRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::GetJudgeHookStatus { workspace_path } => {
            let ws_str = workspace_path.as_ref().map(|s| builder.create_string(s));
            let req = fb::GetJudgeHookStatusRequest::create(
                builder,
                &fb::GetJudgeHookStatusRequestArgs {
                    workspace_path: ws_str,
                },
            );
            (
                fb::ClientRequestPayload::GetJudgeHookStatusRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::ConfigureJudgeHook {
            workspace_path,
            enabled,
        } => {
            let ws_str = workspace_path.as_ref().map(|s| builder.create_string(s));
            let req = fb::ConfigureJudgeHookRequest::create(
                builder,
                &fb::ConfigureJudgeHookRequestArgs {
                    workspace_path: ws_str,
                    enabled: *enabled,
                },
            );
            (
                fb::ClientRequestPayload::ConfigureJudgeHookRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::GetJudgeHistory => {
            let req =
                fb::GetJudgeHistoryRequest::create(builder, &fb::GetJudgeHistoryRequestArgs {});
            (
                fb::ClientRequestPayload::GetJudgeHistoryRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::GetJudgeRules => {
            let req = fb::GetJudgeRulesRequest::create(builder, &fb::GetJudgeRulesRequestArgs {});
            (
                fb::ClientRequestPayload::GetJudgeRulesRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::AddJudgeAllowCommand { command } => {
            let cmd_str = builder.create_string(command);
            let req = fb::AddJudgeAllowCommandRequest::create(
                builder,
                &fb::AddJudgeAllowCommandRequestArgs {
                    command: Some(cmd_str),
                },
            );
            (
                fb::ClientRequestPayload::AddJudgeAllowCommandRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::RemoveJudgeAllowCommand { command } => {
            let cmd_str = builder.create_string(command);
            let req = fb::RemoveJudgeAllowCommandRequest::create(
                builder,
                &fb::RemoveJudgeAllowCommandRequestArgs {
                    command: Some(cmd_str),
                },
            );
            (
                fb::ClientRequestPayload::RemoveJudgeAllowCommandRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::AddJudgeDenySubstring { substring } => {
            let sub_str = builder.create_string(substring);
            let req = fb::AddJudgeDenySubstringRequest::create(
                builder,
                &fb::AddJudgeDenySubstringRequestArgs {
                    substring: Some(sub_str),
                },
            );
            (
                fb::ClientRequestPayload::AddJudgeDenySubstringRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::RemoveJudgeDenySubstring { substring } => {
            let sub_str = builder.create_string(substring);
            let req = fb::RemoveJudgeDenySubstringRequest::create(
                builder,
                &fb::RemoveJudgeDenySubstringRequestArgs {
                    substring: Some(sub_str),
                },
            );
            (
                fb::ClientRequestPayload::RemoveJudgeDenySubstringRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::GetRailLayout => {
            let req = fb::GetRailLayoutRequest::create(builder, &fb::GetRailLayoutRequestArgs {});
            (
                fb::ClientRequestPayload::GetRailLayoutRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::GetDaemonStats => {
            let req = fb::GetDaemonStatsRequest::create(builder, &fb::GetDaemonStatsRequestArgs {});
            (
                fb::ClientRequestPayload::GetDaemonStatsRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::SetRailPins {
            group_keys,
            session_ids,
        } => {
            let gk_vec = build_fb_string_vec(builder, group_keys);
            let sid_vec = build_fb_string_vec(builder, session_ids);
            let req = fb::SetRailPinsRequest::create(
                builder,
                &fb::SetRailPinsRequestArgs {
                    group_keys: Some(gk_vec),
                    session_ids: Some(sid_vec),
                },
            );
            (
                fb::ClientRequestPayload::SetRailPinsRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::SetSessionCustomLabel { session_id, label } => {
            let sid_str = builder.create_string(session_id.as_str());
            let label_str = label.as_ref().map(|s| builder.create_string(s));
            let req = fb::SetSessionCustomLabelRequest::create(
                builder,
                &fb::SetSessionCustomLabelRequestArgs {
                    session_id: Some(sid_str),
                    label: label_str,
                    has_label: label.is_some(),
                },
            );
            (
                fb::ClientRequestPayload::SetSessionCustomLabelRequest,
                req.as_union_value(),
            )
        }
        ClientRequest::SyncTerminal { request } => {
            let sid_str = builder.create_string(request.session_id.as_str());
            let cid_str = builder.create_string(request.client_id.as_str());
            let mode = match request.mode {
                AttachMode::Observer => fb::AttachMode::Observer,
                AttachMode::InteractiveController => fb::AttachMode::InteractiveController,
                AttachMode::AgentController => fb::AttachMode::AgentController,
            };
            let fb_size = request.size.as_ref().map(|sz| {
                fb::SessionSize::new(
                    sz.rows as u32,
                    sz.cols as u32,
                    sz.pixel_width as u32,
                    sz.pixel_height as u32,
                    sz.dpi as u32,
                )
            });
            let req = fb::SyncTerminalRequestTable::create(
                builder,
                &fb::SyncTerminalRequestTableArgs {
                    session_id: Some(sid_str),
                    client_id: Some(cid_str),
                    mode,
                    size: fb_size.as_ref(),
                    has_size: request.size.is_some(),
                    resize_pty: request.resize_pty,
                    restore_if_exited: request.restore_if_exited,
                    subscribe: request.subscribe,
                    known_frame_seq: request.known_frame_seq,
                },
            );
            (
                fb::ClientRequestPayload::SyncTerminalRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::FetchTerminalRows { request } => {
            let sid_str = builder.create_string(request.session_id.as_str());
            let req = fb::FetchTerminalRowsRequestTable::create(
                builder,
                &fb::FetchTerminalRowsRequestTableArgs {
                    session_id: Some(sid_str),
                    start_row: request.start_row,
                    row_count: request.row_count,
                },
            );
            (
                fb::ClientRequestPayload::FetchTerminalRowsRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::AckTerminalSync {
            subscription_id,
            frame_seq,
        } => {
            let sub_str = builder.create_string(subscription_id.as_str());
            let req = fb::AckTerminalSyncRequestTable::create(
                builder,
                &fb::AckTerminalSyncRequestTableArgs {
                    subscription_id: Some(sub_str),
                    frame_seq: *frame_seq,
                },
            );
            (
                fb::ClientRequestPayload::AckTerminalSyncRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::ChatRegisterProfile { request } => {
            let actor = build_chat_actor_spec(builder, &request.actor);
            let handle = request.handle.as_ref().map(|s| builder.create_string(s));
            let role = request.role.as_ref().map(|s| builder.create_string(s));
            let req = fb::ChatRegisterProfileRequestTable::create(
                builder,
                &fb::ChatRegisterProfileRequestTableArgs {
                    actor: Some(actor),
                    handle,
                    role,
                    has_role: request.role.is_some(),
                },
            );
            (
                fb::ClientRequestPayload::ChatRegisterProfileRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::ChatListMembers => {
            let req = fb::ChatListMembersRequestTable::create(
                builder,
                &fb::ChatListMembersRequestTableArgs {},
            );
            (
                fb::ClientRequestPayload::ChatListMembersRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::ChatListChannels { request } => {
            let viewer = build_chat_actor_spec(builder, &request.viewer);
            let req = fb::ChatListChannelsRequestTable::create(
                builder,
                &fb::ChatListChannelsRequestTableArgs {
                    viewer: Some(viewer),
                    include_archived: request.include_archived,
                },
            );
            (
                fb::ClientRequestPayload::ChatListChannelsRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::ChatCreateChannel { request } => {
            let name = builder.create_string(&request.name);
            let topic = request.topic.as_ref().map(|s| builder.create_string(s));
            let creator = build_chat_actor_spec(builder, &request.creator);
            let member_targets = build_fb_string_vec(builder, &request.member_targets);
            let req = fb::ChatCreateChannelRequestTable::create(
                builder,
                &fb::ChatCreateChannelRequestTableArgs {
                    name: Some(name),
                    has_kind: request.kind.is_some(),
                    kind: request
                        .kind
                        .map(channel_kind_to_fb)
                        .unwrap_or(fb::ChatChannelKind::Public),
                    topic,
                    creator: Some(creator),
                    member_targets: Some(member_targets),
                },
            );
            (
                fb::ClientRequestPayload::ChatCreateChannelRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::ChatOpenDm { request } => {
            let requester = build_chat_actor_spec(builder, &request.requester);
            let targets = build_fb_string_vec(builder, &request.targets);
            let req = fb::ChatOpenDmRequestTable::create(
                builder,
                &fb::ChatOpenDmRequestTableArgs {
                    requester: Some(requester),
                    targets: Some(targets),
                },
            );
            (
                fb::ClientRequestPayload::ChatOpenDmRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::ChatJoinLeaveChannel { request } => {
            let channel_id = builder.create_string(request.channel_id.as_str());
            let actor = build_chat_actor_spec(builder, &request.actor);
            let req = fb::ChatJoinLeaveChannelRequestTable::create(
                builder,
                &fb::ChatJoinLeaveChannelRequestTableArgs {
                    channel_id: Some(channel_id),
                    actor: Some(actor),
                    join: request.join,
                },
            );
            (
                fb::ClientRequestPayload::ChatJoinLeaveChannelRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::ChatSendMessage { request } => {
            let channel_id = builder.create_string(request.channel_id.as_str());
            let sender = build_chat_actor_spec(builder, &request.sender);
            let body = builder.create_string(&request.body);
            let mentions = build_fb_string_vec(builder, &request.mentions);
            let req = fb::ChatSendMessageRequestTable::create(
                builder,
                &fb::ChatSendMessageRequestTableArgs {
                    channel_id: Some(channel_id),
                    has_thread_root_id: request.thread_root_id.is_some(),
                    thread_root_id: request.thread_root_id.unwrap_or(0),
                    also_broadcast_to_channel: request.also_broadcast_to_channel,
                    sender: Some(sender),
                    body: Some(body),
                    mentions: Some(mentions),
                    has_wake: request.wake.is_some(),
                    wake: request.wake.unwrap_or(false),
                },
            );
            (
                fb::ClientRequestPayload::ChatSendMessageRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::ChatReadMessages { request } => {
            let channel_id = builder.create_string(request.channel_id.as_str());
            let viewer = build_chat_actor_spec(builder, &request.viewer);
            let req = fb::ChatReadMessagesRequestTable::create(
                builder,
                &fb::ChatReadMessagesRequestTableArgs {
                    channel_id: Some(channel_id),
                    has_thread_root_id: request.thread_root_id.is_some(),
                    thread_root_id: request.thread_root_id.unwrap_or(0),
                    viewer: Some(viewer),
                    has_after_id: request.after_id.is_some(),
                    after_id: request.after_id.unwrap_or(0),
                    has_before_id: request.before_id.is_some(),
                    before_id: request.before_id.unwrap_or(0),
                    unread_only: request.unread_only,
                    has_limit: request.limit.is_some(),
                    limit: request.limit.unwrap_or(0).min(u32::MAX as usize) as u32,
                    mark_read: request.mark_read,
                },
            );
            (
                fb::ClientRequestPayload::ChatReadMessagesRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::ChatSignal { request } => {
            let channel_id = builder.create_string(request.channel_id.as_str());
            let actor = build_chat_actor_spec(builder, &request.actor);
            let signal = builder.create_string(request.signal.as_str());
            let note = request.note.as_ref().map(|s| builder.create_string(s));
            let req = fb::ChatSignalRequestTable::create(
                builder,
                &fb::ChatSignalRequestTableArgs {
                    channel_id: Some(channel_id),
                    message_id: request.message_id,
                    actor: Some(actor),
                    signal: Some(signal),
                    note,
                    remove: request.remove,
                    exclusive_claim: request.exclusive_claim,
                },
            );
            (
                fb::ClientRequestPayload::ChatSignalRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::ChatMarkRead { request } => {
            let channel_id = builder.create_string(request.channel_id.as_str());
            let viewer = build_chat_actor_spec(builder, &request.viewer);
            let req = fb::ChatMarkReadRequestTable::create(
                builder,
                &fb::ChatMarkReadRequestTableArgs {
                    channel_id: Some(channel_id),
                    viewer: Some(viewer),
                    has_last_read_id: request.last_read_id.is_some(),
                    last_read_id: request.last_read_id.unwrap_or(0),
                },
            );
            (
                fb::ClientRequestPayload::ChatMarkReadRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::ChatSearch { request } => {
            let query = request.query.as_ref().map(|s| builder.create_string(s));
            let channel_id = request
                .channel_id
                .as_ref()
                .map(|c| builder.create_string(c.as_str()));
            let author = request.author.as_ref().map(|s| builder.create_string(s));
            let mention = request.mention.as_ref().map(|s| builder.create_string(s));
            let signal = request
                .signal
                .as_ref()
                .map(|s| builder.create_string(s.as_str()));
            let viewer = build_chat_actor_spec(builder, &request.viewer);
            let req = fb::ChatSearchRequestTable::create(
                builder,
                &fb::ChatSearchRequestTableArgs {
                    query,
                    channel_id,
                    author,
                    mention,
                    signal,
                    has_since_ms: request.since_ms.is_some(),
                    since_ms: request.since_ms.unwrap_or(0),
                    has_limit: request.limit.is_some(),
                    limit: request.limit.unwrap_or(0).min(u32::MAX as usize) as u32,
                    viewer: Some(viewer),
                },
            );
            (
                fb::ClientRequestPayload::ChatSearchRequestTable,
                req.as_union_value(),
            )
        }
        ClientRequest::ListAgentActivity { request } => {
            let session_id = request
                .session_id
                .as_ref()
                .map(|id| builder.create_string(id.as_str()));
            let req = fb::ListAgentActivityParams::create(
                builder,
                &fb::ListAgentActivityParamsArgs {
                    session_id,
                    has_limit: request.limit.is_some(),
                    limit: request.limit.unwrap_or(0).min(u32::MAX as usize) as u32,
                    has_after_id: request.after_id.is_some(),
                    after_id: request.after_id.unwrap_or(0),
                },
            );
            (
                fb::ClientRequestPayload::ListAgentActivityParams,
                req.as_union_value(),
            )
        }
        ClientRequest::ListAgentTelemetry => {
            let req =
                fb::ListAgentTelemetryParams::create(builder, &fb::ListAgentTelemetryParamsArgs {});
            (
                fb::ClientRequestPayload::ListAgentTelemetryParams,
                req.as_union_value(),
            )
        }
    };

    fb::ClientMessage::create(
        builder,
        &fb::ClientMessageArgs {
            id: id_val,
            payload_type,
            payload: Some(payload_offset),
        },
    )
}

pub fn serialize_server_message(msg: &ServerMessage) -> Vec<u8> {
    let mut builder = FlatBufferBuilder::new();
    let offset = build_server_message(&mut builder, msg);
    builder.finish(offset, None);
    builder.finished_data().to_vec()
}

pub fn build_server_message<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    msg: &ServerMessage,
) -> flatbuffers::WIPOffset<fb::ServerMessage<'a>> {
    let (payload_type, payload_offset) = match msg {
        ServerMessage::Response { id, result } => {
            let id_str = id.as_ref().map(|v| match v {
                serde_json::Value::String(s) => s.clone(),
                v => v.to_string(),
            });
            let id_val = id_str.as_ref().map(|s| builder.create_string(s));

            let (res_type, res_offset) = match result {
                ServerResult::Unit => {
                    let r = fb::UnitResult::create(builder, &fb::UnitResultArgs {});
                    (fb::ServerResultPayload::UnitResult, r.as_union_value())
                }
                ServerResult::Hello {
                    protocol_version,
                    authenticated,
                    server_version,
                    update_available,
                    latest_version,
                    disk_free_bytes,
                    disk_total_bytes,
                    tailscale_pairing_available,
                    cpu_percent,
                    battery_percent,
                    battery_state,
                } => {
                    let pv = builder.create_string(protocol_version);
                    let sv = builder.create_string(server_version);
                    let lv = latest_version.as_ref().map(|s| builder.create_string(s));
                    let r = fb::HelloResult::create(
                        builder,
                        &fb::HelloResultArgs {
                            protocol_version: Some(pv),
                            authenticated: *authenticated,
                            server_version: Some(sv),
                            update_available: *update_available,
                            latest_version: lv,
                            disk_free_bytes: *disk_free_bytes,
                            disk_total_bytes: *disk_total_bytes,
                            tailscale_pairing_available: *tailscale_pairing_available,
                            cpu_percent: percent_to_wire(*cpu_percent),
                            battery_percent: percent_to_wire(*battery_percent),
                            battery_state: battery_state_to_fb(*battery_state),
                        },
                    );
                    (fb::ServerResultPayload::HelloResult, r.as_union_value())
                }
                ServerResult::Paired { token } => {
                    let tok = builder.create_string(token);
                    let r = fb::PairedResult::create(
                        builder,
                        &fb::PairedResultArgs { token: Some(tok) },
                    );
                    (fb::ServerResultPayload::PairedResult, r.as_union_value())
                }
                ServerResult::PairingChallenge {
                    device_code,
                    expires_at,
                } => {
                    let device_code = builder.create_string(device_code);
                    let r = fb::PairingChallengeResult::create(
                        builder,
                        &fb::PairingChallengeResultArgs {
                            device_code: Some(device_code),
                            expires_at: *expires_at,
                        },
                    );
                    (
                        fb::ServerResultPayload::PairingChallengeResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::SessionIds { session_ids } => {
                    let mut sids = Vec::new();
                    for s in session_ids {
                        sids.push(builder.create_string(s.as_str()));
                    }
                    let sids_vec = builder.create_vector(&sids);
                    let r = fb::SessionIdsResult::create(
                        builder,
                        &fb::SessionIdsResultArgs {
                            session_ids: Some(sids_vec),
                        },
                    );
                    (
                        fb::ServerResultPayload::SessionIdsResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::SessionId { session_id } => {
                    let sid = builder.create_string(session_id.as_str());
                    let r = fb::SessionIdResult::create(
                        builder,
                        &fb::SessionIdResultArgs {
                            session_id: Some(sid),
                        },
                    );
                    (fb::ServerResultPayload::SessionIdResult, r.as_union_value())
                }
                ServerResult::AttachSession { response } => {
                    let resp = triage_core::flatbuffers_proto::build_attach_session_response(
                        builder, response,
                    );
                    let r = fb::AttachSessionResult::create(
                        builder,
                        &fb::AttachSessionResultArgs {
                            response: Some(resp),
                        },
                    );
                    (
                        fb::ServerResultPayload::AttachSessionResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::Subscribed { subscription_id } => {
                    let sub = builder.create_string(subscription_id.as_str());
                    let r = fb::SubscribedResult::create(
                        builder,
                        &fb::SubscribedResultArgs {
                            subscription_id: Some(sub),
                        },
                    );
                    (
                        fb::ServerResultPayload::SubscribedResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::LeaseChange { change } => {
                    let chg = triage_core::flatbuffers_proto::build_lease_change(builder, change);
                    let r = fb::LeaseChangeResult::create(
                        builder,
                        &fb::LeaseChangeResultArgs { change: Some(chg) },
                    );
                    (
                        fb::ServerResultPayload::LeaseChangeResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::SessionSnapshot { snapshot } => {
                    let snap =
                        triage_core::flatbuffers_proto::build_session_snapshot(builder, snapshot);
                    let r = fb::SessionSnapshotResult::create(
                        builder,
                        &fb::SessionSnapshotResultArgs {
                            snapshot: Some(snap),
                        },
                    );
                    (
                        fb::ServerResultPayload::SessionSnapshotResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::StyledRows { response } => {
                    let resp = triage_core::flatbuffers_proto::build_styled_rows_response(
                        builder, response,
                    );
                    let r = fb::StyledRowsResult::create(
                        builder,
                        &fb::StyledRowsResultArgs {
                            response: Some(resp),
                        },
                    );
                    (
                        fb::ServerResultPayload::StyledRowsResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::CompletedSession { completed } => {
                    let comp =
                        triage_core::flatbuffers_proto::build_completed_session(builder, completed);
                    let r = fb::CompletedSessionResult::create(
                        builder,
                        &fb::CompletedSessionResultArgs {
                            completed: Some(comp),
                        },
                    );
                    (
                        fb::ServerResultPayload::CompletedSessionResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::SessionSnippets { entries } => {
                    let mut entry_offsets = Vec::with_capacity(entries.len());
                    for entry in entries {
                        let sid = builder.create_string(entry.session_id.as_str());
                        let snip = entry.snippet.as_ref().map(|s| builder.create_string(s));
                        let det = entry.detail.as_ref().map(|s| builder.create_string(s));
                        entry_offsets.push(fb::SessionSnippetEntry::create(
                            builder,
                            &fb::SessionSnippetEntryArgs {
                                session_id: Some(sid),
                                snippet: snip,
                                detail: det,
                            },
                        ));
                    }
                    let entries_vec = builder.create_vector(&entry_offsets);
                    let r = fb::SessionSnippetsResult::create(
                        builder,
                        &fb::SessionSnippetsResultArgs {
                            entries: Some(entries_vec),
                        },
                    );
                    (
                        fb::ServerResultPayload::SessionSnippetsResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::SessionContexts { entries } => {
                    let mut entry_offsets = Vec::with_capacity(entries.len());
                    for entry in entries {
                        let sid = builder.create_string(entry.session_id.as_str());
                        let cwd = entry
                            .current_working_directory
                            .as_ref()
                            .map(|s| builder.create_string(s));
                        let repo = entry
                            .repository_root
                            .as_ref()
                            .map(|s| builder.create_string(s));
                        let wt = entry
                            .worktree_root
                            .as_ref()
                            .map(|s| builder.create_string(s));
                        let branch = entry.branch.as_ref().map(|s| builder.create_string(s));
                        entry_offsets.push(fb::SessionContextEntry::create(
                            builder,
                            &fb::SessionContextEntryArgs {
                                session_id: Some(sid),
                                current_working_directory: cwd,
                                repository_root: repo,
                                worktree_root: wt,
                                branch,
                                last_activity_ms: entry.last_activity_ms,
                                last_input_ms: entry.last_input_ms,
                            },
                        ));
                    }
                    let entries_vec = builder.create_vector(&entry_offsets);
                    let r = fb::SessionContextsResult::create(
                        builder,
                        &fb::SessionContextsResultArgs {
                            entries: Some(entries_vec),
                        },
                    );
                    (
                        fb::ServerResultPayload::SessionContextsResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::SessionJudgePolicy { session_id, policy } => {
                    let sid = builder.create_string(session_id.as_str());
                    let r = fb::SessionJudgePolicyResult::create(
                        builder,
                        &fb::SessionJudgePolicyResultArgs {
                            session_id: Some(sid),
                            has_pinned: policy.explicit.is_some(),
                            pinned: policy.explicit.unwrap_or(false),
                            effective: policy.effective,
                        },
                    );
                    (
                        fb::ServerResultPayload::SessionJudgePolicyResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::SessionJudgePolicies { entries } => {
                    let mut entry_offsets = Vec::with_capacity(entries.len());
                    for entry in entries {
                        let sid = builder.create_string(entry.session_id.as_str());
                        entry_offsets.push(fb::SessionJudgePolicyResult::create(
                            builder,
                            &fb::SessionJudgePolicyResultArgs {
                                session_id: Some(sid),
                                has_pinned: entry.policy.explicit.is_some(),
                                pinned: entry.policy.explicit.unwrap_or(false),
                                effective: entry.policy.effective,
                            },
                        ));
                    }
                    let entries_vec = builder.create_vector(&entry_offsets);
                    let r = fb::SessionJudgePoliciesResult::create(
                        builder,
                        &fb::SessionJudgePoliciesResultArgs {
                            entries: Some(entries_vec),
                        },
                    );
                    (
                        fb::ServerResultPayload::SessionJudgePoliciesResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::JudgeHookStatus { status } => {
                    let path_str = builder.create_string(&status.path);
                    let r = fb::JudgeHookStatusResult::create(
                        builder,
                        &fb::JudgeHookStatusResultArgs {
                            path: Some(path_str),
                            exists: status.exists,
                            enabled: status.enabled,
                            shim_installed: status.shim_installed,
                        },
                    );
                    (
                        fb::ServerResultPayload::JudgeHookStatusResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::JudgeHistory { records } => {
                    let mut record_offsets = Vec::with_capacity(records.len());
                    for record in records {
                        let ts = builder.create_string(&record.timestamp);
                        let sid = builder.create_string(record.session_id.as_str());
                        let tool = builder.create_string(&record.tool_name);
                        let cmd = record
                            .command_line
                            .as_ref()
                            .map(|s| builder.create_string(s));
                        let dec = builder.create_string(record.decision.as_hook_str());
                        let src = builder.create_string(record.source.as_str());
                        let rsn = builder.create_string(&record.reason);
                        record_offsets.push(fb::JudgeRecordEntry::create(
                            builder,
                            &fb::JudgeRecordEntryArgs {
                                timestamp: Some(ts),
                                session_id: Some(sid),
                                tool_name: Some(tool),
                                command_line: cmd,
                                decision: Some(dec),
                                source: Some(src),
                                reason: Some(rsn),
                            },
                        ));
                    }
                    let records_vec = builder.create_vector(&record_offsets);
                    let r = fb::JudgeHistoryResult::create(
                        builder,
                        &fb::JudgeHistoryResultArgs {
                            records: Some(records_vec),
                        },
                    );
                    (
                        fb::ServerResultPayload::JudgeHistoryResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::JudgeRules { rules } => {
                    fn create_fb_string_vec<'b>(
                        strings: &[String],
                        builder: &mut FlatBufferBuilder<'b>,
                    ) -> flatbuffers::WIPOffset<
                        flatbuffers::Vector<'b, flatbuffers::ForwardsUOffset<&'b str>>,
                    > {
                        let offsets: Vec<flatbuffers::WIPOffset<&str>> =
                            strings.iter().map(|s| builder.create_string(s)).collect();
                        builder.create_vector(&offsets)
                    }

                    let builtin_allows_vec =
                        create_fb_string_vec(&rules.builtin_allow_commands, builder);
                    let custom_allows_vec =
                        create_fb_string_vec(&rules.custom_allow_commands, builder);
                    let builtin_denies_vec =
                        create_fb_string_vec(&rules.builtin_deny_substrings, builder);
                    let custom_denies_vec =
                        create_fb_string_vec(&rules.custom_deny_substrings, builder);

                    let r = fb::JudgeRulesResult::create(
                        builder,
                        &fb::JudgeRulesResultArgs {
                            builtin_allow_commands: Some(builtin_allows_vec),
                            custom_allow_commands: Some(custom_allows_vec),
                            builtin_deny_substrings: Some(builtin_denies_vec),
                            custom_deny_substrings: Some(custom_denies_vec),
                        },
                    );
                    (
                        fb::ServerResultPayload::JudgeRulesResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::RailLayout {
                    group_keys,
                    session_ids,
                    custom_labels,
                } => {
                    let gk_offsets: Vec<_> = group_keys
                        .iter()
                        .map(|s| builder.create_string(s))
                        .collect();
                    let gk_vec = builder.create_vector(&gk_offsets);
                    let sid_offsets: Vec<_> = session_ids
                        .iter()
                        .map(|s| builder.create_string(s))
                        .collect();
                    let sid_vec = builder.create_vector(&sid_offsets);
                    let mut sorted_labels: Vec<_> = custom_labels.iter().collect();
                    sorted_labels.sort_by(|a, b| a.0.cmp(b.0));
                    let mut cl_offsets = Vec::with_capacity(sorted_labels.len());
                    for (sid, label) in sorted_labels {
                        let sid_str = builder.create_string(sid);
                        let label_str = builder.create_string(label);
                        cl_offsets.push(fb::CustomLabelEntry::create(
                            builder,
                            &fb::CustomLabelEntryArgs {
                                session_id: Some(sid_str),
                                label: Some(label_str),
                            },
                        ));
                    }
                    let cl_vec = builder.create_vector(&cl_offsets);
                    let r = fb::RailLayoutResult::create(
                        builder,
                        &fb::RailLayoutResultArgs {
                            group_keys: Some(gk_vec),
                            session_ids: Some(sid_vec),
                            custom_labels: Some(cl_vec),
                        },
                    );
                    (
                        fb::ServerResultPayload::RailLayoutResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::DaemonStats {
                    disk_free_bytes,
                    disk_total_bytes,
                    cpu_percent,
                    battery_percent,
                    battery_state,
                } => {
                    let r = fb::DaemonStatsResult::create(
                        builder,
                        &fb::DaemonStatsResultArgs {
                            disk_free_bytes: *disk_free_bytes,
                            disk_total_bytes: *disk_total_bytes,
                            cpu_percent: percent_to_wire(*cpu_percent),
                            battery_percent: percent_to_wire(*battery_percent),
                            battery_state: battery_state_to_fb(*battery_state),
                        },
                    );
                    (
                        fb::ServerResultPayload::DaemonStatsResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::SyncTerminal { response } => {
                    let r = triage_core::flatbuffers_proto::build_sync_terminal_result(
                        builder, response,
                    );
                    (
                        fb::ServerResultPayload::SyncTerminalResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::FetchTerminalRows { response } => {
                    let r = triage_core::flatbuffers_proto::build_fetch_terminal_rows_result(
                        builder, response,
                    );
                    (
                        fb::ServerResultPayload::FetchTerminalRowsResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::ChatMemberProfile { profile } => {
                    let profile = build_chat_member_profile(builder, profile);
                    let r = fb::ChatMemberProfileResult::create(
                        builder,
                        &fb::ChatMemberProfileResultArgs {
                            profile: Some(profile),
                        },
                    );
                    (
                        fb::ServerResultPayload::ChatMemberProfileResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::ChatMembers { members } => {
                    let offsets: Vec<_> = members
                        .iter()
                        .map(|m| build_chat_member_profile(builder, m))
                        .collect();
                    let vec = builder.create_vector(&offsets);
                    let r = fb::ChatMembersResult::create(
                        builder,
                        &fb::ChatMembersResultArgs { members: Some(vec) },
                    );
                    (
                        fb::ServerResultPayload::ChatMembersResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::ChatChannels { channels } => {
                    let offsets: Vec<_> = channels
                        .iter()
                        .map(|c| build_chat_channel(builder, c))
                        .collect();
                    let vec = builder.create_vector(&offsets);
                    let r = fb::ChatChannelsResult::create(
                        builder,
                        &fb::ChatChannelsResultArgs {
                            channels: Some(vec),
                        },
                    );
                    (
                        fb::ServerResultPayload::ChatChannelsResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::ChatChannel { channel } => {
                    let channel = build_chat_channel(builder, channel);
                    let r = fb::ChatChannelResult::create(
                        builder,
                        &fb::ChatChannelResultArgs {
                            channel: Some(channel),
                        },
                    );
                    (
                        fb::ServerResultPayload::ChatChannelResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::ChatSendMessage { response } => {
                    let message = build_chat_message(builder, &response.message);
                    let woke_strings: Vec<String> = response
                        .woke_session_ids
                        .iter()
                        .map(|s| s.as_str().to_string())
                        .collect();
                    let woke = build_fb_string_vec(builder, &woke_strings);
                    let r = fb::ChatSendMessageResult::create(
                        builder,
                        &fb::ChatSendMessageResultArgs {
                            message: Some(message),
                            woke_session_ids: Some(woke),
                        },
                    );
                    (
                        fb::ServerResultPayload::ChatSendMessageResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::ChatReadMessages { response } => {
                    let channel = build_chat_channel(builder, &response.channel);
                    let msg_offsets: Vec<_> = response
                        .messages
                        .iter()
                        .map(|m| build_chat_message(builder, m))
                        .collect();
                    let msgs = builder.create_vector(&msg_offsets);
                    let r = fb::ChatReadMessagesResult::create(
                        builder,
                        &fb::ChatReadMessagesResultArgs {
                            channel: Some(channel),
                            messages: Some(msgs),
                            last_read_id: response.last_read_id,
                            has_more: response.has_more,
                        },
                    );
                    (
                        fb::ServerResultPayload::ChatReadMessagesResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::ChatSignal { response } => {
                    let message = build_chat_message(builder, &response.message);
                    let holder = response
                        .existing_claim_holder
                        .as_ref()
                        .map(|s| builder.create_string(s));
                    let r = fb::ChatSignalResult::create(
                        builder,
                        &fb::ChatSignalResultArgs {
                            applied: response.applied,
                            message: Some(message),
                            existing_claim_holder: holder,
                        },
                    );
                    (
                        fb::ServerResultPayload::ChatSignalResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::ChatMessages { messages } => {
                    let msg_offsets: Vec<_> = messages
                        .iter()
                        .map(|m| build_chat_message(builder, m))
                        .collect();
                    let msgs = builder.create_vector(&msg_offsets);
                    let r = fb::ChatMessagesResult::create(
                        builder,
                        &fb::ChatMessagesResultArgs {
                            messages: Some(msgs),
                        },
                    );
                    (
                        fb::ServerResultPayload::ChatMessagesResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::AgentActivity { events } => {
                    let event_offsets: Vec<_> = events
                        .iter()
                        .map(|e| build_agent_activity_event(builder, e))
                        .collect();
                    let events_vec = builder.create_vector(&event_offsets);
                    let r = fb::ListAgentActivityResult::create(
                        builder,
                        &fb::ListAgentActivityResultArgs {
                            events: Some(events_vec),
                        },
                    );
                    (
                        fb::ServerResultPayload::ListAgentActivityResult,
                        r.as_union_value(),
                    )
                }
                ServerResult::AgentTelemetry { telemetry } => {
                    let telemetry_offsets: Vec<_> = telemetry
                        .iter()
                        .map(|t| build_session_agent_telemetry(builder, t))
                        .collect();
                    let telemetry_vec = builder.create_vector(&telemetry_offsets);
                    let r = fb::ListAgentTelemetryResult::create(
                        builder,
                        &fb::ListAgentTelemetryResultArgs {
                            telemetry: Some(telemetry_vec),
                        },
                    );
                    (
                        fb::ServerResultPayload::ListAgentTelemetryResult,
                        r.as_union_value(),
                    )
                }
            };

            let res_payload = fb::ResponsePayload::create(
                builder,
                &fb::ResponsePayloadArgs {
                    id: id_val,
                    result_type: res_type,
                    result: Some(res_offset),
                },
            );
            (
                fb::ServerMessagePayload::ResponsePayload,
                res_payload.as_union_value(),
            )
        }
        ServerMessage::Error { id, error } => {
            let id_str = id.as_ref().map(|v| match v {
                serde_json::Value::String(s) => s.clone(),
                v => v.to_string(),
            });
            let id_val = id_str.as_ref().map(|s| builder.create_string(s));
            let code = builder.create_string(&error.code);
            let message = builder.create_string(&error.message);

            let err_payload = fb::ErrorPayload::create(
                builder,
                &fb::ErrorPayloadArgs {
                    id: id_val,
                    code: Some(code),
                    message: Some(message),
                },
            );
            (
                fb::ServerMessagePayload::ErrorPayload,
                err_payload.as_union_value(),
            )
        }
        ServerMessage::Event {
            subscription_id,
            envelope,
        } => {
            let sub = builder.create_string(subscription_id.as_str());

            let (evt_type, evt_offset) = match &envelope.event {
                SessionEvent::ResyncRequired {
                    session_id,
                    latest_event_seq,
                    snapshot,
                } => {
                    let sid = builder.create_string(session_id.as_str());
                    let snap =
                        triage_core::flatbuffers_proto::build_session_snapshot(builder, snapshot);
                    let e = fb::ResyncRequiredEvent::create(
                        builder,
                        &fb::ResyncRequiredEventArgs {
                            session_id: Some(sid),
                            latest_event_seq: *latest_event_seq,
                            snapshot: Some(snap),
                        },
                    );
                    (
                        fb::SessionEventPayload::ResyncRequiredEvent,
                        e.as_union_value(),
                    )
                }
                SessionEvent::Output {
                    session_id,
                    output_seq,
                    bytes,
                } => {
                    let sid = builder.create_string(session_id.as_str());
                    let bytes_vec = builder.create_vector(bytes);
                    let e = fb::OutputEvent::create(
                        builder,
                        &fb::OutputEventArgs {
                            session_id: Some(sid),
                            output_seq: *output_seq,
                            bytes: Some(bytes_vec),
                        },
                    );
                    (fb::SessionEventPayload::OutputEvent, e.as_union_value())
                }
                SessionEvent::Snapshot {
                    session_id,
                    snapshot,
                } => {
                    let sid = builder.create_string(session_id.as_str());
                    let snap =
                        triage_core::flatbuffers_proto::build_session_snapshot(builder, snapshot);
                    let e = fb::SnapshotEvent::create(
                        builder,
                        &fb::SnapshotEventArgs {
                            session_id: Some(sid),
                            snapshot: Some(snap),
                        },
                    );
                    (fb::SessionEventPayload::SnapshotEvent, e.as_union_value())
                }
                SessionEvent::LeaseChanged { session_id, change } => {
                    let sid = builder.create_string(session_id.as_str());
                    let chg = triage_core::flatbuffers_proto::build_lease_change(builder, change);
                    let e = fb::LeaseChangedEvent::create(
                        builder,
                        &fb::LeaseChangedEventArgs {
                            session_id: Some(sid),
                            change: Some(chg),
                        },
                    );
                    (
                        fb::SessionEventPayload::LeaseChangedEvent,
                        e.as_union_value(),
                    )
                }
                SessionEvent::Exited {
                    session_id,
                    completed,
                } => {
                    let sid = builder.create_string(session_id.as_str());
                    let comp =
                        triage_core::flatbuffers_proto::build_completed_session(builder, completed);
                    let e = fb::ExitedEvent::create(
                        builder,
                        &fb::ExitedEventArgs {
                            session_id: Some(sid),
                            completed: Some(comp),
                        },
                    );
                    (fb::SessionEventPayload::ExitedEvent, e.as_union_value())
                }
                SessionEvent::TerminalSync { session_id, frame } => {
                    let sid = builder.create_string(session_id.as_str());
                    let fb_frame =
                        triage_core::flatbuffers_proto::build_terminal_sync_frame(builder, frame);
                    let e = fb::TerminalSyncEvent::create(
                        builder,
                        &fb::TerminalSyncEventArgs {
                            session_id: Some(sid),
                            frame: Some(fb_frame),
                        },
                    );
                    (
                        fb::SessionEventPayload::TerminalSyncEvent,
                        e.as_union_value(),
                    )
                }
            };

            let evt_payload = fb::EventPayload::create(
                builder,
                &fb::EventPayloadArgs {
                    subscription_id: Some(sub),
                    event_seq: envelope.event_seq,
                    event_type: evt_type,
                    event: Some(evt_offset),
                },
            );
            (
                fb::ServerMessagePayload::EventPayload,
                evt_payload.as_union_value(),
            )
        }
        ServerMessage::SubscriptionClosed { subscription_id } => {
            let sub = builder.create_string(subscription_id.as_str());
            let sub_closed = fb::SubscriptionClosedPayload::create(
                builder,
                &fb::SubscriptionClosedPayloadArgs {
                    subscription_id: Some(sub),
                },
            );
            (
                fb::ServerMessagePayload::SubscriptionClosedPayload,
                sub_closed.as_union_value(),
            )
        }
        ServerMessage::SessionSnippetUpdated {
            session_id,
            snippet,
            detail,
            output_seq,
        } => {
            let sid = builder.create_string(session_id.as_str());
            let snip = builder.create_string(snippet);
            let det = detail.as_ref().map(|s| builder.create_string(s));
            let updated = fb::SessionSnippetUpdatedPayload::create(
                builder,
                &fb::SessionSnippetUpdatedPayloadArgs {
                    session_id: Some(sid),
                    snippet: Some(snip),
                    output_seq: *output_seq,
                    detail: det,
                },
            );
            (
                fb::ServerMessagePayload::SessionSnippetUpdatedPayload,
                updated.as_union_value(),
            )
        }
        ServerMessage::SessionContextUpdated {
            session_id,
            current_working_directory,
            repository_root,
            worktree_root,
            branch,
        } => {
            let sid = builder.create_string(session_id.as_str());
            let cwd = current_working_directory
                .as_ref()
                .map(|s| builder.create_string(s));
            let repo = repository_root.as_ref().map(|s| builder.create_string(s));
            let worktree = worktree_root.as_ref().map(|s| builder.create_string(s));
            let branch = branch.as_ref().map(|s| builder.create_string(s));
            let updated = fb::SessionContextUpdatedPayload::create(
                builder,
                &fb::SessionContextUpdatedPayloadArgs {
                    session_id: Some(sid),
                    current_working_directory: cwd,
                    repository_root: repo,
                    worktree_root: worktree,
                    branch,
                },
            );
            (
                fb::ServerMessagePayload::SessionContextUpdatedPayload,
                updated.as_union_value(),
            )
        }
        ServerMessage::UpdateAvailable {
            current_version,
            latest_version,
        } => {
            let current = builder.create_string(current_version);
            let latest = builder.create_string(latest_version);
            let payload = fb::UpdateAvailablePayload::create(
                builder,
                &fb::UpdateAvailablePayloadArgs {
                    current_version: Some(current),
                    latest_version: Some(latest),
                },
            );
            (
                fb::ServerMessagePayload::UpdateAvailablePayload,
                payload.as_union_value(),
            )
        }
        ServerMessage::SessionJudgePolicyUpdated { session_id, policy } => {
            let sid = builder.create_string(session_id.as_str());
            let payload = fb::SessionJudgePolicyUpdatedPayload::create(
                builder,
                &fb::SessionJudgePolicyUpdatedPayloadArgs {
                    session_id: Some(sid),
                    has_pinned: policy.explicit.is_some(),
                    pinned: policy.explicit.unwrap_or(false),
                    effective: policy.effective,
                },
            );
            (
                fb::ServerMessagePayload::SessionJudgePolicyUpdatedPayload,
                payload.as_union_value(),
            )
        }
        ServerMessage::RailPinsUpdated {
            group_keys,
            session_ids,
        } => {
            let gk_vec = build_fb_string_vec(builder, group_keys);
            let sid_vec = build_fb_string_vec(builder, session_ids);
            let payload = fb::RailPinsUpdatedPayload::create(
                builder,
                &fb::RailPinsUpdatedPayloadArgs {
                    group_keys: Some(gk_vec),
                    session_ids: Some(sid_vec),
                },
            );
            (
                fb::ServerMessagePayload::RailPinsUpdatedPayload,
                payload.as_union_value(),
            )
        }
        ServerMessage::SessionCustomLabelUpdated {
            session_id,
            custom_label,
        } => {
            let sid = builder.create_string(session_id.as_str());
            let label_str = custom_label.as_ref().map(|s| builder.create_string(s));
            let payload = fb::SessionCustomLabelUpdatedPayload::create(
                builder,
                &fb::SessionCustomLabelUpdatedPayloadArgs {
                    session_id: Some(sid),
                    label: label_str,
                    has_label: custom_label.is_some(),
                },
            );
            (
                fb::ServerMessagePayload::SessionCustomLabelUpdatedPayload,
                payload.as_union_value(),
            )
        }
        ServerMessage::SessionStarted {
            session_id,
            current_working_directory,
            repository_root,
            worktree_root,
            branch,
            last_activity_ms,
            last_input_ms,
        } => {
            let sid = builder.create_string(session_id.as_str());
            let cwd = current_working_directory
                .as_ref()
                .map(|s| builder.create_string(s));
            let repo = repository_root.as_ref().map(|s| builder.create_string(s));
            let worktree = worktree_root.as_ref().map(|s| builder.create_string(s));
            let branch = branch.as_ref().map(|s| builder.create_string(s));
            let payload = fb::SessionStartedPayload::create(
                builder,
                &fb::SessionStartedPayloadArgs {
                    session_id: Some(sid),
                    current_working_directory: cwd,
                    repository_root: repo,
                    worktree_root: worktree,
                    branch,
                    last_activity_ms: *last_activity_ms,
                    last_input_ms: *last_input_ms,
                },
            );
            (
                fb::ServerMessagePayload::SessionStartedPayload,
                payload.as_union_value(),
            )
        }
        ServerMessage::SessionTerminated { session_id } => {
            let sid = builder.create_string(session_id.as_str());
            let payload = fb::SessionTerminatedPayload::create(
                builder,
                &fb::SessionTerminatedPayloadArgs {
                    session_id: Some(sid),
                },
            );
            (
                fb::ServerMessagePayload::SessionTerminatedPayload,
                payload.as_union_value(),
            )
        }
        ServerMessage::ChatMessagePosted { message } => {
            let message = build_chat_message(builder, message);
            let payload = fb::ChatMessagePostedPayload::create(
                builder,
                &fb::ChatMessagePostedPayloadArgs {
                    message: Some(message),
                },
            );
            (
                fb::ServerMessagePayload::ChatMessagePostedPayload,
                payload.as_union_value(),
            )
        }
        ServerMessage::ChatMessageUpdated { message } => {
            let message = build_chat_message(builder, message);
            let payload = fb::ChatMessageUpdatedPayload::create(
                builder,
                &fb::ChatMessageUpdatedPayloadArgs {
                    message: Some(message),
                },
            );
            (
                fb::ServerMessagePayload::ChatMessageUpdatedPayload,
                payload.as_union_value(),
            )
        }
        ServerMessage::ChatChannelUpdated { channel } => {
            let channel = build_chat_channel(builder, channel);
            let payload = fb::ChatChannelUpdatedPayload::create(
                builder,
                &fb::ChatChannelUpdatedPayloadArgs {
                    channel: Some(channel),
                },
            );
            (
                fb::ServerMessagePayload::ChatChannelUpdatedPayload,
                payload.as_union_value(),
            )
        }
        ServerMessage::AgentActivityEvent { event } => {
            let event = build_agent_activity_event(builder, event);
            let payload = fb::AgentActivityEventPayload::create(
                builder,
                &fb::AgentActivityEventPayloadArgs { event: Some(event) },
            );
            (
                fb::ServerMessagePayload::AgentActivityEventPayload,
                payload.as_union_value(),
            )
        }
        ServerMessage::AgentTelemetryUpdated { telemetry } => {
            let telemetry = build_session_agent_telemetry(builder, telemetry);
            let payload = fb::AgentTelemetryUpdatedPayload::create(
                builder,
                &fb::AgentTelemetryUpdatedPayloadArgs {
                    telemetry: Some(telemetry),
                },
            );
            (
                fb::ServerMessagePayload::AgentTelemetryUpdatedPayload,
                payload.as_union_value(),
            )
        }
    };

    fb::ServerMessage::create(
        builder,
        &fb::ServerMessageArgs {
            payload_type,
            payload: Some(payload_offset),
        },
    )
}

#[derive(Debug, Clone, PartialEq)]
pub struct ProtocolErrorBorrowed<'a> {
    pub code: &'a str,
    pub message: &'a str,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ServerResultBorrowed<'a> {
    Unit,
    Hello {
        protocol_version: &'a str,
        authenticated: bool,
        server_version: &'a str,
        update_available: bool,
        // `None` until the first successful poll; the FlatBuffers field is
        // omitted, not an empty string, so preserve that distinction.
        latest_version: Option<&'a str>,
        disk_free_bytes: u64,
        disk_total_bytes: u64,
        tailscale_pairing_available: bool,
        cpu_percent: Option<u8>,
        battery_percent: Option<u8>,
        battery_state: triage_core::host::BatteryState,
    },
    Paired {
        token: &'a str,
    },
    PairingChallenge {
        device_code: &'a str,
        expires_at: u64,
    },
    SessionIds {
        session_ids: Vec<&'a str>,
    },
    SessionId {
        session_id: &'a str,
    },
    AttachSession,
    Subscribed {
        subscription_id: &'a str,
    },
    SessionJudgePolicy {
        session_id: &'a str,
        has_pinned: bool,
        pinned: bool,
        effective: bool,
    },
    SessionJudgePolicies,
    JudgeHookStatus {
        path: &'a str,
        exists: bool,
        enabled: bool,
        shim_installed: bool,
    },
    JudgeHistory,
    JudgeRules,
    RailLayout {
        group_keys: Vec<&'a str>,
        session_ids: Vec<&'a str>,
        custom_labels: Vec<(&'a str, &'a str)>,
    },
    DaemonStats {
        disk_free_bytes: u64,
        disk_total_bytes: u64,
        cpu_percent: Option<u8>,
        battery_percent: Option<u8>,
        battery_state: triage_core::host::BatteryState,
    },
    SyncTerminal {
        subscription_id: Option<&'a str>,
        frame_seq: u64,
        rows: u16,
        cols: u16,
        total_scrollback_rows: u64,
        viewport_compression: u8,
        viewport_payload: &'a [u8],
    },
    FetchTerminalRows {
        session_id: &'a str,
        start_row: u64,
        row_count: u32,
        total_scrollback_rows: u64,
        compression: u8,
        payload: &'a [u8],
    },
    ChatMemberProfile(ChatMemberProfile),
    ChatMembers(Vec<ChatMemberProfile>),
    ChatChannels(Vec<ChatChannel>),
    ChatChannel(ChatChannel),
    ChatSendMessage(triage_core::chat::ChatSendMessageResponse),
    ChatReadMessages(triage_core::chat::ChatReadMessagesResponse),
    ChatSignal(triage_core::chat::ChatSignalResponse),
    ChatMessages(Vec<ChatMessage>),
    AgentActivity(Vec<AgentActivityEvent>),
    AgentTelemetry(Vec<SessionAgentTelemetry>),
}

#[derive(Debug, Clone, PartialEq)]
pub enum SessionEventBorrowed<'a> {
    Output {
        session_id: &'a str,
        output_seq: u64,
        bytes: &'a [u8],
    },
    ResyncRequired {
        session_id: &'a str,
        latest_event_seq: u64,
    },
    Snapshot {
        session_id: &'a str,
    },
    LeaseChanged {
        session_id: &'a str,
    },
    Exited {
        session_id: &'a str,
    },
    TerminalSync {
        session_id: &'a str,
        frame_seq: u64,
        rows: u16,
        cols: u16,
        total_scrollback_rows: u64,
        viewport_compression: u8,
        viewport_payload: &'a [u8],
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum ServerMessageBorrowed<'a> {
    Response {
        id: Option<&'a str>,
        result: ServerResultBorrowed<'a>,
    },
    Error {
        id: Option<&'a str>,
        error: ProtocolErrorBorrowed<'a>,
    },
    Event {
        subscription_id: &'a str,
        event_seq: u64,
        event: SessionEventBorrowed<'a>,
    },
    SubscriptionClosed {
        subscription_id: &'a str,
    },
    SessionSnippetUpdated {
        session_id: &'a str,
        snippet: &'a str,
        detail: Option<&'a str>,
        output_seq: u64,
    },
    SessionContextUpdated {
        session_id: &'a str,
        current_working_directory: Option<&'a str>,
        repository_root: Option<&'a str>,
        worktree_root: Option<&'a str>,
        branch: Option<&'a str>,
    },
    UpdateAvailable {
        current_version: &'a str,
        latest_version: &'a str,
    },
    SessionJudgePolicyUpdated {
        session_id: &'a str,
        has_pinned: bool,
        pinned: bool,
        effective: bool,
    },
    RailPinsUpdated {
        group_keys: Vec<&'a str>,
        session_ids: Vec<&'a str>,
    },
    SessionCustomLabelUpdated {
        session_id: &'a str,
        custom_label: Option<&'a str>,
    },
    SessionStarted {
        session_id: &'a str,
        current_working_directory: Option<&'a str>,
        repository_root: Option<&'a str>,
        worktree_root: Option<&'a str>,
        branch: Option<&'a str>,
        last_activity_ms: u64,
        last_input_ms: u64,
    },
    SessionTerminated {
        session_id: &'a str,
    },
    ChatMessagePosted(ChatMessage),
    ChatMessageUpdated(ChatMessage),
    ChatChannelUpdated(ChatChannel),
    AgentActivityEvent(AgentActivityEvent),
    AgentTelemetryUpdated(SessionAgentTelemetry),
}

pub fn parse_fb_server_message_borrowed<'a>(
    bytes: &'a [u8],
) -> Result<ServerMessageBorrowed<'a>, crate::ProtocolError> {
    let root = flatbuffers::root::<fb::ServerMessage>(bytes)
        .map_err(|e| crate::ProtocolError::new("invalid_flatbuffer", e.to_string()))?;

    match root.payload_type() {
        fb::ServerMessagePayload::ResponsePayload => {
            let resp = root.payload_as_response_payload().ok_or_else(|| {
                crate::ProtocolError::new("invalid_flatbuffer", "missing response payload")
            })?;
            let id = resp.id();
            let result = match resp.result_type() {
                fb::ServerResultPayload::HelloResult => {
                    let hello = resp.result_as_hello_result().ok_or_else(|| {
                        crate::ProtocolError::new("invalid_flatbuffer", "missing hello result")
                    })?;
                    ServerResultBorrowed::Hello {
                        protocol_version: hello.protocol_version().unwrap_or(""),
                        authenticated: hello.authenticated(),
                        server_version: hello.server_version().unwrap_or(""),
                        update_available: hello.update_available(),
                        latest_version: hello.latest_version(),
                        disk_free_bytes: hello.disk_free_bytes(),
                        disk_total_bytes: hello.disk_total_bytes(),
                        tailscale_pairing_available: hello.tailscale_pairing_available(),
                        cpu_percent: percent_from_wire(hello.cpu_percent()),
                        battery_percent: percent_from_wire(hello.battery_percent()),
                        battery_state: battery_state_from_fb(hello.battery_state()),
                    }
                }
                fb::ServerResultPayload::PairingChallengeResult => {
                    let challenge = resp.result_as_pairing_challenge_result().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing pairing challenge result",
                        )
                    })?;
                    ServerResultBorrowed::PairingChallenge {
                        device_code: challenge.device_code().unwrap_or(""),
                        expires_at: challenge.expires_at(),
                    }
                }
                fb::ServerResultPayload::SessionIdsResult => {
                    let sids_res = resp.result_as_session_ids_result().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing session ids result",
                        )
                    })?;
                    let mut session_ids = Vec::new();
                    if let Some(fb_sids) = sids_res.session_ids() {
                        for i in 0..fb_sids.len() {
                            session_ids.push(fb_sids.get(i));
                        }
                    }
                    ServerResultBorrowed::SessionIds { session_ids }
                }
                fb::ServerResultPayload::SessionIdResult => {
                    let sid_res = resp.result_as_session_id_result().ok_or_else(|| {
                        crate::ProtocolError::new("invalid_flatbuffer", "missing session id result")
                    })?;
                    ServerResultBorrowed::SessionId {
                        session_id: sid_res.session_id().unwrap_or(""),
                    }
                }
                fb::ServerResultPayload::AttachSessionResult => ServerResultBorrowed::AttachSession,
                fb::ServerResultPayload::SubscribedResult => {
                    let sub_res = resp.result_as_subscribed_result().ok_or_else(|| {
                        crate::ProtocolError::new("invalid_flatbuffer", "missing subscribed result")
                    })?;
                    ServerResultBorrowed::Subscribed {
                        subscription_id: sub_res.subscription_id().unwrap_or(""),
                    }
                }
                fb::ServerResultPayload::SessionJudgePolicyResult => {
                    let pol_res =
                        resp.result_as_session_judge_policy_result()
                            .ok_or_else(|| {
                                crate::ProtocolError::new(
                                    "invalid_flatbuffer",
                                    "missing session judge policy result",
                                )
                            })?;
                    ServerResultBorrowed::SessionJudgePolicy {
                        session_id: pol_res.session_id().unwrap_or(""),
                        has_pinned: pol_res.has_pinned(),
                        pinned: pol_res.pinned(),
                        effective: pol_res.effective(),
                    }
                }
                fb::ServerResultPayload::SessionJudgePoliciesResult => {
                    ServerResultBorrowed::SessionJudgePolicies
                }
                fb::ServerResultPayload::JudgeHookStatusResult => {
                    let hook_res = resp.result_as_judge_hook_status_result().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing judge hook status result",
                        )
                    })?;
                    ServerResultBorrowed::JudgeHookStatus {
                        path: hook_res.path().unwrap_or(""),
                        exists: hook_res.exists(),
                        enabled: hook_res.enabled(),
                        shim_installed: hook_res.shim_installed(),
                    }
                }
                fb::ServerResultPayload::JudgeHistoryResult => ServerResultBorrowed::JudgeHistory,
                fb::ServerResultPayload::JudgeRulesResult => ServerResultBorrowed::JudgeRules,
                fb::ServerResultPayload::RailLayoutResult => {
                    let layout_res = resp.result_as_rail_layout_result().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing rail layout result",
                        )
                    })?;
                    let group_keys = layout_res
                        .group_keys()
                        .map(|v| v.iter().collect())
                        .unwrap_or_default();
                    let session_ids = layout_res
                        .session_ids()
                        .map(|v| v.iter().collect())
                        .unwrap_or_default();
                    let custom_labels = layout_res
                        .custom_labels()
                        .map(|v| {
                            v.iter()
                                .filter_map(|entry| {
                                    let sid = entry.session_id()?.trim();
                                    if sid.is_empty() {
                                        return None;
                                    }
                                    let label = entry.label()?.trim();
                                    if label.is_empty() {
                                        return None;
                                    }
                                    Some((sid, label))
                                })
                                .collect()
                        })
                        .unwrap_or_default();
                    ServerResultBorrowed::RailLayout {
                        group_keys,
                        session_ids,
                        custom_labels,
                    }
                }
                fb::ServerResultPayload::DaemonStatsResult => {
                    let stats = resp.result_as_daemon_stats_result().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing daemon stats result",
                        )
                    })?;
                    ServerResultBorrowed::DaemonStats {
                        disk_free_bytes: stats.disk_free_bytes(),
                        disk_total_bytes: stats.disk_total_bytes(),
                        cpu_percent: percent_from_wire(stats.cpu_percent()),
                        battery_percent: percent_from_wire(stats.battery_percent()),
                        battery_state: battery_state_from_fb(stats.battery_state()),
                    }
                }
                fb::ServerResultPayload::SyncTerminalResult => {
                    let sync_res = resp.result_as_sync_terminal_result().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing sync terminal result",
                        )
                    })?;
                    let frame = sync_res.frame().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing sync terminal frame",
                        )
                    })?;
                    ServerResultBorrowed::SyncTerminal {
                        subscription_id: sync_res.subscription_id(),
                        frame_seq: frame.frame_seq(),
                        rows: frame.rows(),
                        cols: frame.cols(),
                        total_scrollback_rows: frame.total_scrollback_rows(),
                        viewport_compression: frame.viewport_compression(),
                        viewport_payload: frame
                            .viewport_payload()
                            .map(|b| b.bytes())
                            .unwrap_or(&[]),
                    }
                }
                fb::ServerResultPayload::FetchTerminalRowsResult => {
                    let fetch_res =
                        resp.result_as_fetch_terminal_rows_result().ok_or_else(|| {
                            crate::ProtocolError::new(
                                "invalid_flatbuffer",
                                "missing fetch terminal rows result",
                            )
                        })?;
                    ServerResultBorrowed::FetchTerminalRows {
                        session_id: fetch_res.session_id().unwrap_or(""),
                        start_row: fetch_res.start_row(),
                        row_count: fetch_res.row_count(),
                        total_scrollback_rows: fetch_res.total_scrollback_rows(),
                        compression: fetch_res.compression(),
                        payload: fetch_res.payload().map(|b| b.bytes()).unwrap_or(&[]),
                    }
                }
                fb::ServerResultPayload::UnitResult | fb::ServerResultPayload::NONE => {
                    ServerResultBorrowed::Unit
                }
                fb::ServerResultPayload::PairedResult => {
                    let paired = resp.result_as_paired_result().ok_or_else(|| {
                        crate::ProtocolError::new("invalid_flatbuffer", "missing paired result")
                    })?;
                    ServerResultBorrowed::Paired {
                        token: paired.token().unwrap_or(""),
                    }
                }
                fb::ServerResultPayload::ChatMemberProfileResult => {
                    let r = resp.result_as_chat_member_profile_result().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing chat member profile result",
                        )
                    })?;
                    let profile = r.profile().ok_or_else(|| {
                        crate::ProtocolError::new("invalid_flatbuffer", "missing profile")
                    })?;
                    ServerResultBorrowed::ChatMemberProfile(parse_fb_chat_member_profile(profile)?)
                }
                fb::ServerResultPayload::ChatMembersResult => {
                    let r = resp.result_as_chat_members_result().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing chat members result",
                        )
                    })?;
                    let mut out = Vec::new();
                    if let Some(members) = r.members() {
                        for m in members.iter() {
                            out.push(parse_fb_chat_member_profile(m)?);
                        }
                    }
                    ServerResultBorrowed::ChatMembers(out)
                }
                fb::ServerResultPayload::ChatChannelsResult => {
                    let r = resp.result_as_chat_channels_result().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing chat channels result",
                        )
                    })?;
                    let mut out = Vec::new();
                    if let Some(channels) = r.channels() {
                        for c in channels.iter() {
                            out.push(parse_fb_chat_channel(c)?);
                        }
                    }
                    ServerResultBorrowed::ChatChannels(out)
                }
                fb::ServerResultPayload::ChatChannelResult => {
                    let r = resp.result_as_chat_channel_result().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing chat channel result",
                        )
                    })?;
                    let channel = r.channel().ok_or_else(|| {
                        crate::ProtocolError::new("invalid_flatbuffer", "missing channel")
                    })?;
                    ServerResultBorrowed::ChatChannel(parse_fb_chat_channel(channel)?)
                }
                fb::ServerResultPayload::ChatSendMessageResult => {
                    let r = resp.result_as_chat_send_message_result().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing chat send message result",
                        )
                    })?;
                    let message = r.message().ok_or_else(|| {
                        crate::ProtocolError::new("invalid_flatbuffer", "missing message")
                    })?;
                    let mut woke_session_ids = Vec::new();
                    if let Some(sids) = r.woke_session_ids() {
                        for s in sids.iter() {
                            woke_session_ids.push(SessionId::new(s).map_err(|e| {
                                crate::ProtocolError::new("invalid_session_id", e.to_string())
                            })?);
                        }
                    }
                    ServerResultBorrowed::ChatSendMessage(
                        triage_core::chat::ChatSendMessageResponse {
                            message: parse_fb_chat_message(message)?,
                            woke_session_ids,
                        },
                    )
                }
                fb::ServerResultPayload::ChatReadMessagesResult => {
                    let r = resp.result_as_chat_read_messages_result().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing chat read messages result",
                        )
                    })?;
                    let channel = r.channel().ok_or_else(|| {
                        crate::ProtocolError::new("invalid_flatbuffer", "missing channel")
                    })?;
                    let mut messages = Vec::new();
                    if let Some(vec) = r.messages() {
                        for m in vec.iter() {
                            messages.push(parse_fb_chat_message(m)?);
                        }
                    }
                    ServerResultBorrowed::ChatReadMessages(
                        triage_core::chat::ChatReadMessagesResponse {
                            channel: parse_fb_chat_channel(channel)?,
                            messages,
                            last_read_id: r.last_read_id(),
                            has_more: r.has_more(),
                        },
                    )
                }
                fb::ServerResultPayload::ChatSignalResult => {
                    let r = resp.result_as_chat_signal_result().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing chat signal result",
                        )
                    })?;
                    let message = r.message().ok_or_else(|| {
                        crate::ProtocolError::new("invalid_flatbuffer", "missing message")
                    })?;
                    ServerResultBorrowed::ChatSignal(triage_core::chat::ChatSignalResponse {
                        applied: r.applied(),
                        message: parse_fb_chat_message(message)?,
                        existing_claim_holder: r.existing_claim_holder().map(str::to_string),
                    })
                }
                fb::ServerResultPayload::ChatMessagesResult => {
                    let r = resp.result_as_chat_messages_result().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing chat messages result",
                        )
                    })?;
                    let mut messages = Vec::new();
                    if let Some(vec) = r.messages() {
                        for m in vec.iter() {
                            messages.push(parse_fb_chat_message(m)?);
                        }
                    }
                    ServerResultBorrowed::ChatMessages(messages)
                }
                fb::ServerResultPayload::ListAgentActivityResult => {
                    let r = resp.result_as_list_agent_activity_result().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing list agent activity result",
                        )
                    })?;
                    let mut events = Vec::new();
                    if let Some(vec) = r.events() {
                        for item in vec.iter() {
                            events.push(parse_fb_agent_activity_event(item)?);
                        }
                    }
                    ServerResultBorrowed::AgentActivity(events)
                }
                fb::ServerResultPayload::ListAgentTelemetryResult => {
                    let r = resp
                        .result_as_list_agent_telemetry_result()
                        .ok_or_else(|| {
                            crate::ProtocolError::new(
                                "invalid_flatbuffer",
                                "missing list agent telemetry result",
                            )
                        })?;
                    let mut telemetry = Vec::new();
                    if let Some(vec) = r.telemetry() {
                        for item in vec.iter() {
                            telemetry.push(parse_fb_session_agent_telemetry(item)?);
                        }
                    }
                    ServerResultBorrowed::AgentTelemetry(telemetry)
                }
                _ => {
                    return Err(crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "unknown server result payload type",
                    ));
                }
            };
            Ok(ServerMessageBorrowed::Response { id, result })
        }
        fb::ServerMessagePayload::ErrorPayload => {
            let err = root.payload_as_error_payload().ok_or_else(|| {
                crate::ProtocolError::new("invalid_flatbuffer", "missing error payload")
            })?;
            let id = err.id();
            let code = err.code().unwrap_or("");
            let message = err.message().unwrap_or("");
            Ok(ServerMessageBorrowed::Error {
                id,
                error: ProtocolErrorBorrowed { code, message },
            })
        }
        fb::ServerMessagePayload::EventPayload => {
            let evt = root.payload_as_event_payload().ok_or_else(|| {
                crate::ProtocolError::new("invalid_flatbuffer", "missing event payload")
            })?;
            let subscription_id = evt.subscription_id().unwrap_or("");
            let event_seq = evt.event_seq();

            let event = match evt.event_type() {
                fb::SessionEventPayload::OutputEvent => {
                    let out = evt.event_as_output_event().ok_or_else(|| {
                        crate::ProtocolError::new("invalid_flatbuffer", "missing output event")
                    })?;
                    SessionEventBorrowed::Output {
                        session_id: out.session_id().unwrap_or(""),
                        output_seq: out.output_seq(),
                        bytes: out.bytes().map(|b| b.bytes()).unwrap_or(&[]),
                    }
                }
                fb::SessionEventPayload::ResyncRequiredEvent => {
                    let res = evt.event_as_resync_required_event().ok_or_else(|| {
                        crate::ProtocolError::new("invalid_flatbuffer", "missing resync event")
                    })?;
                    SessionEventBorrowed::ResyncRequired {
                        session_id: res.session_id().unwrap_or(""),
                        latest_event_seq: res.latest_event_seq(),
                    }
                }
                fb::SessionEventPayload::SnapshotEvent => {
                    let snap = evt.event_as_snapshot_event().ok_or_else(|| {
                        crate::ProtocolError::new("invalid_flatbuffer", "missing snapshot event")
                    })?;
                    SessionEventBorrowed::Snapshot {
                        session_id: snap.session_id().unwrap_or(""),
                    }
                }
                fb::SessionEventPayload::LeaseChangedEvent => {
                    let lease = evt.event_as_lease_changed_event().ok_or_else(|| {
                        crate::ProtocolError::new("invalid_flatbuffer", "missing lease event")
                    })?;
                    SessionEventBorrowed::LeaseChanged {
                        session_id: lease.session_id().unwrap_or(""),
                    }
                }
                fb::SessionEventPayload::ExitedEvent => {
                    let exited = evt.event_as_exited_event().ok_or_else(|| {
                        crate::ProtocolError::new("invalid_flatbuffer", "missing exited event")
                    })?;
                    SessionEventBorrowed::Exited {
                        session_id: exited.session_id().unwrap_or(""),
                    }
                }
                fb::SessionEventPayload::TerminalSyncEvent => {
                    let sync_evt = evt.event_as_terminal_sync_event().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing terminal sync event",
                        )
                    })?;
                    let frame = sync_evt.frame().ok_or_else(|| {
                        crate::ProtocolError::new(
                            "invalid_flatbuffer",
                            "missing terminal sync event frame",
                        )
                    })?;
                    SessionEventBorrowed::TerminalSync {
                        session_id: sync_evt.session_id().unwrap_or(""),
                        frame_seq: frame.frame_seq(),
                        rows: frame.rows(),
                        cols: frame.cols(),
                        total_scrollback_rows: frame.total_scrollback_rows(),
                        viewport_compression: frame.viewport_compression(),
                        viewport_payload: frame
                            .viewport_payload()
                            .map(|b| b.bytes())
                            .unwrap_or(&[]),
                    }
                }
                _ => {
                    return Err(crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "unknown session event type",
                    ));
                }
            };

            Ok(ServerMessageBorrowed::Event {
                subscription_id,
                event_seq,
                event,
            })
        }
        fb::ServerMessagePayload::SubscriptionClosedPayload => {
            let closed = root
                .payload_as_subscription_closed_payload()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "missing subscription closed payload",
                    )
                })?;
            Ok(ServerMessageBorrowed::SubscriptionClosed {
                subscription_id: closed.subscription_id().unwrap_or(""),
            })
        }
        fb::ServerMessagePayload::SessionSnippetUpdatedPayload => {
            let updated = root
                .payload_as_session_snippet_updated_payload()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "missing session snippet updated payload",
                    )
                })?;
            Ok(ServerMessageBorrowed::SessionSnippetUpdated {
                session_id: updated.session_id().unwrap_or(""),
                snippet: updated.snippet().unwrap_or(""),
                detail: updated.detail(),
                output_seq: updated.output_seq(),
            })
        }
        fb::ServerMessagePayload::SessionContextUpdatedPayload => {
            let updated = root
                .payload_as_session_context_updated_payload()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "missing session context updated payload",
                    )
                })?;
            Ok(ServerMessageBorrowed::SessionContextUpdated {
                session_id: updated.session_id().unwrap_or(""),
                current_working_directory: updated.current_working_directory(),
                repository_root: updated.repository_root(),
                worktree_root: updated.worktree_root(),
                branch: updated.branch(),
            })
        }
        fb::ServerMessagePayload::UpdateAvailablePayload => {
            let payload = root.payload_as_update_available_payload().ok_or_else(|| {
                crate::ProtocolError::new("invalid_flatbuffer", "missing update available payload")
            })?;
            Ok(ServerMessageBorrowed::UpdateAvailable {
                current_version: payload.current_version().unwrap_or(""),
                latest_version: payload.latest_version().unwrap_or(""),
            })
        }
        fb::ServerMessagePayload::SessionJudgePolicyUpdatedPayload => {
            let payload = root
                .payload_as_session_judge_policy_updated_payload()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "missing session judge policy updated payload",
                    )
                })?;
            Ok(ServerMessageBorrowed::SessionJudgePolicyUpdated {
                session_id: payload.session_id().unwrap_or(""),
                has_pinned: payload.has_pinned(),
                pinned: payload.pinned(),
                effective: payload.effective(),
            })
        }
        fb::ServerMessagePayload::RailPinsUpdatedPayload => {
            let payload = root.payload_as_rail_pins_updated_payload().ok_or_else(|| {
                crate::ProtocolError::new("invalid_flatbuffer", "missing rail pins updated payload")
            })?;
            let group_keys = payload
                .group_keys()
                .map(|v| v.iter().collect())
                .unwrap_or_default();
            let session_ids = payload
                .session_ids()
                .map(|v| v.iter().collect())
                .unwrap_or_default();
            Ok(ServerMessageBorrowed::RailPinsUpdated {
                group_keys,
                session_ids,
            })
        }
        fb::ServerMessagePayload::SessionCustomLabelUpdatedPayload => {
            let payload = root
                .payload_as_session_custom_label_updated_payload()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "missing session custom label updated payload",
                    )
                })?;
            let custom_label = if payload.has_label() {
                payload.label()
            } else {
                None
            };
            let session_id = payload.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            Ok(ServerMessageBorrowed::SessionCustomLabelUpdated {
                session_id,
                custom_label,
            })
        }
        fb::ServerMessagePayload::SessionStartedPayload => {
            let payload = root.payload_as_session_started_payload().ok_or_else(|| {
                crate::ProtocolError::new("invalid_flatbuffer", "missing session started payload")
            })?;
            let session_id = payload.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            Ok(ServerMessageBorrowed::SessionStarted {
                session_id,
                current_working_directory: payload.current_working_directory(),
                repository_root: payload.repository_root(),
                worktree_root: payload.worktree_root(),
                branch: payload.branch(),
                last_activity_ms: payload.last_activity_ms(),
                last_input_ms: payload.last_input_ms(),
            })
        }
        fb::ServerMessagePayload::SessionTerminatedPayload => {
            let payload = root
                .payload_as_session_terminated_payload()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "missing session terminated payload",
                    )
                })?;
            let session_id = payload.session_id().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "session_id is missing")
            })?;
            Ok(ServerMessageBorrowed::SessionTerminated { session_id })
        }
        fb::ServerMessagePayload::ChatMessagePostedPayload => {
            let payload = root
                .payload_as_chat_message_posted_payload()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "missing chat message posted payload",
                    )
                })?;
            let msg = payload.message().ok_or_else(|| {
                crate::ProtocolError::new("invalid_flatbuffer", "missing message")
            })?;
            Ok(ServerMessageBorrowed::ChatMessagePosted(
                parse_fb_chat_message(msg)?,
            ))
        }
        fb::ServerMessagePayload::ChatMessageUpdatedPayload => {
            let payload = root
                .payload_as_chat_message_updated_payload()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "missing chat message updated payload",
                    )
                })?;
            let msg = payload.message().ok_or_else(|| {
                crate::ProtocolError::new("invalid_flatbuffer", "missing message")
            })?;
            Ok(ServerMessageBorrowed::ChatMessageUpdated(
                parse_fb_chat_message(msg)?,
            ))
        }
        fb::ServerMessagePayload::ChatChannelUpdatedPayload => {
            let payload = root
                .payload_as_chat_channel_updated_payload()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "missing chat channel updated payload",
                    )
                })?;
            let ch = payload.channel().ok_or_else(|| {
                crate::ProtocolError::new("invalid_flatbuffer", "missing channel")
            })?;
            Ok(ServerMessageBorrowed::ChatChannelUpdated(
                parse_fb_chat_channel(ch)?,
            ))
        }
        fb::ServerMessagePayload::AgentActivityEventPayload => {
            let payload = root
                .payload_as_agent_activity_event_payload()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "missing agent activity event payload",
                    )
                })?;
            let event = payload
                .event()
                .ok_or_else(|| crate::ProtocolError::new("invalid_flatbuffer", "missing event"))?;
            Ok(ServerMessageBorrowed::AgentActivityEvent(
                parse_fb_agent_activity_event(event)?,
            ))
        }
        fb::ServerMessagePayload::AgentTelemetryUpdatedPayload => {
            let payload = root
                .payload_as_agent_telemetry_updated_payload()
                .ok_or_else(|| {
                    crate::ProtocolError::new(
                        "invalid_flatbuffer",
                        "missing agent telemetry updated payload",
                    )
                })?;
            let telemetry = payload.telemetry().ok_or_else(|| {
                crate::ProtocolError::new("invalid_flatbuffer", "missing telemetry")
            })?;
            Ok(ServerMessageBorrowed::AgentTelemetryUpdated(
                parse_fb_session_agent_telemetry(telemetry)?,
            ))
        }
        _ => Err(crate::ProtocolError::new(
            "invalid_flatbuffer",
            "unknown server message payload type",
        )),
    }
}

fn check_str_len(s: &str, max_bytes: usize, field: &str) -> Result<(), crate::ProtocolError> {
    validate_str_byte_len(s, max_bytes, field)
        .map_err(|err| crate::ProtocolError::new("invalid_request", err.to_string()))
}

fn check_fb_str_len(
    s: &str,
    max_bytes: usize,
    field: &str,
) -> Result<String, crate::ProtocolError> {
    check_str_len(s, max_bytes, field)?;
    Ok(s.to_string())
}

fn check_string_vec_item_count(
    len: usize,
    field: &str,
    max_items: usize,
) -> Result<(), crate::ProtocolError> {
    if len > max_items {
        return Err(crate::ProtocolError::new(
            "invalid_request",
            format!("{field} exceeds maximum item count of {max_items}"),
        ));
    }
    Ok(())
}

fn accumulate_string_vec_bytes(
    total_bytes: usize,
    s: &str,
    field: &str,
    max_total_bytes: usize,
) -> Result<usize, crate::ProtocolError> {
    total_bytes
        .checked_add(s.len())
        .filter(|&n| n <= max_total_bytes)
        .ok_or_else(|| {
            crate::ProtocolError::new(
                "invalid_request",
                format!("{field} exceeds maximum total size of {max_total_bytes} bytes"),
            )
        })
}

fn validate_string_vec(strings: &[String], field: &str) -> Result<(), crate::ProtocolError> {
    validate_string_vec_bounds(strings, field)
        .map_err(|err| crate::ProtocolError::new("invalid_request", err.to_string()))
}

/// Enforce the same string and vector bounds on JSON-decoded chat client requests
/// that FlatBuffers decoding enforces on binary frames.
pub(crate) fn validate_chat_client_request(
    request: &ClientRequest,
) -> Result<(), crate::ProtocolError> {
    match request {
        ClientRequest::ChatRegisterProfile { request } => {
            if let Some(handle) = &request.handle {
                check_str_len(handle, CHAT_HANDLE_MAX_LEN * 4, "handle")?;
            }
            if let Some(role) = &request.role {
                check_str_len(role, CHAT_ROLE_MAX_LEN * 4, "role")?;
            }
        }
        ClientRequest::ChatCreateChannel { request } => {
            check_str_len(&request.name, CHAT_CHANNEL_RAW_NAME_MAX_LEN, "name")?;
            if let Some(topic) = &request.topic {
                check_str_len(topic, CHAT_TOPIC_MAX_LEN * 4, "topic")?;
            }
            validate_string_vec(&request.member_targets, "member_targets")?;
        }
        ClientRequest::ChatOpenDm { request } => {
            validate_string_vec(&request.targets, "targets")?;
        }
        ClientRequest::ChatSendMessage { request } => {
            check_str_len(&request.body, CHAT_MESSAGE_MAX_BODY_LEN, "body")?;
            validate_string_vec(&request.mentions, "mentions")?;
        }
        ClientRequest::ChatSignal { request } => {
            if let Some(note) = &request.note {
                check_str_len(note, CHAT_SIGNAL_NOTE_MAX_LEN * 4, "note")?;
            }
        }
        ClientRequest::ChatSearch { request } => {
            if let Some(query) = &request.query {
                check_str_len(query, CHAT_SEARCH_QUERY_MAX_LEN, "query")?;
            }
            if let Some(author) = &request.author {
                check_str_len(author, CHAT_TARGET_MAX_LEN, "author")?;
            }
            if let Some(mention) = &request.mention {
                check_str_len(mention, CHAT_TARGET_MAX_LEN, "mention")?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn parse_fb_channel_id(raw: Option<&str>, field: &str) -> Result<ChannelId, crate::ProtocolError> {
    let value = raw
        .ok_or_else(|| crate::ProtocolError::new("missing_field", format!("{field} is missing")))?;
    ChannelId::new(value)
        .map_err(|e| crate::ProtocolError::new("invalid_channel_id", e.to_string()))
}

fn parse_fb_session_id(raw: Option<&str>, field: &str) -> Result<SessionId, crate::ProtocolError> {
    let value = raw
        .ok_or_else(|| crate::ProtocolError::new("missing_field", format!("{field} is missing")))?;
    SessionId::new(value)
        .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))
}

fn parse_fb_string_vec(
    vec: Option<flatbuffers::Vector<'_, flatbuffers::ForwardsUOffset<&str>>>,
    field: &str,
) -> Result<Vec<String>, crate::ProtocolError> {
    parse_fb_string_vec_with_limits(
        vec,
        field,
        MAX_FB_STRING_VEC_ITEMS,
        MAX_FB_STRING_VEC_TOTAL_BYTES,
    )
}

fn parse_fb_string_vec_with_limits(
    vec: Option<flatbuffers::Vector<'_, flatbuffers::ForwardsUOffset<&str>>>,
    field: &str,
    max_items: usize,
    max_total_bytes: usize,
) -> Result<Vec<String>, crate::ProtocolError> {
    let Some(v) = vec else {
        return Ok(Vec::new());
    };
    check_string_vec_item_count(v.len(), field, max_items)?;
    let mut out = Vec::with_capacity(v.len());
    let mut total_bytes = 0usize;
    for s in v.iter() {
        total_bytes = accumulate_string_vec_bytes(total_bytes, s, field, max_total_bytes)?;
        out.push(s.to_string());
    }
    Ok(out)
}

fn build_fb_string_vec<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    strings: &[String],
) -> flatbuffers::WIPOffset<flatbuffers::Vector<'a, flatbuffers::ForwardsUOffset<&'a str>>> {
    let offsets: Vec<_> = strings.iter().map(|s| builder.create_string(s)).collect();
    builder.create_vector(&offsets)
}

fn build_chat_actor_spec<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    actor: &ChatActorSpec,
) -> flatbuffers::WIPOffset<fb::ChatActorSpecTable<'a>> {
    let session_id = actor
        .session_id
        .as_ref()
        .map(|s| builder.create_string(s.as_str()));
    let client_id = actor
        .client_id
        .as_ref()
        .map(|c| builder.create_string(c.as_str()));
    fb::ChatActorSpecTable::create(
        builder,
        &fb::ChatActorSpecTableArgs {
            session_id,
            client_id,
        },
    )
}

fn parse_chat_actor_spec(
    table: Option<fb::ChatActorSpecTable<'_>>,
) -> Result<ChatActorSpec, crate::ProtocolError> {
    let Some(table) = table else {
        return Ok(ChatActorSpec::default());
    };
    let session_id = match table.session_id() {
        Some(raw) => Some(
            SessionId::new(raw)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?,
        ),
        None => None,
    };
    let client_id = match table.client_id() {
        Some(raw) => Some(
            ClientId::new(raw)
                .map_err(|e| crate::ProtocolError::new("invalid_client_id", e.to_string()))?,
        ),
        None => None,
    };
    Ok(ChatActorSpec {
        session_id,
        client_id,
    })
}

fn channel_kind_to_fb(kind: ChannelKind) -> fb::ChatChannelKind {
    match kind {
        ChannelKind::Public => fb::ChatChannelKind::Public,
        ChannelKind::Repo => fb::ChatChannelKind::Repo,
        ChannelKind::Direct => fb::ChatChannelKind::Direct,
    }
}

fn try_channel_kind_from_fb(
    kind: fb::ChatChannelKind,
) -> Result<ChannelKind, crate::ProtocolError> {
    match kind {
        fb::ChatChannelKind::Public => Ok(ChannelKind::Public),
        fb::ChatChannelKind::Repo => Ok(ChannelKind::Repo),
        fb::ChatChannelKind::Direct => Ok(ChannelKind::Direct),
        other => Err(crate::ProtocolError::new(
            "invalid_channel_kind",
            format!("unsupported channel kind discriminant {}", other.0),
        )),
    }
}

fn channel_kind_from_fb(kind: fb::ChatChannelKind) -> ChannelKind {
    try_channel_kind_from_fb(kind).unwrap_or(ChannelKind::Public)
}

fn chat_author_kind_to_fb(kind: ChatAuthorKind) -> fb::ChatAuthorKind {
    match kind {
        ChatAuthorKind::Human => fb::ChatAuthorKind::Human,
        ChatAuthorKind::Agent => fb::ChatAuthorKind::Agent,
        ChatAuthorKind::Shell => fb::ChatAuthorKind::Shell,
        ChatAuthorKind::System => fb::ChatAuthorKind::System,
    }
}

fn chat_author_kind_from_fb(kind: fb::ChatAuthorKind) -> ChatAuthorKind {
    match kind {
        fb::ChatAuthorKind::Agent => ChatAuthorKind::Agent,
        fb::ChatAuthorKind::Shell => ChatAuthorKind::Shell,
        fb::ChatAuthorKind::System => ChatAuthorKind::System,
        _ => ChatAuthorKind::Human,
    }
}

fn chat_presence_to_fb(p: ChatPresence) -> fb::ChatPresence {
    match p {
        ChatPresence::Waiting => fb::ChatPresence::Waiting,
        ChatPresence::Active => fb::ChatPresence::Active,
        ChatPresence::IdleReady => fb::ChatPresence::IdleReady,
        ChatPresence::Offline => fb::ChatPresence::Offline,
    }
}

fn chat_presence_from_fb(p: fb::ChatPresence) -> ChatPresence {
    match p {
        fb::ChatPresence::Waiting => ChatPresence::Waiting,
        fb::ChatPresence::Active => ChatPresence::Active,
        fb::ChatPresence::IdleReady => ChatPresence::IdleReady,
        _ => ChatPresence::Offline,
    }
}

fn agent_kind_to_fb(kind: AgentKind) -> fb::AgentKind {
    match kind {
        AgentKind::Claude => fb::AgentKind::Claude,
        AgentKind::Codex => fb::AgentKind::Codex,
        AgentKind::Antigravity => fb::AgentKind::Antigravity,
        AgentKind::Muse => fb::AgentKind::Muse,
        AgentKind::Grok => fb::AgentKind::Grok,
    }
}

fn agent_kind_from_fb(kind: fb::AgentKind) -> Option<AgentKind> {
    match kind {
        fb::AgentKind::Claude => Some(AgentKind::Claude),
        fb::AgentKind::Codex => Some(AgentKind::Codex),
        fb::AgentKind::Antigravity => Some(AgentKind::Antigravity),
        fb::AgentKind::Muse => Some(AgentKind::Muse),
        fb::AgentKind::Grok => Some(AgentKind::Grok),
        _ => None,
    }
}

fn build_chat_member_profile<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    profile: &ChatMemberProfile,
) -> flatbuffers::WIPOffset<fb::ChatMemberProfileTable<'a>> {
    let actor_id = builder.create_string(&profile.actor_id);
    let session_id = profile
        .session_id
        .as_ref()
        .map(|s| builder.create_string(s.as_str()));
    let handle = builder.create_string(&profile.handle);
    let role = profile.role.as_ref().map(|r| builder.create_string(r));
    let joined_strings: Vec<String> = profile
        .joined_channels
        .iter()
        .map(|c| c.as_str().to_string())
        .collect();
    let joined_channels = build_fb_string_vec(builder, &joined_strings);
    fb::ChatMemberProfileTable::create(
        builder,
        &fb::ChatMemberProfileTableArgs {
            actor_id: Some(actor_id),
            kind: chat_author_kind_to_fb(profile.kind),
            session_id,
            has_agent_kind: profile.agent_kind.is_some(),
            agent_kind: profile
                .agent_kind
                .map(agent_kind_to_fb)
                .unwrap_or(fb::AgentKind::Claude),
            handle: Some(handle),
            role,
            presence: chat_presence_to_fb(profile.presence),
            joined_channels: Some(joined_channels),
            updated_at_ms: profile.updated_at_ms,
        },
    )
}

fn parse_fb_chat_member_profile(
    table: fb::ChatMemberProfileTable<'_>,
) -> Result<ChatMemberProfile, crate::ProtocolError> {
    let session_id = match table.session_id() {
        Some(raw) if !raw.is_empty() => Some(
            SessionId::new(raw)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?,
        ),
        _ => None,
    };
    let mut joined_channels = Vec::new();
    if let Some(chs) = table.joined_channels() {
        for c in chs.iter() {
            joined_channels.push(
                ChannelId::new(c)
                    .map_err(|e| crate::ProtocolError::new("invalid_channel_id", e.to_string()))?,
            );
        }
    }
    Ok(ChatMemberProfile {
        actor_id: table.actor_id().unwrap_or("").to_string(),
        kind: chat_author_kind_from_fb(table.kind()),
        session_id,
        agent_kind: if table.has_agent_kind() {
            agent_kind_from_fb(table.agent_kind())
        } else {
            None
        },
        handle: table.handle().unwrap_or("").to_string(),
        role: table.role().map(str::to_string),
        presence: chat_presence_from_fb(table.presence()),
        joined_channels,
        updated_at_ms: table.updated_at_ms(),
    })
}

fn build_chat_channel<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    ch: &ChatChannel,
) -> flatbuffers::WIPOffset<fb::ChatChannelTable<'a>> {
    let id = builder.create_string(ch.id.as_str());
    let name = builder.create_string(&ch.name);
    let topic = ch.topic.as_ref().map(|t| builder.create_string(t));
    let repo_root = ch.repo_root.as_ref().map(|r| builder.create_string(r));
    let member_ids = build_fb_string_vec(builder, &ch.member_ids);
    fb::ChatChannelTable::create(
        builder,
        &fb::ChatChannelTableArgs {
            id: Some(id),
            name: Some(name),
            kind: channel_kind_to_fb(ch.kind),
            topic,
            repo_root,
            member_ids: Some(member_ids),
            last_message_id: ch.last_message_id,
            last_activity_ms: ch.last_activity_ms,
            unread_count: ch.unread_count,
            unread_mention_count: ch.unread_mention_count,
            archived: ch.archived,
        },
    )
}

fn parse_fb_chat_channel(
    table: fb::ChatChannelTable<'_>,
) -> Result<ChatChannel, crate::ProtocolError> {
    let raw_id = table
        .id()
        .ok_or_else(|| crate::ProtocolError::new("missing_field", "channel id is missing"))?;
    let id = ChannelId::new(raw_id)
        .map_err(|e| crate::ProtocolError::new("invalid_channel_id", e.to_string()))?;
    Ok(ChatChannel {
        id,
        name: table.name().unwrap_or("").to_string(),
        kind: channel_kind_from_fb(table.kind()),
        topic: table.topic().map(str::to_string),
        repo_root: table.repo_root().map(str::to_string),
        member_ids: table
            .member_ids()
            .map(|v| v.iter().map(str::to_string).collect())
            .unwrap_or_default(),
        last_message_id: table.last_message_id(),
        last_activity_ms: table.last_activity_ms(),
        unread_count: table.unread_count(),
        unread_mention_count: table.unread_mention_count(),
        archived: table.archived(),
    })
}

fn build_chat_message<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    msg: &ChatMessage,
) -> flatbuffers::WIPOffset<fb::ChatMessageTable<'a>> {
    let channel_id = builder.create_string(msg.channel_id.as_str());
    let author_id = builder.create_string(&msg.author_id);
    let author_handle = builder.create_string(&msg.author_handle);
    let author_session_id = msg
        .author_session_id
        .as_ref()
        .map(|s| builder.create_string(s.as_str()));
    let body = builder.create_string(&msg.body);
    let mention_offsets: Vec<_> = msg
        .mentions
        .iter()
        .map(|m| {
            let token = builder.create_string(&m.token);
            let actor_id = m.actor_id.as_ref().map(|a| builder.create_string(a));
            fb::ChatMentionTable::create(
                builder,
                &fb::ChatMentionTableArgs {
                    token: Some(token),
                    actor_id,
                },
            )
        })
        .collect();
    let mentions = builder.create_vector(&mention_offsets);
    let signal_offsets: Vec<_> = msg
        .signals
        .iter()
        .map(|s| {
            let kind = builder.create_string(s.kind.as_str());
            let actor_id = builder.create_string(&s.actor_id);
            let actor_handle = builder.create_string(&s.actor_handle);
            let note = s.note.as_ref().map(|n| builder.create_string(n));
            fb::ChatSignalTable::create(
                builder,
                &fb::ChatSignalTableArgs {
                    kind: Some(kind),
                    actor_id: Some(actor_id),
                    actor_handle: Some(actor_handle),
                    note,
                    updated_at_ms: s.updated_at_ms,
                },
            )
        })
        .collect();
    let signals = builder.create_vector(&signal_offsets);
    fb::ChatMessageTable::create(
        builder,
        &fb::ChatMessageTableArgs {
            id: msg.id,
            channel_id: Some(channel_id),
            has_thread_root_id: msg.thread_root_id.is_some(),
            thread_root_id: msg.thread_root_id.unwrap_or(0),
            also_broadcast_to_channel: msg.also_broadcast_to_channel,
            author_id: Some(author_id),
            author_handle: Some(author_handle),
            author_kind: chat_author_kind_to_fb(msg.author_kind),
            author_session_id,
            body: Some(body),
            mentions: Some(mentions),
            signals: Some(signals),
            reply_count: msg.reply_count,
            has_latest_reply_at_ms: msg.latest_reply_at_ms.is_some(),
            latest_reply_at_ms: msg.latest_reply_at_ms.unwrap_or(0),
            created_at_ms: msg.created_at_ms,
        },
    )
}

fn parse_fb_chat_message(
    table: fb::ChatMessageTable<'_>,
) -> Result<ChatMessage, crate::ProtocolError> {
    let raw_ch = table
        .channel_id()
        .ok_or_else(|| crate::ProtocolError::new("missing_field", "channel_id is missing"))?;
    let channel_id = ChannelId::new(raw_ch)
        .map_err(|e| crate::ProtocolError::new("invalid_channel_id", e.to_string()))?;
    let author_session_id = match table.author_session_id() {
        Some(raw) if !raw.is_empty() => Some(
            SessionId::new(raw)
                .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?,
        ),
        _ => None,
    };
    let mut mentions = Vec::new();
    if let Some(vec) = table.mentions() {
        for m in vec.iter() {
            mentions.push(ChatMention {
                token: m.token().unwrap_or("").to_string(),
                actor_id: m.actor_id().map(str::to_string),
            });
        }
    }
    let mut signals = table
        .signals()
        .map_or_else(Vec::new, |v| Vec::with_capacity(v.len()));
    if let Some(vec) = table.signals() {
        for s in vec.iter() {
            let kind_str = s.kind().ok_or_else(|| {
                crate::ProtocolError::new("missing_field", "signal kind is missing")
            })?;
            let kind = ChatSignalKind::parse(kind_str)
                .map_err(|e| crate::ProtocolError::new("invalid_signal", e.to_string()))?;
            signals.push(ChatSignal {
                kind,
                actor_id: s.actor_id().unwrap_or("").to_string(),
                actor_handle: s.actor_handle().unwrap_or("").to_string(),
                note: s.note().map(str::to_string),
                updated_at_ms: s.updated_at_ms(),
            });
        }
    }
    Ok(ChatMessage {
        id: table.id(),
        channel_id,
        thread_root_id: table.has_thread_root_id().then(|| table.thread_root_id()),
        also_broadcast_to_channel: table.also_broadcast_to_channel(),
        author_id: table.author_id().unwrap_or("").to_string(),
        author_handle: table.author_handle().unwrap_or("").to_string(),
        author_kind: chat_author_kind_from_fb(table.author_kind()),
        author_session_id,
        body: table.body().unwrap_or("").to_string(),
        mentions,
        signals,
        reply_count: table.reply_count(),
        latest_reply_at_ms: table
            .has_latest_reply_at_ms()
            .then(|| table.latest_reply_at_ms()),
        created_at_ms: table.created_at_ms(),
    })
}

fn build_agent_activity_event<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    event: &AgentActivityEvent,
) -> flatbuffers::WIPOffset<fb::AgentActivityEventTable<'a>> {
    let session_id = builder.create_string(event.session_id.as_str());
    let kind = builder.create_string(event.kind.as_str());
    let tool_name = event.tool_name.as_ref().map(|s| builder.create_string(s));
    let summary = builder.create_string(&event.summary);
    let detail = event.detail.as_ref().map(|s| builder.create_string(s));
    let decision = event.decision.as_ref().map(|s| builder.create_string(s));
    let subagent_name = event
        .subagent_name
        .as_ref()
        .map(|s| builder.create_string(s));
    fb::AgentActivityEventTable::create(
        builder,
        &fb::AgentActivityEventTableArgs {
            id: event.id,
            timestamp_ms: event.timestamp_ms,
            session_id: Some(session_id),
            has_agent_kind: event.agent_kind.is_some(),
            agent_kind: event
                .agent_kind
                .map(agent_kind_to_fb)
                .unwrap_or(fb::AgentKind::Claude),
            kind: Some(kind),
            tool_name,
            summary: Some(summary),
            detail,
            decision,
            subagent_name,
        },
    )
}

fn parse_fb_agent_activity_event(
    table: fb::AgentActivityEventTable<'_>,
) -> Result<AgentActivityEvent, crate::ProtocolError> {
    let raw_sid = table
        .session_id()
        .ok_or_else(|| crate::ProtocolError::new("missing_field", "session_id is missing"))?;
    let session_id = SessionId::new(raw_sid)
        .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
    let kind = table
        .kind()
        .and_then(AgentActivityKind::parse_str)
        .unwrap_or(AgentActivityKind::Notification);
    Ok(AgentActivityEvent {
        id: table.id(),
        timestamp_ms: table.timestamp_ms(),
        session_id,
        agent_kind: if table.has_agent_kind() {
            agent_kind_from_fb(table.agent_kind())
        } else {
            None
        },
        kind,
        tool_name: table.tool_name().map(str::to_string),
        summary: table.summary().unwrap_or("").to_string(),
        detail: table.detail().map(str::to_string),
        decision: table.decision().map(str::to_string),
        subagent_name: table.subagent_name().map(str::to_string),
    })
}

fn build_session_agent_telemetry<'a>(
    builder: &mut FlatBufferBuilder<'a>,
    telemetry: &SessionAgentTelemetry,
) -> flatbuffers::WIPOffset<fb::SessionAgentTelemetryTable<'a>> {
    let session_id = builder.create_string(telemetry.session_id.as_str());
    let model = telemetry.model.as_ref().map(|s| builder.create_string(s));
    let work_state = builder.create_string(telemetry.work_state.as_str());
    let current_tool = telemetry
        .current_tool
        .as_ref()
        .map(|s| builder.create_string(s));
    let active_subagents = build_fb_string_vec(builder, &telemetry.active_subagents);
    let pending_approval_reason = telemetry
        .pending_approval_reason
        .as_ref()
        .map(|s| builder.create_string(s));
    fb::SessionAgentTelemetryTable::create(
        builder,
        &fb::SessionAgentTelemetryTableArgs {
            session_id: Some(session_id),
            has_agent_kind: telemetry.agent_kind.is_some(),
            agent_kind: telemetry
                .agent_kind
                .map(agent_kind_to_fb)
                .unwrap_or(fb::AgentKind::Claude),
            model,
            work_state: Some(work_state),
            current_tool,
            active_subagents: Some(active_subagents),
            input_tokens: telemetry.input_tokens,
            output_tokens: telemetry.output_tokens,
            cache_read_tokens: telemetry.cache_read_tokens,
            cache_creation_tokens: telemetry.cache_creation_tokens,
            context_used_tokens: telemetry.context_used_tokens,
            context_window_tokens: telemetry.context_window_tokens,
            estimated_cost_usd_micros: telemetry.estimated_cost_usd_micros,
            pending_approval_reason,
            last_event_ms: telemetry.last_event_ms,
        },
    )
}

fn parse_fb_session_agent_telemetry(
    table: fb::SessionAgentTelemetryTable<'_>,
) -> Result<SessionAgentTelemetry, crate::ProtocolError> {
    let raw_sid = table
        .session_id()
        .ok_or_else(|| crate::ProtocolError::new("missing_field", "session_id is missing"))?;
    let session_id = SessionId::new(raw_sid)
        .map_err(|e| crate::ProtocolError::new("invalid_session_id", e.to_string()))?;
    let work_state = table
        .work_state()
        .and_then(AgentWorkState::parse_str)
        .unwrap_or_default();
    Ok(SessionAgentTelemetry {
        session_id,
        agent_kind: if table.has_agent_kind() {
            agent_kind_from_fb(table.agent_kind())
        } else {
            None
        },
        model: table.model().map(str::to_string),
        work_state,
        current_tool: table.current_tool().map(str::to_string),
        active_subagents: parse_fb_string_vec(table.active_subagents(), "active_subagents")?,
        input_tokens: table.input_tokens(),
        output_tokens: table.output_tokens(),
        cache_read_tokens: table.cache_read_tokens(),
        cache_creation_tokens: table.cache_creation_tokens(),
        context_used_tokens: table.context_used_tokens(),
        context_window_tokens: table.context_window_tokens(),
        estimated_cost_usd_micros: table.estimated_cost_usd_micros(),
        pending_approval_reason: table.pending_approval_reason().map(str::to_string),
        last_event_ms: table.last_event_ms(),
    })
}
