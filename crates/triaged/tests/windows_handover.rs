#![cfg(windows)]

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rand::RngCore;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::ClientOptions;
use triage_core::session::{
    ClientId, InputControllerKind, InputLeaseRequest, SessionApi, SessionSize, StartSessionRequest,
    WriteInputRequest,
};
use triaged::handover::HandoverState;
use triaged::ipc::IpcClient;

#[path = "../src/pty_shim_proto.rs"]
#[allow(dead_code)]
mod pty_shim_proto;

use pty_shim_proto::{AttachAck, AttachHeader, AttachRole, read_json_frame, write_json_frame};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

struct DaemonGuard {
    child: Child,
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn unique_tag(label: &str) -> String {
    let mut nonce = [0u8; 4];
    rand::thread_rng().fill_bytes(&mut nonce);
    format!("{label}-{}-{}", std::process::id(), hex::encode(nonce))
}

fn temp_home(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("triage-win-handover-{tag}"));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn reserve_free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap().port()
}

fn write_config(home: &Path, port: u16) {
    let cfg_dir = home.join(".config").join("triage");
    std::fs::create_dir_all(&cfg_dir).unwrap();
    let cfg = format!(
        "[remote]\nbind = \"127.0.0.1:{port}\"\nrequire_pairing = true\n\n[summarizer]\nenabled = false\n\n[update]\ncheck = false\n"
    );
    triage_core::config::Config::from_toml_str(&cfg).expect("test config must be valid TOML");
    std::fs::write(cfg_dir.join("config.toml"), cfg).unwrap();
}

