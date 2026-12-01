//! Windows ETW helper: runs as the `SebWatchHelper` Windows Service (or in foreground
//! `--console` / `--pipe <name>` test mode), collects per-PID disk I/O (`DiskIo`) and
//! non-loopback TCP/UDP (`TcpIp` / `UdpIp`) byte counts from a dedicated kernel ETW session,
//! and serves cumulative protocol-1 counters over a local named pipe (`\\.\pipe\sebwatch-net`).

use std::ffi::c_void;
use std::io;
use std::process::ExitCode;
use std::ptr;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use sebwatch_core::windows::net::{PIPE, SERVICE_NAME};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, ERROR_BROKEN_PIPE, ERROR_CALL_NOT_IMPLEMENTED,
    ERROR_FAILED_SERVICE_CONTROLLER_CONNECT, ERROR_IO_PENDING, ERROR_NO_DATA, ERROR_PIPE_CONNECTED,
    ERROR_SUCCESS, GetLastError, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree, NO_ERROR,
    WAIT_OBJECT_0,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FlushFileBuffers, PIPE_ACCESS_OUTBOUND,
    WriteFile,
};
use windows_sys::Win32::System::Console::SetConsoleCtrlHandler;
use windows_sys::Win32::System::Diagnostics::Etw::{
    CONTROLTRACE_HANDLE, CloseTrace, ControlTraceW, EVENT_HEADER_FLAG_64_BIT_HEADER, EVENT_RECORD,
    EVENT_TRACE_CONTROL_STOP, EVENT_TRACE_FLAG_DISK_IO, EVENT_TRACE_FLAG_FILE_IO_INIT,
    EVENT_TRACE_FLAG_NETWORK_TCPIP, EVENT_TRACE_FLAG_PROCESS, EVENT_TRACE_FLAG_THREAD,
    EVENT_TRACE_LOGFILEW, EVENT_TRACE_PROPERTIES, EVENT_TRACE_REAL_TIME_MODE,
    EVENT_TRACE_SYSTEM_LOGGER_MODE, OpenTraceW, PROCESS_TRACE_MODE_EVENT_RECORD,
    PROCESS_TRACE_MODE_REAL_TIME, PROCESSTRACE_HANDLE, ProcessTrace, StartTraceW,
    WNODE_FLAG_TRACED_GUID,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows_sys::Win32::System::Services::{
    RegisterServiceCtrlHandlerExW, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP,
    SERVICE_CONTROL_INTERROGATE, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_RUNNING,
    SERVICE_START_PENDING, SERVICE_STATUS, SERVICE_STATUS_HANDLE, SERVICE_STOP_PENDING,
    SERVICE_STOPPED, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS, SetServiceStatus,
    StartServiceCtrlDispatcherW,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetProcessIdOfThread, INFINITE, OpenThread, ResetEvent, SetEvent,
    THREAD_QUERY_LIMITED_INFORMATION, WaitForMultipleObjects, WaitForSingleObject,
};
use windows_sys::core::GUID;

use crate::etw::{self, Store};

/// Default ETW session name (dedicated system logger, never colliding with `NT Kernel Logger`).
const DEFAULT_SESSION: &str = "SebWatchETW";

/// Dedicated custom GUID for the default `SebWatchETW` session (must not be `SystemTraceControlGuid`).
const DEFAULT_SESSION_GUID: u128 = 0x6b2f7e41_9c5a_4d8e_a31b_7e4c9f2a1d08;

/// Protected DACL on the named pipe:
/// - `SY` (LocalSystem) and `BA` (Administrators): full control
/// - `AU` (Authenticated Users): read-only (can connect with `GENERIC_READ`, cannot create pipe
///   instances, write to the pipe, or modify its ACL)
const PIPE_SDDL: &str = "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;GR;;;AU)";

/// Pipe outbound buffer (64 KiB: fits typical snapshots in a single write).
const PIPE_OUT_BUFFER: u32 = 65_536;

/// Per-client write and flush timeout: one stalled client must never hang the helper.
const CLIENT_TIMEOUT_MS: u32 = 1_000;

/// Global stop event handle (`HANDLE` as `usize`) signalled by SCM or Ctrl+C.
static STOP_EVENT: AtomicUsize = AtomicUsize::new(0);
/// Global SCM status handle (`SERVICE_STATUS_HANDLE` as `usize`) while running as a service.
static SERVICE_HANDLE: AtomicUsize = AtomicUsize::new(0);
/// Current service state reported on `SERVICE_CONTROL_INTERROGATE`.
static SERVICE_STATE: AtomicUsize = AtomicUsize::new(SERVICE_START_PENDING as usize);

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let result = match parse_args(&args) {
        Ok(Mode::Service) => run_service(),
        Ok(Mode::Console { pipe, session }) => run_console(&pipe, &session),
        Err(msg) => Err(io::Error::other(msg)),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("sebwatch-net: {e}");
            ExitCode::FAILURE
        }
    }
}

