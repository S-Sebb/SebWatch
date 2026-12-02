//! End and Kill on Windows, which has neither SIGTERM nor a group to kill at once. End posts
//! `WM_CLOSE` to the windows of the app's processes (what `taskkill` without `/F` does) and stops
//! its services; Kill terminates its processes, newest first so children go before the parents
//! that would start them again, then the children they start while it works. Only the user's own
//! processes, as on Linux, even where SebWatch runs elevated.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::{Duration, Instant};

use sebwatch_core::host::Host;
use sebwatch_core::windows::Windows;
use sebwatch_core::windows::apps;
use sebwatch_core::windows::ntprocess::{self, NtProcess};
use windows_sys::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_DEPENDENT_SERVICES_RUNNING, ERROR_SERVICE_CANNOT_ACCEPT_CTRL,
    ERROR_SERVICE_NOT_ACTIVE, FILETIME, HANDLE, HWND, LPARAM, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::{
    GetLengthSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, ControlService, OpenSCManagerW, OpenServiceW, QueryServiceStatus,
    SC_HANDLE, SC_MANAGER_CONNECT, SERVICE_CONTROL_STOP, SERVICE_QUERY_STATUS, SERVICE_STATUS,
    SERVICE_STOP, SERVICE_STOPPED,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, OpenProcess, OpenProcessToken,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess,
    WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetClassNameW, GetWindowThreadProcessId, PostMessageW, WM_CLOSE,
};
use windows_sys::core::BOOL;

use crate::ending::Endable;
use crate::i18n;

#[cfg(test)]
const SYSTEM_PROCESS: &str = "System process";
#[cfg(test)]
const OTHER_USER: &str = "Another user's";
#[cfg(test)]
const EXITED: &str = "Nothing to end: it has exited.";

fn system_process() -> &'static str {
    i18n::pick("System process", "系统进程")
}
fn other_user() -> &'static str {
    i18n::pick("Another user's", "属于其他用户")
}
fn needs_admin() -> &'static str {
    i18n::pick("Needs admin", "需要管理员权限")
}
fn no_window() -> &'static str {
    i18n::pick("No window", "没有窗口")
}
// Shared with Linux, so both say the same.
fn exited() -> &'static str {
    i18n::pick("Nothing to end: it has exited.", "无法结束：进程已退出。")
}
fn empty() -> &'static str {
    i18n::pick(
        "Nothing to end: no process runs in it.",
        "无法结束：其中没有运行中的进程。",
    )
}

/// Refused: Windows can't run without them (ending one stops the PC with a blue screen), or,
/// for the window manager, restarts it at once under an account of its own.
const CRITICAL: [&str; 7] = [
    "csrss.exe",
    "wininit.exe",
    "winlogon.exe",
    "smss.exe",
    "lsass.exe",
    "services.exe",
    "dwm.exe",
];

/// The desktop's own processes: End asks first.
const DESKTOP: [&str; 3] = ["explorer.exe", "sihost.exe", "shellexperiencehost.exe"];

/// The window a Store app's frame is, in ApplicationFrameHost; the app's own window is its child.
const FRAME: &str = "ApplicationFrameWindow";

/// How long Kill keeps looking for children started while it works.
const KILL_CHASE: Duration = Duration::from_millis(1500);

pub struct Plan {
    /// An app's: Kill ends the children its processes start meanwhile too.
    chase: bool,
    /// Every process running when the plan was made: the chase leaves them, so Explorer's or a
    /// terminal's earlier children, apps of their own, stay.
    existed: HashSet<(u32, u64)>,
    /// The services End stops; for a service row, every service its processes run.
    services: Vec<String>,
    /// Newest first. Held open, so a PID reused meanwhile is never touched.
    processes: Vec<Process>,
    /// What Kill terminated beyond `processes`, held until they have gone.
    chased: RefCell<Vec<Process>>,
    /// Why Kill can't where End can: a service's process is the system's.
    kill_refused: Option<&'static str>,
    /// Part of the desktop (Explorer, the shell host): End asks first.
    pub desktop: bool,
}

struct Process {
    pid: u32,
    create_time: u64,
    handle: OwnedHandle,
}

impl Plan {
    /// Why Kill can't where End can, for the menu.
    pub fn kill_refused(&self) -> Option<&str> {
        self.kill_refused
    }
}

