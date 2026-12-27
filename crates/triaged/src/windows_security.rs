//! Tightly-scoped Windows OS and security primitives shared by `triaged` and
//! `triage-pty-shim`.
//!
//! Kept self-contained (depending only on `std`, `tokio`, and `windows-sys`) so
//! `triage-pty-shim` can include it via `#[path = "../windows_security.rs"]`
//! without linking the `triaged` library crate.

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr;
use std::sync::Once;

use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ACCESS_DENIED, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree,
    STILL_ACTIVE,
};
use windows_sys::Win32::Networking::WinSock::{
    FROM_PROTOCOL_INFO, INVALID_SOCKET, SOCKET_ERROR, WSA_FLAG_NO_HANDLE_INHERIT,
    WSA_FLAG_OVERLAPPED, WSADATA, WSADuplicateSocketW, WSAPROTOCOL_INFOW, WSASocketW, WSAStartup,
    XP1_IFS_HANDLES,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_MANDATORY_LABEL,
    TOKEN_QUERY, TOKEN_USER, TokenIntegrityLevel, TokenUser,
};
use windows_sys::Win32::Storage::FileSystem::{
    CREATE_ALWAYS, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_WRITE, FILE_SHARE_NONE,
    MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
};
use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JobObjectExtendedLimitInformation,
    SetInformationJobObject, TerminateJobObject,
};
use windows_sys::Win32::System::Pipes::{GetNamedPipeClientProcessId, WaitNamedPipeW};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetExitCodeProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SET_QUOTA, PROCESS_TERMINATE,
};

/// An owned Windows self-relative security descriptor granting full access
/// exclusively to the current user's SID (`D:P(A;;GA;;;<user-sid>)`).
pub struct OwnerOnlySecurityDescriptor {
    sd: PSECURITY_DESCRIPTOR,
}

// SAFETY: The security descriptor allocated by
// `ConvertStringSecurityDescriptorToSecurityDescriptorW` is immutable after
// construction and freed only once in `Drop` via `LocalFree`.
unsafe impl Send for OwnerOnlySecurityDescriptor {}
unsafe impl Sync for OwnerOnlySecurityDescriptor {}

impl OwnerOnlySecurityDescriptor {
    /// Build a protected DACL granting `GA` (generic all) solely to the
    /// current process token's user SID, stamped with the caller's own
    /// Mandatory Integrity Level (`S:(ML;;NW;;;<integrity-sid>)`).
    pub fn for_current_user() -> io::Result<Self> {
        let user_sid = current_user_sid_string()?;
        let integrity_sid = current_integrity_sid_string()?;
        // Stamp our own integrity label explicitly: NPFS otherwise defaults
        // custom security descriptors to Medium IL, which blocks writes from a
        // same-user Low-IL process via NO_WRITE_UP. Matching our own IL never
        // lowers access below the creator.
        let sddl = format!("D:P(A;;GA;;;{user_sid})S:(ML;;NW;;;{integrity_sid})");
        let wide = to_wide_null(&sddl);
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: `wide` is null-terminated UTF-16 and `sd` receives a newly
        // allocated descriptor owned by this struct.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            )
        };
        if ok == 0 || sd.is_null() {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { sd })
    }

    /// Borrow a `SECURITY_ATTRIBUTES` referencing this descriptor with handle
    /// inheritance disabled.
    pub fn as_security_attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.sd,
            bInheritHandle: 0,
        }
    }
}

impl Drop for OwnerOnlySecurityDescriptor {
    fn drop(&mut self) {
        if !self.sd.is_null() {
            // SAFETY: `self.sd` was allocated by
            // `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
            unsafe {
                LocalFree(self.sd as _);
            }
            self.sd = ptr::null_mut();
        }
    }
}

