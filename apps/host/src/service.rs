use std::io::{self, Read, Write};
use std::process::Command;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicPtr, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};
use fastdesk_input::{InputInjector, Win32InputInjector};
use fastdesk_protocol::InputEvent;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_ACCESS_DENIED, ERROR_BROKEN_PIPE, ERROR_IO_PENDING,
    ERROR_MORE_DATA, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    WAIT_TIMEOUT,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    DuplicateTokenEx, GetTokenInformation, SecurityIdentification, SetTokenInformation,
    TokenElevation, TokenPrimary, TokenSessionId, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES,
    TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FlushFileBuffers, ReadFile, WriteFile, FILE_FLAGS_AND_ATTRIBUTES,
    FILE_FLAG_OVERLAPPED, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_NONE, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, WaitNamedPipeW, PIPE_READMODE_BYTE,
    PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::RemoteDesktop::WTSGetActiveConsoleSessionId;
use windows::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatusEx,
    RegisterServiceCtrlHandlerExW, SetServiceStatus, StartServiceCtrlDispatcherW,
    SC_MANAGER_CONNECT, SC_STATUS_PROCESS_INFO, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP,
    SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP,
    SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_HANDLE, SERVICE_STATUS_PROCESS, SERVICE_STOPPED, SERVICE_STOP_PENDING,
    SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, DESKTOP_ACCESS_FLAGS, UOI_NAME,
};
use windows::Win32::System::Threading::{
    CreateEventW, CreateProcessAsUserW, GetCurrentProcess, OpenProcessToken, ResetEvent,
    TerminateProcess, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT,
    PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

pub const SERVICE_NAME: &str = "FastDeskService";
pub const ELEVATED_PIPE_NAME: &str = r"\\.\pipe\fastdesk-elevated-input";
const MAX_PIPE_FRAME_BYTES: usize = 64 * 1024;

// SDDL allowing SYSTEM, Built-in Administrators, and local Interactive Users (User UI worker).
const PIPE_SDDL_IU: &str = "D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;IU)";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PipeRequest {
    InjectInput(InputEvent),
    ReleaseAll,
    QueryStatus,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum PipeResponse {
    Ack,
    Status {
        elevated: bool,
        desktop_name: String,
        uac_active: bool,
    },
    Error(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostServiceStatus {
    pub installed: bool,
    pub running: bool,
    pub pipe_ready: bool,
    pub current_elevated: bool,
    pub summary: String,
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

pub fn write_pipe_frame<W: Write, T: Serialize>(writer: &mut W, value: &T) -> io::Result<()> {
    let payload = postcard::to_allocvec(value)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("encode pipe: {e}")))?;
    if payload.len() > MAX_PIPE_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "pipe frame exceeds MAX_PIPE_FRAME_BYTES",
        ));
    }
    let len_bytes = (payload.len() as u32).to_le_bytes();
    writer.write_all(&len_bytes)?;
    writer.write_all(&payload)?;
    writer.flush()
}

pub fn read_pipe_frame<R: Read, T: for<'de> Deserialize<'de>>(reader: &mut R) -> io::Result<T> {
    let mut len_buf = [0u8; 4];
    reader.read_exact(&mut len_buf)?;
    let len = u32::from_le_bytes(len_buf) as usize;
    if len == 0 || len > MAX_PIPE_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("invalid pipe frame length: {len}"),
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf)?;
    postcard::from_bytes(&buf)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, format!("decode pipe: {e}")))
}

struct HandleFile {
    handle: HANDLE,
}

impl Read for HandleFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let mut read_bytes = 0u32;
        let res = unsafe { ReadFile(self.handle, Some(buf), Some(&mut read_bytes), None) };
        match res {
            Ok(()) => Ok(read_bytes as usize),
            Err(err) => {
                if err.code() == ERROR_MORE_DATA.to_hresult() {
                    Ok(read_bytes as usize)
                } else {
                    Err(io::Error::from_raw_os_error(err.code().0))
                }
            }
        }
    }
}

impl Write for HandleFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut written = 0u32;
        unsafe { WriteFile(self.handle, Some(buf), Some(&mut written), None) }
            .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
        Ok(written as usize)
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = unsafe { FlushFileBuffers(self.handle) };
        Ok(())
    }
}