impl Process {
    fn running(&self) -> bool {
        // SAFETY: a handle opened with SYNCHRONIZE; a 0 ms wait only checks.
        unsafe { WaitForSingleObject(self.handle.as_raw_handle(), 0) == WAIT_TIMEOUT }
    }
}

/// This PC: its process table grouped as the reader groups it, read again when it is older
/// than a reading.
pub struct System {
    host: RefCell<Windows>,
    read: RefCell<Option<Instant>>,
    /// This user's SID.
    user: Option<Vec<u8>>,
}

impl System {
    pub fn new() -> Self {
        Self {
            host: RefCell::new(Windows::new()),
            read: RefCell::new(None),
            // SAFETY: the pseudo-handle of this process needs no closing.
            user: token_user(unsafe { GetCurrentProcess() }),
        }
    }

    /// What End and Kill would act on, or why there is nothing to.
    pub fn plan(&self, what: &Endable) -> Result<Plan, String> {
        if let Endable::Nothing(why) = what {
            return Err(why.clone());
        }
        self.refresh();
        let host = self.host.borrow();
        let table = host.table();
        let session = own_session(table);
        let (mut members, groups): (Vec<&NtProcess>, &[_]) = match what {
            Endable::Process { pid, start } => {
                // Gone, or its PID now another process's.
                let p = table
                    .iter()
                    .find(|p| p.pid == *pid && p.create_time == *start);
                (vec![p.ok_or_else(exited)?], &[])
            }
            Endable::Groups(groups) => {
                let pids: HashSet<u32> = groups.iter().flat_map(|g| host.pids(g)).collect();
                let members = table.iter().filter(|p| pids.contains(&p.pid)).collect();
                (members, groups)
            }
            Endable::Nothing(_) => unreachable!(),
        };
        if members.iter().any(|p| critical(p)) {
            return Err(system_process().into());
        }
        members.sort_by_key(|p| std::cmp::Reverse(p.create_time));

        let mut refusal = None;
        let mut processes = Vec::new();
        for p in &members {
            match self.open(p, session) {
                Ok(handle) => processes.push(Process {
                    pid: p.pid,
                    create_time: p.create_time,
                    handle,
                }),
                Err(why) => refusal = Some(why),
            }
        }
        let mut services = Vec::new();
        let service_row = groups
            .iter()
            .any(|g| g.as_os_str().to_string_lossy().starts_with("svc:"));
        if service_row {
            let running = apps::services();
            for p in &members {
                for service in running.get(&p.pid).into_iter().flatten() {
                    match service_handle(&service.name, SERVICE_STOP) {
                        Some(_) => services.push(service.name.clone()),
                        None => refusal = Some(needs_admin()),
                    }
                }
            }
        }
        if processes.is_empty() && services.is_empty() {
            return Err(match (refusal, what) {
                (Some(why), _) => why.into(),
                (None, Endable::Process { .. }) => exited().into(),
                _ => empty().into(),
            });
        }
        Ok(Plan {
            chase: !groups.is_empty(),
            existed: table.iter().map(|p| (p.pid, p.create_time)).collect(),
            kill_refused: processes.is_empty().then(other_user),
            services,
            processes,
            chased: RefCell::new(Vec::new()),
            desktop: members
                .iter()
                .any(|p| DESKTOP.contains(&lower(&p.name).as_str())),
        })
    }

    /// Asks it to stop: its services stopped, its windows closed. "No window" when neither
    /// was asked.
    pub fn end(&self, plan: &Plan) -> Result<(), String> {
        let mut failed = None;
        let mut asked = false;
        for name in &plan.services {
            match stop_service(name) {
                Ok(()) => asked = true,
                Err(why) => failed = Some(why),
            }
        }
        let pids: HashSet<u32> = plan.processes.iter().map(|p| p.pid).collect();
        for window in windows_of(&pids) {
            // SAFETY: a window handle from the enumeration; one gone since fails, no harm.
            asked |= unsafe { PostMessageW(window, WM_CLOSE, 0, 0) } != 0;
        }
        match (failed, asked) {
            (Some(why), _) => Err(why),
            (None, true) => Ok(()),
            (None, false) => Err(no_window().into()),
        }
    }

