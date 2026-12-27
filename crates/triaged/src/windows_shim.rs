//! Daemon-side client and `portable-pty` adapters for `triage-pty-shim.exe`.

use std::io::{self, BufRead, Read, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use portable_pty::{Child, ChildKiller, ExitStatus, MasterPty, PtySize};
use rand::RngCore;
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use triage_core::session::SessionSize;

use crate::handover::{HandoverProcessIdentity, WindowsShimHandover};
use crate::pty_shim_proto::{
    AttachAck, AttachHeader, AttachRole, ControlRequest, ControlResponse, OutputFrame, ResumeMode,
    ShimBootstrap, ShimReady, decode_output_frame, encode_control_request, read_frame,
    read_json_frame, write_frame, write_json_frame,
};
use crate::session::SessionConfig;
use crate::windows_security::{process_birth_identity, wait_named_pipe};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
const SHIM_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const SHIM_READY_TIMEOUT: Duration = Duration::from_secs(10);
const SHIM_RPC_TIMEOUT: Duration = Duration::from_secs(5);
const SHIM_KILL_TIMEOUT: Duration = Duration::from_secs(2);
const ERROR_PIPE_BUSY: i32 = 231;

#[cfg(test)]
const DEFAULT_TEST_ORPHAN_TIMEOUT_MS: Option<u64> = Some(5_000);
#[cfg(not(test))]
const DEFAULT_TEST_ORPHAN_TIMEOUT_MS: Option<u64> = None;

/// ANSI reset injected after a ring-buffer gap so subsequent output does not
/// inherit stale SGR attributes from dropped bytes.
const GAP_RESET_BYTES: &[u8] = b"\x1b[0m";

pub(crate) struct SpawnedShim {
    pub master: Box<dyn MasterPty + Send>,
    pub child: Box<dyn Child + Send + Sync>,
    pub process_identity: Option<HandoverProcessIdentity>,
    pub reader: Box<dyn Read + Send>,
    pub writer: Box<dyn Write + Send>,
    pub size: SessionSize,
    pub handle: Arc<WindowsShimHandle>,
}

enum ControlCmd {
    Request {
        req: ControlRequest,
        timeout: Duration,
        resp: mpsc::Sender<Result<ControlResponse>>,
    },
    Shutdown,
}

struct OutputStop {
    tx: tokio::sync::watch::Sender<bool>,
}

impl OutputStop {
    fn new() -> Arc<Self> {
        let (tx, _rx) = tokio::sync::watch::channel(false);
        Arc::new(Self { tx })
    }

    fn trigger(&self) {
        let _ = self.tx.send(true);
    }

    fn is_stopped(&self) -> bool {
        *self.tx.borrow()
    }

    fn subscribe(&self) -> tokio::sync::watch::Receiver<bool> {
        self.tx.subscribe()
    }
}

/// Shared handle retained by `ActorState` for handover extraction, Phase-3
/// detach, and Phase-2 abort revocation.
pub(crate) struct WindowsShimHandle {
    pipe_name: String,
    shim_pid: u32,
    shim_identity: Option<HandoverProcessIdentity>,
    child_pid: u32,
    auth_token: Mutex<[u8; 32]>,
    generation: AtomicU64,
    last_output_offset: AtomicU64,
    received_offset: AtomicU64,
    exited_code: Mutex<Option<u32>>,
    ctrl_tx: Mutex<Option<mpsc::Sender<ControlCmd>>>,
    out_tx: Mutex<Option<mpsc::SyncSender<OutputEvent>>>,
    output_stop: Mutex<Arc<OutputStop>>,
    output_worker: Mutex<Option<std::thread::JoinHandle<()>>>,
    detached: AtomicBool,
}

impl WindowsShimHandle {
    fn send_control(&self, req: ControlRequest, timeout: Duration) -> Result<ControlResponse> {
        let tx = self
            .ctrl_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
            .ok_or_else(|| anyhow!("shim control channel is closed"))?;
        let (resp_tx, resp_rx) = mpsc::channel();
        tx.send(ControlCmd::Request {
            req,
            timeout,
            resp: resp_tx,
        })
        .map_err(|_| anyhow!("shim control worker exited"))?;
        resp_rx
            .recv_timeout(timeout.saturating_add(Duration::from_millis(250)))
            .map_err(|_| anyhow!("shim control RPC timed out"))?
    }

    pub(crate) fn snapshot_handover(&self) -> WindowsShimHandover {
        let auth_token = *self.auth_token.lock().unwrap_or_else(|p| p.into_inner());
        WindowsShimHandover {
            pipe_name: self.pipe_name.clone(),
            auth_token,
            shim_pid: self.shim_pid,
            shim_identity: self.shim_identity,
            generation: self.generation.load(Ordering::Acquire),
            last_output_offset: self.last_output_offset.load(Ordering::Acquire),
        }
    }

    pub(crate) fn child_pid(&self) -> u32 {
        self.child_pid
    }

    pub(crate) fn last_output_offset(&self) -> u64 {
        self.last_output_offset.load(Ordering::Acquire)
    }

    pub(crate) fn is_detached(&self) -> bool {
        self.detached.load(Ordering::Acquire)
    }

    /// Stop the background shim output stream and join `output_worker` so all
    /// already-buffered bytes flush cleanly through `ShimPtyReader` before sampling
    /// `last_output_offset`.
    pub(crate) fn stop_output_stream(&self) {
        self.output_stop
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .trigger();
        let _ = self.out_tx.lock().unwrap_or_else(|p| p.into_inner()).take();
        if let Some(handle) = self
            .output_worker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = handle.join();
        }
    }

    /// Notify the shim that the daemon is detaching cleanly at `acked_offset` and
    /// close the control worker without terminating the child process.
    pub(crate) fn send_detach_and_close_control(&self, acked_offset: u64) -> Result<()> {
        if self.detached.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let res = self.send_control(ControlRequest::Detach { acked_offset }, SHIM_RPC_TIMEOUT);
        if let Some(tx) = self
            .ctrl_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = tx.send(ControlCmd::Shutdown);
        }
        match res? {
            ControlResponse::Ok => Ok(()),
            ControlResponse::Err(msg) => bail!("shim detach failed: {msg}"),
            other => bail!("unexpected shim detach response: {other:?}"),
        }
    }

    /// Rotate the shim's bearer token and advance its generation after an
    /// aborted handover so the stale Phase-1 snapshot cannot hijack it.
    pub(crate) fn revoke_handover(self: &Arc<Self>) -> Result<WindowsShimHandover> {
        let mut new_token = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut new_token);
        let new_generation = self.generation.load(Ordering::Acquire).saturating_add(1);
        let resp = self.send_control(
            ControlRequest::RevokeHandover {
                new_auth_token: new_token,
                new_generation,
            },
            SHIM_RPC_TIMEOUT,
        )?;
        match resp {
            ControlResponse::Ok => {}
            ControlResponse::Err(msg) => bail!("shim revoke_handover failed: {msg}"),
            other => bail!("unexpected revoke_handover response: {other:?}"),
        }
        // Old control and output tasks are invalidated by RevokeHandover; stop and
        // join the old output worker BEFORE sampling received_offset so the new
        // worker never duplicates bytes.
        let old_stop = {
            let mut guard = self.output_stop.lock().unwrap_or_else(|p| p.into_inner());
            let prev = Arc::clone(&guard);
            *guard = OutputStop::new();
            prev
        };
        old_stop.trigger();
        if let Some(old_worker) = self
            .output_worker
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = old_worker.join();
        }
        let resume_from = self.received_offset.load(Ordering::Acquire);
        let (new_ctrl_tx, _status) =
            connect_control_worker(&self.pipe_name, new_token, new_generation)?;
        let new_stop = Arc::clone(&self.output_stop.lock().unwrap_or_else(|p| p.into_inner()));
        let out_tx_opt = self
            .out_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(out_tx) = out_tx_opt {
            let worker = spawn_output_worker(
                self.pipe_name.clone(),
                new_token,
                new_generation,
                ResumeMode::FromOffset(resume_from),
                Arc::clone(self),
                out_tx,
                new_stop,
            )?;
            *self.output_worker.lock().unwrap_or_else(|p| p.into_inner()) = Some(worker);
        }
        *self.auth_token.lock().unwrap_or_else(|p| p.into_inner()) = new_token;
        self.generation.store(new_generation, Ordering::Release);
        *self.ctrl_tx.lock().unwrap_or_else(|p| p.into_inner()) = Some(new_ctrl_tx);
        Ok(self.snapshot_handover())
    }
}

