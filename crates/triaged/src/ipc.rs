// Filesystem ops are only used by the Unix socket path and by tests; on Windows
// the named-pipe transport touches no filesystem entries.
#[cfg(any(unix, test))]
use std::fs;
#[cfg(unix)]
use std::io::BufWriter;
use std::io::{BufRead, BufReader, ErrorKind, Write};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};
#[cfg(unix)]
use std::os::unix::io::AsRawFd;
#[cfg(unix)]
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
#[cfg(any(unix, windows))]
use std::sync::OnceLock;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
#[cfg(any(unix, windows))]
use rand::Rng;
use serde::{Deserialize, Serialize};
use triage_core::activity::{
    AgentActivityEvent, AgentHookEventReport, ListAgentActivityRequest, SessionAgentTelemetry,
};
use triage_core::chat::{
    ChatChannel, ChatCreateChannelRequest, ChatJoinLeaveChannelRequest, ChatListChannelsRequest,
    ChatMarkReadRequest, ChatMemberProfile, ChatMessage, ChatOpenDmRequest,
    ChatReadMessagesRequest, ChatReadMessagesResponse, ChatRegisterProfileRequest,
    ChatSearchRequest, ChatSendMessageRequest, ChatSendMessageResponse, ChatSignalRequest,
    ChatSignalResponse, ChatWaitRequest, ChatWaitResponse,
};
use triage_core::judge::{JudgeRequest, JudgeVerdict, SessionJudgePolicy};
use triage_core::session::{
    AttachSessionRequest, AttachSessionResponse, ClientId, CompletedSession, InputLeaseRequest,
    LeaseChange, RailLayout, ResizeSessionRequest, RestoreSessionRequest,
    SendSessionMessageRequest, SendSessionMessageResponse, ServerUpdateInfo, SessionApi,
    SessionEventEnvelope, SessionEventReceiver, SessionId, SessionMessage, SessionSnapshot,
    StartSessionRequest, StyledRowsRequest, StyledRowsResponse, SubscribeSessionEventsRequest,
    WaitForSessionMessagesRequest, WaitForSessionsRequest, WaitForSessionsResponse,
    WriteInputRequest,
};

#[cfg(unix)]
use crate::session::SerializedHandover;
use crate::session::SessionManager;

const SUBSCRIPTION_HEARTBEAT_INTERVAL: Duration = Duration::from_secs(5);

/// Random identity for this daemon instance. Unlike a PID, launchd/Windows cannot
/// reuse it for the process started after a handover owner is killed.
#[cfg(any(unix, windows))]
static DAEMON_INSTANCE_TOKEN: OnceLock<[u8; 16]> = OnceLock::new();

#[cfg(any(unix, windows))]
static DAEMON_LINEAGE_TOKEN: std::sync::Mutex<Option<[u8; 16]>> = std::sync::Mutex::new(None);

#[cfg(any(unix, windows))]
pub(crate) fn daemon_instance_token() -> [u8; 16] {
    *DAEMON_INSTANCE_TOKEN.get_or_init(|| {
        let mut token = [0u8; 16];
        rand::thread_rng().fill(&mut token);
        token
    })
}

#[cfg(any(unix, windows))]
pub(crate) fn inherit_daemon_lineage(token: [u8; 16]) {
    *DAEMON_LINEAGE_TOKEN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(token);
}

#[cfg(any(unix, windows))]
fn daemon_lineage_token() -> [u8; 16] {
    DAEMON_LINEAGE_TOKEN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .unwrap_or_else(daemon_instance_token)
}

/// Local IPC transport seam.
///
/// The daemon's control plane speaks a newline-delimited JSON protocol over a
/// local, single-machine socket. On Unix that socket is a filesystem AF_UNIX
/// socket (hardened to `0o600`); on Windows it is a named pipe
/// (`\\.\pipe\triage-<user>`). Only the connect/listen primitives differ — the
/// wire protocol, request handlers, and client are shared. Handover (FD passing
/// via `SCM_RIGHTS`) is Unix-only and keeps its own `UnixStream` path.
mod transport {
    use super::*;

    /// A client-side connected local IPC stream. On Unix this is a `UnixStream`;
    /// on Windows it wraps `tokio::net::windows::named_pipe::NamedPipeClient`
    /// with a current-thread runtime so reads/writes enforce real timeouts.
    #[cfg(unix)]
    pub type ClientStream = UnixStream;
    #[cfg(windows)]
    pub struct ClientStream {
        // Declare `pipe` before `rt` so the NamedPipeClient always drops while
        // its Tokio runtime is still alive, letting mio drain IOCP on teardown.
        pipe: tokio::net::windows::named_pipe::NamedPipeClient,
        rt: tokio::runtime::Runtime,
        read_timeout: Option<Duration>,
        write_timeout: Option<Duration>,
    }

    #[cfg(windows)]
    impl std::io::Read for ClientStream {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            use tokio::io::AsyncReadExt;
            let timeout = self.read_timeout;
            self.rt.block_on(async {
                match timeout {
                    Some(dur) => tokio::time::timeout(dur, self.pipe.read(buf))
                        .await
                        .map_err(|_| {
                            std::io::Error::new(ErrorKind::TimedOut, "named pipe read timed out")
                        })?,
                    None => self.pipe.read(buf).await,
                }
            })
        }
    }

    #[cfg(windows)]
    impl std::io::Write for ClientStream {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            use tokio::io::AsyncWriteExt;
            let timeout = self.write_timeout;
            self.rt.block_on(async {
                match timeout {
                    Some(dur) => tokio::time::timeout(dur, self.pipe.write(buf))
                        .await
                        .map_err(|_| {
                            std::io::Error::new(ErrorKind::TimedOut, "named pipe write timed out")
                        })?,
                    None => self.pipe.write(buf).await,
                }
            })
        }

        fn flush(&mut self) -> std::io::Result<()> {
            use tokio::io::AsyncWriteExt;
            let timeout = self.write_timeout;
            self.rt.block_on(async {
                match timeout {
                    Some(dur) => {
                        tokio::time::timeout(dur, self.pipe.flush())
                            .await
                            .map_err(|_| {
                                std::io::Error::new(
                                    ErrorKind::TimedOut,
                                    "named pipe flush timed out",
                                )
                            })?
                    }
                    None => self.pipe.flush().await,
                }
            })
        }
    }

    /// Upper bound on how long a client waits for a daemon instance to become
    /// available. The accept loop re-arms in microseconds, so this only matters
    /// when every pipe instance is momentarily busy; without it a busy pipe
    /// (`ERROR_PIPE_BUSY`) could block the client indefinitely.
    #[cfg(windows)]
    const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
    #[cfg(windows)]
    const ERROR_PIPE_BUSY: i32 = 231;

    pub const CLIENT_READ_TIMEOUT: Duration = Duration::from_secs(12);
    const CLIENT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

    #[cfg(unix)]
    pub fn connect(path: &Path) -> std::io::Result<ClientStream> {
        let stream = UnixStream::connect(path)?;
        let _ = stream.set_read_timeout(Some(CLIENT_READ_TIMEOUT));
        let _ = stream.set_write_timeout(Some(CLIENT_WRITE_TIMEOUT));
        Ok(stream)
    }

    #[cfg(unix)]
    pub fn set_read_timeout(
        stream: &mut ClientStream,
        timeout: Option<Duration>,
    ) -> std::io::Result<()> {
        stream.set_read_timeout(timeout)
    }

    #[cfg(windows)]
    pub fn set_read_timeout(
        stream: &mut ClientStream,
        timeout: Option<Duration>,
    ) -> std::io::Result<()> {
        stream.read_timeout = timeout;
        Ok(())
    }

    #[cfg(windows)]
    pub fn connect(path: &Path) -> std::io::Result<ClientStream> {
        use tokio::net::windows::named_pipe::ClientOptions;

        let endpoint = super::display_endpoint(path);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let pipe = rt.block_on(async {
            let deadline = std::time::Instant::now() + CONNECT_TIMEOUT;
            loop {
                match ClientOptions::new().open(&endpoint) {
                    Ok(pipe) => return Ok(pipe),
                    Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                        if std::time::Instant::now() >= deadline {
                            return Err(std::io::Error::new(
                                ErrorKind::TimedOut,
                                format!("timed out waiting for busy named pipe {endpoint}"),
                            ));
                        }
                        let wait_ms = deadline
                            .saturating_duration_since(std::time::Instant::now())
                            .as_millis()
                            .clamp(1, 200) as u32;
                        let _ = crate::windows_security::wait_named_pipe(&endpoint, wait_ms);
                    }
                    Err(err) => return Err(err),
                }
            }
        })?;
        Ok(ClientStream {
            rt,
            pipe,
            read_timeout: Some(CLIENT_READ_TIMEOUT),
            write_timeout: Some(CLIENT_WRITE_TIMEOUT),
        })
    }

    /// Signal end-of-request to the server. On Unix we half-close the write side
    /// as a courtesy; on Windows the newline already frames the request, so this
    /// is a no-op (named pipes have no half-close).
    #[cfg(unix)]
    pub fn finish_write(stream: &ClientStream) -> std::io::Result<()> {
        stream.shutdown(std::net::Shutdown::Write)
    }

    #[cfg(windows)]
    pub fn finish_write(_stream: &ClientStream) -> std::io::Result<()> {
        Ok(())
    }

    /// Build the `interprocess` namespaced name for a Windows named pipe from the
    /// configured socket path (which on Windows carries the bare pipe name).
    /// The single legal named-pipe token for `path`. A pipe lives at
    /// `\\.\pipe\<token>`, where `<token>` must not contain a path separator. The
    /// default socket path is already a clean `triage-<user>`, but a
    /// caller-supplied or test path may be filesystem-like (`…\triage.sock`);
    /// collapse separators into a legal token that is still unique per distinct
    /// path (so parallel tests with different temp dirs don't collide). Shared by
    /// the connect/listen name builder and by user-facing endpoint display.
    #[cfg(windows)]
    pub fn windows_pipe_token(path: &Path) -> std::io::Result<String> {
        triage_core::ipc::windows_pipe_token(path)
    }

    /// Maximum length, in UTF-16 code units, for a named-pipe token. NPFS caps
    /// the full `\\.\pipe\<token>` path at 256 units; this leaves margin for the
    /// 9-unit `\\.\pipe\` prefix.
    #[cfg(all(windows, test))]
    pub const MAX_PIPE_TOKEN_LEN: usize = triage_core::ipc::MAX_WINDOWS_PIPE_TOKEN_LEN;
}

/// Human-facing description of the daemon's control endpoint, for log and error
/// messages. On Unix this is the socket file path; on Windows it is the full
/// named-pipe path (`\\.\pipe\<token>`), since the stored path holds only the
/// bare pipe token (a bare token reads like a typo in an error message).
pub fn display_endpoint(path: &Path) -> String {
    #[cfg(windows)]
    {
        if let Ok(token) = transport::windows_pipe_token(path) {
            return format!(r"\\.\pipe\{token}");
        }
    }
    path.display().to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcConfig {
    pub socket_path: PathBuf,
    /// How long to keep retrying a bind that fails only because another daemon
    /// still holds the socket.
    ///
    /// Zero for a normal start: finding the socket genuinely owned means another
    /// daemon is running, and failing immediately is the correct, loud answer.
    ///
    /// A successor that adopted sessions through a handover is the exception. It
    /// can reach this point while its predecessor is still finishing teardown, and
    /// there it owns live PTY masters — exiting would take every adopted session
    /// down with it. Waiting out the predecessor's exit turns a lost swap into a
    /// slightly slower one. See [`IpcConfig::with_bind_grace`].
    pub bind_grace: std::time::Duration,
}

impl IpcConfig {
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
            bind_grace: std::time::Duration::ZERO,
        }
    }

    /// Tolerate a socket still held by a predecessor for up to `grace`.
    ///
    /// Only meaningful for a daemon that adopted sessions via handover; see
    /// [`IpcConfig::bind_grace`].
    pub fn with_bind_grace(mut self, grace: std::time::Duration) -> Self {
        self.bind_grace = grace;
        self
    }
}

pub struct IpcServer {
    manager: Arc<SessionManager>,
    web_cache: Arc<crate::http::WebAssetCache>,
    config: IpcConfig,
}

impl IpcServer {
    pub fn new(
        manager: Arc<SessionManager>,
        web_cache: Arc<crate::http::WebAssetCache>,
        config: IpcConfig,
    ) -> Self {
        Self {
            manager,
            web_cache,
            config,
        }
    }

    #[cfg(unix)]
    pub fn serve(self) -> Result<()> {
        let listener = match PREBOUND_OWNER_SOCKET
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
        {
            Some((path, listener)) if path == self.config.socket_path => listener,
            Some((path, _)) => bail!(
                "pre-bound Unix socket {} does not match configured path {}",
                path.display(),
                self.config.socket_path.display()
            ),
            None => bind_owner_socket(&self.config.socket_path, self.config.bind_grace)?,
        };

        loop {
            match listener.accept() {
                Ok((stream, _addr)) => {
                    crate::handover::configure_unix_stream(&stream);
                    let manager = Arc::clone(&self.manager);
                    let web_cache = Arc::clone(&self.web_cache);
                    spawn_client_handler(move || handle_connection(manager, web_cache, stream));
                }
                Err(error) => {
                    tracing::warn!(error = ?error, "failed to accept Unix socket connection");
                }
            }
        }
    }

    #[cfg(windows)]
    pub fn serve(self) -> Result<()> {
        self.serve_with_on_bound(|| {})
    }

    #[cfg(windows)]
    pub fn serve_with_on_bound<F>(self, on_bound: F) -> Result<()>
    where
        F: FnOnce() + Send + 'static,
    {
        use tokio::net::windows::named_pipe::ServerOptions;

        let pipe_name = display_endpoint(&self.config.socket_path);
        let bind_grace = self.config.bind_grace;
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("triage-ipc-rt")
            .build()
            .context("building Tokio runtime for Windows IPC server")?;

        let manager = Arc::clone(&self.manager);
        let web_cache = Arc::clone(&self.web_cache);

        rt.block_on(async move {
            let mut first_opts = ServerOptions::new();
            first_opts.first_pipe_instance(true);
            let deadline = std::time::Instant::now() + bind_grace;
            let mut backoff = Duration::from_millis(25);
            let initial_server = loop {
                match crate::windows_security::create_owner_only_pipe_server(
                    &first_opts,
                    &pipe_name,
                ) {
                    Ok(server) => break server,
                    Err(error) => {
                        let retryable = matches!(error.raw_os_error(), Some(5 | 231));
                        if !retryable || std::time::Instant::now() >= deadline {
                            return Err(error).with_context(|| {
                                format!(
                                    "creating named pipe {pipe_name} (is another triaged already running?)"
                                )
                            });
                        }
                        tracing::info!(
                            pipe = %pipe_name,
                            %error,
                            "named pipe still held by outgoing daemon; retrying in {}ms",
                            backoff.as_millis()
                        );
                        tokio::time::sleep(backoff).await;
                        backoff = (backoff * 2).min(Duration::from_millis(250));
                    }
                }
            };

            OWN_SOCKET_BOUND.store(true, std::sync::atomic::Ordering::Release);
            // Invoke post-bind hook (used on cold start to safely run crash-reattach
            // only AFTER first_pipe_instance(true) proves no other daemon is running).
            on_bound();

            let mut next_server = initial_server;
            loop {
                match next_server.connect().await {
                    Ok(()) => {
                        let connected = next_server;
                        next_server = match crate::windows_security::create_owner_only_pipe_server(
                            &ServerOptions::new(),
                            &pipe_name,
                        ) {
                            Ok(server) => server,
                            Err(error) => {
                                tracing::warn!(?error, "failed recreating named pipe instance");
                                tokio::time::sleep(Duration::from_millis(25)).await;
                                match crate::windows_security::create_owner_only_pipe_server(
                                    &ServerOptions::new(),
                                    &pipe_name,
                                ) {
                                    Ok(server) => server,
                                    Err(err2) => {
                                        return Err(err2)
                                            .context("recreating named pipe instance");
                                    }
                                }
                            }
                        };
                        let manager = Arc::clone(&manager);
                        let web_cache = Arc::clone(&web_cache);
                        tokio::spawn(async move {
                            if let Err(error) =
                                handle_connection_windows(manager, web_cache, connected).await
                                && !is_closed_socket_error(&error)
                            {
                                tracing::warn!(error = ?error, "IPC client handler failed");
                            }
                        });
                    }
                    Err(error) => {
                        tracing::warn!(error = ?error, "failed to accept named pipe connection");
                    }
                }
            }
        })
    }
}