/// Checks whether the current process holds an elevated administrator/SYSTEM token.
pub fn is_current_process_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elev = TOKEN_ELEVATION::default();
        let mut ret_len = 0u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&mut elev as *mut TOKEN_ELEVATION).cast()),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut ret_len,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elev.TokenIsElevated != 0
    }
}

/// Detects whether Windows is currently displaying a UAC / Secure Desktop (`Winlogon`).
///
/// Returns `(uac_active, desktop_name)`:
/// - In normal User mode, `OpenInputDesktop` fails with `ERROR_ACCESS_DENIED` whenever Windows switches
///   to the Secure Desktop (`Winlogon`) for UAC or lock screen -> `(true, "Winlogon(SecureDesktop)")`.
/// - When elevated/SYSTEM (inside `--elevated-worker`), `OpenInputDesktop` succeeds and returns the actual
///   desktop name (`"Default"` vs `"Winlogon"`).
pub fn detect_uac_secure_desktop() -> (bool, String) {
    unsafe {
        const DESKTOP_READOBJECTS: u32 = 0x0001;
        match OpenInputDesktop(
            Default::default(),
            false,
            DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS),
        ) {
            Ok(hdesk) => {
                let mut name_buf = [0u16; 128];
                let mut needed = 0u32;
                let got = GetUserObjectInformationW(
                    HANDLE(hdesk.0),
                    UOI_NAME,
                    Some(name_buf.as_mut_ptr().cast()),
                    (name_buf.len() * 2) as u32,
                    Some(&mut needed),
                )
                .is_ok();
                let _ = CloseDesktop(hdesk);
                if got {
                    let end = name_buf
                        .iter()
                        .position(|&c| c == 0)
                        .unwrap_or(name_buf.len());
                    let name = String::from_utf16_lossy(&name_buf[..end]);
                    let secure = name.eq_ignore_ascii_case("Winlogon")
                        || name.eq_ignore_ascii_case("Disconnect");
                    (secure, name)
                } else {
                    (false, "Default".to_string())
                }
            }
            Err(_) => {
                let err = GetLastError();
                if err == ERROR_ACCESS_DENIED {
                    (true, "Winlogon(SecureDesktop)".to_string())
                } else {
                    (false, format!("Unavailable({})", err.0))
                }
            }
        }
    }
}

/// Queries Windows SCM (`FastDeskService`) + elevated Named Pipe readiness without elevation.
pub fn query_host_service_status() -> HostServiceStatus {
    let current_elevated = is_current_process_elevated();
    let pipe_ready = is_pipe_available(ELEVATED_PIPE_NAME);

    let (installed, running) = unsafe {
        match OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), SC_MANAGER_CONNECT) {
            Ok(scm) => {
                let svc_w = to_wide_null(SERVICE_NAME);
                let res = match OpenServiceW(scm, PCWSTR(svc_w.as_ptr()), SERVICE_QUERY_STATUS) {
                    Ok(svc) => {
                        let mut status = SERVICE_STATUS_PROCESS::default();
                        let mut needed = 0u32;
                        let buf = std::slice::from_raw_parts_mut(
                            (&mut status as *mut SERVICE_STATUS_PROCESS).cast::<u8>(),
                            std::mem::size_of::<SERVICE_STATUS_PROCESS>(),
                        );
                        let is_running = QueryServiceStatusEx(
                            svc,
                            SC_STATUS_PROCESS_INFO,
                            Some(buf),
                            &mut needed,
                        )
                        .is_ok()
                            && status.dwCurrentState == SERVICE_RUNNING;
                        let _ = CloseServiceHandle(svc);
                        (true, is_running)
                    }
                    Err(_) => (false, false),
                };
                let _ = CloseServiceHandle(scm);
                res
            }
            Err(_) => (false, false),
        }
    };

    let summary = if running && pipe_ready {
        "Service: Đang chạy (SYSTEM — điều khiển được cửa sổ Admin)".to_string()
    } else if running {
        "Service: Đang chạy (đang chờ worker phiên desktop...)".to_string()
    } else if pipe_ready || current_elevated {
        "Service: Dừng (đang chạy quyền Admin trực tiếp)".to_string()
    } else if installed {
        "Service: Đang dừng (chỉ quyền User — cần start service cho cửa sổ Admin)".to_string()
    } else {
        "Service: Chưa cài / Đang dừng (chạy install-service.ps1 để điều khiển Admin)".to_string()
    };

    HostServiceStatus {
        installed,
        running,
        pipe_ready,
        current_elevated,
        summary,
    }
}