enum Mode {
    Service,
    Console { pipe: String, session: String },
}

fn parse_args(args: &[String]) -> Result<Mode, String> {
    if args.is_empty() {
        return Ok(Mode::Service);
    }
    let mut console = false;
    let mut pipe: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--console" => {
                console = true;
                i += 1;
            }
            "--pipe" => {
                let value = args
                    .get(i + 1)
                    .ok_or_else(|| "usage: sebwatch-net [--console] [--pipe <name>]".to_string())?;
                pipe = Some(normalize_pipe_name(value));
                i += 2;
            }
            _ => {
                return Err("usage: sebwatch-net [--console] [--pipe <name>]".to_string());
            }
        }
    }
    if !console && pipe.is_none() {
        return Ok(Mode::Service);
    }
    let (pipe, session) = match pipe {
        Some(p) => {
            let suffix = p
                .rsplit('\\')
                .next()
                .filter(|s| !s.is_empty())
                .unwrap_or("test");
            let session = if p.eq_ignore_ascii_case(PIPE) {
                DEFAULT_SESSION.to_string()
            } else {
                format!("{DEFAULT_SESSION}-{suffix}")
            };
            (p, session)
        }
        None => (PIPE.to_string(), DEFAULT_SESSION.to_string()),
    };
    Ok(Mode::Console { pipe, session })
}

// ---------------------------------------------------------------------------
// Windows Service entry point
// ---------------------------------------------------------------------------

fn run_service() -> io::Result<()> {
    let mut name = wide(SERVICE_NAME);
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: name.as_mut_ptr(),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW {
            lpServiceName: ptr::null_mut(),
            lpServiceProc: None,
        },
    ];
    // SAFETY: `table` is properly null-terminated and `name` outlives the call.
    if unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) } == 0 {
        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_FAILED_SERVICE_CONTROLLER_CONNECT as i32) {
            return Err(io::Error::other(
                "not started by the Windows Service Control Manager (try --console or --pipe <name>)",
            ));
        }
        return Err(err);
    }
    Ok(())
}

unsafe extern "system" fn service_main(_argc: u32, _argv: *mut *mut u16) {
    let name = wide(SERVICE_NAME);
    // SAFETY: valid null-terminated service name and handler callback.
    let status_handle =
        unsafe { RegisterServiceCtrlHandlerExW(name.as_ptr(), Some(service_ctrl), ptr::null()) };
    if status_handle.is_null() {
        return;
    }
    SERVICE_HANDLE.store(status_handle as usize, Ordering::Release);
    report_service_status(SERVICE_START_PENDING, 0, 1, 5_000);

    let exit_code = match run_helper(PIPE, DEFAULT_SESSION, true) {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("sebwatch-net: {e}");
            e.raw_os_error().map_or(1, |c| c as u32)
        }
    };

    report_service_status(SERVICE_STOPPED, exit_code, 0, 0);
    SERVICE_HANDLE.store(0, Ordering::Release);
}

unsafe extern "system" fn service_ctrl(
    control: u32,
    _event_type: u32,
    _event_data: *mut c_void,
    _context: *mut c_void,
) -> u32 {
    match control {
        SERVICE_CONTROL_STOP | SERVICE_CONTROL_SHUTDOWN => {
            report_service_status(SERVICE_STOP_PENDING, 0, 2, 5_000);
            signal_stop();
            NO_ERROR
        }
        SERVICE_CONTROL_INTERROGATE => {
            let current = SERVICE_STATE.load(Ordering::Acquire) as u32;
            report_service_status(current, 0, 0, 0);
            NO_ERROR
        }
        _ => ERROR_CALL_NOT_IMPLEMENTED,
    }
}

fn report_service_status(state: u32, exit_code: u32, checkpoint: u32, wait_hint: u32) {
    SERVICE_STATE.store(state as usize, Ordering::Release);
    let handle = SERVICE_HANDLE.load(Ordering::Acquire) as SERVICE_STATUS_HANDLE;
    if handle.is_null() {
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
        dwWin32ExitCode: exit_code,
        dwServiceSpecificExitCode: 0,
        dwCheckPoint: checkpoint,
        dwWaitHint: wait_hint,
    };
    // SAFETY: valid handle returned by RegisterServiceCtrlHandlerExW and initialized struct.
    unsafe {
        SetServiceStatus(handle, &status);
    }
}

