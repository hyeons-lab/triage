#![cfg(windows)]

use std::io::{BufRead, BufReader, Write};
use std::os::windows::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use rand::RngCore;
use tokio::net::windows::named_pipe::ClientOptions;
use triage_core::session::SessionSize;

#[path = "../src/pty_shim_proto.rs"]
#[allow(dead_code)]
mod pty_shim_proto;

use pty_shim_proto::{
    AttachAck, AttachHeader, AttachRole, ControlRequest, ControlResponse, OutputFrame, ResumeMode,
    ShimBootstrap, ShimReady, decode_output_frame, encode_control_request, read_frame,
    read_json_frame, write_frame, write_json_frame,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

struct ShimProcessGuard {
    child: Child,
}

impl Drop for ShimProcessGuard {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn unique_pipe_name(label: &str) -> String {
    let mut nonce = [0u8; 6];
    rand::thread_rng().fill_bytes(&mut nonce);
    format!(
        "triage-shim-test-{label}-{}-{}",
        std::process::id(),
        hex::encode(nonce)
    )
}

fn spawn_test_shim(
    pipe_name: &str,
    auth_token: [u8; 32],
    log_dir: &std::path::Path,
    orphan_timeout_ms: Option<u64>,
) -> (ShimProcessGuard, ShimReady) {
    let exe = env!("CARGO_BIN_EXE_triage-pty-shim");
    let mut child = Command::new(exe)
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn triage-pty-shim.exe");

    let bootstrap = ShimBootstrap {
        pipe_name: pipe_name.to_string(),
        auth_token,
        command: "cmd.exe".to_string(),
        args: vec!["/Q".to_string(), "/K".to_string()],
        cwd: None,
        size: SessionSize {
            rows: 30,
            cols: 100,
            ..SessionSize::default()
        },
        env_set: vec![],
        env_remove: vec![],
        log_dir: Some(log_dir.to_path_buf()),
        test_orphan_timeout_ms: orphan_timeout_ms,
    };

    {
        let mut stdin = child.stdin.take().expect("stdin");
        serde_json::to_writer(&mut stdin, &bootstrap).expect("write bootstrap");
        writeln!(stdin).expect("newline");
        stdin.flush().expect("flush");
    }

    let stdout = child.stdout.take().expect("stdout");
    let mut line = String::new();
    BufReader::new(stdout)
        .read_line(&mut line)
        .expect("read ShimReady");
    let ready: ShimReady = serde_json::from_str(&line).expect("parse ShimReady");
    (ShimProcessGuard { child }, ready)
}

async fn connect_role(
    pipe_name: &str,
    auth_token: [u8; 32],
    generation: u64,
    role: AttachRole,
) -> (tokio::net::windows::named_pipe::NamedPipeClient, AttachAck) {
    let full = format!(r"\\.\pipe\{pipe_name}");
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut pipe = loop {
        match ClientOptions::new().open(&full) {
            Ok(p) => break p,
            Err(_) if Instant::now() < deadline => {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            Err(err) => panic!("failed connecting to shim pipe {full}: {err}"),
        }
    };
    let header = AttachHeader {
        auth_token,
        generation,
        role,
    };
    write_json_frame(&mut pipe, &header).await.unwrap();
    let ack: AttachAck = read_json_frame(&mut pipe).await.unwrap().unwrap();
    (pipe, ack)
}

async fn send_ctrl(
    pipe: &mut tokio::net::windows::named_pipe::NamedPipeClient,
    req: &ControlRequest,
) -> ControlResponse {
    let enc = encode_control_request(req).unwrap();
    write_frame(pipe, &enc).await.unwrap();
    read_json_frame(pipe).await.unwrap().unwrap()
}

async fn read_until_contains(
    ctrl: &mut tokio::net::windows::named_pipe::NamedPipeClient,
    out: &mut tokio::net::windows::named_pipe::NamedPipeClient,
    needle: &str,
    timeout: Duration,
    cursor: &mut u64,
    accumulated: &mut Vec<u8>,
) -> String {
    let deadline = Instant::now() + timeout;
    loop {
        let lossy = String::from_utf8_lossy(accumulated).into_owned();
        if lossy.contains(needle) {
            return lossy;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            panic!(
                "timed out waiting for {needle:?}; output bytes so far ({}): {:?}",
                accumulated.len(),
                String::from_utf8_lossy(accumulated)
            );
        }
        let payload = tokio::time::timeout(rem, read_frame(out))
            .await
            .unwrap_or_else(|_| {
                panic!(
                    "timed out reading output for {needle:?}; output bytes so far ({}): {:?}",
                    accumulated.len(),
                    String::from_utf8_lossy(accumulated)
                )
            })
            .expect("read output frame")
            .expect("unexpected EOF reading output frame");
        match decode_output_frame(&payload).unwrap() {
            OutputFrame::Data { end_offset, bytes } => {
                *cursor = end_offset;
                if bytes.windows(4).any(|w| w == b"\x1b[6n") {
                    let _ = send_ctrl(ctrl, &ControlRequest::Input(b"\x1b[1;1R".to_vec())).await;
                }
                accumulated.extend_from_slice(&bytes);
            }
            OutputFrame::Gap { next_offset, .. } => {
                *cursor = next_offset;
            }
            OutputFrame::Exited { code } => {
                panic!(
                    "shim exited unexpectedly with code {code} while waiting for {needle:?}; output:\n{}",
                    String::from_utf8_lossy(accumulated)
                );
            }
            OutputFrame::Superseded => panic!("output superseded unexpectedly"),
        }
    }
}

#[test]
fn shim_detach_replay_revoke_and_kill_lifecycle() {
    let log_dir = std::env::temp_dir().join(format!(
        "triage-shim-int-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::create_dir_all(&log_dir);
    let pipe_name = unique_pipe_name("lifecycle");
    let mut token = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut token);

    let (mut guard, ready) = spawn_test_shim(&pipe_name, token, &log_dir, Some(30_000));
    let ShimReady::Ok { shim_pid, .. } = ready else {
        panic!("expected ShimReady::Ok, got {ready:?}");
    };
    assert_eq!(shim_pid, guard.child.id());

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (mut ctrl1, ack) = connect_role(&pipe_name, token, 1, AttachRole::Control).await;
        assert!(matches!(ack, AttachAck::Ok { .. }));
        let (mut out1, ack_out) = connect_role(
            &pipe_name,
            token,
            1,
            AttachRole::Output {
                resume: ResumeMode::FromOffset(0),
            },
        )
        .await;
        assert!(matches!(ack_out, AttachAck::Ok { .. }));

        // Set a shell env var and verify output.
        assert_eq!(
            send_ctrl(
                &mut ctrl1,
                &ControlRequest::Input(
                    b"set TRIAGE_TEST_VAR=alive_42\r\necho READY_ONE\r\n".to_vec()
                ),
            )
            .await,
            ControlResponse::Ok
        );
        let mut cursor = 0u64;
        let mut buf = Vec::new();
        read_until_contains(
            &mut ctrl1,
            &mut out1,
            "READY_ONE",
            Duration::from_secs(10),
            &mut cursor,
            &mut buf,
        )
        .await;

        // Resize should succeed.
        assert_eq!(
            send_ctrl(
                &mut ctrl1,
                &ControlRequest::Resize {
                    rows: 40,
                    cols: 120
                }
            )
            .await,
            ControlResponse::Ok
        );

        // Emit output that arrives while detached.
        let det_offset = cursor;
        assert_eq!(
            send_ctrl(
                &mut ctrl1,
                &ControlRequest::Detach {
                    acked_offset: det_offset
                }
            )
            .await,
            ControlResponse::Ok
        );
        drop(out1);
        drop(ctrl1);

        // Reconnect at generation 2, emit a marker, and verify preserved env var.
        let (mut ctrl2, ack2) = connect_role(&pipe_name, token, 2, AttachRole::Control).await;
        assert!(matches!(ack2, AttachAck::Ok { .. }));
        let (mut out2, ack_out2) = connect_role(
            &pipe_name,
            token,
            2,
            AttachRole::Output {
                resume: ResumeMode::FromOffset(det_offset),
            },
        )
        .await;
        assert!(matches!(ack_out2, AttachAck::Ok { .. }));

        assert_eq!(
            send_ctrl(
                &mut ctrl2,
                &ControlRequest::Input(b"echo VAR=%TRIAGE_TEST_VAR%\r\n".to_vec()),
            )
            .await,
            ControlResponse::Ok
        );
        let mut replayed = Vec::new();
        read_until_contains(
            &mut ctrl2,
            &mut out2,
            "VAR=alive_42",
            Duration::from_secs(10),
            &mut cursor,
            &mut replayed,
        )
        .await;

        // RevokeHandover rotates auth token and bumps generation.
        let mut new_token = [0u8; 32];
        rand::thread_rng().fill_bytes(&mut new_token);
        assert_eq!(
            send_ctrl(
                &mut ctrl2,
                &ControlRequest::RevokeHandover {
                    new_auth_token: new_token,
                    new_generation: 3,
                },
            )
            .await,
            ControlResponse::Ok
        );
        drop(ctrl2);
        drop(out2);

        // Old token must be rejected.
        let (_, bad_ack) = connect_role(&pipe_name, token, 4, AttachRole::Control).await;
        assert!(matches!(bad_ack, AttachAck::Rejected { .. }));

        // New token attaches and kills cleanly.
        let (mut ctrl3, ok_ack) = connect_role(&pipe_name, new_token, 3, AttachRole::Control).await;
        assert!(matches!(ok_ack, AttachAck::Ok { .. }));
        assert_eq!(
            send_ctrl(&mut ctrl3, &ControlRequest::Kill).await,
            ControlResponse::Ok
        );
        drop(ctrl3);
    });

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = guard.child.try_wait().unwrap() {
            assert!(status.success(), "shim exited with {status}");
            break;
        }
        if Instant::now() >= deadline {
            panic!("shim did not exit promptly after Kill");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_dir_all(&log_dir);
}

#[test]
fn shim_orphan_timeout_exits_when_idle_after_abrupt_control_disconnect() {
    let log_dir = std::env::temp_dir().join(format!(
        "triage-shim-orphan-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::create_dir_all(&log_dir);
    let pipe_name = unique_pipe_name("orphan");
    let mut token = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut token);

    let (mut guard, ready) = spawn_test_shim(&pipe_name, token, &log_dir, Some(1_000));
    let ShimReady::Ok { .. } = ready else {
        panic!("expected ShimReady::Ok, got {ready:?}");
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (mut ctrl, ack) = connect_role(&pipe_name, token, 1, AttachRole::Control).await;
        assert!(matches!(ack, AttachAck::Ok { .. }));
        let (mut out, ack_out) = connect_role(
            &pipe_name,
            token,
            1,
            AttachRole::Output {
                resume: ResumeMode::FromOffset(0),
            },
        )
        .await;
        assert!(matches!(ack_out, AttachAck::Ok { .. }));

        assert_eq!(
            send_ctrl(
                &mut ctrl,
                &ControlRequest::Input(b"echo IDLE_READY\r\n".to_vec())
            )
            .await,
            ControlResponse::Ok
        );
        let mut cursor = 0u64;
        let mut buf = Vec::new();
        read_until_contains(
            &mut ctrl,
            &mut out,
            "IDLE_READY",
            Duration::from_secs(10),
            &mut cursor,
            &mut buf,
        )
        .await;

        drop(ctrl);
        drop(out);
        tokio::time::sleep(Duration::from_millis(50)).await;
    });
    drop(rt);

    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(status) = guard.child.try_wait().unwrap() {
            assert!(status.success(), "shim exited with {status}");
            break;
        }
        if Instant::now() >= deadline {
            let log =
                std::fs::read_to_string(log_dir.join("triage-pty-shim.log")).unwrap_or_default();
            panic!(
                "shim did not exit after orphan timeout on abrupt control disconnect; log:\n{log}"
            );
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_dir_all(&log_dir);
}

#[test]
fn shim_same_generation_output_reconnect_preserves_stream() {
    let log_dir = std::env::temp_dir().join(format!(
        "triage-shim-out-reconn-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let _ = std::fs::create_dir_all(&log_dir);
    let pipe_name = unique_pipe_name("out-reconn");
    let mut token = [0u8; 32];
    rand::thread_rng().fill_bytes(&mut token);

    let (mut guard, ready) = spawn_test_shim(&pipe_name, token, &log_dir, Some(30_000));
    let ShimReady::Ok { .. } = ready else {
        panic!("expected ShimReady::Ok, got {ready:?}");
    };

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let (mut ctrl, ack) = connect_role(&pipe_name, token, 1, AttachRole::Control).await;
        assert!(matches!(ack, AttachAck::Ok { .. }));
        let (mut out1, ack1) = connect_role(
            &pipe_name,
            token,
            1,
            AttachRole::Output {
                resume: ResumeMode::FromOffset(0),
            },
        )
        .await;
        assert!(matches!(ack1, AttachAck::Ok { .. }));

        assert_eq!(
            send_ctrl(
                &mut ctrl,
                &ControlRequest::Input(b"echo OUT_ONE\r\n".to_vec())
            )
            .await,
            ControlResponse::Ok
        );
        let mut cursor = 0u64;
        let mut buf = Vec::new();
        read_until_contains(
            &mut ctrl,
            &mut out1,
            "OUT_ONE",
            Duration::from_secs(10),
            &mut cursor,
            &mut buf,
        )
        .await;

        // Reconnect Output at the same generation BEFORE dropping out1; dropping out1
        // afterward must not clear output_attached for out2.
        let (mut out2, ack2) = connect_role(
            &pipe_name,
            token,
            1,
            AttachRole::Output {
                resume: ResumeMode::FromOffset(cursor),
            },
        )
        .await;
        assert!(matches!(ack2, AttachAck::Ok { .. }));
        drop(out1);
        tokio::time::sleep(Duration::from_millis(50)).await;

        assert_eq!(
            send_ctrl(
                &mut ctrl,
                &ControlRequest::Input(b"echo OUT_TWO\r\n".to_vec())
            )
            .await,
            ControlResponse::Ok
        );
        let mut buf2 = Vec::new();
        read_until_contains(
            &mut ctrl,
            &mut out2,
            "OUT_TWO",
            Duration::from_secs(10),
            &mut cursor,
            &mut buf2,
        )
        .await;

        assert_eq!(
            send_ctrl(&mut ctrl, &ControlRequest::Kill).await,
            ControlResponse::Ok
        );
        drop(ctrl);
        drop(out2);
        tokio::time::sleep(Duration::from_millis(50)).await;
    });
    drop(rt);

    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(status) = guard.child.try_wait().unwrap() {
            assert!(status.success(), "shim exited with {status}");
            break;
        }
        if Instant::now() >= deadline {
            panic!("shim did not exit promptly after Kill");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = std::fs::remove_dir_all(&log_dir);
}