/// Find `triage-pty-shim.exe` next to the running executable (or in the parent
/// directory when running under `target/debug/deps/`).
pub(crate) fn locate_shim_binary() -> Option<PathBuf> {
    if let Some(from_env) = option_env!("CARGO_BIN_EXE_triage-pty-shim") {
        let path = PathBuf::from(from_env);
        if path.is_file() {
            return Some(path);
        }
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let candidate = dir.join("triage-pty-shim.exe");
    if candidate.is_file() {
        return Some(candidate);
    }
    if let Some(parent) = dir.parent() {
        let candidate = parent.join("triage-pty-shim.exe");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

async fn connect_pipe(pipe_name: &str, timeout: Duration) -> Result<NamedPipeClient> {
    let full_path = format!(r"\\.\pipe\{pipe_name}");
    let deadline = Instant::now() + timeout;
    loop {
        match ClientOptions::new().open(&full_path) {
            Ok(client) => return Ok(client),
            Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                if Instant::now() >= deadline {
                    bail!("timed out waiting for shim pipe {full_path}");
                }
                let remaining = deadline
                    .saturating_duration_since(Instant::now())
                    .as_millis()
                    .clamp(1, 200) as u32;
                let _ = wait_named_pipe(&full_path, remaining);
            }
            Err(err) => {
                if Instant::now() >= deadline {
                    return Err(err)
                        .with_context(|| format!("connecting to shim pipe {full_path}"));
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        }
    }
}

fn connect_control_worker(
    pipe_name: &str,
    auth_token: [u8; 32],
    generation: u64,
) -> Result<(mpsc::Sender<ControlCmd>, AttachAck)> {
    let pipe_name = pipe_name.to_string();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (cmd_tx, cmd_rx) = mpsc::channel::<ControlCmd>();

    std::thread::Builder::new()
        .name(format!("triage-shim-ctrl-{generation}"))
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    let _ = ready_tx.send(Err(anyhow!("building shim ctrl runtime: {err}")));
                    return;
                }
            };
            rt.block_on(async move {
                let mut pipe = match connect_pipe(&pipe_name, SHIM_CONNECT_TIMEOUT).await {
                    Ok(p) => p,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                let header = AttachHeader {
                    auth_token,
                    generation,
                    role: AttachRole::Control,
                };
                if let Err(err) =
                    tokio::time::timeout(SHIM_CONNECT_TIMEOUT, write_json_frame(&mut pipe, &header))
                        .await
                        .map_err(|_| anyhow!("shim control attach write timed out"))
                        .and_then(|r| r.map_err(anyhow::Error::from))
                {
                    let _ = ready_tx.send(Err(err));
                    return;
                }
                let ack: AttachAck =
                    match tokio::time::timeout(SHIM_CONNECT_TIMEOUT, read_json_frame(&mut pipe))
                        .await
                    {
                        Ok(Ok(Some(ack))) => ack,
                        Ok(Ok(None)) => {
                            let _ =
                                ready_tx.send(Err(anyhow!("shim closed control pipe on attach")));
                            return;
                        }
                        Ok(Err(err)) => {
                            let _ = ready_tx.send(Err(err.into()));
                            return;
                        }
                        Err(_) => {
                            let _ =
                                ready_tx.send(Err(anyhow!("shim control attach ack timed out")));
                            return;
                        }
                    };
                if let AttachAck::Rejected { reason } = &ack {
                    let _ = ready_tx.send(Err(anyhow!("shim rejected control attach: {reason}")));
                    return;
                }
                let _ = ready_tx.send(Ok(ack));

                while let Ok(cmd) = cmd_rx.recv() {
                    match cmd {
                        ControlCmd::Shutdown => break,
                        ControlCmd::Request { req, timeout, resp } => {
                            let res = async {
                                let encoded = encode_control_request(&req)?;
                                tokio::time::timeout(timeout, write_frame(&mut pipe, &encoded))
                                    .await
                                    .map_err(|_| anyhow!("shim control write timed out"))??;
                                match tokio::time::timeout(timeout, read_json_frame(&mut pipe))
                                    .await
                                    .map_err(|_| anyhow!("shim control read timed out"))??
                                {
                                    Some(reply) => Ok(reply),
                                    None => Err(anyhow!("shim closed control pipe")),
                                }
                            }
                            .await;
                            let _ = resp.send(res);
                        }
                    }
                }
            });
        })
        .context("spawning shim control worker thread")?;

    let ack = ready_rx
        .recv_timeout(SHIM_CONNECT_TIMEOUT.saturating_add(Duration::from_secs(2)))
        .map_err(|_| anyhow!("shim control worker failed to initialize"))??;
    Ok((cmd_tx, ack))
}

fn is_shim_process_alive(
    shim_pid: u32,
    expected_identity: Option<HandoverProcessIdentity>,
) -> bool {
    let Some(current) = process_birth_identity(shim_pid) else {
        return false;
    };
    expected_identity.is_none_or(|expected| current == expected.started_at)
}

async fn send_output_event(
    out_tx: &mpsc::SyncSender<OutputEvent>,
    mut event: OutputEvent,
    stop_rx: &mut tokio::sync::watch::Receiver<bool>,
) -> bool {
    loop {
        if *stop_rx.borrow() {
            return false;
        }
        match out_tx.try_send(event) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Disconnected(_)) => return false,
            Err(mpsc::TrySendError::Full(returned)) => {
                event = returned;
                tokio::select! {
                    biased;
                    _ = stop_rx.wait_for(|&stopped| stopped) => return false,
                    _ = tokio::time::sleep(Duration::from_millis(5)) => {}
                }
            }
        }
    }
}

