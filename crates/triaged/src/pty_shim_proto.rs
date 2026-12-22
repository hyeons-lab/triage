//! Wire protocol and bounded output ring buffer shared by `triaged` and
//! `triage-pty-shim`.
//!
//! Kept self-contained (zero `unsafe`, no `triaged` internals) so
//! `triage-pty-shim` can include it via `#[path = "../pty_shim_proto.rs"]` and
//! unit tests run on every CI platform.

use std::collections::VecDeque;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use triage_core::session::SessionSize;

/// Maximum ring buffer capacity held per shim for detached output replay.
pub const SHIM_RING_BUFFER_BYTES: usize = 4 * 1024 * 1024;

/// How long a detached shim applies backpressure (pausing ConPTY reads) when
/// its ring buffer fills before switching to newline-aligned ring drops.
pub const SHIM_DETACHED_BACKPRESSURE_GRACE: Duration = Duration::from_secs(5);

/// How long a shim waits after child exit + reader EOF with no daemon attached
/// before exiting cleanly.
pub const SHIM_POST_EXIT_GRACE: Duration = Duration::from_secs(60);

/// Maximum size of any single length-prefixed shim frame (16 MiB).
pub const MAX_SHIM_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// One-shot bootstrap message written to the shim's `stdin` on spawn.
/// Keeping `auth_token` here prevents it from appearing in argv or environment
/// variables inspected by Task Manager or WMI.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShimBootstrap {
    pub pipe_name: String,
    pub auth_token: [u8; 32],
    pub command: String,
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub size: SessionSize,
    pub env_set: Vec<(String, String)>,
    pub env_remove: Vec<String>,
    #[serde(default)]
    pub log_dir: Option<PathBuf>,
    /// Optional test-only watchdog: if detached for longer than this duration,
    /// the shim terminates its child job and exits so panicked tests never leak
    /// orphan processes.
    #[serde(default)]
    pub test_orphan_timeout_ms: Option<u64>,
}

/// One-shot readiness response written to the shim's `stdout` after spawning
/// the ConPTY child and binding the first named-pipe instance.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ShimReady {
    Ok {
        shim_pid: u32,
        child_pid: u32,
        child_started_at: Option<[u64; 2]>,
        size: SessionSize,
    },
    Err {
        message: String,
    },
}

/// Where an attaching `Output` connection wants the shim to start streaming.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[allow(clippy::enum_variant_names)]
pub enum ResumeMode {
    FromOffset(u64),
    FromLastDetached,
    FromLastDelivered,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AttachRole {
    Control,
    Output { resume: ResumeMode },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AttachHeader {
    pub auth_token: [u8; 32],
    pub generation: u64,
    pub role: AttachRole,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AttachAck {
    Ok {
        active_generation: u64,
        size: SessionSize,
        end_offset: u64,
        exited: Option<u32>,
    },
    Rejected {
        reason: String,
    },
}

/// Hot-path shim-to-daemon output frame (compact binary encoding).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutputFrame {
    Data {
        end_offset: u64,
        bytes: Vec<u8>,
    },
    Gap {
        dropped_bytes: u64,
        next_offset: u64,
    },
    Exited {
        code: u32,
    },
    Superseded,
}

/// Daemon-to-shim control request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlRequest {
    Input(Vec<u8>),
    Resize {
        rows: u16,
        cols: u16,
    },
    Kill,
    Status,
    Detach {
        acked_offset: u64,
    },
    RevokeHandover {
        new_auth_token: [u8; 32],
        new_generation: u64,
    },
}

/// Shim-to-daemon control response.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ControlResponse {
    Ok,
    Status {
        child_pid: u32,
        exited: Option<u32>,
        size: SessionSize,
        end_offset: u64,
        delivered_offset: u64,
        detached_offset: Option<u64>,
        generation: u64,
    },
    Err(String),
}

