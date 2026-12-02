//! SebWatch's SebChat/Picnic-themed setup wizard (#191):
//! - Linux `.sh` installer launches `sebwatch --setup <installer-path> [--started-file <path>]`
//!   starting at Step 0 (`Welcome` -> `Installing` -> `Common settings` -> `Ready`).
//! - Windows Inno Setup `.exe` launches `sebwatch --setup-after-install [--lang <en|zh>] [--upgrade]`
//!   starting at Step 2 (`Common settings` -> `Ready`).
//!
//! Pure-Rust state transitions, setup completion tracking, and readiness row builders are unit
//! tested on every platform.

#[cfg(target_os = "linux")]
use std::path::Path;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use slint::{ComponentHandle, Model, VecModel};

use crate::i18n::{self, Language};
use crate::platform::shortcut::{self, Keys};
use crate::{Art, LanguageChoice, SetupCheck, SetupState, SetupWindow, Theme, ThemeChoice};
use crate::{art, frame, platform, settings};

/// Wizard pages, matching `SetupState.step` in `ui/setup.slint`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Welcome = 0,
    Installing = 1,
    Common = 2,
    Ready = 3,
}

/// Installing step sub-state, matching `SetupState.install-phase`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(windows, allow(dead_code))]
pub enum InstallPhase {
    Packages = 0,
    Finishing = 1,
    Failed = 2,
}

/// Where the setup wizard begins.
#[derive(Clone, Debug, PartialEq)]
pub enum Start {
    /// Linux `.sh` installer: starts at Welcome, elevates the `.sh` to install the RPM.
    #[cfg_attr(windows, allow(dead_code))]
    Install {
        installer: PathBuf,
        started_file: Option<PathBuf>,
    },
    /// Windows Inno Setup has already copied files and started `SebWatchHelper`.
    AfterInstall { upgrade: bool },
    /// Opens a specific step directly (for previews and automated checks).
    Preview {
        step: i32,
        theme: Option<ThemeChoice>,
    },
}

/// Where this account's setup completion marker is stored (`<config>/sebwatch/setup`).
fn record_path() -> Option<PathBuf> {
    Some(
        platform::files::config_dir()?
            .join("sebwatch")
            .join("setup"),
    )
}

fn mark(state: &str) {
    let Some(path) = record_path() else { return };
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(path, state);
}

/// True once the user has completed the setup wizard on this account; subsequent upgrades skip
/// Welcome and Common settings unless a readiness check needs attention.
pub fn done() -> bool {
    let text = record_path().and_then(|p| std::fs::read_to_string(p).ok());
    done_from(text.as_deref())
}

fn done_from(record: Option<&str>) -> bool {
    record.map(str::trim) == Some("done")
}

/// Parses an installer `--lang <tag>` flag into a preferred `LanguageChoice` when no language has
/// been saved yet. Keeps `System` when the tag matches the system's own language.
fn initial_language_choice(
    saved: Option<LanguageChoice>,
    cli_lang: Option<&str>,
    system_lang: Language,
) -> LanguageChoice {
    if let Some(choice) = saved {
        return choice;
    }
    match cli_lang.and_then(i18n::supported_language_from_tag) {
        Some(lang) if lang == system_lang => LanguageChoice::System,
        Some(Language::ZhCn) => LanguageChoice::ZhCn,
        Some(Language::En) => LanguageChoice::English,
        None => LanguageChoice::System,
    }
}

/// Initial values shown on the `Common settings` page.
#[derive(Clone, Debug, PartialEq)]
pub struct CommonConfig {
    pub theme: ThemeChoice,
    pub language: LanguageChoice,
    pub shortcut_on: bool,
    pub shortcut_keys: Keys,
    pub helper_on: bool,
    pub auto_update: bool,
}

impl CommonConfig {
    pub fn load(cli_lang: Option<&str>) -> Self {
        let theme = if settings::has_saved_theme() {
            settings::theme()
        } else {
            ThemeChoice::Sebchat
        };
        let saved_lang = settings::has_saved_language().then(settings::language);
        let language =
            initial_language_choice(saved_lang, cli_lang, i18n::detect_system_language());
        let shortcut_on = settings::shortcut_on_saved().unwrap_or(true);
        let shortcut_keys = settings::shortcut()
            .as_deref()
            .and_then(Keys::parse)
            .unwrap_or(shortcut::DEFAULT);
        let helper_on = true;
        let auto_update = settings::update_check();
        Self {
            theme,
            language,
            shortcut_on,
            shortcut_keys,
            helper_on,
            auto_update,
        }
    }
}