fn spawn_output_worker(
    pipe_name: String,
    auth_token: [u8; 32],
    generation: u64,
    resume: ResumeMode,
    handle: Arc<WindowsShimHandle>,
    out_tx: mpsc::SyncSender<OutputEvent>,
    stop: Arc<OutputStop>,
) -> Result<std::thread::JoinHandle<()>> {
    let (ready_tx, ready_rx) = mpsc::channel();
    let join_handle = std::thread::Builder::new()
        .name(format!("triage-shim-out-{generation}"))
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(err) => {
                    let _ = ready_tx.send(Err(anyhow!("building shim output runtime: {err}")));
                    return;
                }
            };
            rt.block_on(async move {
                let mut pipe = match connect_pipe(&pipe_name, SHIM_CONNECT_TIMEOUT).await {
                    Ok(p) => p,
                    Err(err) => {
                        let _ = ready_tx.send(Err(err));
                        return;
                    }
                };
                let header = AttachHeader {
                    auth_token,
                    generation,
                    role: AttachRole::Output { resume },
                };
                if let Err(err) =
                    tokio::time::timeout(SHIM_CONNECT_TIMEOUT, write_json_frame(&mut pipe, &header))
                        .await
                        .map_err(|_| anyhow!("shim output attach write timed out"))
                        .and_then(|r| r.map_err(anyhow::Error::from))
                {
                    let _ = ready_tx.send(Err(err));
                    return;
                }
                let ack: AttachAck =
                    match tokio::time::timeout(SHIM_CONNECT_TIMEOUT, read_json_frame(&mut pipe))
                        .await
                    {
                        Ok(Ok(Some(ack))) => ack,
                        Ok(Ok(None)) => {
                            let _ =
                                ready_tx.send(Err(anyhow!("shim closed output pipe on attach")));
                            return;
                        }
                        Ok(Err(err)) => {
                            let _ = ready_tx.send(Err(err.into()));
                            return;
                        }
                        Err(_) => {
                            let _ = ready_tx.send(Err(anyhow!("shim output attach ack timed out")));
                            return;
                        }
                    };
                if let AttachAck::Rejected { reason } = &ack {
                    let _ = ready_tx.send(Err(anyhow!("shim rejected output attach: {reason}")));
                    return;
                }
                let _ = ready_tx.send(Ok(()));

                let mut stop_rx = stop.subscribe();
                while !stop.is_stopped() {
                    let payload = tokio::select! {
                        biased;
                        _ = stop_rx.wait_for(|&stopped| stopped) => break,
                        res = read_frame(&mut pipe) => match res {
                            Ok(Some(bytes)) => bytes,
                            Ok(None) | Err(_) => break,
                        },
                    };
                    if stop.is_stopped() {
                        break;
                    }
                    let Ok(frame) = decode_output_frame(&payload) else {
                        break;
                    };
                    match frame {
                        OutputFrame::Data { end_offset, bytes } => {
                            if !send_output_event(
                                &out_tx,
                                OutputEvent::Data { end_offset, bytes },
                                &mut stop_rx,
                            )
                            .await
                            {
                                break;
                            }
                            handle
                                .received_offset
                                .fetch_max(end_offset, Ordering::Release);
                        }
                        OutputFrame::Gap {
                            dropped_bytes,
                            next_offset,
                        } => {
                            tracing::warn!(
                                child_pid = handle.child_pid,
                                dropped_bytes,
                                next_offset,
                                "shim output ring buffer dropped bytes while detached"
                            );
                            if !send_output_event(
                                &out_tx,
                                OutputEvent::Data {
                                    end_offset: next_offset,
                                    bytes: GAP_RESET_BYTES.to_vec(),
                                },
                                &mut stop_rx,
                            )
                            .await
                            {
                                break;
                            }
                            handle
                                .received_offset
                                .fetch_max(next_offset, Ordering::Release);
                        }
                        OutputFrame::Exited { code } => {
                            *handle.exited_code.lock().unwrap_or_else(|p| p.into_inner()) =
                                Some(code);
                            break;
                        }
                        OutputFrame::Superseded => break,
                    }
                }
            });
        })
        .context("spawning shim output worker thread")?;

    ready_rx
        .recv_timeout(SHIM_CONNECT_TIMEOUT.saturating_add(Duration::from_secs(2)))
        .map_err(|_| anyhow!("shim output worker failed to initialize"))??;
    Ok(join_handle)
}