    /// Stops it at once: every process terminated, then for an app the children they start
    /// meanwhile, for up to [`KILL_CHASE`].
    pub fn kill(&self, plan: &Plan) -> Result<(), String> {
        if let Some(why) = plan.kill_refused {
            return Err(why.into());
        }
        let mut failed = None;
        for p in &plan.processes {
            if let Err(why) = terminate(&p.handle) {
                failed = Some(why);
            }
        }
        if plan.chase {
            let mut seen = plan
                .processes
                .iter()
                .map(|p| (p.pid, p.create_time))
                .collect();
            let deadline = Instant::now() + KILL_CHASE;
            while Instant::now() < deadline {
                let Ok(table) = ntprocess::read() else { break };
                let mut new = children(&table, &mut seen, &plan.existed);
                if new.is_empty() {
                    break;
                }
                new.sort_by_key(|p| std::cmp::Reverse(p.create_time));
                let session = own_session(&table);
                // Not ours to end, as at the plan: left running, as on Linux.
                for p in new.into_iter().filter(|p| !critical(p)) {
                    let Ok(handle) = self.open(p, session) else {
                        continue;
                    };
                    if let Err(why) = terminate(&handle) {
                        failed = Some(why);
                    }
                    plan.chased.borrow_mut().push(Process {
                        pid: p.pid,
                        create_time: p.create_time,
                        handle,
                    });
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        }
        match failed {
            Some(why) if self.alive(plan) => Err(why),
            _ => Ok(()),
        }
    }

    /// Whether any of it still runs. A service row has ended when its services have stopped,
    /// even where the process they ran in hosts others and lives on.
    pub fn alive(&self, plan: &Plan) -> bool {
        if !plan.services.is_empty() {
            return plan.services.iter().any(|name| service_running(name));
        }
        plan.processes.iter().any(Process::running)
            || plan.chased.borrow().iter().any(Process::running)
    }

    /// Reads the table again unless the last read is from this reading.
    fn refresh(&self) {
        let mut read = self.read.borrow_mut();
        if read.is_some_and(|at| at.elapsed() < Duration::from_millis(500)) {
            return;
        }
        if self.host.borrow_mut().refresh().is_ok() {
            *read = Some(Instant::now());
        }
    }

    /// A handle to end `p` with, or why it isn't ours to end. `session` is ours, to tell an
    /// elevated process of ours from another user's where its token can't be read.
    fn open(&self, p: &NtProcess, session: Option<u32>) -> Result<OwnedHandle, &'static str> {
        let query = open(p.pid, PROCESS_QUERY_LIMITED_INFORMATION);
        let owner = query.as_ref().and_then(|h| token_user(h.as_raw_handle()));
        let mine = match (&owner, &self.user) {
            (Some(owner), Some(user)) => Some(owner == user),
            _ => None,
        };
        // A token this user can't read is an elevated process's in this session, another
        // user's elsewhere.
        if !mine.unwrap_or(p.session != 0 && Some(p.session) == session) {
            return Err(other_user());
        }
        let access = PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
        let handle = open(p.pid, access).ok_or_else(needs_admin)?;
        // The PID may have been reused since the table was read.
        if created(&handle) != Some(p.create_time) {
            return Err(exited());
        }
        Ok(handle)
    }
}

fn own_session(table: &[NtProcess]) -> Option<u32> {
    let me = std::process::id();
    table.iter().find(|p| p.pid == me).map(|p| p.session)
}

/// The idle process, System and the processes Windows can't do without.
fn critical(p: &NtProcess) -> bool {
    p.pid <= 4 || CRITICAL.contains(&lower(&p.name).as_str())
}

/// Processes in `table` started by one in `seen` (PID and start) and not in `existed`, added to
/// `seen`: the children a killed process started since the plan, and theirs. A parent's PID
/// reused by another process doesn't count.
fn children<'a>(
    table: &'a [NtProcess],
    seen: &mut HashMap<u32, u64>,
    existed: &HashSet<(u32, u64)>,
) -> Vec<&'a NtProcess> {
    let mut new = Vec::new();
    loop {
        let parent_is_seen = |p: &NtProcess| {
            let Some(&started) = seen.get(&p.parent) else {
                return false;
            };
            let reused = table
                .iter()
                .any(|q| q.pid == p.parent && q.create_time != started);
            started <= p.create_time && !reused
        };
        let found: Vec<&NtProcess> = table
            .iter()
            .filter(|p| {
                let key = (p.pid, p.create_time);
                seen.get(&p.pid) != Some(&p.create_time)
                    && !existed.contains(&key)
                    && parent_is_seen(p)
            })
            .collect();
        if found.is_empty() {
            return new;
        }
        seen.extend(found.iter().map(|p| (p.pid, p.create_time)));
        new.extend(found);
    }
}