/// A single readiness item evaluated on Step 3 (`Ready`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadyNeed {
    Helper {
        wanted: bool,
        running: bool,
    },
    Shortcut {
        wanted: bool,
        keys: String,
        ok: bool,
        can_fix: bool,
        detail: Option<String>,
    },
}

impl ReadyNeed {
    pub fn is_ok(&self) -> bool {
        match self {
            ReadyNeed::Helper { wanted, running } => !wanted || *running,
            ReadyNeed::Shortcut { wanted, ok, .. } => !wanted || *ok,
        }
    }

    pub fn to_slint(&self) -> SetupCheck {
        match self {
            ReadyNeed::Helper { wanted: false, .. } => SetupCheck {
                kind: 0,
                ok: true,
                text: if cfg!(windows) {
                    i18n::pick(
                        "Network & Disk helper is turned off",
                        "网络与磁盘助手已关闭",
                    )
                } else {
                    i18n::pick("Network helper is turned off", "网络助手已关闭")
                }
                .into(),
                action: "".into(),
            },
            ReadyNeed::Helper {
                wanted: true,
                running: true,
            } => SetupCheck {
                kind: 0,
                ok: true,
                text: if cfg!(windows) {
                    i18n::pick("Network & Disk helper is running", "网络与磁盘助手正在运行")
                } else {
                    i18n::pick("Network helper is running", "网络助手正在运行")
                }
                .into(),
                action: "".into(),
            },
            ReadyNeed::Helper {
                wanted: true,
                running: false,
            } => SetupCheck {
                kind: 0,
                ok: false,
                text: if cfg!(windows) {
                    i18n::pick(
                        "Network & Disk helper isn't running yet",
                        "网络与磁盘助手尚未运行",
                    )
                } else {
                    i18n::pick("Network helper isn't running yet", "网络助手尚未运行")
                }
                .into(),
                action: i18n::pick("Start", "启动").into(),
            },
            ReadyNeed::Shortcut { wanted: false, .. } => SetupCheck {
                kind: 1,
                ok: true,
                text: i18n::pick("Global shortcut is turned off", "全局快捷键已关闭").into(),
                action: "".into(),
            },
            ReadyNeed::Shortcut {
                wanted: true,
                keys,
                ok: true,
                ..
            } => SetupCheck {
                kind: 1,
                ok: true,
                text: match i18n::current() {
                    Language::En => format!("Global shortcut ({keys}) is ready"),
                    Language::ZhCn => format!("全局快捷键（{keys}）已就绪"),
                }
                .into(),
                action: "".into(),
            },
            ReadyNeed::Shortcut {
                wanted: true,
                keys,
                ok: false,
                can_fix,
                detail,
            } => SetupCheck {
                kind: 1,
                ok: false,
                text: match detail {
                    Some(msg) => msg.clone(),
                    None => match i18n::current() {
                        Language::En => format!("Global shortcut ({keys}) isn't bound yet"),
                        Language::ZhCn => format!("全局快捷键（{keys}）尚未绑定"),
                    },
                }
                .into(),
                action: if *can_fix {
                    i18n::pick("Bind", "绑定").into()
                } else {
                    "".into()
                },
            },
        }
    }
}

/// Evaluates readiness checks for the current system and chosen settings.
pub fn evaluate_ready(
    helper_wanted: bool,
    shortcut_wanted: bool,
    shortcut_keys: Keys,
) -> Vec<ReadyNeed> {
    let mut checks = Vec::new();
    let helper_running = platform::net_helper::version().is_some();
    checks.push(ReadyNeed::Helper {
        wanted: helper_wanted,
        running: helper_running,
    });

    #[cfg(target_os = "linux")]
    if platform::shell::setup_shortcut_unavailable().is_none() {
        let bound = !shortcut_wanted || platform::shell::setup_shortcut_bound();
        checks.push(ReadyNeed::Shortcut {
            wanted: shortcut_wanted,
            keys: shortcut_keys.name(),
            ok: bound,
            can_fix: true,
            detail: None,
        });
    }

    #[cfg(windows)]
    {
        if !shortcut_wanted {
            checks.push(ReadyNeed::Shortcut {
                wanted: false,
                keys: shortcut_keys.name(),
                ok: true,
                can_fix: false,
                detail: None,
            });
        } else {
            match platform::shell::setup_probe_shortcut(shortcut_keys) {
                Ok(()) => checks.push(ReadyNeed::Shortcut {
                    wanted: true,
                    keys: shortcut_keys.name(),
                    ok: true,
                    can_fix: false,
                    detail: None,
                }),
                Err(msg) => checks.push(ReadyNeed::Shortcut {
                    wanted: true,
                    keys: shortcut_keys.name(),
                    ok: false,
                    can_fix: false,
                    detail: Some(msg),
                }),
            }
        }
    }

    checks
}