// ---------------------------------------------------------------------------
// Foreground console mode
// ---------------------------------------------------------------------------

fn run_console(pipe: &str, session: &str) -> io::Result<()> {
    // SAFETY: valid console control handler callback.
    unsafe {
        SetConsoleCtrlHandler(Some(console_ctrl), 1);
    }
    let result = run_helper(pipe, session, false);
    // SAFETY: unregister our handler before exit.
    unsafe {
        SetConsoleCtrlHandler(Some(console_ctrl), 0);
    }
    result
}

unsafe extern "system" fn console_ctrl(_ctrl_type: u32) -> i32 {
    signal_stop();
    1
}

fn signal_stop() {
    let h = STOP_EVENT.load(Ordering::Acquire) as HANDLE;
    if !h.is_null() {
        // SAFETY: `h` is a live manual-reset event while `run_helper` is active.
        unsafe {
            SetEvent(h);
        }
    }
}

// ---------------------------------------------------------------------------
// Core helper lifecycle (ETW session + named pipe server)
// ---------------------------------------------------------------------------

fn run_helper(pipe_name: &str, session_name: &str, as_service: bool) -> io::Result<()> {
    let stop_event = EventHandle::new(true)?;
    STOP_EVENT.store(stop_event.raw() as usize, Ordering::Release);
    let _clear_stop = Defer::new(|| STOP_EVENT.store(0, Ordering::Release));

    // Claim the named pipe (`FILE_FLAG_FIRST_PIPE_INSTANCE`) FIRST so it acts as our
    // single-instance lock before touching any ETW session (e.g. a stray `--console` invocation
    // must never stop the live `SebWatchHelper` service's `SebWatchETW` session).
    let pipe = PipeServer::create(pipe_name)?;
    let generation = fresh_generation();
    let etw = EtwSession::start(session_name, generation, stop_event.raw())?;

    if as_service {
        report_service_status(SERVICE_RUNNING, 0, 0, 0);
    }

    let serve_result = pipe.serve(&etw, stop_event.raw());

    if as_service {
        report_service_status(SERVICE_STOP_PENDING, 0, 2, 5_000);
    }
    let etw_failed = etw.failed();
    drop(pipe);
    drop(etw);
    serve_result?;
    if etw_failed {
        return Err(io::Error::other("ETW trace session stopped unexpectedly"));
    }
    Ok(())
}

fn fresh_generation() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let pid = u64::from(std::process::id());
    (nanos ^ (pid.rotate_left(32))).max(1)
}

struct Defer<F: FnOnce()>(Option<F>);
impl<F: FnOnce()> Defer<F> {
    fn new(f: F) -> Self {
        Self(Some(f))
    }
}
impl<F: FnOnce()> Drop for Defer<F> {
    fn drop(&mut self) {
        if let Some(f) = self.0.take() {
            f();
        }
    }
}

// ---------------------------------------------------------------------------
// ETW real-time kernel trace session
// ---------------------------------------------------------------------------

struct EtwState {
    store: Mutex<Store>,
    stopping: AtomicBool,
    failed: AtomicBool,
}

struct EtwSession {
    session_name: Vec<u16>,
    session_guid: GUID,
    session_handle: CONTROLTRACE_HANDLE,
    trace_handle: PROCESSTRACE_HANDLE,
    state: Arc<EtwState>,
    worker: Option<JoinHandle<()>>,
    closed: bool,
}