fn lower(name: &str) -> String {
    name.to_lowercase()
}

fn open(pid: u32, access: u32) -> Option<OwnedHandle> {
    // SAFETY: OpenProcess only opens; a null handle is the error.
    let handle = unsafe { OpenProcess(access, 0, pid) };
    // SAFETY: a handle just opened, owned from here on.
    (!handle.is_null()).then(|| unsafe { OwnedHandle::from_raw_handle(handle) })
}

/// When the process started, as the table gives it.
fn created(process: &OwnedHandle) -> Option<u64> {
    let mut times: [FILETIME; 4] = unsafe { std::mem::zeroed() };
    let [c, e, k, u] = &mut times;
    // SAFETY: a process handle with query rights and four times to fill.
    let ok = unsafe { GetProcessTimes(process.as_raw_handle(), c, e, k, u) } != 0;
    ok.then(|| u64::from(c.dwHighDateTime) << 32 | u64::from(c.dwLowDateTime))
}

/// The SID of the user the process runs as.
fn token_user(process: HANDLE) -> Option<Vec<u8>> {
    let mut token = std::ptr::null_mut();
    // SAFETY: a process handle with query rights; the token is closed below.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    // SAFETY: the token just opened.
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    // 8-byte aligned for TOKEN_USER; a SID is at most 68 bytes.
    let mut buf = [0u64; 32];
    let mut len = 0;
    // SAFETY: the buffer holds the size given.
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            std::mem::size_of_val(&buf) as u32,
            &mut len,
        )
    };
    if ok == 0 {
        return None;
    }
    // SAFETY: the call filled a TOKEN_USER whose SID points into the buffer.
    unsafe {
        let sid = (*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let len = GetLengthSid(sid) as usize;
        Some(std::slice::from_raw_parts(sid.cast::<u8>(), len).to_vec())
    }
}

/// The windows End closes for `pids`: their top-level windows but the input method's, which
/// every windowed process has and which aren't the app's, and the frame ApplicationFrameHost
/// draws around a Store app, whose own window is the frame's child.
fn windows_of(pids: &HashSet<u32>) -> Vec<HWND> {
    struct Search<'a> {
        pids: &'a HashSet<u32>,
        found: Vec<HWND>,
    }
    unsafe extern "system" fn each(window: HWND, search: LPARAM) -> BOOL {
        // SAFETY: the search passed below, alive for the whole enumeration.
        let search = unsafe { &mut *(search as *mut Search) };
        let class = class_name(window);
        let ours = if search.pids.contains(&pid_of(window)) {
            class != "IME" && class != "MSCTFIME UI"
        } else {
            class == FRAME && frames(window, search.pids)
        };
        if ours {
            search.found.push(window);
        }
        1
    }
    let mut search = Search {
        pids,
        found: Vec::new(),
    };
    // SAFETY: the callback only reads windows and writes to `search`, which outlives the call.
    unsafe { EnumWindows(Some(each), &mut search as *mut Search as LPARAM) };
    search.found
}

/// Whether a child window of `frame` belongs to one of `pids`.
fn frames(frame: HWND, pids: &HashSet<u32>) -> bool {
    struct Search<'a> {
        pids: &'a HashSet<u32>,
        found: bool,
    }
    unsafe extern "system" fn each(child: HWND, search: LPARAM) -> BOOL {
        // SAFETY: the search passed below, alive for the whole enumeration.
        let search = unsafe { &mut *(search as *mut Search) };
        search.found = search.pids.contains(&pid_of(child));
        BOOL::from(!search.found)
    }
    let mut search = Search { pids, found: false };
    // SAFETY: as in `windows_of`.
    unsafe { EnumChildWindows(frame, Some(each), &mut search as *mut Search as LPARAM) };
    search.found
}