enum OutputEvent {
    Data { end_offset: u64, bytes: Vec<u8> },
}

pub(crate) fn spawn_shim_pty(
    config: &SessionConfig,
    log_dir: Option<&Path>,
    env_set: Vec<(String, String)>,
    env_remove: Vec<String>,
) -> Result<SpawnedShim> {
    let shim_exe = locate_shim_binary()
        .ok_or_else(|| anyhow!("triage-pty-shim.exe not found next to triaged.exe"))?;

    let mut nonce = [0u8; 8];
    let mut auth_token = [0u8; 32];
    let mut rng = rand::thread_rng();
    rng.fill_bytes(&mut nonce);
    rng.fill_bytes(&mut auth_token);
    let session_tag = config
        .session_id
        .as_ref()
        .map(|s| s.as_str().to_string())
        .unwrap_or_else(|| "adhoc".to_string());
    let pipe_name = format!("triage-pty-{session_tag}-{}", hex::encode(nonce));

    let test_orphan_timeout_ms = std::env::var("TRIAGE_SHIM_TEST_ORPHAN_TIMEOUT_MS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .or(DEFAULT_TEST_ORPHAN_TIMEOUT_MS);

    let mut child_proc = Command::new(&shim_exe)
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("spawning {}", shim_exe.display()))?;

    let bootstrap = ShimBootstrap {
        pipe_name: pipe_name.clone(),
        auth_token,
        command: config.command.clone(),
        args: config.args.clone(),
        cwd: config.cwd.clone(),
        size: config.size.clone(),
        env_set,
        env_remove,
        log_dir: log_dir.map(Path::to_path_buf),
        test_orphan_timeout_ms,
    };

    if let Some(mut stdin) = child_proc.stdin.take() {
        serde_json::to_writer(&mut stdin, &bootstrap).context("serializing ShimBootstrap")?;
        writeln!(stdin)?;
        stdin.flush()?;
    }

    let stdout = child_proc
        .stdout
        .take()
        .ok_or_else(|| anyhow!("shim stdout pipe missing"))?;
    let (ready_tx, ready_rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("triage-shim-ready".into())
        .spawn(move || {
            let mut reader = io::BufReader::new(stdout);
            let mut line = String::new();
            let res = reader
                .read_line(&mut line)
                .map_err(anyhow::Error::from)
                .and_then(|_| {
                    serde_json::from_str::<ShimReady>(&line).context("parsing ShimReady")
                });
            let _ = ready_tx.send(res);
        })
        .context("spawning shim ready reader")?;

    let ready = match ready_rx.recv_timeout(SHIM_READY_TIMEOUT) {
        Ok(Ok(ready)) => ready,
        Ok(Err(err)) => {
            let _ = child_proc.kill();
            return Err(err);
        }
        Err(_) => {
            let _ = child_proc.kill();
            bail!("timed out waiting for triage-pty-shim readiness");
        }
    };

    let (shim_pid, child_pid, child_started_at, size) = match ready {
        ShimReady::Ok {
            shim_pid,
            child_pid,
            child_started_at,
            size,
        } => (shim_pid, child_pid, child_started_at, size),
        ShimReady::Err { message } => {
            let _ = child_proc.kill();
            bail!("triage-pty-shim failed to start: {message}");
        }
    };
    let shim_identity =
        process_birth_identity(shim_pid).map(|started_at| HandoverProcessIdentity {
            pid: shim_pid,
            started_at,
        });
    let process_identity = child_started_at.map(|started_at| HandoverProcessIdentity {
        pid: child_pid,
        started_at,
    });

    let generation = 1u64;
    let (ctrl_tx, _ack) = connect_control_worker(&pipe_name, auth_token, generation)?;
    let (out_tx, out_rx) = mpsc::sync_channel::<OutputEvent>(128);
    let output_stop = OutputStop::new();
    let handle = Arc::new(WindowsShimHandle {
        pipe_name: pipe_name.clone(),
        shim_pid,
        shim_identity,
        child_pid,
        auth_token: Mutex::new(auth_token),
        generation: AtomicU64::new(generation),
        last_output_offset: AtomicU64::new(0),
        received_offset: AtomicU64::new(0),
        exited_code: Mutex::new(None),
        ctrl_tx: Mutex::new(Some(ctrl_tx)),
        out_tx: Mutex::new(Some(out_tx.clone())),
        output_stop: Mutex::new(Arc::clone(&output_stop)),
        output_worker: Mutex::new(None),
        detached: AtomicBool::new(false),
    });

    let worker = spawn_output_worker(
        pipe_name,
        auth_token,
        generation,
        ResumeMode::FromOffset(0),
        Arc::clone(&handle),
        out_tx,
        output_stop,
    )?;
    *handle
        .output_worker
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some(worker);

    let master = Box::new(ShimMasterPty {
        handle: Arc::clone(&handle),
        size: Mutex::new(pty_size(&size)),
        reader_rx: Mutex::new(Some(out_rx)),
    });
    let reader = master.try_clone_reader()?;
    let writer = master.take_writer()?;
    let child = Box::new(ShimChild {
        handle: Arc::clone(&handle),
    });

    Ok(SpawnedShim {
        master,
        child,
        process_identity,
        reader,
        writer,
        size,
        handle,
    })
}

pub(crate) fn adopt_shim_pty(
    info: &WindowsShimHandover,
    resume: ResumeMode,
) -> Result<SpawnedShim> {
    if let Some(expected) = info.shim_identity {
        let current =
            process_birth_identity(expected.pid).map(|started_at| HandoverProcessIdentity {
                pid: expected.pid,
                started_at,
            });
        if current != Some(expected) {
            bail!(
                "shim pid {} no longer matches its recorded birth identity",
                expected.pid
            );
        }
    }

    let next_gen = info.generation.saturating_add(1);
    let (ctrl_tx, _ack) = connect_control_worker(&info.pipe_name, info.auth_token, next_gen)?;

    let (status_tx, status_rx) = mpsc::channel();
    ctrl_tx
        .send(ControlCmd::Request {
            req: ControlRequest::Status,
            timeout: SHIM_RPC_TIMEOUT,
            resp: status_tx,
        })
        .map_err(|_| anyhow!("shim control worker exited during adoption"))?;
    let status = status_rx
        .recv_timeout(SHIM_RPC_TIMEOUT.saturating_add(Duration::from_millis(250)))
        .map_err(|_| anyhow!("shim Status RPC timed out during adoption"))??;

    let (child_pid, exited, size) = match status {
        ControlResponse::Status {
            child_pid,
            exited,
            size,
            ..
        } => (child_pid, exited, size),
        ControlResponse::Err(msg) => bail!("shim Status failed: {msg}"),
        other => bail!("unexpected shim Status response: {other:?}"),
    };

    let initial_offset = match resume {
        ResumeMode::FromOffset(o) => o,
        ResumeMode::FromLastDetached | ResumeMode::FromLastDelivered => info.last_output_offset,
    };
    let (out_tx, out_rx) = mpsc::sync_channel::<OutputEvent>(128);
    let output_stop = OutputStop::new();
    let handle = Arc::new(WindowsShimHandle {
        pipe_name: info.pipe_name.clone(),
        shim_pid: info.shim_pid,
        shim_identity: info.shim_identity,
        child_pid,
        auth_token: Mutex::new(info.auth_token),
        generation: AtomicU64::new(next_gen),
        last_output_offset: AtomicU64::new(initial_offset),
        received_offset: AtomicU64::new(initial_offset),
        exited_code: Mutex::new(exited),
        ctrl_tx: Mutex::new(Some(ctrl_tx)),
        out_tx: Mutex::new(Some(out_tx.clone())),
        output_stop: Mutex::new(Arc::clone(&output_stop)),
        output_worker: Mutex::new(None),
        detached: AtomicBool::new(false),
    });

    let worker = spawn_output_worker(
        info.pipe_name.clone(),
        info.auth_token,
        next_gen,
        resume,
        Arc::clone(&handle),
        out_tx,
        output_stop,
    )?;
    *handle
        .output_worker
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some(worker);

    let process_identity =
        process_birth_identity(child_pid).map(|started_at| HandoverProcessIdentity {
            pid: child_pid,
            started_at,
        });

    let master = Box::new(ShimMasterPty {
        handle: Arc::clone(&handle),
        size: Mutex::new(pty_size(&size)),
        reader_rx: Mutex::new(Some(out_rx)),
    });
    let reader = master.try_clone_reader()?;
    let writer = master.take_writer()?;
    let child = Box::new(ShimChild {
        handle: Arc::clone(&handle),
    });

    Ok(SpawnedShim {
        master,
        child,
        process_identity,
        reader,
        writer,
        size,
        handle,
    })
}

fn pty_size(size: &SessionSize) -> PtySize {
    PtySize {
        rows: size.rows as u16,
        cols: size.cols as u16,
        pixel_width: size.pixel_width as u16,
        pixel_height: size.pixel_height as u16,
    }
}

/// `MasterPty` implementation backed by `triage-pty-shim.exe`.
///
/// `Drop` closes the daemon's pipe connections WITHOUT killing the shim or
/// child process, making `SessionActor::detach()` inherently safe.
struct ShimMasterPty {
    handle: Arc<WindowsShimHandle>,
    size: Mutex<PtySize>,
    reader_rx: Mutex<Option<mpsc::Receiver<OutputEvent>>>,
}

impl MasterPty for ShimMasterPty {
    fn resize(&self, size: PtySize) -> Result<()> {
        let resp = self.handle.send_control(
            ControlRequest::Resize {
                rows: size.rows,
                cols: size.cols,
            },
            SHIM_RPC_TIMEOUT,
        )?;
        match resp {
            ControlResponse::Ok => {
                *self.size.lock().unwrap_or_else(|p| p.into_inner()) = size;
                Ok(())
            }
            ControlResponse::Err(msg) => bail!("shim resize failed: {msg}"),
            other => bail!("unexpected shim resize response: {other:?}"),
        }
    }

    fn get_size(&self) -> Result<PtySize> {
        Ok(*self.size.lock().unwrap_or_else(|p| p.into_inner()))
    }

    fn try_clone_reader(&self) -> Result<Box<dyn Read + Send>> {
        let rx = self
            .reader_rx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
            .ok_or_else(|| anyhow!("ShimMasterPty reader already taken"))?;
        Ok(Box::new(ShimPtyReader {
            rx,
            handle: Arc::clone(&self.handle),
            pending: Vec::new(),
            pending_pos: 0,
            pending_end_offset: 0,
        }))
    }

    fn take_writer(&self) -> Result<Box<dyn Write + Send>> {
        Ok(Box::new(ShimPtyWriter {
            handle: Arc::clone(&self.handle),
        }))
    }
}

impl Drop for ShimMasterPty {
    fn drop(&mut self) {
        self.handle
            .output_stop
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .trigger();
        if let Some(tx) = self
            .handle
            .ctrl_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take()
        {
            let _ = tx.send(ControlCmd::Shutdown);
        }
        let _ = self
            .handle
            .out_tx
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .take();
    }
}

struct ShimPtyReader {
    rx: mpsc::Receiver<OutputEvent>,
    handle: Arc<WindowsShimHandle>,
    pending: Vec<u8>,
    pending_pos: usize,
    pending_end_offset: u64,
}

impl Read for ShimPtyReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        while self.pending_pos >= self.pending.len() {
            match self.rx.recv() {
                Ok(OutputEvent::Data { end_offset, bytes }) => {
                    if bytes.is_empty() {
                        continue;
                    }
                    self.pending = bytes;
                    self.pending_pos = 0;
                    self.pending_end_offset = end_offset;
                }
                Err(_) => return Ok(0),
            }
        }
        let available = self.pending.len() - self.pending_pos;
        let to_copy = available.min(buf.len());
        buf[..to_copy].copy_from_slice(&self.pending[self.pending_pos..self.pending_pos + to_copy]);
        self.pending_pos += to_copy;
        let remaining_after = self.pending.len() - self.pending_pos;
        let consumed_end = self
            .pending_end_offset
            .saturating_sub(remaining_after as u64);
        self.handle
            .last_output_offset
            .store(consumed_end, Ordering::Release);
        Ok(to_copy)
    }
}