/// Constant-time comparison for 256-bit shim bearer tokens.
pub fn auth_token_eq(a: &[u8; 32], b: &[u8; 32]) -> bool {
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn encode_output_frame(frame: &OutputFrame) -> Vec<u8> {
    match frame {
        OutputFrame::Data { end_offset, bytes } => {
            let mut out = Vec::with_capacity(1 + 8 + bytes.len());
            out.push(1);
            out.extend_from_slice(&end_offset.to_be_bytes());
            out.extend_from_slice(bytes);
            out
        }
        OutputFrame::Gap {
            dropped_bytes,
            next_offset,
        } => {
            let mut out = Vec::with_capacity(1 + 8 + 8);
            out.push(2);
            out.extend_from_slice(&dropped_bytes.to_be_bytes());
            out.extend_from_slice(&next_offset.to_be_bytes());
            out
        }
        OutputFrame::Exited { code } => {
            let mut out = Vec::with_capacity(1 + 4);
            out.push(3);
            out.extend_from_slice(&code.to_be_bytes());
            out
        }
        OutputFrame::Superseded => vec![4],
    }
}

pub fn decode_output_frame(payload: &[u8]) -> io::Result<OutputFrame> {
    let Some((&tag, rest)) = payload.split_first() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "empty output frame",
        ));
    };
    match tag {
        1 => {
            if rest.len() < 8 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "truncated Data output frame",
                ));
            }
            let end_offset = u64::from_be_bytes(rest[..8].try_into().unwrap());
            Ok(OutputFrame::Data {
                end_offset,
                bytes: rest[8..].to_vec(),
            })
        }
        2 => {
            if rest.len() != 16 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid Gap output frame length",
                ));
            }
            let dropped_bytes = u64::from_be_bytes(rest[..8].try_into().unwrap());
            let next_offset = u64::from_be_bytes(rest[8..16].try_into().unwrap());
            Ok(OutputFrame::Gap {
                dropped_bytes,
                next_offset,
            })
        }
        3 => {
            if rest.len() != 4 {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid Exited output frame length",
                ));
            }
            let code = u32::from_be_bytes(rest.try_into().unwrap());
            Ok(OutputFrame::Exited { code })
        }
        4 => Ok(OutputFrame::Superseded),
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unknown output frame tag {other}"),
        )),
    }
}

pub fn encode_control_request(req: &ControlRequest) -> io::Result<Vec<u8>> {
    match req {
        ControlRequest::Input(bytes) => {
            let mut out = Vec::with_capacity(1 + bytes.len());
            out.push(1);
            out.extend_from_slice(bytes);
            Ok(out)
        }
        other => {
            let json = serde_json::to_vec(other)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            let mut out = Vec::with_capacity(1 + json.len());
            out.push(2);
            out.extend_from_slice(&json);
            Ok(out)
        }
    }
}

pub fn decode_control_request(payload: &[u8]) -> io::Result<ControlRequest> {
    let Some((&tag, rest)) = payload.split_first() else {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "empty control request frame",
        ));
    };
    match tag {
        1 => Ok(ControlRequest::Input(rest.to_vec())),
        2 => {
            serde_json::from_slice(rest).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
        }
        other => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("unknown control request tag {other}"),
        )),
    }
}

pub async fn write_frame<W: AsyncWrite + Unpin>(writer: &mut W, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_SHIM_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "shim frame exceeds protocol maximum",
        ));
    }
    let len = (payload.len() as u32).to_be_bytes();
    writer.write_all(&len).await?;
    writer.write_all(payload).await?;
    writer.flush().await
}

pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut len_buf = [0u8; 4];
    match reader.read_exact(&mut len_buf).await {
        Ok(_) => {}
        Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(err) => return Err(err),
    }
    let len = u32::from_be_bytes(len_buf) as usize;
    if len > MAX_SHIM_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "incoming shim frame exceeds protocol maximum",
        ));
    }
    let mut payload = vec![0u8; len];
    reader.read_exact(&mut payload).await?;
    Ok(Some(payload))
}

pub async fn write_json_frame<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> io::Result<()> {
    let json =
        serde_json::to_vec(value).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    write_frame(writer, &json).await
}

pub async fn read_json_frame<R: AsyncRead + Unpin, T: for<'de> Deserialize<'de>>(
    reader: &mut R,
) -> io::Result<Option<T>> {
    let Some(payload) = read_frame(reader).await? else {
        return Ok(None);
    };
    serde_json::from_slice(&payload)
        .map(Some)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// Result of reading from [`OutputRingBuffer`] at a requested byte offset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RingRead {
    Empty,
    Data {
        bytes: Vec<u8>,
        end_offset: u64,
    },
    Gap {
        dropped_bytes: u64,
        next_offset: u64,
    },
}

/// Bounded byte ring buffer indexed by cumulative stream offset.
#[derive(Debug)]
pub struct OutputRingBuffer {
    buf: VecDeque<u8>,
    capacity: usize,
    start_offset: u64,
    end_offset: u64,
}

impl OutputRingBuffer {
    pub fn new(capacity: usize) -> Self {
        Self {
            buf: VecDeque::with_capacity(capacity.min(64 * 1024)),
            capacity: capacity.max(1),
            start_offset: 0,
            end_offset: 0,
        }
    }

    pub fn start_offset(&self) -> u64 {
        self.start_offset
    }

