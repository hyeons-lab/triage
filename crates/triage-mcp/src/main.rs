use std::ffi::{OsStr, OsString};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Value, json};
use triage_core::chat::{
    CHAT_DEFAULT_WAIT_TIMEOUT_MS, CHAT_MAX_READ_LIMIT, CHAT_MAX_SEARCH_LIMIT,
    CHAT_MAX_WAIT_TIMEOUT_MS, ChannelId, ChannelKind, ChatActorSpec, ChatCreateChannelRequest,
    ChatJoinLeaveChannelRequest, ChatListChannelsRequest, ChatMarkReadRequest, ChatOpenDmRequest,
    ChatReadMessagesRequest, ChatRegisterProfileRequest, ChatSearchRequest, ChatSendMessageRequest,
    ChatSignalKind, ChatSignalRequest, ChatWaitRequest,
};
use triage_core::session::{
    SESSION_MESSAGE_DEFAULT_WAIT_TIMEOUT_MS, SESSION_MESSAGE_MAX_WAIT_TIMEOUT_MS,
    SESSION_WAIT_DEFAULT_IDLE_MS, SendSessionMessageRequest, SessionApi, SessionId, SessionSize,
    StartSessionRequest, StyledRowsRequest, WaitForSessionMessagesRequest, WaitForSessionsMode,
    WaitForSessionsRequest,
};
#[cfg(any(unix, windows))]
use triaged::ipc::{IpcClient, default_socket_path};

mod hosts;
mod templates;

const PROTOCOL_VERSION: &str = "2025-06-18";
const SERVER_NAME: &str = "triage-mcp";

mod workers;

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() == Some(OsStr::new("worker-update")) {
        return workers::update_cli(args);
    }
    let config = ServerConfig::from_args(std::env::args_os().skip(1))?;
    if config.help {
        println!("{}", ServerConfig::HELP);
        return Ok(());
    }

    run_stdio(config)
}

fn run_stdio(config: ServerConfig) -> Result<()> {
    #[cfg(any(unix, windows))]
    {
        let client = IpcClient::new(config.socket_path.unwrap_or_else(default_socket_path));
        run_stdio_with_client(client, io::stdin().lock(), io::stdout().lock())
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = config;
        bail!("triage-mcp requires the local IPC transport, which is unavailable on this platform")
    }
}

fn run_stdio_with_client(
    client: impl SessionApi,
    input: impl BufRead,
    mut output: impl Write,
) -> Result<()> {
    let server = McpServer::new(client);
    for line in input.lines() {
        let line = line.context("reading MCP stdin")?;
        if line.trim().is_empty() {
            continue;
        }

        let response = match decode_json_rpc_request(&line) {
            Ok(request) => server.handle(request),
            Err((id, error)) => Some(JsonRpcResponse::error(id, error)),
        };

        if let Some(response) = response {
            serde_json::to_writer(&mut output, &response).context("writing MCP response")?;
            output
                .write_all(b"\n")
                .context("terminating MCP response")?;
            output.flush().context("flushing MCP response")?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ServerConfig {
    socket_path: Option<PathBuf>,
    help: bool,
}

impl ServerConfig {
    const HELP: &'static str = "\
usage: triage-mcp [--socket <path>]

Options:
  --socket <path>  Connect to a Triage daemon control socket at <path>
                   (Unix domain socket on Unix, named pipe on Windows)
  -h, --help       Print this help text

By default triage-mcp connects to the same control socket as triaged.";

    fn from_args(args: impl IntoIterator<Item = OsString>) -> Result<Self> {
        let mut socket_path = None;
        let mut args = args.into_iter();

        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--socket") => {
                    if socket_path.is_some() {
                        bail!("--socket can only be passed once; pass --help for usage");
                    }
                    let Some(path) = args.next() else {
                        bail!("--socket requires a path; pass --help for usage");
                    };
                    socket_path = Some(PathBuf::from(path));
                }
                Some("--help") | Some("-h") => {
                    return Ok(Self {
                        socket_path: None,
                        help: true,
                    });
                }
                Some(flag) if flag.starts_with('-') => {
                    bail!("unknown option {flag}; pass --help for usage")
                }
                Some(value) => bail!("unexpected argument {value}; pass --help for usage"),
                None => bail!(
                    "unexpected non-UTF-8 argument {}; pass socket paths with --socket or pass --help for usage",
                    display_os_str(&arg)
                ),
            }
        }

        Ok(Self {
            socket_path,
            help: false,
        })
    }
}

fn display_os_str(value: &OsStr) -> String {
    value.to_string_lossy().into_owned()
}

trait HostBackend {
    type RemoteApi: SessionApi;

    fn summaries(&self) -> Result<Vec<hosts::RemoteHostSummary>>;
    fn connect(&self, host: &str) -> Result<Self::RemoteApi>;
}

struct RegistryHostBackend {
    hosts_path: Option<PathBuf>,
    http_pool: hosts::HttpRpcPool,
}

impl RegistryHostBackend {
    fn from_env() -> Self {
        Self {
            hosts_path: hosts::default_hosts_path(),
            http_pool: hosts::HttpRpcPool::default(),
        }
    }

    fn load_registry(&self) -> Result<hosts::HostRegistry> {
        match &self.hosts_path {
            Some(path) => hosts::HostRegistry::load(path),
            None => Ok(hosts::HostRegistry::default()),
        }
    }
}

impl HostBackend for RegistryHostBackend {
    type RemoteApi = triaged::ipc::WireRpcClient<hosts::HttpRpcTransport>;

    fn summaries(&self) -> Result<Vec<hosts::RemoteHostSummary>> {
        Ok(self.load_registry()?.summaries())
    }

    fn connect(&self, host: &str) -> Result<Self::RemoteApi> {
        self.load_registry()?
            .with_http_pool(self.http_pool.clone())
            .connect(host)
    }
}

struct McpServer<A, H = RegistryHostBackend> {
    api: A,
    templates_dir: Option<PathBuf>,
    hosts: H,
}

impl<A: SessionApi> McpServer<A, RegistryHostBackend> {
    fn new(api: A) -> Self {
        Self {
            api,
            templates_dir: templates::default_templates_dir(),
            hosts: RegistryHostBackend::from_env(),
        }
    }
}

impl<A: SessionApi, H: HostBackend> McpServer<A, H> {
    #[cfg(test)]
    fn with_resources(api: A, templates_dir: Option<PathBuf>, hosts: H) -> Self {
        Self {
            api,
            templates_dir,
            hosts,
        }
    }

    fn handle(&self, request: JsonRpcRequest) -> Option<JsonRpcResponse> {
        let id = match request.id {
            JsonRpcId::Notification => return None,
            JsonRpcId::Request(id) => id,
        };
        match self.handle_request(&request.method, request.params) {
            Ok(result) => Some(JsonRpcResponse::result(id, result)),
            Err(error) => Some(JsonRpcResponse::error(id, error)),
        }
    }

    fn handle_request(
        &self,
        method: &str,
        params: Option<Value>,
    ) -> std::result::Result<Value, JsonRpcError> {
        match method {
            "initialize" => Ok(json!({
                "protocolVersion": requested_protocol_version(params).unwrap_or(PROTOCOL_VERSION),
                "capabilities": {
                    "tools": {
                        "listChanged": false
                    }
                },
                "serverInfo": {
                    "name": SERVER_NAME,
                    "version": env!("CARGO_PKG_VERSION")
                }
            })),
            "ping" => Ok(json!({})),
            "tools/list" => Ok(json!({ "tools": tool_definitions() })),
            "tools/call" => {
                let params = params
                    .ok_or_else(|| JsonRpcError::invalid_params("tools/call requires params"))?;
                match self.call_tool(params) {
                    Ok(result) => Ok(result),
                    Err(ToolCallError::Protocol(error)) => Err(error),
                    Err(ToolCallError::Tool(error)) => Ok(tool_error(error)),
                }
            }
            other => Err(JsonRpcError::method_not_found(format!(
                "unsupported MCP method {other}"
            ))),
        }
    }

    fn call_tool(&self, params: Value) -> std::result::Result<Value, ToolCallError> {
        let params = params
            .as_object()
            .ok_or_else(|| JsonRpcError::invalid_params("tools/call params must be an object"))?;
        let name = required_string(params, "name")?;
        let mut arguments = params
            .get("arguments")
            .cloned()
            .unwrap_or_else(|| json!({}));

        match name {
            name if workers::TOOL_NAMES.contains(&name) => {
                return tool_result(workers::call(&self.api, name, arguments)?);
            }
            "list_templates" => {
                let map = arguments_object(&arguments)?;
                if !map.is_empty() {
                    return Err(JsonRpcError::invalid_params(
                        "list_templates does not accept arguments",
                    )
                    .into());
                }
                return tool_result(list_templates(self.templates_dir.as_deref())?);
            }
            "list_hosts" => {
                let map = arguments_object(&arguments)?;
                if !map.is_empty() {
                    return Err(JsonRpcError::invalid_params(
                        "list_hosts does not accept arguments",
                    )
                    .into());
                }
                return tool_result(list_hosts(&self.hosts)?);
            }
            _ => {}
        }

        let host = extract_optional_host_arg(&mut arguments)?;
        if let Some(host_name) = host {
            let remote = self
                .hosts
                .connect(&host_name)
                .with_context(|| format!("connecting to remote Triage host {host_name:?}"))?;
            self.dispatch_session_tool(&remote, name, arguments, true)
        } else {
            self.dispatch_session_tool(&self.api, name, arguments, false)
        }
    }

    fn dispatch_session_tool(
        &self,
        api: &impl SessionApi,
        name: &str,
        arguments: Value,
        is_remote: bool,
    ) -> std::result::Result<Value, ToolCallError> {
        match name {
            "list_sessions" => {
                arguments_object(&arguments)?;
                tool_result(list_sessions(api)?)
            }
            "start_session" => tool_result(start_session(
                api,
                self.templates_dir.as_deref(),
                arguments,
                is_remote,
            )?),
            "shutdown_session" => tool_result(shutdown_session(api, arguments)?),
            "snapshot_session" => tool_result(snapshot_session(api, arguments)?),
            "styled_rows" => tool_result(styled_rows(api, arguments)?),
            "send_session_message" => tool_result(send_session_message(api, arguments)?),
            "receive_session_messages" => tool_result(receive_session_messages(api, arguments)?),
            "wait_for_session_message" => tool_result(wait_for_session_message(api, arguments)?),
            "wait_for_sessions" => tool_result(wait_for_sessions(api, arguments)?),
            "ack_session_messages" => tool_result(ack_session_messages(api, arguments)?),
            "chat_identity" => tool_result(chat_identity(api, arguments)?),
            "chat_channels" => tool_result(chat_channels(api, arguments)?),
            "chat_send" => tool_result(chat_send(api, arguments)?),
            "chat_read" => tool_result(chat_read(api, arguments)?),
            "chat_wait" => tool_result(chat_wait(api, arguments)?),
            "chat_signal" => tool_result(chat_signal(api, arguments)?),
            "chat_search" => tool_result(chat_search(api, arguments)?),
            other => {
                Err(JsonRpcError::invalid_params(format!("unknown Triage tool {other}")).into())
            }
        }
    }
}

fn extract_optional_host_arg(
    arguments: &mut Value,
) -> std::result::Result<Option<String>, ToolCallError> {
    let Some(map) = arguments.as_object_mut() else {
        return Ok(None);
    };
    let Some(raw) = map.remove("host") else {
        return Ok(None);
    };
    let Some(host) = raw.as_str() else {
        return Err(JsonRpcError::invalid_params("host must be a non-empty string").into());
    };
    let trimmed = host.trim();
    if trimmed.is_empty() {
        return Err(JsonRpcError::invalid_params("host must not be blank").into());
    }
    if trimmed == "local" {
        return Ok(None);
    }
    Ok(Some(trimmed.to_string()))
}

fn decode_json_rpc_request(
    line: &str,
) -> std::result::Result<JsonRpcRequest, (Value, JsonRpcError)> {
    let value = serde_json::from_str::<Value>(line)
        .map_err(|error| (Value::Null, JsonRpcError::parse_error(error.to_string())))?;
    if !value.is_object() {
        return Err((
            Value::Null,
            JsonRpcError::invalid_request("JSON-RPC request must be an object"),
        ));
    }
    let id = response_id_for_invalid_request(&value);
    if value.get("jsonrpc").and_then(Value::as_str) != Some("2.0") {
        return Err((
            id,
            JsonRpcError::invalid_request("JSON-RPC version must be \"2.0\""),
        ));
    }
    if let Some(raw_id) = value.get("id")
        && !matches!(raw_id, Value::Null | Value::String(_) | Value::Number(_))
    {
        return Err((
            Value::Null,
            JsonRpcError::invalid_request("JSON-RPC id must be a string, number, or null"),
        ));
    }
    serde_json::from_value::<JsonRpcRequest>(value).map_err(|error| {
        (
            id,
            JsonRpcError::invalid_request(format!("invalid JSON-RPC request: {error}")),
        )
    })
}

fn response_id_for_invalid_request(value: &Value) -> Value {
    let Some(id) = value.get("id") else {
        return Value::Null;
    };
    match id {
        Value::Null | Value::String(_) | Value::Number(_) => id.clone(),
        _ => Value::Null,
    }
}

fn requested_protocol_version(params: Option<Value>) -> Option<&'static str> {
    params?
        .get("protocolVersion")?
        .as_str()
        .filter(|value| !value.trim().is_empty())?;
    Some(PROTOCOL_VERSION)
}