struct ShimPtyWriter {
    handle: Arc<WindowsShimHandle>,
}

impl Write for ShimPtyWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        match self
            .handle
            .send_control(ControlRequest::Input(buf.to_vec()), SHIM_RPC_TIMEOUT)
        {
            Ok(ControlResponse::Ok) => Ok(buf.len()),
            Ok(ControlResponse::Err(msg)) => Err(io::Error::other(msg)),
            Ok(other) => Err(io::Error::other(format!(
                "unexpected shim input response: {other:?}"
            ))),
            Err(err) => Err(io::Error::other(err.to_string())),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
struct ShimChild {
    handle: Arc<WindowsShimHandle>,
}

impl std::fmt::Debug for ShimChild {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShimChild")
            .field("child_pid", &self.handle.child_pid)
            .field("shim_pid", &self.handle.shim_pid)
            .finish()
    }
}

impl ChildKiller for ShimChild {
    fn kill(&mut self) -> io::Result<()> {
        match self
            .handle
            .send_control(ControlRequest::Kill, SHIM_KILL_TIMEOUT)
        {
            Ok(ControlResponse::Ok) => Ok(()),
            Ok(ControlResponse::Err(msg)) => Err(io::Error::other(msg)),
            Ok(other) => Err(io::Error::other(format!(
                "unexpected shim kill response: {other:?}"
            ))),
            Err(err) => {
                // Shim may already be dead (check identity to avoid PID reuse).
                if !is_shim_process_alive(self.handle.shim_pid, self.handle.shim_identity) {
                    Ok(())
                } else {
                    Err(io::Error::other(err.to_string()))
                }
            }
        }
    }