fn current_user_sid_string() -> io::Result<String> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: `GetCurrentProcess()` returns a pseudo-handle that must not be
    // closed; `token` receives an owned handle closed below.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `token` is a valid freshly opened token handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };

    let mut needed: u32 = 0;
    // SAFETY: querying required buffer size with null buffer.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            ptr::null_mut(),
            0,
            &mut needed,
        );
    }
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }

    // Align buffer for TOKEN_USER.
    let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
    let mut buf = vec![0u64; words];
    // SAFETY: `buf` holds at least `needed` bytes and is 8-byte aligned.
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: `GetTokenInformation(TokenUser)` wrote a valid `TOKEN_USER` at
    // the start of `buf`.
    let token_user = unsafe { &*(buf.as_ptr() as *const TOKEN_USER) };
    let mut sid_wstr: *mut u16 = ptr::null_mut();
    // SAFETY: `token_user.User.Sid` points into `buf`, which stays live here.
    let ok = unsafe { ConvertSidToStringSidW(token_user.User.Sid, &mut sid_wstr) };
    if ok == 0 || sid_wstr.is_null() {
        return Err(io::Error::last_os_error());
    }

    let result = wide_ptr_to_string(sid_wstr);
    // SAFETY: `sid_wstr` was allocated by `ConvertSidToStringSidW`.
    unsafe {
        LocalFree(sid_wstr as _);
    }
    Ok(result)
}

fn current_integrity_sid_string() -> io::Result<String> {
    let mut token: HANDLE = ptr::null_mut();
    // SAFETY: `GetCurrentProcess()` returns a pseudo-handle that must not be
    // closed; `token` receives an owned handle closed below.
    let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `token` is a valid freshly opened token handle.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };

    let mut needed: u32 = 0;
    // SAFETY: querying required buffer size with null buffer.
    unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenIntegrityLevel,
            ptr::null_mut(),
            0,
            &mut needed,
        );
    }
    if needed == 0 {
        return Err(io::Error::last_os_error());
    }

    let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
    let mut buf = vec![0u64; words];
    // SAFETY: `buf` holds at least `needed` bytes and is 8-byte aligned.
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenIntegrityLevel,
            buf.as_mut_ptr().cast(),
            needed,
            &mut needed,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }

    // SAFETY: `GetTokenInformation(TokenIntegrityLevel)` wrote a valid
    // `TOKEN_MANDATORY_LABEL` at the start of `buf`.
    let label = unsafe { &*(buf.as_ptr() as *const TOKEN_MANDATORY_LABEL) };
    let mut sid_wstr: *mut u16 = ptr::null_mut();
    // SAFETY: `label.Label.Sid` points into `buf`, which stays live here.
    let ok = unsafe { ConvertSidToStringSidW(label.Label.Sid, &mut sid_wstr) };
    if ok == 0 || sid_wstr.is_null() {
        return Err(io::Error::last_os_error());
    }

    let result = wide_ptr_to_string(sid_wstr);
    // SAFETY: `sid_wstr` was allocated by `ConvertSidToStringSidW`.
    unsafe {
        LocalFree(sid_wstr as _);
    }
    Ok(result)
}

/// Create a Tokio overlapped named-pipe server restricted to the current user
/// and rejecting remote (SMB) clients.
pub fn create_owner_only_pipe_server(
    options: &ServerOptions,
    full_pipe_path: &str,
) -> io::Result<NamedPipeServer> {
    let sd = OwnerOnlySecurityDescriptor::for_current_user()?;
    let mut sa = sd.as_security_attributes();
    let mut opts = options.clone();
    opts.reject_remote_clients(true);
    // SAFETY: `sa` points to a valid `SECURITY_ATTRIBUTES` referencing `sd`,
    // both of which outlive this synchronous `CreateNamedPipeW` call.
    unsafe {
        opts.create_with_security_attributes_raw(
            full_pipe_path,
            (&mut sa as *mut SECURITY_ATTRIBUTES).cast::<c_void>(),
        )
    }
}