fn tool_definitions() -> Value {
    let Value::Array(mut tools) = json!([
        {
            "name": "list_sessions",
            "title": "List Triage Sessions",
            "description": "List daemon-owned Triage sessions with current snapshots.",
            "inputSchema": {
                "type": "object",
                "properties": {}
            },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        },
        {
            "name": "start_session",
            "title": "Start Triage Session",
            "description": "Start an executable (or named Markdown role template) in a new daemon-owned terminal session. Arguments are passed directly, without shell expansion. Returns session_id; track it to manage only this worker. An ambiguous failure must be reconciled before retrying because this operation is not idempotent.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "template": { "type": "string", "minLength": 1, "description": "Optional role template name from ~/.config/triage/templates/<name>.md supplying default command, args, cwd, outlive_parent, and system instructions." },
                    "task": { "type": "string", "minLength": 1, "description": "Optional task text interpolated into {{task}}/{task} or appended as the prompt argument." },
                    "command": { "type": "string", "minLength": 1, "description": "Executable name or path, not a shell command line (required unless supplied by template)." },
                    "args": { "type": "array", "items": { "type": "string" }, "description": "Literal argv entries, appended after any template args." },
                    "cwd": { "type": "string", "minLength": 1, "description": "Absolute working directory on the daemon host (required unless supplied by template)." },
                    "rows": { "type": "integer", "minimum": 1, "maximum": 65535, "description": "PTY rows (default 24)." },
                    "cols": { "type": "integer", "minimum": 1, "maximum": 65535, "description": "PTY columns (default 80)." },
                    "parent_session_id": { "type": "string", "minLength": 1, "description": "Optional live parent session id for worker lifecycle notifications and cascade shutdown." },
                    "outlive_parent": { "type": "boolean", "description": "When true, keep this worker running after its parent session exits instead of shutting it down automatically (default from template or false)." }
                },
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": false,
                "openWorldHint": true
            }
        },
        {
            "name": "shutdown_session",
            "title": "Shutdown Triage Session",
            "description": "Stop the specified terminal session and its running work using the daemon's shutdown path. Only stop a session you currently own or that the user explicitly asked you to stop. Revalidate worker identity before using a saved ID: numeric IDs can be reused after a cold daemon restart. Returns its completed terminal output, not an agent review report. Repeated calls may fail if the session is already gone.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": { "type": "string", "minLength": 1, "description": "Exact, currently verified worker session id, or a current session explicitly selected by the user." }
                },
                "required": ["session_id"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": true,
                "idempotentHint": false,
                "openWorldHint": false
            }
        },
        {
            "name": "snapshot_session",
            "title": "Read Triage Session Snapshot",
            "description": "Read the current daemon snapshot for one Triage session.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Triage session id."
                    }
                },
                "required": ["session_id"]
            },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        },
        {
            "name": "styled_rows",
            "title": "Read Triage Styled Rows",
            "description": "Read a styled row range from one Triage session snapshot.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Triage session id."
                    },
                    "start": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Inclusive visible row index."
                    },
                    "end": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Exclusive visible row index."
                    }
                },
                "required": ["session_id", "start", "end"]
            },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        },
        {
            "name": "send_session_message",
            "title": "Send Session Message",
            "description": "Queue a direct coordination message in another session's inbox. Mail is poll-based: the target reads it with receive_session_messages or wait_for_session_message, which keeps returning it until ack_session_messages confirms it. Pass wake: true to nudge the target session if it is currently idle or waiting for input.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "from_session_id": {
                        "type": "string",
                        "description": "Sender session id (caller-asserted)."
                    },
                    "to_session_id": {
                        "type": "string",
                        "description": "Target session id."
                    },
                    "body": {
                        "type": "string",
                        "description": "Message body (required, non-blank after trimming, at most 65536 bytes; blank or oversize bodies are rejected)."
                    },
                    "wake": {
                        "type": "boolean",
                        "description": "Optional. When true, nudges the target session to check its Triage inbox if it is currently idle or waiting for input."
                    }
                },
                "required": ["from_session_id", "to_session_id", "body"]
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false
            }
        },
        {
            "name": "receive_session_messages",
            "title": "Read Session Messages",
            "description": "Peek a session's unacked inbox mail, oldest first. Poll this to check for mail; unacked mail is returned again on the next call.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Triage session id."
                    }
                },
                "required": ["session_id"]
            },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        },
        {
            "name": "wait_for_session_message",
            "title": "Wait For Session Message",
            "description": "Block until at least one unacked message is present in the session's inbox or timeout_ms elapses. Returns immediately if unacked mail is already waiting, or an empty messages list on timeout.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Triage session id."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": SESSION_MESSAGE_MAX_WAIT_TIMEOUT_MS,
                        "description": "Maximum milliseconds to wait before returning an empty messages list (default 30000, max 300000)."
                    }
                },
                "required": ["session_id"]
            },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        },
        {
            "name": "wait_for_sessions",
            "title": "Wait For Sessions",
            "description": "Block until any (or all) tracked worker sessions exit, become blocked on an approval/confirmation prompt, match output_contains, settle idle for idle_ms without an active turn, or until for_inbox_session_id receives unacked mail (or timeout_ms elapses).",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_ids": {
                        "type": "array",
                        "minItems": 1,
                        "items": { "type": "string", "minLength": 1 },
                        "description": "Worker session ids to wait on."
                    },
                    "mode": {
                        "type": "string",
                        "enum": ["any", "all"],
                        "description": "Return when any target session is ready (default) or only when all are ready."
                    },
                    "output_contains": {
                        "type": "string",
                        "description": "Optional substring to match in any visible terminal row of a waited session."
                    },
                    "idle_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Consider a session idle once it has output and stays quiet without an active turn indicator for at least this many milliseconds (default 2000; 0 disables idle trigger)."
                    },
                    "for_inbox_session_id": {
                        "type": "string",
                        "minLength": 1,
                        "description": "Optional coordinator session id; unacked mail in its inbox interrupts the wait immediately."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": SESSION_MESSAGE_MAX_WAIT_TIMEOUT_MS,
                        "description": "Maximum milliseconds to wait before returning (default 30000, max 300000)."
                    }
                },
                "required": ["session_ids"],
                "additionalProperties": false
            },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        },
        {
            "name": "ack_session_messages",
            "title": "Acknowledge Session Messages",
            "description": "Confirm receipt of inbox mail, removing it so it stops redelivering. Unknown ids are ignored.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Triage session id."
                    },
                    "message_ids": {
                        "type": "array",
                        "items": {
                            "type": "integer",
                            "minimum": 0
                        },
                        "description": "Inbox message ids to confirm."
                    }
                },
                "required": ["session_id", "message_ids"]
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        },
        {
            "name": "chat_identity",
            "title": "Register or Inspect Triage Chat Identity",
            "description": "Register or update a session's @handle and role in Triage Channels, and list known members with live daemon-inferred presence (waiting, active, idle_ready, offline). Pass session_id to register/update; omit all write fields to inspect members.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Triage session id to register or update."
                    },
                    "handle": {
                        "type": "string",
                        "description": "Preferred unique handle without '@' (e.g. 'backend-dev'). Reserved broadcast handles (channel, all, here) are rejected."
                    },
                    "role": {
                        "type": "string",
                        "description": "Short role description shown in chat member lists (e.g. 'API & database engineer')."
                    },
                    "include_members": {
                        "type": "boolean",
                        "description": "Optional (default true). Return the full member directory with live presence alongside the registered profile."
                    }
                }
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        },
        {
            "name": "chat_channels",
            "title": "Manage and List Triage Chat Channels",
            "description": "List visible channels and DMs with unread/mention counts, create a named topic channel, open or return a canonical DM channel, or join/leave a channel.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["list", "create", "dm", "open_dm", "join", "leave"],
                        "description": "Operation to perform (default 'list')."
                    },
                    "session_id": {
                        "type": "string",
                        "description": "Caller session id (required for create, dm/open_dm, join, and leave; optional for list, where it defaults to human when omitted)."
                    },
                    "include_archived": {
                        "type": "boolean",
                        "description": "Include archived channels when action is 'list'."
                    },
                    "name": {
                        "type": "string",
                        "description": "Channel slug or title (required for action 'create', e.g. 'api-contract')."
                    },
                    "kind": {
                        "type": "string",
                        "enum": ["public", "repo"],
                        "description": "Channel kind for action 'create' (default 'public')."
                    },
                    "topic": {
                        "type": "string",
                        "description": "Optional topic summary for action 'create'."
                    },
                    "member_targets": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional initial member handles or session ids to add on 'create'."
                    },
                    "targets": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Participant handles or session ids for action 'dm' (e.g. ['@reviewer'] or ['human'])."
                    },
                    "target": {
                        "type": "string",
                        "description": "Convenience single participant handle or session id for action 'dm'."
                    },
                    "channel_id": {
                        "type": "string",
                        "description": "Target channel id (required for actions 'join' and 'leave')."
                    }
                }
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false
            }
        },
        {
            "name": "chat_send",
            "title": "Send Triage Chat Message",
            "description": "Post a message to a Triage channel, DM, or thread. Inline @handle/@session mentions resolve automatically; direct @mentions and DMs wake idle targets unless wake is false, while @channel/@all/@here only wake when wake is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "channel_id": {
                        "type": "string",
                        "description": "Channel or DM id (e.g. 'general', 'repo-triage', or 'dm-...')."
                    },
                    "session_id": {
                        "type": "string",
                        "description": "Sender Triage session id."
                    },
                    "from_session_id": {
                        "type": "string",
                        "description": "Alias for session_id."
                    },
                    "body": {
                        "type": "string",
                        "description": "Non-empty message body (up to 65536 bytes)."
                    },
                    "thread_root_id": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional root message id to reply within a thread."
                    },
                    "also_broadcast_to_channel": {
                        "type": "boolean",
                        "description": "When replying in a thread, also surface the reply in the main channel timeline."
                    },
                    "mentions": {
                        "type": "array",
                        "items": { "type": "string" },
                        "description": "Optional additional target handles or session ids to mention."
                    },
                    "wake": {
                        "type": "boolean",
                        "description": "Override automatic wake routing (true wakes mentioned/broadcast targets; false suppresses wakes)."
                    }
                },
                "required": ["channel_id", "body"]
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false
            }
        },
        {
            "name": "chat_read",
            "title": "Read Triage Chat Messages",
            "description": "Read paginated channel or thread history, inspect unreads, or mark a channel read.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "channel_id": {
                        "type": "string",
                        "description": "Channel or DM id."
                    },
                    "session_id": {
                        "type": "string",
                        "description": "Viewer session id (required when mark_read, mark_only, or unread_only is true; defaults to human for read-only non-cursor reads)."
                    },
                    "thread_root_id": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional thread root message id to read one thread (includes the root message plus replies)."
                    },
                    "after_id": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Return messages strictly newer than this id."
                    },
                    "before_id": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Return messages strictly older than this id."
                    },
                    "unread_only": {
                        "type": "boolean",
                        "description": "Return only messages newer than the viewer's read cursor."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": CHAT_MAX_READ_LIMIT,
                        "description": "Maximum number of messages to return (default 50, max 200)."
                    },
                    "mark_read": {
                        "type": "boolean",
                        "description": "Advance the viewer's read cursor through the returned window (ignored on thread_root_id or before_id historical reads)."
                    },
                    "mark_only": {
                        "type": "boolean",
                        "description": "Only advance the viewer's read cursor without fetching messages."
                    },
                    "last_read_id": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Explicit read cursor target when mark_only is true."
                    }
                },
                "required": ["channel_id"]
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        },
        {
            "name": "chat_wait",
            "title": "Wait For Triage Chat Messages",
            "description": "Block up to timeout_ms until new chat messages arrive in a specific channel/thread or across all joined/mentioned channels.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "session_id": {
                        "type": "string",
                        "description": "Waiting session id."
                    },
                    "channel_id": {
                        "type": "string",
                        "description": "Optional channel id filter; omit to watch all joined channels and DMs."
                    },
                    "thread_root_id": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Optional thread root id filter."
                    },
                    "mentions_only": {
                        "type": "boolean",
                        "description": "When true, wake/return only for DMs or messages mentioning this session."
                    },
                    "after_id": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Optional baseline message id; defaults to the session's read cursor."
                    },
                    "mark_read": {
                        "type": "boolean",
                        "description": "Advance the session's read cursor through matched messages (ignored when thread_root_id is set)."
                    },
                    "timeout_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "maximum": CHAT_MAX_WAIT_TIMEOUT_MS,
                        "description": "Maximum milliseconds to wait before returning empty (default 30000, max 300000)."
                    }
                },
                "required": ["session_id"]
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        },
        {
            "name": "chat_signal",
            "title": "Apply Structured Chat Signal",
            "description": "Add, claim exclusively, or remove a typed workflow signal (ack, claim, working, blocked, done, approved, rejected, or custom) on a chat message.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "channel_id": {
                        "type": "string",
                        "description": "Channel or DM id containing the message."
                    },
                    "message_id": {
                        "type": "integer",
                        "minimum": 1,
                        "description": "Target message id."
                    },
                    "session_id": {
                        "type": "string",
                        "description": "Acting session id."
                    },
                    "signal": {
                        "type": "string",
                        "description": "Signal kind: ack, claim, working, blocked, done, approved, rejected, or custom tag."
                    },
                    "note": {
                        "type": "string",
                        "description": "Optional short status note (up to 512 bytes)."
                    },
                    "remove": {
                        "type": "boolean",
                        "description": "Remove the caller's signal of this kind instead of setting it."
                    },
                    "exclusive_claim": {
                        "type": "boolean",
                        "description": "Enforce atomic first-writer-wins claim semantics so two agents do not claim the same work item."
                    }
                },
                "required": ["channel_id", "message_id", "session_id", "signal"]
            },
            "annotations": {
                "readOnlyHint": false,
                "destructiveHint": false,
                "idempotentHint": false,
                "openWorldHint": false
            }
        },
        {
            "name": "chat_search",
            "title": "Search Triage Chat History",
            "description": "Search persisted Triage chat history across channels by text query, channel, author, mention, signal, or timestamp.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Case-insensitive substring match against message bodies (use author or mention to match handles)."
                    },
                    "session_id": {
                        "type": "string",
                        "description": "Optional viewer session ID (needed to include private agent DMs for that session; defaults to human)."
                    },
                    "channel_id": {
                        "type": "string",
                        "description": "Optional channel id filter."
                    },
                    "author": {
                        "type": "string",
                        "description": "Optional author handle or actor id filter."
                    },
                    "mention": {
                        "type": "string",
                        "description": "Optional mentioned handle or actor id filter."
                    },
                    "signal": {
                        "type": "string",
                        "description": "Optional workflow signal kind filter (e.g. 'blocked', 'claim')."
                    },
                    "since_ms": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "Only return messages with created_at_ms >= since_ms."
                    },
                    "limit": {
                        "type": "integer",
                        "minimum": 1,
                        "maximum": CHAT_MAX_SEARCH_LIMIT,
                        "description": "Maximum number of results to return (default 25, max 100)."
                    }
                }
            },
            "annotations": {
                "readOnlyHint": true,
                "destructiveHint": false,
                "idempotentHint": true,
                "openWorldHint": false
            }
        }
    ]) else {
        unreachable!();
    };
    tools.push(json!({
        "name": "list_templates",
        "title": "List Role Templates",
        "description": "List available Markdown worker role templates from ~/.config/triage/templates.",
        "inputSchema": {
            "type": "object",
            "properties": {},
            "additionalProperties": false
        },
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        }
    }));
    tools.push(json!({
        "name": "list_hosts",
        "title": "List Configured Triage Hosts",
        "description": "List configured remote Triage daemons from ~/.config/triage/hosts.toml available for cross-host delegation via the optional host parameter.",
        "inputSchema": {
            "type": "object",
            "properties": {},
            "additionalProperties": false
        },
        "annotations": {
            "readOnlyHint": true,
            "destructiveHint": false,
            "idempotentHint": true,
            "openWorldHint": false
        }
    }));
    tools.extend(workers::definitions());
    for tool in &mut tools {
        let name = tool.get("name").and_then(Value::as_str).unwrap_or("");
        if !matches!(name, "list_hosts" | "list_templates")
            && !workers::TOOL_NAMES.contains(&name)
            && let Some(props) = tool
                .pointer_mut("/inputSchema/properties")
                .and_then(Value::as_object_mut)
        {
            props.insert(
                "host".to_string(),
                json!({
                    "type": "string",
                    "minLength": 1,
                    "description": "Optional configured host name from ~/.config/triage/hosts.toml (or \"local\" for this machine)."
                }),
            );
        }
    }
    Value::Array(tools)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartSessionArguments {
    #[serde(default)]
    template: Option<String>,
    #[serde(default)]
    task: Option<String>,
    #[serde(default)]
    command: Option<String>,
    #[serde(default)]
    args: Vec<String>,
    #[serde(default)]
    cwd: Option<String>,
    #[serde(default = "default_session_rows")]
    rows: usize,
    #[serde(default = "default_session_cols")]
    cols: usize,
    #[serde(default)]
    parent_session_id: Option<String>,
    #[serde(default)]
    outlive_parent: Option<bool>,
}

fn default_session_rows() -> usize {
    SessionSize::default().rows
}

fn default_session_cols() -> usize {
    SessionSize::default().cols
}

fn list_templates(dir: Option<&Path>) -> std::result::Result<Value, ToolCallError> {
    let entries = match dir {
        Some(path) => templates::list_templates(path).context("listing role templates")?,
        None => Vec::new(),
    };
    Ok(json!({
        "directory": dir.map(|path| path.display().to_string()),
        "templates": entries,
    }))
}

fn list_hosts<H: HostBackend>(hosts: &H) -> std::result::Result<Value, ToolCallError> {
    let entries = hosts
        .summaries()
        .context("listing configured Triage hosts")?;
    Ok(json!({
        "local": true,
        "hosts": entries,
    }))
}

fn start_session(
    api: &impl SessionApi,
    templates_dir: Option<&Path>,
    arguments: Value,
    is_remote: bool,
) -> std::result::Result<Value, ToolCallError> {
    let raw_map = arguments_object(&arguments)?;
    let explicit_null_cwd = raw_map.get("cwd").is_some_and(Value::is_null);
    let arguments: StartSessionArguments = serde_json::from_value(arguments).map_err(|error| {
        JsonRpcError::invalid_params(format!("invalid start_session arguments: {error}"))
    })?;
    if explicit_null_cwd {
        return Err(
            JsonRpcError::invalid_params("cwd must be an absolute path string, not null").into(),
        );
    }
    if let Some(cmd) = arguments.command.as_deref() {
        if cmd.trim().is_empty() {
            return Err(JsonRpcError::invalid_params("command must be non-blank").into());
        }
        if cmd.contains('\0') {
            return Err(JsonRpcError::invalid_params(
                "command and args must not contain NUL bytes",
            )
            .into());
        }
    }
    if let Some(raw_cwd) = arguments.cwd.as_deref() {
        validate_start_session_cwd(raw_cwd, is_remote)?;
    }
    if arguments.args.iter().any(|arg| arg.contains('\0')) {
        return Err(
            JsonRpcError::invalid_params("command and args must not contain NUL bytes").into(),
        );
    }

    let loaded_template = match arguments.template.as_deref() {
        Some(name) => {
            templates::validate_template_name(name)
                .map_err(|error| JsonRpcError::invalid_params(error.to_string()))?;
            let dir = templates_dir.ok_or_else(|| {
                JsonRpcError::invalid_params("templates directory could not be resolved")
            })?;
            Some(
                templates::load_template(dir, name)
                    .map_err(|error| JsonRpcError::invalid_params(error.to_string()))?,
            )
        }
        None => None,
    };

    let resolved = templates::resolve_template_launch(
        loaded_template.as_ref(),
        arguments.command,
        arguments.args,
        arguments.cwd,
        arguments.outlive_parent,
        arguments.task,
    )
    .map_err(|error| JsonRpcError::invalid_params(error.to_string()))?;

    if resolved.command.trim().is_empty() {
        return Err(JsonRpcError::invalid_params("command must be non-blank").into());
    }
    if resolved.command.contains('\0') || resolved.args.iter().any(|arg| arg.contains('\0')) {
        return Err(
            JsonRpcError::invalid_params("command and args must not contain NUL bytes").into(),
        );
    }
    let cwd = validate_start_session_cwd(&resolved.cwd, is_remote)?;
    let parent_session_id = arguments
        .parent_session_id
        .map(SessionId::new)
        .transpose()
        .map_err(|error| JsonRpcError::invalid_params(error.to_string()))?;
    let mut request = StartSessionRequest::new(resolved.command);
    request.args = resolved.args;
    request.cwd = Some(cwd);
    request.size = session_size_for_grid(arguments.rows, arguments.cols);
    request.parent_session_id = parent_session_id;
    request.outlive_parent = resolved.outlive_parent;
    request
        .validate()
        .map_err(|error| JsonRpcError::invalid_params(error.to_string()))?;
    let session_id = api.start_session(request).context("starting session")?;
    Ok(json!({ "session_id": session_id }))
}

fn session_size_for_grid(rows: usize, cols: usize) -> SessionSize {
    let max_px = usize::from(u16::MAX);
    let (pixel_width, pixel_height) = match (cols.checked_mul(10), rows.checked_mul(20)) {
        (Some(w), Some(h)) if w <= max_px && h <= max_px => (w, h),
        _ => (0, 0),
    };
    SessionSize {
        rows,
        cols,
        pixel_width,
        pixel_height,
        dpi: SessionSize::default().dpi,
    }
}