fn pid_of(window: HWND) -> u32 {
    let mut pid = 0;
    // SAFETY: a window handle from an enumeration.
    unsafe { GetWindowThreadProcessId(window, &mut pid) };
    pid
}

fn class_name(window: HWND) -> String {
    let mut class = [0u16; 64];
    // SAFETY: the buffer holds the length given.
    let len = unsafe { GetClassNameW(window, class.as_mut_ptr(), class.len() as i32) };
    String::from_utf16_lossy(&class[..len.max(0) as usize])
}

fn terminate(process: &OwnedHandle) -> Result<(), String> {
    // SAFETY: a handle opened with PROCESS_TERMINATE.
    if unsafe { TerminateProcess(process.as_raw_handle(), 1) } != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    // SAFETY: as above; a process that has exited already is what Kill wanted.
    match unsafe { WaitForSingleObject(process.as_raw_handle(), 0) } == WAIT_TIMEOUT {
        true => Err(reason(&error)),
        false => Ok(()),
    }
}

/// An open service handle, closed on drop.
struct Service(SC_HANDLE);

impl Drop for Service {
    fn drop(&mut self) {
        // SAFETY: a handle OpenServiceW gave.
        unsafe { CloseServiceHandle(self.0) };
    }
}

/// The service opened with `access`, None where this user may not.
fn service_handle(name: &str, access: u32) -> Option<Service> {
    let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: the local service manager, closed below.
    let scm = unsafe { OpenSCManagerW(std::ptr::null(), std::ptr::null(), SC_MANAGER_CONNECT) };
    if scm.is_null() {
        return None;
    }
    // SAFETY: an open manager and a NUL-terminated name.
    let service = unsafe { OpenServiceW(scm, wide.as_ptr(), access) };
    // SAFETY: the manager opened above; the service handle stays valid without it.
    unsafe { CloseServiceHandle(scm) };
    (!service.is_null()).then_some(Service(service))
}

/// Asks the service to stop; one stopped already is fine.
fn stop_service(name: &str) -> Result<(), String> {
    let service = service_handle(name, SERVICE_STOP).ok_or_else(needs_admin)?;
    // SAFETY: plain data, filled by the call.
    let mut status: SERVICE_STATUS = unsafe { std::mem::zeroed() };
    // SAFETY: an open service handle and a status to fill.
    if unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut status) } != 0 {
        return Ok(());
    }
    let error = io::Error::last_os_error();
    match error.raw_os_error() == Some(ERROR_SERVICE_NOT_ACTIVE as i32) {
        true => Ok(()),
        false => Err(reason(&error)),
    }
}

/// Whether the service hasn't stopped yet; false where its state can't be read.
fn service_running(name: &str) -> bool {
    service_handle(name, SERVICE_QUERY_STATUS).is_some_and(|service| {
        // SAFETY: plain data, filled by the call.
        let mut status: SERVICE_STATUS = unsafe { std::mem::zeroed() };
        // SAFETY: an open service handle and a status to fill.
        let ok = unsafe { QueryServiceStatus(service.0, &mut status) } != 0;
        ok && status.dwCurrentState != SERVICE_STOPPED
    })
}

/// A failure in a few words.
fn reason(error: &io::Error) -> String {
    let code = error.raw_os_error().unwrap_or_default() as u32;
    match code {
        ERROR_ACCESS_DENIED => i18n::pick("Access denied", "拒绝访问").into(),
        ERROR_DEPENDENT_SERVICES_RUNNING => {
            i18n::pick("Other services need it", "其他服务依赖此项").into()
        }
        ERROR_SERVICE_CANNOT_ACCEPT_CTRL => i18n::pick("Busy", "正忙").into(),
        _ => i18n::win_error_code(code),
    }
}