fn spawn_daemon(home: &Path, username: &str) -> DaemonGuard {
    let exe = env!("CARGO_BIN_EXE_triaged");
    let child = Command::new(exe)
        .creation_flags(CREATE_NO_WINDOW)
        .env("USERNAME", username)
        .env("HOME", home)
        .env("USERPROFILE", home)
        .env("LOCALAPPDATA", home.join("AppData").join("Local"))
        .env("TRIAGE_SHIM_TEST_ORPHAN_TIMEOUT_MS", "60000")
        .env("TRIAGE_NO_RESCUE", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn triaged.exe");
    DaemonGuard { child }
}

fn wait_for_daemon_token(
    client: &IpcClient,
    not_equal: Option<[u8; 16]>,
    timeout: Duration,
) -> [u8; 16] {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok((_, token)) = client.daemon_identity()
            && not_equal.is_none_or(|old| old != token)
        {
            return token;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for triaged daemon identity");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_for_output_contains(
    client: &IpcClient,
    session_id: &triage_core::session::SessionId,
    needle: &str,
    timeout: Duration,
) {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(snap) = client.snapshot_session(session_id.clone()) {
            let text = snap.visible_rows.join("\n");
            if text.contains(needle) {
                return;
            }
        }
        if Instant::now() >= deadline {
            let snap = client.snapshot_session(session_id.clone()).ok();
            panic!(
                "timed out waiting for {needle:?}; snapshot: {:?}",
                snap.map(|s| s.visible_rows)
            );
        }
        std::thread::sleep(Duration::from_millis(150));
    }
}

#[test]
fn windows_two_daemon_handover_and_crash_reattach() {
    let tag = unique_tag("e2e");
    let username = format!("triage_test_{tag}");
    let pipe_path = PathBuf::from(format!("triage-{username}"));
    let client = IpcClient::new(pipe_path);
    let home = temp_home(&tag);
    let port = reserve_free_port();
    write_config(&home, port);

    // 1. Start daemon A and create a live cmd.exe session.
    let mut daemon_a = spawn_daemon(&home, &username);
    let token_a = wait_for_daemon_token(&client, None, Duration::from_secs(20));
    let session_id = client
        .start_session(StartSessionRequest {
            command: "cmd.exe".to_string(),
            args: vec!["/Q".to_string(), "/K".to_string()],
            cwd: None,
            size: SessionSize {
                rows: 30,
                cols: 100,
                ..SessionSize::default()
            },
            parent_session_id: None,
            outlive_parent: false,
        })
        .expect("start_session on daemon A");
    let cid = ClientId::new("test-client").unwrap();
    client
        .acquire_input_lease(InputLeaseRequest {
            session_id: session_id.clone(),
            client_id: cid.clone(),
            kind: InputControllerKind::Interactive,
        })
        .expect("acquire_input_lease on daemon A");
    client
        .write_input(WriteInputRequest {
            session_id: session_id.clone(),
            client_id: cid.clone(),
            bytes: b"set TRIAGE_HANDOVER_VAR=survived_99\r\necho DAEMON_A_OK\r\n".to_vec(),
        })
        .unwrap();
    wait_for_output_contains(&client, &session_id, "DAEMON_A_OK", Duration::from_secs(10));

    // 2. Start daemon B to perform zero-downtime handover from daemon A.
    let mut daemon_b = spawn_daemon(&home, &username);
    let token_b = wait_for_daemon_token(&client, Some(token_a), Duration::from_secs(30));
    assert_ne!(token_a, token_b);

    // Daemon A should exit cleanly.
    let exit_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = daemon_a.child.try_wait().unwrap() {
            assert!(status.success(), "daemon A exited with {status}");
            break;
        }
        if Instant::now() >= exit_deadline {
            panic!("daemon A did not exit after handover");
        }
        std::thread::sleep(Duration::from_millis(50));
    }

    // Verify shell state survived handover on daemon B.
    client
        .write_input(WriteInputRequest {
            session_id: session_id.clone(),
            client_id: cid.clone(),
            bytes: b"echo CHECK=%TRIAGE_HANDOVER_VAR%\r\n".to_vec(),
        })
        .unwrap();
    wait_for_output_contains(
        &client,
        &session_id,
        "CHECK=survived_99",
        Duration::from_secs(10),
    );

    // Verify HTTP/WS port is reachable (duplicated via WSADuplicateSocketW or bound cleanly).
    std::net::TcpStream::connect_timeout(
        &format!("127.0.0.1:{port}").parse().unwrap(),
        Duration::from_secs(5),
    )
    .expect("HTTP/WS listener should be reachable on daemon B");

    // 3. Force-kill daemon B and verify cold-start crash-reattach via live-shims.json.
    let _ = daemon_b.child.kill();
    let _ = daemon_b.child.wait();

    let mut daemon_c = spawn_daemon(&home, &username);
    let _token_c = wait_for_daemon_token(&client, Some(token_b), Duration::from_secs(20));
    // Leases are in-memory and not persisted across an unexpected daemon crash,
    // so re-acquire after crash-reattach on daemon C.
    client
        .acquire_input_lease(InputLeaseRequest {
            session_id: session_id.clone(),
            client_id: cid.clone(),
            kind: InputControllerKind::Interactive,
        })
        .expect("acquire_input_lease after crash-reattach on daemon C");
    client
        .write_input(WriteInputRequest {
            session_id: session_id.clone(),
            client_id: cid.clone(),
            bytes: b"echo CRASH=%TRIAGE_HANDOVER_VAR%\r\n".to_vec(),
        })
        .unwrap();
    wait_for_output_contains(
        &client,
        &session_id,
        "CRASH=survived_99",
        Duration::from_secs(10),
    );

    // 4. Graceful shutdown terminates daemon C and reaps shim cleanly.
    let _ = client.shutdown_daemon();
    let _ = daemon_c.child.wait();
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn windows_aborted_handover_revokes_phase1_token_and_keeps_serving() {
    let tag = unique_tag("abort");
    let username = format!("triage_test_{tag}");
    let pipe_path = PathBuf::from(format!("triage-{username}"));
    let full_pipe = format!(r"\\.\pipe\triage-{username}");
    let client = IpcClient::new(pipe_path);
    let home = temp_home(&tag);
    let port = reserve_free_port();
    write_config(&home, port);

    let mut daemon = spawn_daemon(&home, &username);
    let token = wait_for_daemon_token(&client, None, Duration::from_secs(20));
    let session_id = client
        .start_session(StartSessionRequest {
            command: "cmd.exe".to_string(),
            args: vec!["/Q".to_string(), "/K".to_string()],
            cwd: None,
            size: SessionSize {
                rows: 30,
                cols: 100,
                ..SessionSize::default()
            },
            parent_session_id: None,
            outlive_parent: false,
        })
        .expect("start_session");
    let cid = ClientId::new("abort-client").unwrap();
    client
        .acquire_input_lease(InputLeaseRequest {
            session_id: session_id.clone(),
            client_id: cid.clone(),
            kind: InputControllerKind::Interactive,
        })
        .expect("acquire_input_lease");
    client
        .write_input(WriteInputRequest {
            session_id: session_id.clone(),
            client_id: cid.clone(),
            bytes: b"set TRIAGE_ABORT_VAR=still_here\r\necho BEFORE_ABORT\r\n".to_vec(),
        })
        .unwrap();
    wait_for_output_contains(
        &client,
        &session_id,
        "BEFORE_ABORT",
        Duration::from_secs(10),
    );

    // Send HandoverV2, read Phase-1 HandoverState, then drop without sending 0x01.
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let stale_shim = rt.block_on(async {
        let mut pipe = ClientOptions::new()
            .open(&full_pipe)
            .expect("open control pipe for HandoverV2");
        pipe.write_all(b"\"HandoverV2\"\n").await.unwrap();
        pipe.flush().await.unwrap();

        let mut len_buf = [0u8; 4];
        tokio::time::timeout(Duration::from_secs(10), pipe.read_exact(&mut len_buf))
            .await
            .expect("read Phase-1 length timeout")
            .expect("read Phase-1 length");
        let len = u32::from_be_bytes(len_buf) as usize;
        let mut payload = vec![0u8; len];
        tokio::time::timeout(Duration::from_secs(10), pipe.read_exact(&mut payload))
            .await
            .expect("read Phase-1 payload timeout")
            .expect("read Phase-1 payload");

        let json: serde_json::Value = serde_json::from_slice(&payload).unwrap();
        let state: HandoverState =
            serde_json::from_value(json["Ok"]["HandoverState"].clone()).expect("HandoverState");
        let shim = state
            .sessions
            .iter()
            .find(|s| s.id == session_id)
            .and_then(|s| s.windows_shim.clone())
            .expect("windows_shim in Phase-1 state");
        drop(pipe);
        // Let the current_thread runtime drain mio's cancelled read completion
        // so CloseHandle fires immediately, then give the daemon time to finish
        // its RevokeHandover RPC before we probe with the stale Phase-1 token
        // (probing immediately with generation+1 advances active_generation ahead
        // of the daemon).
        tokio::time::sleep(Duration::from_millis(500)).await;
        shim
    });

    // Wait until the daemon has revoked the aborted handover token on the shim.
    let revoke_deadline = Instant::now() + Duration::from_secs(10);
    let mut rejected = false;
    while Instant::now() < revoke_deadline {
        let res = rt.block_on(async {
            let shim_pipe = format!(r"\\.\pipe\{}", stale_shim.pipe_name);
            let mut pipe = ClientOptions::new().open(&shim_pipe).ok()?;
            let header = AttachHeader {
                auth_token: stale_shim.auth_token,
                generation: stale_shim.generation.saturating_add(1),
                role: AttachRole::Control,
            };
            write_json_frame(&mut pipe, &header).await.ok()?;
            read_json_frame::<_, AttachAck>(&mut pipe).await.ok()?
        });
        if matches!(res, Some(AttachAck::Rejected { .. })) {
            rejected = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    assert!(
        rejected,
        "stale Phase-1 shim token must be rejected after aborted handover"
    );

    // Daemon must still be the same instance and keep serving the live session.
    assert_eq!(client.daemon_identity().unwrap().1, token);
    client
        .write_input(WriteInputRequest {
            session_id: session_id.clone(),
            client_id: cid.clone(),
            bytes: b"echo AFTER=%TRIAGE_ABORT_VAR%\r\n".to_vec(),
        })
        .unwrap();
    wait_for_output_contains(
        &client,
        &session_id,
        "AFTER=still_here",
        Duration::from_secs(10),
    );

    let _ = client.shutdown_daemon();
    let _ = daemon.child.wait();
    let _ = std::fs::remove_dir_all(&home);
}