fn is_remote_absolute_cwd(raw: &str) -> bool {
    if raw.starts_with('/') || raw.starts_with(r"\\") {
        return true;
    }
    let bytes = raw.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

fn validate_start_session_cwd(
    raw_cwd: &str,
    is_remote: bool,
) -> std::result::Result<PathBuf, ToolCallError> {
    let trimmed = raw_cwd.trim();
    if trimmed.is_empty() || raw_cwd.contains('\0') {
        return Err(
            JsonRpcError::invalid_params("cwd must be an absolute path without NUL bytes").into(),
        );
    }
    if is_remote {
        if !is_remote_absolute_cwd(trimmed) {
            return Err(JsonRpcError::invalid_params(
                "cwd must be an absolute path without NUL bytes",
            )
            .into());
        }
        return Ok(PathBuf::from(trimmed));
    }
    let parsed = normalize_cwd(PathBuf::from(raw_cwd))?;
    if !parsed.is_absolute() {
        return Err(
            JsonRpcError::invalid_params("cwd must be an absolute path without NUL bytes").into(),
        );
    }
    Ok(parsed)
}

fn normalize_cwd(cwd: PathBuf) -> std::result::Result<PathBuf, ToolCallError> {
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        let mut components = cwd.components();
        if let Some(Component::Prefix(prefix)) = components.next() {
            match prefix.kind() {
                Prefix::VerbatimDisk(disk) => {
                    let drive = [disk.to_ascii_uppercase(), b':'];
                    let mut normalized = PathBuf::from(std::str::from_utf8(&drive).unwrap_or("C:"));
                    for c in components {
                        normalized.push(c.as_os_str());
                    }
                    return Ok(normalized);
                }
                Prefix::VerbatimUNC(server, share) => {
                    let mut unc = OsString::from(r"\\");
                    unc.push(server);
                    unc.push(r"\");
                    unc.push(share);
                    let mut normalized = PathBuf::from(unc);
                    for c in components {
                        normalized.push(c.as_os_str());
                    }
                    return Ok(normalized);
                }
                Prefix::Verbatim(_) | Prefix::DeviceNS(_) => {
                    return Err(JsonRpcError::invalid_params(
                        "cwd must not use raw Windows device or verbatim namespaces",
                    )
                    .into());
                }
                _ => {}
            }
        }
    }
    Ok(cwd)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ShutdownSessionArguments {
    session_id: String,
}

fn shutdown_session(
    api: &impl SessionApi,
    arguments: Value,
) -> std::result::Result<Value, ToolCallError> {
    arguments_object(&arguments)?;
    let arguments: ShutdownSessionArguments =
        serde_json::from_value(arguments).map_err(|error| {
            JsonRpcError::invalid_params(format!("invalid shutdown_session arguments: {error}"))
        })?;
    let session_id = SessionId::new(arguments.session_id)
        .map_err(|error| JsonRpcError::invalid_params(error.to_string()))?;
    let completed = api
        .shutdown_session(session_id.clone())
        .with_context(|| format!("shutting down session {session_id}"))?;
    Ok(json!({ "session_id": session_id, "completed": completed }))
}

fn list_sessions(api: &impl SessionApi) -> Result<Value> {
    let session_ids = api.list_sessions().context("listing sessions")?;
    // Labels are enrichment, not the feature: a layout failure (or a daemon
    // predating the rail-layout call) degrades to unlabeled sessions rather
    // than failing the whole read.
    let layout = api.get_rail_layout().unwrap_or_default();
    let mut sessions = Vec::with_capacity(session_ids.len());
    for session_id in session_ids {
        let snapshot = match api.snapshot_session(session_id.clone()) {
            Ok(snapshot) => snapshot,
            Err(error) if is_transient_session_gone_error(&error) => continue,
            Err(error) => {
                return Err(error)
                    .with_context(|| format!("reading snapshot for session {session_id}"));
            }
        };
        let custom_label: Option<&String> = layout.custom_labels.get(session_id.as_str());
        sessions.push(json!({
            "id": session_id,
            "custom_label": custom_label,
            "snapshot": snapshot
        }));
    }

    Ok(json!({ "sessions": sessions }))
}

fn is_transient_session_gone_error(error: &anyhow::Error) -> bool {
    let msg = format!("{error:#}");
    msg.contains("not found") || msg.contains("session is shutting down")
}

fn snapshot_session(
    api: &impl SessionApi,
    arguments: Value,
) -> std::result::Result<Value, ToolCallError> {
    let arguments = arguments_object(&arguments)?;
    let session_id = session_id_arg(arguments)?;
    let snapshot = api
        .snapshot_session(session_id.clone())
        .with_context(|| format!("reading snapshot for session {session_id}"))?;

    Ok(json!({
        "session_id": session_id,
        "snapshot": snapshot
    }))
}

fn styled_rows(
    api: &impl SessionApi,
    arguments: Value,
) -> std::result::Result<Value, ToolCallError> {
    let arguments = arguments_object(&arguments)?;
    let request = StyledRowsRequest {
        session_id: session_id_arg(arguments)?,
        start: required_usize(arguments, "start")?,
        end: required_usize(arguments, "end")?,
    };
    if request.end < request.start {
        return Err(JsonRpcError::invalid_params(
            "styled_rows end must be greater than or equal to start",
        )
        .into());
    }

    let response = api
        .styled_rows(request.clone())
        .with_context(|| format!("reading styled rows for session {}", request.session_id))?;

    Ok(json!({
        "session_id": request.session_id,
        "output_seq": response.output_seq,
        "start": response.start,
        "rows": response.rows
    }))
}

fn send_session_message(
    api: &impl SessionApi,
    arguments: Value,
) -> std::result::Result<Value, ToolCallError> {
    let arguments = arguments_object(&arguments)?;
    let from = named_session_id_arg(arguments, "from_session_id")?;
    let to = named_session_id_arg(arguments, "to_session_id")?;
    let body = required_string(arguments, "body")?.to_string();
    let wake = optional_bool(arguments, "wake")?.unwrap_or(false);

    let response = api
        .send_session_message_with_options(SendSessionMessageRequest {
            from: from.clone(),
            to: to.clone(),
            body,
            wake,
        })
        .with_context(|| format!("sending message from session {from} to session {to}"))?;

    Ok(json!({
        "message_id": response.message_id,
        "woke": response.woke,
    }))
}

fn receive_session_messages(
    api: &impl SessionApi,
    arguments: Value,
) -> std::result::Result<Value, ToolCallError> {
    let arguments = arguments_object(&arguments)?;
    let session_id = session_id_arg(arguments)?;
    let messages = api
        .receive_session_messages(session_id.clone())
        .with_context(|| format!("reading messages for session {session_id}"))?;

    Ok(format_session_messages_result(session_id, &messages))
}

fn wait_for_session_message(
    api: &impl SessionApi,
    arguments: Value,
) -> std::result::Result<Value, ToolCallError> {
    let arguments = arguments_object(&arguments)?;
    let session_id = session_id_arg(arguments)?;
    let timeout_ms =
        optional_u64(arguments, "timeout_ms")?.unwrap_or(SESSION_MESSAGE_DEFAULT_WAIT_TIMEOUT_MS);
    if timeout_ms > SESSION_MESSAGE_MAX_WAIT_TIMEOUT_MS {
        return Err(JsonRpcError::invalid_params(format!(
            "timeout_ms must be at most {SESSION_MESSAGE_MAX_WAIT_TIMEOUT_MS}"
        ))
        .into());
    }

    let messages = api
        .wait_for_session_messages(WaitForSessionMessagesRequest {
            session_id: session_id.clone(),
            timeout_ms,
        })
        .with_context(|| format!("waiting for messages for session {session_id}"))?;

    Ok(format_session_messages_result(session_id, &messages))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WaitForSessionsArguments {
    session_ids: Vec<String>,
    #[serde(default)]
    mode: WaitForSessionsMode,
    #[serde(default)]
    output_contains: Option<String>,
    #[serde(default = "default_wait_idle_ms_arg")]
    idle_ms: u64,
    #[serde(default)]
    for_inbox_session_id: Option<String>,
    #[serde(default = "default_wait_timeout_ms_arg")]
    timeout_ms: u64,
}

fn default_wait_idle_ms_arg() -> u64 {
    SESSION_WAIT_DEFAULT_IDLE_MS
}

fn default_wait_timeout_ms_arg() -> u64 {
    SESSION_MESSAGE_DEFAULT_WAIT_TIMEOUT_MS
}

fn wait_for_sessions(
    api: &impl SessionApi,
    arguments: Value,
) -> std::result::Result<Value, ToolCallError> {
    arguments_object(&arguments)?;
    let arguments: WaitForSessionsArguments =
        serde_json::from_value(arguments).map_err(|error| {
            JsonRpcError::invalid_params(format!("invalid wait_for_sessions arguments: {error}"))
        })?;
    if arguments.session_ids.is_empty() {
        return Err(JsonRpcError::invalid_params(
            "session_ids must contain at least one session id",
        )
        .into());
    }
    if arguments.timeout_ms > SESSION_MESSAGE_MAX_WAIT_TIMEOUT_MS {
        return Err(JsonRpcError::invalid_params(format!(
            "timeout_ms must be at most {SESSION_MESSAGE_MAX_WAIT_TIMEOUT_MS}"
        ))
        .into());
    }
    let session_ids = arguments
        .session_ids
        .into_iter()
        .map(SessionId::new)
        .collect::<Result<Vec<_>>>()
        .map_err(|error| JsonRpcError::invalid_params(error.to_string()))?;
    let for_inbox_session_id = arguments
        .for_inbox_session_id
        .map(SessionId::new)
        .transpose()
        .map_err(|error| JsonRpcError::invalid_params(error.to_string()))?;
    let response = api
        .wait_for_sessions(WaitForSessionsRequest {
            session_ids,
            mode: arguments.mode,
            output_contains: arguments.output_contains,
            idle_ms: arguments.idle_ms,
            for_inbox_session_id,
            timeout_ms: arguments.timeout_ms,
        })
        .context("waiting for sessions")?;
    Ok(json!(response))
}

fn format_session_messages_result(
    session_id: SessionId,
    messages: &[triage_core::session::SessionMessage],
) -> Value {
    json!({
        "session_id": session_id,
        "messages": messages
            .iter()
            .map(|message| json!({
                "id": message.id,
                "from_session_id": message.from,
                "body": message.body,
                "sent_at_ms": message.sent_at_ms,
            }))
            .collect::<Vec<_>>(),
    })
}

fn ack_session_messages(
    api: &impl SessionApi,
    arguments: Value,
) -> std::result::Result<Value, ToolCallError> {
    let arguments = arguments_object(&arguments)?;
    let session_id = session_id_arg(arguments)?;
    let message_ids = required_u64_list(arguments, "message_ids")?;
    api.ack_session_messages(session_id, message_ids)
        .context("acknowledging session messages")?;

    Ok(json!({ "ok": true }))
}

fn chat_identity(
    api: &impl SessionApi,
    arguments: Value,
) -> std::result::Result<Value, ToolCallError> {
    let arguments = arguments_object(&arguments)?;
    let session_id = optional_session_id_arg(arguments, "session_id")?;
    let handle = match optional_non_empty_string(arguments, "handle")? {
        Some(raw) => Some(
            triage_core::chat::normalize_handle(raw)
                .map_err(|e| JsonRpcError::invalid_params(format!("invalid handle: {e}")))?,
        ),
        None => None,
    };
    let role = match optional_string_allow_empty(arguments, "role")? {
        Some(raw) => {
            if raw.chars().any(char::is_control) {
                return Err(JsonRpcError::invalid_params(
                    "role must not contain control characters",
                )
                .into());
            }
            validate_mcp_str_len(raw, triage_core::chat::CHAT_ROLE_MAX_LEN * 4, "role")?;
            validate_mcp_str_len(raw.trim(), triage_core::chat::CHAT_ROLE_MAX_LEN, "role")?;
            Some(raw.to_string())
        }
        None => None,
    };
    let include_members = optional_bool(arguments, "include_members")?.unwrap_or(true);

    if (handle.is_some() || role.is_some()) && session_id.is_none() {
        return Err(JsonRpcError::invalid_params(
            "session_id is required when setting handle or role",
        )
        .into());
    }

    let profile = if let Some(sid) = session_id {
        Some(
            api.chat_register_profile(ChatRegisterProfileRequest {
                actor: ChatActorSpec::for_session(sid),
                handle,
                role,
            })
            .context("registering chat identity")?,
        )
    } else {
        None
    };

    let members = if include_members {
        Some(api.chat_list_members().context("listing chat members")?)
    } else {
        None
    };

    Ok(json!({
        "profile": profile,
        "members": members,
    }))
}

fn chat_channels(
    api: &impl SessionApi,
    arguments: Value,
) -> std::result::Result<Value, ToolCallError> {
    let arguments = arguments_object(&arguments)?;
    let action = optional_non_empty_string(arguments, "action")?.unwrap_or("list");
    let session_id = optional_session_id_arg(arguments, "session_id")?;
    let actor = actor_spec_from_optional_session(session_id.clone());

    match action {
        "list" => {
            let include_archived = optional_bool(arguments, "include_archived")?.unwrap_or(false);
            let channels = api
                .chat_list_channels(ChatListChannelsRequest {
                    viewer: actor,
                    include_archived,
                })
                .context("listing chat channels")?;
            Ok(json!({ "channels": channels }))
        }
        "create" => {
            if session_id.is_none() {
                return Err(JsonRpcError::invalid_params(
                    "session_id is required for action 'create'",
                )
                .into());
            }
            let raw_name = required_string(arguments, "name")?;
            validate_mcp_str_len(raw_name, triage_core::chat::CHAT_TARGET_MAX_LEN, "name")?;
            let name = trim_no_control_non_empty(raw_name, "name")?.to_string();
            let slug = triage_core::chat::normalize_channel_slug(&name)
                .map_err(|e| JsonRpcError::invalid_params(format!("invalid name: {e}")))?;
            if slug.starts_with("dm-") {
                return Err(JsonRpcError::invalid_params(
                    "channel names starting with 'dm-' are reserved for direct message channels",
                )
                .into());
            }
            let kind = match optional_non_empty_string(arguments, "kind")? {
                None | Some("public") => Some(ChannelKind::Public),
                Some("repo") => Some(ChannelKind::Repo),
                Some(other) => {
                    return Err(JsonRpcError::invalid_params(format!(
                        "unsupported channel kind '{other}' (expected 'public' or 'repo')"
                    ))
                    .into());
                }
            };
            let topic = match optional_string_allow_empty(arguments, "topic")? {
                Some(raw) => {
                    if raw.chars().any(char::is_control) {
                        return Err(JsonRpcError::invalid_params(
                            "topic must not contain control characters",
                        )
                        .into());
                    }
                    validate_mcp_str_len(raw, triage_core::chat::CHAT_TOPIC_MAX_LEN * 4, "topic")?;
                    validate_mcp_str_len(
                        raw.trim(),
                        triage_core::chat::CHAT_TOPIC_MAX_LEN,
                        "topic",
                    )?;
                    Some(raw.to_string())
                }
                None => None,
            };
            let member_targets =
                optional_string_list(arguments, "member_targets")?.unwrap_or_default();
            validate_mcp_chat_string_vec(&member_targets, "member_targets")?;
            let channel = api
                .chat_create_channel(ChatCreateChannelRequest {
                    name,
                    kind,
                    topic,
                    creator: actor,
                    member_targets,
                })
                .context("creating chat channel")?;
            Ok(json!({ "channel": channel }))
        }
        "dm" | "open_dm" => {
            if session_id.is_none() {
                return Err(JsonRpcError::invalid_params(format!(
                    "session_id is required for action '{action}'"
                ))
                .into());
            }
            let mut targets = optional_string_list(arguments, "targets")?.unwrap_or_default();
            if let Some(single) = optional_non_empty_string(arguments, "target")? {
                targets.push(single.to_string());
            }
            if targets.is_empty() {
                return Err(JsonRpcError::invalid_params(format!(
                    "targets (or target) must specify at least one participant for action '{action}'"
                ))
                .into());
            }
            validate_mcp_chat_string_vec(&targets, "targets")?;
            let channel = api
                .chat_open_dm(ChatOpenDmRequest {
                    requester: actor,
                    targets,
                })
                .context("opening DM channel")?;
            Ok(json!({ "channel": channel }))
        }
        "join" | "leave" => {
            if session_id.is_none() {
                return Err(JsonRpcError::invalid_params(format!(
                    "session_id is required for action '{action}'"
                ))
                .into());
            }
            let channel_id = channel_id_arg(arguments, "channel_id")?;
            let channel = api
                .chat_join_leave_channel(ChatJoinLeaveChannelRequest {
                    channel_id,
                    actor,
                    join: action == "join",
                })
                .with_context(|| format!("updating membership for action '{action}'"))?;
            Ok(json!({ "channel": channel }))
        }
        other => Err(JsonRpcError::invalid_params(format!(
            "unknown chat_channels action '{other}' (expected list, create, dm, open_dm, join, or leave)"
        ))
        .into()),
    }
}

fn chat_send(api: &impl SessionApi, arguments: Value) -> std::result::Result<Value, ToolCallError> {
    let arguments = arguments_object(&arguments)?;
    let channel_id = channel_id_arg(arguments, "channel_id")?;
    let session_id = match optional_session_id_arg(arguments, "session_id")? {
        Some(sid) => sid,
        None => named_session_id_arg(arguments, "from_session_id").map_err(|err| match err {
            ToolCallError::Protocol(ref rpc)
                if rpc.message == "from_session_id must be a non-empty string" =>
            {
                JsonRpcError::invalid_params(
                    "session_id (or from_session_id) must be a non-empty string",
                )
                .into()
            }
            other => other,
        })?,
    };
    let body = required_string(arguments, "body")?.to_string();
    validate_mcp_str_len(&body, triage_core::chat::CHAT_MESSAGE_MAX_BODY_LEN, "body")?;
    let thread_root_id = optional_positive_u64(arguments, "thread_root_id")?;
    let also_broadcast_to_channel =
        optional_bool(arguments, "also_broadcast_to_channel")?.unwrap_or(false);
    let mentions = optional_string_list(arguments, "mentions")?.unwrap_or_default();
    validate_mcp_chat_string_vec(&mentions, "mentions")?;
    for mention in &mentions {
        let target = mention.trim().trim_start_matches('@');
        if target.is_empty() {
            return Err(JsonRpcError::invalid_params("mention target must not be empty").into());
        }
        if target.chars().any(char::is_whitespace) {
            return Err(
                JsonRpcError::invalid_params("mention target must not contain whitespace").into(),
            );
        }
        if target.len() > 192 {
            return Err(JsonRpcError::invalid_params("mention target exceeds 192 bytes").into());
        }
    }
    let wake = optional_bool(arguments, "wake")?;

    let response = api
        .chat_send_message(ChatSendMessageRequest {
            channel_id: channel_id.clone(),
            thread_root_id,
            also_broadcast_to_channel,
            sender: ChatActorSpec::for_session(session_id),
            body,
            mentions,
            wake,
        })
        .with_context(|| format!("sending chat message to channel {channel_id}"))?;

    Ok(serde_json::to_value(response).context("serializing chat_send response")?)
}

fn chat_read(api: &impl SessionApi, arguments: Value) -> std::result::Result<Value, ToolCallError> {
    let arguments = arguments_object(&arguments)?;
    let channel_id = channel_id_arg(arguments, "channel_id")?;
    let session_id = optional_session_id_arg(arguments, "session_id")?;
    let mark_only = optional_bool(arguments, "mark_only")?.unwrap_or(false);
    let last_read_id = optional_u64(arguments, "last_read_id")?;
    let thread_root_id = optional_positive_u64(arguments, "thread_root_id")?;
    let after_id = optional_u64(arguments, "after_id")?;
    let before_id = optional_positive_u64(arguments, "before_id")?;
    let unread_only = optional_bool(arguments, "unread_only")?.unwrap_or(false);
    let limit = optional_usize(arguments, "limit")?;
    if let Some(limit) = limit
        && (limit == 0 || limit > CHAT_MAX_READ_LIMIT)
    {
        return Err(JsonRpcError::invalid_params(format!(
            "limit must be between 1 and {CHAT_MAX_READ_LIMIT}"
        ))
        .into());
    }
    let mark_read = optional_bool(arguments, "mark_read")?.unwrap_or(false);

    if (mark_only || mark_read || unread_only) && session_id.is_none() {
        return Err(JsonRpcError::invalid_params(
            "session_id is required when mark_read, mark_only, or unread_only is true",
        )
        .into());
    }
    let viewer = actor_spec_from_optional_session(session_id);

    if mark_only {
        if thread_root_id.is_some()
            || after_id.is_some()
            || before_id.is_some()
            || unread_only
            || limit.is_some()
            || mark_read
        {
            return Err(JsonRpcError::invalid_params(
                "mark_only cannot be combined with thread_root_id, after_id, before_id, unread_only, limit, or mark_read",
            )
            .into());
        }
        let channel = api
            .chat_mark_read(ChatMarkReadRequest {
                channel_id: channel_id.clone(),
                viewer,
                last_read_id,
            })
            .with_context(|| format!("marking chat channel {channel_id} read"))?;
        return Ok(json!({ "channel": channel }));
    }

    if last_read_id.is_some() {
        return Err(JsonRpcError::invalid_params("last_read_id requires mark_only: true").into());
    }

    let response = api
        .chat_read_messages(ChatReadMessagesRequest {
            channel_id: channel_id.clone(),
            thread_root_id,
            viewer,
            after_id,
            before_id,
            unread_only,
            limit,
            mark_read,
        })
        .with_context(|| format!("reading chat channel {channel_id}"))?;

    Ok(serde_json::to_value(response).context("serializing chat_read response")?)
}

fn chat_wait(api: &impl SessionApi, arguments: Value) -> std::result::Result<Value, ToolCallError> {
    let arguments = arguments_object(&arguments)?;
    let session_id = session_id_arg(arguments)?;
    let channel_id = optional_channel_id_arg(arguments, "channel_id")?;
    let thread_root_id = optional_positive_u64(arguments, "thread_root_id")?;
    let mentions_only = optional_bool(arguments, "mentions_only")?.unwrap_or(false);
    let after_id = optional_u64(arguments, "after_id")?;
    let mark_read = optional_bool(arguments, "mark_read")?.unwrap_or(false);
    let timeout_ms = optional_u64(arguments, "timeout_ms")?.unwrap_or(CHAT_DEFAULT_WAIT_TIMEOUT_MS);
    if timeout_ms > CHAT_MAX_WAIT_TIMEOUT_MS {
        return Err(JsonRpcError::invalid_params(format!(
            "timeout_ms must be at most {CHAT_MAX_WAIT_TIMEOUT_MS}"
        ))
        .into());
    }

    let response = api
        .chat_wait(ChatWaitRequest {
            actor: ChatActorSpec::for_session(session_id),
            channel_id,
            thread_root_id,
            mentions_only,
            after_id,
            mark_read,
            timeout_ms,
        })
        .context("waiting for chat messages")?;

    Ok(serde_json::to_value(response).context("serializing chat_wait response")?)
}

fn chat_signal(
    api: &impl SessionApi,
    arguments: Value,
) -> std::result::Result<Value, ToolCallError> {
    let arguments = arguments_object(&arguments)?;
    let channel_id = channel_id_arg(arguments, "channel_id")?;
    let message_id = required_positive_u64(arguments, "message_id")?;
    let session_id = session_id_arg(arguments)?;
    let signal = ChatSignalKind::parse(required_string(arguments, "signal")?)
        .map_err(|e| JsonRpcError::invalid_params(format!("invalid signal: {e}")))?;
    let note = match optional_string_allow_empty(arguments, "note")? {
        Some(raw) => {
            if raw
                .chars()
                .any(|c| c.is_control() && c != '\n' && c != '\t' && c != '\r')
            {
                return Err(JsonRpcError::invalid_params(
                    "note must not contain control characters",
                )
                .into());
            }
            validate_mcp_str_len(raw, triage_core::chat::CHAT_SIGNAL_NOTE_MAX_LEN * 4, "note")?;
            let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
            validate_mcp_str_len(
                normalized.trim(),
                triage_core::chat::CHAT_SIGNAL_NOTE_MAX_LEN,
                "note",
            )?;
            Some(raw.to_string())
        }
        None => None,
    };
    let remove = optional_bool(arguments, "remove")?.unwrap_or(false);
    let exclusive_claim = optional_bool(arguments, "exclusive_claim")?.unwrap_or(false);

    let response = api
        .chat_signal(ChatSignalRequest {
            channel_id,
            message_id,
            actor: ChatActorSpec::for_session(session_id),
            signal,
            note,
            remove,
            exclusive_claim,
        })
        .context("applying chat signal")?;

    Ok(serde_json::to_value(response).context("serializing chat_signal response")?)
}

fn chat_search(
    api: &impl SessionApi,
    arguments: Value,
) -> std::result::Result<Value, ToolCallError> {
    let arguments = arguments_object(&arguments)?;
    let viewer =
        actor_spec_from_optional_session(optional_session_id_arg(arguments, "session_id")?);
    let query = optional_non_empty_string(arguments, "query")?.map(str::to_string);
    if let Some(ref q) = query {
        validate_mcp_str_len(q, triage_core::chat::CHAT_SEARCH_QUERY_MAX_LEN, "query")?;
    }
    let channel_id = optional_channel_id_arg(arguments, "channel_id")?;
    let author = optional_non_empty_string(arguments, "author")?.map(str::to_string);
    if let Some(ref a) = author {
        validate_mcp_str_len(a, triage_core::chat::CHAT_TARGET_MAX_LEN, "author")?;
    }
    let mention = optional_non_empty_string(arguments, "mention")?.map(str::to_string);
    if let Some(ref m) = mention {
        validate_mcp_str_len(m, triage_core::chat::CHAT_TARGET_MAX_LEN, "mention")?;
    }
    let signal = match optional_non_empty_string(arguments, "signal")? {
        Some(raw) => Some(
            ChatSignalKind::parse(raw)
                .map_err(|e| JsonRpcError::invalid_params(format!("invalid signal filter: {e}")))?,
        ),
        None => None,
    };
    let since_ms = optional_u64(arguments, "since_ms")?;
    let limit = optional_usize(arguments, "limit")?;
    if let Some(limit) = limit
        && (limit == 0 || limit > CHAT_MAX_SEARCH_LIMIT)
    {
        return Err(JsonRpcError::invalid_params(format!(
            "limit must be between 1 and {CHAT_MAX_SEARCH_LIMIT}"
        ))
        .into());
    }

    let messages = api
        .chat_search(ChatSearchRequest {
            viewer,
            query,
            channel_id,
            author,
            mention,
            signal,
            since_ms,
            limit,
        })
        .context("searching chat messages")?;

    Ok(json!({ "messages": messages }))
}

fn tool_result(structured_content: Value) -> std::result::Result<Value, ToolCallError> {
    let text = serde_json::to_string_pretty(&structured_content)
        .context("serializing tool result")
        .map_err(ToolCallError::Tool)?;
    Ok(json!({
        "content": [
            {
                "type": "text",
                "text": text
            }
        ],
        "structuredContent": structured_content,
        "isError": false
    }))
}

fn tool_error(error: anyhow::Error) -> Value {
    json!({
        "content": [
            {
                "type": "text",
                "text": format!("{error:#}")
            }
        ],
        "isError": true
    })
}

fn arguments_object(
    arguments: &Value,
) -> std::result::Result<&serde_json::Map<String, Value>, ToolCallError> {
    arguments
        .as_object()
        .ok_or_else(|| JsonRpcError::invalid_params("tool arguments must be an object").into())
}

fn trim_no_control_non_empty<'a>(
    raw: &'a str,
    field: &str,
) -> std::result::Result<&'a str, ToolCallError> {
    if raw.chars().any(char::is_control) {
        return Err(JsonRpcError::invalid_params(format!(
            "{field} must not contain control characters"
        ))
        .into());
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(
            JsonRpcError::invalid_params(format!("{field} must be a non-empty string")).into(),
        );
    }
    Ok(trimmed)
}

fn session_id_arg(
    arguments: &serde_json::Map<String, Value>,
) -> std::result::Result<SessionId, ToolCallError> {
    named_session_id_arg(arguments, "session_id")
}

fn validate_mcp_str_len(
    raw: &str,
    max_len: usize,
    field: &str,
) -> std::result::Result<(), ToolCallError> {
    triage_core::chat::validate_str_byte_len(raw, max_len, field)
        .map_err(|e| JsonRpcError::invalid_params(e.to_string()).into())
}

fn validate_mcp_chat_string_vec(
    items: &[String],
    field: &str,
) -> std::result::Result<(), ToolCallError> {
    for item in items {
        trim_no_control_non_empty(item, field)?;
    }
    triage_core::chat::validate_string_vec_bounds(items, field)
        .map_err(|e| JsonRpcError::invalid_params(e.to_string()).into())
}

fn named_session_id_arg(
    arguments: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<SessionId, ToolCallError> {
    let raw = required_string(arguments, field)?;
    let trimmed = trim_no_control_non_empty(raw, field)?;
    SessionId::new(trimmed)
        .map_err(|err| JsonRpcError::invalid_params(format!("invalid {field}: {err}")).into())
}

fn required_string<'a>(
    values: &'a serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<&'a str, ToolCallError> {
    let value = values
        .get(field)
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            JsonRpcError::invalid_params(format!("{field} must be a non-empty string"))
        })?;
    Ok(value)
}

