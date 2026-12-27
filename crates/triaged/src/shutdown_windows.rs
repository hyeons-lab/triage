//! Windows console shutdown rescue (`SetConsoleCtrlHandler`).
//!
//! Handles `CTRL_C_EVENT`, `CTRL_BREAK_EVENT`, and `CTRL_CLOSE_EVENT`
//! synchronously within Windows's 5-second hard-kill window by flushing active
//! session logs, detaching live `triage-pty-shim.exe` processes (preserving
//! `<log_dir>/live-shims.json`), spawning a detached replacement `triaged.exe`,
//! and exiting cleanly so the successor immediately re-adopts every session.
//!
//! On `CTRL_LOGOFF_EVENT` / `CTRL_SHUTDOWN_EVENT`, no replacement is spawned.

use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::session::SessionManager;

const NO_RESCUE_ENV: &str = "TRIAGE_NO_RESCUE";
const RESCUE_DISABLE_WINDOW: Duration = Duration::from_secs(120);
/// Budget kept strictly under Windows's 5-second `CTRL_CLOSE_EVENT` hard kill.
const RESCUE_DETACH_BUDGET: Duration = Duration::from_millis(3500);

const CTRL_C_EVENT: u32 = 0;
const CTRL_BREAK_EVENT: u32 = 1;
const CTRL_CLOSE_EVENT: u32 = 2;
const CTRL_LOGOFF_EVENT: u32 = 5;
const CTRL_SHUTDOWN_EVENT: u32 = 6;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;

static ARMED_MANAGER: Mutex<Option<Arc<SessionManager>>> = Mutex::new(None);
static RESCUE_DISABLED_UNTIL: Mutex<Option<Instant>> = Mutex::new(None);

pub fn disable_rescue() {
    *RESCUE_DISABLED_UNTIL
        .lock()
        .unwrap_or_else(|p| p.into_inner()) = Some(Instant::now() + RESCUE_DISABLE_WINDOW);
}

fn rescue_disabled() -> bool {
    if std::env::var_os(NO_RESCUE_ENV).is_some_and(|v| !v.is_empty()) {
        return true;
    }
    let guard = RESCUE_DISABLED_UNTIL
        .lock()
        .unwrap_or_else(|p| p.into_inner());
    guard.is_some_and(|until| Instant::now() < until)
}

pub fn arm_rescue(manager: Arc<SessionManager>) {
    *ARMED_MANAGER.lock().unwrap_or_else(|p| p.into_inner()) = Some(manager);
}

pub fn spawn_rescue_thread() {}

pub fn install_signal_handlers() {
    if let Err(error) = crate::windows_security::install_console_ctrl_handler(console_ctrl_handler)
    {
        tracing::warn!(%error, "failed to install Windows console control handler");
    }
}

#[allow(unsafe_code)]
unsafe extern "system" fn console_ctrl_handler(ctrl_type: u32) -> i32 {
    match ctrl_type {
        CTRL_LOGOFF_EVENT | CTRL_SHUTDOWN_EVENT => {
            // Do not spawn a replacement daemon during OS logoff or shutdown.
            0
        }
        CTRL_C_EVENT | CTRL_BREAK_EVENT | CTRL_CLOSE_EVENT => {
            if rescue_disabled() {
                return 0;
            }
            let manager = ARMED_MANAGER
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clone();
            let Some(manager) = manager else {
                return 0;
            };
            if matches!(manager.try_live_session_count(), Some(0)) {
                return 0;
            }
            if manager.handover_in_flight() {
                return 0;
            }

            // Block synchronously inside the handler so Windows does not kill
            // us before logs flush, shims detach, and the successor spawns.
            if !manager.detach_windows_sessions_for_rescue(RESCUE_DETACH_BUDGET)
                || manager.handover_in_flight()
            {
                return 0;
            }

            if let Ok(exe) = std::env::current_exe() {
                let args: Vec<_> = std::env::args_os()
                    .skip(1)
                    .filter(|arg| arg != "--handover")
                    .collect();
                let _ = Command::new(exe)
                    .args(args)
                    .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
            }

            std::process::exit(0);
        }
        _ => 0,
    }
}