/// Wait up to `timeout_ms` milliseconds for a busy named-pipe instance to
/// become available.
pub fn wait_named_pipe(full_pipe_path: &str, timeout_ms: u32) -> io::Result<()> {
    let wide = to_wide_null(full_pipe_path);
    // SAFETY: `wide` is null-terminated UTF-16.
    let ok = unsafe { WaitNamedPipeW(wide.as_ptr(), timeout_ms) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

/// Atomically write `content` to `path` via a temp file created with an
/// owner-only protected DACL from the very first byte.
pub fn write_owner_only_atomic_file(path: &Path, content: &[u8]) -> io::Result<()> {
    use std::io::Write;

    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = path.with_extension(format!("tmp.{}.{}", std::process::id(), nanos));

    let sd = OwnerOnlySecurityDescriptor::for_current_user()?;
    let sa = sd.as_security_attributes();
    let tmp_wide = to_wide_null_os(tmp.as_os_str());
    // SAFETY: `tmp_wide` is null-terminated UTF-16 and `sa` outlives the call.
    let handle = unsafe {
        CreateFileW(
            tmp_wide.as_ptr(),
            FILE_GENERIC_WRITE,
            FILE_SHARE_NONE,
            &sa,
            CREATE_ALWAYS,
            FILE_ATTRIBUTE_NORMAL,
            ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `handle` is a newly created file handle owned exclusively here.
    let mut file = unsafe { std::fs::File::from_raw_handle(handle) };
    if let Err(err) = file.write_all(content).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    drop(file);

    let dst_wide = to_wide_null_os(path.as_os_str());
    // SAFETY: both paths are null-terminated UTF-16.
    let ok = unsafe {
        MoveFileExW(
            tmp_wide.as_ptr(),
            dst_wide.as_ptr(),
            MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
        )
    };
    if ok == 0 {
        let err = io::Error::last_os_error();
        let _ = std::fs::remove_file(&tmp);
        return Err(err);
    }
    Ok(())
}

/// Windows Job Object configured with `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` so
/// killing a PTY session reliably terminates its entire process tree.
#[allow(dead_code)]
pub struct ChildProcessJob {
    handle: OwnedHandle,
}

#[allow(dead_code)]
impl ChildProcessJob {
    pub fn new() -> io::Result<Self> {
        // SAFETY: creating an anonymous job object with default security.
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a valid newly created job object handle.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };

        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: `info` is properly initialized for `JobObjectExtendedLimitInformation`.
        let ok = unsafe {
            SetInformationJobObject(
                handle.as_raw_handle(),
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { handle })
    }

    pub fn assign_pid(&self, pid: u32) -> io::Result<()> {
        // SAFETY: opening target process to assign it to this job object.
        let proc_raw = unsafe { OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, 0, pid) };
        if proc_raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `proc_raw` is a valid handle owned here.
        let proc_handle = unsafe { OwnedHandle::from_raw_handle(proc_raw) };
        // SAFETY: both handles are valid and live.
        let ok = unsafe {
            AssignProcessToJobObject(self.handle.as_raw_handle(), proc_handle.as_raw_handle())
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    pub fn terminate(&self, exit_code: u32) -> io::Result<()> {
        // SAFETY: `self.handle` is a valid job object handle.
        let ok = unsafe { TerminateJobObject(self.handle.as_raw_handle(), exit_code) };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_ACCESS_DENIED as i32) {
                return Ok(());
            }
            return Err(err);
        }
        Ok(())
    }
}

/// Non-reusable creation timestamp (`[dwLowDateTime, dwHighDateTime]`) of a live
/// Windows process, or `None` if it has exited or cannot be queried.
pub fn process_birth_identity(pid: u32) -> Option<[u64; 2]> {
    if pid == 0 {
        return None;
    }
    // SAFETY: querying basic metadata only.
    let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if raw.is_null() {
        return None;
    }
    // SAFETY: `raw` is a valid handle owned here.
    let handle = unsafe { OwnedHandle::from_raw_handle(raw) };

    let mut exit_code: u32 = 0;
    // SAFETY: valid handle and writable u32.
    if unsafe { GetExitCodeProcess(handle.as_raw_handle(), &mut exit_code) } == 0
        || exit_code != STILL_ACTIVE as u32
    {
        return None;
    }

    let mut creation = unsafe { std::mem::zeroed() };
    let mut exit = unsafe { std::mem::zeroed() };
    let mut kernel = unsafe { std::mem::zeroed() };
    let mut user = unsafe { std::mem::zeroed() };
    // SAFETY: valid handle and four writable FILETIME outputs.
    let ok = unsafe {
        GetProcessTimes(
            handle.as_raw_handle(),
            &mut creation,
            &mut exit,
            &mut kernel,
            &mut user,
        )
    };
    if ok == 0 {
        return None;
    }
    Some([
        u64::from(creation.dwLowDateTime),
        u64::from(creation.dwHighDateTime),
    ])
}

/// Query the kernel-authenticated client PID connected to a named-pipe server
/// instance.
pub fn named_pipe_client_pid(pipe: &NamedPipeServer) -> io::Result<u32> {
    let mut pid: u32 = 0;
    // SAFETY: `pipe` holds a valid connected named-pipe handle.
    let ok = unsafe { GetNamedPipeClientProcessId(pipe.as_raw_handle(), &mut pid) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(pid)
}

/// Terminate an arbitrary process handle by PID (used for test cleanup guards
/// and last-resort fallback).
#[allow(dead_code)]
pub fn close_handle_raw(raw: HANDLE) {
    if !raw.is_null() && raw != INVALID_HANDLE_VALUE {
        // SAFETY: caller transfers ownership of `raw`.
        unsafe {
            CloseHandle(raw);
        }
    }
}

fn ensure_winsock() -> io::Result<()> {
    static INIT: Once = Once::new();
    let mut init_err: Option<i32> = None;
    INIT.call_once(|| {
        let mut data: WSADATA = unsafe { std::mem::zeroed() };
        // SAFETY: `data` is writable storage for WSADATA.
        let rc = unsafe { WSAStartup(0x0202, &mut data) };
        if rc != 0 {
            init_err = Some(rc);
        }
    });
    if let Some(rc) = init_err {
        return Err(io::Error::from_raw_os_error(rc));
    }
    Ok(())
}

/// Duplicate a listening TCP socket for `target_pid` via `WSADuplicateSocketW`,
/// returning the serialized `WSAPROTOCOL_INFOW` bytes.
///
/// Fails with `ErrorKind::Unsupported` if the provider lacks `XP1_IFS_HANDLES`
/// (e.g., some layered VPN/firewall LSPs), so the caller falls back cleanly to
/// drop-and-rebind.
pub fn duplicate_tcp_listener(raw_socket: u64, target_pid: u32) -> io::Result<Vec<u8>> {
    ensure_winsock()?;
    let mut info: WSAPROTOCOL_INFOW = unsafe { std::mem::zeroed() };
    // SAFETY: `info` is valid writable storage for WSAPROTOCOL_INFOW.
    let rc = unsafe { WSADuplicateSocketW(raw_socket as usize, target_pid, &mut info) };
    if rc == SOCKET_ERROR {
        return Err(io::Error::from_raw_os_error(
            unsafe { GetLastError() } as i32
        ));
    }
    if (info.dwServiceFlags1 & XP1_IFS_HANDLES) == 0 {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Winsock provider does not expose IFS handles (XP1_IFS_HANDLES missing)",
        ));
    }
    let size = std::mem::size_of::<WSAPROTOCOL_INFOW>();
    let mut bytes = vec![0u8; size];
    // SAFETY: copying POD `WSAPROTOCOL_INFOW` bytes out to an owned Vec.
    unsafe {
        ptr::copy_nonoverlapping(
            (&info as *const WSAPROTOCOL_INFOW).cast::<u8>(),
            bytes.as_mut_ptr(),
            size,
        );
    }
    Ok(bytes)
}

/// Reconstruct a `std::net::TcpListener` from `WSAPROTOCOL_INFOW` bytes
/// produced by [`duplicate_tcp_listener`].
pub fn adopt_tcp_listener(protocol_info_bytes: &[u8]) -> io::Result<std::net::TcpListener> {
    use std::os::windows::io::FromRawSocket;

    ensure_winsock()?;
    let expected = std::mem::size_of::<WSAPROTOCOL_INFOW>();
    if protocol_info_bytes.len() != expected {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "invalid WSAPROTOCOL_INFOW length: got {}, expected {expected}",
                protocol_info_bytes.len()
            ),
        ));
    }
    let mut info: WSAPROTOCOL_INFOW = unsafe { std::mem::zeroed() };
    // SAFETY: lengths match and `info` is properly aligned.
    unsafe {
        ptr::copy_nonoverlapping(
            protocol_info_bytes.as_ptr(),
            (&mut info as *mut WSAPROTOCOL_INFOW).cast::<u8>(),
            expected,
        );
    }
    // SAFETY: `info` came from `WSADuplicateSocketW` targeting this process.
    let sock = unsafe {
        WSASocketW(
            FROM_PROTOCOL_INFO,
            FROM_PROTOCOL_INFO,
            FROM_PROTOCOL_INFO,
            &info,
            0,
            WSA_FLAG_OVERLAPPED | WSA_FLAG_NO_HANDLE_INHERIT,
        )
    };
    if sock == INVALID_SOCKET {
        return Err(io::Error::from_raw_os_error(
            unsafe { GetLastError() } as i32
        ));
    }
    // SAFETY: `sock` is a freshly created TCP listener handle owned here.
    Ok(unsafe { std::net::TcpListener::from_raw_socket(sock as u64) })
}