fn required_u64_list(
    values: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<Vec<u64>, ToolCallError> {
    let items = values.get(field).and_then(Value::as_array).ok_or_else(|| {
        JsonRpcError::invalid_params(format!("{field} must be an array of integers"))
    })?;
    items
        .iter()
        .map(|item| {
            item.as_u64().ok_or_else(|| {
                JsonRpcError::invalid_params(format!("{field} must be an array of integers")).into()
            })
        })
        .collect()
}

fn required_usize(
    values: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<usize, ToolCallError> {
    let value = values.get(field).and_then(Value::as_u64).ok_or_else(|| {
        JsonRpcError::invalid_params(format!("{field} must be a non-negative integer"))
    })?;
    usize::try_from(value)
        .map_err(|_| JsonRpcError::invalid_params(format!("{field} must fit in usize")).into())
}

fn optional_bool(
    values: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<Option<bool>, ToolCallError> {
    match values.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(JsonRpcError::invalid_params(format!("{field} must be a boolean")).into()),
    }
}

fn optional_u64(
    values: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<Option<u64>, ToolCallError> {
    match values.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value.as_u64().map(Some).ok_or_else(|| {
            JsonRpcError::invalid_params(format!("{field} must be a non-negative integer")).into()
        }),
    }
}

fn required_u64(
    values: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<u64, ToolCallError> {
    values.get(field).and_then(Value::as_u64).ok_or_else(|| {
        JsonRpcError::invalid_params(format!("{field} must be a non-negative integer")).into()
    })
}

fn optional_positive_u64(
    values: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<Option<u64>, ToolCallError> {
    let Some(value) = optional_u64(values, field)? else {
        return Ok(None);
    };
    if value == 0 {
        return Err(JsonRpcError::invalid_params(format!("{field} must be at least 1")).into());
    }
    Ok(Some(value))
}

fn required_positive_u64(
    values: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<u64, ToolCallError> {
    let value = required_u64(values, field)?;
    if value == 0 {
        return Err(JsonRpcError::invalid_params(format!("{field} must be at least 1")).into());
    }
    Ok(value)
}

fn optional_usize(
    values: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<Option<usize>, ToolCallError> {
    let Some(value) = optional_u64(values, field)? else {
        return Ok(None);
    };
    usize::try_from(value)
        .map(Some)
        .map_err(|_| JsonRpcError::invalid_params(format!("{field} must fit in usize")).into())
}

fn optional_non_empty_string<'a>(
    values: &'a serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<Option<&'a str>, ToolCallError> {
    match values.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => {
            let raw = value.as_str().ok_or_else(|| {
                JsonRpcError::invalid_params(format!("{field} must be a non-empty string"))
            })?;
            trim_no_control_non_empty(raw, field).map(Some)
        }
    }
}

fn optional_string_allow_empty<'a>(
    values: &'a serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<Option<&'a str>, ToolCallError> {
    match values.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.as_str())),
        Some(_) => Err(JsonRpcError::invalid_params(format!("{field} must be a string")).into()),
    }
}

fn optional_string_list(
    values: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<Option<Vec<String>>, ToolCallError> {
    match values.get(field) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str().map(|s| s.to_string()).ok_or_else(|| {
                    JsonRpcError::invalid_params(format!("{field} must be an array of strings"))
                        .into()
                })
            })
            .collect::<std::result::Result<Vec<_>, ToolCallError>>()
            .map(Some),
        Some(_) => {
            Err(JsonRpcError::invalid_params(format!("{field} must be an array of strings")).into())
        }
    }
}

fn optional_session_id_arg(
    arguments: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<Option<SessionId>, ToolCallError> {
    match optional_non_empty_string(arguments, field)? {
        None => Ok(None),
        Some(raw) => SessionId::new(raw)
            .map(Some)
            .map_err(|err| JsonRpcError::invalid_params(format!("invalid {field}: {err}")).into()),
    }
}

fn parse_channel_id_str(raw: &str, field: &str) -> std::result::Result<ChannelId, ToolCallError> {
    let trimmed = trim_no_control_non_empty(raw, field)?;
    let normalized = trimmed.strip_prefix('#').unwrap_or(trimmed);
    ChannelId::parse(normalized)
        .map_err(|err| JsonRpcError::invalid_params(format!("invalid {field}: {err}")).into())
}

fn channel_id_arg(
    arguments: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<ChannelId, ToolCallError> {
    let raw = required_string(arguments, field)?;
    parse_channel_id_str(raw, field)
}

fn optional_channel_id_arg(
    arguments: &serde_json::Map<String, Value>,
    field: &str,
) -> std::result::Result<Option<ChannelId>, ToolCallError> {
    match optional_non_empty_string(arguments, field)? {
        None => Ok(None),
        Some(raw) => parse_channel_id_str(raw, field).map(Some),
    }
}

fn actor_spec_from_optional_session(session_id: Option<SessionId>) -> ChatActorSpec {
    match session_id {
        Some(sid) => ChatActorSpec::for_session(sid),
        None => ChatActorSpec::for_human(None),
    }
}

#[derive(Debug)]
enum ToolCallError {
    Protocol(JsonRpcError),
    Tool(anyhow::Error),
}

impl From<JsonRpcError> for ToolCallError {
    fn from(error: JsonRpcError) -> Self {
        Self::Protocol(error)
    }
}

impl From<anyhow::Error> for ToolCallError {
    fn from(error: anyhow::Error) -> Self {
        Self::Tool(error)
    }
}

#[derive(Debug, Deserialize)]
struct JsonRpcRequest {
    #[serde(default)]
    id: JsonRpcId,
    method: String,
    #[serde(default)]
    params: Option<Value>,
}

#[derive(Debug, Default)]
enum JsonRpcId {
    #[default]
    Notification,
    Request(Value),
}

impl<'de> Deserialize<'de> for JsonRpcId {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        Value::deserialize(deserializer).map(Self::Request)
    }
}

#[derive(Debug, Serialize)]
struct JsonRpcResponse {
    jsonrpc: &'static str,
    id: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<JsonRpcError>,
}

impl JsonRpcResponse {
    fn result(id: Value, result: Value) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: Some(result),
            error: None,
        }
    }

    fn error(id: Value, error: JsonRpcError) -> Self {
        Self {
            jsonrpc: "2.0",
            id,
            result: None,
            error: Some(error),
        }
    }
}

#[derive(Debug, Serialize)]
struct JsonRpcError {
    code: i64,
    message: String,
}

impl JsonRpcError {
    fn parse_error(message: impl Into<String>) -> Self {
        Self {
            code: -32700,
            message: message.into(),
        }
    }

    fn invalid_request(message: impl Into<String>) -> Self {
        Self {
            code: -32600,
            message: message.into(),
        }
    }

    fn invalid_params(message: impl Into<String>) -> Self {
        Self {
            code: -32602,
            message: message.into(),
        }
    }