fn is_pipe_available(pipe_name: &str) -> bool {
    let wide = to_wide_null(pipe_name);
    unsafe { WaitNamedPipeW(PCWSTR(wide.as_ptr()), 20).as_bool() }
}

/// Client handle connecting user-mode Host to the SYSTEM/elevated input worker over Named Pipe.
pub struct ElevatedInputClient {
    pipe_name: String,
    handle: Option<HANDLE>,
    last_connect_attempt: Option<Instant>,
    uac_active: bool,
}

unsafe impl Send for ElevatedInputClient {}

impl Drop for ElevatedInputClient {
    fn drop(&mut self) {
        self.disconnect();
    }
}

impl ElevatedInputClient {
    pub fn new() -> Self {
        Self::with_pipe_name(ELEVATED_PIPE_NAME)
    }

    pub fn with_pipe_name(pipe_name: &str) -> Self {
        Self {
            pipe_name: pipe_name.to_string(),
            handle: None,
            last_connect_attempt: None,
            uac_active: false,
        }
    }

    pub fn is_connected(&self) -> bool {
        self.handle.is_some()
    }

    pub fn uac_active(&self) -> bool {
        self.uac_active
    }

    pub fn disconnect(&mut self) {
        if let Some(h) = self.handle.take() {
            unsafe {
                let _ = CloseHandle(h);
            }
        }
    }

    pub fn ensure_connected(&mut self) -> bool {
        if self.handle.is_some() {
            return true;
        }
        if let Some(last) = self.last_connect_attempt {
            if last.elapsed() < Duration::from_secs(1) {
                return false;
            }
        }
        self.last_connect_attempt = Some(Instant::now());

        let wide = to_wide_null(&self.pipe_name);
        unsafe {
            let h = CreateFileW(
                PCWSTR(wide.as_ptr()),
                FILE_GENERIC_READ.0 | FILE_GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            );
            match h {
                Ok(valid) if !valid.is_invalid() => {
                    tracing::info!(
                        session_id = "service",
                        event = "elevated_pipe_connected",
                        pipe = %self.pipe_name,
                        "Connected to FastDesk elevated input pipe"
                    );
                    self.handle = Some(valid);
                    true
                }
                _ => false,
            }
        }
    }

    fn exchange(&mut self, req: &PipeRequest) -> io::Result<PipeResponse> {
        let Some(h) = self.handle else {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                "elevated pipe not connected",
            ));
        };
        let mut hf = HandleFile { handle: h };
        if let Err(err) = write_pipe_frame(&mut hf, req) {
            self.disconnect();
            return Err(err);
        }
        match read_pipe_frame::<_, PipeResponse>(&mut hf) {
            Ok(resp) => Ok(resp),
            Err(err) => {
                self.disconnect();
                Err(err)
            }
        }
    }

    /// Sends an input event via the elevated pipe if available.
    /// Returns `Ok(true)` if handled by the elevated worker, `Ok(false)` to fall back locally.
    pub fn try_inject(&mut self, event: &InputEvent) -> io::Result<bool> {
        if !self.ensure_connected() {
            return Ok(false);
        }
        match self.exchange(&PipeRequest::InjectInput(event.clone())) {
            Ok(PipeResponse::Ack) => Ok(true),
            Ok(PipeResponse::Error(msg)) => {
                tracing::debug!(
                    session_id = "service",
                    event = "elevated_inject_error",
                    error = %msg,
                    "Elevated worker reported injection error"
                );
                Ok(false)
            }
            Ok(_) => Ok(true),
            Err(_) => Ok(false),
        }
    }

    pub fn try_release_all(&mut self) -> bool {
        if self.handle.is_none() {
            return false;
        }
        self.exchange(&PipeRequest::ReleaseAll).is_ok()
    }

    /// Polls the current desktop UAC state (preferring elevated pipe info when connected,
    /// otherwise checking local `OpenInputDesktop`).
    pub fn poll_desktop_uac_state(&mut self) -> (bool, bool) {
        if self.ensure_connected() {
            if let Ok(PipeResponse::Status {
                elevated,
                uac_active,
                ..
            }) = self.exchange(&PipeRequest::QueryStatus)
            {
                self.uac_active = uac_active;
                return (uac_active, elevated);
            }
        }
        let (local_uac, _) = detect_uac_secure_desktop();
        self.uac_active = local_uac;
        (local_uac, is_current_process_elevated())
    }
}