/// Polls readiness for up to 10 seconds after an upgrade while the helper restarts.
fn ready_after_upgrade() -> bool {
    let shortcut_wanted = settings::shortcut_on_saved().unwrap_or(true);
    let shortcut_keys = settings::shortcut()
        .as_deref()
        .and_then(Keys::parse)
        .unwrap_or(shortcut::DEFAULT);
    let started = Instant::now();
    loop {
        if evaluate_ready(true, shortcut_wanted, shortcut_keys)
            .iter()
            .all(ReadyNeed::is_ok)
        {
            return true;
        }
        if started.elapsed() >= Duration::from_secs(10) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// Enables or disables the system helper service when the user changes its toggle.
fn set_helper_enabled(enable: bool) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        let args: &[&str] = if enable {
            &["systemctl", "enable", "--now", "sebwatch-net.socket"]
        } else {
            &[
                "systemctl",
                "disable",
                "--now",
                "sebwatch-net.socket",
                "sebwatch-net.service",
            ]
        };
        let output = std::process::Command::new("pkexec")
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("pkexec: {e}"))?;
        match output.status.code() {
            Some(0) => Ok(()),
            Some(126) => Err(i18n::pick(
                "Administrator prompt was cancelled.",
                "已取消管理员授权提示。",
            )
            .into()),
            _ => {
                let err = String::from_utf8_lossy(&output.stderr);
                let line = err
                    .lines()
                    .rev()
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("systemctl failed");
                Err(line.trim().into())
            }
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, INFINITE, WaitForSingleObject,
        };
        use windows_sys::Win32::UI::Shell::{
            SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, ShellExecuteExW,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

        let script = if enable {
            "sc.exe config SebWatchHelper start= auto | Out-Null; sc.exe start SebWatchHelper | Out-Null; $s = Get-Service SebWatchHelper -ErrorAction Stop; $s.WaitForStatus('Running', [TimeSpan]::FromSeconds(15))"
        } else {
            "sc.exe stop SebWatchHelper | Out-Null; sc.exe config SebWatchHelper start= disabled | Out-Null"
        };
        let wide =
            |s: &str| -> Vec<u16> { std::ffi::OsStr::new(s).encode_wide().chain([0]).collect() };
        let verb = wide("runas");
        let file = wide("powershell.exe");
        let params = wide(&format!(
            "-NoProfile -NonInteractive -WindowStyle Hidden -Command \"{script}\""
        ));
        let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
        info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
        info.fMask = SEE_MASK_NOCLOSEPROCESS;
        info.lpVerb = verb.as_ptr();
        info.lpFile = file.as_ptr();
        info.lpParameters = params.as_ptr();
        info.nShow = SW_HIDE;
        // SAFETY: `info` points to NUL-terminated UTF-16 buffers that outlive the call.
        let ok = unsafe { ShellExecuteExW(&mut info) };
        if ok == 0 {
            return Err(i18n::pick(
                "Administrator prompt was cancelled.",
                "已取消管理员授权提示。",
            )
            .into());
        }
        let mut exit_code = 1u32;
        if !info.hProcess.is_null() {
            // SAFETY: valid process handle returned by `ShellExecuteExW`.
            unsafe {
                if WaitForSingleObject(info.hProcess, INFINITE) == WAIT_OBJECT_0 {
                    GetExitCodeProcess(info.hProcess, &mut exit_code);
                }
                CloseHandle(info.hProcess);
            }
        }
        if exit_code == 0 {
            Ok(())
        } else {
            Err(i18n::pick(
                "Could not update the SebWatch Helper service.",
                "无法更新 SebWatch Helper 服务。",
            )
            .into())
        }
    }
}

