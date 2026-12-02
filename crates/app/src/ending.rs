//! End and Kill: what a selected row stands for, and the platform's way of stopping it
//! (`platform::ending`).

use std::fmt;

use sebwatch_core::model::GroupKey;

use crate::i18n;

pub use crate::platform::ending::{Plan, System};

/// What a row stands for, as far as ending it goes.
#[derive(Clone, Debug, PartialEq)]
pub enum Endable {
    /// An app or one of its groups.
    Groups(Vec<GroupKey>),
    /// A process by its PID and its start as the reading saw it ([`ProcessRow::start`]), which
    /// tells it from a later process under the same PID.
    ///
    /// [`ProcessRow::start`]: sebwatch_core::model::ProcessRow::start
    Process { pid: u32, start: u64 },
    /// Nothing to end, and why.
    Nothing(String),
}

/// Why End or Kill refused or failed, kept structured so the error strip re-renders cleanly on a
/// live language switch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum EndError {
    Exited,
    Empty,
    #[cfg(target_os = "linux")]
    SessionSystemd,
    #[cfg(target_os = "linux")]
    OwnedBy {
        uid: u32,
        name: Option<String>,
    },
    #[cfg(windows)]
    SystemProcess,
    #[cfg(windows)]
    OtherUser,
    #[cfg(windows)]
    NeedsAdmin,
    #[cfg(windows)]
    NoWindow,
    #[cfg(windows)]
    AccessDenied,
    #[cfg(windows)]
    DependentServices,
    #[cfg(windows)]
    Busy,
    #[cfg(windows)]
    WinError(u32),
    Other(String),
}

impl EndError {
    pub fn message(&self) -> String {
        match self {
            EndError::Exited => {
                i18n::pick("Nothing to end: it has exited.", "无法结束：进程已退出。").into()
            }
            EndError::Empty => i18n::pick(
                "Nothing to end: no process runs in it.",
                "无法结束：其中没有运行中的进程。",
            )
            .into(),
            #[cfg(target_os = "linux")]
            EndError::SessionSystemd => i18n::pick(
                "Nothing to end: this is the systemd that runs your session.",
                "无法结束：这是运行当前会话的 systemd 进程。",
            )
            .into(),
            #[cfg(target_os = "linux")]
            EndError::OwnedBy { uid, name } => {
                let who = name.clone().unwrap_or_else(|| i18n::user_uid(*uid));
                i18n::owned_by(&who)
            }
            #[cfg(windows)]
            EndError::SystemProcess => i18n::pick("System process", "系统进程").into(),
            #[cfg(windows)]
            EndError::OtherUser => i18n::pick("Another user's", "属于其他用户").into(),
            #[cfg(windows)]
            EndError::NeedsAdmin => i18n::pick("Needs admin", "需要管理员权限").into(),
            #[cfg(windows)]
            EndError::NoWindow => i18n::pick("No window", "没有窗口").into(),
            #[cfg(windows)]
            EndError::AccessDenied => i18n::pick("Access denied", "拒绝访问").into(),
            #[cfg(windows)]
            EndError::DependentServices => {
                i18n::pick("Other services need it", "其他服务依赖此项").into()
            }
            #[cfg(windows)]
            EndError::Busy => i18n::pick("Busy", "正忙").into(),
            #[cfg(windows)]
            EndError::WinError(code) => i18n::win_error_code(*code),
            EndError::Other(raw) => raw.clone(),
        }
    }
}

impl fmt::Display for EndError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}