impl Default for ElevatedInputClient {
    fn default() -> Self {
        Self::new()
    }
}

const PIPE_SERVER_MAX_INSTANCES: u32 = 16;

fn wait_overlapped_io(
    handle: HANDLE,
    event: HANDLE,
    ov: &mut OVERLAPPED,
    stop: &AtomicBool,
) -> io::Result<u32> {
    loop {
        let wait = unsafe { WaitForSingleObject(event, 50) };
        if wait == WAIT_OBJECT_0 {
            let mut transferred = 0u32;
            unsafe { GetOverlappedResult(handle, ov, &mut transferred, false) }
                .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
            return Ok(transferred);
        }
        if wait == WAIT_TIMEOUT {
            if stop.load(Ordering::Relaxed) {
                unsafe {
                    let _ = CancelIoEx(handle, Some(ov));
                    let mut transferred = 0u32;
                    let _ = GetOverlappedResult(handle, ov, &mut transferred, true);
                }
                return Err(io::Error::new(
                    io::ErrorKind::Interrupted,
                    "pipe server stopping",
                ));
            }
            continue;
        }
        return Err(io::Error::last_os_error());
    }
}

struct OverlappedPipeFile {
    handle: HANDLE,
    read_event: HANDLE,
    write_event: HANDLE,
    stop: Arc<AtomicBool>,
}

impl OverlappedPipeFile {
    fn new(handle: HANDLE, stop: Arc<AtomicBool>) -> io::Result<Self> {
        let read_event = unsafe { CreateEventW(None, true, false, None) }
            .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
        let write_event = match unsafe { CreateEventW(None, true, false, None) } {
            Ok(ev) => ev,
            Err(e) => {
                unsafe {
                    let _ = CloseHandle(read_event);
                }
                return Err(io::Error::from_raw_os_error(e.code().0));
            }
        };
        Ok(Self {
            handle,
            read_event,
            write_event,
            stop,
        })
    }
}

impl Drop for OverlappedPipeFile {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.read_event);
            let _ = CloseHandle(self.write_event);
        }
    }
}

impl Read for OverlappedPipeFile {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        unsafe {
            let _ = ResetEvent(self.read_event);
        }
        let mut ov = OVERLAPPED {
            hEvent: self.read_event,
            ..Default::default()
        };
        let mut read_bytes = 0u32;
        let res = unsafe { ReadFile(self.handle, Some(buf), Some(&mut read_bytes), Some(&mut ov)) };
        match res {
            Ok(()) => {
                let mut transferred = 0u32;
                match unsafe { GetOverlappedResult(self.handle, &ov, &mut transferred, true) } {
                    Ok(()) => Ok(transferred as usize),
                    Err(err) if err.code() == ERROR_MORE_DATA.to_hresult() => {
                        Ok(transferred as usize)
                    }
                    Err(err) => Err(io::Error::from_raw_os_error(err.code().0)),
                }
            }
            Err(err) if err.code() == ERROR_IO_PENDING.to_hresult() => {
                match wait_overlapped_io(self.handle, self.read_event, &mut ov, &self.stop) {
                    Ok(n) => Ok(n as usize),
                    Err(e) if e.raw_os_error() == Some(ERROR_MORE_DATA.0 as i32) => Ok(buf.len()),
                    Err(e) => Err(e),
                }
            }
            Err(err) if err.code() == ERROR_MORE_DATA.to_hresult() => Ok(read_bytes as usize),
            Err(err) => Err(io::Error::from_raw_os_error(err.code().0)),
        }
    }
}