/// Runs the Linux `.sh` installer's `--install-rpm-only` step elevated via `pkexec`, verifying
/// the installer's SHA-256 inside a root-only temp directory before executing it (TOCTOU-safe).
#[cfg(target_os = "linux")]
fn run_root_installer(installer: &Path) -> Result<(), String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;

    let mut file = std::fs::File::open(installer)
        .map_err(|e| format!("cannot read {}: {e}", installer.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("cannot hash {}: {e}", installer.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();

    let root_run = concat!(
        "set -eu; d=$(mktemp -d); trap 'rm -rf \"$d\"' EXIT; chmod 700 \"$d\"; ",
        "cp -- \"$1\" \"$d/setup.sh\"; ",
        "got=$(sha256sum \"$d/setup.sh\" | cut -d' ' -f1); ",
        "[ \"$got\" = \"$2\" ] || { echo 'SebWatch installer changed before elevation' >&2; exit 3; }; ",
        "/bin/sh \"$d/setup.sh\" --install-rpm-only"
    );

    let output = std::process::Command::new("pkexec")
        .args(["/bin/sh", "-c", root_run, "sh"])
        .arg(installer)
        .arg(&digest)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| format!("pkexec: {e}"))?;

    match output.status.code() {
        Some(0) => Ok(()),
        Some(126) => Err(i18n::pick(
            "Administrator prompt was dismissed.",
            "已取消管理员权限提示。",
        )
        .into()),
        Some(127) => Err(i18n::pick(
            "Not authorized to install packages.",
            "未获得安装软件包的授权。",
        )
        .into()),
        _ => {
            let err = String::from_utf8_lossy(&output.stderr);
            let line = err
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("RPM installation failed");
            Err(line.trim().into())
        }
    }
}

/// Temporary Wayland desktop entry so KWin shows the SebWatch icon for the setup wizard before
/// `/usr/share/applications/sebwatch.desktop` is installed.
#[cfg(target_os = "linux")]
struct WizardLauncher(Vec<PathBuf>);

#[cfg(target_os = "linux")]
impl WizardLauncher {
    const APP_ID: &'static str = "sebwatch-setup";

    fn write() -> Option<Self> {
        let data = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")))?;
        const ICON: &[u8] = include_bytes!("../../../art/icons/hicolor/128x128/apps/sebwatch.png");
        let icon = data.join("sebwatch/setup-icon.png");
        let desktop = data.join(format!("applications/{}.desktop", Self::APP_ID));
        let made = WizardLauncher(vec![desktop.clone(), icon.clone()]);
        for p in &made.0 {
            if let Some(parent) = p.parent() {
                std::fs::create_dir_all(parent).ok()?;
            }
        }
        std::fs::write(&icon, ICON).ok()?;
        std::fs::write(
            &desktop,
            format!(
                "[Desktop Entry]\nType=Application\nName=SebWatch Setup\nIcon={}\nExec=true\nNoDisplay=true\n",
                icon.display()
            ),
        )
        .ok()?;
        Some(made)
    }
}

#[cfg(target_os = "linux")]
impl Drop for WizardLauncher {
    fn drop(&mut self) {
        for p in &self.0 {
            let _ = std::fs::remove_file(p);
        }
    }
}

/// Parses setup-related CLI arguments. Returns `Some((start, cli_lang))` when invoked in setup
/// wizard mode, or `None` for normal SebWatch launch.
pub fn parse_args(args: &[String]) -> Option<(Start, Option<String>)> {
    let lang = args
        .iter()
        .position(|a| a == "--lang")
        .and_then(|i| args.get(i + 1))
        .cloned();

    if let Some(i) = args.iter().position(|a| a == "--setup") {
        let installer = PathBuf::from(args.get(i + 1)?);
        let started_file = args
            .iter()
            .position(|a| a == "--started-file")
            .and_then(|j| args.get(j + 1))
            .map(PathBuf::from);
        return Some((
            Start::Install {
                installer,
                started_file,
            },
            lang,
        ));
    }

    if args.iter().any(|a| a == "--setup-after-install") {
        let upgrade = args.iter().any(|a| a == "--upgrade");
        return Some((Start::AfterInstall { upgrade }, lang));
    }

    if let Some(i) = args.iter().position(|a| a == "--setup-step") {
        let step: i32 = args.get(i + 1)?.parse().ok()?;
        let theme = args
            .iter()
            .position(|a| a == "--theme")
            .and_then(|j| args.get(j + 1))
            .map(|t| match t.as_str() {
                "system" => ThemeChoice::System,
                "light" => ThemeChoice::Light,
                "dark" => ThemeChoice::Dark,
                _ => ThemeChoice::Sebchat,
            });
        return Some((Start::Preview { step, theme }, lang));
    }

    None
}

fn show_common(window: &SetupWindow, cfg: &CommonConfig) {
    let state = window.global::<SetupState>();
    state.set_theme_choice(cfg.theme);
    state.set_language_choice(cfg.language);
    state.set_shortcut_on(cfg.shortcut_on);
    state.set_shortcut_keys(cfg.shortcut_keys.name().into());
    state.set_helper_on(cfg.helper_on);
    state.set_auto_update(cfg.auto_update);
    window.global::<Theme>().set_choice(cfg.theme);
    i18n::apply_setup(window, cfg.language);

    #[cfg(target_os = "linux")]
    if let Some(msg) = platform::shell::setup_shortcut_unavailable() {
        state.set_shortcut_unavailable(msg.into());
    }
}

/// Runs the interactive setup wizard window.
pub fn run(start: Start, cli_lang: Option<String>) -> Result<(), slint::PlatformError> {
    let preview = matches!(start, Start::Preview { .. });

    #[cfg(target_os = "linux")]
    let update = Path::new("/usr/bin/sebwatch").exists();
    #[cfg(not(target_os = "linux"))]
    let update = matches!(start, Start::AfterInstall { upgrade: true });

    let upgrade = !preview && update && done();

    let mut initial_step = match &start {
        Start::Install { .. } => Step::Welcome,
        Start::AfterInstall { .. } => {
            if !upgrade {
                mark("started");
                Step::Common
            } else if ready_after_upgrade() {
                return Ok(());
            } else {
                Step::Ready
            }
        }
        Start::Preview { step, .. } => match step {
            0 => Step::Welcome,
            1 => Step::Installing,
            2 => Step::Common,
            _ => Step::Ready,
        },
    };

    #[cfg(target_os = "linux")]
    let _launcher = WizardLauncher::write();
    #[cfg(target_os = "linux")]
    let _ = slint::set_xdg_app_id(WizardLauncher::APP_ID);

    let window = SetupWindow::new()?;
    frame::decorate_setup(&window);

    let art = window.global::<Art>();
    art.set_cloth(art::cloth());
    art.set_hatch(art::hatch());

    let theme = window.global::<Theme>();
    theme.set_windows(cfg!(windows));
    theme.set_desktop_dark(platform::theme::dark());
    let weak = window.as_weak();
    platform::theme::watch(move |dark| {
        let _ = weak.upgrade_in_event_loop(move |win| win.global::<Theme>().set_desktop_dark(dark));
    });

    let mut cfg = CommonConfig::load(cli_lang.as_deref());
    if let Start::Preview {
        theme: Some(forced),
        ..
    } = start
    {
        cfg.theme = forced;
    }

    let state = window.global::<SetupState>();
    state.set_version(env!("CARGO_PKG_VERSION").into());
    state.set_first_step(match &start {
        Start::AfterInstall { .. } => Step::Common as i32,
        _ => Step::Welcome as i32,
    });
    state.set_upgrade(upgrade);
    show_common(&window, &cfg);

    // On a Linux upgrade, start installing immediately without stopping on Welcome.
    let auto_install = upgrade && matches!(start, Start::Install { .. });
    if auto_install {
        initial_step = Step::Installing;
    }
    state.set_step(initial_step as i32);

    // Live theme preview inside the setup wizard.
    let weak = window.as_weak();
    state.on_theme_changed(move |choice| {
        if let Some(win) = weak.upgrade() {
            win.global::<Theme>().set_choice(choice);
        }
    });

    // Live language switch inside the setup wizard.
    let weak = window.as_weak();
    state.on_language_changed(move |choice| {
        if let Some(win) = weak.upgrade() {
            i18n::apply_setup(&win, choice);
            #[cfg(target_os = "linux")]
            {
                let msg = platform::shell::setup_shortcut_unavailable().unwrap_or_default();
                win.global::<SetupState>()
                    .set_shortcut_unavailable(msg.into());
            }
            if win.global::<SetupState>().get_step() == Step::Ready as i32 {
                win.global::<SetupState>().invoke_recheck();
            }
        }
    });

    // Shortcut chord recording.
    state.on_shortcut_record(move |on| {
        #[cfg(target_os = "linux")]
        platform::shell::setup_shortcut_record(on);
        #[cfg(not(target_os = "linux"))]
        let _ = on;
    });
    let weak = window.as_weak();
    state.on_shortcut_pressed(move |text, ctrl, alt, shift, win_key| {
        let Some(window) = weak.upgrade() else { return };
        let g = window.global::<SetupState>();
        if !g.get_shortcut_recording() {
            return;
        }
        let Some(keys) = Keys::pressed(&text, ctrl, alt, shift, win_key) else {
            return;
        };
        g.set_shortcut_recording(false);
        #[cfg(target_os = "linux")]
        platform::shell::setup_shortcut_record(false);
        g.set_shortcut_keys(keys.name().into());
        g.set_shortcut_error("".into());
    });

    // Window close cleans up any active KDE global shortcut recording block.
    window.window().on_close_requested(move || {
        #[cfg(target_os = "linux")]
        platform::shell::setup_shortcut_record(false);
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::HideWindow
    });

    // Step 0 -> Step 1 -> Step 2 (Linux `.sh` RPM install).
    #[cfg(target_os = "linux")]
    if let Start::Install { installer, .. } = &start {
        let installer = installer.clone();
        let cli_lang = cli_lang.clone();
        let weak = window.as_weak();
        state.on_start_install(move || {
            let Some(win) = weak.upgrade() else { return };
            let g = win.global::<SetupState>();
            g.set_step(Step::Installing as i32);
            g.set_install_phase(InstallPhase::Packages as i32);
            g.set_install_error("".into());

            let weak_bg = weak.clone();
            let installer_bg = installer.clone();
            let cli_lang_bg = cli_lang.clone();
            std::thread::spawn(move || {
                if let Err(err) = run_root_installer(&installer_bg) {
                    let _ = weak_bg.upgrade_in_event_loop(move |win| {
                        let g = win.global::<SetupState>();
                        g.set_install_phase(InstallPhase::Failed as i32);
                        g.set_install_error(err.into());
                    });
                    return;
                }
                let _ = weak_bg.upgrade_in_event_loop(move |win| {
                    win.global::<SetupState>()
                        .set_install_phase(InstallPhase::Finishing as i32);
                });
                if upgrade {
                    let ready = ready_after_upgrade();
                    let _ = weak_bg.upgrade_in_event_loop(move |win| {
                        if ready {
                            let _ = slint::quit_event_loop();
                        } else {
                            win.global::<SetupState>().set_step(Step::Ready as i32);
                        }
                    });
                    return;
                }
                mark("started");
                let loaded = CommonConfig::load(cli_lang_bg.as_deref());
                let _ = weak_bg.upgrade_in_event_loop(move |win| {
                    let g = win.global::<SetupState>();
                    g.set_install_error("".into());
                    show_common(&win, &loaded);
                    g.set_step(Step::Common as i32);
                });
            });
        });
    }

    // Step 2 -> Step 3: save settings, apply shortcut and helper toggle.
    let weak = window.as_weak();
    state.on_save_common(move || {
        let Some(win) = weak.upgrade() else { return };
        let g = win.global::<SetupState>();
        let chosen_theme = g.get_theme_choice();
        let chosen_lang = g.get_language_choice();
        let shortcut_on = g.get_shortcut_on();
        let shortcut_keys = Keys::parse(&g.get_shortcut_keys()).unwrap_or(shortcut::DEFAULT);
        let helper_on = g.get_helper_on();
        let auto_update = g.get_auto_update();

        g.set_common_busy(true);
        g.set_common_error("".into());
        g.set_shortcut_error("".into());

        let weak_bg = weak.clone();
        std::thread::spawn(move || {
            settings::save_theme(chosen_theme);
            settings::save_language(chosen_lang);
            settings::save_shortcut(&shortcut_keys.name());
            settings::save_shortcut_on(shortcut_on);
            settings::save_update_check(auto_update);

            #[cfg_attr(not(target_os = "linux"), allow(unused_mut))]
            let mut shortcut_conflict: Option<String> = None;
            #[cfg(target_os = "linux")]
            if platform::shell::setup_shortcut_unavailable().is_none() {
                match platform::shell::setup_apply_shortcut(shortcut_on.then_some(shortcut_keys)) {
                    Ok(conflict) => shortcut_conflict = conflict,
                    Err(e) => {
                        let _ = weak_bg.upgrade_in_event_loop(move |win| {
                            let g = win.global::<SetupState>();
                            g.set_common_busy(false);
                            g.set_shortcut_error(e.into());
                        });
                        return;
                    }
                }
            }

            if let Some(conflict) = shortcut_conflict {
                let _ = weak_bg.upgrade_in_event_loop(move |win| {
                    let g = win.global::<SetupState>();
                    g.set_common_busy(false);
                    g.set_shortcut_error(conflict.into());
                });
                return;
            }

            let helper_running = platform::net_helper::version().is_some();
            if !preview
                && helper_on != helper_running
                && let Err(err) = set_helper_enabled(helper_on)
            {
                let _ = weak_bg.upgrade_in_event_loop(move |win| {
                    let g = win.global::<SetupState>();
                    g.set_common_busy(false);
                    g.set_common_error(err.into());
                });
                return;
            }

            if !preview {
                mark("done");
            }
            let _ = weak_bg.upgrade_in_event_loop(move |win| {
                let g = win.global::<SetupState>();
                g.set_common_busy(false);
                g.set_common_error("".into());
                g.set_step(Step::Ready as i32);
            });
        });
    });

    // Step 3: periodic readiness recheck and Fix buttons.
    let checking = Arc::new(AtomicBool::new(false));
    let weak = window.as_weak();
    let checking_recheck = checking.clone();
    state.on_recheck(move || {
        if checking_recheck.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(win) = weak.upgrade() else {
            checking_recheck.store(false, Ordering::SeqCst);
            return;
        };
        let g = win.global::<SetupState>();
        let helper_wanted = g.get_helper_on();
        let shortcut_wanted = g.get_shortcut_on();
        let shortcut_keys = Keys::parse(&g.get_shortcut_keys()).unwrap_or(shortcut::DEFAULT);
        let weak_bg = weak.clone();
        let checking_bg = checking_recheck.clone();
        std::thread::spawn(move || {
            let needs = evaluate_ready(helper_wanted, shortcut_wanted, shortcut_keys);
            let all_ok = needs.iter().all(ReadyNeed::is_ok);
            let rows: Vec<SetupCheck> = needs.iter().map(ReadyNeed::to_slint).collect();
            checking_bg.store(false, Ordering::SeqCst);
            let _ = weak_bg.upgrade_in_event_loop(move |win| {
                let g = win.global::<SetupState>();
                g.set_ready(all_ok);
                g.set_ready_checks(Rc::new(VecModel::from(rows)).into());
            });
        });
    });

    let weak = window.as_weak();
    state.on_fix(move |index| {
        let Some(win) = weak.upgrade() else { return };
        let g = win.global::<SetupState>();
        let Some(check) = g.get_ready_checks().row_data(index as usize) else {
            return;
        };
        let kind = check.kind;
        #[cfg(target_os = "linux")]
        let shortcut_keys = Keys::parse(&g.get_shortcut_keys()).unwrap_or(shortcut::DEFAULT);
        g.set_fixing(index);
        g.set_ready_error("".into());
        let weak_bg = weak.clone();
        std::thread::spawn(move || {
            let result: Result<(), String> = match kind {
                0 => set_helper_enabled(true),
                #[cfg(target_os = "linux")]
                1 => match platform::shell::setup_apply_shortcut(Some(shortcut_keys)) {
                    Ok(None) => Ok(()),
                    Ok(Some(conflict)) => Err(conflict),
                    Err(e) => Err(e),
                },
                _ => Ok(()),
            };
            let _ = weak_bg.upgrade_in_event_loop(move |win| {
                let g = win.global::<SetupState>();
                g.set_fixing(-1);
                g.set_ready_error(result.err().unwrap_or_default().into());
                g.invoke_recheck();
            });
        });
    });

    // Finish: optionally launch installed SebWatch and quit the wizard.
    let weak = window.as_weak();
    state.on_finish(move || {
        if let Some(win) = weak.upgrade()
            && win.global::<SetupState>().get_open_app()
            && !preview
        {
            #[cfg(target_os = "linux")]
            let bin = {
                let installed = PathBuf::from("/usr/bin/sebwatch");
                if installed.exists() {
                    installed
                } else {
                    std::env::current_exe().unwrap_or(installed)
                }
            };
            #[cfg(not(target_os = "linux"))]
            let bin = std::env::current_exe().unwrap_or_default();
            let _ = std::process::Command::new(bin)
                .stdin(std::process::Stdio::null())
                .spawn();
        }
        let _ = slint::quit_event_loop();
    });

    if auto_install {
        window.global::<SetupState>().invoke_start_install();
    } else if initial_step == Step::Ready {
        window.global::<SetupState>().invoke_recheck();
    }

    window.show()?;
    if let Start::Install {
        started_file: Some(path),
        ..
    } = &start
    {
        let _ = std::fs::write(path, "1");
    }
    slint::run_event_loop_until_quit()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn done_marker_distinguishes_fresh_partial_and_completed_installs() {
        assert!(!done_from(None));
        assert!(!done_from(Some("started")));
        assert!(!done_from(Some("")));
        assert!(done_from(Some("done")));
        assert!(done_from(Some("done\n")));
    }

    #[test]
    fn initial_language_respects_saved_setting_and_installer_lang_flag() {
        assert_eq!(
            initial_language_choice(Some(LanguageChoice::English), Some("zh"), Language::ZhCn),
            LanguageChoice::English
        );
        assert_eq!(
            initial_language_choice(None, Some("zh"), Language::ZhCn),
            LanguageChoice::System
        );
        assert_eq!(
            initial_language_choice(None, Some("zh"), Language::En),
            LanguageChoice::ZhCn
        );
        assert_eq!(
            initial_language_choice(None, Some("en"), Language::ZhCn),
            LanguageChoice::English
        );
        assert_eq!(
            initial_language_choice(None, None, Language::En),
            LanguageChoice::System
        );
    }

    #[test]
    fn parse_args_recognizes_linux_windows_and_preview_modes() {
        let s = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(parse_args(&s(&["sebwatch"])), None);
        assert_eq!(
            parse_args(&s(&[
                "sebwatch",
                "--setup",
                "/tmp/SebWatch-setup.sh",
                "--started-file",
                "/tmp/started",
            ])),
            Some((
                Start::Install {
                    installer: PathBuf::from("/tmp/SebWatch-setup.sh"),
                    started_file: Some(PathBuf::from("/tmp/started")),
                },
                None
            ))
        );
        assert_eq!(
            parse_args(&s(&[
                "sebwatch",
                "--setup-after-install",
                "--lang",
                "zh",
                "--upgrade",
            ])),
            Some((Start::AfterInstall { upgrade: true }, Some("zh".into())))
        );
        assert_eq!(
            parse_args(&s(&[
                "sebwatch",
                "--setup-step",
                "2",
                "--theme",
                "dark",
                "--lang",
                "zh",
            ])),
            Some((
                Start::Preview {
                    step: 2,
                    theme: Some(ThemeChoice::Dark),
                },
                Some("zh".into())
            ))
        );
    }

    #[test]
    fn ready_needs_translate_cleanly_in_english_and_chinese() {
        i18n::set(Language::En);
        let ok_helper = ReadyNeed::Helper {
            wanted: true,
            running: true,
        };
        assert!(ok_helper.is_ok());
        assert_eq!(ok_helper.to_slint().action, "");

        let missing_helper = ReadyNeed::Helper {
            wanted: true,
            running: false,
        };
        assert!(!missing_helper.is_ok());
        assert_eq!(missing_helper.to_slint().action, "Start");

        let unbound = ReadyNeed::Shortcut {
            wanted: true,
            keys: "Win+Esc".into(),
            ok: false,
            can_fix: true,
            detail: None,
        };
        assert!(!unbound.is_ok());
        assert_eq!(unbound.to_slint().action, "Bind");

        i18n::set(Language::ZhCn);
        assert_eq!(missing_helper.to_slint().action, "启动");
        assert_eq!(unbound.to_slint().action, "绑定");
        assert!(unbound.to_slint().text.contains("Win+Esc"));
        i18n::set(Language::En);
    }
}