impl EtwSession {
    fn start(name: &str, generation: u64, stop_event: HANDLE) -> io::Result<Self> {
        let session_name = wide(name);
        let session_guid = session_guid_for(name);

        let mut props = TraceProperties::new(&session_name, session_guid);
        let mut session_handle = CONTROLTRACE_HANDLE { Value: 0 };

        // SAFETY: `props` holds `EVENT_TRACE_PROPERTIES` followed by room for `session_name`.
        let mut status = unsafe {
            StartTraceW(
                &mut session_handle,
                session_name.as_ptr(),
                props.as_mut_ptr(),
            )
        };

        // A crashed prior run leaves the kernel session registered: stop it and start fresh.
        if status == ERROR_ALREADY_EXISTS {
            let mut stop_props = TraceProperties::new(&session_name, session_guid);
            // SAFETY: stops the stale session by name.
            let _ = unsafe {
                ControlTraceW(
                    CONTROLTRACE_HANDLE { Value: 0 },
                    session_name.as_ptr(),
                    stop_props.as_mut_ptr(),
                    EVENT_TRACE_CONTROL_STOP,
                )
            };
            props = TraceProperties::new(&session_name, session_guid);
            // SAFETY: retry starting a clean session.
            status = unsafe {
                StartTraceW(
                    &mut session_handle,
                    session_name.as_ptr(),
                    props.as_mut_ptr(),
                )
            };
        }

        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32));
        }

        let state = Arc::new(EtwState {
            store: Mutex::new(Store::new(generation)),
            stopping: AtomicBool::new(false),
            failed: AtomicBool::new(false),
        });

        let mut logger_name = session_name.clone();
        let mut logfile = EVENT_TRACE_LOGFILEW {
            LoggerName: logger_name.as_mut_ptr(),
            BufferCallback: Some(buffer_callback),
            Context: Arc::as_ptr(&state) as *mut c_void,
            ..Default::default()
        };
        logfile.Anonymous1.ProcessTraceMode =
            PROCESS_TRACE_MODE_REAL_TIME | PROCESS_TRACE_MODE_EVENT_RECORD;
        logfile.Anonymous2.EventRecordCallback = Some(event_record_callback);

        // SAFETY: `logfile` is initialized and `state` outlives the consumer thread.
        let trace_handle = unsafe { OpenTraceW(&mut logfile) };
        if trace_handle.Value == usize::MAX as u64 {
            let err = io::Error::last_os_error();
            stop_kernel_session(session_handle, &session_name, session_guid);
            return Err(err);
        }

        let handle_val = trace_handle.Value;
        let worker_state = Arc::clone(&state);
        let stop_raw = stop_event as usize;
        let worker = match thread::Builder::new()
            .name("sebwatch-etw".into())
            .spawn(move || {
                let h = PROCESSTRACE_HANDLE { Value: handle_val };
                // SAFETY: `h` was opened by `OpenTraceW` and `state` remains alive until join.
                unsafe {
                    ProcessTrace(&h, 1, ptr::null(), ptr::null());
                }
                // If `ProcessTrace` exited without us stopping it (e.g. external `logman stop`),
                // wake the pipe server so the service exits with an error instead of serving
                // frozen counters indefinitely.
                if !worker_state.stopping.load(Ordering::Acquire) {
                    worker_state.failed.store(true, Ordering::Release);
                    // SAFETY: `stop_event` outlives `EtwSession`, which joins this thread in Drop.
                    unsafe {
                        SetEvent(stop_raw as HANDLE);
                    }
                }
            }) {
            Ok(worker) => worker,
            Err(err) => {
                stop_kernel_session(session_handle, &session_name, session_guid);
                // SAFETY: `trace_handle` was opened above and `ProcessTrace` never started.
                unsafe {
                    CloseTrace(trace_handle);
                }
                return Err(err);
            }
        };

        Ok(Self {
            session_name,
            session_guid,
            session_handle,
            trace_handle,
            state,
            worker: Some(worker),
            closed: false,
        })
    }

    fn failed(&self) -> bool {
        self.state.failed.load(Ordering::Acquire)
    }

    fn format_snapshot(&self) -> String {
        let mut guard = self
            .state
            .store
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        guard
            .snapshot(env!("CARGO_PKG_VERSION"), Instant::now())
            .format()
    }
}