#[cfg(test)]
mod tests {
    use std::io::{BufRead, BufReader};
    use std::os::windows::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use sebwatch_core::model::GroupKey;
    use sebwatch_core::windows::ntprocess;
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::System::Threading::{CREATE_NO_WINDOW, INFINITE, WaitForSingleObject};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CW_USEDEFAULT, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW, MSG,
        PostQuitMessage, RegisterClassW, WM_DESTROY, WNDCLASSW, WS_OVERLAPPEDWINDOW,
    };

    use super::*;

    /// What a throwaway copy of this test binary does when it runs [`helper`].
    const ROLE: &str = "SEBWATCH_ENDING_ROLE";
    /// The role `launch` starts.
    const APP: &str = "SEBWATCH_ENDING_APP";
    const PARENT: &str = "SEBWATCH_ENDING_PARENT";
    const HELPER: &str = "platform::windows::ending::tests::helper";

    /// A copy of this test binary under a name of its own, so its processes are an app no
    /// other process of the user's belongs to. Whatever still runs from it goes on drop.
    struct Throwaway {
        path: PathBuf,
        name: String,
    }

    impl Throwaway {
        fn new(test: &str) -> Self {
            let name = format!("sebwatch-ending-{test}-{}.exe", std::process::id());
            let path = std::env::temp_dir().join(&name);
            std::fs::copy(std::env::current_exe().unwrap(), &path).unwrap();
            Self { path, name }
        }

        /// Starts `app` through a launcher that exits at once, so the app is one of its own
        /// rather than part of this test's. Its PID.
        fn launch(&self, app: &str) -> u32 {
            let mut launcher = command(&self.path, "launch")
                .env(APP, app)
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let pid = BufReader::new(launcher.stdout.take().unwrap())
                .lines()
                .find_map(|l| l.ok()?.strip_prefix("app ")?.parse().ok())
                .expect("the launcher's app");
            launcher.wait().unwrap();
            pid
        }

        /// Its processes still running, by PID and start, oldest first: not an exited one a
        /// handle keeps listed (the launcher, until its console host lets go), nor the console
        /// hosts Windows gives each, which are in the app's group too.
        fn running(&self) -> Vec<(u32, u64)> {
            let mut running: Vec<_> = ntprocess::read()
                .unwrap()
                .iter()
                .filter(|p| p.threads > 0 && p.name.eq_ignore_ascii_case(&self.name))
                .map(|p| (p.pid, p.create_time))
                .collect();
            running.sort_by_key(|&(_, start)| start);
            running
        }
    }

    /// Runs [`helper`] from the binary at `path` as `role`, without a console window.
    fn command(path: &std::path::Path, role: &str) -> Command {
        let mut command = Command::new(path);
        command
            .args([HELPER, "--exact", "--ignored", "--nocapture"])
            .env(ROLE, role)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        command
    }

    impl Drop for Throwaway {
        /// Terminates what is left, again while it keeps starting more, then deletes the copy.
        fn drop(&mut self) {
            let deadline = Instant::now() + Duration::from_secs(10);
            loop {
                let left = self.running();
                if left.is_empty() || Instant::now() > deadline {
                    break;
                }
                for (pid, start) in left {
                    let access = PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION;
                    if let Some(handle) = open(pid, access)
                        && created(&handle) == Some(start)
                    {
                        let _ = terminate(&handle);
                    }
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            while std::fs::remove_file(&self.path).is_err() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }

    /// The group of the throwaway's app once `count` of its processes are in it, checked to be
    /// its own.
    fn group(system: &System, app: &Throwaway, pid: u32, count: usize) -> GroupKey {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            *system.read.borrow_mut() = None;
            system.refresh();
            let host = system.host.borrow();
            if let Some(group) = host.groups().get(&pid) {
                let key = group.as_os_str().to_string_lossy().to_lowercase();
                assert!(
                    key.starts_with("exe:") && key.ends_with(&app.name),
                    "{key} isn't the throwaway's own"
                );
                let members = host.pids(group);
                let ours = app.running();
                if ours.iter().filter(|(p, _)| members.contains(p)).count() >= count {
                    return group.clone();
                }
            }
            assert!(Instant::now() < deadline, "{} never grouped", app.name);
            drop(host);
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    fn gone(system: &System, plan: &Plan) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while system.alive(plan) {
            if Instant::now() > deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        true
    }

    #[test]
    fn kill_finds_new_children_and_theirs_only() {
        let process = |pid, parent, create_time| NtProcess {
            pid,
            parent,
            session: 1,
            create_time,
            threads: 1,
            exited: false,
            name: "app.exe".into(),
            private_working_set: 0,
            working_set: 0,
            private_bytes: 0,
            cpu_time: 0,
            read_bytes: 0,
            write_bytes: 0,
            other_bytes: 0,
        };
        let table = [
            process(11, 10, 101), // the killed app's new child
            process(12, 11, 102), // and its child
            process(13, 10, 90),  // a child it had started before Kill: an app of its own
            process(14, 13, 103), // and that app's new child
            process(20, 99, 50),  // unrelated
            process(30, 0, 200),  // PID 30 reused after the killed one went
            process(31, 30, 201), // a child of the new 30
        ];
        let existed = HashSet::from([(10, 100), (13, 90), (20, 50), (30, 150)]);
        let mut seen = HashMap::from([(10, 100), (30, 150)]);
        let pids: Vec<u32> = children(&table, &mut seen, &existed)
            .iter()
            .map(|p| p.pid)
            .collect();
        assert_eq!(pids, [11, 12]);
    }

    #[test]
    fn failures_read_in_a_few_words() {
        let error = |code: u32| reason(&io::Error::from_raw_os_error(code as i32));
        assert_eq!(error(ERROR_ACCESS_DENIED), "Access denied");
        assert_eq!(
            error(ERROR_DEPENDENT_SERVICES_RUNNING),
            "Other services need it"
        );
        assert_eq!(error(ERROR_SERVICE_CANNOT_ACCEPT_CTRL), "Busy");
        assert_eq!(error(87), "Error 87");
    }

    #[test]
    fn refuses_system_and_other_users_processes() {
        let system = System::new();
        let refused = |what| system.plan(&what).err();
        let table = ntprocess::read().unwrap();
        let named = |name: &str| table.iter().find(|p| p.name.eq_ignore_ascii_case(name));
        let process = |p: &NtProcess| Endable::Process {
            pid: p.pid,
            start: p.create_time,
        };
        let system_pid = table.iter().find(|p| p.pid == 4).unwrap();
        assert_eq!(
            refused(process(system_pid)).as_deref(),
            Some(SYSTEM_PROCESS)
        );
        for critical in ["csrss.exe", "dwm.exe"] {
            if let Some(p) = named(critical) {
                assert_eq!(refused(process(p)).as_deref(), Some(SYSTEM_PROCESS));
            }
        }
        let service = table
            .iter()
            .find(|p| p.session == 0 && p.name.eq_ignore_ascii_case("svchost.exe"))
            .unwrap();
        assert_eq!(refused(process(service)).as_deref(), Some(OTHER_USER));
        let gone = Endable::Process {
            pid: 0xFFFF_FFFC,
            start: 0,
        };
        assert_eq!(refused(gone).as_deref(), Some(EXITED));
        // A row from an earlier reading whose PID now names another process.
        let me = table.iter().find(|p| p.pid == std::process::id()).unwrap();
        let reused = Endable::Process {
            pid: me.pid,
            start: me.create_time - 1,
        };
        assert_eq!(refused(reused).as_deref(), Some(EXITED));
        assert!(system.plan(&process(me)).is_ok());
        assert_eq!(
            refused(Endable::Nothing("why".into())).as_deref(),
            Some("why")
        );
        // Planned only: asks first, and is never ended here.
        if let Some(explorer) = named("explorer.exe")
            && let Ok(plan) = system.plan(&process(explorer))
        {
            assert!(plan.desktop);
        }
    }

    #[test]
    fn end_closes_windows_and_kill_terminates_the_rest() {
        let system = System::new();
        let app = Throwaway::new("one");
        // A windowed app and its windowless child, which goes when the app does.
        let pid = app.launch("window");
        group(&system, &app, pid, 2);
        let running = app.running();
        let [(app_pid, app_start), (child, child_start)] = running[..] else {
            panic!("{running:?}");
        };
        assert_eq!(app_pid, pid);

        let plan = system
            .plan(&Endable::Process {
                pid: child,
                start: child_start,
            })
            .unwrap();
        assert!(!plan.desktop);
        assert_eq!(system.end(&plan).unwrap_err(), no_window());
        system.kill(&plan).unwrap();
        assert!(gone(&system, &plan), "the child survived Kill");

        let plan = system
            .plan(&Endable::Process {
                pid,
                start: app_start,
            })
            .unwrap();
        system.end(&plan).unwrap();
        assert!(gone(&system, &plan), "the app survived End");
    }

    #[test]
    fn end_closes_an_app_and_its_helpers() {
        let system = System::new();
        let app = Throwaway::new("app");
        let pid = app.launch("window");
        let group = group(&system, &app, pid, 2);
        let plan = system.plan(&Endable::Groups(vec![group])).unwrap();
        let planned: Vec<u32> = plan.processes.iter().map(|p| p.pid).collect();
        assert!(app.running().iter().all(|(p, _)| planned.contains(p)));
        assert_eq!(planned.last(), Some(&pid), "newest first");
        system.end(&plan).unwrap();
        assert!(gone(&system, &plan), "the app survived End");
        assert_eq!(app.running(), []);
    }

    #[test]
    fn kill_ends_an_app_and_the_children_it_keeps_starting() {
        let system = System::new();
        let app = Throwaway::new("spawner");
        let pid = app.launch("spawner");
        let group = group(&system, &app, pid, 3);
        let plan = system.plan(&Endable::Groups(vec![group])).unwrap();
        assert_eq!(system.end(&plan).unwrap_err(), no_window());
        // Children it starts after the plan, which only the chase finds.
        std::thread::sleep(Duration::from_millis(200));
        system.kill(&plan).unwrap();
        assert!(!plan.chased.borrow().is_empty(), "the chase found none");
        assert!(gone(&system, &plan), "the app survived Kill");
        // Children started while Kill worked went too: nothing of the throwaway runs.
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(app.running(), []);
    }

    /// The throwaway processes the tests above start, by role; nothing in a normal run.
    #[test]
    #[ignore = "run by the tests above in copies of this binary"]
    fn helper() {
        // Children live on their own: the tests end them.
        #[allow(clippy::zombie_processes)]
        let start = |role: &str| {
            command(&std::env::current_exe().unwrap(), role)
                .env(PARENT, std::process::id().to_string())
                .stdout(Stdio::null())
                .spawn()
                .unwrap()
                .id()
        };
        match std::env::var(ROLE).as_deref() {
            Ok("launch") => println!("app {}", start(&std::env::var(APP).unwrap())),
            // A hidden window, which closes on WM_CLOSE, and a child without one.
            Ok("window") => {
                start("child");
                hidden_window();
                std::process::exit(0);
            }
            // A child every 50 ms, each living until killed; at most 100.
            Ok("spawner") => {
                for _ in 0..100 {
                    start("sleeper");
                    std::thread::sleep(Duration::from_millis(50));
                }
                std::thread::sleep(Duration::from_secs(600));
            }
            Ok("child") => {
                let parent = std::env::var(PARENT).unwrap().parse().unwrap();
                if let Some(parent) = open(parent, PROCESS_SYNCHRONIZE) {
                    // SAFETY: a handle opened for waiting.
                    unsafe { WaitForSingleObject(parent.as_raw_handle(), INFINITE) };
                }
                std::process::exit(0);
            }
            Ok("sleeper") => std::thread::sleep(Duration::from_secs(600)),
            _ => {}
        }
    }

    /// Runs a window that is never shown until it is closed.
    fn hidden_window() {
        unsafe extern "system" fn proc(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
            if msg == WM_DESTROY {
                // SAFETY: on the window's own thread.
                unsafe { PostQuitMessage(0) };
                return 0;
            }
            // SAFETY: the window's own message, passed on.
            unsafe { DefWindowProcW(w, msg, wp, lp) }
        }
        let class: Vec<u16> = "SebWatchEndingTest\0".encode_utf16().collect();
        // SAFETY: a class and a window of this process, never shown; the loop runs on the
        // thread that made the window.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let mut wc: WNDCLASSW = std::mem::zeroed();
            wc.lpfnWndProc = Some(proc);
            wc.hInstance = instance;
            wc.lpszClassName = class.as_ptr();
            RegisterClassW(&wc);
            let window = CreateWindowExW(
                0,
                class.as_ptr(),
                class.as_ptr(),
                WS_OVERLAPPEDWINDOW,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            assert!(!window.is_null());
            let mut msg: MSG = std::mem::zeroed();
            while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
                DispatchMessageW(&msg);
            }
        }
    }
}