/// Spawn a detached worker thread to service one accepted IPC connection. Shared
/// by the Unix and Windows accept loops, which differ only in how they obtain
/// the stream. A clean client disconnect (`is_closed_socket_error`) is not worth
/// logging; anything else is surfaced as a warning.
#[cfg(unix)]
fn spawn_client_handler<F>(handler: F)
where
    F: FnOnce() -> Result<()> + Send + 'static,
{
    if let Err(error) = thread::Builder::new()
        .name("triage-ipc-client".to_string())
        .spawn(move || {
            if let Err(error) = handler()
                && !is_closed_socket_error(&error)
            {
                tracing::warn!(error = ?error, "IPC client handler failed");
            }
        })
    {
        tracing::warn!(error = ?error, "failed to spawn IPC client handler");
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IpcClient {
    socket_path: PathBuf,
}

impl IpcClient {
    pub fn new(socket_path: impl Into<PathBuf>) -> Self {
        Self {
            socket_path: socket_path.into(),
        }
    }

    pub fn reload_client_assets(&self) -> Result<()> {
        match self.round_trip(WireRequest::ReloadClientAssets)? {
            WireSuccess::Unit => Ok(()),
            other => bail!("unexpected reload response: {other:?}"),
        }
    }

    /// Tell the running daemon that the stop about to be requested is a real one,
    /// so it exits on the supervisor's stop signal instead of handing its sessions
    /// to a detached replacement. See `WireRequest::DisableShutdownRescue`.
    pub fn disable_shutdown_rescue(&self) -> Result<()> {
        match self.round_trip(WireRequest::DisableShutdownRescue)? {
            WireSuccess::Unit => Ok(()),
            other => bail!("unexpected disable-shutdown-rescue response: {other:?}"),
        }
    }

    /// Query the running daemon's PID and random instance token.
    #[cfg(any(unix, windows))]
    pub fn daemon_identity(&self) -> Result<(u32, [u8; 16])> {
        match self.round_trip(WireRequest::DaemonIdentity)? {
            WireSuccess::DaemonIdentity {
                pid,
                instance_token,
            } => Ok((pid, instance_token)),
            other => bail!("unexpected daemon-identity response: {other:?}"),
        }
    }

    /// Gracefully shut down the running daemon and terminate its live sessions.
    #[cfg(windows)]
    pub fn shutdown_daemon(&self) -> Result<()> {
        match self.round_trip(WireRequest::Shutdown)? {
            WireSuccess::Unit => Ok(()),
            other => bail!("unexpected shutdown response: {other:?}"),
        }
    }

    /// Asks the daemon to judge one agent tool call, returning an explicit `Result`
    /// so callers can distinguish between an authoritative policy verdict (even if `Ask`)
    /// and an IPC transport failure.
    pub fn judge_tool_call_result(&self, request: JudgeRequest) -> Result<JudgeVerdict> {
        let wire = triage_core::judge::JudgeToolCallWire {
            request,
            context: triage_core::judge::JudgeHookContext::default(),
        };
        match self.round_trip(WireRequest::JudgeToolCall(wire))? {
            WireSuccess::JudgeVerdict(verdict) => Ok(verdict),
            other => bail!("unexpected judge response: {other:?}"),
        }
    }

    /// Asks the daemon to judge one agent tool call.
    ///
    /// Infallible by construction: an unreachable daemon, a refused connection,
    /// or an unexpected reply all produce a fallback `ask`, which is the same
    /// prompt the user would have seen with no judge installed. The hook shim
    /// depends on this, since it must never be the reason an agent breaks.
    pub fn judge_tool_call(&self, request: JudgeRequest) -> JudgeVerdict {
        self.judge_tool_call_result(request)
            .unwrap_or_else(|error| JudgeVerdict::fallback(format!("daemon unreachable: {error}")))
    }

    /// Reports a non-blocking lifecycle hook event to the daemon with a short timeout.
    pub fn report_agent_hook_event(
        &self,
        report: AgentHookEventReport,
        timeout: Duration,
    ) -> Result<()> {
        match self.round_trip_with_timeout(WireRequest::ReportAgentHookEvent(report), timeout)? {
            WireSuccess::Unit => Ok(()),
            other => bail!("unexpected report_agent_hook_event response: {other:?}"),
        }
    }

    /// Approves a pairing device code and returns the generated PIN.
    pub fn approve_pairing_device_code(&self, device_code: &str) -> Result<PairingPinInfo> {
        match self.round_trip(WireRequest::ApprovePairingDeviceCode {
            device_code: device_code.to_string(),
        })? {
            WireSuccess::PairingPin(pin_info) => Ok(pin_info),
            other => bail!("unexpected approve pairing response: {other:?}"),
        }
    }

    fn round_trip(&self, request: WireRequest) -> Result<WireSuccess> {
        self.round_trip_with_extra_read_timeout(request, Duration::ZERO)
    }

    fn round_trip_with_timeout(
        &self,
        request: WireRequest,
        timeout: Duration,
    ) -> Result<WireSuccess> {
        let mut stream = transport::connect(&self.socket_path)
            .with_context(|| format!("connecting to {}", display_endpoint(&self.socket_path)))?;
        if !timeout.is_zero() {
            let _ = transport::set_read_timeout(&mut stream, Some(timeout));
        }
        write_json_line(&mut stream, &request).context("writing IPC request")?;
        transport::finish_write(&stream).context("finishing IPC request")?;

        let mut reader = BufReader::new(stream);
        let response: WireResponse = read_json_line(&mut reader)?.context("reading response")?;
        response.into_result()
    }

    fn round_trip_with_extra_read_timeout(
        &self,
        request: WireRequest,
        extra_read_timeout: Duration,
    ) -> Result<WireSuccess> {
        let mut stream = transport::connect(&self.socket_path)
            .with_context(|| format!("connecting to {}", display_endpoint(&self.socket_path)))?;
        if !extra_read_timeout.is_zero() {
            let _ = transport::set_read_timeout(
                &mut stream,
                Some(transport::CLIENT_READ_TIMEOUT.saturating_add(extra_read_timeout)),
            );
        }
        write_json_line(&mut stream, &request).context("writing IPC request")?;
        transport::finish_write(&stream).context("finishing IPC request")?;

        let mut reader = BufReader::new(stream);
        let response: WireResponse = read_json_line(&mut reader)?.context("reading response")?;
        response.into_result()
    }
}

pub use crate::session::PairingPinInfo;
pub use triage_core::ipc::default_socket_path;

pub const REMOTE_RPC_PATH: &str = "/rpc";

pub trait WireRpcTransport {
    fn round_trip_json(&self, request_json: &[u8], extra_timeout: Duration) -> Result<Vec<u8>>;
}

#[derive(Debug, Clone)]
pub struct WireRpcClient<T> {
    transport: T,
}

impl<T> WireRpcClient<T> {
    pub fn new(transport: T) -> Self {
        Self { transport }
    }
}

trait WireRoundTrip {
    fn round_trip_wire(&self, request: WireRequest, extra_timeout: Duration)
    -> Result<WireSuccess>;
}

impl WireRoundTrip for IpcClient {
    fn round_trip_wire(
        &self,
        request: WireRequest,
        extra_timeout: Duration,
    ) -> Result<WireSuccess> {
        self.round_trip_with_extra_read_timeout(request, extra_timeout)
    }
}

impl<T: WireRpcTransport> WireRoundTrip for WireRpcClient<T> {
    fn round_trip_wire(
        &self,
        request: WireRequest,
        extra_timeout: Duration,
    ) -> Result<WireSuccess> {
        let body = serde_json::to_vec(&request).context("encoding RPC request")?;
        let response_bytes = self.transport.round_trip_json(&body, extra_timeout)?;
        let response: WireResponse =
            serde_json::from_slice(&response_bytes).context("decoding RPC response")?;
        response.into_result()
    }
}

macro_rules! impl_wire_session_api_methods {
    () => {
        fn worker_operation(
            &self,
            request: triage_core::workers::WorkerRequest,
        ) -> Result<triage_core::workers::WorkerResponse> {
            match self.round_trip_wire(WireRequest::WorkerOperation(request), Duration::ZERO)? {
                WireSuccess::WorkerResponse(response) => Ok(response),
                other => bail!("unexpected managed worker response: {other:?}"),
            }
        }

        fn list_sessions(&self) -> Result<Vec<SessionId>> {
            match self.round_trip_wire(WireRequest::ListSessions, Duration::ZERO)? {
                WireSuccess::SessionIds(session_ids) => Ok(session_ids),
                other => bail!("unexpected list_sessions response: {other:?}"),
            }
        }

        fn start_session(&self, request: StartSessionRequest) -> Result<SessionId> {
            match self.round_trip_wire(WireRequest::StartSession(request), Duration::ZERO)? {
                WireSuccess::SessionId(session_id) => Ok(session_id),
                other => bail!("unexpected start_session response: {other:?}"),
            }
        }

        fn attach_session(&self, request: AttachSessionRequest) -> Result<AttachSessionResponse> {
            match self.round_trip_wire(WireRequest::AttachSession(request), Duration::ZERO)? {
                WireSuccess::AttachSession(response) => Ok(response),
                other => bail!("unexpected attach_session response: {other:?}"),
            }
        }

        fn acquire_input_lease(&self, request: InputLeaseRequest) -> Result<LeaseChange> {
            match self.round_trip_wire(WireRequest::AcquireInputLease(request), Duration::ZERO)? {
                WireSuccess::LeaseChange(change) => Ok(change),
                other => bail!("unexpected acquire_input_lease response: {other:?}"),
            }
        }

        fn release_input_lease(
            &self,
            session_id: SessionId,
            client_id: ClientId,
        ) -> Result<LeaseChange> {
            match self.round_trip_wire(
                WireRequest::ReleaseInputLease {
                    session_id,
                    client_id,
                },
                Duration::ZERO,
            )? {
                WireSuccess::LeaseChange(change) => Ok(change),
                other => bail!("unexpected release_input_lease response: {other:?}"),
            }
        }

        fn write_input(&self, request: WriteInputRequest) -> Result<()> {
            match self.round_trip_wire(WireRequest::WriteInput(request), Duration::ZERO)? {
                WireSuccess::Unit => Ok(()),
                other => bail!("unexpected write_input response: {other:?}"),
            }
        }

        fn resize_session(&self, request: ResizeSessionRequest) -> Result<SessionSnapshot> {
            match self.round_trip_wire(WireRequest::ResizeSession(request), Duration::ZERO)? {
                WireSuccess::SessionSnapshot(snapshot) => Ok(snapshot),
                other => bail!("unexpected resize_session response: {other:?}"),
            }
        }

        fn restore_session(&self, request: RestoreSessionRequest) -> Result<SessionSnapshot> {
            match self.round_trip_wire(WireRequest::RestoreSession(request), Duration::ZERO)? {
                WireSuccess::SessionSnapshot(snapshot) => Ok(snapshot),
                other => bail!("unexpected restore_session response: {other:?}"),
            }
        }

        fn snapshot_session(&self, session_id: SessionId) -> Result<SessionSnapshot> {
            match self
                .round_trip_wire(WireRequest::SnapshotSession { session_id }, Duration::ZERO)?
            {
                WireSuccess::SessionSnapshot(snapshot) => Ok(snapshot),
                other => bail!("unexpected snapshot_session response: {other:?}"),
            }
        }

        fn styled_rows(&self, request: StyledRowsRequest) -> Result<StyledRowsResponse> {
            match self.round_trip_wire(WireRequest::StyledRows(request), Duration::ZERO)? {
                WireSuccess::StyledRows(response) => Ok(response),
                other => bail!("unexpected styled_rows response: {other:?}"),
            }
        }

        fn send_session_message(
            &self,
            from: SessionId,
            to: SessionId,
            body: String,
        ) -> Result<u64> {
            match self.round_trip_wire(
                WireRequest::SendSessionMessage { from, to, body },
                Duration::ZERO,
            )? {
                WireSuccess::SessionMessageId(id) => Ok(id),
                other => bail!("unexpected send_session_message response: {other:?}"),
            }
        }

        fn send_session_message_with_options(
            &self,
            request: SendSessionMessageRequest,
        ) -> Result<SendSessionMessageResponse> {
            match self.round_trip_wire(
                WireRequest::SendSessionMessageWithOptions(request),
                Duration::ZERO,
            )? {
                WireSuccess::SendSessionMessageResponse(response) => Ok(response),
                other => bail!("unexpected send_session_message_with_options response: {other:?}"),
            }
        }

        fn receive_session_messages(&self, session_id: SessionId) -> Result<Vec<SessionMessage>> {
            match self.round_trip_wire(
                WireRequest::ReceiveSessionMessages { session_id },
                Duration::ZERO,
            )? {
                WireSuccess::SessionMessages(messages) => Ok(messages),
                other => bail!("unexpected receive_session_messages response: {other:?}"),
            }
        }

        fn wait_for_session_messages(
            &self,
            request: WaitForSessionMessagesRequest,
        ) -> Result<Vec<SessionMessage>> {
            let extra = Duration::from_millis(request.timeout_ms);
            match self.round_trip_wire(WireRequest::WaitForSessionMessages(request), extra)? {
                WireSuccess::SessionMessages(messages) => Ok(messages),
                other => bail!("unexpected wait_for_session_messages response: {other:?}"),
            }
        }

        fn wait_for_sessions(
            &self,
            request: WaitForSessionsRequest,
        ) -> Result<WaitForSessionsResponse> {
            let extra = Duration::from_millis(request.timeout_ms);
            match self.round_trip_wire(WireRequest::WaitForSessions(request), extra)? {
                WireSuccess::WaitForSessions(response) => Ok(response),
                other => bail!("unexpected wait_for_sessions response: {other:?}"),
            }
        }

        fn ack_session_messages(&self, session_id: SessionId, message_ids: Vec<u64>) -> Result<()> {
            match self.round_trip_wire(
                WireRequest::AckSessionMessages {
                    session_id,
                    message_ids,
                },
                Duration::ZERO,
            )? {
                WireSuccess::Unit => Ok(()),
                other => bail!("unexpected ack_session_messages response: {other:?}"),
            }
        }

        fn shutdown_session(&self, session_id: SessionId) -> Result<CompletedSession> {
            match self
                .round_trip_wire(WireRequest::ShutdownSession { session_id }, Duration::ZERO)?
            {
                WireSuccess::CompletedSession(completed) => Ok(completed),
                other => bail!("unexpected shutdown_session response: {other:?}"),
            }
        }

        fn session_judge_policy(&self, session_id: SessionId) -> Result<SessionJudgePolicy> {
            match self.round_trip_wire(
                WireRequest::SessionJudgePolicy { session_id },
                Duration::ZERO,
            )? {
                WireSuccess::SessionJudgePolicy(policy) => Ok(policy),
                other => bail!("unexpected session_judge_policy response: {other:?}"),
            }
        }

        fn set_session_judge_policy(
            &self,
            session_id: SessionId,
            enabled: Option<bool>,
        ) -> Result<triage_core::judge::SessionJudgePolicy> {
            match self.round_trip_wire(
                WireRequest::SetSessionJudgePolicy {
                    session_id,
                    enabled,
                },
                Duration::ZERO,
            )? {
                WireSuccess::SessionJudgePolicy(policy) => Ok(policy),
                other => bail!("unexpected set_session_judge_policy response: {other:?}"),
            }
        }

        fn get_rail_layout(&self) -> Result<RailLayout> {
            match self.round_trip_wire(WireRequest::GetRailLayout, Duration::ZERO)? {
                WireSuccess::RailLayout(layout) => Ok(layout),
                other => bail!("unexpected get_rail_layout response: {other:?}"),
            }
        }

        /// Ask the daemon for its update status (Phase 4, the TUI banner). This is a
        /// best-effort, read-only query: any IPC failure (daemon mid-restart,
        /// unexpected reply) falls back to "this build, nothing newer" so the banner
        /// simply stays hidden rather than surfacing an error.
        fn server_update_info(&self) -> ServerUpdateInfo {
            match self.round_trip_wire(WireRequest::ServerUpdateInfo, Duration::ZERO) {
                Ok(WireSuccess::ServerUpdateInfo(info)) => info,
                _ => ServerUpdateInfo {
                    server_version: env!("CARGO_PKG_VERSION").to_string(),
                    update_available: false,
                    latest_version: None,
                },
            }
        }

        fn chat_register_profile(
            &self,
            request: ChatRegisterProfileRequest,
        ) -> Result<ChatMemberProfile> {
            match self.round_trip_wire(WireRequest::ChatRegisterProfile(request), Duration::ZERO)? {
                WireSuccess::ChatMemberProfile(profile) => Ok(profile),
                other => bail!("unexpected chat_register_profile response: {other:?}"),
            }
        }

        fn chat_list_members(&self) -> Result<Vec<ChatMemberProfile>> {
            match self.round_trip_wire(WireRequest::ChatListMembers, Duration::ZERO)? {
                WireSuccess::ChatMembers(members) => Ok(members),
                other => bail!("unexpected chat_list_members response: {other:?}"),
            }
        }

        fn chat_list_channels(&self, request: ChatListChannelsRequest) -> Result<Vec<ChatChannel>> {
            match self.round_trip_wire(WireRequest::ChatListChannels(request), Duration::ZERO)? {
                WireSuccess::ChatChannels(channels) => Ok(channels),
                other => bail!("unexpected chat_list_channels response: {other:?}"),
            }
        }

        fn chat_create_channel(&self, request: ChatCreateChannelRequest) -> Result<ChatChannel> {
            match self.round_trip_wire(WireRequest::ChatCreateChannel(request), Duration::ZERO)? {
                WireSuccess::ChatChannel(channel) => Ok(channel),
                other => bail!("unexpected chat_create_channel response: {other:?}"),
            }
        }

        fn chat_open_dm(&self, request: ChatOpenDmRequest) -> Result<ChatChannel> {
            match self.round_trip_wire(WireRequest::ChatOpenDm(request), Duration::ZERO)? {
                WireSuccess::ChatChannel(channel) => Ok(channel),
                other => bail!("unexpected chat_open_dm response: {other:?}"),
            }
        }

        fn chat_join_leave_channel(
            &self,
            request: ChatJoinLeaveChannelRequest,
        ) -> Result<ChatChannel> {
            match self
                .round_trip_wire(WireRequest::ChatJoinLeaveChannel(request), Duration::ZERO)?
            {
                WireSuccess::ChatChannel(channel) => Ok(channel),
                other => bail!("unexpected chat_join_leave_channel response: {other:?}"),
            }
        }

        fn chat_send_message(
            &self,
            request: ChatSendMessageRequest,
        ) -> Result<ChatSendMessageResponse> {
            match self.round_trip_wire(WireRequest::ChatSendMessage(request), Duration::ZERO)? {
                WireSuccess::ChatSendMessageResponse(resp) => Ok(resp),
                other => bail!("unexpected chat_send_message response: {other:?}"),
            }
        }

        fn chat_read_messages(
            &self,
            request: ChatReadMessagesRequest,
        ) -> Result<ChatReadMessagesResponse> {
            match self.round_trip_wire(WireRequest::ChatReadMessages(request), Duration::ZERO)? {
                WireSuccess::ChatReadMessagesResponse(resp) => Ok(resp),
                other => bail!("unexpected chat_read_messages response: {other:?}"),
            }
        }

        fn chat_wait(&self, request: ChatWaitRequest) -> Result<ChatWaitResponse> {
            let extra = Duration::from_millis(request.timeout_ms);
            match self.round_trip_wire(WireRequest::ChatWait(request), extra)? {
                WireSuccess::ChatWaitResponse(resp) => Ok(resp),
                other => bail!("unexpected chat_wait response: {other:?}"),
            }
        }

        fn chat_signal(&self, request: ChatSignalRequest) -> Result<ChatSignalResponse> {
            match self.round_trip_wire(WireRequest::ChatSignal(request), Duration::ZERO)? {
                WireSuccess::ChatSignalResponse(resp) => Ok(resp),
                other => bail!("unexpected chat_signal response: {other:?}"),
            }
        }

        fn chat_mark_read(&self, request: ChatMarkReadRequest) -> Result<ChatChannel> {
            match self.round_trip_wire(WireRequest::ChatMarkRead(request), Duration::ZERO)? {
                WireSuccess::ChatChannel(channel) => Ok(channel),
                other => bail!("unexpected chat_mark_read response: {other:?}"),
            }
        }

        fn chat_search(&self, request: ChatSearchRequest) -> Result<Vec<ChatMessage>> {
            match self.round_trip_wire(WireRequest::ChatSearch(request), Duration::ZERO)? {
                WireSuccess::ChatMessages(messages) => Ok(messages),
                other => bail!("unexpected chat_search response: {other:?}"),
            }
        }

        fn list_agent_activity(
            &self,
            request: ListAgentActivityRequest,
        ) -> Result<Vec<AgentActivityEvent>> {
            match self.round_trip_wire(WireRequest::ListAgentActivity(request), Duration::ZERO)? {
                WireSuccess::AgentActivityEvents(events) => Ok(events),
                other => bail!("unexpected list_agent_activity response: {other:?}"),
            }
        }

        fn list_agent_telemetry(&self) -> Result<Vec<SessionAgentTelemetry>> {
            match self.round_trip_wire(WireRequest::ListAgentTelemetry, Duration::ZERO)? {
                WireSuccess::AgentTelemetry(telemetry) => Ok(telemetry),
                other => bail!("unexpected list_agent_telemetry response: {other:?}"),
            }
        }
    };
}

impl<T: WireRpcTransport + Send + Sync> SessionApi for WireRpcClient<T> {
    impl_wire_session_api_methods!();

    fn subscribe_session_events(&self, _session_id: SessionId) -> Result<SessionEventReceiver> {
        bail!("session event subscriptions are not supported over remote HTTP RPC")
    }
}

impl SessionApi for IpcClient {
    impl_wire_session_api_methods!();

    fn subscribe_session_events(&self, session_id: SessionId) -> Result<SessionEventReceiver> {
        self.subscribe_session_events_from(SubscribeSessionEventsRequest {
            session_id,
            after_event_seq: None,
        })
    }

    fn subscribe_session_events_from(
        &self,
        request: SubscribeSessionEventsRequest,
    ) -> Result<SessionEventReceiver> {
        let mut stream = transport::connect(&self.socket_path)
            .with_context(|| format!("connecting to {}", display_endpoint(&self.socket_path)))?;
        write_json_line(
            &mut stream,
            &WireRequest::SubscribeSessionEvents {
                session_id: request.session_id,
                after_event_seq: request.after_event_seq,
            },
        )
        .context("writing IPC subscribe request")?;
        transport::finish_write(&stream).context("finishing IPC subscribe request")?;

        // The client only reads from here on, so a single handle suffices.
        let mut reader = BufReader::new(stream);
        let response: WireResponse =
            read_json_line(&mut reader)?.context("reading subscribe response")?;
        match response.into_result()? {
            WireSuccess::Subscribed => {}
            other => bail!("unexpected subscribe response: {other:?}"),
        }

        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("triage-ipc-events".to_string())
            .spawn(move || {
                for line in reader.lines() {
                    let Ok(line) = line else {
                        break;
                    };
                    let Ok(response) = serde_json::from_str::<WireResponse>(&line) else {
                        break;
                    };
                    match response.into_result() {
                        Ok(WireSuccess::SessionEvent(envelope)) => {
                            if tx.send(envelope).is_err() {
                                break;
                            }
                        }
                        Ok(WireSuccess::Heartbeat) => {}
                        _ => break,
                    }
                }
            })
            .context("spawning Unix socket event reader")?;

        Ok(rx)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum WireRequest {
    WorkerOperation(triage_core::workers::WorkerRequest),
    ListSessions,
    StartSession(StartSessionRequest),
    AttachSession(AttachSessionRequest),
    SubscribeSessionEvents {
        session_id: SessionId,
        after_event_seq: Option<u64>,
    },
    AcquireInputLease(InputLeaseRequest),
    ReleaseInputLease {
        session_id: SessionId,
        client_id: ClientId,
    },
    WriteInput(WriteInputRequest),
    ResizeSession(ResizeSessionRequest),
    RestoreSession(RestoreSessionRequest),
    SnapshotSession {
        session_id: SessionId,
    },
    StyledRows(StyledRowsRequest),
    SendSessionMessage {
        from: SessionId,
        to: SessionId,
        body: String,
    },
    SendSessionMessageWithOptions(SendSessionMessageRequest),
    ReceiveSessionMessages {
        session_id: SessionId,
    },
    WaitForSessionMessages(WaitForSessionMessagesRequest),
    WaitForSessions(WaitForSessionsRequest),
    AckSessionMessages {
        session_id: SessionId,
        message_ids: Vec<u64>,
    },
    ShutdownSession {
        session_id: SessionId,
    },
    Handover,
    /// Metadata-first handover framing. Descriptors follow only after the whole
    /// state document has arrived, so an interrupted first frame cannot strand
    /// anonymous PTY masters in the successor.
    HandoverV2,
    /// Check whether this connection reached the daemon that supplied a particular
    /// handover. Used only by the successor after its handover stream closes
    /// unexpectedly.
    HandoverProbe {
        owner_token: [u8; 16],
    },
    /// Return this daemon's PID and random instance token (used by `reload`).
    DaemonIdentity,
    /// Gracefully terminate all live sessions and exit the daemon (used by
    /// `triaged service stop` on Windows).
    Shutdown,
    ReloadClientAssets,
    ServerUpdateInfo,
    /// "The next terminating signal is a real stop; do not hand my sessions to a
    /// replacement." Sent by `triaged service stop` / `service uninstall` before
    /// they ask the supervisor to stop the job, because that stop arrives as a
    /// SIGTERM and the daemon otherwise answers one by starting a detached
    /// successor (see [`crate::shutdown`]). Without this, `uninstall` would leave a
    /// daemon running.
    DisableShutdownRescue,
    JudgeToolCall(triage_core::judge::JudgeToolCallWire),
    SessionJudgePolicy {
        session_id: SessionId,
    },
    SetSessionJudgePolicy {
        session_id: SessionId,
        enabled: Option<bool>,
    },
    GetRailLayout,
    ApprovePairingDeviceCode {
        device_code: String,
    },
    ChatRegisterProfile(ChatRegisterProfileRequest),
    ChatListMembers,
    ChatListChannels(ChatListChannelsRequest),
    ChatCreateChannel(ChatCreateChannelRequest),
    ChatOpenDm(ChatOpenDmRequest),
    ChatJoinLeaveChannel(ChatJoinLeaveChannelRequest),
    ChatSendMessage(ChatSendMessageRequest),
    ChatReadMessages(ChatReadMessagesRequest),
    ChatWait(ChatWaitRequest),
    ChatSignal(ChatSignalRequest),
    ChatMarkRead(ChatMarkReadRequest),
    ChatSearch(ChatSearchRequest),
    ReportAgentHookEvent(AgentHookEventReport),
    ListAgentActivity(ListAgentActivityRequest),
    ListAgentTelemetry,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum WireResponse {
    Ok(Box<WireSuccess>),
    Err { message: String },
}

impl WireResponse {
    fn from_result(result: Result<WireSuccess>) -> Self {
        match result {
            Ok(success) => Self::Ok(Box::new(success)),
            Err(error) => Self::Err {
                message: error.to_string(),
            },
        }
    }

    fn into_result(self) -> Result<WireSuccess> {
        match self {
            Self::Ok(success) => Ok(*success),
            Self::Err { message } => Err(anyhow!(message)),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
enum WireSuccess {
    WorkerResponse(triage_core::workers::WorkerResponse),
    Unit,
    SessionIds(Vec<SessionId>),
    SessionId(SessionId),
    AttachSession(AttachSessionResponse),
    LeaseChange(LeaseChange),
    SessionSnapshot(SessionSnapshot),
    StyledRows(StyledRowsResponse),
    SessionMessageId(u64),
    SendSessionMessageResponse(SendSessionMessageResponse),
    SessionMessages(Vec<SessionMessage>),
    WaitForSessions(WaitForSessionsResponse),
    CompletedSession(CompletedSession),
    Subscribed,
    SessionEvent(SessionEventEnvelope),
    Heartbeat,
    HandoverState(crate::handover::HandoverState),
    DaemonIdentity { pid: u32, instance_token: [u8; 16] },
    ServerUpdateInfo(ServerUpdateInfo),
    JudgeVerdict(JudgeVerdict),
    SessionJudgePolicy(SessionJudgePolicy),
    RailLayout(RailLayout),
    PairingPin(PairingPinInfo),
    ChatMemberProfile(ChatMemberProfile),
    ChatMembers(Vec<ChatMemberProfile>),
    ChatChannel(ChatChannel),
    ChatChannels(Vec<ChatChannel>),
    ChatSendMessageResponse(ChatSendMessageResponse),
    ChatReadMessagesResponse(ChatReadMessagesResponse),
    ChatWaitResponse(ChatWaitResponse),
    ChatSignalResponse(ChatSignalResponse),
    ChatMessages(Vec<ChatMessage>),
    AgentActivityEvents(Vec<AgentActivityEvent>),
    AgentTelemetry(Vec<SessionAgentTelemetry>),
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct SocketIdentity {
    device: u64,
    inode: u64,
}

#[cfg(unix)]
pub(crate) fn socket_path_identity(path: &Path) -> Option<SocketIdentity> {
    let metadata = fs::metadata(path).ok()?;
    Some(SocketIdentity {
        device: metadata.dev(),
        inode: metadata.ino(),
    })
}

#[cfg(unix)]
#[allow(clippy::unnecessary_cast)] // libc's dev_t/ino_t widths differ by Unix target.
pub(crate) fn socket_fd_identity(fd: std::os::unix::io::RawFd) -> Option<SocketIdentity> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::zeroed();
    // SAFETY: `stat` points to enough writable storage and `fd` is only queried.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // SAFETY: a successful `fstat` initialized the structure.
    let stat = unsafe { stat.assume_init() };
    Some(SocketIdentity {
        device: stat.st_dev as u64,
        inode: stat.st_ino as u64,
    })
}

/// Identity of the socket this daemon bound.
///
/// Recorded so teardown can tell its own socket from one a successor has since
/// bound at the same path. Without that check the choice is between never
/// cleaning up (leaving a stale file every swap, which widens the
/// unlink-then-bind race between two concurrent starters) and unlinking blindly
/// (which can delete a live successor's socket, since the commit byte releases it
/// before we exit). Comparing identity gets both: we clean up after ourselves and
/// never touch anyone else's.
#[cfg(unix)]
static OWNED_SOCKET_ID: std::sync::Mutex<Option<SocketIdentity>> = std::sync::Mutex::new(None);

#[cfg(unix)]
static PREBOUND_OWNER_SOCKET: std::sync::Mutex<Option<(PathBuf, UnixListener)>> =
    std::sync::Mutex::new(None);

/// Try to reserve the owner socket before adopted PTY readers start. Once this
/// succeeds, `IpcServer::serve` consumes the listener, so a KeepAlive respawn
/// cannot bind the pathname during session adoption.
#[cfg(unix)]
pub fn try_prebind_owner_socket(socket_path: &Path) -> Result<bool> {
    match try_bind_owner_socket(socket_path)? {
        Some(listener) => {
            *PREBOUND_OWNER_SOCKET
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) =
                Some((socket_path.to_path_buf(), listener));
            Ok(true)
        }
        None => Ok(false),
    }
}

/// Whether *this* process has bound the owner socket and is therefore reachable by a
/// successor's handover request.
///
/// A connect probe cannot answer that question: during a swap the path can be
/// answered by a predecessor that has already detached its sessions, so a successor
/// started on the strength of it would hand over from a daemon with nothing left to
/// give. Set once, on a successful bind, and never cleared: the process exits rather
/// than unbinding.
#[cfg(any(unix, windows))]
static OWN_SOCKET_BOUND: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Whether this process has bound its owner socket/pipe. See [`OWN_SOCKET_BOUND`].
#[cfg(unix)]
pub(crate) fn own_socket_is_bound() -> bool {
    OWN_SOCKET_BOUND.load(std::sync::atomic::Ordering::Acquire)
}

/// Remove the socket this process bound, if it is still the one at the default path.
///
/// For any orderly exit: the handover teardown below, and the shutdown rescue's own
/// exits (see [`crate::shutdown`]). Leaving the file behind widens the window where two
/// concurrent starters both remove it and both bind.
#[cfg(unix)]
pub(crate) fn unlink_own_default_socket() {
    unlink_own_socket(&default_socket_path());
}

/// Remove `socket_path`, but only while it still refers to the socket this
/// process bound. A no-op if a successor has already rebound the path.
#[cfg(unix)]
fn unlink_own_socket(socket_path: &Path) {
    let owned = *OWNED_SOCKET_ID
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(owned) = owned else {
        return;
    };
    if socket_path_identity(socket_path) == Some(owned) {
        let _ = fs::remove_file(socket_path);
    }
}

/// Bind the owner socket, waiting out a predecessor that still holds it for up to
/// `grace` (see [`IpcConfig::bind_grace`]). With a zero grace this fails on the
/// first attempt, exactly as an ordinary start should.
#[cfg(unix)]
fn bind_owner_socket(socket_path: &Path, grace: std::time::Duration) -> Result<UnixListener> {
    let deadline = std::time::Instant::now() + grace;
    let mut backoff = std::time::Duration::from_millis(50);
    loop {
        match try_bind_owner_socket(socket_path) {
            Ok(Some(listener)) => return Ok(listener),
            Ok(None) => {}
            // Inside the grace, retry *any* failure rather than propagating it.
            // The caller that sets a grace is holding adopted PTY masters, so
            // returning here exits the process and loses every one of them —
            // strictly worse than trying again. These races are real and benign:
            // a predecessor on an older build still unlinks on its way out, so
            // our `remove_file` can lose to it and report NotFound, and a bind can
            // lose to whoever else is starting and report EADDRINUSE. With a zero
            // grace the deadline has already passed and the error propagates
            // immediately, exactly as a fresh start requires.
            Err(error) => {
                if std::time::Instant::now() >= deadline {
                    return Err(error);
                }
                tracing::warn!(
                    socket_path = %socket_path.display(),
                    %error,
                    "bind attempt failed while a predecessor finishes teardown; retrying"
                );
            }
        }
        if std::time::Instant::now() >= deadline {
            bail!("Unix socket {} is already in use", socket_path.display());
        }
        tracing::info!(
            socket_path = %socket_path.display(),
            "socket still held by the outgoing daemon; retrying bind in {}ms",
            backoff.as_millis()
        );
        std::thread::sleep(backoff);
        backoff = (backoff * 2).min(std::time::Duration::from_millis(500));
    }
}

/// One bind attempt. `Ok(None)` means a live daemon currently owns the socket —
/// the single condition that is worth retrying; every other failure is returned
/// as an error.
#[cfg(unix)]
fn try_bind_owner_socket(socket_path: &Path) -> Result<Option<UnixListener>> {
    if let Some(parent) = socket_path.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating socket directory {}", parent.display()))?;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700))
            .with_context(|| format!("securing socket directory {}", parent.display()))?;
    }

    let lock_path = socket_path.with_extension("bind.lock");
    let bind_lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .with_context(|| format!("opening socket bind lock {}", lock_path.display()))?;
    // SAFETY: `bind_lock` owns this descriptor for the duration of the critical
    // connect/remove/bind sequence. All current triaged starters use this lock.
    if unsafe { libc::flock(bind_lock.as_raw_fd(), libc::LOCK_EX) } != 0 {
        return Err(std::io::Error::last_os_error())
            .with_context(|| format!("locking socket bind lock {}", lock_path.display()));
    }

    if socket_path.exists() {
        let observed_identity = socket_path_identity(socket_path);
        match UnixStream::connect(socket_path) {
            // Someone is answering: retryable, since during a handover that
            // someone is a predecessor on its way out.
            Ok(_) => return Ok(None),
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::ConnectionRefused | ErrorKind::NotFound
                ) =>
            {
                match (observed_identity, socket_path_identity(socket_path)) {
                    (Some(observed), Some(current)) if observed == current => {
                        fs::remove_file(socket_path).with_context(|| {
                            format!("removing stale socket {}", socket_path.display())
                        })?;
                    }
                    (Some(_), Some(_)) => return Ok(None),
                    (_, None) => {}
                    (None, Some(_)) => return Ok(None),
                }
            }
            Err(error) => {
                return Err(error).with_context(|| {
                    format!("checking existing socket {}", socket_path.display())
                });
            }
        }
    }

    let listener = UnixListener::bind(socket_path)
        .with_context(|| format!("binding Unix socket {}", socket_path.display()))?;
    fs::set_permissions(socket_path, fs::Permissions::from_mode(0o600))
        .with_context(|| format!("securing Unix socket {}", socket_path.display()))?;
    // Remember which socket is ours so teardown never unlinks a successor's. A
    // failure here only costs the cleanup, so it must not fail the bind.
    if let Some(identity) = socket_path_identity(socket_path) {
        *OWNED_SOCKET_ID
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(identity);
    }
    OWN_SOCKET_BOUND.store(true, std::sync::atomic::Ordering::Release);
    Ok(Some(listener))
}

/// Result of checking the daemon reached by a Phase-2 recovery probe.
#[cfg(any(unix, windows))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HandoverPeerStatus {
    Original,
    Replacement,
    Indeterminate,
    Unreachable,
}

#[cfg(windows)]
pub(crate) fn probe_handover_peer(pipe_path: &Path, owner_token: [u8; 16]) -> HandoverPeerStatus {
    let mut stream = match transport::connect(pipe_path) {
        Ok(s) => s,
        Err(_) => return HandoverPeerStatus::Unreachable,
    };
    let _ = transport::set_read_timeout(
        &mut stream,
        Some(crate::handover::HANDOVER_TEARDOWN_TIMEOUT),
    );
    if write_json_line(&mut stream, &WireRequest::HandoverProbe { owner_token }).is_err()
        || stream.flush().is_err()
    {
        return HandoverPeerStatus::Indeterminate;
    }
    let mut reader = BufReader::new(stream);
    match read_json_line::<WireResponse>(&mut reader) {
        Ok(Some(WireResponse::Ok(success))) if matches!(*success, WireSuccess::Unit) => {
            HandoverPeerStatus::Original
        }
        Ok(Some(WireResponse::Err { .. })) => HandoverPeerStatus::Replacement,
        Ok(Some(WireResponse::Ok(_))) | Ok(None) | Err(_) => HandoverPeerStatus::Indeterminate,
    }
}

#[cfg(windows)]
pub(crate) fn handover_v2_request_line() -> Result<String> {
    let mut line = serde_json::to_string(&WireRequest::HandoverV2)?;
    line.push('\n');
    Ok(line)
}

#[cfg(windows)]
pub(crate) enum DecodedHandoverResponse {
    Ok(Box<crate::handover::HandoverState>),
    Busy,
    Err(String),
}

#[cfg(windows)]
pub(crate) fn decode_handover_response(bytes: &[u8]) -> DecodedHandoverResponse {
    match serde_json::from_slice::<WireResponse>(bytes) {
        Ok(WireResponse::Ok(success)) => match *success {
            WireSuccess::HandoverState(state) => DecodedHandoverResponse::Ok(Box::new(state)),
            other => {
                DecodedHandoverResponse::Err(format!("unexpected handover response: {other:?}"))
            }
        },
        Ok(WireResponse::Err { message }) => {
            if message == crate::handover::HANDOVER_BUSY_MESSAGE {
                DecodedHandoverResponse::Busy
            } else {
                DecodedHandoverResponse::Err(message)
            }
        }
        Err(err) => DecodedHandoverResponse::Err(format!("invalid handover response JSON: {err}")),
    }
}

#[cfg(unix)]
fn classify_process_identity(
    expected: Option<PeerProcessIdentity>,
    observed: Option<PeerProcessIdentity>,
) -> HandoverPeerStatus {
    match (expected, observed) {
        (Some(expected), Some(observed)) if expected == observed => HandoverPeerStatus::Original,
        (Some(_), Some(_)) => HandoverPeerStatus::Replacement,
        _ => HandoverPeerStatus::Indeterminate,
    }
}

/// Probe whether a live Windows daemon is listening on `pipe_path`.
#[cfg(windows)]
pub fn probe_windows_daemon(pipe_path: &Path) -> Option<bool> {
    match transport::connect(pipe_path) {
        Ok(mut stream) => {
            let _ = transport::set_read_timeout(&mut stream, Some(Duration::from_secs(2)));
            if write_json_line(&mut stream, &WireRequest::DaemonIdentity).is_err()
                || stream.flush().is_err()
            {
                return None;
            }
            let mut reader = BufReader::new(stream);
            match read_json_line::<WireResponse>(&mut reader) {
                Ok(Some(WireResponse::Ok(_))) => Some(true),
                _ => None,
            }
        }
        Err(err) if err.kind() == ErrorKind::NotFound => Some(false),
        Err(err) if matches!(err.raw_os_error(), Some(2 | 3)) => Some(false),
        Err(err) if err.raw_os_error() == Some(231) => Some(true),
        Err(_) => None,
    }
}

/// Ask the daemon reached by `socket_path` whether it is still the process that
/// supplied a handover. The request and response use one connection, so
/// another daemon rebinding the path cannot pass a check meant for its predecessor.
#[cfg(unix)]
pub(crate) fn probe_handover_peer(
    socket_path: &Path,
    owner_token: [u8; 16],
    owner_process_identity: Option<PeerProcessIdentity>,
) -> HandoverPeerStatus {
    let Ok(stream) = UnixStream::connect(socket_path) else {
        return HandoverPeerStatus::Unreachable;
    };
    let observed_process_identity = peer_process_identity(&stream);
    if stream
        .set_read_timeout(Some(crate::handover::HANDOVER_TEARDOWN_TIMEOUT))
        .is_err()
        || stream
            .set_write_timeout(Some(crate::handover::HANDOVER_TEARDOWN_TIMEOUT))
            .is_err()
    {
        return classify_process_identity(owner_process_identity, observed_process_identity);
    }
    {
        let mut writer = BufWriter::new(&stream);
        if write_json_line(&mut writer, &WireRequest::HandoverProbe { owner_token }).is_err()
            || writer.flush().is_err()
        {
            return classify_process_identity(owner_process_identity, observed_process_identity);
        }
    }
    let mut reader = BufReader::new(stream);
    match read_json_line::<WireResponse>(&mut reader) {
        Ok(Some(WireResponse::Ok(success))) if matches!(*success, WireSuccess::Unit) => {
            HandoverPeerStatus::Original
        }
        Ok(Some(WireResponse::Err { .. })) => HandoverPeerStatus::Replacement,
        Ok(Some(WireResponse::Ok(_))) | Ok(None) | Err(_) => {
            classify_process_identity(owner_process_identity, observed_process_identity)
        }
    }
}

#[cfg(unix)]
pub(crate) fn handover_peer_is_reachable(socket_path: &Path) -> bool {
    UnixStream::connect(socket_path).is_ok()
}

#[cfg(unix)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PeerProcessIdentity([u8; 56]);

#[cfg(unix)]
pub(crate) fn peer_process_identity_is_alive(identity: PeerProcessIdentity) -> Option<bool> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        if identity.0[0] != 1 {
            return None;
        }
        let pid = u32::from_ne_bytes(identity.0[8..12].try_into().ok()?);
        if linux_process_is_zombie(pid as libc::pid_t) == Some(true) {
            return Some(false);
        }
        match linux_peer_process_identity(pid as libc::pid_t) {
            Some(current) => Some(current == identity),
            None if !Path::new(&format!("/proc/{pid}")).exists() => Some(false),
            None => None,
        }
    }

    #[cfg(target_os = "macos")]
    {
        if identity.0[0] != 2 {
            return None;
        }
        let pid = u32::from_ne_bytes(identity.0[28..32].try_into().ok()?);
        let Some((started_at, zombie)) = mac_process_birth_and_zombie(pid) else {
            // proc_pidinfo returns no structure for a process that no longer
            // exists. Confirm that case without reducing a live process to its
            // reusable PID.
            // SAFETY: signal 0 performs only an existence/permission check.
            let result = unsafe { libc::kill(pid as libc::pid_t, 0) };
            return match (result, std::io::Error::last_os_error().raw_os_error()) {
                (-1, Some(libc::ESRCH)) => Some(false),
                _ => None,
            };
        };
        if zombie {
            return Some(false);
        }
        let expected = [
            u64::from_ne_bytes(identity.0[40..48].try_into().ok()?),
            u64::from_ne_bytes(identity.0[48..56].try_into().ok()?),
        ];
        Some(started_at == expected)
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    {
        let _ = identity;
        None
    }
}

#[cfg(unix)]
pub(crate) fn terminate_handover_peer(identity: PeerProcessIdentity) -> std::io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        if identity.0[0] != 1 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid Linux handover peer identity",
            ));
        }
        let pid = u32::from_ne_bytes(
            identity.0[8..12]
                .try_into()
                .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidInput, e))?,
        );
        // SAFETY: pidfd_open returns a new descriptor or -1. The identity check
        // after the open rejects a process that reused this PID in between.
        let pidfd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) };
        if pidfd < 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ESRCH) {
                return Ok(());
            }
            return Err(error);
        }
        let pidfd = pidfd as libc::c_int;
        if linux_peer_process_identity(pid as libc::pid_t) != Some(identity) {
            // SAFETY: pidfd_open returned this descriptor to this call.
            unsafe { libc::close(pidfd) };
            return Ok(());
        }
        // SAFETY: pidfd_send_signal targets the process object referenced by the
        // open handle, so PID reuse after the identity check is irrelevant.
        let result = unsafe {
            libc::syscall(
                libc::SYS_pidfd_send_signal,
                pidfd,
                libc::SIGKILL,
                std::ptr::null::<libc::siginfo_t>(),
                0,
            )
        };
        let signal_error = (result < 0).then(std::io::Error::last_os_error);
        // SAFETY: this call owns the pidfd.
        unsafe { libc::close(pidfd) };
        if let Some(error) = signal_error
            && error.raw_os_error() != Some(libc::ESRCH)
        {
            return Err(error);
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    {
        if identity.0[0] != 2 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "invalid macOS handover peer identity",
            ));
        }
        #[repr(C)]
        struct AuditToken {
            val: [libc::c_uint; 8],
        }
        unsafe extern "C" {
            fn proc_signal_with_audittoken(
                token: *mut AuditToken,
                signal: libc::c_int,
            ) -> libc::c_int;
        }
        let mut token = AuditToken { val: [0; 8] };
        // SAFETY: both source and destination are exactly 32 bytes and do not overlap.
        unsafe {
            std::ptr::copy_nonoverlapping(
                identity.0[8..40].as_ptr(),
                token.val.as_mut_ptr().cast(),
                32,
            );
        }
        // SAFETY: the token came from LOCAL_PEERTOKEN on the authenticated
        // handover connection and identifies one process incarnation.
        if unsafe { proc_signal_with_audittoken(&mut token, libc::SIGKILL) } != 0 {
            let error = std::io::Error::last_os_error();
            if error.raw_os_error() != Some(libc::ESRCH) {
                return Err(error);
            }
        }
        Ok(())
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    {
        let _ = identity;
        Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "safe committed-peer termination is unavailable on this platform",
        ))
    }
}