impl Drop for EtwSession {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        self.closed = true;
        self.state.stopping.store(true, Ordering::Release);
        stop_kernel_session(self.session_handle, &self.session_name, self.session_guid);
        // SAFETY: breaks `ProcessTrace` out of waiting; called at most once.
        unsafe {
            CloseTrace(self.trace_handle);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn stop_kernel_session(handle: CONTROLTRACE_HANDLE, name: &[u16], guid: GUID) {
    let mut props = TraceProperties::new(name, guid);
    // SAFETY: stops the ETW kernel trace session we started.
    unsafe {
        ControlTraceW(
            handle,
            ptr::null(),
            props.as_mut_ptr(),
            EVENT_TRACE_CONTROL_STOP,
        );
    }
}

/// 8-byte-aligned buffer holding `EVENT_TRACE_PROPERTIES` plus the trailing session name slot.
struct TraceProperties {
    buf: Vec<u64>,
}

impl TraceProperties {
    fn new(session_name: &[u16], guid: GUID) -> Self {
        let header_size = std::mem::size_of::<EVENT_TRACE_PROPERTIES>();
        let name_bytes = session_name.len().max(256) * std::mem::size_of::<u16>();
        let total_bytes = header_size + name_bytes;
        let mut buf = vec![0u64; total_bytes.div_ceil(8)];
        let props = unsafe { &mut *(buf.as_mut_ptr().cast::<EVENT_TRACE_PROPERTIES>()) };
        props.Wnode.BufferSize = total_bytes as u32;
        props.Wnode.Flags = WNODE_FLAG_TRACED_GUID;
        props.Wnode.ClientContext = 1; // QPC
        props.Wnode.Guid = guid;
        props.LogFileMode = EVENT_TRACE_REAL_TIME_MODE | EVENT_TRACE_SYSTEM_LOGGER_MODE;
        props.EnableFlags = EVENT_TRACE_FLAG_DISK_IO
            | EVENT_TRACE_FLAG_FILE_IO_INIT
            | EVENT_TRACE_FLAG_NETWORK_TCPIP
            | EVENT_TRACE_FLAG_PROCESS
            | EVENT_TRACE_FLAG_THREAD;
        props.BufferSize = 64; // 64 KiB per kernel buffer
        props.MinimumBuffers = 4;
        props.MaximumBuffers = 32;
        props.FlushTimer = 1; // flush every 1 s so SebWatch's 2 s refresh stays current
        props.LoggerNameOffset = header_size as u32;
        props.LogFileNameOffset = 0;
        Self { buf }
    }

    fn as_mut_ptr(&mut self) -> *mut EVENT_TRACE_PROPERTIES {
        self.buf.as_mut_ptr().cast()
    }
}

fn session_guid_for(name: &str) -> GUID {
    if name == DEFAULT_SESSION {
        return GUID::from_u128(DEFAULT_SESSION_GUID);
    }
    // Derive a deterministic distinct GUID for custom `--pipe` test sessions so they never
    // collide with the installed service's `SebWatchETW` session.
    let mut hash: u128 = DEFAULT_SESSION_GUID;
    for b in name.bytes() {
        hash = hash
            .wrapping_mul(0x0100_0000_01b3)
            .wrapping_add(u128::from(b));
    }
    GUID::from_u128(hash)
}

fn guid_to_u128(g: GUID) -> u128 {
    (u128::from(g.data1) << 96)
        | (u128::from(g.data2) << 80)
        | (u128::from(g.data3) << 64)
        | u128::from(u64::from_be_bytes(g.data4))
}

unsafe extern "system" fn buffer_callback(logfile: *mut EVENT_TRACE_LOGFILEW) -> u32 {
    if logfile.is_null() {
        return 0;
    }
    // SAFETY: `Context` points to `EtwState`, which outlives `ProcessTrace`.
    let ctx = unsafe { (*logfile).Context };
    if ctx.is_null() {
        return 0;
    }
    let state = unsafe { &*(ctx as *const EtwState) };
    u32::from(!state.stopping.load(Ordering::Acquire))
}

unsafe extern "system" fn event_record_callback(record: *mut EVENT_RECORD) {
    if record.is_null() {
        return;
    }
    // SAFETY: `record` is provided by ETW for the duration of this callback.
    let rec = unsafe { &*record };
    if rec.UserContext.is_null() || rec.UserData.is_null() || rec.UserDataLength == 0 {
        return;
    }
    let provider = guid_to_u128(rec.EventHeader.ProviderId);
    let opcode = rec.EventHeader.EventDescriptor.Opcode;
    let pointer_size = if u32::from(rec.EventHeader.Flags) & EVENT_HEADER_FLAG_64_BIT_HEADER != 0 {
        8
    } else {
        4
    };
    // SAFETY: `UserData` points to `UserDataLength` readable bytes.
    let data = unsafe {
        std::slice::from_raw_parts(rec.UserData.cast::<u8>(), rec.UserDataLength as usize)
    };
    let Some(event) = etw::parse_event(provider, opcode, pointer_size, data) else {
        return;
    };
    // SAFETY: `UserContext` is the `EtwState` pointer kept alive until `ProcessTrace` joins.
    let state = unsafe { &*(rec.UserContext as *const EtwState) };
    let mut store = state
        .store
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    store.apply(
        event,
        rec.EventHeader.ProcessId,
        rec.EventHeader.ThreadId,
        Instant::now(),
        resolve_tid_os,
    );
}

fn resolve_tid_os(tid: u32) -> Option<u32> {
    // SAFETY: query-only open of a thread handle, closed immediately.
    let h = unsafe { OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, tid) };
    if h.is_null() {
        return None;
    }
    // SAFETY: valid thread handle.
    let pid = unsafe { GetProcessIdOfThread(h) };
    // SAFETY: handle opened above.
    unsafe {
        CloseHandle(h);
    }
    (pid != 0).then_some(pid)
}

// ---------------------------------------------------------------------------
// Named pipe server (single persistent instance, restricted DACL, cancellable flush)
// ---------------------------------------------------------------------------

struct PipeServer {
    pipe: HANDLE,
    io_event: EventHandle,
    flusher: Flusher,
}

impl PipeServer {
    fn create(name: &str) -> io::Result<Self> {
        let wide_name = wide(name);
        let wide_sddl = wide(PIPE_SDDL);
        let mut sd: PSECURITY_DESCRIPTOR = ptr::null_mut();
        // SAFETY: converts our static SDDL string into a LocalAlloc security descriptor.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide_sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                ptr::null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        let sa = SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: sd,
            bInheritHandle: 0,
        };
        // SAFETY: `FILE_FLAG_FIRST_PIPE_INSTANCE` refuses to attach to an existing pipe (prevents
        // unprivileged pre-creation / hijacking), and `nMaxInstances = 1` keeps the single handle
        // alive for the lifetime of the server so no second instance can ever be created.
        let pipe = unsafe {
            CreateNamedPipeW(
                wide_name.as_ptr(),
                PIPE_ACCESS_OUTBOUND | FILE_FLAG_FIRST_PIPE_INSTANCE | FILE_FLAG_OVERLAPPED,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_OUT_BUFFER,
                0,
                CLIENT_TIMEOUT_MS,
                &sa,
            )
        };
        // SAFETY: `sd` was allocated by `ConvertStringSecurityDescriptorToSecurityDescriptorW`.
        unsafe {
            LocalFree(sd as HLOCAL);
        }
        if pipe == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        let io_event = match EventHandle::new(true) {
            Ok(ev) => ev,
            Err(e) => {
                // SAFETY: valid handle created above.
                unsafe {
                    CloseHandle(pipe);
                }
                return Err(e);
            }
        };
        let flusher = match Flusher::new(pipe) {
            Ok(f) => f,
            Err(e) => {
                // SAFETY: valid handle created above.
                unsafe {
                    CloseHandle(pipe);
                }
                return Err(e);
            }
        };
        Ok(Self {
            pipe,
            io_event,
            flusher,
        })
    }