    pub fn end_offset(&self) -> u64 {
        self.end_offset
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn would_overflow(&self, additional: usize) -> bool {
        self.buf.len().saturating_add(additional) > self.capacity
    }

    /// Append `data` to the ring buffer, dropping oldest bytes (aligned to a
    /// newline boundary when feasible) if capacity is exceeded.
    pub fn push(&mut self, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        if data.len() >= self.capacity {
            let keep_start = data.len() - self.capacity;
            let tail = &data[keep_start..];
            let aligned_skip = tail
                .iter()
                .position(|&b| b == b'\n')
                .map(|pos| pos + 1)
                .unwrap_or(0);
            let kept = &tail[aligned_skip..];
            self.buf.clear();
            self.buf.extend(kept.iter().copied());
            self.end_offset = self.end_offset.saturating_add(data.len() as u64);
            self.start_offset = self.end_offset.saturating_sub(kept.len() as u64);
            return;
        }

        let needed = self.buf.len() + data.len();
        if needed > self.capacity {
            let min_drop = needed - self.capacity;
            let mut drop_count = min_drop;
            // Advance past the next newline so we avoid slicing mid-UTF-8 or
            // mid-ANSI escape sequence.
            let scan_limit = (min_drop + 4096).min(self.buf.len());
            if let Some(rel) = self
                .buf
                .iter()
                .skip(min_drop)
                .take(scan_limit - min_drop)
                .position(|&b| b == b'\n')
            {
                drop_count = (min_drop + rel + 1).min(self.buf.len());
            }
            self.buf.drain(..drop_count);
            self.start_offset = self.start_offset.saturating_add(drop_count as u64);
        }

        self.buf.extend(data.iter().copied());
        self.end_offset = self.end_offset.saturating_add(data.len() as u64);
    }

    /// Read up to `max_bytes` starting at `offset`.
    pub fn read_from(&self, offset: u64, max_bytes: usize) -> RingRead {
        if offset < self.start_offset {
            return RingRead::Gap {
                dropped_bytes: self.start_offset - offset,
                next_offset: self.start_offset,
            };
        }
        if offset >= self.end_offset {
            return RingRead::Empty;
        }
        let rel_start = (offset - self.start_offset) as usize;
        let available = self.buf.len().saturating_sub(rel_start);
        let take = available.min(max_bytes.max(1));
        let mut bytes = Vec::with_capacity(take);
        for b in self.buf.iter().skip(rel_start).take(take) {
            bytes.push(*b);
        }
        RingRead::Data {
            end_offset: offset + bytes.len() as u64,
            bytes,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auth_token_eq_compares_all_bytes() {
        let a = [0xAA; 32];
        let mut b = a;
        assert!(auth_token_eq(&a, &b));
        b[31] = 0xAB;
        assert!(!auth_token_eq(&a, &b));
        b[31] = 0xAA;
        b[0] = 0x00;
        assert!(!auth_token_eq(&a, &b));
    }

    #[test]
    fn output_frame_binary_round_trip() {
        for frame in [
            OutputFrame::Data {
                end_offset: 12345,
                bytes: b"hello\x1b[31mworld".to_vec(),
            },
            OutputFrame::Gap {
                dropped_bytes: 512,
                next_offset: 4096,
            },
            OutputFrame::Exited { code: 7 },
            OutputFrame::Superseded,
        ] {
            let encoded = encode_output_frame(&frame);
            let decoded = decode_output_frame(&encoded).unwrap();
            assert_eq!(decoded, frame);
        }
    }

    #[test]
    fn control_request_round_trip() {
        for req in [
            ControlRequest::Input(b"dir\r\n".to_vec()),
            ControlRequest::Resize {
                rows: 40,
                cols: 120,
            },
            ControlRequest::Kill,
            ControlRequest::Status,
            ControlRequest::Detach { acked_offset: 99 },
            ControlRequest::RevokeHandover {
                new_auth_token: [0x55; 32],
                new_generation: 4,
            },
        ] {
            let encoded = encode_control_request(&req).unwrap();
            let decoded = decode_control_request(&encoded).unwrap();
            assert_eq!(decoded, req);
        }
    }

    #[test]
    fn ring_buffer_replays_exact_offsets_and_reports_newline_aligned_gap() {
        let mut ring = OutputRingBuffer::new(32);
        ring.push(b"line1\nline2\n");
        assert_eq!(ring.start_offset(), 0);
        assert_eq!(ring.end_offset(), 12);
        assert_eq!(
            ring.read_from(6, 64),
            RingRead::Data {
                bytes: b"line2\n".to_vec(),
                end_offset: 12,
            }
        );
        assert_eq!(ring.read_from(12, 64), RingRead::Empty);
        assert!(!ring.would_overflow(20));
        assert!(ring.would_overflow(21));

        // Overflow drops past a newline boundary.
        ring.push(b"line3\nline4\nline5\nline6\n");
        assert_eq!(ring.end_offset(), 36);
        assert!(ring.start_offset() > 0);
        match ring.read_from(0, 64) {
            RingRead::Gap {
                dropped_bytes,
                next_offset,
            } => {
                assert_eq!(dropped_bytes, ring.start_offset());
                assert_eq!(next_offset, ring.start_offset());
                let RingRead::Data { bytes, end_offset } = ring.read_from(next_offset, 64) else {
                    panic!("expected data at next_offset");
                };
                assert_eq!(end_offset, 36);
                assert!(bytes.starts_with(b"line"));
            }
            other => panic!("expected Gap, got {other:?}"),
        }
    }
}