#[cfg(all(test, unix))]
pub(crate) fn definitely_dead_peer_process_identity_for_test() -> PeerProcessIdentity {
    let mut identity = PeerProcessIdentity([0; 56]);
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        identity.0[0] = 1;
        identity.0[8..12].copy_from_slice(&(i32::MAX as u32).to_ne_bytes());
    }
    #[cfg(target_os = "macos")]
    {
        identity.0[0] = 2;
        identity.0[28..32].copy_from_slice(&(i32::MAX as u32).to_ne_bytes());
    }
    identity
}

/// Query the kernel-authenticated effective UID of a connected peer on a Unix domain socket.
///
/// On macOS and BSD systems, `libc::getpeereid` returns the effective UID and GID.
/// On Linux and Android, `SO_PEERCRED` returns `libc::ucred` containing the UID.
#[cfg(unix)]
pub(crate) fn peer_euid(stream: &UnixStream) -> Result<u32> {
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    {
        let mut euid: libc::uid_t = 0;
        let mut egid: libc::gid_t = 0;
        // SAFETY: `stream` holds a valid connected Unix socket descriptor.
        let ret = unsafe { libc::getpeereid(stream.as_raw_fd(), &mut euid, &mut egid) };
        if ret != 0 {
            return Err(std::io::Error::last_os_error())
                .context("reading peer credentials via getpeereid");
        }
        Ok(euid)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut credentials = std::mem::MaybeUninit::<libc::ucred>::zeroed();
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `stream` holds a valid connected Unix socket descriptor and `credentials` is adequately sized.
        let result = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                credentials.as_mut_ptr().cast(),
                &mut len,
            )
        };
        if result != 0 || len != std::mem::size_of::<libc::ucred>() as libc::socklen_t {
            return Err(std::io::Error::last_os_error())
                .context("reading peer credentials via SO_PEERCRED");
        }
        let ucred = unsafe { credentials.assume_init() };
        Ok(ucred.uid)
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "linux",
        target_os = "android"
    )))]
    {
        let _ = stream;
        bail!("secure peer UID verification is not supported on this platform");
    }
}