/// Register a Windows console control handler.
#[allow(dead_code)]
pub fn install_console_ctrl_handler(
    handler: unsafe extern "system" fn(u32) -> i32,
) -> io::Result<()> {
    // SAFETY: caller provides a valid extern "system" console ctrl callback.
    let ok = unsafe { SetConsoleCtrlHandler(Some(handler), 1) };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn to_wide_null_os(s: &std::ffi::OsStr) -> Vec<u16> {
    s.encode_wide().chain(std::iter::once(0)).collect()
}

fn wide_ptr_to_string(ptr: *const u16) -> String {
    let mut len = 0usize;
    // SAFETY: caller guarantees `ptr` is null-terminated UTF-16.
    unsafe {
        while *ptr.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawSocket;

    #[test]
    fn owner_only_security_descriptor_builds_and_protects_pipe() {
        let sd = OwnerOnlySecurityDescriptor::for_current_user().expect("SD should build");
        assert!(!sd.sd.is_null());

        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let pipe_path = format!(
            r"\\.\pipe\triage-sec-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        rt.block_on(async {
            let server = create_owner_only_pipe_server(
                ServerOptions::new().first_pipe_instance(true),
                &pipe_path,
            )
            .expect("create_owner_only_pipe_server should succeed");
            let client = tokio::net::windows::named_pipe::ClientOptions::new()
                .open(&pipe_path)
                .expect("current user should connect to owner-only pipe");
            server.connect().await.expect("accept should succeed");
            let peer_pid = named_pipe_client_pid(&server).expect("client PID should resolve");
            assert_eq!(peer_pid, std::process::id());
            drop(client);
            drop(server);
        });
    }

    #[test]
    fn owner_only_atomic_file_writes_and_replaces() {
        let dir = std::env::temp_dir().join(format!(
            "triage-sec-file-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let path = dir.join("live-shims.json");
        write_owner_only_atomic_file(&path, b"first").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"first");
        write_owner_only_atomic_file(&path, b"second").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"second");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn process_birth_identity_is_stable_and_rejects_invalid_pid() {
        let id1 = process_birth_identity(std::process::id()).expect("self PID should resolve");
        let id2 = process_birth_identity(std::process::id()).expect("self PID should resolve");
        assert_eq!(id1, id2);
        assert_eq!(process_birth_identity(0), None);
        assert_eq!(process_birth_identity(u32::MAX - 3), None);
    }

    #[test]
    fn child_process_job_terminates_child() {
        let job = ChildProcessJob::new().expect("job object should create");
        let mut child = std::process::Command::new("cmd")
            .args(["/C", "ping -n 30 127.0.0.1 >nul"])
            .spawn()
            .expect("spawn cmd");
        let pid = child.id();
        job.assign_pid(pid).expect("assign child to job");
        job.terminate(1).expect("terminate job");
        let status = child.wait().expect("wait child");
        assert!(!status.success());
    }

    #[test]
    fn duplicate_and_adopt_tcp_listener_round_trip() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
        let addr = listener.local_addr().unwrap();
        let bytes = duplicate_tcp_listener(listener.as_raw_socket(), std::process::id())
            .expect("WSADuplicateSocketW should succeed for self");
        let adopted = adopt_tcp_listener(&bytes).expect("adopt_tcp_listener should succeed");
        adopted.set_nonblocking(true).unwrap();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let tokio_listener = tokio::net::TcpListener::from_std(adopted)
                .expect("tokio TcpListener::from_std should succeed");
            assert_eq!(tokio_listener.local_addr().unwrap(), addr);
            drop(listener);
            let client = tokio::net::TcpStream::connect(addr)
                .await
                .expect("connect to adopted listener");
            let (_accepted, _) = tokio_listener
                .accept()
                .await
                .expect("accept on adopted listener");
            drop(client);
        });
    }
}