    fn serve(&self, etw: &EtwSession, stop_event: HANDLE) -> io::Result<()> {
        loop {
            // Check stop before accepting so a stop signalled during a client write or by an
            // unexpected ETW worker exit takes effect immediately.
            // SAFETY: `stop_event` is valid for the duration of `serve`.
            if unsafe { WaitForSingleObject(stop_event, 0) } == WAIT_OBJECT_0 {
                return Ok(());
            }
            match self.accept_one(stop_event)? {
                Accept::Stopped => return Ok(()),
                Accept::Retry => continue,
                Accept::Connected => {}
            }
            let payload = etw.format_snapshot();
            if self.write_all(payload.as_bytes(), stop_event) {
                // Wait up to CLIENT_TIMEOUT_MS for the client to drain the buffer before
                // disconnecting, so normal readers never lose unread bytes while a stalled client
                // is cancelled promptly.
                self.flusher.flush_with_timeout(stop_event);
            }
            // SAFETY: disconnects the served client so the handle can accept the next one.
            unsafe {
                DisconnectNamedPipe(self.pipe);
            }
        }
    }

    fn accept_one(&self, stop_event: HANDLE) -> io::Result<Accept> {
        self.io_event.reset();
        let mut overlapped = OVERLAPPED {
            hEvent: self.io_event.raw(),
            ..Default::default()
        };
        // SAFETY: `self.pipe` was opened with `FILE_FLAG_OVERLAPPED`.
        let ok = unsafe { ConnectNamedPipe(self.pipe, &mut overlapped) };
        if ok != 0 {
            return Ok(Accept::Connected);
        }
        // SAFETY: reading thread-local Win32 error immediately after failure.
        let err = unsafe { GetLastError() };
        match err {
            ERROR_PIPE_CONNECTED => Ok(Accept::Connected),
            ERROR_IO_PENDING => {
                let handles = [self.io_event.raw(), stop_event];
                // SAFETY: both event handles are valid for the duration of the wait.
                let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) };
                if wait == WAIT_OBJECT_0 {
                    let mut transferred = 0u32;
                    // SAFETY: `overlapped` completed on `self.pipe`.
                    let done =
                        unsafe { GetOverlappedResult(self.pipe, &overlapped, &mut transferred, 1) };
                    if done != 0 {
                        Ok(Accept::Connected)
                    } else {
                        Ok(Accept::Retry)
                    }
                } else {
                    cancel_overlapped(self.pipe, &overlapped);
                    Ok(Accept::Stopped)
                }
            }
            ERROR_NO_DATA | ERROR_BROKEN_PIPE => {
                // Client connected and left before we called `ConnectNamedPipe`.
                unsafe {
                    DisconnectNamedPipe(self.pipe);
                }
                Ok(Accept::Retry)
            }
            _ => Err(io::Error::from_raw_os_error(err as i32)),
        }
    }

    fn write_all(&self, mut data: &[u8], stop_event: HANDLE) -> bool {
        let deadline = Instant::now() + Duration::from_millis(u64::from(CLIENT_TIMEOUT_MS));
        while !data.is_empty() {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                return false;
            };
            let timeout_ms = remaining.as_millis().min(u128::from(CLIENT_TIMEOUT_MS)) as u32;
            let chunk_len = data.len().min(PIPE_OUT_BUFFER as usize) as u32;
            self.io_event.reset();
            let mut overlapped = OVERLAPPED {
                hEvent: self.io_event.raw(),
                ..Default::default()
            };
            let mut written = 0u32;
            // SAFETY: `data` stays valid until the overlapped I/O completes or is cancelled.
            let ok = unsafe {
                WriteFile(
                    self.pipe,
                    data.as_ptr(),
                    chunk_len,
                    &mut written,
                    &mut overlapped,
                )
            };
            if ok != 0 {
                if written == 0 {
                    return false;
                }
                data = &data[written as usize..];
                continue;
            }
            // SAFETY: reading thread-local Win32 error immediately after failure.
            let err = unsafe { GetLastError() };
            if err != ERROR_IO_PENDING {
                return false;
            }
            let handles = [self.io_event.raw(), stop_event];
            // SAFETY: both handles are valid.
            let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, timeout_ms) };
            if wait == WAIT_OBJECT_0 {
                // SAFETY: `overlapped` signalled completion.
                if unsafe { GetOverlappedResult(self.pipe, &overlapped, &mut written, 1) } == 0
                    || written == 0
                {
                    return false;
                }
                data = &data[written as usize..];
            } else {
                cancel_overlapped(self.pipe, &overlapped);
                return false;
            }
        }
        true
    }
}