#[cfg(unix)]
pub(crate) fn verify_peer_uid(stream: &UnixStream, daemon_uid: u32) -> Result<()> {
    let peer_uid = peer_euid(stream)?;
    if peer_uid != daemon_uid {
        tracing::warn!(
            peer_uid,
            daemon_uid,
            "Rejected IPC connection from unauthorized user"
        );
        bail!("unauthorized peer UID {peer_uid}: must match daemon UID {daemon_uid}");
    }
    Ok(())
}

/// Return a non-reusable process identity authenticated by a Unix-domain socket.
/// macOS provides an audit token containing its PID version; Linux combines the
/// kernel-authenticated PID with `/proc`'s process start time.
#[cfg(unix)]
pub(crate) fn peer_process_identity(stream: &UnixStream) -> Option<PeerProcessIdentity> {
    #[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
    use std::os::fd::AsRawFd;

    #[cfg(target_os = "macos")]
    {
        let mut identity = PeerProcessIdentity([0; 56]);
        identity.0[0] = 2;
        let mut len = 32 as libc::socklen_t;
        // SAFETY: the socket fd is valid and the output buffer has the supplied size.
        let result = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_LOCAL,
                libc::LOCAL_PEERTOKEN,
                identity.0[8..40].as_mut_ptr().cast(),
                &mut len,
            )
        };
        if result != 0 || len != 32 {
            return None;
        }
        let pid = u32::from_ne_bytes(identity.0[28..32].try_into().ok()?);
        let (started_at, zombie) = mac_process_birth_and_zombie(pid)?;
        if zombie {
            return None;
        }
        identity.0[40..48].copy_from_slice(&started_at[0].to_ne_bytes());
        identity.0[48..56].copy_from_slice(&started_at[1].to_ne_bytes());
        Some(identity)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        let mut credentials = std::mem::MaybeUninit::<libc::ucred>::zeroed();
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: the socket fd is valid and the output buffer has the supplied size.
        let result = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                credentials.as_mut_ptr().cast(),
                &mut len,
            )
        };
        if result == 0 && len == std::mem::size_of::<libc::ucred>() as libc::socklen_t {
            // SAFETY: a zero result initializes the credentials buffer.
            let pid = unsafe { credentials.assume_init().pid };
            if pid > 0 {
                return linux_peer_process_identity(pid);
            }
        }
        None
    }

    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
    {
        let _ = stream;
        None
    }
}