    fn method_not_found(message: impl Into<String>) -> Self {
        Self {
            code: -32601,
            message: message.into(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;
    use std::rc::Rc;
    use triage_core::chat::{
        ChatAuthorKind, ChatChannel, ChatMemberProfile, ChatMention, ChatMessage, ChatPresence,
        ChatReadMessagesResponse, ChatSendMessageResponse, ChatSignal, ChatSignalResponse,
        ChatWaitResponse,
    };
    use triage_core::session::{
        AttachSessionRequest, AttachSessionResponse, CompletedSession, InputLeaseRequest,
        LeaseChange, RailLayout, ResizeSessionRequest, SessionEventReceiver, SessionMessage,
        SessionSize, SessionSnapshot, TerminalCursor,
    };

    #[derive(Clone)]
    struct RecordingApi {
        sessions: Vec<SessionId>,
        snapshot: SessionSnapshot,
        snapshot_error: Option<&'static str>,
        failing_snapshot_session: Option<(&'static str, &'static str)>,
        inbox: RefCell<Vec<SessionMessage>>,
        chat_channels: RefCell<Vec<ChatChannel>>,
        chat_messages: RefCell<Vec<ChatMessage>>,
        chat_members: RefCell<Vec<ChatMemberProfile>>,
        last_register: Rc<RefCell<Option<ChatRegisterProfileRequest>>>,
        last_list_channels: Rc<RefCell<Option<ChatListChannelsRequest>>>,
        last_create_channel: Rc<RefCell<Option<ChatCreateChannelRequest>>>,
        last_open_dm: Rc<RefCell<Option<ChatOpenDmRequest>>>,
        last_join_leave: Rc<RefCell<Option<ChatJoinLeaveChannelRequest>>>,
        last_send: Rc<RefCell<Option<ChatSendMessageRequest>>>,
        last_read: Rc<RefCell<Option<ChatReadMessagesRequest>>>,
        last_wait: Rc<RefCell<Option<ChatWaitRequest>>>,
        last_signal: Rc<RefCell<Option<ChatSignalRequest>>>,
        last_mark_read: Rc<RefCell<Option<ChatMarkReadRequest>>>,
        last_search: Rc<RefCell<Option<ChatSearchRequest>>>,
        labels: HashMap<String, String>,
        layout_error: bool,
        starts: Rc<RefCell<Vec<StartSessionRequest>>>,
        shutdowns: Rc<RefCell<Vec<SessionId>>>,
        waits: Rc<RefCell<Vec<WaitForSessionsRequest>>>,
        lifecycle_error: Option<&'static str>,
        worker_calls: Rc<RefCell<Vec<triage_core::workers::WorkerRequest>>>,
    }

    impl RecordingApi {
        fn new() -> Self {
            Self {
                sessions: vec![SessionId::new("session-1").unwrap()],
                snapshot: SessionSnapshot {
                    output_seq: 7,
                    bytes_logged: 12,
                    size: SessionSize::default(),
                    visible_rows: vec!["ready".to_string()],
                    styled_rows_start: 0,
                    styled_rows: Vec::new(),
                    cursor: TerminalCursor {
                        row: 0,
                        col: 5,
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
                },
                snapshot_error: None,
                failing_snapshot_session: None,
                inbox: RefCell::new(Vec::new()),
                chat_channels: RefCell::new(vec![ChatChannel {
                    id: ChannelId::default(),
                    name: "general".to_string(),
                    kind: ChannelKind::Public,
                    topic: Some("General coordination".to_string()),
                    repo_root: None,
                    member_ids: vec!["human".to_string(), "session:session-1".to_string()],
                    last_message_id: 0,
                    last_activity_ms: 1_700_000_000_000,
                    unread_count: 0,
                    unread_mention_count: 0,
                    archived: false,
                }]),
                chat_messages: RefCell::new(Vec::new()),
                chat_members: RefCell::new(Vec::new()),
                last_register: Rc::new(RefCell::new(None)),
                last_list_channels: Rc::new(RefCell::new(None)),
                last_create_channel: Rc::new(RefCell::new(None)),
                last_open_dm: Rc::new(RefCell::new(None)),
                last_join_leave: Rc::new(RefCell::new(None)),
                last_send: Rc::new(RefCell::new(None)),
                last_read: Rc::new(RefCell::new(None)),
                last_wait: Rc::new(RefCell::new(None)),
                last_signal: Rc::new(RefCell::new(None)),
                last_mark_read: Rc::new(RefCell::new(None)),
                last_search: Rc::new(RefCell::new(None)),
                labels: HashMap::new(),
                layout_error: false,
                starts: Rc::new(RefCell::new(Vec::new())),
                shutdowns: Rc::new(RefCell::new(Vec::new())),
                waits: Rc::new(RefCell::new(Vec::new())),
                lifecycle_error: None,
                worker_calls: Rc::new(RefCell::new(Vec::new())),
            }
        }

        fn with_layout_error(mut self) -> Self {
            self.layout_error = true;
            self
        }

        fn with_label(mut self, session_id: &str, label: &str) -> Self {
            self.labels
                .insert(session_id.to_string(), label.to_string());
            self
        }

        fn with_snapshot_error(mut self, message: &'static str) -> Self {
            self.snapshot_error = Some(message);
            self
        }
    }

    impl SessionApi for RecordingApi {
        fn worker_operation(
            &self,
            request: triage_core::workers::WorkerRequest,
        ) -> Result<triage_core::workers::WorkerResponse> {
            self.worker_calls.borrow_mut().push(request);
            if let Some(error) = self.lifecycle_error {
                bail!(error);
            }
            Ok(triage_core::workers::WorkerResponse::Groups(Vec::new()))
        }
        fn list_sessions(&self) -> Result<Vec<SessionId>> {
            Ok(self.sessions.clone())
        }

        fn start_session(&self, request: StartSessionRequest) -> Result<SessionId> {
            self.starts.borrow_mut().push(request);
            if let Some(error) = self.lifecycle_error {
                bail!(error);
            }
            SessionId::new("worker-1")
        }

        fn attach_session(&self, _request: AttachSessionRequest) -> Result<AttachSessionResponse> {
            unimplemented!()
        }

        fn subscribe_session_events(&self, _session_id: SessionId) -> Result<SessionEventReceiver> {
            unimplemented!()
        }

        fn acquire_input_lease(&self, _request: InputLeaseRequest) -> Result<LeaseChange> {
            unimplemented!()
        }

        fn release_input_lease(
            &self,
            _session_id: SessionId,
            _client_id: triage_core::session::ClientId,
        ) -> Result<LeaseChange> {
            unimplemented!()
        }

        fn write_input(&self, _request: triage_core::session::WriteInputRequest) -> Result<()> {
            unimplemented!()
        }

        fn resize_session(&self, _request: ResizeSessionRequest) -> Result<SessionSnapshot> {
            unimplemented!()
        }

        fn snapshot_session(&self, session_id: SessionId) -> Result<SessionSnapshot> {
            if let Some((failing_id, message)) = self.failing_snapshot_session
                && session_id.as_str() == failing_id
            {
                bail!(message);
            }
            if let Some(message) = self.snapshot_error {
                bail!(message);
            }
            Ok(self.snapshot.clone())
        }

        fn styled_rows(
            &self,
            request: StyledRowsRequest,
        ) -> Result<triage_core::session::StyledRowsResponse> {
            Ok(triage_core::session::StyledRowsResponse {
                output_seq: self.snapshot.output_seq,
                start: request.start,
                rows: Vec::new(),
            })
        }

        fn send_session_message(
            &self,
            from: SessionId,
            _to: SessionId,
            body: String,
        ) -> Result<u64> {
            let id = self.inbox.borrow().len() as u64 + 1;
            self.inbox.borrow_mut().push(SessionMessage {
                id,
                from,
                body,
                sent_at_ms: 1_700_000_000_000,
            });
            Ok(id)
        }

        fn send_session_message_with_options(
            &self,
            request: SendSessionMessageRequest,
        ) -> Result<triage_core::session::SendSessionMessageResponse> {
            let message_id = self.send_session_message(request.from, request.to, request.body)?;
            Ok(triage_core::session::SendSessionMessageResponse {
                message_id,
                woke: request.wake,
            })
        }

        fn receive_session_messages(&self, _session_id: SessionId) -> Result<Vec<SessionMessage>> {
            Ok(self.inbox.borrow().clone())
        }

        fn wait_for_session_messages(
            &self,
            _request: WaitForSessionMessagesRequest,
        ) -> Result<Vec<SessionMessage>> {
            Ok(self.inbox.borrow().clone())
        }

        fn wait_for_sessions(
            &self,
            request: WaitForSessionsRequest,
        ) -> Result<triage_core::session::WaitForSessionsResponse> {
            self.waits.borrow_mut().push(request.clone());
            let statuses: Vec<_> = request
                .session_ids
                .into_iter()
                .map(|session_id| triage_core::session::WaitedSessionStatus {
                    session_id,
                    outcome: triage_core::session::SessionWaitOutcome::Idle,
                    exited: false,
                    pending_approval: self.snapshot.pending_approval,
                    pending_approval_reason: self.snapshot.pending_approval_reason.clone(),
                    quiet_ms: request.idle_ms,
                    output_seq: self.snapshot.output_seq,
                    snippet: self.snapshot.snippet.clone(),
                })
                .collect();
            Ok(triage_core::session::WaitForSessionsResponse {
                timed_out: false,
                interrupted_by_inbox: false,
                ready_sessions: statuses.clone(),
                sessions: statuses,
                inbox_messages: Vec::new(),
            })
        }

        fn ack_session_messages(
            &self,
            _session_id: SessionId,
            message_ids: Vec<u64>,
        ) -> Result<()> {
            self.inbox
                .borrow_mut()
                .retain(|message| !message_ids.contains(&message.id));
            Ok(())
        }

        fn get_rail_layout(&self) -> Result<RailLayout> {
            if self.layout_error {
                bail!("rail layout unavailable");
            }
            Ok(RailLayout {
                group_keys: Vec::new(),
                session_ids: Vec::new(),
                custom_labels: self.labels.clone(),
            })
        }

        fn shutdown_session(&self, session_id: SessionId) -> Result<CompletedSession> {
            self.shutdowns.borrow_mut().push(session_id);
            if let Some(error) = self.lifecycle_error {
                bail!(error);
            }
            Ok(CompletedSession {
                output_seq: self.snapshot.output_seq,
                bytes_logged: self.snapshot.bytes_logged,
                visible_rows: self.snapshot.visible_rows.clone(),
            })
        }

        fn chat_register_profile(
            &self,
            request: ChatRegisterProfileRequest,
        ) -> Result<ChatMemberProfile> {
            *self.last_register.borrow_mut() = Some(request.clone());
            let actor_id = request.actor.canonical_actor_id();
            let handle = request.handle.unwrap_or_else(|| "session-1".to_string());
            let profile = ChatMemberProfile {
                actor_id: actor_id.clone(),
                kind: ChatAuthorKind::Agent,
                session_id: request.actor.session_id,
                agent_kind: None,
                handle,
                role: request.role,
                presence: ChatPresence::IdleReady,
                joined_channels: vec![ChannelId::default()],
                updated_at_ms: 1_700_000_000_000,
            };
            let mut members = self.chat_members.borrow_mut();
            members.retain(|m| m.actor_id != actor_id);
            members.push(profile.clone());
            Ok(profile)
        }

        fn chat_list_members(&self) -> Result<Vec<ChatMemberProfile>> {
            Ok(self.chat_members.borrow().clone())
        }

        fn chat_list_channels(&self, request: ChatListChannelsRequest) -> Result<Vec<ChatChannel>> {
            *self.last_list_channels.borrow_mut() = Some(request.clone());
            Ok(self
                .chat_channels
                .borrow()
                .iter()
                .filter(|c| request.include_archived || !c.archived)
                .cloned()
                .collect())
        }

        fn chat_create_channel(&self, request: ChatCreateChannelRequest) -> Result<ChatChannel> {
            *self.last_create_channel.borrow_mut() = Some(request.clone());
            let id = ChannelId::new(triage_core::chat::normalize_channel_slug(&request.name)?)?;
            let mut member_ids = vec![request.creator.canonical_actor_id()];
            member_ids.extend(request.member_targets);
            let ch = ChatChannel {
                id: id.clone(),
                name: id.as_str().to_string(),
                kind: request.kind.unwrap_or(ChannelKind::Public),
                topic: request.topic,
                repo_root: None,
                member_ids,
                last_message_id: 0,
                last_activity_ms: 1_700_000_000_000,
                unread_count: 0,
                unread_mention_count: 0,
                archived: false,
            };
            self.chat_channels.borrow_mut().push(ch.clone());
            Ok(ch)
        }

        fn chat_open_dm(&self, request: ChatOpenDmRequest) -> Result<ChatChannel> {
            *self.last_open_dm.borrow_mut() = Some(request.clone());
            let mut participants = vec![request.requester.canonical_actor_id()];
            participants.extend(request.targets);
            let id = triage_core::chat::direct_channel_id(&participants)?;
            let ch = ChatChannel {
                id,
                name: "DM".to_string(),
                kind: ChannelKind::Direct,
                topic: None,
                repo_root: None,
                member_ids: participants,
                last_message_id: 0,
                last_activity_ms: 1_700_000_000_000,
                unread_count: 0,
                unread_mention_count: 0,
                archived: false,
            };
            self.chat_channels.borrow_mut().push(ch.clone());
            Ok(ch)
        }

        fn chat_join_leave_channel(
            &self,
            request: ChatJoinLeaveChannelRequest,
        ) -> Result<ChatChannel> {
            *self.last_join_leave.borrow_mut() = Some(request.clone());
            let mut channels = self.chat_channels.borrow_mut();
            let ch = channels
                .iter_mut()
                .find(|c| c.id == request.channel_id)
                .ok_or_else(|| anyhow::anyhow!("unknown channel"))?;
            let actor_id = request.actor.canonical_actor_id();
            if request.join && !ch.member_ids.contains(&actor_id) {
                ch.member_ids.push(actor_id);
            } else if !request.join {
                ch.member_ids.retain(|id| id != &actor_id);
            }
            Ok(ch.clone())
        }

        fn chat_send_message(
            &self,
            request: ChatSendMessageRequest,
        ) -> Result<ChatSendMessageResponse> {
            *self.last_send.borrow_mut() = Some(request.clone());
            let id = self.chat_messages.borrow().len() as u64 + 1;
            let msg = ChatMessage {
                id,
                channel_id: request.channel_id,
                thread_root_id: request.thread_root_id,
                also_broadcast_to_channel: request.also_broadcast_to_channel,
                author_id: request.sender.canonical_actor_id(),
                author_handle: "session-1".to_string(),
                author_kind: ChatAuthorKind::Agent,
                author_session_id: request.sender.session_id,
                body: request.body,
                mentions: request
                    .mentions
                    .into_iter()
                    .map(|token| ChatMention {
                        token,
                        actor_id: None,
                    })
                    .collect(),
                signals: Vec::new(),
                reply_count: 0,
                latest_reply_at_ms: None,
                created_at_ms: 1_700_000_000_000 + id,
            };
            self.chat_messages.borrow_mut().push(msg.clone());
            Ok(ChatSendMessageResponse {
                message: msg,
                woke_session_ids: if request.wake.unwrap_or(false) {
                    vec![SessionId::new("session-2")?]
                } else {
                    Vec::new()
                },
            })
        }

        fn chat_read_messages(
            &self,
            request: ChatReadMessagesRequest,
        ) -> Result<ChatReadMessagesResponse> {
            *self.last_read.borrow_mut() = Some(request.clone());
            let ch = self
                .chat_channels
                .borrow()
                .iter()
                .find(|c| c.id == request.channel_id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("unknown channel {}", request.channel_id))?;
            let mut msgs: Vec<ChatMessage> = self
                .chat_messages
                .borrow()
                .iter()
                .filter(|m| m.channel_id == request.channel_id)
                .filter(|m| {
                    request
                        .thread_root_id
                        .is_none_or(|root| m.id == root || m.thread_root_id == Some(root))
                })
                .filter(|m| request.after_id.is_none_or(|after| m.id > after))
                .filter(|m| request.before_id.is_none_or(|before| m.id < before))
                .cloned()
                .collect();
            let limit = request.limit.unwrap_or(50);
            let has_more = msgs.len() > limit;
            if msgs.len() > limit {
                msgs.truncate(limit);
            }
            Ok(ChatReadMessagesResponse {
                channel: ch,
                last_read_id: msgs.last().map_or(0, |m| m.id),
                messages: msgs,
                has_more,
            })
        }

        fn chat_wait(&self, request: ChatWaitRequest) -> Result<ChatWaitResponse> {
            *self.last_wait.borrow_mut() = Some(request.clone());
            let msgs: Vec<ChatMessage> = self
                .chat_messages
                .borrow()
                .iter()
                .filter(|m| {
                    request
                        .channel_id
                        .as_ref()
                        .is_none_or(|cid| cid == &m.channel_id)
                })
                .filter(|m| {
                    request
                        .thread_root_id
                        .is_none_or(|root| m.id == root || m.thread_root_id == Some(root))
                })
                .filter(|m| request.after_id.is_none_or(|after| m.id > after))
                .cloned()
                .collect();
            Ok(ChatWaitResponse {
                latest_id: msgs.last().map_or(0, |m| m.id),
                messages: msgs,
            })
        }

        fn chat_signal(&self, request: ChatSignalRequest) -> Result<ChatSignalResponse> {
            *self.last_signal.borrow_mut() = Some(request.clone());
            let mut msgs = self.chat_messages.borrow_mut();
            let msg = msgs
                .iter_mut()
                .find(|m| m.channel_id == request.channel_id && m.id == request.message_id)
                .ok_or_else(|| anyhow::anyhow!("unknown message"))?;
            if request.remove {
                let actor_id = request.actor.canonical_actor_id();
                msg.signals
                    .retain(|s| !(s.kind == request.signal && s.actor_id == actor_id));
            } else {
                msg.signals.push(ChatSignal {
                    kind: request.signal,
                    actor_id: request.actor.canonical_actor_id(),
                    actor_handle: "session-1".to_string(),
                    note: request.note,
                    updated_at_ms: 1_700_000_000_010,
                });
            }
            Ok(ChatSignalResponse {
                applied: true,
                message: msg.clone(),
                existing_claim_holder: None,
            })
        }

        fn chat_mark_read(&self, request: ChatMarkReadRequest) -> Result<ChatChannel> {
            *self.last_mark_read.borrow_mut() = Some(request.clone());
            let mut ch = self
                .chat_channels
                .borrow()
                .iter()
                .find(|c| c.id == request.channel_id)
                .cloned()
                .ok_or_else(|| anyhow::anyhow!("unknown channel {}", request.channel_id))?;
            ch.last_message_id = request.last_read_id.unwrap_or(ch.last_message_id);
            Ok(ch)
        }

        fn chat_search(&self, request: ChatSearchRequest) -> Result<Vec<ChatMessage>> {
            *self.last_search.borrow_mut() = Some(request.clone());
            let needle = request.query.unwrap_or_default().to_ascii_lowercase();
            Ok(self
                .chat_messages
                .borrow()
                .iter()
                .filter(|m| needle.is_empty() || m.body.to_ascii_lowercase().contains(&needle))
                .cloned()
                .collect())
        }
    }

    #[test]
    fn managed_worker_arguments_are_strict_and_errors_do_not_call_the_backend() {
        let api = RecordingApi::new();
        let server = McpServer::new(api.clone());
        let spawn = json!({"group_id":"group-a","parent_session_id":"session-1","key":"a","profile":"codex","cwd":absolute_test_cwd(),"task":"Review"});
        let mut invalid = spawn.clone();
        invalid["cwd"] = json!("relative");
        let mut unknown = spawn.clone();
        unknown["extra"] = json!(true);
        let mut null = spawn.clone();
        null["task"] = Value::Null;
        let mut bad_id = spawn.clone();
        bad_id["parent_session_id"] = json!("../bad");
        let mut bad_key = spawn.clone();
        bad_key["key"] = json!("bad key");
        for (name, args) in [
            ("spawn_worker", json!([])),
            ("spawn_worker", json!([spawn.clone()])),
            ("spawn_worker", invalid),
            ("spawn_worker", unknown),
            ("spawn_worker", null),
            ("spawn_worker", bad_id),
            ("spawn_worker", bad_key),
            ("list_worker_groups", json!({"extra":true})),
            ("get_worker_group", json!({"group_id":null})),
            (
                "update_worker",
                json!({"group_id":"group-a","task_id":"task-a","session_id":"worker-a","phase":"succeeded"}),
            ),
            (
                "update_worker",
                json!({"group_id":"group-a","task_id":"task-a","session_id":"worker-a","phase":"launched"}),
            ),
            (
                "cleanup_worker_group",
                json!({"group_id":"group-a","extra":true}),
            ),
            (
                "cleanup_worker_group",
                json!({"group_id":"group-a","subtree_session_id":null}),
            ),
            (
                "update_worker",
                json!({"group_id":"group-a","task_id":"task-a","session_id":"worker-a","phase":"ready","result":null}),
            ),
        ] {
            let error = server
                .call_tool(json!({"name":name,"arguments":args}))
                .unwrap_err();
            assert!(
                matches!(error, ToolCallError::Protocol(_)),
                "{name}: {error:?}"
            );
        }
        assert!(api.worker_calls.borrow().is_empty());
        server
            .call_tool(json!({"name":"spawn_worker","arguments":spawn}))
            .unwrap();
        assert_eq!(api.worker_calls.borrow().len(), 1);
    }

    #[test]
    fn managed_worker_backend_failures_are_tool_errors() {
        let mut api = RecordingApi::new();
        api.lifecycle_error = Some("registry unavailable");
        let server = McpServer::new(api);
        let response = server
            .handle_request(
                "tools/call",
                Some(json!({"name":"list_worker_groups","arguments":{}})),
            )
            .unwrap();
        assert_eq!(response["isError"], true);
    }

    #[test]
    fn lists_tools() {
        let server = McpServer::new(RecordingApi::new());

        let response = server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!(1)),
                method: "tools/list".to_string(),
                params: None,
            })
            .expect("response");

        let tools = response.result.unwrap()["tools"]
            .as_array()
            .unwrap()
            .clone();
        assert_eq!(tools.len(), 26);
        assert_eq!(tools[0]["name"], "list_sessions");
        let names = tools
            .iter()
            .map(|tool| tool["name"].as_str().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(
            names,
            [
                "list_sessions",
                "start_session",
                "shutdown_session",
                "snapshot_session",
                "styled_rows",
                "send_session_message",
                "receive_session_messages",
                "wait_for_session_message",
                "wait_for_sessions",
                "ack_session_messages",
                "chat_identity",
                "chat_channels",
                "chat_send",
                "chat_read",
                "chat_wait",
                "chat_signal",
                "chat_search",
                "list_templates",
                "list_hosts",
                "list_worker_profiles",
                "create_worker_group",
                "list_worker_groups",
                "get_worker_group",
                "spawn_worker",
                "update_worker",
                "cleanup_worker_group",
            ]
        );
    }

    fn absolute_test_cwd() -> String {
        std::env::current_dir()
            .unwrap()
            .to_str()
            .unwrap()
            .to_string()
    }

    fn lifecycle_call<A: SessionApi>(
        server: &McpServer<A>,
        name: &str,
        arguments: Value,
    ) -> JsonRpcResponse {
        server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!("lifecycle")),
                method: "tools/call".to_string(),
                params: Some(json!({ "name": name, "arguments": arguments })),
            })
            .unwrap()
    }

    #[test]
    fn start_session_forwards_agent_executable_and_literal_arguments() {
        for command in ["agy", "claude", "muse", "codex"] {
            let server = McpServer::new(RecordingApi::new());
            let cwd = absolute_test_cwd();
            let args = vec![
                "review a path with spaces",
                "$(touch should-not-run)",
                "",
                "a'b\"c",
            ];
            let result = lifecycle_call(
                &server,
                "start_session",
                json!({
                    "command": command, "args": args, "cwd": cwd,
                    "rows": 40, "cols": 120,
                }),
            )
            .result
            .unwrap();
            assert_eq!(result["isError"], false);
            assert_eq!(
                result["structuredContent"],
                json!({ "session_id": "worker-1" })
            );
            assert_eq!(
                serde_json::from_str::<Value>(result["content"][0]["text"].as_str().unwrap())
                    .unwrap(),
                result["structuredContent"]
            );
            let starts = server.api.starts.borrow();
            assert_eq!(starts.len(), 1);
            assert_eq!(starts[0].command, command);
            assert_eq!(starts[0].args, args);
            assert_eq!(starts[0].cwd, Some(PathBuf::from(cwd)));
            assert_eq!(starts[0].size.rows, 40);
            assert_eq!(starts[0].size.cols, 120);
        }
    }

    #[test]
    fn start_session_defaults_options_and_does_not_fetch_snapshot_after_launch() {
        let mut api = RecordingApi::new();
        api.snapshot_error = Some("snapshot unavailable");
        let server = McpServer::new(api);
        let result = lifecycle_call(
            &server,
            "start_session",
            json!({
                "command": "worker", "cwd": absolute_test_cwd(),
            }),
        )
        .result
        .unwrap();
        assert_eq!(result["isError"], false);
        assert_eq!(result["structuredContent"]["session_id"], "worker-1");
        let starts = server.api.starts.borrow();
        assert!(starts[0].args.is_empty());
        assert_eq!(starts[0].size, SessionSize::default());
    }

    #[test]
    fn lifecycle_rejects_invalid_arguments_before_calling_daemon() {
        let cwd = absolute_test_cwd();
        let valid_start = json!({ "command": "worker", "cwd": cwd });
        let mut invalid_starts = vec![
            json!(null),
            json!([]),
            json!({}),
            json!({"command": "worker"}),
        ];
        for (field, value) in [
            ("command", json!(" ")),
            ("command", json!("wo\0rker")),
            ("command", json!(4)),
            ("cwd", json!("relative/path")),
            ("cwd", json!("")),
            ("cwd", json!(format!("{cwd}\0"))),
            ("cwd", json!(null)),
            ("args", json!("--flag")),
            ("args", json!([42])),
            ("args", json!(["arg\0"])),
            ("args", json!(null)),
            ("rows", json!(0)),
            ("cols", json!(65536)),
            ("rows", json!(-1)),
            ("cols", json!(1.5)),
            ("rows", json!("24")),
            ("extra", json!(true)),
        ] {
            let mut invalid = valid_start.clone();
            invalid[field] = value;
            invalid_starts.push(invalid);
        }
        let invalid_shutdowns = vec![
            json!(null),
            json!([]),
            json!({}),
            json!({"session_id": " "}),
            json!({"session_id": "../other"}),
            json!({"session_id": "a\0b"}),
            json!({"session_id": 42}),
            json!({"session_id": "worker-1", "extra": true}),
        ];
        let server = McpServer::new(RecordingApi::new());
        for (name, cases) in [
            ("start_session", invalid_starts),
            ("shutdown_session", invalid_shutdowns),
        ] {
            for arguments in cases {
                let response = lifecycle_call(&server, name, arguments.clone());
                assert_eq!(
                    response
                        .error
                        .unwrap_or_else(|| panic!("{name}: {arguments}"))
                        .code,
                    -32602
                );
                assert!(server.api.starts.borrow().is_empty());
                assert!(server.api.shutdowns.borrow().is_empty());
            }
        }
    }

    #[test]
    fn lifecycle_rejects_populated_positional_arrays() {
        let server = McpServer::new(RecordingApi::new());
        for (name, arguments) in [
            (
                "start_session",
                json!(["worker", [], absolute_test_cwd(), 24, 80]),
            ),
            ("shutdown_session", json!(["worker-7"])),
        ] {
            let response = lifecycle_call(&server, name, arguments);
            assert_eq!(
                response
                    .error
                    .expect("positional arrays must be rejected")
                    .code,
                -32602
            );
            assert!(server.api.starts.borrow().is_empty());
            assert!(server.api.shutdowns.borrow().is_empty());
        }
    }

    #[test]
    fn start_session_rejects_explicit_null_dimensions() {
        let server = McpServer::new(RecordingApi::new());
        for field in ["rows", "cols"] {
            let mut arguments = json!({"command": "worker", "cwd": absolute_test_cwd()});
            arguments[field] = Value::Null;
            let response = lifecycle_call(&server, "start_session", arguments);
            assert_eq!(
                response
                    .error
                    .expect("supplied dimensions must be integers")
                    .code,
                -32602
            );
            assert!(server.api.starts.borrow().is_empty());
        }
    }

    #[test]
    fn shutdown_session_targets_exact_id_and_returns_completed_output() {
        let server = McpServer::new(RecordingApi::new());
        let result = lifecycle_call(
            &server,
            "shutdown_session",
            json!({"session_id": "worker-7"}),
        )
        .result
        .unwrap();
        assert_eq!(result["isError"], false);
        assert_eq!(
            *server.api.shutdowns.borrow(),
            vec![SessionId::new("worker-7").unwrap()]
        );
        assert_eq!(
            result["structuredContent"],
            json!({
                "session_id": "worker-7",
                "completed": {"output_seq": 7, "bytes_logged": 12, "visible_rows": ["ready"]},
            })
        );
    }

    #[test]
    fn lifecycle_backend_failures_are_tool_errors() {
        for (name, arguments) in [
            (
                "start_session",
                json!({"command": "worker", "cwd": absolute_test_cwd()}),
            ),
            ("shutdown_session", json!({"session_id": "missing"})),
        ] {
            let mut api = RecordingApi::new();
            api.lifecycle_error = Some("backend refused request");
            let server = McpServer::new(api);
            let response = lifecycle_call(&server, name, arguments);
            assert!(response.error.is_none());
            let result = response.result.unwrap();
            assert_eq!(result["isError"], true);
            assert!(
                result["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("backend refused request")
            );
            assert!(result.get("structuredContent").is_none());
        }
    }

    #[test]
    #[cfg(unix)]
    fn lifecycle_drives_real_pty_and_preserves_literal_argv() {
        use std::sync::Arc;
        use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
        use triaged::session::{SessionManager, SessionManagerConfig};

        struct IsolatedSessions {
            manager: Arc<SessionManager>,
            directory: PathBuf,
        }
        impl Drop for IsolatedSessions {
            fn drop(&mut self) {
                for session in self.manager.list_sessions().unwrap_or_default() {
                    let _ = self.manager.shutdown_session(session);
                }
                let _ = std::fs::remove_dir_all(&self.directory);
            }
        }

        let directory = std::env::temp_dir().join(format!(
            "triage-mcp-worker-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        std::fs::create_dir(&directory).unwrap();
        let fixture = IsolatedSessions {
            manager: Arc::new(SessionManager::new(SessionManagerConfig::new(
                directory.join("logs"),
            ))),
            directory,
        };
        let cwd = fixture.directory.join("work tree");
        std::fs::create_dir(&cwd).unwrap();
        let cwd = cwd.canonicalize().unwrap();
        let server = McpServer::new(Arc::clone(&fixture.manager));
        let literal = "literal $(printf expanded) 'quotes'";
        let result = lifecycle_call(&server, "start_session", json!({
            "command": "/bin/sh",
            "args": ["-c", "printf '%s\\n' \"mcp-worker:$TRIAGE_SESSION_ID\" \"$PWD\" \"$1\"; cat", "worker", literal],
            "cwd": cwd,
            "rows": 30,
            "cols": 240,
        })).result.unwrap();
        assert_eq!(result["isError"], false, "{result}");
        let session =
            SessionId::new(result["structuredContent"]["session_id"].as_str().unwrap()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snapshot = server.api.snapshot_session(session.clone()).unwrap();
            let output = snapshot.visible_rows.join("\n");
            if output.contains(literal)
                && output.contains(&format!("mcp-worker:{session}"))
                && output.contains(cwd.to_str().unwrap())
            {
                assert_eq!(snapshot.size.rows, 30);
                assert_eq!(snapshot.size.cols, 240);
                assert_eq!(snapshot.size.pixel_width, 2400);
                assert_eq!(snapshot.size.pixel_height, 600);
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for worker output: {output}"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let sent = lifecycle_call(
            &server,
            "send_session_message",
            json!({
                "from_session_id": session, "to_session_id": session, "body": "assignment",
            }),
        )
        .result
        .unwrap();
        assert_eq!(sent["isError"], false);
        let mail = lifecycle_call(
            &server,
            "receive_session_messages",
            json!({"session_id": session}),
        )
        .result
        .unwrap();
        assert_eq!(
            mail["structuredContent"]["messages"][0]["body"],
            "assignment"
        );
        let stopped = lifecycle_call(&server, "shutdown_session", json!({"session_id": session}))
            .result
            .unwrap();
        assert_eq!(stopped["isError"], false, "{stopped}");
        assert_eq!(stopped["structuredContent"]["session_id"], session.as_str());
        assert!(
            stopped["structuredContent"]["completed"]["bytes_logged"]
                .as_u64()
                .unwrap_or(0)
                > 0
        );
        assert!(
            stopped["structuredContent"]["completed"]["visible_rows"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(Value::as_str)
                .any(|row| row.contains(literal))
        );
        assert!(server.api.list_sessions().unwrap().is_empty());
        let repeated = lifecycle_call(&server, "shutdown_session", json!({"session_id": session}))
            .result
            .unwrap();
        assert_eq!(repeated["isError"], true);
    }

    #[test]
    fn lifecycle_tools_advertise_mutation_and_non_idempotency() {
        let tools = tool_definitions();
        for name in ["start_session", "shutdown_session"] {
            let tool = tools
                .as_array()
                .unwrap()
                .iter()
                .find(|tool| tool["name"] == name)
                .unwrap();
            assert_eq!(tool["annotations"]["readOnlyHint"], false);
            assert_eq!(tool["annotations"]["destructiveHint"], true);
            assert_eq!(tool["annotations"]["idempotentHint"], false);
            assert_eq!(tool["inputSchema"]["additionalProperties"], false);
        }
    }

    #[test]
    fn all_remote_capable_tools_declare_host_property() {
        let tools = tool_definitions();
        for tool in tools.as_array().unwrap() {
            let name = tool["name"].as_str().unwrap();
            let props = tool["inputSchema"]["properties"].as_object().unwrap();
            let expect_host = !matches!(name, "list_hosts" | "list_templates")
                && !workers::TOOL_NAMES.contains(&name);
            assert_eq!(
                props.contains_key("host"),
                expect_host,
                "unexpected host schema presence on tool {name}"
            );
        }
    }

    #[test]
    fn list_sessions_returns_structured_content() {
        let server = McpServer::new(RecordingApi::new());

        let response = server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!("call-1")),
                method: "tools/call".to_string(),
                params: Some(json!({
                    "name": "list_sessions",
                    "arguments": {}
                })),
            })
            .expect("response");

        let result = response.result.unwrap();
        assert_eq!(result["isError"], false);
        assert_eq!(
            result["structuredContent"]["sessions"][0]["id"],
            "session-1"
        );
        assert_eq!(
            result["structuredContent"]["sessions"][0]["snapshot"]["visible_rows"][0],
            "ready"
        );
        // No label set: null, not missing.
        assert_eq!(
            result["structuredContent"]["sessions"][0]["custom_label"],
            Value::Null
        );
    }

    #[test]
    fn list_sessions_includes_custom_labels() {
        let server = McpServer::new(RecordingApi::new().with_label("session-1", "Dev Server"));

        let response = server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!("call-label")),
                method: "tools/call".to_string(),
                params: Some(json!({
                    "name": "list_sessions",
                    "arguments": {}
                })),
            })
            .expect("response");

        let result = response.result.unwrap();
        assert_eq!(
            result["structuredContent"]["sessions"][0]["custom_label"],
            "Dev Server"
        );
    }

    #[test]
    fn list_sessions_survives_layout_failure() {
        let server = McpServer::new(RecordingApi::new().with_layout_error());

        let response = server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!("call-layout-fail")),
                method: "tools/call".to_string(),
                params: Some(json!({
                    "name": "list_sessions",
                    "arguments": {}
                })),
            })
            .expect("response");

        // Labels are enrichment: the read degrades to unlabeled sessions
        // rather than failing the whole tool.
        let result = response.result.unwrap();
        assert_eq!(result["isError"], false);
        assert_eq!(
            result["structuredContent"]["sessions"][0]["id"],
            "session-1"
        );
        assert_eq!(
            result["structuredContent"]["sessions"][0]["custom_label"],
            Value::Null
        );
    }

    #[test]
    fn validates_required_tool_arguments() {
        let server = McpServer::new(RecordingApi::new());

        let response = server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!(2)),
                method: "tools/call".to_string(),
                params: Some(json!({
                    "name": "snapshot_session",
                    "arguments": {}
                })),
            })
            .expect("response");

        let error = response.error.expect("error");
        assert_eq!(error.code, -32602);
        assert!(error.message.contains("session_id"));
    }

    fn call_tool(server: &McpServer<RecordingApi>, name: &str, arguments: Value) -> Value {
        server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!(name)),
                method: "tools/call".to_string(),
                params: Some(json!({
                    "name": name,
                    "arguments": arguments
                })),
            })
            .expect("response")
            .result
            .expect("result")
    }

    #[test]
    fn session_messaging_tools_round_trip_through_dispatch() {
        let server = McpServer::new(RecordingApi::new());

        let sent = call_tool(
            &server,
            "send_session_message",
            json!({
                "from_session_id": "session-1",
                "to_session_id": "session-2",
                "body": "handoff: build is green",
                "wake": true
            }),
        );
        assert_eq!(sent["isError"], false);
        assert_eq!(sent["structuredContent"]["message_id"], 1);
        assert_eq!(sent["structuredContent"]["woke"], true);

        let waited = call_tool(
            &server,
            "wait_for_session_message",
            json!({ "session_id": "session-2", "timeout_ms": 1000 }),
        );
        assert_eq!(
            waited["structuredContent"]["messages"]
                .as_array()
                .unwrap()
                .len(),
            1
        );

        // Peek: unacked mail redelivers.
        for _ in 0..2 {
            let received = call_tool(
                &server,
                "receive_session_messages",
                json!({ "session_id": "session-2" }),
            );
            let messages = received["structuredContent"]["messages"]
                .as_array()
                .unwrap();
            assert_eq!(messages.len(), 1);
            assert_eq!(messages[0]["id"], 1);
            assert_eq!(messages[0]["from_session_id"], "session-1");
            assert_eq!(messages[0]["body"], "handoff: build is green");
            assert_eq!(messages[0]["sent_at_ms"], 1_700_000_000_000u64);
        }

        let acked = call_tool(
            &server,
            "ack_session_messages",
            json!({ "session_id": "session-2", "message_ids": [1] }),
        );
        assert_eq!(acked["structuredContent"]["ok"], true);

        let received = call_tool(
            &server,
            "receive_session_messages",
            json!({ "session_id": "session-2" }),
        );
        assert_eq!(
            received["structuredContent"]["messages"]
                .as_array()
                .unwrap()
                .len(),
            0
        );
    }

    #[test]
    fn session_messaging_tools_validate_arguments() {
        let server = McpServer::new(RecordingApi::new());

        // Missing body.
        let response = server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!(1)),
                method: "tools/call".to_string(),
                params: Some(json!({
                    "name": "send_session_message",
                    "arguments": {
                        "from_session_id": "session-1",
                        "to_session_id": "session-2"
                    }
                })),
            })
            .expect("response");
        let error = response.error.expect("error");
        assert_eq!(error.code, -32602);
        assert!(error.message.contains("body"));

        // Non-array message_ids.
        let response = server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!(2)),
                method: "tools/call".to_string(),
                params: Some(json!({
                    "name": "ack_session_messages",
                    "arguments": {
                        "session_id": "session-2",
                        "message_ids": "1"
                    }
                })),
            })
            .expect("response");
        let error = response.error.expect("error");
        assert_eq!(error.code, -32602);
        assert!(error.message.contains("message_ids"));

        // Non-integer message id.
        let response = server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!(3)),
                method: "tools/call".to_string(),
                params: Some(json!({
                    "name": "ack_session_messages",
                    "arguments": {
                        "session_id": "session-2",
                        "message_ids": [1, "two"]
                    }
                })),
            })
            .expect("response");
        let error = response.error.expect("error");
        assert_eq!(error.code, -32602);
        assert!(error.message.contains("message_ids"));

        // Missing session_id on receive.
        let response = server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!(4)),
                method: "tools/call".to_string(),
                params: Some(json!({
                    "name": "receive_session_messages",
                    "arguments": {}
                })),
            })
            .expect("response");
        let error = response.error.expect("error");
        assert_eq!(error.code, -32602);
        assert!(error.message.contains("session_id"));

        // Invalid wake type on send.
        let response = server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!(5)),
                method: "tools/call".to_string(),
                params: Some(json!({
                    "name": "send_session_message",
                    "arguments": {
                        "from_session_id": "session-1",
                        "to_session_id": "session-2",
                        "body": "hello",
                        "wake": "yes"
                    }
                })),
            })
            .expect("response");
        let error = response.error.expect("error");
        assert_eq!(error.code, -32602);
        assert!(error.message.contains("wake"));

        // Oversize timeout_ms on wait_for_session_message.
        let response = server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!(6)),
                method: "tools/call".to_string(),
                params: Some(json!({
                    "name": "wait_for_session_message",
                    "arguments": {
                        "session_id": "session-2",
                        "timeout_ms": SESSION_MESSAGE_MAX_WAIT_TIMEOUT_MS + 1
                    }
                })),
            })
            .expect("response");
        let error = response.error.expect("error");
        assert_eq!(error.code, -32602);
        assert!(error.message.contains("timeout_ms"));
    }

    #[test]
    fn unknown_tool_names_are_invalid_params() {
        let server = McpServer::new(RecordingApi::new());

        let response = server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!(3)),
                method: "tools/call".to_string(),
                params: Some(json!({
                    "name": "missing_tool",
                    "arguments": {}
                })),
            })
            .expect("response");

        let error = response.error.expect("error");
        assert_eq!(error.code, -32602);
        assert!(error.message.contains("missing_tool"));
    }

    #[test]
    fn stdio_distinguishes_parse_errors_from_invalid_requests() {
        let input = b"{\n{}\n{\"jsonrpc\":\"2.0\",\"id\":\"bad\",\"params\":{}}\n".as_slice();
        let mut output = Vec::new();

        run_stdio_with_client(RecordingApi::new(), input, &mut output).expect("stdio run");

        let responses = String::from_utf8(output)
            .expect("utf8 output")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).expect("json response"))
            .collect::<Vec<_>>();

        assert_eq!(responses.len(), 3);
        assert_eq!(responses[0]["id"], Value::Null);
        assert_eq!(responses[0]["error"]["code"], -32700);
        assert_eq!(responses[1]["id"], Value::Null);
        assert_eq!(responses[1]["error"]["code"], -32600);
        assert_eq!(responses[2]["id"], "bad");
        assert_eq!(responses[2]["error"]["code"], -32600);
    }

    #[test]
    fn tool_execution_errors_return_tool_results() {
        let server = McpServer::new(RecordingApi::new().with_snapshot_error("session exited"));

        let response = server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!("call-2")),
                method: "tools/call".to_string(),
                params: Some(json!({
                    "name": "snapshot_session",
                    "arguments": {
                        "session_id": "session-1"
                    }
                })),
            })
            .expect("response");

        assert!(response.error.is_none());
        let result = response.result.expect("result");
        assert_eq!(result["isError"], true);
        assert!(
            result["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("session exited")
        );
    }

    #[test]
    fn explicit_null_ids_get_responses() {
        let server = McpServer::new(RecordingApi::new());
        let request = serde_json::from_value::<JsonRpcRequest>(json!({
            "jsonrpc": "2.0",
            "id": null,
            "method": "ping"
        }))
        .expect("request");

        let response = server.handle(request).expect("response");

        assert_eq!(response.id, Value::Null);
        assert_eq!(response.result.expect("result"), json!({}));
    }

    #[test]
    fn notifications_do_not_get_responses() {
        let server = McpServer::new(RecordingApi::new());

        let response = server.handle(JsonRpcRequest {
            id: JsonRpcId::Notification,
            method: "notifications/initialized".to_string(),
            params: None,
        });

        assert!(response.is_none());
    }
    #[test]
    fn stdio_rejects_positional_lifecycle_envelopes() {
        let api = RecordingApi::new();
        let launch = json!({"name": "start_session", "arguments": {"command": "worker", "cwd": absolute_test_cwd()}});
        let shutdown = json!({"name": "shutdown_session", "arguments": {"session_id": "worker-1"}});
        let input = format!(
            "{}\n{}\n{}\n{}\n{}\n",
            json!(["launch", "tools/call", launch.clone()]),
            json!(["stop", "tools/call", shutdown.clone()]),
            json!({"jsonrpc": "2.0", "id": ["bad"], "method": "tools/call", "params": launch}),
            json!({"id": "no-ver", "method": "tools/call", "params": shutdown}),
            json!({"jsonrpc": "1.0", "id": "wrong-ver", "method": "tools/call", "params": launch}),
        );
        let mut output = Vec::new();
        run_stdio_with_client(api.clone(), std::io::Cursor::new(input), &mut output).unwrap();
        assert!(
            api.starts.borrow().is_empty(),
            "a malformed envelope launched a worker"
        );
        assert!(
            api.shutdowns.borrow().is_empty(),
            "a malformed envelope stopped a worker"
        );
        let responses = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(responses.len(), 5);
        for (idx, response) in responses.iter().enumerate() {
            assert_eq!(response["error"]["code"], -32600);
            match idx {
                3 => assert_eq!(response["id"], "no-ver"),
                4 => assert_eq!(response["id"], "wrong-ver"),
                _ => assert_eq!(response["id"], Value::Null),
            }
        }
        let valid = format!(
            "{}\n{}\n",
            json!({"jsonrpc": "2.0", "id": "launch", "method": "tools/call", "params": launch}),
            json!({"jsonrpc": "2.0", "id": "stop", "method": "tools/call", "params": shutdown}),
        );
        let mut output = Vec::new();
        run_stdio_with_client(api.clone(), std::io::Cursor::new(valid), &mut output).unwrap();
        assert_eq!(api.starts.borrow().len(), 1);
        assert_eq!(api.shutdowns.borrow().len(), 1);
        let responses = String::from_utf8(output)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(responses.len(), 2);
        for response in responses {
            assert_eq!(response["result"]["isError"], false);
        }
    }

    #[test]
    fn start_session_scales_pixel_geometry_and_list_sessions_skips_tearing_down() {
        assert_eq!(session_size_for_grid(24, 80), SessionSize::default(),);
        let scaled = session_size_for_grid(40, 120);
        assert_eq!(scaled.pixel_width, 1200);
        assert_eq!(scaled.pixel_height, 800);
        let overflow = session_size_for_grid(7000, 8000);
        assert_eq!((overflow.pixel_width, overflow.pixel_height), (0, 0));

        let mut api = RecordingApi::new();
        api.sessions = vec![
            SessionId::new("session-1").unwrap(),
            SessionId::new("session-2").unwrap(),
        ];
        api.failing_snapshot_session = Some(("session-1", "session is shutting down"));
        let listed = list_sessions(&api).unwrap();
        let arr = listed["sessions"].as_array().unwrap();
        assert_eq!(arr.len(), 1);
        assert_eq!(arr[0]["id"], "session-2");

        api.failing_snapshot_session = Some(("session-1", "session session-1 not found"));
        let listed_not_found = list_sessions(&api).unwrap();
        assert_eq!(listed_not_found["sessions"].as_array().unwrap().len(), 1);

        api.failing_snapshot_session = Some(("session-1", "daemon pipe broken"));
        assert!(list_sessions(&api).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn windows_cwd_normalization_and_device_rejection() {
        assert_eq!(
            normalize_cwd(PathBuf::from(r"\\?\C:\Users\dev")).unwrap(),
            PathBuf::from(r"C:\Users\dev")
        );
        assert_eq!(
            normalize_cwd(PathBuf::from(r"\\?\UNC\server\share\repo")).unwrap(),
            PathBuf::from(r"\\server\share\repo")
        );
        assert!(normalize_cwd(PathBuf::from(r"\\.\C:\worker")).is_err());
    }

    #[test]
    fn start_session_forwards_parent_and_wait_for_sessions_and_snapshot_approval() {
        let mut api = RecordingApi::new();
        api.snapshot.parent_session_id = Some(SessionId::new("coord-1").unwrap());
        api.snapshot.outlive_parent = true;
        api.snapshot.pending_approval = true;
        api.snapshot.pending_approval_reason = Some("Proceed? [y/N]".to_string());
        let waits = Rc::clone(&api.waits);
        let starts = Rc::clone(&api.starts);
        let server = McpServer::new(api);

        let start_resp = server
            .handle(
                serde_json::from_value::<JsonRpcRequest>(json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {
                        "name": "start_session",
                        "arguments": {
                            "command": "worker",
                            "cwd": absolute_test_cwd(),
                            "parent_session_id": "coord-1",
                            "outlive_parent": true
                        }
                    }
                }))
                .unwrap(),
            )
            .unwrap();
        assert_eq!(start_resp.result.unwrap()["isError"], false);
        let recorded_start = starts.borrow();
        assert_eq!(
            recorded_start[0].parent_session_id,
            Some(SessionId::new("coord-1").unwrap())
        );
        assert!(recorded_start[0].outlive_parent);

        let wait_resp = server
            .handle(
                serde_json::from_value::<JsonRpcRequest>(json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": {
                        "name": "wait_for_sessions",
                        "arguments": {
                            "session_ids": ["worker-1"],
                            "mode": "all",
                            "output_contains": "DONE",
                            "idle_ms": 500,
                            "for_inbox_session_id": "coord-1",
                            "timeout_ms": 1500
                        }
                    }
                }))
                .unwrap(),
            )
            .unwrap();
        let wait_result = wait_resp.result.unwrap();
        assert_eq!(wait_result["isError"], false);
        assert_eq!(
            wait_result["structuredContent"]["ready_sessions"][0]["pending_approval"],
            true
        );
        let recorded_waits = waits.borrow();
        assert_eq!(recorded_waits.len(), 1);
        assert_eq!(recorded_waits[0].mode, WaitForSessionsMode::All);
        assert_eq!(recorded_waits[0].idle_ms, 500);
        assert_eq!(
            recorded_waits[0].for_inbox_session_id,
            Some(SessionId::new("coord-1").unwrap())
        );

        let snap_resp = server
            .handle(
                serde_json::from_value::<JsonRpcRequest>(json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": {
                        "name": "snapshot_session",
                        "arguments": { "session_id": "worker-1" }
                    }
                }))
                .unwrap(),
            )
            .unwrap();
        let snap_struct = snap_resp.result.unwrap();
        assert_eq!(
            snap_struct["structuredContent"]["snapshot"]["parent_session_id"],
            "coord-1"
        );
        assert_eq!(
            snap_struct["structuredContent"]["snapshot"]["outlive_parent"],
            true
        );
        assert_eq!(
            snap_struct["structuredContent"]["snapshot"]["pending_approval"],
            true
        );
        assert_eq!(
            snap_struct["structuredContent"]["snapshot"]["pending_approval_reason"],
            "Proceed? [y/N]"
        );
    }

    struct MockHostBackend {
        registry: hosts::HostRegistry,
        remote: RecordingApi,
    }

    impl HostBackend for MockHostBackend {
        type RemoteApi = RecordingApi;

        fn summaries(&self) -> Result<Vec<hosts::RemoteHostSummary>> {
            Ok(self.registry.summaries())
        }

        fn connect(&self, host: &str) -> Result<Self::RemoteApi> {
            if self.registry.get(host).is_none() {
                bail!("unknown Triage host {host:?}");
            }
            Ok(self.remote.clone())
        }
    }

    #[test]
    fn templates_list_and_start_session_resolution() {
        let dir = std::env::temp_dir().join(format!(
            "triage-mcp-templates-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let default_cwd = absolute_test_cwd();
        std::fs::write(
            dir.join("reviewer.md"),
            format!(
                "---\ncommand: claude\nargs:\n  - --model\n  - sonnet\ncwd: {default_cwd}\noutlive_parent: true\ntask_flag: -p\n---\nReview changes carefully: {{{{task}}}}\n"
            ),
        )
        .unwrap();

        let local = RecordingApi::new();
        let starts = Rc::clone(&local.starts);
        let server = McpServer::with_resources(
            local,
            Some(dir.clone()),
            RegistryHostBackend {
                hosts_path: None,
                http_pool: hosts::HttpRpcPool::default(),
            },
        );

        let listed = server
            .handle(
                serde_json::from_value::<JsonRpcRequest>(json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {
                        "name": "list_templates",
                        "arguments": {}
                    }
                }))
                .unwrap(),
            )
            .unwrap()
            .result
            .unwrap();
        assert_eq!(listed["isError"], false);
        assert_eq!(
            listed["structuredContent"]["templates"][0]["name"],
            "reviewer"
        );
        assert_eq!(
            listed["structuredContent"]["templates"][0]["command"],
            "claude"
        );
        assert_eq!(
            listed["structuredContent"]["templates"][0]["has_prompt_body"],
            true
        );

        let started = server
            .handle(
                serde_json::from_value::<JsonRpcRequest>(json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": {
                        "name": "start_session",
                        "arguments": {
                            "template": "reviewer",
                            "task": "check auth",
                            "args": ["--verbose"]
                        }
                    }
                }))
                .unwrap(),
            )
            .unwrap()
            .result
            .unwrap();
        assert_eq!(started["isError"], false);
        let reqs = starts.borrow();
        assert_eq!(reqs.len(), 1);
        assert_eq!(reqs[0].command, "claude");
        assert_eq!(reqs[0].cwd, Some(PathBuf::from(&default_cwd)));
        assert!(reqs[0].outlive_parent);
        assert_eq!(
            reqs[0].args,
            vec![
                "--model",
                "sonnet",
                "--verbose",
                "-p",
                "Review changes carefully: check auth",
            ]
        );

        let invalid = server
            .handle(
                serde_json::from_value::<JsonRpcRequest>(json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": {
                        "name": "start_session",
                        "arguments": {
                            "template": "../escape"
                        }
                    }
                }))
                .unwrap(),
            )
            .unwrap();
        assert_eq!(invalid.error.unwrap().code, -32602);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn hosts_list_redacts_secrets_and_delegates_session_calls() {
        let hosts_toml = r#"
            [hosts.gpu]
            url = "http://127.0.0.1:9999/"
            client_id = "orch-1"
            token = "super-secret-token"
            description = "A100 node"
        "#;
        let registry = hosts::HostRegistry::parse(hosts_toml).unwrap();
        let local = RecordingApi::new();
        let remote = RecordingApi::new();
        let local_starts = Rc::clone(&local.starts);
        let remote_starts = Rc::clone(&remote.starts);
        let remote_waits = Rc::clone(&remote.waits);
        let backend = MockHostBackend { registry, remote };
        let server = McpServer::with_resources(local, None, backend);

        let hosts_resp = server
            .handle(
                serde_json::from_value::<JsonRpcRequest>(json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "method": "tools/call",
                    "params": {
                        "name": "list_hosts",
                        "arguments": {}
                    }
                }))
                .unwrap(),
            )
            .unwrap()
            .result
            .unwrap();
        assert_eq!(hosts_resp["isError"], false);
        let serialized = serde_json::to_string(&hosts_resp).unwrap();
        assert!(!serialized.contains("super-secret-token"));
        assert_eq!(hosts_resp["structuredContent"]["hosts"][0]["name"], "gpu");
        assert_eq!(
            hosts_resp["structuredContent"]["hosts"][0]["has_token"],
            true
        );

        let cwd = absolute_test_cwd();
        let start_remote = server
            .handle(
                serde_json::from_value::<JsonRpcRequest>(json!({
                    "jsonrpc": "2.0",
                    "id": 2,
                    "method": "tools/call",
                    "params": {
                        "name": "start_session",
                        "arguments": {
                            "host": "gpu",
                            "command": "worker",
                            "cwd": cwd
                        }
                    }
                }))
                .unwrap(),
            )
            .unwrap()
            .result
            .unwrap();
        assert_eq!(start_remote["isError"], false);
        assert!(local_starts.borrow().is_empty());
        assert_eq!(remote_starts.borrow().len(), 1);

        let wait_remote = server
            .handle(
                serde_json::from_value::<JsonRpcRequest>(json!({
                    "jsonrpc": "2.0",
                    "id": 3,
                    "method": "tools/call",
                    "params": {
                        "name": "wait_for_sessions",
                        "arguments": {
                            "host": "gpu",
                            "session_ids": ["worker-1"],
                            "timeout_ms": 500
                        }
                    }
                }))
                .unwrap(),
            )
            .unwrap()
            .result
            .unwrap();
        assert_eq!(wait_remote["isError"], false);
        assert_eq!(remote_waits.borrow().len(), 1);

        // "local" targets the local API without remote lookup.
        let start_local = server
            .handle(
                serde_json::from_value::<JsonRpcRequest>(json!({
                    "jsonrpc": "2.0",
                    "id": 4,
                    "method": "tools/call",
                    "params": {
                        "name": "start_session",
                        "arguments": {
                            "host": "local",
                            "command": "local-worker",
                            "cwd": cwd
                        }
                    }
                }))
                .unwrap(),
            )
            .unwrap()
            .result
            .unwrap();
        assert_eq!(start_local["isError"], false);
        assert_eq!(local_starts.borrow().len(), 1);
    }

    #[test]
    fn chat_tools_round_trip_and_validate_arguments() {
        let api = RecordingApi::new();
        let server = McpServer::new(api.clone());

        let ident = call_tool(
            &server,
            "chat_identity",
            json!({
                "session_id": "session-1",
                "handle": "backend",
                "role": "Rust API"
            }),
        );
        assert_eq!(ident["structuredContent"]["profile"]["handle"], "backend");
        assert_eq!(
            ident["structuredContent"]["members"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let reg = api.last_register.borrow().clone().unwrap();
        assert_eq!(
            reg.actor,
            ChatActorSpec::for_session(SessionId::new("session-1").unwrap())
        );
        assert_eq!(reg.handle.as_deref(), Some("backend"));
        assert_eq!(reg.role.as_deref(), Some("Rust API"));

        let created = call_tool(
            &server,
            "chat_channels",
            json!({
                "action": "create",
                "session_id": "session-1",
                "name": "#API Contract",
                "kind": "repo",
                "topic": "Coordinate changes",
                "member_targets": ["session-2"]
            }),
        );
        assert_eq!(
            created["structuredContent"]["channel"]["id"],
            "api-contract"
        );
        let create_req = api.last_create_channel.borrow().clone().unwrap();
        assert_eq!(create_req.kind, Some(ChannelKind::Repo));
        assert_eq!(create_req.topic.as_deref(), Some("Coordinate changes"));
        assert_eq!(create_req.member_targets, vec!["session-2".to_string()]);
        assert_eq!(
            create_req.creator,
            ChatActorSpec::for_session(SessionId::new("session-1").unwrap())
        );

        let listed = call_tool(
            &server,
            "chat_channels",
            json!({
                "include_archived": true
            }),
        );
        assert_eq!(
            listed["structuredContent"]["channels"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        let list_req = api.last_list_channels.borrow().clone().unwrap();
        assert_eq!(list_req.viewer, ChatActorSpec::for_human(None));
        assert!(list_req.include_archived);

        let sent = call_tool(
            &server,
            "chat_send",
            json!({
                "channel_id": "#api-contract",
                "from_session_id": "session-1",
                "body": "Ready for review",
                "mentions": ["frontend"],
                "wake": true
            }),
        );
        assert_eq!(sent["structuredContent"]["message"]["id"], 1);
        assert_eq!(
            sent["structuredContent"]["woke_session_ids"],
            json!(["session-2"])
        );
        let send_req = api.last_send.borrow().clone().unwrap();
        assert_eq!(send_req.channel_id.as_str(), "api-contract");
        assert_eq!(
            send_req.sender,
            ChatActorSpec::for_session(SessionId::new("session-1").unwrap())
        );
        assert_eq!(send_req.mentions, vec!["frontend".to_string()]);
        assert_eq!(send_req.wake, Some(true));

        let reply = call_tool(
            &server,
            "chat_send",
            json!({
                "channel_id": "api-contract",
                "session_id": "session-1",
                "body": "Thread update",
                "thread_root_id": 1,
                "also_broadcast_to_channel": true
            }),
        );
        assert_eq!(reply["structuredContent"]["message"]["id"], 2);
        let reply_req = api.last_send.borrow().clone().unwrap();
        assert_eq!(reply_req.thread_root_id, Some(1));
        assert!(reply_req.also_broadcast_to_channel);

        let sig = call_tool(
            &server,
            "chat_signal",
            json!({
                "channel_id": "api-contract",
                "message_id": 1,
                "session_id": "session-1",
                "signal": "claim",
                "note": "taking PR",
                "exclusive_claim": true
            }),
        );
        assert_eq!(sig["structuredContent"]["applied"], true);
        let sig_req = api.last_signal.borrow().clone().unwrap();
        assert_eq!(sig_req.note.as_deref(), Some("taking PR"));
        assert!(!sig_req.remove);
        assert!(sig_req.exclusive_claim);

        let un_sig = call_tool(
            &server,
            "chat_signal",
            json!({
                "channel_id": "api-contract",
                "message_id": 1,
                "session_id": "session-1",
                "signal": "claim",
                "remove": true
            }),
        );
        assert_eq!(un_sig["structuredContent"]["applied"], true);
        assert!(api.last_signal.borrow().as_ref().unwrap().remove);

        let read = call_tool(
            &server,
            "chat_read",
            json!({
                "channel_id": "#api-contract",
                "session_id": "session-1",
                "thread_root_id": 1,
                "after_id": 1,
                "before_id": 3,
                "unread_only": false,
                "limit": 10,
                "mark_read": true
            }),
        );
        assert_eq!(read["structuredContent"]["channel"]["id"], "api-contract");
        assert_eq!(
            read["structuredContent"]["messages"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let read_req = api.last_read.borrow().clone().unwrap();
        assert_eq!(read_req.channel_id.as_str(), "api-contract");
        assert_eq!(read_req.thread_root_id, Some(1));
        assert_eq!(read_req.after_id, Some(1));
        assert_eq!(read_req.before_id, Some(3));
        assert_eq!(read_req.limit, Some(10));
        assert!(read_req.mark_read);

        let marked = call_tool(
            &server,
            "chat_read",
            json!({
                "channel_id": "api-contract",
                "session_id": "session-1",
                "mark_only": true,
                "last_read_id": 2
            }),
        );
        assert_eq!(marked["structuredContent"]["channel"]["last_message_id"], 2);
        assert_eq!(
            api.last_mark_read.borrow().as_ref().unwrap().last_read_id,
            Some(2)
        );

        let waited = call_tool(
            &server,
            "chat_wait",
            json!({
                "session_id": "session-1",
                "channel_id": "api-contract",
                "thread_root_id": 1,
                "mentions_only": true,
                "after_id": 1,
                "mark_read": true,
                "timeout_ms": 100
            }),
        );
        assert_eq!(waited["structuredContent"]["latest_id"], 2);
        let wait_req = api.last_wait.borrow().clone().unwrap();
        assert_eq!(wait_req.thread_root_id, Some(1));
        assert!(wait_req.mentions_only);
        assert_eq!(wait_req.after_id, Some(1));
        assert!(wait_req.mark_read);
        assert_eq!(wait_req.timeout_ms, 100);

        let found = call_tool(
            &server,
            "chat_search",
            json!({
                "query": "review",
                "session_id": "session-1",
                "channel_id": "api-contract",
                "author": "session-1",
                "mention": "frontend",
                "signal": "claim",
                "since_ms": 1_700_000_000_000u64,
                "limit": 15
            }),
        );
        assert_eq!(
            found["structuredContent"]["messages"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        let search_req = api.last_search.borrow().clone().unwrap();
        assert_eq!(
            search_req.viewer,
            ChatActorSpec::for_session(SessionId::new("session-1").unwrap())
        );
        assert_eq!(search_req.channel_id.unwrap().as_str(), "api-contract");
        assert_eq!(search_req.author.as_deref(), Some("session-1"));
        assert_eq!(search_req.mention.as_deref(), Some("frontend"));
        assert_eq!(search_req.signal, Some(ChatSignalKind::Claim));
        assert_eq!(search_req.since_ms, Some(1_700_000_000_000));
        assert_eq!(search_req.limit, Some(15));
    }

    fn assert_invalid_params(server: &McpServer<RecordingApi>, name: &str, arguments: Value) {
        let err = server
            .handle(JsonRpcRequest {
                id: JsonRpcId::Request(json!(format!("invalid-{name}"))),
                method: "tools/call".to_string(),
                params: Some(json!({
                    "name": name,
                    "arguments": arguments
                })),
            })
            .expect("response")
            .error
            .unwrap_or_else(|| panic!("expected invalid_params error for {name}"));
        assert_eq!(
            err.code, -32602,
            "unexpected error code for {name}: {err:?}"
        );
    }

    #[test]
    fn chat_tools_validate_boundaries_actions_and_guards() {
        let api = RecordingApi::new();
        let server = McpServer::new(api.clone());

        // chat_identity modes & missing session_id guards.
        let ro = call_tool(
            &server,
            "chat_identity",
            json!({ "include_members": false }),
        );
        assert!(ro["structuredContent"]["profile"].is_null());
        assert!(ro["structuredContent"]["members"].is_null());
        assert_invalid_params(&server, "chat_identity", json!({ "handle": "nope" }));
        assert_invalid_params(&server, "chat_identity", json!({ "role": "worker" }));

        // chat_channels actions (dm, open_dm, join, leave) & omitted session_id/unknown action.
        let dm = call_tool(
            &server,
            "chat_channels",
            json!({
                "action": "dm",
                "session_id": "session-1",
                "targets": ["session-2"]
            }),
        );
        let dm_id = dm["structuredContent"]["channel"]["id"].as_str().unwrap();
        assert!(dm_id.starts_with("dm-"));

        let open_dm = call_tool(
            &server,
            "chat_channels",
            json!({
                "action": "open_dm",
                "session_id": "session-1",
                "target": "human"
            }),
        );
        assert!(
            open_dm["structuredContent"]["channel"]["id"]
                .as_str()
                .is_some()
        );
        assert_eq!(
            api.last_open_dm.borrow().as_ref().unwrap().targets,
            vec!["human".to_string()]
        );

        call_tool(
            &server,
            "chat_channels",
            json!({ "action": "join", "session_id": "session-1", "channel_id": "#general" }),
        );
        assert!(api.last_join_leave.borrow().as_ref().unwrap().join);
        call_tool(
            &server,
            "chat_channels",
            json!({ "action": "leave", "session_id": "session-1", "channel_id": "general" }),
        );
        assert!(!api.last_join_leave.borrow().as_ref().unwrap().join);

        assert_invalid_params(
            &server,
            "chat_channels",
            json!({ "action": "create", "name": "room" }),
        );
        assert_invalid_params(
            &server,
            "chat_channels",
            json!({ "action": "dm", "targets": ["a"] }),
        );
        assert_invalid_params(
            &server,
            "chat_channels",
            json!({ "action": "open_dm", "target": "a" }),
        );
        assert_invalid_params(
            &server,
            "chat_channels",
            json!({ "action": "join", "channel_id": "general" }),
        );
        assert_invalid_params(
            &server,
            "chat_channels",
            json!({ "action": "dm", "session_id": "session-1" }),
        );
        assert_invalid_params(
            &server,
            "chat_channels",
            json!({ "action": "create", "session_id": "session-1", "name": "room", "kind": "private" }),
        );
        assert_invalid_params(&server, "chat_channels", json!({ "action": "bogus" }));

        // >= 1 ID bounds across send, read, wait, signal + limit/timeout/conflict guards.
        assert_invalid_params(
            &server,
            "chat_send",
            json!({ "channel_id": "general", "session_id": "session-1", "body": "hi", "thread_root_id": 0 }),
        );
        assert_invalid_params(
            &server,
            "chat_read",
            json!({ "channel_id": "general", "thread_root_id": 0 }),
        );
        assert_invalid_params(
            &server,
            "chat_read",
            json!({ "channel_id": "general", "before_id": 0 }),
        );
        assert_invalid_params(
            &server,
            "chat_read",
            json!({ "channel_id": "general", "limit": 0 }),
        );
        assert_invalid_params(
            &server,
            "chat_read",
            json!({ "channel_id": "general", "limit": CHAT_MAX_READ_LIMIT + 1 }),
        );
        assert_invalid_params(
            &server,
            "chat_read",
            json!({ "channel_id": "general", "mark_read": true }),
        );
        assert_invalid_params(
            &server,
            "chat_read",
            json!({ "channel_id": "general", "mark_only": true }),
        );
        assert_invalid_params(
            &server,
            "chat_read",
            json!({ "channel_id": "general", "unread_only": true }),
        );
        assert_invalid_params(
            &server,
            "chat_read",
            json!({ "channel_id": "general", "last_read_id": 1 }),
        );
        assert_invalid_params(
            &server,
            "chat_read",
            json!({ "channel_id": "general", "session_id": "session-1", "mark_only": true, "limit": 5 }),
        );
        assert_invalid_params(
            &server,
            "chat_wait",
            json!({ "session_id": "session-1", "thread_root_id": 0 }),
        );
        assert_invalid_params(
            &server,
            "chat_wait",
            json!({ "session_id": "session-1", "timeout_ms": CHAT_MAX_WAIT_TIMEOUT_MS + 1 }),
        );
        assert_invalid_params(
            &server,
            "chat_signal",
            json!({ "channel_id": "general", "message_id": 0, "session_id": "session-1", "signal": "ack" }),
        );
        assert_invalid_params(&server, "chat_search", json!({ "limit": 0 }));
        assert_invalid_params(
            &server,
            "chat_search",
            json!({ "limit": CHAT_MAX_SEARCH_LIMIT + 1 }),
        );
    }

    #[test]
    fn chat_tools_trim_spaces_and_reject_control_chars() {
        let api = RecordingApi::new();
        let server = McpServer::new(api.clone());

        // Spaces around session_id and channel_id are trimmed symmetrically across all chat tools.
        let sent = call_tool(
            &server,
            "chat_send",
            json!({
                "channel_id": " #general ",
                "from_session_id": " session-1 ",
                "body": "line 1\nline 2"
            }),
        );
        assert_eq!(sent["isError"], false);
        let send_req = api.last_send.borrow().clone().unwrap();
        assert_eq!(send_req.channel_id.as_str(), "general");
        assert_eq!(
            send_req.sender,
            ChatActorSpec::for_session(SessionId::new("session-1").unwrap())
        );
        assert_eq!(send_req.body, "line 1\nline 2");

        let waited = call_tool(
            &server,
            "chat_wait",
            json!({
                "session_id": " session-1 ",
                "channel_id": " general ",
                "timeout_ms": 10
            }),
        );
        assert_eq!(waited["isError"], false);
        let wait_req = api.last_wait.borrow().clone().unwrap();
        assert_eq!(
            wait_req.actor,
            ChatActorSpec::for_session(SessionId::new("session-1").unwrap())
        );
        assert_eq!(wait_req.channel_id.unwrap().as_str(), "general");

        let signaled = call_tool(
            &server,
            "chat_signal",
            json!({
                "channel_id": " #general ",
                "message_id": 1,
                "session_id": " session-1 ",
                "signal": " ack ",
                "note": "line 1\nline 2"
            }),
        );
        assert_eq!(signaled["isError"], false);
        let sig_req = api.last_signal.borrow().clone().unwrap();
        assert_eq!(sig_req.channel_id.as_str(), "general");
        assert_eq!(
            sig_req.actor,
            ChatActorSpec::for_session(SessionId::new("session-1").unwrap())
        );
        assert_eq!(sig_req.signal, ChatSignalKind::Ack);
        assert_eq!(sig_req.note.as_deref(), Some("line 1\nline 2"));

        let read = call_tool(
            &server,
            "chat_read",
            json!({
                "channel_id": " #general ",
                "session_id": " session-1 "
            }),
        );
        assert_eq!(read["isError"], false);
        let read_req = api.last_read.borrow().clone().unwrap();
        assert_eq!(read_req.channel_id.as_str(), "general");
        assert_eq!(
            read_req.viewer,
            ChatActorSpec::for_session(SessionId::new("session-1").unwrap())
        );

        let searched = call_tool(
            &server,
            "chat_search",
            json!({
                "session_id": " session-1 ",
                "channel_id": " general ",
                "signal": " ack "
            }),
        );
        assert_eq!(searched["isError"], false);
        let search_req = api.last_search.borrow().clone().unwrap();
        assert_eq!(
            search_req.viewer,
            ChatActorSpec::for_session(SessionId::new("session-1").unwrap())
        );
        assert_eq!(search_req.channel_id.unwrap().as_str(), "general");
        assert_eq!(search_req.signal, Some(ChatSignalKind::Ack));

        // Leading/trailing/embedded control characters must be rejected with -32602 invalid_params.
        for bad_sid in ["\tsession-1\n", "session-1\r", "\n", "\x1bsession-1"] {
            assert_invalid_params(
                &server,
                "chat_send",
                json!({ "channel_id": "general", "from_session_id": bad_sid, "body": "hi" }),
            );
            assert_invalid_params(
                &server,
                "chat_send",
                json!({ "channel_id": "general", "session_id": bad_sid, "body": "hi" }),
            );
            assert_invalid_params(&server, "chat_wait", json!({ "session_id": bad_sid }));
            assert_invalid_params(
                &server,
                "chat_signal",
                json!({ "channel_id": "general", "message_id": 1, "session_id": bad_sid, "signal": "ack" }),
            );
            assert_invalid_params(
                &server,
                "chat_read",
                json!({ "channel_id": "general", "session_id": bad_sid }),
            );
            assert_invalid_params(&server, "chat_identity", json!({ "session_id": bad_sid }));
            assert_invalid_params(
                &server,
                "chat_channels",
                json!({ "action": "list", "session_id": bad_sid }),
            );
            assert_invalid_params(&server, "chat_search", json!({ "session_id": bad_sid }));
        }

        for bad_ch in [
            "general\n",
            "\tgeneral\r",
            "\n",
            "\x1bgeneral",
            "\t#general",
        ] {
            assert_invalid_params(
                &server,
                "chat_send",
                json!({ "channel_id": bad_ch, "from_session_id": "session-1", "body": "hi" }),
            );
            assert_invalid_params(
                &server,
                "chat_wait",
                json!({ "session_id": "session-1", "channel_id": bad_ch }),
            );
            assert_invalid_params(
                &server,
                "chat_signal",
                json!({ "channel_id": bad_ch, "message_id": 1, "session_id": "session-1", "signal": "ack" }),
            );
            assert_invalid_params(&server, "chat_read", json!({ "channel_id": bad_ch }));
            assert_invalid_params(&server, "chat_search", json!({ "channel_id": bad_ch }));
        }

        assert_invalid_params(&server, "chat_search", json!({ "signal": "\tack\n" }));
        assert_invalid_params(
            &server,
            "chat_signal",
            json!({
                "channel_id": "general",
                "message_id": 1,
                "session_id": "session-1",
                "signal": "ack",
                "note": "bad\x1bnote"
            }),
        );
        assert_invalid_params(
            &server,
            "chat_identity",
            json!({ "session_id": "session-1", "handle": "agent\n" }),
        );
        assert_invalid_params(&server, "chat_channels", json!({ "action": "list\n" }));
        assert_invalid_params(
            &server,
            "chat_channels",
            json!({ "action": "create", "session_id": "session-1", "name": "ops\n" }),
        );
        assert_invalid_params(
            &server,
            "chat_channels",
            json!({ "action": "create", "session_id": "session-1", "name": "ops", "topic": "bad\ntopic" }),
        );
        assert_invalid_params(
            &server,
            "chat_signal",
            json!({
                "channel_id": "general",
                "message_id": 1,
                "session_id": "session-1",
                "signal": &"x".repeat(triage_core::chat::CHAT_SIGNAL_TAG_MAX_LEN + 1),
            }),
        );
        assert_invalid_params(
            &server,
            "chat_search",
            json!({ "signal": &"x".repeat(triage_core::chat::CHAT_SIGNAL_TAG_MAX_LEN + 1) }),
        );
        assert_invalid_params(&server, "chat_read", json!({ "channel_id": "a/b" }));
        assert_invalid_params(
            &server,
            "chat_send",
            json!({ "channel_id": "general", "from_session_id": "../bad", "body": "hi" }),
        );
        assert_invalid_params(
            &server,
            "chat_channels",
            json!({ "action": "create", "session_id": "session-1", "name": "!!!" }),
        );
        assert_invalid_params(
            &server,
            "chat_channels",
            json!({ "action": "create", "session_id": "session-1", "name": "dm-ops" }),
        );
        assert_invalid_params(
            &server,
            "chat_channels",
            json!({ "action": "dm", "session_id": "session-1", "targets": ["  "] }),
        );
        assert_invalid_params(
            &server,
            "chat_identity",
            json!({ "session_id": "session-1", "role": "bad\nrole" }),
        );
        let role_too_padded = format!("{}x", " ".repeat(triage_core::chat::CHAT_ROLE_MAX_LEN * 4));
        assert_invalid_params(
            &server,
            "chat_identity",
            json!({ "session_id": "session-1", "role": role_too_padded }),
        );
        let name_too_padded = format!("{}ops", " ".repeat(triage_core::chat::CHAT_TARGET_MAX_LEN));
        assert_invalid_params(
            &server,
            "chat_channels",
            json!({ "action": "create", "session_id": "session-1", "name": name_too_padded }),
        );
        let topic_too_padded = format!(
            "{}topic",
            " ".repeat(triage_core::chat::CHAT_TOPIC_MAX_LEN * 4)
        );
        assert_invalid_params(
            &server,
            "chat_channels",
            json!({ "action": "create", "session_id": "session-1", "name": "ops", "topic": topic_too_padded }),
        );
        let note_too_padded = format!(
            "{}note",
            " ".repeat(triage_core::chat::CHAT_SIGNAL_NOTE_MAX_LEN * 4)
        );
        assert_invalid_params(
            &server,
            "chat_signal",
            json!({
                "channel_id": "general",
                "message_id": 1,
                "session_id": "session-1",
                "signal": "ack",
                "note": note_too_padded,
            }),
        );
        assert_invalid_params(
            &server,
            "chat_send",
            json!({
                "channel_id": "general",
                "from_session_id": "session-1",
                "body": "hi",
                "mentions": ["bad target"],
            }),
        );
        assert_invalid_params(
            &server,
            "chat_send",
            json!({
                "channel_id": "general",
                "from_session_id": "session-1",
                "body": "hi",
                "mentions": ["x".repeat(193)],
            }),
        );

        let api = RecordingApi::new();
        let remote_win = start_session(
            &api,
            None,
            json!({ "command": "cmd.exe", "cwd": r"C:\Users\dev\repo" }),
            true,
        )
        .expect("remote Windows cwd must succeed from any host");
        assert!(remote_win.get("session_id").is_some());
        let remote_posix = start_session(
            &api,
            None,
            json!({ "command": "bash", "cwd": "/home/dev/repo" }),
            true,
        )
        .expect("remote POSIX cwd must succeed from any host");
        assert!(remote_posix.get("session_id").is_some());
    }
}