impl Write for OverlappedPipeFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        unsafe {
            let _ = ResetEvent(self.write_event);
        }
        let mut ov = OVERLAPPED {
            hEvent: self.write_event,
            ..Default::default()
        };
        let mut written = 0u32;
        let res = unsafe { WriteFile(self.handle, Some(buf), Some(&mut written), Some(&mut ov)) };
        match res {
            Ok(()) => {
                let mut transferred = 0u32;
                unsafe { GetOverlappedResult(self.handle, &ov, &mut transferred, true) }
                    .map_err(|e| io::Error::from_raw_os_error(e.code().0))?;
                Ok(transferred as usize)
            }
            Err(err) if err.code() == ERROR_IO_PENDING.to_hresult() => {
                let n = wait_overlapped_io(self.handle, self.write_event, &mut ov, &self.stop)?;
                Ok(n as usize)
            }
            Err(err) => Err(io::Error::from_raw_os_error(err.code().0)),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = unsafe { FlushFileBuffers(self.handle) };
        Ok(())
    }
}

struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}

fn handle_pipe_client(
    pipe: HANDLE,
    injector: Arc<Mutex<Win32InputInjector>>,
    stop: Arc<AtomicBool>,
) {
    let mut injected_input = false;
    if let Ok(mut hf) = OverlappedPipeFile::new(pipe, Arc::clone(&stop)) {
        while !stop.load(Ordering::Relaxed) {
            let req: PipeRequest = match read_pipe_frame(&mut hf) {
                Ok(r) => r,
                Err(err) => {
                    if err.raw_os_error() != Some(ERROR_BROKEN_PIPE.0 as i32) {
                        tracing::debug!(
                            session_id = "service",
                            event = "pipe_client_disconnected",
                            error = %err,
                            "Pipe client read ended"
                        );
                    }
                    break;
                }
            };
            let resp = match req {
                PipeRequest::InjectInput(ev) => {
                    injected_input = true;
                    match injector.lock().inject(&ev) {
                        Ok(()) => PipeResponse::Ack,
                        Err(e) => PipeResponse::Error(e.to_string()),
                    }
                }
                PipeRequest::ReleaseAll => {
                    let _ = injector.lock().release_all();
                    PipeResponse::Ack
                }
                PipeRequest::QueryStatus => {
                    let (uac_active, desktop_name) = detect_uac_secure_desktop();
                    PipeResponse::Status {
                        elevated: is_current_process_elevated(),
                        desktop_name,
                        uac_active,
                    }
                }
            };
            if write_pipe_frame(&mut hf, &resp).is_err() {
                break;
            }
        }
    }
    if injected_input {
        let _ = injector.lock().release_all();
    }
    unsafe {
        let _ = FlushFileBuffers(pipe);
        let _ = DisconnectNamedPipe(pipe);
        let _ = CloseHandle(pipe);
    }
}

