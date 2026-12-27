//! Per-session Windows ConPTY shim binary (`triage-pty-shim.exe`).
//!
//! Owns a single ConPTY (`HPCON`) and its child process tree outside `triaged`
//! so `triaged.exe` can restart or crash without tearing down live sessions.

#[cfg(not(windows))]
fn main() {
    eprintln!("triage-pty-shim is only supported on Windows.");
    std::process::exit(1);
}

#[cfg(windows)]
#[path = "../pty_shim_proto.rs"]
#[allow(dead_code)]
mod pty_shim_proto;

#[cfg(windows)]
#[path = "../windows_security.rs"]
#[allow(unsafe_code, dead_code)]
mod windows_security;

#[cfg(windows)]
fn main() {
    if let Err(err) = windows_main::run() {
        windows_main::append_log(&format!("fatal: {err:#}"));
        std::process::exit(1);
    }
}

#[cfg(windows)]
mod windows_main {
    use std::io::{self, BufRead, Write};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock, mpsc};
    use std::time::{Duration, Instant};

    use anyhow::{Context, Result, anyhow};
    use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
    use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
    use tokio::sync::{Notify, watch};
    use triage_core::session::SessionSize;

    use crate::pty_shim_proto::{
        AttachAck, AttachHeader, AttachRole, ControlRequest, ControlResponse, OutputFrame,
        OutputRingBuffer, ResumeMode, RingRead, SHIM_DETACHED_BACKPRESSURE_GRACE,
        SHIM_POST_EXIT_GRACE, SHIM_RING_BUFFER_BYTES, ShimBootstrap, ShimReady, auth_token_eq,
        decode_control_request, encode_output_frame, read_frame, read_json_frame, write_frame,
        write_json_frame,
    };
    use crate::windows_security::{
        ChildProcessJob, create_owner_only_pipe_server, process_birth_identity,
    };

    const OUTPUT_CHUNK_MAX: usize = 64 * 1024;
    const READER_BUF_SIZE: usize = 16 * 1024;
    const WRITER_CHANNEL_CAPACITY: usize = 256;

    static LOG_PATH: OnceLock<PathBuf> = OnceLock::new();

    pub(super) fn append_log(message: &str) {
        let Some(path) = LOG_PATH.get() else {
            return;
        };
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let ts = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let _ = writeln!(file, "[{ts} pid={}] {message}", std::process::id());
        }
    }

    fn resolve_log_path(log_dir: Option<&PathBuf>) -> PathBuf {
        if let Some(dir) = log_dir {
            return dir.join("triage-pty-shim.log");
        }
        if let Some(local) = std::env::var_os("LOCALAPPDATA") {
            return PathBuf::from(local)
                .join("triage")
                .join("triage-pty-shim.log");
        }
        std::env::temp_dir().join("triage-pty-shim.log")
    }

    fn install_panic_hook(log_path: PathBuf) {
        let _ = LOG_PATH.set(log_path);
        std::panic::set_hook(Box::new(|info| {
            append_log(&format!("PANIC: {info}"));
        }));
    }

    fn pty_size(size: &SessionSize) -> PtySize {
        PtySize {
            rows: size.rows as u16,
            cols: size.cols as u16,
            pixel_width: size.pixel_width as u16,
            pixel_height: size.pixel_height as u16,
        }
    }

    struct RingState {
        ring: OutputRingBuffer,
        reader_eof: bool,
        exited: Option<u32>,
        output_attached: bool,
        detached_since: Option<Instant>,
        killing: bool,
    }

    struct AuthState {
        auth_token: [u8; 32],
        active_generation: u64,
        detached_offset: Option<u64>,
        size: SessionSize,
    }

    struct ShimState {
        child_pid: u32,
        ring: Mutex<RingState>,
        ring_cv: Condvar,
        output_notify: Notify,
        auth: Mutex<AuthState>,
        gen_tx: watch::Sender<u64>,
        active_control_id: AtomicU64,
        active_output_id: AtomicU64,
        delivered_offset: AtomicU64,
        delivered_exit: AtomicBool,
        killing: AtomicBool,
        last_detached_at: Mutex<Option<Instant>>,
        master: Mutex<Option<Box<dyn MasterPty + Send>>>,
        child_killer: Mutex<Option<Box<dyn ChildKiller + Send + Sync>>>,
        job: Mutex<Option<ChildProcessJob>>,
        writer_tx: mpsc::SyncSender<Vec<u8>>,
        shutdown_notify: Notify,
    }

    impl ShimState {
        fn begin_kill(&self) {
            if self.killing.swap(true, Ordering::AcqRel) {
                return;
            }
            {
                let mut ring = self.ring.lock().unwrap_or_else(|p| p.into_inner());
                ring.killing = true;
                self.ring_cv.notify_all();
            }
            if let Some(job) = self.job.lock().unwrap_or_else(|p| p.into_inner()).take() {
                if let Err(err) = job.terminate(1) {
                    append_log(&format!("job terminate failed: {err}"));
                }
                drop(job);
            }
            if let Some(mut killer) = self
                .child_killer
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .take()
            {
                let _ = killer.kill();
            }
            // Drop MasterPty on a dedicated thread so ClosePseudoConsole cannot
            // block the control handler while the reader thread drains to EOF.
            if let Some(master) = self.master.lock().unwrap_or_else(|p| p.into_inner()).take() {
                let _ = std::thread::Builder::new()
                    .name("triage-shim-master-drop".into())
                    .spawn(move || drop(master));
            }
            self.output_notify.notify_waiters();
        }
    }

    pub(super) fn run() -> Result<()> {
        // 1. Read bootstrap JSON line from stdin and immediately close stdin.
        let mut bootstrap_line = String::new();
        {
            let stdin = io::stdin();
            let mut handle = stdin.lock();
            handle
                .read_line(&mut bootstrap_line)
                .context("reading bootstrap line from stdin")?;
        }
        let bootstrap: ShimBootstrap =
            serde_json::from_str(&bootstrap_line).context("parsing ShimBootstrap JSON")?;

        install_panic_hook(resolve_log_path(bootstrap.log_dir.as_ref()));

        let pipe_path = format!(r"\\.\pipe\{}", bootstrap.pipe_name);
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .thread_name("triage-shim-rt")
            .build()
            .context("building shim Tokio runtime")?;

        let result = rt.block_on(run_async(bootstrap, pipe_path));
        if let Err(ref err) = result {
            let mut stdout = io::stdout().lock();
            let _ = serde_json::to_writer(
                &mut stdout,
                &ShimReady::Err {
                    message: format!("{err:#}"),
                },
            );
            let _ = writeln!(stdout);
            let _ = stdout.flush();
        }
        result
    }

    async fn run_async(bootstrap: ShimBootstrap, pipe_path: String) -> Result<()> {
        // 2. Bind first pipe instance before signaling readiness so the daemon
        // can connect immediately.
        let mut first_opts = ServerOptions::new();
        first_opts.first_pipe_instance(true);
        let initial_server = create_owner_only_pipe_server(&first_opts, &pipe_path)
            .with_context(|| format!("creating shim named pipe {pipe_path}"))?;

        // 3. Open ConPTY and spawn the session child process.
        let pty_system = native_pty_system();
        let pair = pty_system
            .openpty(pty_size(&bootstrap.size))
            .context("opening ConPTY")?;

        let mut cmd = CommandBuilder::new(&bootstrap.command);
        for arg in &bootstrap.args {
            cmd.arg(arg);
        }
        if let Some(cwd) = &bootstrap.cwd {
            cmd.cwd(cwd);
        }
        for key in &bootstrap.env_remove {
            cmd.env_remove(key);
        }
        for (key, value) in &bootstrap.env_set {
            cmd.env(key, value);
        }

        let mut child = pair
            .slave
            .spawn_command(cmd)
            .context("spawning ConPTY child")?;
        drop(pair.slave);

        let child_pid = child
            .process_id()
            .ok_or_else(|| anyhow!("ConPTY child has no process ID"))?;
        let child_started_at = process_birth_identity(child_pid);

        let job = match ChildProcessJob::new() {
            Ok(job) => {
                if let Err(err) = job.assign_pid(child_pid) {
                    append_log(&format!(
                        "assign child pid {child_pid} to job failed: {err}"
                    ));
                }
                Some(job)
            }
            Err(err) => {
                append_log(&format!("create job object failed: {err}"));
                None
            }
        };

        let pty_reader = pair
            .master
            .try_clone_reader()
            .context("cloning ConPTY reader")?;
        let mut pty_writer = pair.master.take_writer().context("taking ConPTY writer")?;
        let child_killer = child.clone_killer();

        let (writer_tx, writer_rx) = mpsc::sync_channel::<Vec<u8>>(WRITER_CHANNEL_CAPACITY);
        let (gen_tx, _) = watch::channel(0u64);

        let state = Arc::new(ShimState {
            child_pid,
            ring: Mutex::new(RingState {
                ring: OutputRingBuffer::new(SHIM_RING_BUFFER_BYTES),
                reader_eof: false,
                exited: None,
                output_attached: false,
                detached_since: Some(Instant::now()),
                killing: false,
            }),
            ring_cv: Condvar::new(),
            output_notify: Notify::new(),
            auth: Mutex::new(AuthState {
                auth_token: bootstrap.auth_token,
                active_generation: 0,
                detached_offset: None,
                size: bootstrap.size.clone(),
            }),
            gen_tx,
            active_control_id: AtomicU64::new(0),
            active_output_id: AtomicU64::new(0),
            delivered_offset: AtomicU64::new(0),
            delivered_exit: AtomicBool::new(false),
            killing: AtomicBool::new(false),
            last_detached_at: Mutex::new(Some(Instant::now())),
            master: Mutex::new(Some(pair.master)),
            child_killer: Mutex::new(Some(child_killer)),
            job: Mutex::new(job),
            writer_tx,
            shutdown_notify: Notify::new(),
        });

        // 4. Spawn dedicated PTY writer thread so a stalled child stdin never
        // blocks Detach / Status / RevokeHandover / Kill.
        std::thread::Builder::new()
            .name("triage-shim-pty-writer".into())
            .spawn(move || {
                while let Ok(bytes) = writer_rx.recv() {
                    if let Err(err) = pty_writer.write_all(&bytes) {
                        append_log(&format!("PTY write error: {err}"));
                        break;
                    }
                    let _ = pty_writer.flush();
                }
            })
            .context("spawning PTY writer thread")?;

        // 5. Spawn dedicated PTY reader thread that drains unconditionally on
        // kill and applies backpressure during the detached handover grace.
        let reader_state = Arc::clone(&state);
        std::thread::Builder::new()
            .name("triage-shim-pty-reader".into())
            .spawn(move || run_pty_reader(pty_reader, reader_state))
            .context("spawning PTY reader thread")?;

        // 6. Spawn dedicated child exit watcher thread.
        let exit_state = Arc::clone(&state);
        std::thread::Builder::new()
            .name("triage-shim-exit-watcher".into())
            .spawn(move || {
                let code = match child.wait() {
                    Ok(status) => status.exit_code(),
                    Err(err) => {
                        append_log(&format!("child.wait() error: {err}"));
                        1
                    }
                };
                {
                    let mut ring = exit_state.ring.lock().unwrap_or_else(|p| p.into_inner());
                    ring.exited = Some(code);
                    exit_state.ring_cv.notify_all();
                }
                exit_state.output_notify.notify_waiters();
                exit_state.shutdown_notify.notify_waiters();
            })
            .context("spawning child exit watcher thread")?;

        // 7. Signal readiness over stdout and close stdout.
        {
            let mut stdout = io::stdout().lock();
            serde_json::to_writer(
                &mut stdout,
                &ShimReady::Ok {
                    shim_pid: std::process::id(),
                    child_pid,
                    child_started_at,
                    size: bootstrap.size,
                },
            )
            .context("writing ShimReady")?;
            writeln!(stdout)?;
            stdout.flush()?;
        }

        // 8. Spawn lifecycle / exit watchdog.
        let watchdog_state = Arc::clone(&state);
        let orphan_timeout = bootstrap.test_orphan_timeout_ms.map(Duration::from_millis);
        tokio::spawn(async move {
            run_watchdog(watchdog_state, orphan_timeout).await;
        });

        // 9. Accept loop for Control and Output named-pipe connections.
        let mut next_server = initial_server;
        loop {
            tokio::select! {
                _ = state.shutdown_notify.notified() => {
                    if should_exit_now(&state) {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                        break;
                    }
                }
                res = next_server.connect() => {
                    match res {
                        Ok(()) => {
                            let connected = next_server;
                            match create_owner_only_pipe_server(&ServerOptions::new(), &pipe_path) {
                                Ok(server) => next_server = server,
                                Err(err) => {
                                    append_log(&format!("failed creating next pipe instance: {err}"));
                                    tokio::time::sleep(Duration::from_millis(25)).await;
                                    match create_owner_only_pipe_server(&ServerOptions::new(), &pipe_path) {
                                        Ok(server) => next_server = server,
                                        Err(err2) => {
                                            append_log(&format!("fatal pipe recreate failure: {err2}"));
                                            break;
                                        }
                                    }
                                }
                            }
                            let conn_state = Arc::clone(&state);
                            tokio::spawn(async move {
                                handle_connection(conn_state, connected).await;
                            });
                        }
                        Err(err) => {
                            append_log(&format!("pipe connect error: {err}"));
                            if should_exit_now(&state) {
                                break;
                            }
                        }
                    }
                }
            }
        }

        Ok(())
    }

    fn run_pty_reader(mut reader: Box<dyn io::Read + Send>, state: Arc<ShimState>) {
        let mut buf = vec![0u8; READER_BUF_SIZE];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let data = &buf[..n];
                    let mut ring = state.ring.lock().unwrap_or_else(|p| p.into_inner());
                    if ring.killing {
                        // Drain unconditionally so ClosePseudoConsole never deadlocks.
                        continue;
                    }
                    // Apply backpressure during detached handover grace so
                    // normal handovers drop zero bytes even under output flood.
                    while !ring.killing && !ring.output_attached && ring.ring.would_overflow(n) {
                        let Some(since) = ring.detached_since else {
                            break;
                        };
                        let elapsed = since.elapsed();
                        if elapsed >= SHIM_DETACHED_BACKPRESSURE_GRACE {
                            break;
                        }
                        let wait = SHIM_DETACHED_BACKPRESSURE_GRACE - elapsed;
                        let (guard, _) = state
                            .ring_cv
                            .wait_timeout(ring, wait)
                            .unwrap_or_else(|p| p.into_inner());
                        ring = guard;
                    }
                    if ring.killing {
                        continue;
                    }
                    ring.ring.push(data);
                    drop(ring);
                    state.output_notify.notify_waiters();
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
        {
            let mut ring = state.ring.lock().unwrap_or_else(|p| p.into_inner());
            ring.reader_eof = true;
            state.ring_cv.notify_all();
        }
        state.output_notify.notify_waiters();
        state.shutdown_notify.notify_waiters();
    }

    fn should_exit_now(state: &ShimState) -> bool {
        let ring = state.ring.lock().unwrap_or_else(|p| p.into_inner());
        if ring.exited.is_none() || !ring.reader_eof {
            return false;
        }
        if state.delivered_exit.load(Ordering::Acquire) {
            return true;
        }
        if ring.killing {
            return true;
        }
        false
    }

    async fn run_watchdog(state: Arc<ShimState>, orphan_timeout: Option<Duration>) {
        let mut exited_at: Option<Instant> = None;
        loop {
            tokio::select! {
                _ = state.shutdown_notify.notified() => {}
                _ = tokio::time::sleep(Duration::from_millis(250)) => {}
            }

            if should_exit_now(&state) {
                tokio::time::sleep(Duration::from_millis(100)).await;
                std::process::exit(0);
            }

            let (exited, reader_eof, attached) = {
                let ring = state.ring.lock().unwrap_or_else(|p| p.into_inner());
                (ring.exited.is_some(), ring.reader_eof, ring.output_attached)
            };

            if exited && reader_eof {
                let since = *exited_at.get_or_insert_with(Instant::now);
                if since.elapsed() >= SHIM_POST_EXIT_GRACE {
                    append_log("post-exit grace elapsed with no daemon; exiting");
                    std::process::exit(0);
                }
            }

            if let Some(limit) = orphan_timeout
                && !attached
            {
                let detached = *state
                    .last_detached_at
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                if let Some(since) = detached
                    && since.elapsed() >= limit
                {
                    append_log("test orphan timeout elapsed; terminating child and exiting");
                    state.begin_kill();
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    std::process::exit(0);
                }
            }
        }
    }

    async fn handle_connection(state: Arc<ShimState>, mut pipe: NamedPipeServer) {
        let header: AttachHeader =
            match tokio::time::timeout(Duration::from_secs(5), read_json_frame(&mut pipe)).await {
                Ok(Ok(Some(h))) => h,
                _ => return,
            };

        let mut control_id = None;
        let mut output_id = None;
        let ack = {
            let mut auth = state.auth.lock().unwrap_or_else(|p| p.into_inner());
            if !auth_token_eq(&auth.auth_token, &header.auth_token) {
                AttachAck::Rejected {
                    reason: "invalid auth token".to_string(),
                }
            } else {
                match header.role {
                    AttachRole::Control => {
                        if header.generation < auth.active_generation || header.generation == 0 {
                            AttachAck::Rejected {
                                reason: format!(
                                    "stale generation {} (active {})",
                                    header.generation, auth.active_generation
                                ),
                            }
                        } else {
                            if header.generation > auth.active_generation {
                                auth.active_generation = header.generation;
                                state.gen_tx.send_replace(header.generation);
                            }
                            control_id = Some(
                                state
                                    .active_control_id
                                    .fetch_add(1, Ordering::AcqRel)
                                    .wrapping_add(1),
                            );
                            let ring = state.ring.lock().unwrap_or_else(|p| p.into_inner());
                            AttachAck::Ok {
                                active_generation: auth.active_generation,
                                size: auth.size.clone(),
                                end_offset: ring.ring.end_offset(),
                                exited: ring.exited,
                            }
                        }
                    }
                    AttachRole::Output { .. } => {
                        if header.generation != auth.active_generation {
                            AttachAck::Rejected {
                                reason: format!(
                                    "output generation {} does not match active {}",
                                    header.generation, auth.active_generation
                                ),
                            }
                        } else {
                            output_id = Some(
                                state
                                    .active_output_id
                                    .fetch_add(1, Ordering::AcqRel)
                                    .wrapping_add(1),
                            );
                            let ring = state.ring.lock().unwrap_or_else(|p| p.into_inner());
                            AttachAck::Ok {
                                active_generation: auth.active_generation,
                                size: auth.size.clone(),
                                end_offset: ring.ring.end_offset(),
                                exited: ring.exited,
                            }
                        }
                    }
                }
            }
        };

        if write_json_frame(&mut pipe, &ack).await.is_err() {
            return;
        }
        if matches!(ack, AttachAck::Rejected { .. }) {
            return;
        }

        match header.role {
            AttachRole::Control => {
                let my_control_id = control_id.expect("control_id set on accepted Control attach");
                handle_control(state, pipe, header.generation, my_control_id).await;
            }
            AttachRole::Output { resume } => {
                let my_output_id = output_id.expect("output_id set on accepted Output attach");
                state.output_notify.notify_waiters();
                handle_output(state, pipe, header.generation, my_output_id, resume).await;
            }
        }
    }

    async fn handle_control(
        state: Arc<ShimState>,
        mut pipe: NamedPipeServer,
        my_gen: u64,
        my_control_id: u64,
    ) {
        let mut gen_rx = state.gen_tx.subscribe();
        loop {
            let payload = tokio::select! {
                res = read_frame(&mut pipe) => {
                    match res {
                        Ok(Some(bytes)) => bytes,
                        _ => break,
                    }
                }
                res = gen_rx.changed() => {
                    if res.is_err() || *gen_rx.borrow() != my_gen {
                        break;
                    }
                    continue;
                }
            };

            let req = match decode_control_request(&payload) {
                Ok(req) => req,
                Err(err) => {
                    let _ =
                        write_json_frame(&mut pipe, &ControlResponse::Err(err.to_string())).await;
                    continue;
                }
            };

            let resp = match req {
                ControlRequest::Input(bytes) => match state.writer_tx.try_send(bytes) {
                    Ok(()) => ControlResponse::Ok,
                    Err(mpsc::TrySendError::Full(_)) => {
                        ControlResponse::Err("PTY input queue full".to_string())
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => {
                        ControlResponse::Err("PTY writer closed".to_string())
                    }
                },
                ControlRequest::Resize { rows, cols } => {
                    let resize_res = {
                        let master_guard = state.master.lock().unwrap_or_else(|p| p.into_inner());
                        match master_guard.as_ref() {
                            Some(master) => master.resize(PtySize {
                                rows,
                                cols,
                                pixel_width: 0,
                                pixel_height: 0,
                            }),
                            None => Err(anyhow!("PTY master already closed")),
                        }
                    };
                    match resize_res {
                        Ok(()) => {
                            let mut auth = state.auth.lock().unwrap_or_else(|p| p.into_inner());
                            auth.size.rows = usize::from(rows);
                            auth.size.cols = usize::from(cols);
                            ControlResponse::Ok
                        }
                        Err(err) => ControlResponse::Err(err.to_string()),
                    }
                }
                ControlRequest::Status => {
                    let auth = state.auth.lock().unwrap_or_else(|p| p.into_inner());
                    let ring = state.ring.lock().unwrap_or_else(|p| p.into_inner());
                    ControlResponse::Status {
                        child_pid: state.child_pid,
                        exited: ring.exited,
                        size: auth.size.clone(),
                        end_offset: ring.ring.end_offset(),
                        delivered_offset: state.delivered_offset.load(Ordering::Acquire),
                        detached_offset: auth.detached_offset,
                        generation: auth.active_generation,
                    }
                }
                ControlRequest::Detach { acked_offset } => {
                    {
                        let mut auth = state.auth.lock().unwrap_or_else(|p| p.into_inner());
                        auth.detached_offset = Some(acked_offset);
                    }
                    {
                        let mut ring = state.ring.lock().unwrap_or_else(|p| p.into_inner());
                        ring.output_attached = false;
                        ring.detached_since = Some(Instant::now());
                    }
                    *state
                        .last_detached_at
                        .lock()
                        .unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
                    let _ = write_json_frame(&mut pipe, &ControlResponse::Ok).await;
                    state.output_notify.notify_waiters();
                    break;
                }
                ControlRequest::RevokeHandover {
                    new_auth_token,
                    new_generation,
                } => {
                    let accepted = {
                        let mut auth = state.auth.lock().unwrap_or_else(|p| p.into_inner());
                        if new_generation <= auth.active_generation {
                            false
                        } else {
                            auth.auth_token = new_auth_token;
                            auth.active_generation = new_generation;
                            state.gen_tx.send_replace(new_generation);
                            true
                        }
                    };
                    if !accepted {
                        ControlResponse::Err("new_generation must advance".to_string())
                    } else {
                        let _ = write_json_frame(&mut pipe, &ControlResponse::Ok).await;
                        break;
                    }
                }
                ControlRequest::Kill => {
                    let _ = write_json_frame(&mut pipe, &ControlResponse::Ok).await;
                    let _ = tokio::io::AsyncWriteExt::flush(&mut pipe).await;
                    state.begin_kill();
                    state.shutdown_notify.notify_waiters();
                    break;
                }
            };

            if write_json_frame(&mut pipe, &resp).await.is_err() {
                break;
            }
        }

        // If the active Control pipe closes abruptly (daemon crash or test exit)
        // without Detach/Kill/RevokeHandover, mark the shim detached so an idle
        // shell still starts the orphan watchdog and lets handle_output unwind.
        if *gen_rx.borrow() == my_gen
            && state.active_control_id.load(Ordering::Acquire) == my_control_id
        {
            let now = Instant::now();
            {
                let mut ring = state.ring.lock().unwrap_or_else(|p| p.into_inner());
                ring.output_attached = false;
                ring.detached_since.get_or_insert(now);
            }
            state
                .last_detached_at
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get_or_insert(now);
            state.output_notify.notify_waiters();
        }
    }

    async fn handle_output(
        state: Arc<ShimState>,
        mut pipe: NamedPipeServer,
        my_gen: u64,
        my_output_id: u64,
        resume: ResumeMode,
    ) {
        let mut cursor = {
            let auth = state.auth.lock().unwrap_or_else(|p| p.into_inner());
            match resume {
                ResumeMode::FromOffset(offset) => offset,
                ResumeMode::FromLastDetached => auth
                    .detached_offset
                    .unwrap_or_else(|| state.delivered_offset.load(Ordering::Acquire)),
                ResumeMode::FromLastDelivered => state.delivered_offset.load(Ordering::Acquire),
            }
        };

        {
            let mut ring = state.ring.lock().unwrap_or_else(|p| p.into_inner());
            ring.output_attached = true;
            ring.detached_since = None;
            state.ring_cv.notify_all();
        }
        *state
            .last_detached_at
            .lock()
            .unwrap_or_else(|p| p.into_inner()) = None;

        fn is_output_superseded(
            gen_rx: &watch::Receiver<u64>,
            my_gen: u64,
            state: &ShimState,
            my_output_id: u64,
        ) -> bool {
            *gen_rx.borrow() != my_gen
                || state.active_output_id.load(Ordering::Acquire) != my_output_id
        }

        let mut gen_rx = state.gen_tx.subscribe();
        loop {
            if is_output_superseded(&gen_rx, my_gen, &state, my_output_id) {
                let frame = encode_output_frame(&OutputFrame::Superseded);
                let _ = write_frame(&mut pipe, &frame).await;
                break;
            }

            let (next_frame, finished) = {
                let ring = state.ring.lock().unwrap_or_else(|p| p.into_inner());
                if !ring.output_attached {
                    break;
                }
                match ring.ring.read_from(cursor, OUTPUT_CHUNK_MAX) {
                    RingRead::Data { bytes, end_offset } => (
                        Some((OutputFrame::Data { end_offset, bytes }, Some(end_offset))),
                        false,
                    ),
                    RingRead::Gap {
                        dropped_bytes,
                        next_offset,
                    } => (
                        Some((
                            OutputFrame::Gap {
                                dropped_bytes,
                                next_offset,
                            },
                            Some(next_offset),
                        )),
                        false,
                    ),
                    RingRead::Empty => {
                        if ring.reader_eof {
                            if let Some(code) = ring.exited {
                                (Some((OutputFrame::Exited { code }, None)), true)
                            } else {
                                (None, false)
                            }
                        } else {
                            (None, false)
                        }
                    }
                }
            };

            if let Some((frame, new_cursor)) = next_frame {
                let encoded = encode_output_frame(&frame);
                if write_frame(&mut pipe, &encoded).await.is_err() {
                    break;
                }
                if let Some(offset) = new_cursor {
                    cursor = offset;
                    state.delivered_offset.store(offset, Ordering::Release);
                }
                if finished {
                    state.delivered_exit.store(true, Ordering::Release);
                    state.shutdown_notify.notify_waiters();
                    break;
                }
                continue;
            }

            tokio::select! {
                _ = state.output_notify.notified() => {}
                res = gen_rx.changed() => {
                    if res.is_err() || is_output_superseded(&gen_rx, my_gen, &state, my_output_id) {
                        let frame = encode_output_frame(&OutputFrame::Superseded);
                        let _ = write_frame(&mut pipe, &frame).await;
                        break;
                    }
                }
                _ = tokio::time::sleep(Duration::from_millis(200)) => {}
            }
        }

        // Only clear output_attached if we are still the active generation and output connection.
        let mut ring = state.ring.lock().unwrap_or_else(|p| p.into_inner());
        if !is_output_superseded(&gen_rx, my_gen, &state, my_output_id) {
            ring.output_attached = false;
            ring.detached_since = Some(Instant::now());
            *state
                .last_detached_at
                .lock()
                .unwrap_or_else(|p| p.into_inner()) = Some(Instant::now());
        }
    }
}