#[cfg(unix)]
pub(crate) fn probe_handover_peer_process_identity(
    socket_path: &Path,
    owner_process_identity: PeerProcessIdentity,
) -> HandoverPeerStatus {
    let Ok(stream) = UnixStream::connect(socket_path) else {
        return HandoverPeerStatus::Unreachable;
    };
    match peer_process_identity(&stream) {
        Some(identity) if identity == owner_process_identity => HandoverPeerStatus::Original,
        Some(_) => HandoverPeerStatus::Replacement,
        None => HandoverPeerStatus::Indeterminate,
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn linux_peer_process_identity(pid: libc::pid_t) -> Option<PeerProcessIdentity> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, fields) = stat.rsplit_once(") ")?;
    let start_time = fields.split_whitespace().nth(19)?.parse::<u64>().ok()?;
    let mut identity = PeerProcessIdentity([0; 56]);
    identity.0[0] = 1;
    identity.0[8..12].copy_from_slice(&(pid as u32).to_ne_bytes());
    identity.0[16..24].copy_from_slice(&start_time.to_ne_bytes());
    Some(identity)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn linux_process_is_zombie(pid: libc::pid_t) -> Option<bool> {
    let stat = fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    let (_, fields) = stat.rsplit_once(") ")?;
    Some(fields.split_whitespace().next()? == "Z")
}

#[cfg(target_os = "macos")]
fn mac_process_birth_and_zombie(pid: u32) -> Option<([u64; 2], bool)> {
    let mut info = std::mem::MaybeUninit::<libc::proc_bsdinfo>::zeroed();
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    // SAFETY: `info` points to `size` bytes of writable storage.
    let result = unsafe {
        libc::proc_pidinfo(
            pid as libc::c_int,
            libc::PROC_PIDTBSDINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        )
    };
    if result != size {
        return None;
    }
    // SAFETY: proc_pidinfo returned the full structure size.
    let info = unsafe { info.assume_init() };
    Some((
        [info.pbi_start_tvsec, info.pbi_start_tvusec],
        info.pbi_status == libc::SZOMB,
    ))
}

#[cfg(unix)]
fn handle_connection(
    manager: Arc<SessionManager>,
    web_cache: Arc<crate::http::WebAssetCache>,
    stream: UnixStream,
) -> Result<()> {
    verify_peer_uid(&stream, unsafe { libc::geteuid() as u32 })?;

    let mut reader = BufReader::new(stream.try_clone().context("cloning Unix socket stream")?);
    // A client that connects then closes without sending a request line (e.g. a
    // liveness probe, or the Windows "already in use" preflight) yields EOF here;
    // that's a normal disconnect, not an error worth logging.
    let Some(request) = read_json_line::<WireRequest>(&mut reader)? else {
        return Ok(());
    };
    // Handover needs the raw stream for SCM_RIGHTS FD passing, so it branches
    // before the shared dispatch (which only deals with the JSON wire protocol).
    if matches!(request, WireRequest::Handover | WireRequest::HandoverV2) {
        let metadata_first = matches!(request, WireRequest::HandoverV2);
        return handle_handover_server(&manager, reader.into_inner(), metadata_first);
    }

    let mut writer = BufWriter::new(stream);
    dispatch_request(&manager, &web_cache, request, &mut writer)
}

// Windows async named-pipe connection handler. Uses Tokio overlapped I/O so
// every handover phase enforces real deadlines and remote SMB clients are
// rejected at pipe creation time.
#[cfg(windows)]
async fn handle_connection_windows(
    manager: Arc<SessionManager>,
    web_cache: Arc<crate::http::WebAssetCache>,
    pipe: tokio::net::windows::named_pipe::NamedPipeServer,
) -> Result<()> {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader as AsyncBufReader};

    let mut reader = AsyncBufReader::new(pipe);
    let mut line = String::new();
    let n = match tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line)).await {
        Ok(Ok(n)) => n,
        Ok(Err(err)) => return Err(err.into()),
        Err(_) => return Ok(()),
    };
    if n == 0 || line.trim().is_empty() {
        return Ok(());
    }
    let request: WireRequest = serde_json::from_str(&line).context("parsing IPC request JSON")?;
    let mut pipe = reader.into_inner();

    if matches!(request, WireRequest::HandoverV2) {
        return handle_handover_server_windows(&manager, pipe).await;
    }
    if matches!(request, WireRequest::Handover) {
        let resp = WireResponse::Err {
            message: "Windows requires HandoverV2".to_string(),
        };
        let mut out = serde_json::to_vec(&resp)?;
        out.push(b'\n');
        let _ = pipe.write_all(&out).await;
        let _ = pipe.flush().await;
        return Ok(());
    }

    if let WireRequest::SubscribeSessionEvents {
        session_id,
        after_event_seq,
    } = request
    {
        return handle_subscription_windows(&manager, session_id, after_event_seq, pipe).await;
    }

    if matches!(request, WireRequest::Shutdown) {
        let shutdown_mgr = Arc::clone(&manager);
        let _ = tokio::task::spawn_blocking(move || {
            shutdown_mgr.terminate_all_live_sessions();
        })
        .await;
        let mut out = serde_json::to_vec(&WireResponse::Ok(Box::new(WireSuccess::Unit)))?;
        out.push(b'\n');
        let _ = pipe.write_all(&out).await;
        let _ = pipe.flush().await;
        tracing::info!("Received IPC Shutdown request; exiting cleanly.");
        std::process::exit(0);
    }

    let response = tokio::task::spawn_blocking(move || {
        WireResponse::from_result(handle_request(&manager, &web_cache, request))
    })
    .await
    .map_err(|e| anyhow!("IPC request worker panicked: {e}"))?;
    let mut out = serde_json::to_vec(&response)?;
    out.push(b'\n');
    pipe.write_all(&out).await.context("writing IPC response")?;
    pipe.flush().await.context("flushing IPC response")?;
    Ok(())
}

#[cfg(windows)]
async fn handle_subscription_windows(
    manager: &SessionManager,
    session_id: SessionId,
    after_event_seq: Option<u64>,
    mut pipe: tokio::net::windows::named_pipe::NamedPipeServer,
) -> Result<()> {
    use tokio::io::AsyncWriteExt;

    match manager.subscribe_session_events_from(SubscribeSessionEventsRequest {
        session_id,
        after_event_seq,
    }) {
        Ok(events) => {
            let mut out = serde_json::to_vec(&WireResponse::Ok(Box::new(WireSuccess::Subscribed)))?;
            out.push(b'\n');
            pipe.write_all(&out).await?;
            pipe.flush().await?;

            let (tx, mut rx) = tokio::sync::mpsc::channel::<Option<SessionEventEnvelope>>(64);
            let _bridge = thread::Builder::new()
                .name("triage-ipc-sub-bridge".into())
                .spawn(move || {
                    loop {
                        match events.recv_timeout(SUBSCRIPTION_HEARTBEAT_INTERVAL) {
                            Ok(event) => {
                                if tx.blocking_send(Some(event)).is_err() {
                                    break;
                                }
                            }
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                if tx.blocking_send(None).is_err() {
                                    break;
                                }
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        }
                    }
                });

            while let Some(item) = rx.recv().await {
                let response = match item {
                    Some(event) => WireResponse::Ok(Box::new(WireSuccess::SessionEvent(event))),
                    None => WireResponse::Ok(Box::new(WireSuccess::Heartbeat)),
                };
                let mut out = serde_json::to_vec(&response)?;
                out.push(b'\n');
                pipe.write_all(&out).await?;
                pipe.flush().await?;
            }
            Ok(())
        }
        Err(error) => {
            let mut out = serde_json::to_vec(&WireResponse::Err {
                message: error.to_string(),
            })?;
            out.push(b'\n');
            let _ = pipe.write_all(&out).await;
            let _ = pipe.flush().await;
            Ok(())
        }
    }
}

#[cfg(windows)]
async fn handle_handover_server_windows(
    manager: &Arc<SessionManager>,
    mut pipe: tokio::net::windows::named_pipe::NamedPipeServer,
) -> Result<()> {
    use crate::handover::{
        HANDOVER_ADOPT_BYTE, HANDOVER_ADOPTION_TIMEOUT, HANDOVER_BUSY_MESSAGE,
        HANDOVER_COMMIT_BYTE, HANDOVER_DONE_BYTE, get_active_tcp_listener_socket,
        write_data_frame_async,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let Some(_in_flight) = manager.begin_handover() else {
        let resp = WireResponse::Err {
            message: HANDOVER_BUSY_MESSAGE.to_string(),
        };
        if let Ok(bytes) = serde_json::to_vec(&resp) {
            let _ = write_data_frame_async(&mut pipe, &bytes).await;
        }
        tracing::info!("Refused concurrent Windows handover; a swap is already in flight.");
        return Ok(());
    };

    tracing::info!("Received Windows HandoverV2 request. Serializing live sessions...");

    let target_pid = crate::windows_security::named_pipe_client_pid(&pipe).ok();

    let mut state = {
        let mgr = Arc::clone(manager);
        tokio::task::spawn_blocking(move || mgr.serialize_active_sessions_windows())
            .await
            .map_err(|e| anyhow!("serialize_active_sessions_windows panicked: {e}"))??
    };

    let transferred_session_ids: Vec<SessionId> =
        state.sessions.iter().map(|s| s.id.clone()).collect();

    state.sends_teardown_commit = true;
    state.handover_owner_token = Some(daemon_instance_token());
    state.handover_lineage_token = Some(daemon_lineage_token());

    if let (Some(raw_socket), Some(pid)) = (get_active_tcp_listener_socket(), target_pid) {
        match crate::windows_security::duplicate_tcp_listener(raw_socket, pid) {
            Ok(proto_bytes) => {
                state.windows_tcp_protocol_info = Some(proto_bytes);
                state.has_tcp_listener = true;
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    "WSADuplicateSocketW unavailable; successor will fall back to bind retry"
                );
                state.has_tcp_listener = false;
            }
        }
    } else {
        state.has_tcp_listener = false;
    }

    manager.refresh_parked_input(&mut state);

    let response = WireResponse::Ok(Box::new(WireSuccess::HandoverState(state)));
    let response_bytes =
        serde_json::to_vec(&response).context("serializing Windows handover response")?;

    if let Err(error) = write_data_frame_async(&mut pipe, &response_bytes).await {
        let mgr = Arc::clone(manager);
        let _ = tokio::task::spawn_blocking(move || mgr.revoke_aborted_handover()).await;
        return Err(error).context("sending Windows handover Phase-1 frame");
    }

    tracing::info!("Windows handover Phase 1 sent. Waiting for adoption byte (0x01)...");

    let mut sync_byte = [0u8; 1];
    let adopted = matches!(
        tokio::time::timeout(HANDOVER_ADOPTION_TIMEOUT, pipe.read_exact(&mut sync_byte)).await,
        Ok(Ok(_)) if sync_byte[0] == HANDOVER_ADOPT_BYTE
    );

    if !adopted {
        tracing::warn!(
            "Windows handover aborted before commit; revoking shim tokens and keeping sessions"
        );
        let mgr = Arc::clone(manager);
        let _ = tokio::task::spawn_blocking(move || mgr.revoke_aborted_handover()).await;
        return Ok(());
    }

    tracing::info!("Received adoption sync byte (0x01). Initiating Windows Phase 3 commit...");

    manager.freeze_chat_for_handover();
    if let Err(error) = async {
        pipe.write_all(&[HANDOVER_COMMIT_BYTE]).await?;
        pipe.flush().await
    }
    .await
    {
        manager.unfreeze_chat_handover();
        tracing::warn!(%error, "failed writing Windows commit byte (0x03); aborting and revoking");
        let mgr = Arc::clone(manager);
        let _ = tokio::task::spawn_blocking(move || mgr.revoke_aborted_handover()).await;
        return Ok(());
    }

    for (session_id, unlogged_bytes) in manager.take_unrecovered_losses(&transferred_session_ids) {
        tracing::warn!(
            session_id = %session_id,
            unlogged_bytes,
            "session handed over before log writes recovered"
        );
    }

    let deltas = {
        let mgr = Arc::clone(manager);
        tokio::task::spawn_blocking(move || {
            mgr.commit_detach_windows_sessions(&transferred_session_ids)
        })
        .await
        .map_err(|e| anyhow!("commit_detach_windows_sessions panicked: {e}"))?
    };

    if let Ok(delta_bytes) = serde_json::to_vec(&deltas) {
        let _ = write_data_frame_async(&mut pipe, &delta_bytes).await;
    }
    let _ = pipe.write_all(&[HANDOVER_DONE_BYTE]).await;
    let _ = pipe.flush().await;
    drop(pipe);

    tracing::info!("Windows process handover completed successfully. Exiting daemon.");
    std::process::exit(0);
}

/// Service a single non-handover request: stream a subscription, or run the
/// request and write its one-shot response. Shared by both platform handlers.
#[cfg(unix)]
fn dispatch_request(
    manager: &SessionManager,
    web_cache: &crate::http::WebAssetCache,
    request: WireRequest,
    writer: &mut impl Write,
) -> Result<()> {
    if let WireRequest::SubscribeSessionEvents {
        session_id,
        after_event_seq,
    } = request
    {
        return handle_subscription(manager, session_id, after_event_seq, writer);
    }

    let response = WireResponse::from_result(handle_request(manager, web_cache, request));
    write_json_line(writer, &response).context("writing response")?;
    writer.flush().context("flushing response")?;
    Ok(())
}

/// Descriptors duplicated for an SCM_RIGHTS send, closed on drop.
///
/// `sendmsg` installs independent descriptors in the receiver, so this process
/// must always close its own copies. Doing that through `Drop` rather than a
/// trailing loop covers the fallible steps in between — duplicating the TCP
/// listener, serializing the response — which would otherwise return with the
/// masters still open. That matters now that an aborted handover leaves this
/// daemon running and able to serve a later attempt: leaks accumulate across
/// retries instead of being reclaimed by process exit.
#[cfg(unix)]
struct StagedFds(Vec<std::os::unix::io::RawFd>);

#[cfg(unix)]
impl Drop for StagedFds {
    fn drop(&mut self) {
        for fd in self.0.drain(..) {
            // Safety: each fd is a `dup` this function owns; the receiver's copies
            // are separate descriptors installed by the kernel.
            unsafe { libc::close(fd) };
        }
    }
}