/// Hosts the multi-instance Win32 Named Pipe server for `--elevated-worker` until `stop` becomes `true`.
pub fn serve_elevated_pipe_loop(
    pipe_name: &str,
    stop: Arc<AtomicBool>,
    allow_any_local_user_acl: bool,
) -> Result<()> {
    let injector = Arc::new(Mutex::new(Win32InputInjector::new(true)));
    let pipe_w = to_wide_null(pipe_name);
    let sddl_w = to_wide_null(if allow_any_local_user_acl {
        PIPE_SDDL_IU
    } else {
        ""
    });
    let accept_event = unsafe { CreateEventW(None, true, false, None) }
        .map_err(|e| anyhow!("CreateEventW failed on {pipe_name}: {e}"))?;
    let mut workers: Vec<std::thread::JoinHandle<()>> = Vec::new();

    while !stop.load(Ordering::Relaxed) {
        workers.retain(|h| !h.is_finished());

        let mut sd = PSECURITY_DESCRIPTOR::default();
        let mut sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: ptr::null_mut(),
            bInheritHandle: false.into(),
        };
        let sa_ptr = if allow_any_local_user_acl {
            unsafe {
                ConvertStringSecurityDescriptorToSecurityDescriptorW(
                    PCWSTR(sddl_w.as_ptr()),
                    SDDL_REVISION_1,
                    &mut sd,
                    None,
                )
                .map_err(|e| anyhow!("SDDL pipe DACL setup failed: {e}"))?;
            }
            sa.lpSecurityDescriptor = sd.0;
            Some(&sa as *const SECURITY_ATTRIBUTES)
        } else {
            None
        };

        let pipe = unsafe {
            CreateNamedPipeW(
                PCWSTR(pipe_w.as_ptr()),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
                PIPE_SERVER_MAX_INSTANCES,
                64 * 1024,
                64 * 1024,
                0,
                sa_ptr,
            )
        };
        if !sd.0.is_null() {
            unsafe {
                let _ = LocalFree(Some(HLOCAL(sd.0)));
            }
        }
        if pipe == INVALID_HANDLE_VALUE || pipe.is_invalid() {
            unsafe {
                let _ = CloseHandle(accept_event);
            }
            return Err(anyhow!("CreateNamedPipeW failed on {pipe_name}"));
        }

        unsafe {
            let _ = ResetEvent(accept_event);
        }
        let mut ov = OVERLAPPED {
            hEvent: accept_event,
            ..Default::default()
        };
        let connected = unsafe {
            match ConnectNamedPipe(pipe, Some(&mut ov)) {
                Ok(()) => true,
                Err(err) if err.code() == ERROR_PIPE_CONNECTED.to_hresult() => true,
                Err(err) if err.code() == ERROR_IO_PENDING.to_hresult() => {
                    wait_overlapped_io(pipe, accept_event, &mut ov, &stop).is_ok()
                }
                Err(_) => false,
            }
        };

        if connected && !stop.load(Ordering::Relaxed) {
            let send_pipe = SendHandle(pipe);
            let inj = Arc::clone(&injector);
            let stop_worker = Arc::clone(&stop);
            let jh = std::thread::spawn(move || {
                let raw = send_pipe;
                handle_pipe_client(raw.0, inj, stop_worker);
            });
            workers.push(jh);
        } else {
            unsafe {
                let _ = CloseHandle(pipe);
            }
        }
    }

    unsafe {
        let _ = CloseHandle(accept_event);
    }
    for jh in workers {
        let _ = jh.join();
    }
    Ok(())
}

/// Entrypoint for `fastdesk-host.exe --elevated-worker`: runs as SYSTEM inside the active user
/// desktop session (`winsta0\default`) and serves elevated input injection over Named Pipe.
pub fn run_elevated_worker() -> Result<()> {
    tracing::info!(
        session_id = "service",
        event = "elevated_worker_started",
        elevated = is_current_process_elevated(),
        pipe = ELEVATED_PIPE_NAME,
        "FastDesk elevated input worker listening on Named Pipe"
    );
    serve_elevated_pipe_loop(ELEVATED_PIPE_NAME, Arc::new(AtomicBool::new(false)), true)
}

static SERVICE_STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static SERVICE_STATUS_HANDLE_RAW: AtomicPtr<core::ffi::c_void> = AtomicPtr::new(ptr::null_mut());

fn report_service_state(
    state: windows::Win32::System::Services::SERVICE_STATUS_CURRENT_STATE,
    wait_hint_ms: u32,
) {
    let raw = SERVICE_STATUS_HANDLE_RAW.load(Ordering::Acquire);
    let handle = SERVICE_STATUS_HANDLE(raw);
    if handle.is_invalid() {
        return;
    }
    let controls = if state == SERVICE_RUNNING {
        SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN
    } else {
        0
    };
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: controls,
        dwWin32ExitCode: 0,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: 0,
        dwWaitHint: wait_hint_ms,
    };
    unsafe {
        let _ = SetServiceStatus(handle, &status);
    }
}

unsafe extern "system" fn service_control_handler(
    control: u32,
    _event_type: u32,
    _event_data: *mut core::ffi::c_void,
    _context: *mut core::ffi::c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            SERVICE_STOP_REQUESTED.store(true, Ordering::Release);
            report_service_state(SERVICE_STOP_PENDING, 3000);
            0
        }
        SERVICE_CONTROL_INTERROGATE => 0,
        _ => 0,
    }
}