    fn clone_killer(&self) -> Box<dyn ChildKiller + Send + Sync> {
        Box::new(self.clone())
    }
}

impl Child for ShimChild {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        if let Some(code) = *self
            .handle
            .exited_code
            .lock()
            .unwrap_or_else(|p| p.into_inner())
        {
            return Ok(Some(ExitStatus::with_exit_code(code)));
        }
        if !is_shim_process_alive(self.handle.shim_pid, self.handle.shim_identity) {
            *self
                .handle
                .exited_code
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some(1);
            return Ok(Some(ExitStatus::with_exit_code(1)));
        }
        if let Ok(ControlResponse::Status {
            exited: Some(code), ..
        }) = self
            .handle
            .send_control(ControlRequest::Status, SHIM_RPC_TIMEOUT)
        {
            *self
                .handle
                .exited_code
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some(code);
            return Ok(Some(ExitStatus::with_exit_code(code)));
        }
        Ok(None)
    }

    fn wait(&mut self) -> io::Result<ExitStatus> {
        loop {
            if let Some(status) = self.try_wait()? {
                return Ok(status);
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn process_id(&self) -> Option<u32> {
        Some(self.handle.child_pid)
    }

    fn as_raw_handle(&self) -> Option<std::os::windows::io::RawHandle> {
        None
    }
}