/// Serve this daemon's side of a process handover: ship session state and the
/// PTY master descriptors to the successor, wait for its adoption byte, then
/// commit to teardown and exit.
///
/// Only one handover runs at a time — the slot is claimed through
/// `SessionManager::begin_handover`, whose guard also blocks `start_session` for
/// the duration. A concurrent request is refused with
/// [`crate::handover::HANDOVER_BUSY_MESSAGE`] rather than served; see the body
/// for why serving two at once would split every session's output.
///
/// Every connection is dispatched on its own thread (`spawn_client_handler`), so
/// parking this one until the successor answers costs nothing else.
///
/// This function does not return on success: it ends in `process::exit(0)` once
/// the sessions are detached.
#[cfg(unix)]
fn handle_handover_server(
    manager: &SessionManager,
    stream: UnixStream,
    metadata_first: bool,
) -> Result<()> {
    use crate::handover::{
        HANDOVER_BUSY_MESSAGE, HANDOVER_COMMIT_BYTE, HANDOVER_DONE_BYTE, HANDOVER_FDS_READY_BYTE,
        MAX_FDS_PER_SEND, configure_unix_stream, get_active_tcp_listener_fd, send_data_frame,
        send_fd_chunks, send_fds, send_handover_fds,
    };
    use std::io::{Read, Write};

    configure_unix_stream(&stream);

    // Claim before serializing anything. The guard lives on the manager so it
    // also gates session creation: while a handover is in flight, start_session
    // is refused, because a session created after this snapshot would not be in
    // the transferred fds and would be lost when this daemon detaches.
    //
    // Serving two handovers at once would dup and ship the *same* PTY masters to
    // two successors; whichever committed first would drive this daemon through
    // teardown and exit, leaving both holding live masters and splitting each
    // session's (destructive) output between them. Refusing instead is reachable
    // in normal operation — smart-start means any `triaged` launch attempts a
    // handover, including the `launchctl kickstart -k` an operator runs when a
    // swap looks stuck.
    //
    // On refusal, answer with the busy sentinel so the caller retries rather than
    // falling back to a fresh start that would fail to bind the port this daemon
    // still holds. The response is best-effort: a caller that has already gone
    // away just gets a dropped connection, exactly as before.
    let Some(_in_flight) = manager.begin_handover() else {
        let response = WireResponse::Err {
            message: HANDOVER_BUSY_MESSAGE.to_string(),
        };
        if let Ok(bytes) = serde_json::to_vec(&response) {
            let _ = if metadata_first {
                send_data_frame(&stream, &bytes)
            } else {
                send_fds(&stream, &[], &bytes)
            };
        }
        tracing::info!("Refused a concurrent handover; a swap is already in flight.");
        return Ok(());
    };

    tracing::info!("Received handover request. Beginning process serialization...");

    // Serialization dups one PTY master per session plus the TCP listener, so a
    // daemon supervising many sessions needs far more descriptors than the soft
    // limit launchd hands it (256). Raising it here rather than only at startup
    // is what makes an *already running* daemon able to hand over: a process
    // started before this fix would otherwise fail every dup with EMFILE, abort
    // the handover, and leave the successor unable to bind; so the fix could
    // never reach production through a handover.
    crate::handover::raise_fd_limit();

    let SerializedHandover {
        mut state,
        fds: pty_fds,
    } = manager
        .serialize_active_sessions()
        .context("serializing active sessions for handover")?;

    // The sessions actually being transferred, captured before `state`
    // moves into the wire response: after the commit, the loss take may
    // only report on these. A session skipped at extraction keeps its
    // unlogged count for its own backstop report instead of being reported
    // here as handed over.
    let transferred_session_ids: Vec<SessionId> = state
        .sessions
        .iter()
        .map(|session| session.id.clone())
        .collect();

    // Tell the successor this daemon sends the 0x03 commit byte before detaching,
    // so it can read a pre-commit EOF as "aborted, sessions kept" and refuse
    // rather than adopt into a split-brain. An older successor ignores the field.
    state.sends_teardown_commit = true;
    state.handover_owner_token = Some(daemon_instance_token());
    state.handover_lineage_token = Some(daemon_lineage_token());

    // Take ownership of the PTY dups immediately. Everything between here and the
    // send can fail (the TCP dup, serializing the response), and an aborted
    // handover no longer ends the process — this daemon keeps its sessions and
    // stays available to serve a later attempt — so a descriptor leaked on those
    // paths accumulates across retries instead of vanishing with the process.
    let mut fds_to_send = StagedFds(pty_fds);

    let tcp_fd = get_active_tcp_listener_fd();
    if tcp_fd >= 0 {
        // Close-on-exec, so a process exec'd during this window cannot inherit the
        // listener and keep :7777 bound after this daemon exits. See
        // `crate::handover::dup_cloexec`.
        let dup_tcp = crate::handover::dup_cloexec(tcp_fd)
            .context("duplicating the TCP listener socket for handover")?;
        // Front of the queue: the successor's `take_inherited_tcp_listener` claims
        // index 0, and the PTY masters must line up with the session list after it.
        fds_to_send.0.insert(0, dup_tcp);
        state.has_tcp_listener = true;
    } else {
        state.has_tcp_listener = false;
    }

    // Last chance for parked input: denials parked during the extract
    // window, after a session's own serialized entry already read the
    // parked map, are merged in now, immediately before the state goes
    // on the wire.
    manager.refresh_parked_input(&mut state);

    let response = WireResponse::Ok(Box::new(WireSuccess::HandoverState(state)));
    let response_bytes =
        serde_json::to_vec(&response).context("serializing handover response JSON")?;

    let sent_fd_count = fds_to_send.0.len();
    let send_res = if metadata_first {
        send_data_frame(&stream, &response_bytes)
            .and_then(|()| send_fd_chunks(&stream, &fds_to_send.0))
    } else {
        send_handover_fds(&stream, &fds_to_send.0, &response_bytes)
    };

    // Close our copies now that the kernel has installed the receiver's: keeping
    // them open across the Phase 2/3 wait would hold every master for the whole
    // adoption window.
    drop(fds_to_send);

    send_res.context("sending handover state and FDs via SCM_RIGHTS")?;

    tracing::info!("Handover transfer completed. Waiting for client adoption sync (Phase 2)...");

    stream
        .set_read_timeout(Some(crate::handover::HANDOVER_ADOPTION_TIMEOUT))
        .context("setting handover adoption timeout")?;
    let mut sync_byte = [0u8; 1];
    let mut sync_reader = &stream;
    if let Err(err) = sync_reader.read_exact(&mut sync_byte) {
        bail!("Failed to receive sync byte from client: {err}");
    }
    if sync_byte[0] == HANDOVER_FDS_READY_BYTE {
        sync_reader
            .read_exact(&mut sync_byte)
            .context("receiving adoption byte after descriptor readiness")?;
    } else if metadata_first || sent_fd_count > MAX_FDS_PER_SEND {
        bail!(
            "successor used the legacy one-message handover protocol for {sent_fd_count} \
             descriptors; keeping sessions because it cannot have received the complete set"
        );
    }
    if sync_byte[0] != crate::handover::HANDOVER_ADOPT_BYTE {
        bail!(
            "Invalid sync byte received from client: {:02x}",
            sync_byte[0]
        );
    }

    tracing::info!("Received adoption sync byte (0x01). Initiating Phase 3 (teardown)...");

    let mut out_stream = stream;

    // Announce the commit BEFORE detaching, and make the detach conditional on
    // that byte landing. This is the atomicity invariant the successor relies on:
    // it refuses to adopt on a pre-commit EOF, so we must detach *only if* the
    // 0x03 reached it. If the write fails we keep our sessions and bail — the
    // successor then refuses, and neither side drops them. (Bailing here runs the
    // guard's Drop, so this daemon can serve a later handover.)
    // Drain any in-flight two-step `ChatHub` persistence and prevent new writes
    // before committing handover teardown so `std::process::exit(0)` below cannot
    // interrupt an `append_channel_record` + `save_metadata` pair.
    manager.freeze_chat_for_handover();
    if let Err(error) = out_stream
        .write_all(&[HANDOVER_COMMIT_BYTE])
        .and_then(|()| out_stream.flush())
    {
        manager.unfreeze_chat_handover();
        bail!(
            "failed to send teardown-commit byte (0x03); keeping sessions rather than \
             detaching, since the successor refuses to adopt without it: {error}"
        );
    }

    // The commit byte landed, so the transfer will complete: report any
    // sessions whose history is degraded by failed log writes now, while
    // this process is guaranteed alive to emit it. Take the counts at this
    // point — not copied at extraction — so the actor-side exit report
    // stays a backstop and the same episode is never reported twice;
    // equally, an aborted handover takes (and reports) nothing.
    for (session_id, unlogged_bytes) in manager.take_unrecovered_losses(&transferred_session_ids) {
        tracing::warn!(
            session_id = %session_id,
            unlogged_bytes,
            "session handed over before log writes recovered; the counted bytes were never persisted"
        );
    }

    // Detach — do NOT kill. The successor daemon has already adopted these
    // sessions via the transferred master fds; sending each actor a shutdown
    // (which calls child.kill()) is what made handovers tear down every session.
    // We process::exit(0) below, which reaps whatever the detach left running;
    // see SessionManager::detach_all_live_sessions for what that is.
    manager.detach_all_live_sessions();

    // Past the detach there is no way back: the sessions are gone from this
    // process and the successor owns their masters. So 0x02 is a courtesy —
    // failing to deliver it must not abort the exit. Returning Err here would
    // leave a drained, session-less daemon still holding the socket and TCP
    // listener, which would then happily serve a later handover and ship an
    // empty session set, making the loss look like a clean swap.
    if let Err(error) = out_stream
        .write_all(&[HANDOVER_DONE_BYTE])
        .and_then(|()| out_stream.flush())
    {
        tracing::warn!(
            %error,
            "failed to send teardown sync byte (0x02); exiting anyway since sessions are already detached"
        );
    }

    tracing::info!("Process handover handshake completed successfully. Exiting daemon.");

    // Clean up only if the socket at this path is still the one we bound. The
    // commit byte released the successor before this point, so it may already have
    // rebound the path; unlinking blindly would delete *its* live socket, leaving
    // it serving somewhere no client can reach (`probe_daemon_socket` would report
    // Absent and the next launch would fight it for the TCP port). Skipping the
    // unlink entirely is not the answer either — a file left behind on every swap
    // widens the window where two concurrent starters both remove it and both
    // bind. Identity-checked removal avoids both.
    unlink_own_default_socket();

    std::process::exit(0);
}