fn spawn_system_worker_in_session(session_id: u32) -> Result<HANDLE> {
    let exe_path = std::env::current_exe()?;
    let cmd_line = format!("\"{}\" --elevated-worker", exe_path.display());
    let mut cmd_w = to_wide_null(&cmd_line);
    let mut desktop_w = to_wide_null(r"winsta0\default");

    unsafe {
        let mut proc_token = HANDLE::default();
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_SESSIONID,
            &mut proc_token,
        )
        .map_err(|e| anyhow!("OpenProcessToken failed: {e}"))?;

        let mut dup_token = HANDLE::default();
        let dup_res = DuplicateTokenEx(
            proc_token,
            TOKEN_DUPLICATE | TOKEN_QUERY | TOKEN_ASSIGN_PRIMARY | TOKEN_ADJUST_SESSIONID,
            None,
            SecurityIdentification,
            TokenPrimary,
            &mut dup_token,
        );
        let _ = CloseHandle(proc_token);
        dup_res.map_err(|e| anyhow!("DuplicateTokenEx failed: {e}"))?;

        let sess_val = session_id;
        let set_res = SetTokenInformation(
            dup_token,
            TokenSessionId,
            (&sess_val as *const u32).cast(),
            std::mem::size_of::<u32>() as u32,
        );
        if let Err(err) = set_res {
            let _ = CloseHandle(dup_token);
            return Err(anyhow!("SetTokenInformation(TokenSessionId) failed: {err}"));
        }

        let si = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            lpDesktop: PWSTR(desktop_w.as_mut_ptr()),
            ..Default::default()
        };
        let mut pi = PROCESS_INFORMATION::default();
        let create_res = CreateProcessAsUserW(
            Some(dup_token),
            PCWSTR::null(),
            Some(PWSTR(cmd_w.as_mut_ptr())),
            None,
            None,
            false,
            CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
            None,
            PCWSTR::null(),
            &si,
            &mut pi,
        );
        let _ = CloseHandle(dup_token);
        create_res.map_err(|e| anyhow!("CreateProcessAsUserW failed: {e}"))?;
        let _ = CloseHandle(pi.hThread);
        Ok(pi.hProcess)
    }
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut PWSTR) {
    let svc_w = to_wide_null(SERVICE_NAME);
    let handle = match RegisterServiceCtrlHandlerExW(
        PCWSTR(svc_w.as_ptr()),
        Some(service_control_handler),
        None,
    ) {
        Ok(h) => h,
        Err(_) => return,
    };
    SERVICE_STATUS_HANDLE_RAW.store(handle.0, Ordering::Release);
    report_service_state(SERVICE_START_PENDING, 3000);
    SERVICE_STOP_REQUESTED.store(false, Ordering::Release);
    report_service_state(SERVICE_RUNNING, 0);

    let mut current_session_id = u32::MAX;
    let mut worker_proc: Option<HANDLE> = None;

    while !SERVICE_STOP_REQUESTED.load(Ordering::Acquire) {
        let active_sess = WTSGetActiveConsoleSessionId();
        let worker_dead = match worker_proc {
            Some(h) => WaitForSingleObject(h, 0).0 == 0,
            None => true,
        };

        if active_sess != u32::MAX && (active_sess != current_session_id || worker_dead) {
            if let Some(old_h) = worker_proc.take() {
                let _ = TerminateProcess(old_h, 0);
                let _ = CloseHandle(old_h);
            }
            match spawn_system_worker_in_session(active_sess) {
                Ok(h) => {
                    current_session_id = active_sess;
                    worker_proc = Some(h);
                }
                Err(err) => {
                    tracing::warn!(
                        session_id = "service",
                        event = "spawn_worker_failed",
                        console_session = active_sess,
                        error = %err,
                        "Failed spawning SYSTEM elevated input worker in console session"
                    );
                }
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }

    if let Some(h) = worker_proc.take() {
        let _ = TerminateProcess(h, 0);
        let _ = CloseHandle(h);
    }
    report_service_state(SERVICE_STOPPED, 0);
}

/// Entrypoint for `fastdesk-host.exe --service` started by Windows Service Control Manager (SCM).
pub fn run_windows_service() -> Result<()> {
    let mut svc_w = to_wide_null(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(svc_w.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR::null(),
            lpServiceProc: None,
        },
    ];
    unsafe {
        StartServiceCtrlDispatcherW(table.as_ptr())
            .map_err(|e| anyhow!("StartServiceCtrlDispatcherW failed (run via SCM): {e}"))?;
    }
    Ok(())
}

/// Runs `sc.exe start FastDeskService` cleanly when user clicks Start Service in elevated mode
/// (or reports clear guidance when User isn't Administrator).
pub fn try_start_windows_service_via_sc() -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let out = Command::new("sc.exe")
        .args(["start", SERVICE_NAME])
        .creation_flags(CREATE_NO_WINDOW.0)
        .output()
        .map_err(|e| format!("Không chạy được sc.exe: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        Err(format!(
            "Không start được service (hãy chạy scripts\\install-service.ps1 với quyền Administrator): {} {}",
            stdout.trim(),
            stderr.trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn round_trip_pipe_frames_and_rejects_oversized_frame() {
        let requests = vec![
            PipeRequest::QueryStatus,
            PipeRequest::ReleaseAll,
            PipeRequest::InjectInput(InputEvent::MouseMove {
                x_norm: 32768,
                y_norm: 12000,
            }),
        ];
        let mut buf = Vec::new();
        for req in &requests {
            write_pipe_frame(&mut buf, req).expect("write req");
        }
        let mut cur = Cursor::new(buf);
        for req in &requests {
            let decoded: PipeRequest = read_pipe_frame(&mut cur).expect("read req");
            assert_eq!(&decoded, req);
        }

        let mut bad = Cursor::new(((MAX_PIPE_FRAME_BYTES as u32) + 1).to_le_bytes().to_vec());
        assert!(read_pipe_frame::<_, PipeRequest>(&mut bad).is_err());
    }

    #[test]
    fn detect_uac_secure_desktop_returns_valid_state() {
        let (uac, name) = detect_uac_secure_desktop();
        assert!(!name.is_empty());
        let _ = uac;
    }

    #[test]
    fn named_pipe_server_client_roundtrip() {
        let unique = format!(
            r"\\.\pipe\fastdesk-test-elevated-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let pipe_srv = unique.clone();
        let srv_handle = std::thread::spawn(move || {
            let _ = serve_elevated_pipe_loop(&pipe_srv, stop_srv, false);
        });

        let mut client = ElevatedInputClient::with_pipe_name(&unique);
        let mut connected = false;
        for _ in 0..25 {
            if client.ensure_connected() {
                connected = true;
                break;
            }
            client.last_connect_attempt = None;
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(connected, "client should connect to test named pipe");

        let resp = client
            .exchange(&PipeRequest::QueryStatus)
            .expect("query status ok");
        assert!(matches!(resp, PipeResponse::Status { .. }));

        stop.store(true, Ordering::Release);
        let _ = client.try_release_all();
        client.disconnect();
        let _ = srv_handle.join();
    }

    #[test]
    fn named_pipe_allows_concurrent_status_query_while_client_held() {
        let unique = format!(
            r"\\.\pipe\fastdesk-test-concurrent-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        );
        let stop = Arc::new(AtomicBool::new(false));
        let stop_srv = Arc::clone(&stop);
        let pipe_srv = unique.clone();
        let srv_handle = std::thread::spawn(move || {
            let _ = serve_elevated_pipe_loop(&pipe_srv, stop_srv, false);
        });

        let mut client1 = ElevatedInputClient::with_pipe_name(&unique);
        let mut connected = false;
        for _ in 0..25 {
            if client1.ensure_connected() {
                connected = true;
                break;
            }
            client1.last_connect_attempt = None;
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(connected, "client1 should connect");

        // While client1 holds an open connection, another listener instance must already be ready.
        assert!(
            is_pipe_available(&unique),
            "concurrent listener instance should be available while client1 is connected"
        );
        let mut client2 = ElevatedInputClient::with_pipe_name(&unique);
        assert!(
            client2.ensure_connected(),
            "client2 should connect concurrently"
        );
        let resp2 = client2
            .exchange(&PipeRequest::QueryStatus)
            .expect("client2 concurrent query status ok");
        assert!(matches!(resp2, PipeResponse::Status { .. }));

        let resp1 = client1
            .exchange(&PipeRequest::QueryStatus)
            .expect("client1 query status still works");
        assert!(matches!(resp1, PipeResponse::Status { .. }));

        stop.store(true, Ordering::Release);
        client2.disconnect();
        client1.disconnect();
        let _ = srv_handle.join();
    }
}