impl Drop for PipeServer {
    fn drop(&mut self) {
        self.flusher.shutdown();
        // SAFETY: `self.pipe` is valid and closed once here after flusher exits.
        unsafe {
            CloseHandle(self.pipe);
        }
    }
}

enum Accept {
    Connected,
    Retry,
    Stopped,
}

fn cancel_overlapped(handle: HANDLE, overlapped: &OVERLAPPED) {
    let mut transferred = 0u32;
    // SAFETY: cancelling and waiting for `overlapped` ensures the kernel is done referencing our
    // stack `OVERLAPPED` and buffer before they leave scope.
    unsafe {
        CancelIoEx(handle, overlapped);
        GetOverlappedResult(handle, overlapped, &mut transferred, 1);
    }
}

/// Persistent single worker thread that calls synchronous `FlushFileBuffers` so the server can
/// cancel a stalled flush via `CancelIoEx(pipe, NULL)` after `CLIENT_TIMEOUT_MS` or on shutdown.
struct Flusher {
    pipe: HANDLE,
    shared: Arc<(Mutex<FlushCmd>, Condvar)>,
    done_event: EventHandle,
    worker: Option<JoinHandle<()>>,
}

#[derive(Default)]
struct FlushCmd {
    pending: bool,
    cancelled: bool,
    exit: bool,
}