#[cfg(unix)]
fn handle_subscription(
    manager: &SessionManager,
    session_id: SessionId,
    after_event_seq: Option<u64>,
    writer: &mut impl Write,
) -> Result<()> {
    match manager.subscribe_session_events_from(SubscribeSessionEventsRequest {
        session_id,
        after_event_seq,
    }) {
        Ok(events) => {
            write_json_line(writer, &WireResponse::Ok(Box::new(WireSuccess::Subscribed)))
                .context("writing subscribe response")?;
            writer.flush().context("flushing subscribe response")?;

            loop {
                match events.recv_timeout(SUBSCRIPTION_HEARTBEAT_INTERVAL) {
                    Ok(event) => {
                        write_json_line(
                            writer,
                            &WireResponse::Ok(Box::new(WireSuccess::SessionEvent(event))),
                        )
                        .context("writing session event")?;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => {
                        write_json_line(
                            writer,
                            &WireResponse::Ok(Box::new(WireSuccess::Heartbeat)),
                        )
                        .context("writing subscription heartbeat")?;
                    }
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
                writer.flush().context("flushing subscription response")?;
            }
            Ok(())
        }
        Err(error) => {
            write_json_line(
                writer,
                &WireResponse::Err {
                    message: error.to_string(),
                },
            )
            .context("writing subscribe error")?;
            writer.flush().context("flushing subscribe error")?;
            Ok(())
        }
    }
}

pub fn handle_remote_rpc_json(manager: &SessionManager, body: &[u8]) -> Result<Vec<u8>> {
    let request: WireRequest = serde_json::from_slice(body).context("decoding RPC request")?;
    let result = match request {
        WireRequest::SubscribeSessionEvents { .. }
        | WireRequest::Handover
        | WireRequest::HandoverV2
        | WireRequest::HandoverProbe { .. }
        | WireRequest::ReloadClientAssets
        | WireRequest::DisableShutdownRescue
        | WireRequest::ApprovePairingDeviceCode { .. } => {
            Err(anyhow!("request is not permitted over remote HTTP RPC"))
        }
        other => handle_session_rpc_request(manager, other),
    };
    serde_json::to_vec(&WireResponse::from_result(result)).context("encoding RPC response")
}

fn handle_request(
    manager: &SessionManager,
    web_cache: &crate::http::WebAssetCache,
    request: WireRequest,
) -> Result<WireSuccess> {
    match request {
        WireRequest::SubscribeSessionEvents { .. } => {
            bail!("subscription requests require streaming handler")
        }
        WireRequest::Handover | WireRequest::HandoverV2 => {
            bail!("handover requests require direct socket handler")
        }
        WireRequest::HandoverProbe { owner_token } => {
            #[cfg(any(unix, windows))]
            {
                if owner_token == daemon_instance_token() {
                    Ok(WireSuccess::Unit)
                } else {
                    bail!("requested handover belongs to a different daemon")
                }
            }
            #[cfg(not(any(unix, windows)))]
            {
                let _ = owner_token;
                bail!("handover probes are not supported on this platform")
            }
        }
        WireRequest::ReloadClientAssets => {
            web_cache.reload();
            Ok(WireSuccess::Unit)
        }
        WireRequest::DisableShutdownRescue => {
            #[cfg(any(unix, windows))]
            crate::shutdown::disable_rescue();
            Ok(WireSuccess::Unit)
        }
        WireRequest::ApprovePairingDeviceCode { device_code } => manager
            .approve_pairing_device_code(&device_code)
            .map(WireSuccess::PairingPin),
        other => handle_session_rpc_request(manager, other),
    }
}

fn handle_session_rpc_request(
    manager: &SessionManager,
    request: WireRequest,
) -> Result<WireSuccess> {
    match request {
        WireRequest::ListSessions => manager.list_sessions().map(WireSuccess::SessionIds),
        WireRequest::WorkerOperation(request) => manager
            .worker_operation(request)
            .map(WireSuccess::WorkerResponse)
            // WireResponse serializes Display, so preserve this route's full cause chain.
            .map_err(|error| anyhow!("{error:#}")),
        WireRequest::StartSession(request) => {
            manager.start_session(request).map(WireSuccess::SessionId)
        }
        WireRequest::AttachSession(request) => manager
            .attach_session(request)
            .map(WireSuccess::AttachSession),
        WireRequest::AcquireInputLease(request) => manager
            .acquire_input_lease(request)
            .map(WireSuccess::LeaseChange),
        WireRequest::ReleaseInputLease {
            session_id,
            client_id,
        } => manager
            .release_input_lease(session_id, client_id)
            .map(WireSuccess::LeaseChange),
        WireRequest::WriteInput(request) => {
            manager.write_input(request).map(|()| WireSuccess::Unit)
        }
        WireRequest::ResizeSession(request) => manager
            .resize_session(request)
            .map(WireSuccess::SessionSnapshot),
        WireRequest::RestoreSession(request) => manager
            .restore_session(request)
            .map(WireSuccess::SessionSnapshot),
        WireRequest::SnapshotSession { session_id } => manager
            .snapshot_session(session_id)
            .map(WireSuccess::SessionSnapshot),
        WireRequest::StyledRows(request) => {
            manager.styled_rows(request).map(WireSuccess::StyledRows)
        }
        WireRequest::SendSessionMessage { from, to, body } => manager
            .send_session_message(from, to, body)
            .map(WireSuccess::SessionMessageId),
        WireRequest::SendSessionMessageWithOptions(request) => manager
            .send_session_message_with_options(request)
            .map(WireSuccess::SendSessionMessageResponse),
        WireRequest::ReceiveSessionMessages { session_id } => manager
            .receive_session_messages(session_id)
            .map(WireSuccess::SessionMessages),
        WireRequest::WaitForSessionMessages(request) => manager
            .wait_for_session_messages(request)
            .map(WireSuccess::SessionMessages),
        WireRequest::WaitForSessions(request) => manager
            .wait_for_sessions(request)
            .map(WireSuccess::WaitForSessions),
        WireRequest::AckSessionMessages {
            session_id,
            message_ids,
        } => manager
            .ack_session_messages(session_id, message_ids)
            .map(|()| WireSuccess::Unit),
        WireRequest::ShutdownSession { session_id } => manager
            .shutdown_session(session_id)
            .map(WireSuccess::CompletedSession),
        WireRequest::DaemonIdentity => {
            #[cfg(any(unix, windows))]
            {
                Ok(WireSuccess::DaemonIdentity {
                    pid: std::process::id(),
                    instance_token: daemon_instance_token(),
                })
            }
            #[cfg(not(any(unix, windows)))]
            {
                bail!("daemon identity is not supported on this platform")
            }
        }
        WireRequest::Shutdown => {
            bail!("shutdown requests require async control handler")
        }
        WireRequest::ServerUpdateInfo => {
            Ok(WireSuccess::ServerUpdateInfo(manager.server_update_info()))
        }
        // Deliberately infallible: `judge_tool_call` resolves every failure to
        // `ask`, so the shim never has to interpret an error string to stay
        // safe. An `Err` here would reach the hook as a message it would have to
        // guess the meaning of.
        WireRequest::JudgeToolCall(wire) => Ok(WireSuccess::JudgeVerdict(
            manager.judge_tool_call_with_context(wire.request, wire.context),
        )),
        WireRequest::SessionJudgePolicy { session_id } => manager
            .session_judge_policy(session_id)
            .map(WireSuccess::SessionJudgePolicy),
        WireRequest::SetSessionJudgePolicy {
            session_id,
            enabled,
        } => manager
            .set_session_judge_policy(session_id, enabled)
            .map(WireSuccess::SessionJudgePolicy),
        WireRequest::GetRailLayout => manager.get_rail_layout().map(WireSuccess::RailLayout),
        WireRequest::SubscribeSessionEvents { .. }
        | WireRequest::Handover
        | WireRequest::HandoverV2
        | WireRequest::HandoverProbe { .. }
        | WireRequest::ReloadClientAssets
        | WireRequest::DisableShutdownRescue
        | WireRequest::ApprovePairingDeviceCode { .. } => {
            unreachable!("handled by caller")
        }
        WireRequest::ChatRegisterProfile(request) => manager
            .chat_register_profile(request)
            .map(WireSuccess::ChatMemberProfile),
        WireRequest::ChatListMembers => manager.chat_list_members().map(WireSuccess::ChatMembers),
        WireRequest::ChatListChannels(request) => manager
            .chat_list_channels(request)
            .map(WireSuccess::ChatChannels),
        WireRequest::ChatCreateChannel(request) => manager
            .chat_create_channel(request)
            .map(WireSuccess::ChatChannel),
        WireRequest::ChatOpenDm(request) => {
            manager.chat_open_dm(request).map(WireSuccess::ChatChannel)
        }
        WireRequest::ChatJoinLeaveChannel(request) => manager
            .chat_join_leave_channel(request)
            .map(WireSuccess::ChatChannel),
        WireRequest::ChatSendMessage(request) => manager
            .chat_send_message(request)
            .map(WireSuccess::ChatSendMessageResponse),
        WireRequest::ChatReadMessages(request) => manager
            .chat_read_messages(request)
            .map(WireSuccess::ChatReadMessagesResponse),
        WireRequest::ChatWait(request) => manager
            .chat_wait(request)
            .map(WireSuccess::ChatWaitResponse),
        WireRequest::ChatSignal(request) => manager
            .chat_signal(request)
            .map(WireSuccess::ChatSignalResponse),
        WireRequest::ChatMarkRead(request) => manager
            .chat_mark_read(request)
            .map(WireSuccess::ChatChannel),
        WireRequest::ChatSearch(request) => {
            manager.chat_search(request).map(WireSuccess::ChatMessages)
        }
        WireRequest::ReportAgentHookEvent(report) => {
            manager.report_agent_hook_event(report);
            Ok(WireSuccess::Unit)
        }
        WireRequest::ListAgentActivity(request) => manager
            .list_agent_activity(request)
            .map(WireSuccess::AgentActivityEvents),
        WireRequest::ListAgentTelemetry => manager
            .list_agent_telemetry()
            .map(WireSuccess::AgentTelemetry),
    }
}

fn read_json_line<T: for<'de> Deserialize<'de>>(reader: &mut impl BufRead) -> Result<Option<T>> {
    let mut line = String::new();
    let read = reader.read_line(&mut line).context("reading JSON line")?;
    if read == 0 {
        return Ok(None);
    }
    serde_json::from_str(&line)
        .context("decoding JSON line")
        .map(Some)
}

fn write_json_line<T: Serialize>(writer: &mut impl Write, value: &T) -> Result<()> {
    serde_json::to_writer(&mut *writer, value).context("encoding JSON line")?;
    writer.write_all(b"\n").context("terminating JSON line")
}

fn is_closed_socket_error(error: &anyhow::Error) -> bool {
    let root_cause = error.root_cause();

    if let Some(io_error) = root_cause.downcast_ref::<std::io::Error>() {
        return is_closed_socket_error_kind(io_error.kind());
    }

    // `write_json_line` writes through `serde_json::to_writer`, which wraps the
    // underlying io error in a `serde_json::Error`. The root cause is then not
    // an `io::Error` at all, so the check above misses a client that hung up
    // mid-write and the disconnect is logged as an unexpected warning.
    root_cause
        .downcast_ref::<serde_json::Error>()
        .and_then(serde_json::Error::io_error_kind)
        .is_some_and(is_closed_socket_error_kind)
}

fn is_closed_socket_error_kind(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::UnexpectedEof
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SessionManagerConfig;
    use std::time::{Duration, Instant};
    use triage_core::session::{AttachMode, RestoreSessionRequest, SessionEvent, SessionSize};

    #[cfg(unix)]
    #[test]
    fn a_zero_grace_bind_fails_immediately_on_an_occupied_socket() {
        // The default for an ordinary start: another daemon owning the socket must
        // fail loudly and at once, never wait. This is what keeps a plain launch
        // from silently hanging behind a running daemon.
        let socket_path = unique_socket_path("bind-zero");
        fs::create_dir_all(socket_path.parent().expect("socket parent")).expect("socket dir");
        let _held = UnixListener::bind(&socket_path).expect("bind holder");

        let started = Instant::now();
        let error = bind_owner_socket(&socket_path, Duration::ZERO)
            .expect_err("an occupied socket must not bind");

        assert!(error.to_string().contains("already in use"));
        assert!(
            started.elapsed() < Duration::from_millis(200),
            "zero grace must not wait, took {:?}",
            started.elapsed()
        );
        let _ = fs::remove_dir_all(socket_path.parent().expect("socket parent"));
    }

    #[cfg(unix)]
    #[test]
    fn a_bind_grace_waits_for_the_predecessor_to_release_the_socket() {
        // The handover successor's case: it already owns adopted PTY masters, so
        // rather than dying while the predecessor finishes teardown it waits, then
        // reclaims the now-stale socket.
        let socket_path = unique_socket_path("bind-grace");
        fs::create_dir_all(socket_path.parent().expect("socket parent")).expect("socket dir");
        let held = UnixListener::bind(&socket_path).expect("bind holder");

        let releaser = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            drop(held);
        });

        let started = Instant::now();
        let listener = bind_owner_socket(&socket_path, Duration::from_secs(5))
            .expect("bind should succeed once the predecessor releases the socket");

        // It must actually have waited rather than sneaking in immediately —
        // otherwise the test would pass even if the grace did nothing.
        assert!(
            started.elapsed() >= Duration::from_millis(100),
            "expected the bind to wait for the holder, took {:?}",
            started.elapsed()
        );

        releaser.join().expect("releaser thread");
        drop(listener);
        let _ = fs::remove_dir_all(socket_path.parent().expect("socket parent"));
    }

    #[cfg(unix)]
    #[test]
    fn handover_probe_only_accepts_the_handover_owner() {
        // Keep the path well below `sockaddr_un.sun_path` on macOS, where the
        // test runner's temporary-directory prefix is already long.
        let socket_path = unique_socket_path("hp");
        let log_dir = unique_dir("hp-logs");
        let manager = Arc::new(SessionManager::new(SessionManagerConfig::new(
            log_dir.clone(),
        )));
        let cache = Arc::new(crate::http::WebAssetCache::new(None));
        let server = IpcServer::new(
            Arc::clone(&manager),
            cache,
            IpcConfig::new(socket_path.clone()),
        );
        spawn_server(server);

        let handover = manager.begin_handover().expect("claim handover slot");
        let owner_token = daemon_instance_token();
        assert_eq!(
            probe_handover_peer(&socket_path, owner_token, None),
            HandoverPeerStatus::Original
        );
        drop(handover);
        // An aborted handover drops this guard but keeps the original daemon's
        // masters alive, so the successor must still recognize it and refuse.
        assert_eq!(
            probe_handover_peer(&socket_path, owner_token, None),
            HandoverPeerStatus::Original
        );
        assert_eq!(
            probe_handover_peer(&socket_path, [0; 16], None),
            HandoverPeerStatus::Replacement
        );
        #[cfg(any(target_os = "macos", target_os = "linux", target_os = "android"))]
        {
            let identity_stream = UnixStream::connect(&socket_path).expect("connect for identity");
            let owner_identity = peer_process_identity(&identity_stream)
                .expect("platform should expose the connected peer identity");
            assert_eq!(peer_process_identity_is_alive(owner_identity), Some(true));
            drop(identity_stream);
            assert_eq!(
                probe_handover_peer_process_identity(&socket_path, owner_identity),
                HandoverPeerStatus::Original
            );
            let mut replacement_identity = owner_identity;
            replacement_identity.0[0] ^= 1;
            assert_eq!(
                probe_handover_peer_process_identity(&socket_path, replacement_identity),
                HandoverPeerStatus::Replacement
            );
        }

        let _ = fs::remove_file(socket_path);
        let _ = fs::remove_dir_all(log_dir);
    }

    #[test]
    fn client_reports_server_errors() {
        let socket_path = unique_socket_path("ms");
        let log_dir = unique_dir("ms-logs");
        let manager = Arc::new(SessionManager::new(SessionManagerConfig::new(
            log_dir.clone(),
        )));
        let cache = Arc::new(crate::http::WebAssetCache::new(None));
        let server = IpcServer::new(
            Arc::clone(&manager),
            cache,
            IpcConfig::new(socket_path.clone()),
        );
        spawn_server(server);

        let client = IpcClient::new(socket_path.clone());
        let missing = SessionId::new("missing").expect("session id");
        let error = client
            .snapshot_session(missing)
            .expect_err("missing snapshot should fail");

        assert!(error.to_string().contains("not found"));
        let _ = fs::remove_file(socket_path);
        let _ = fs::remove_dir_all(log_dir);
    }

    #[test]
    fn client_fetches_server_update_info_over_socket() {
        let socket_path = unique_socket_path("upd");
        let log_dir = unique_dir("upd-logs");
        let manager = Arc::new(SessionManager::new(SessionManagerConfig::new(
            log_dir.clone(),
        )));
        // Seed a "newer release available" status so the value we read back
        // proves it crossed the wire (the client's fallback is never-available).
        manager.set_update_status_for_test(crate::update::UpdateStatus {
            current: "0.1.6".to_string(),
            latest: Some("0.1.7".to_string()),
            update_available: true,
        });
        let cache = Arc::new(crate::http::WebAssetCache::new(None));
        let server = IpcServer::new(
            Arc::clone(&manager),
            cache,
            IpcConfig::new(socket_path.clone()),
        );
        spawn_server(server);

        let client = IpcClient::new(socket_path.clone());
        let info = client.server_update_info();

        assert!(info.update_available);
        assert_eq!(info.server_version, "0.1.6");
        assert_eq!(info.latest_version.as_deref(), Some("0.1.7"));
        let _ = fs::remove_file(socket_path);
        let _ = fs::remove_dir_all(log_dir);
    }

    #[test]
    fn closed_socket_errors_are_expected_client_disconnects() {
        let error = Err::<(), _>(std::io::Error::from(ErrorKind::BrokenPipe))
            .context("flushing subscription response")
            .expect_err("broken pipe should stay an error");

        assert!(is_closed_socket_error(&error));
    }

    /// Exercises the real write path rather than a hand-built error: a client
    /// that hangs up mid-write fails inside `serde_json::to_writer`, so the
    /// root cause is a `serde_json::Error` and not an `io::Error`.
    #[test]
    fn json_closed_socket_errors_are_expected_client_disconnects() {
        struct BrokenPipeWriter;

        impl Write for BrokenPipeWriter {
            fn write(&mut self, _buffer: &[u8]) -> std::io::Result<usize> {
                Err(std::io::Error::from(ErrorKind::BrokenPipe))
            }

            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        let error = write_json_line(&mut BrokenPipeWriter, &"payload")
            .expect_err("broken pipe should stay an error");

        assert!(is_closed_socket_error(&error));
    }

    #[test]
    fn closed_socket_detection_only_matches_root_cause() {
        let error = anyhow!(
            "flushing subscription response: {}",
            std::io::Error::from(ErrorKind::BrokenPipe)
        );

        assert!(!is_closed_socket_error(&error));
    }

    #[test]
    #[cfg_attr(
        windows,
        ignore = "portable-pty ConPTY behavior needs a dedicated Windows lifecycle test"
    )]
    fn client_drives_session_over_unix_socket() {
        let socket_path = unique_socket_path("lc");
        let log_dir = unique_dir("lc-logs");
        let manager = Arc::new(SessionManager::new(SessionManagerConfig::new(
            log_dir.clone(),
        )));
        let cache = Arc::new(crate::http::WebAssetCache::new(None));
        let server = IpcServer::new(
            Arc::clone(&manager),
            cache,
            IpcConfig::new(socket_path.clone()),
        );
        spawn_server(server);

        let client = IpcClient::new(socket_path.clone());
        let client_id = ClientId::new("test-client").expect("client id");
        let mut request = StartSessionRequest::new("/bin/sh");
        request.args = vec!["-lc".to_string(), "cat".to_string()];
        request.size = SessionSize::default();
        let session_id = client.start_session(request).expect("start session");
        assert!(
            client
                .list_sessions()
                .expect("list sessions")
                .contains(&session_id)
        );
        let events = client
            .subscribe_session_events(session_id.clone())
            .expect("subscribe events");
        client
            .attach_session(AttachSessionRequest {
                history_bytes: None,
                session_id: session_id.clone(),
                client_id: client_id.clone(),
                mode: AttachMode::InteractiveController,
            })
            .expect("attach session");
        client
            .write_input(WriteInputRequest {
                session_id: session_id.clone(),
                client_id,
                bytes: b"socket-ready\n".to_vec(),
            })
            .expect("write input");

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let snapshot = client
                .snapshot_session(session_id.clone())
                .expect("snapshot session");
            if snapshot
                .visible_rows
                .iter()
                .any(|row| row.contains("socket-ready"))
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for socket output: {:?}",
                snapshot.visible_rows
            );
            std::thread::sleep(Duration::from_millis(20));
        }

        wait_for_output_event(&events);
        client
            .shutdown_session(session_id)
            .expect("shutdown session");
        let _ = fs::remove_file(socket_path);
        let _ = fs::remove_dir_all(log_dir);
    }

    #[test]
    #[cfg_attr(
        windows,
        ignore = "portable-pty ConPTY behavior needs a dedicated Windows lifecycle test"
    )]
    fn client_exchanges_session_messages_over_unix_socket() {
        let socket_path = unique_socket_path("sm");
        let log_dir = unique_dir("sm-logs");
        let manager = Arc::new(SessionManager::new(SessionManagerConfig::new(
            log_dir.clone(),
        )));
        let cache = Arc::new(crate::http::WebAssetCache::new(None));
        let server = IpcServer::new(
            Arc::clone(&manager),
            cache,
            IpcConfig::new(socket_path.clone()),
        );
        spawn_server(server);

        let client = IpcClient::new(socket_path.clone());
        let from = client
            .start_session(StartSessionRequest::new("/bin/sh"))
            .expect("start sender");
        let to = client
            .start_session(StartSessionRequest::new("/bin/sh"))
            .expect("start target");

        let id = client
            .send_session_message(
                from.clone(),
                to.clone(),
                "handoff: build is green".to_string(),
            )
            .expect("send message");
        assert!(id > 0);

        // Direct, not broadcast: the sender's own inbox stays empty.
        let sender_mail = client
            .receive_session_messages(from.clone())
            .expect("receive sender messages");
        assert!(sender_mail.is_empty());

        // Peek: unacked mail redelivers over the wire too.
        for _ in 0..2 {
            let mail = client
                .receive_session_messages(to.clone())
                .expect("receive messages");
            assert_eq!(mail.len(), 1);
            assert_eq!(mail[0].id, id);
            assert_eq!(mail[0].from, from);
            assert_eq!(mail[0].body, "handoff: build is green");
        }

        client
            .ack_session_messages(to.clone(), vec![id])
            .expect("ack message");
        let mail = client
            .receive_session_messages(to.clone())
            .expect("receive after ack");
        assert!(mail.is_empty());

        let wait_client = IpcClient::new(socket_path.clone());
        let wait_target = to.clone();
        let waiter = thread::spawn(move || {
            wait_client
                .wait_for_session_messages(WaitForSessionMessagesRequest::new(wait_target, 5_000))
                .expect("wait for session messages over socket")
        });

        thread::sleep(Duration::from_millis(50));
        let send_res = client
            .send_session_message_with_options(
                SendSessionMessageRequest::new(
                    from.clone(),
                    to.clone(),
                    "wake waiter over ipc".to_string(),
                )
                .with_wake(true),
            )
            .expect("send with options over socket");
        assert!(send_res.message_id > id);

        let waited = waiter.join().expect("join ipc waiter");
        assert_eq!(waited.len(), 1);
        assert_eq!(waited[0].id, send_res.message_id);
        assert_eq!(waited[0].body, "wake waiter over ipc");

        let _ = fs::remove_file(socket_path);
        let _ = fs::remove_dir_all(log_dir);
    }

    #[test]
    #[cfg_attr(
        windows,
        ignore = "portable-pty ConPTY behavior needs a dedicated Windows lifecycle test"
    )]
    fn client_reads_rail_layout_over_unix_socket() {
        let socket_path = unique_socket_path("rl");
        let log_dir = unique_dir("rl-logs");
        let manager = Arc::new(SessionManager::new(SessionManagerConfig::new(
            log_dir.clone(),
        )));
        let cache = Arc::new(crate::http::WebAssetCache::new(None));
        let server = IpcServer::new(
            Arc::clone(&manager),
            cache,
            IpcConfig::new(socket_path.clone()),
        );
        spawn_server(server);

        let client = IpcClient::new(socket_path.clone());
        let session_id = client
            .start_session(StartSessionRequest::new("/bin/sh"))
            .expect("start session");
        manager
            .set_session_custom_label(session_id.clone(), Some("Dev Server".to_string()))
            .expect("set label");

        let layout = client.get_rail_layout().expect("get rail layout");
        assert_eq!(
            layout
                .custom_labels
                .get(session_id.as_str())
                .map(String::as_str),
            Some("Dev Server")
        );

        let _ = fs::remove_file(socket_path);
        let _ = fs::remove_dir_all(log_dir);
    }

    #[test]
    #[cfg_attr(
        windows,
        ignore = "portable-pty ConPTY behavior needs a dedicated Windows lifecycle test"
    )]
    fn client_restores_historical_shell_over_unix_socket() {
        let socket_path = unique_socket_path("rs");
        let log_dir = unique_dir("rs-logs");
        fs::create_dir_all(&log_dir).expect("create log dir");
        let session_id = SessionId::new("session-7").expect("session id");
        let log_path = log_dir.join("session-7.log");
        fs::write(&log_path, b"socket-history\r\n").expect("write session log");
        let manifest = serde_json::json!({
            "version": 1,
            "sessions": [{
                "id": session_id,
                "command": long_running_shell_command(),
                "args": [],
                "cwd": null,
                "size": {
                    "rows": 6,
                    "cols": 40,
                    "pixel_width": 800,
                    "pixel_height": 240,
                    "dpi": 96
                },
                "log_path": log_path,
                "exited": false
            }]
        });
        fs::write(
            log_dir.join("sessions.json"),
            serde_json::to_vec(&manifest).expect("encode manifest"),
        )
        .expect("write manifest");
        let manager = Arc::new(SessionManager::new(SessionManagerConfig::new(
            log_dir.clone(),
        )));
        let cache = Arc::new(crate::http::WebAssetCache::new(None));
        let server = IpcServer::new(
            Arc::clone(&manager),
            cache,
            IpcConfig::new(socket_path.clone()),
        );
        spawn_server(server);
        let client = IpcClient::new(socket_path.clone());

        let snapshot = client
            .restore_session(RestoreSessionRequest {
                session_id: SessionId::new("session-7").expect("session id"),
                size: SessionSize {
                    rows: 6,
                    cols: 40,
                    pixel_width: 800,
                    pixel_height: 240,
                    dpi: 96,
                },
            })
            .expect("restore session over socket");

        assert!(!snapshot.exited);
        assert!(
            snapshot
                .visible_rows
                .iter()
                .any(|row| row.contains("socket-history")),
            "restored socket snapshot lost historical rows: {:?}",
            snapshot.visible_rows
        );
        manager
            .shutdown_session(SessionId::new("session-7").expect("session id"))
            .expect("shutdown restored socket session");
        let _ = fs::remove_file(socket_path);
        let _ = fs::remove_dir_all(log_dir);
    }

    fn spawn_server(server: IpcServer) {
        let socket_path = server.config.socket_path.clone();
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("triage-ipc-test-server".to_string())
            .spawn(move || {
                let result = server.serve();
                let _ = tx.send(result.map_err(|error| format!("{error:#}")));
            })
            .expect("spawn server");

        let deadline = Instant::now() + Duration::from_secs(5);
        while server_not_ready(&socket_path) {
            if let Ok(result) = rx.try_recv() {
                result.expect("test server failed");
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for test server endpoint"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    // Readiness probe for the test server: probe by attempting to connect so
    // the server is guaranteed past bind() and listening before client calls.
    fn server_not_ready(socket_path: &Path) -> bool {
        transport::connect(socket_path).is_err()
    }

    fn unique_socket_path(name: &str) -> PathBuf {
        unique_dir(name).join("triage.sock")
    }

    fn unique_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "triage-ipc-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ))
    }

    #[cfg(windows)]
    #[test]
    fn windows_pipe_token_caps_overlong_names() {
        let long = format!(r"\\.\pipe\{}", "a".repeat(400));
        let token = transport::windows_pipe_token(Path::new(&long)).expect("token");
        assert!(token.encode_utf16().count() <= transport::MAX_PIPE_TOKEN_LEN);
        assert_eq!(
            triage_core::ipc::windows_pipe_endpoint(Path::new(&long)).expect("core endpoint"),
            format!(r"\\.\pipe\{token}")
        );
        // Stable across calls...
        let again = transport::windows_pipe_token(Path::new(&long)).expect("token");
        assert_eq!(token, again);
        // ...and distinct inputs yield distinct tokens.
        let other = format!(r"\\.\pipe\{}", "b".repeat(400));
        let other_token = transport::windows_pipe_token(Path::new(&other)).expect("token");
        assert_ne!(token, other_token);

        // Non-BMP chars are one `char` but two UTF-16 units, so a char-based cap
        // would undercount and overflow. The bound must hold in UTF-16 units.
        let astral = format!(r"\\.\pipe\{}", "🦀".repeat(400));
        let astral_token = transport::windows_pipe_token(Path::new(&astral)).expect("token");
        assert!(astral_token.encode_utf16().count() <= transport::MAX_PIPE_TOKEN_LEN);
        assert_eq!(
            triage_core::ipc::windows_pipe_endpoint(Path::new(&astral)).expect("core endpoint"),
            format!(r"\\.\pipe\{astral_token}")
        );

        assert!(transport::windows_pipe_token(Path::new("")).is_err());
    }

    // The bounded Windows connect (`ConnectWaitMode::Timeout`) must fail *fast*
    // when no daemon is listening — the pipe doesn't exist, so the connect should
    // error immediately rather than wait out the multi-second busy-pipe timeout.
    #[cfg(windows)]
    #[test]
    fn windows_connect_to_missing_daemon_fails_fast() {
        let missing = unique_socket_path("no-daemon");
        let started = Instant::now();
        let result = transport::connect(&missing);
        let elapsed = started.elapsed();
        assert!(
            result.is_err(),
            "connecting to a nonexistent pipe must error"
        );
        assert!(
            elapsed < Duration::from_secs(2),
            "missing-daemon connect should fail fast, took {elapsed:?}"
        );
    }

    #[cfg(windows)]
    fn long_running_shell_command() -> &'static str {
        "cmd.exe"
    }

    #[cfg(not(windows))]
    fn long_running_shell_command() -> &'static str {
        "/bin/sh"
    }

    fn wait_for_output_event(events: &SessionEventReceiver) {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(!remaining.is_zero(), "timed out waiting for output event");
            match events.recv_timeout(remaining.min(Duration::from_millis(100))) {
                Ok(envelope) if matches!(envelope.event, SessionEvent::Output { .. }) => return,
                Ok(_) => {}
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!("event stream closed while waiting for output event");
                }
            }
        }
    }

    #[test]
    fn ipc_approve_pairing_device_code_flow() {
        let socket_path = unique_socket_path("ipc-pair");
        let log_dir = unique_dir("ipc-pair-logs");
        let manager = Arc::new(SessionManager::new(SessionManagerConfig::new(
            log_dir.clone(),
        )));
        let cache = Arc::new(crate::http::WebAssetCache::new(None));
        let server = IpcServer::new(
            Arc::clone(&manager),
            cache,
            IpcConfig::new(socket_path.clone()),
        );
        spawn_server(server);

        let client = IpcClient::new(&socket_path);
        let client_id = ClientId::new("browser-client").unwrap();
        let other_client_id = ClientId::new("imposter-client").unwrap();
        let challenge = manager
            .request_pairing_challenge(&client_id)
            .expect("request challenge");

        let pin_info = client
            .approve_pairing_device_code(&challenge.device_code)
            .expect("approve pairing code via IPC");

        assert_eq!(pin_info.client_id, client_id);
        assert!(!pin_info.pin.is_empty());

        use triage_transport_ws::WebSocketAuthenticator;
        assert!(
            WebSocketAuthenticator::pair(manager.as_ref(), &pin_info.pin, &other_client_id)
                .is_err()
        );
        WebSocketAuthenticator::pair(manager.as_ref(), &pin_info.pin, &client_id)
            .expect("pin pairs intended client");
    }

    #[cfg(unix)]
    #[test]
    fn ipc_peer_euid_matches_current_process() {
        let (s1, s2) = UnixStream::pair().expect("UnixStream::pair");
        let uid1 = peer_euid(&s1).expect("peer_euid for s1");
        let uid2 = peer_euid(&s2).expect("peer_euid for s2");
        let my_uid = unsafe { libc::geteuid() as u32 };
        assert_eq!(uid1, my_uid);
        assert_eq!(uid2, my_uid);

        let simulated_other_uid = my_uid.wrapping_add(1);
        assert_ne!(uid1, simulated_other_uid);
    }

    #[cfg(unix)]
    #[test]
    fn ipc_peer_uid_validation_rejects_mismatch() {
        let (s1, _s2) = UnixStream::pair().expect("UnixStream::pair");
        let my_uid = unsafe { libc::geteuid() as u32 };
        let other_uid = my_uid.wrapping_add(1);
        assert!(verify_peer_uid(&s1, my_uid).is_ok());
        let err = verify_peer_uid(&s1, other_uid).unwrap_err();
        assert!(err.to_string().contains("unauthorized peer UID"));
    }

    #[test]
    fn ipc_wait_for_sessions_and_parent_link_round_trip() {
        let socket_path = unique_socket_path("ipc-wait");
        let log_dir = unique_dir("ipc-wait-logs");
        let manager = Arc::new(SessionManager::new(SessionManagerConfig::new(
            log_dir.clone(),
        )));
        let cache = Arc::new(crate::http::WebAssetCache::new(None));
        let server = IpcServer::new(
            Arc::clone(&manager),
            cache,
            IpcConfig::new(socket_path.clone()),
        );
        spawn_server(server);

        let client = IpcClient::new(&socket_path);
        let parent = client
            .start_session(StartSessionRequest::new(long_running_shell_command()))
            .expect("start parent via IPC");
        #[cfg_attr(windows, allow(unused_mut))]
        let mut child_req = StartSessionRequest::new(long_running_shell_command())
            .with_parent(parent.clone())
            .with_outlive_parent(true);
        #[cfg(not(windows))]
        {
            child_req.args = vec![
                "-c".to_string(),
                "printf 'IPC_WAIT_OK\\n'; sleep 30".to_string(),
            ];
        }
        let child = client
            .start_session(child_req)
            .expect("start child via IPC");

        let snap = client
            .snapshot_session(child.clone())
            .expect("snapshot child via IPC");
        assert_eq!(snap.parent_session_id.as_ref(), Some(&parent));
        assert!(snap.outlive_parent);

        #[cfg(not(windows))]
        {
            let waited = client
                .wait_for_sessions(triage_core::session::WaitForSessionsRequest {
                    session_ids: vec![child.clone()],
                    mode: triage_core::session::WaitForSessionsMode::Any,
                    output_contains: Some("IPC_WAIT_OK".to_string()),
                    idle_ms: 0,
                    for_inbox_session_id: None,
                    timeout_ms: 5_000,
                })
                .expect("wait_for_sessions via IPC");
            assert!(!waited.timed_out);
            assert_eq!(
                waited.ready_sessions[0].outcome,
                triage_core::session::SessionWaitOutcome::MatchedOutput
            );
        }

        let _ = client.shutdown_session(child);
        let _ = client.shutdown_session(parent);
    }

    #[test]
    fn ipc_chat_round_trip() {
        use triage_core::chat::{
            ChannelId, ChatActorSpec, ChatCreateChannelRequest, ChatJoinLeaveChannelRequest,
            ChatListChannelsRequest, ChatMarkReadRequest, ChatReadMessagesRequest,
            ChatRegisterProfileRequest, ChatSearchRequest, ChatSendMessageRequest, ChatSignalKind,
            ChatSignalRequest, ChatWaitRequest,
        };

        struct CleanupDir(PathBuf);
        impl Drop for CleanupDir {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }

        let socket_path = unique_socket_path("ipc-chat");
        let _sock_guard = CleanupDir(
            socket_path
                .parent()
                .expect("socket parent dir")
                .to_path_buf(),
        );
        let log_dir = unique_dir("ipc-chat-logs");
        let _log_guard = CleanupDir(log_dir.clone());
        fs::create_dir_all(&log_dir).expect("create log dir");
        let agent_sid = SessionId::new("agent-1").expect("agent session id");
        let agent_log_path = log_dir.join("agent-1.log");
        fs::write(&agent_log_path, b"").expect("create agent session log");
        let manifest = serde_json::json!({
            "version": 1,
            "sessions": [{
                "id": agent_sid,
                "command": long_running_shell_command(),
                "args": [],
                "cwd": null,
                "size": {
                    "rows": 24,
                    "cols": 80,
                    "pixel_width": 800,
                    "pixel_height": 600,
                    "dpi": 96
                },
                "log_path": agent_log_path,
                "exited": false
            }]
        });
        fs::write(
            log_dir.join("sessions.json"),
            serde_json::to_vec(&manifest).expect("encode manifest"),
        )
        .expect("write manifest");
        let manager = Arc::new(SessionManager::new(SessionManagerConfig::new(log_dir)));
        let cache = Arc::new(crate::http::WebAssetCache::new(None));
        let server = IpcServer::new(
            Arc::clone(&manager),
            cache,
            IpcConfig::new(socket_path.clone()),
        );
        spawn_server(server);

        let client = IpcClient::new(&socket_path);
        let profile = client
            .chat_register_profile(ChatRegisterProfileRequest {
                actor: ChatActorSpec::for_human(None),
                handle: None,
                role: Some("reviewer".to_string()),
            })
            .expect("register human profile via IPC");
        assert_eq!(profile.actor_id, "human");

        let members = client.chat_list_members().expect("list members via IPC");
        assert!(members.iter().any(|m| m.actor_id == "human"));

        let ch = client
            .chat_create_channel(ChatCreateChannelRequest {
                name: "ipc-room".to_string(),
                kind: None,
                topic: Some("IPC test".to_string()),
                creator: ChatActorSpec::for_human(None),
                member_targets: Vec::new(),
            })
            .expect("create channel via IPC");
        assert_eq!(ch.id, ChannelId::new("ipc-room").unwrap());

        let left = client
            .chat_join_leave_channel(ChatJoinLeaveChannelRequest {
                channel_id: ch.id.clone(),
                actor: ChatActorSpec::for_human(None),
                join: false,
            })
            .expect("leave channel via IPC");
        assert!(!left.member_ids.iter().any(|id| id == "human"));

        let rejoined = client
            .chat_join_leave_channel(ChatJoinLeaveChannelRequest {
                channel_id: ch.id.clone(),
                actor: ChatActorSpec::for_human(None),
                join: true,
            })
            .expect("join channel via IPC");
        assert!(rejoined.member_ids.iter().any(|id| id == "human"));

        let sent = client
            .chat_send_message(ChatSendMessageRequest {
                channel_id: ch.id.clone(),
                thread_root_id: None,
                also_broadcast_to_channel: false,
                sender: ChatActorSpec::for_human(None),
                body: "hello from IPC".to_string(),
                mentions: Vec::new(),
                wake: None,
            })
            .expect("send chat via IPC");
        assert_eq!(sent.message.body, "hello from IPC");

        let signaled = client
            .chat_signal(ChatSignalRequest {
                channel_id: ch.id.clone(),
                message_id: sent.message.id,
                actor: ChatActorSpec::for_human(None),
                signal: ChatSignalKind::Custom("verified".to_string()),
                note: Some("checked".to_string()),
                remove: false,
                exclusive_claim: false,
            })
            .expect("signal chat via IPC");
        assert!(signaled.applied);

        let searched = client
            .chat_search(ChatSearchRequest {
                query: Some("hello from IPC".to_string()),
                channel_id: Some(ch.id.clone()),
                signal: Some(ChatSignalKind::Custom("verified".to_string())),
                ..Default::default()
            })
            .expect("search chat via IPC");
        assert_eq!(searched.len(), 1);
        assert_eq!(searched[0].id, sent.message.id);

        let channels = client
            .chat_list_channels(ChatListChannelsRequest {
                viewer: ChatActorSpec::for_human(None),
                include_archived: false,
            })
            .expect("list channels via IPC");
        assert!(channels.iter().any(|c| c.id == ch.id));

        let waited = client
            .chat_wait(ChatWaitRequest {
                actor: ChatActorSpec::for_human(None),
                channel_id: Some(ch.id.clone()),
                thread_root_id: None,
                mentions_only: false,
                after_id: None,
                mark_read: false,
                timeout_ms: 0,
            })
            .expect("wait chat via IPC");
        assert!(waited.messages.is_empty());

        let history = client
            .chat_read_messages(ChatReadMessagesRequest {
                channel_id: ch.id.clone(),
                thread_root_id: None,
                viewer: ChatActorSpec::for_human(None),
                after_id: None,
                before_id: None,
                unread_only: false,
                limit: None,
                mark_read: false,
            })
            .expect("read chat via IPC");
        assert_eq!(history.messages.len(), 1);
        assert_eq!(history.messages[0].id, sent.message.id);

        // Post a message from `agent-1` so human has unread_count == 1 prior to chat_mark_read.
        let agent_sent = client
            .chat_send_message(ChatSendMessageRequest {
                channel_id: ch.id.clone(),
                thread_root_id: None,
                also_broadcast_to_channel: false,
                sender: ChatActorSpec::for_session(agent_sid.clone()),
                body: "ping from agent".to_string(),
                mentions: Vec::new(),
                wake: Some(false),
            })
            .expect("send agent chat via IPC");
        let channels_before_mark = client
            .chat_list_channels(ChatListChannelsRequest {
                viewer: ChatActorSpec::for_human(None),
                include_archived: false,
            })
            .expect("list channels before mark_read");
        let ch_before_mark = channels_before_mark
            .iter()
            .find(|c| c.id == ch.id)
            .expect("channel present before mark_read");
        assert_eq!(ch_before_mark.unread_count, 1);

        let marked = client
            .chat_mark_read(ChatMarkReadRequest {
                channel_id: ch.id,
                viewer: ChatActorSpec::for_human(None),
                last_read_id: Some(agent_sent.message.id),
            })
            .expect("mark_read chat via IPC");
        assert_eq!(marked.unread_count, 0);

        let dm_ok = client
            .chat_open_dm(triage_core::chat::ChatOpenDmRequest {
                requester: ChatActorSpec::for_human(None),
                targets: vec![agent_sid.as_str().to_string()],
            })
            .expect("open dm with known agent session");
        assert_eq!(dm_ok.kind, triage_core::chat::ChannelKind::Direct);
        let agent_actor_id = ChatActorSpec::for_session(agent_sid.clone()).canonical_actor_id();
        assert_eq!(dm_ok.member_ids.len(), 2);
        assert!(dm_ok.member_ids.iter().any(|id| id == "human"));
        assert!(dm_ok.member_ids.iter().any(|id| id == &agent_actor_id));

        let dm_err = client
            .chat_open_dm(triage_core::chat::ChatOpenDmRequest {
                requester: ChatActorSpec::for_human(None),
                targets: vec!["nonexistent-target".to_string()],
            })
            .expect_err("open dm with unknown target should fail");
        let dm_err_text = dm_err.to_string();
        assert!(
            dm_err_text.contains("unknown chat target")
                && dm_err_text.contains("nonexistent-target"),
            "unexpected dm error: {dm_err_text}"
        );
    }

    #[test]
    fn remote_rpc_rejects_oversized_chat_vectors_and_queries() {
        use triage_core::chat::{
            ChannelId, ChatActorSpec, ChatCreateChannelRequest, ChatSearchRequest,
            ChatSendMessageRequest,
        };
        let log_dir = unique_dir("rpc-chat-bounds");
        let manager = Arc::new(SessionManager::new(SessionManagerConfig::new(
            log_dir.clone(),
        )));
        let oversized_targets: Vec<String> = (0..513).map(|i| format!("w-{i}")).collect();

        for req in [
            WireRequest::ChatCreateChannel(ChatCreateChannelRequest {
                name: "ops".into(),
                kind: None,
                topic: None,
                creator: ChatActorSpec::for_human(None),
                member_targets: oversized_targets.clone(),
            }),
            WireRequest::ChatSendMessage(ChatSendMessageRequest {
                channel_id: ChannelId::default(),
                thread_root_id: None,
                also_broadcast_to_channel: false,
                sender: ChatActorSpec::for_human(None),
                body: "hello".into(),
                mentions: oversized_targets,
                wake: None,
            }),
            WireRequest::ChatSearch(ChatSearchRequest {
                query: Some("x".repeat(1025)),
                channel_id: None,
                author: None,
                mention: None,
                signal: None,
                since_ms: None,
                limit: None,
                viewer: ChatActorSpec::for_human(None),
            }),
        ] {
            let body = serde_json::to_vec(&req).unwrap();
            let raw = handle_remote_rpc_json(&manager, &body).unwrap();
            let resp: WireResponse = serde_json::from_slice(&raw).unwrap();
            assert!(resp.into_result().is_err(), "expected bounds failure");
        }
        let _ = fs::remove_dir_all(&log_dir);
    }
}