impl Flusher {
    fn new(pipe: HANDLE) -> io::Result<Self> {
        let done_event = EventHandle::new(true)?;
        let shared = Arc::new((Mutex::new(FlushCmd::default()), Condvar::new()));
        let worker_shared = Arc::clone(&shared);
        let pipe_raw = pipe as usize;
        let done_raw = done_event.raw() as usize;
        let worker = thread::Builder::new()
            .name("sebwatch-pipe-flush".into())
            .spawn(move || {
                let (lock, cv) = &*worker_shared;
                let mut cmd = lock.lock().unwrap_or_else(|p| p.into_inner());
                loop {
                    while !cmd.pending && !cmd.exit {
                        cmd = cv.wait(cmd).unwrap_or_else(|p| p.into_inner());
                    }
                    if cmd.exit {
                        return;
                    }
                    cmd.pending = false;
                    let cancelled = cmd.cancelled;
                    drop(cmd);
                    // SAFETY: `pipe_raw` stays open until `Flusher::shutdown` joins this thread.
                    unsafe {
                        if !cancelled {
                            FlushFileBuffers(pipe_raw as HANDLE);
                        }
                        SetEvent(done_raw as HANDLE);
                    }
                    cmd = lock.lock().unwrap_or_else(|p| p.into_inner());
                }
            })?;
        Ok(Self {
            pipe,
            shared,
            done_event,
            worker: Some(worker),
        })
    }

    fn flush_with_timeout(&self, stop_event: HANDLE) {
        self.done_event.reset();
        {
            let (lock, cv) = &*self.shared;
            let mut cmd = lock.lock().unwrap_or_else(|p| p.into_inner());
            cmd.pending = true;
            cmd.cancelled = false;
            cv.notify_one();
        }
        let handles = [self.done_event.raw(), stop_event];
        // SAFETY: both event handles are valid.
        let wait = unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, CLIENT_TIMEOUT_MS) };
        if wait == WAIT_OBJECT_0 {
            return;
        }
        // Timeout or service stop: mark cancelled and retry `CancelIoEx` with a strict upper
        // bound so a stalled client can never hang SCM stop.
        {
            let (lock, _) = &*self.shared;
            let mut cmd = lock.lock().unwrap_or_else(|p| p.into_inner());
            cmd.cancelled = true;
        }
        for _ in 0..50 {
            // SAFETY: cancels any pending I/O on `self.pipe` across threads in this process.
            unsafe {
                CancelIoEx(self.pipe, ptr::null());
                if WaitForSingleObject(self.done_event.raw(), 10) == WAIT_OBJECT_0 {
                    return;
                }
            }
        }
        // Still blocked: break the pipe connection directly to force `FlushFileBuffers` out.
        // SAFETY: `self.pipe` stays open until `Drop` after `Flusher::shutdown`.
        unsafe {
            DisconnectNamedPipe(self.pipe);
            CancelIoEx(self.pipe, ptr::null());
            WaitForSingleObject(self.done_event.raw(), 500);
        }
    }

    fn shutdown(&mut self) {
        {
            let (lock, cv) = &*self.shared;
            let mut cmd = lock.lock().unwrap_or_else(|p| p.into_inner());
            cmd.cancelled = true;
            cmd.exit = true;
            cv.notify_one();
        }
        // SAFETY: break any in-flight flush before joining the worker.
        unsafe {
            DisconnectNamedPipe(self.pipe);
            CancelIoEx(self.pipe, ptr::null());
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Normalizes a `--pipe` CLI argument: a bare name like `sebwatch-test` becomes
/// `\\.\pipe\sebwatch-test`, while a full `\\.\pipe\...` path is kept as-is.
fn normalize_pipe_name(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with(r"\\.\pipe\") {
        name.to_string()
    } else {
        format!(r"\\.\pipe\{}", name.trim_start_matches('\\'))
    }
}

struct EventHandle(HANDLE);

impl EventHandle {
    fn new(manual_reset: bool) -> io::Result<Self> {
        // SAFETY: anonymous local event, initially non-signalled.
        let h = unsafe { CreateEventW(ptr::null(), i32::from(manual_reset), 0, ptr::null()) };
        if h.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(h))
        }
    }

    fn raw(&self) -> HANDLE {
        self.0
    }

    fn reset(&self) {
        // SAFETY: valid event handle.
        unsafe {
            ResetEvent(self.0);
        }
    }
}

impl Drop for EventHandle {
    fn drop(&mut self) {
        // SAFETY: valid event handle owned by this wrapper.
        unsafe {
            CloseHandle(self.0);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

#[cfg(test)]
mod tests {
    use super::normalize_pipe_name;

    #[test]
    fn normalizes_pipe_names() {
        assert_eq!(
            normalize_pipe_name("sebwatch-net"),
            r"\\.\pipe\sebwatch-net"
        );
        assert_eq!(
            normalize_pipe_name(r"\\.\pipe\custom-test"),
            r"\\.\pipe\custom-test"
        );
        assert_eq!(normalize_pipe_name(r"\\.\PIPE\Upper"), r"\\.\PIPE\Upper");
    }
}
