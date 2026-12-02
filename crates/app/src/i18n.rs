//! Internationalization: English (`en`) and Simplified Chinese (`zh-CN`), with automatic system
//! locale detection for `LanguageChoice::System` and live propagation to Slint's `L10n` global.

use slint::ComponentHandle;

use crate::{L10n, LanguageChoice, MainWindow, SetupWindow};

/// A resolved UI language.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    En,
    ZhCn,
}

impl Language {
    pub const fn is_cjk(self) -> bool {
        matches!(self, Language::ZhCn)
    }
}

#[cfg(not(test))]
mod active {
    use std::sync::atomic::{AtomicU8, Ordering};

    use super::Language;

    static CURRENT: AtomicU8 = AtomicU8::new(0);

    pub fn get() -> Language {
        match CURRENT.load(Ordering::Relaxed) {
            1 => Language::ZhCn,
            _ => Language::En,
        }
    }

    pub fn set(lang: Language) {
        CURRENT.store(
            match lang {
                Language::En => 0,
                Language::ZhCn => 1,
            },
            Ordering::Relaxed,
        );
    }
}

// Per-thread language in tests so parallel test threads stay completely deterministic and isolated
// (defaulting to English unless a test explicitly switches to Chinese).
#[cfg(test)]
mod active {
    use std::cell::Cell;

    use super::Language;

    thread_local! {
        static CURRENT: Cell<Language> = const { Cell::new(Language::En) };
    }

    pub fn get() -> Language {
        CURRENT.with(Cell::get)
    }

    pub fn set(lang: Language) {
        CURRENT.with(|cell| cell.set(lang));
    }
}

/// The active resolved UI language.
pub fn current() -> Language {
    active::get()
}

/// Sets the active resolved UI language without touching a window (primarily for tests).
pub fn set(lang: Language) {
    active::set(lang);
}

/// Resolves a user's `LanguageChoice` (`System`, `English`, `ZhCn`) into a concrete `Language`.
pub fn resolve(choice: LanguageChoice) -> Language {
    match choice {
        LanguageChoice::System => detect_system_language(),
        LanguageChoice::English => Language::En,
        LanguageChoice::ZhCn => Language::ZhCn,
    }
}

/// Matches a single locale/language tag against SebWatch's supported languages.
/// Returns `Some(Language::ZhCn)` for `zh*` tags, `Some(Language::En)` for `en*` tags,
/// and `None` for unsupported or empty tags so preference lists can inspect the next entry.
pub fn supported_language_from_tag(tag: &str) -> Option<Language> {
    let tag = tag.trim();
    let has_prefix = |prefix: &[u8; 2]| {
        tag.len() >= 2
            && tag.as_bytes()[..2].eq_ignore_ascii_case(prefix)
            && (tag.len() == 2 || matches!(tag.as_bytes()[2], b'_' | b'-' | b'.' | b'@'))
    };
    if has_prefix(b"zh") {
        Some(Language::ZhCn)
    } else if has_prefix(b"en") {
        Some(Language::En)
    } else {
        None
    }
}

/// Maps a single locale/language tag (e.g. `"zh_CN.UTF-8"`, `"zh-Hans"`, `"en_US"`, `"C"`) to a
/// supported [`Language`]. Tags starting with `zh` (case-insensitive) resolve to Simplified
/// Chinese; everything else resolves to English.
#[cfg(any(not(windows), test))]
pub fn language_from_tag(tag: &str) -> Language {
    supported_language_from_tag(tag).unwrap_or(Language::En)
}

#[cfg(any(not(windows), test))]
fn is_c_or_posix(locale: &str) -> bool {
    let locale = locale.trim();
    locale.eq_ignore_ascii_case("C")
        || locale.eq_ignore_ascii_case("POSIX")
        || (locale.len() >= 2
            && locale.as_bytes()[0].eq_ignore_ascii_case(&b'C')
            && matches!(locale.as_bytes()[1], b'.' | b'@'))
}

/// Resolves Linux/Unix locale environment variables following GNU gettext / KDE Plasma precedence:
/// 1. Resolve the POSIX message locale from the first non-empty `LC_ALL` → `LC_MESSAGES` → `LANG`.
/// 2. If that message locale is `"C"`, `"POSIX"`, or `"C.*"`, return English immediately.
/// 3. Otherwise, if `LANGUAGE` is non-empty, inspect its colon-separated entries in order and
///    return the first supported language (`zh*` → Chinese, `en*`/`C`/`POSIX` → English;
///    unsupported entries like `fr` are skipped).
/// 4. If `LANGUAGE` had no supported match, fall back to the resolved message locale.
#[cfg(any(not(windows), test))]
pub fn language_from_env(
    lc_all: Option<&str>,
    lc_messages: Option<&str>,
    lang: Option<&str>,
    language: Option<&str>,
) -> Language {
    let message_locale = [lc_all, lc_messages, lang]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty());

    if let Some(locale) = message_locale
        && is_c_or_posix(locale)
    {
        return Language::En;
    }

    if let Some(list) = language
        && let Some(found) = list
            .split(':')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .find_map(|tag| {
                if is_c_or_posix(tag) {
                    Some(Language::En)
                } else {
                    supported_language_from_tag(tag)
                }
            })
    {
        return found;
    }

    message_locale.map_or(Language::En, language_from_tag)
}

/// Detects the system UI language from POSIX/gettext locale environment variables on Linux/Unix.
#[cfg(not(windows))]
pub fn detect_system_language() -> Language {
    let get = |name: &str| std::env::var(name).ok();
    language_from_env(
        get("LC_ALL").as_deref(),
        get("LC_MESSAGES").as_deref(),
        get("LANG").as_deref(),
        get("LANGUAGE").as_deref(),
    )
}

/// Parses a Windows `GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, ...)` UTF-16 double-NUL
/// terminated language list, returning the first supported [`Language`] (`zh*` or `en*`),
/// or [`Language::En`] if none match.
#[cfg(any(windows, test))]
pub fn language_from_utf16_multi_sz(buf: &[u16]) -> Language {
    for entry in buf.split(|&u| u == 0) {
        if entry.is_empty() {
            break;
        }
        let tag = String::from_utf16_lossy(entry);
        if let Some(lang) = supported_language_from_tag(&tag) {
            return lang;
        }
    }
    Language::En
}

/// Detects the user's Windows Display Language via `GetUserPreferredUILanguages`.
#[cfg(windows)]
pub fn detect_system_language() -> Language {
    use windows_sys::Win32::Globalization::{GetUserPreferredUILanguages, MUI_LANGUAGE_NAME};

    let mut count: u32 = 0;
    let mut len: u32 = 0;
    // SAFETY: Passing NULL queries the required UTF-16 buffer length in code units.
    let ok = unsafe {
        GetUserPreferredUILanguages(
            MUI_LANGUAGE_NAME,
            &mut count,
            std::ptr::null_mut(),
            &mut len,
        )
    };
    if ok == 0 || len == 0 {
        return Language::En;
    }
    let mut buf = vec![0u16; len as usize];
    // SAFETY: `buf` holds `len` UTF-16 code units as requested by the size query above.
    let ok = unsafe {
        GetUserPreferredUILanguages(MUI_LANGUAGE_NAME, &mut count, buf.as_mut_ptr(), &mut len)
    };
    if ok == 0 {
        return Language::En;
    }
    language_from_utf16_multi_sz(&buf[..buf.len().min(len as usize)])
}

/// Applies `choice` to `window` (`L10n` global and active language) and returns the resolved
/// [`Language`].
pub fn apply(window: &MainWindow, choice: LanguageChoice) -> Language {
    let lang = resolve(choice);
    apply_resolved(window, choice, lang);
    lang
}

/// Applies an explicit `choice` and resolved `lang` to `window`.
pub fn apply_resolved(window: &MainWindow, choice: LanguageChoice, lang: Language) {
    set(lang);
    let l10n = window.global::<L10n>();
    l10n.set_choice(choice);
    populate_slint(&l10n, lang);
}

/// Applies `choice` to the setup wizard window (`L10n` global and active language).
pub fn apply_setup(window: &SetupWindow, choice: LanguageChoice) -> Language {
    let lang = resolve(choice);
    apply_setup_resolved(window, choice, lang);
    lang
}

/// Applies an explicit `choice` and resolved `lang` to the setup wizard window.
pub fn apply_setup_resolved(window: &SetupWindow, choice: LanguageChoice, lang: Language) {
    set(lang);
    let l10n = window.global::<L10n>();
    l10n.set_choice(choice);
    populate_slint(&l10n, lang);
}

/// Populates every localized property on Slint's `L10n` global for `lang`.
pub fn populate_slint(l10n: &L10n<'_>, lang: Language) {
    l10n.set_cjk(lang.is_cjk());
    match lang {
        Language::En => {
            l10n.set_win_minimise("Minimise".into());
            l10n.set_win_maximise("Maximise".into());
            l10n.set_win_restore("Restore".into());
            l10n.set_win_close("Close".into());

            l10n.set_tab_ram("RAM".into());
            l10n.set_tab_vram("VRAM".into());
            l10n.set_tab_disk("Disk".into());
            l10n.set_no_gpu("No GPU found".into());

            l10n.set_totals_label("Totals".into());

            l10n.set_pressure_high("Memory pressure high".into());
            l10n.set_most_in_swap("Most in swap".into());
            l10n.set_swap_col_ram("RAM".into());
            l10n.set_swap_col_swap("Swap".into());

            l10n.set_menu_label("Menu".into());
            l10n.set_theme_heading("Theme".into());
            l10n.set_theme_system("System".into());
            l10n.set_theme_system_note_desktop("(follows the desktop)".into());
            l10n.set_theme_system_note_windows("(follows Windows)".into());
            l10n.set_theme_light("Light".into());
            l10n.set_theme_light_windows("Windows Light".into());
            l10n.set_theme_dark("Dark".into());
            l10n.set_theme_dark_windows("Windows Dark".into());
            l10n.set_theme_sebchat("SebChat".into());

            l10n.set_language_heading("Language".into());
            l10n.set_language_system("System".into());
            l10n.set_language_system_note_desktop("(follows the desktop)".into());
            l10n.set_language_system_note_windows("(follows Windows)".into());

            l10n.set_shortcut_heading("Shortcut".into());
            l10n.set_shortcut_open_with("Open SebWatch with".into());
            l10n.set_shortcut_change("Change shortcut…".into());
            l10n.set_shortcut_press("Press the new shortcut".into());
            l10n.set_shortcut_use("Use the shortcut".into());

            l10n.set_version_heading("Version".into());
            l10n.set_version_updating_prefix("Updating to ".into());
            l10n.set_version_try_again("Try again".into());
            l10n.set_version_release_page("Open the release page ↗".into());
            l10n.set_version_update_prefix("Update to ".into());
            l10n.set_version_patch_notes("Patch notes".into());
            l10n.set_version_check("Check for updates".into());
            l10n.set_version_auto_check("Check automatically".into());
            l10n.set_version_auto_check_desc("At every start and once a day".into());

            l10n.set_network_heading("Network".into());
            l10n.set_network_helper("Network helper".into());
            l10n.set_network_enabling("Enabling…".into());
            l10n.set_network_updating("Updating…".into());
            l10n.set_network_not_installed("Not installed".into());
            l10n.set_network_out_of_date("Out of date".into());
            l10n.set_network_running("Running".into());
            l10n.set_network_enable("Enable…".into());

            l10n.set_menu_desc_theme("Theme".into());
            l10n.set_menu_desc_language(", language".into());
            l10n.set_menu_desc_shortcut(", shortcut".into());
            l10n.set_menu_desc_version_net(", version and network helper".into());
            l10n.set_menu_desc_version(" and version".into());
            l10n.set_menu_desc_update_prefix(", update to ".into());
            l10n.set_menu_desc_update_suffix(" available".into());

            l10n.set_patch_notes_title("Patch notes".into());
            l10n.set_patch_notes_new_suffix(" · new".into());
            l10n.set_patch_notes_running_suffix(" · running".into());
            l10n.set_patch_notes_empty("No notes for this release.".into());
            l10n.set_close("Close".into());

            l10n.set_drive_label("Drive".into());
            l10n.set_disk_space_by_folder("Disk space by folder".into());
            l10n.set_disk_scan("Scan".into());
            l10n.set_disk_rescan("Rescan".into());
            l10n.set_disk_cancel("Cancel".into());
            l10n.set_disk_scan_as_admin("Scan as admin".into());
            l10n.set_disk_not_scanned_yet("Not scanned yet — scan to see space by folder".into());

            l10n.set_col_name("Name".into());
            l10n.set_col_ram("RAM in use".into());
            l10n.set_col_swap("Swapped out".into());
            l10n.set_col_cache("File cache".into());
            l10n.set_col_cpu("CPU (cores)".into());
            l10n.set_col_disk("Disk".into());
            l10n.set_col_down("Download".into());
            l10n.set_col_up("Upload".into());
            l10n.set_col_gpu("GPU".into());
            l10n.set_col_nvidia("NVIDIA".into());
            l10n.set_col_vram("VRAM".into());
            l10n.set_col_ram_about("incl. kernel memory and zswap".into());
            l10n.set_col_cpu_about("1.00 = one core".into());
            l10n.set_columns_label("Columns".into());
            l10n.set_apps_label("Apps".into());
            l10n.set_row_expanded("expanded, ".into());
            l10n.set_row_collapsed("collapsed, ".into());
            l10n.set_row_igpu_suffix(" GPU ".into());
            l10n.set_row_gpu_prefix("GPU ".into());
            l10n.set_row_nvidia_gpu_prefix("NVIDIA GPU ".into());

            l10n.set_search_placeholder("Search apps, groups or PIDs".into());
            l10n.set_clear_search("Clear search".into());
            l10n.set_end_prefix("End ".into());
            l10n.set_kill_prefix("Kill ".into());
            l10n.set_end_tip_note("Asks it to close, as closing its window would.".into());
            l10n.set_kill_tip_note("Stops it at once; unsaved work is lost.".into());
            l10n.set_pause("Pause".into());
            l10n.set_resume("Resume".into());
            l10n.set_pause_note(
                "Freezes the window: SebWatch stops reading until you resume.".into(),
            );
            l10n.set_resume_note("Reads again and updates the window.".into());
            l10n.set_paused_at_prefix("Paused at ".into());
            l10n.set_paused_at_suffix(". Nothing updates until you resume.".into());
            l10n.set_kill_refused_prefix("Kill: ".into());

            l10n.set_unsplit_title("SebWatch can't split memory by app on this system".into());
            l10n.set_unsplit_body(
                "It needs cgroup v2 memory accounting and the per-app groups a systemd user session creates; this system has neither. The bars above still show the totals."
                    .into(),
            );
            l10n.set_warning_label("Warning".into());

            l10n.set_confirm_end_prefix("End ".into());
            l10n.set_confirm_kill_prefix("Kill ".into());
            l10n.set_confirm_question_suffix("?".into());
            l10n.set_confirm_kill_body("It stops at once. Unsaved work is lost.".into());
            l10n.set_confirm_end_body(
                "It is part of the desktop: ending it can close your session or leave the screen blank."
                    .into(),
            );
            l10n.set_confirm_end_btn("End".into());
            l10n.set_confirm_kill_btn("Kill".into());
            l10n.set_cancel("Cancel".into());

            l10n.set_setup_window_title("SebWatch Setup".into());
            l10n.set_setup_step_prefix("Step ".into());
            l10n.set_setup_step_of(" of ".into());
            l10n.set_setup_step_suffix("".into());
            l10n.set_setup_welcome_title("Hi! Let's set up SebWatch".into());
            l10n.set_setup_welcome_intro(
                "See what each app uses — RAM, CPU, GPU, disk, and network — with the parts adding up to the totals."
                    .into(),
            );
            l10n.set_setup_welcome_details(
                "This installs SebWatch, its launcher entry, and the system helper for per-app network activity."
                    .into(),
            );
            l10n.set_setup_welcome_upgrade(
                "Already have SebWatch? This updates it and keeps all your settings.".into(),
            );
            l10n.set_setup_install_btn("Install".into());
            l10n.set_setup_installing_title("Setting up SebWatch".into());
            l10n.set_setup_phase_packages("Installing SebWatch packages…".into());
            l10n.set_setup_phase_finishing("Finishing setup…".into());
            l10n.set_setup_phase_failed("Installation didn't finish".into());
            l10n.set_setup_phase_packages_hint(
                "Approve the administrator prompt when asked. Your settings stay.".into(),
            );
            l10n.set_setup_phase_finishing_hint(
                "Checking installed files and helper status…".into(),
            );
            l10n.set_setup_retry_btn("Retry".into());
            l10n.set_setup_common_title("Common settings".into());
            l10n.set_setup_common_subtitle(
                "You can change all of these later in SebWatch's menu.".into(),
            );
            l10n.set_setup_shortcut_title("Global shortcut".into());
            l10n.set_setup_shortcut_change("Change…".into());
            l10n.set_setup_shortcut_press("Press shortcut…".into());
            l10n.set_setup_helper_title_linux("Network helper".into());
            l10n.set_setup_helper_desc_linux("Per-app Download & Upload".into());
            l10n.set_setup_helper_title_windows("Network & Disk helper".into());
            l10n.set_setup_helper_desc_windows("Per-app Disk, Download & Upload".into());
            l10n.set_setup_next_btn("Next".into());
            l10n.set_setup_saving_btn("Saving…".into());
            l10n.set_setup_ready_title("SebWatch is ready!".into());
            l10n.set_setup_checking_title("Checking…".into());
            l10n.set_setup_almost_ready_title("Almost ready".into());
            l10n.set_setup_still_to_do("Still to do for full monitoring:".into());
            l10n.set_setup_tip_shortcut("Open or raise SebWatch from anywhere".into());
            l10n.set_setup_tip_menu("Switch theme, language, or check for updates".into());
            l10n.set_setup_open_app("Open SebWatch".into());
            l10n.set_setup_finish_btn("Finish".into());
        }
        Language::ZhCn => {
            l10n.set_win_minimise("最小化".into());
            l10n.set_win_maximise("最大化".into());
            l10n.set_win_restore("还原".into());
            l10n.set_win_close("关闭".into());

            l10n.set_tab_ram("内存".into());
            l10n.set_tab_vram("显存".into());
            l10n.set_tab_disk("磁盘".into());
            l10n.set_no_gpu("未检测到 GPU".into());

            l10n.set_totals_label("系统概览".into());

            l10n.set_pressure_high("内存压力过高".into());
            l10n.set_most_in_swap("交换空间占用最高".into());
            l10n.set_swap_col_ram("内存".into());
            l10n.set_swap_col_swap("交换空间".into());

            l10n.set_menu_label("菜单".into());
            l10n.set_theme_heading("主题".into());
            l10n.set_theme_system("跟随系统".into());
            l10n.set_theme_system_note_desktop("".into());
            l10n.set_theme_system_note_windows("".into());
            l10n.set_theme_light("浅色".into());
            l10n.set_theme_light_windows("Windows 浅色".into());
            l10n.set_theme_dark("深色".into());
            l10n.set_theme_dark_windows("Windows 深色".into());
            l10n.set_theme_sebchat("SebChat".into());

            l10n.set_language_heading("语言".into());
            l10n.set_language_system("跟随系统".into());
            l10n.set_language_system_note_desktop("".into());
            l10n.set_language_system_note_windows("".into());

            l10n.set_shortcut_heading("快捷键".into());
            l10n.set_shortcut_open_with("打开 SebWatch".into());
            l10n.set_shortcut_change("更改快捷键…".into());
            l10n.set_shortcut_press("按下新快捷键".into());
            l10n.set_shortcut_use("启用快捷键".into());

            l10n.set_version_heading("版本".into());
            l10n.set_version_updating_prefix("正在更新到 ".into());
            l10n.set_version_try_again("重试".into());
            l10n.set_version_release_page("打开发布页 ↗".into());
            l10n.set_version_update_prefix("更新到 ".into());
            l10n.set_version_patch_notes("更新日志".into());
            l10n.set_version_check("检查更新".into());
            l10n.set_version_auto_check("自动检查".into());
            l10n.set_version_auto_check_desc("每次启动时及每天检查一次".into());

            l10n.set_network_heading("网络".into());
            l10n.set_network_helper("网络助手".into());
            l10n.set_network_enabling("正在启用…".into());
            l10n.set_network_updating("正在更新…".into());
            l10n.set_network_not_installed("未安装".into());
            l10n.set_network_out_of_date("已过期".into());
            l10n.set_network_running("运行中".into());
            l10n.set_network_enable("启用…".into());

            l10n.set_menu_desc_theme("主题".into());
            l10n.set_menu_desc_language("、语言".into());
            l10n.set_menu_desc_shortcut("、快捷键".into());
            l10n.set_menu_desc_version_net("、版本和网络助手".into());
            l10n.set_menu_desc_version("和版本".into());
            l10n.set_menu_desc_update_prefix("，有可用更新 ".into());
            l10n.set_menu_desc_update_suffix("".into());

            l10n.set_patch_notes_title("更新日志".into());
            l10n.set_patch_notes_new_suffix(" · 新版本".into());
            l10n.set_patch_notes_running_suffix(" · 当前版本".into());
            l10n.set_patch_notes_empty("此版本暂无更新日志。".into());
            l10n.set_close("关闭".into());

            l10n.set_drive_label("驱动器".into());
            l10n.set_disk_space_by_folder("按文件夹统计磁盘空间".into());
            l10n.set_disk_scan("扫描".into());
            l10n.set_disk_rescan("重新扫描".into());
            l10n.set_disk_cancel("取消".into());
            l10n.set_disk_scan_as_admin("以管理员身份扫描".into());
            l10n.set_disk_not_scanned_yet("尚未扫描 — 扫描以查看各文件夹占用".into());

            l10n.set_col_name("名称".into());
            l10n.set_col_ram("内存占用".into());
            l10n.set_col_swap("交换空间".into());
            l10n.set_col_cache("文件缓存".into());
            l10n.set_col_cpu("CPU (核)".into());
            l10n.set_col_disk("磁盘".into());
            l10n.set_col_down("下载".into());
            l10n.set_col_up("上传".into());
            l10n.set_col_gpu("GPU".into());
            l10n.set_col_nvidia("NVIDIA".into());
            l10n.set_col_vram("显存".into());
            l10n.set_col_ram_about("含内核内存与 zswap".into());
            l10n.set_col_cpu_about("1.00 = 1 个核心".into());
            l10n.set_columns_label("列".into());
            l10n.set_apps_label("应用".into());
            l10n.set_row_expanded("已展开，".into());
            l10n.set_row_collapsed("已折叠，".into());
            l10n.set_row_igpu_suffix(" 显卡 ".into());
            l10n.set_row_gpu_prefix("显卡 ".into());
            l10n.set_row_nvidia_gpu_prefix("NVIDIA 显卡 ".into());

            l10n.set_search_placeholder("搜索应用 / 分组 / PID".into());
            l10n.set_clear_search("清除搜索".into());
            l10n.set_end_prefix("结束 ".into());
            l10n.set_kill_prefix("强制结束 ".into());
            l10n.set_end_tip_note("请求应用正常关闭，如同关闭其窗口。".into());
            l10n.set_kill_tip_note("立即强制终止；未保存的工作将会丢失。".into());
            l10n.set_pause("暂停".into());
            l10n.set_resume("继续".into());
            l10n.set_pause_note("冻结当前画面：在继续前 SebWatch 将停止刷新数据。".into());
            l10n.set_resume_note("恢复读取并刷新窗口数据。".into());
            l10n.set_paused_at_prefix("已于 ".into());
            l10n.set_paused_at_suffix(" 暂停。恢复前不再更新。".into());
            l10n.set_kill_refused_prefix("强制结束：".into());

            l10n.set_unsplit_title("SebWatch 无法在此系统上按应用拆分内存".into());
            l10n.set_unsplit_body(
                "该功能需要 cgroup v2 内存统计以及 systemd 用户会话创建的按应用分组；当前系统均不支持。上方进度条仍会显示总体用量。"
                    .into(),
            );
            l10n.set_warning_label("警告".into());

            l10n.set_confirm_end_prefix("结束 ".into());
            l10n.set_confirm_kill_prefix("强制结束 ".into());
            l10n.set_confirm_question_suffix("？".into());
            l10n.set_confirm_kill_body("将立即终止，未保存的工作会丢失。".into());
            l10n.set_confirm_end_body(
                "它是桌面环境的一部分：结束它可能会导致会话关闭或屏幕黑屏。".into(),
            );
            l10n.set_confirm_end_btn("结束".into());
            l10n.set_confirm_kill_btn("强制结束".into());
            l10n.set_cancel("取消".into());

            l10n.set_setup_window_title("SebWatch 安装向导".into());
            l10n.set_setup_step_prefix("第 ".into());
            l10n.set_setup_step_of(" / ".into());
            l10n.set_setup_step_suffix(" 步".into());
            l10n.set_setup_welcome_title("你好！来安装 SebWatch 吧".into());
            l10n.set_setup_welcome_intro(
                "一目了然地查看每个应用占用的内存、CPU、GPU、磁盘与网络，各项之和精确等于系统总量。"
                    .into(),
            );
            l10n.set_setup_welcome_details(
                "这将安装 SebWatch、应用启动器，以及用于按应用监控网络的系统助手。".into(),
            );
            l10n.set_setup_welcome_upgrade(
                "已经装过 SebWatch？这次会直接更新它，并保留你的全部设置。".into(),
            );
            l10n.set_setup_install_btn("安装".into());
            l10n.set_setup_installing_title("正在安装 SebWatch".into());
            l10n.set_setup_phase_packages("正在安装 SebWatch 软件包…".into());
            l10n.set_setup_phase_finishing("正在完成设置…".into());
            l10n.set_setup_phase_failed("安装未能完成".into());
            l10n.set_setup_phase_packages_hint(
                "请在弹出提示时批准管理员权限。你的设置会保留。".into(),
            );
            l10n.set_setup_phase_finishing_hint("正在检查已安装文件与助手服务状态…".into());
            l10n.set_setup_retry_btn("重试".into());
            l10n.set_setup_common_title("常用设置".into());
            l10n.set_setup_common_subtitle("这些选项之后都可以随时在 SebWatch 菜单中修改。".into());
            l10n.set_setup_shortcut_title("全局快捷键".into());
            l10n.set_setup_shortcut_change("更改…".into());
            l10n.set_setup_shortcut_press("按下快捷键…".into());
            l10n.set_setup_helper_title_linux("网络助手".into());
            l10n.set_setup_helper_desc_linux("按应用统计下载与上传".into());
            l10n.set_setup_helper_title_windows("网络与磁盘助手".into());
            l10n.set_setup_helper_desc_windows("按应用统计磁盘、下载与上传".into());
            l10n.set_setup_next_btn("下一步".into());
            l10n.set_setup_saving_btn("正在保存…".into());
            l10n.set_setup_ready_title("SebWatch 已准备就绪！".into());
            l10n.set_setup_checking_title("正在检查…".into());
            l10n.set_setup_almost_ready_title("即将就绪".into());
            l10n.set_setup_still_to_do("完成以下检查即可启用全部监控功能：".into());
            l10n.set_setup_tip_shortcut("随时随地打开或唤起 SebWatch".into());
            l10n.set_setup_tip_menu("切换主题、语言或检查更新".into());
            l10n.set_setup_open_app("打开 SebWatch".into());
            l10n.set_setup_finish_btn("完成".into());
        }
    }
}

/// Picks `en` or `zh` based on the current active language.
pub fn pick(en: &'static str, zh: &'static str) -> &'static str {
    match current() {
        Language::En => en,
        Language::ZhCn => zh,
    }
}

/// Translates platform-provided memory label strings (`Host::LABELS`).
pub fn platform_label(en: &'static str) -> &'static str {
    match current() {
        Language::En => en,
        Language::ZhCn => match en {
            "Swap" => "交换空间",
            "Page file" => "页面文件",
            "Zswap pool" => "zswap 压缩池",
            "Compressed memory" => "压缩内存",
            "File cache/available" => "文件缓存/可用",
            "File cache" => "文件缓存",
            "Kernel, drivers and unattributed" => "内核 / 驱动及未归类",
            "Left by closed apps" => "已关闭应用残留",
            other => other,
        },
    }
}

/// Translates Windows kernel pool names in `Snapshot::kernel_parts`.
pub fn kernel_part(en: &'static str) -> &'static str {
    match current() {
        Language::En => en,
        Language::ZhCn => match en {
            "Nonpaged pool" => "非分页池",
            "Paged pool" => "分页池",
            "Modified pages" => "已修改页",
            other => other,
        },
    }
}

/// Translates `"<n> agents"` / `"<n> groups"` in `App::detail` at render time so language switches
/// update immediately without needing a fresh snapshot.
pub fn app_detail(detail: &str) -> String {
    if current() == Language::En {
        return detail.to_string();
    }
    if let Some(n) = detail.strip_suffix(" agents")
        && n.chars().all(|c| c.is_ascii_digit())
        && !n.is_empty()
    {
        return format!("{n} 个代理");
    }
    if let Some(n) = detail.strip_suffix(" groups")
        && n.chars().all(|c| c.is_ascii_digit())
        && !n.is_empty()
    {
        return format!("{n} 个分组");
    }
    detail.to_string()
}

/// Formats a process's structured details line (`owner`, `started`, `args`) in the active
/// language without modifying command-line arguments.
pub fn process_about(owner: Option<&str>, started: Option<&str>, args: Option<&str>) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(owner) = owner.filter(|s| !s.is_empty()) {
        parts.push(owner.into());
    }
    if let Some(when) = started.filter(|s| !s.is_empty()) {
        parts.push(match current() {
            Language::En => format!("started {when}"),
            Language::ZhCn => format!("启动于 {}", localize_started_when(when)),
        });
    }
    if let Some(args) = args.filter(|s| !s.is_empty()) {
        parts.push(args.into());
    }
    parts.join(" · ")
}

fn localize_started_when(when: &str) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let parts: Vec<&str> = when.split(' ').collect();
    if parts.len() >= 3
        && let Some(month) = MONTHS.iter().position(|&m| m == parts[0])
    {
        let m = month + 1;
        let d = parts[1];
        if parts.len() == 4 {
            // "Dec 31 2026 23:58" -> "2026年12月31日 23:58"
            return format!("{}年{m}月{d}日 {}", parts[2], parts[3]);
        }
        // "Nov 29 18:40" -> "11月29日 18:40"
        return format!("{m}月{d}日 {}", parts[2]);
    }
    when.to_string()
}

pub fn apps_count(n: usize) -> String {
    match current() {
        Language::En => format!("{n} app{}", if n == 1 { "" } else { "s" }),
        Language::ZhCn => format!("{n} 个应用"),
    }
}

pub fn more_apps(n: usize) -> String {
    match current() {
        Language::En => format!("{n} more apps"),
        Language::ZhCn => format!("其余 {n} 个应用"),
    }
}

pub fn used_of(used: &str, total: &str) -> String {
    match current() {
        Language::En => format!("{used} used of {total}"),
        Language::ZhCn => format!("已用 {used} / 共 {total}"),
    }
}

pub fn of_total(used: &str, total: &str) -> String {
    match current() {
        Language::En => format!("{used} of {total}"),
        Language::ZhCn => format!("{used} / 共 {total}"),
    }
}

pub fn used_only(used: &str) -> String {
    match current() {
        Language::En => format!("{used} used"),
        Language::ZhCn => format!("已用 {used}"),
    }
}

pub fn of_cores(n: u32) -> String {
    match current() {
        Language::En => format!("of {n} cores"),
        Language::ZhCn => format!("共 {n} 核"),
    }
}

pub fn gpu_bar_title(name: Option<&str>, vendor: &str) -> String {
    match (current(), name.map(str::trim).filter(|n| !n.is_empty())) {
        (Language::En, Some(name)) => format!("{name} VRAM"),
        (Language::En, None) => format!("{vendor} GPU VRAM"),
        (Language::ZhCn, Some(name)) => format!("{name} 显存"),
        (Language::ZhCn, None) => format!("{vendor} GPU 显存"),
    }
}

pub fn igpu_bar_title(name: Option<&str>, vendor: &str) -> String {
    match (current(), name.map(str::trim).filter(|n| !n.is_empty())) {
        (Language::En, Some(name)) => format!("{name} Available Memory"),
        (Language::En, None) => format!("{vendor} GPU Available Memory"),
        (Language::ZhCn, Some(name)) => format!("{name} 可用内存"),
        (Language::ZhCn, None) => format!("{vendor} GPU 可用内存"),
    }
}

pub fn filtered_summary(shown: usize, total: usize) -> String {
    match current() {
        Language::En => {
            format!("Filtered: {shown} of {total} apps · the bars show the whole system")
        }
        Language::ZhCn => format!("已筛选：{shown}/{total} 个应用 · 上方进度条显示整个系统"),
    }
}

pub fn stale_warning(failures: u32, error: &str, shown_at: &str) -> String {
    match current() {
        Language::En => format!(
            "Not updating: the last {} failed ({error}). Showing the reading from {shown_at}.",
            if failures == 1 {
                "reading".into()
            } else {
                format!("{failures} readings")
            },
        ),
        Language::ZhCn => {
            if failures == 1 {
                format!("已停止更新：上次读取失败（{error}）。当前显示 {shown_at} 的数据。")
            } else {
                format!(
                    "已停止更新：最近 {failures} 次读取失败（{error}）。当前显示 {shown_at} 的数据。"
                )
            }
        }
    }
}

pub fn incl_zswap(size: &str) -> String {
    match current() {
        Language::En => format!("incl. zswap {size}"),
        Language::ZhCn => format!("含 zswap {size}"),
    }
}

pub fn swap_note(size: &str) -> String {
    match current() {
        Language::En => format!("swap {size}"),
        Language::ZhCn => format!("交换空间 {size}"),
    }
}

pub fn in_file_cache(size: &str) -> String {
    match current() {
        Language::En => format!("+{size} in File cache"),
        Language::ZhCn => format!("+{size} 位于文件缓存"),
    }
}

pub fn incl_kernel_caches(size: &str) -> String {
    match current() {
        Language::En => format!("incl. kernel caches {size}"),
        Language::ZhCn => format!("含内核缓存 {size}"),
    }
}

pub fn swap_and_commit_title(swap_label_en: &'static str) -> String {
    match current() {
        Language::En => format!("{swap_label_en} and commit charge"),
        Language::ZhCn => format!("{}与提交大小", platform_label(swap_label_en)),
    }
}

pub fn pressure_waiting(p: f64) -> String {
    match current() {
        Language::En => format!("· {p:.0}% waiting"),
        Language::ZhCn => format!("· {p:.0}% 等待"),
    }
}

pub fn zswap_in_ram(stored: &str, pool: &str) -> String {
    match current() {
        Language::En => format!("{stored} in {pool} of RAM"),
        Language::ZhCn => format!("{stored}（占用 {pool} 内存）"),
    }
}

pub fn unreadable_suffix(count: usize) -> String {
    match current() {
        Language::En => format!(" · {count} unreadable"),
        Language::ZhCn => format!(" · {count} 个无法读取"),
    }
}

pub fn processes_show_more(size: &str) -> String {
    match current() {
        Language::En => format!(" · processes show {size} more"),
        Language::ZhCn => format!(" · 进程合计多出 {size}"),
    }
}

pub fn shared_pages(size: &str) -> String {
    match current() {
        Language::En => format!("Shared pages: +{size}"),
        Language::ZhCn => format!("共享内存页：+{size}"),
    }
}

pub fn other_user_list(list: &str) -> String {
    match current() {
        Language::En => format!("Other user: {list}"),
        Language::ZhCn => format!("其他用户：{list}"),
    }
}

pub fn unreadable_list(list: &str) -> String {
    match current() {
        Language::En => format!("Unreadable: {list}"),
        Language::ZhCn => format!("无法读取：{list}"),
    }
}

pub fn igpu_hidden(tile_counts_it: bool) -> String {
    match (current(), tile_counts_it) {
        (Language::En, true) => "Privileged: unreadable\nIn the GPU tile".into(),
        (Language::En, false) => "Privileged: unreadable".into(),
        (Language::ZhCn, true) => "无权限：无法读取\n已计入 GPU 卡片".into(),
        (Language::ZhCn, false) => "无权限：无法读取".into(),
    }
}

pub fn end_failed(kill: bool, name: &str, why: &str) -> String {
    let why = why.trim_end_matches(['.', '。']);
    match (current(), kill) {
        (Language::En, true) => format!("Could not kill {name}: {why}."),
        (Language::En, false) => format!("Could not end {name}: {why}."),
        (Language::ZhCn, true) => format!("无法强制结束 {name}：{why}。"),
        (Language::ZhCn, false) => format!("无法结束 {name}：{why}。"),
    }
}

pub fn still_running_after_end(secs: u64) -> String {
    match current() {
        Language::En => format!("Still running {secs} s after End."),
        Language::ZhCn => format!("结束 {secs} 秒后仍在运行。"),
    }
}

// --- Disk page strings ---

pub fn disk_scanned_space(used: &str, total: &str, ago_secs: u64) -> String {
    let mins = ago_secs / 60;
    match current() {
        Language::En => {
            let ago = match mins {
                0 => "just now".into(),
                m @ 1..60 => format!("{m} min ago"),
                m @ 60..1440 => format!("{} h ago", m / 60),
                1440..2880 => "1 day ago".into(),
                m => format!("{} days ago", m / 1440),
            };
            format!("{used} used of {total} · scanned {ago}")
        }
        Language::ZhCn => {
            let ago = match mins {
                0 => "刚刚扫描".into(),
                m @ 1..60 => format!("{m} 分钟前扫描"),
                m @ 60..1440 => format!("{} 小时前扫描", m / 60),
                1440..2880 => "1 天前扫描".into(),
                m => format!("{} 天前扫描", m / 1440),
            };
            format!("已用 {used} / 共 {total} · {ago}")
        }
    }
}

pub fn disk_waiting_for(path: &str) -> String {
    match current() {
        Language::En => format!("Waiting for {path} to finish"),
        Language::ZhCn => format!("等待 {path} 扫描完成"),
    }
}

pub fn disk_scanning(path: &str) -> String {
    match current() {
        Language::En => format!("Scanning {path}"),
        Language::ZhCn => format!("正在扫描 {path}"),
    }
}

pub fn disk_scanning_progress(path: &str, files: &str, bytes_str: &str) -> String {
    match current() {
        Language::En => format!("Scanning {path} · {files} files, {bytes_str} so far"),
        Language::ZhCn => format!("正在扫描 {path} · {files} 个文件，已统计 {bytes_str}"),
    }
}

pub fn disk_other_in(name: &str, path: &str, size: &str) -> String {
    match current() {
        Language::En => format!("{name} in {path} · {size}"),
        Language::ZhCn => format!("{path} 中的{name} · {size}"),
    }
}

pub fn disk_folded_detail(names: &[String], has_files: bool) -> String {
    match (current(), names, has_files) {
        (_, [], _) => String::new(),
        (_, [one], false) => one.clone(),
        (Language::En, [one], true) => format!("{one} + files"),
        (Language::ZhCn, [one], true) => format!("{one} 及文件"),
        (Language::En, [first, rest @ ..], false) => format!("{first} + {} more", rest.len()),
        (Language::ZhCn, [first, rest @ ..], false) => format!("{first} 及另外 {} 项", rest.len()),
        (Language::En, [first, rest @ ..], true) => {
            format!("{first} + {} more + files", rest.len())
        }
        (Language::ZhCn, [first, rest @ ..], true) => {
            format!("{first} 及另外 {} 项与文件", rest.len())
        }
    }
}

// --- Version / Update strings ---

pub fn version_available(version: &str) -> String {
    match current() {
        Language::En => format!("{version} is out"),
        Language::ZhCn => "有可用更新".into(),
    }
}

pub fn notes_load_failed(why: &str) -> String {
    match current() {
        Language::En => format!("Can't load the patch notes. {why}"),
        Language::ZhCn => format!("无法加载更新日志。{why}"),
    }
}

// --- Shortcut strings ---

#[cfg(target_os = "linux")]
pub fn shortcut_taken_by(keys: &str, holder: &str) -> String {
    match current() {
        Language::En => format!("{keys} is taken by {holder}."),
        Language::ZhCn => {
            let holder = if holder == "another app" {
                "其他应用"
            } else {
                holder
            };
            format!("{keys} 已被 {holder} 占用。")
        }
    }
}

#[cfg(windows)]
pub fn shortcut_taken_windows(keys: &str) -> String {
    match current() {
        Language::En => format!("{keys} is taken by another app."),
        Language::ZhCn => format!("{keys} 已被其他应用占用。"),
    }
}

#[cfg(windows)]
pub fn shortcut_unavailable_layout(keys: &str) -> String {
    match current() {
        Language::En => format!("{keys} isn't available on this keyboard layout."),
        Language::ZhCn => format!("{keys} 在当前键盘布局下不可用。"),
    }
}

// --- Ending refusal strings ---

#[cfg(target_os = "linux")]
pub fn owned_by(user: &str) -> String {
    match current() {
        Language::En => format!("Owned by {user}: SebWatch can only end your own processes."),
        Language::ZhCn => format!("属于 {user}：SebWatch 只能结束您自己的进程。"),
    }
}

#[cfg(target_os = "linux")]
pub fn user_uid(uid: u32) -> String {
    match current() {
        Language::En => format!("user {uid}"),
        Language::ZhCn => format!("用户 {uid}"),
    }
}

#[cfg(windows)]
pub fn win_error_code(code: u32) -> String {
    match current() {
        Language::En => format!("Error {code}"),
        Language::ZhCn => format!("错误 {code}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn locale_tag_parsing_handles_chinese_and_english_variants() {
        for zh in [
            "zh",
            "ZH",
            "zh_CN",
            "zh_CN.UTF-8",
            "zh_CN.utf8",
            "zh_SG.UTF-8",
            "zh-Hans",
            "zh-Hans-CN",
            "zh-CN",
            "ZH_TW.UTF-8",
            "zh@euro",
            "  zh_CN.UTF-8  ",
        ] {
            assert_eq!(language_from_tag(zh), Language::ZhCn, "tag={zh:?}");
        }
        for en in [
            "",
            "C",
            "C.UTF-8",
            "POSIX",
            "en",
            "en_US",
            "en_US.UTF-8",
            "en-GB",
            "ja_JP.UTF-8",
            "fr_FR.UTF-8",
            "zho",
        ] {
            assert_eq!(language_from_tag(en), Language::En, "tag={en:?}");
        }
    }

    #[test]
    fn posix_env_precedence_and_language_colon_list() {
        // GNU gettext / KDE Plasma: LANGUAGE overrides non-C/POSIX message locales.
        assert_eq!(
            language_from_env(None, None, Some("en_US.UTF-8"), Some("zh_CN:en_US")),
            Language::ZhCn
        );
        assert_eq!(
            language_from_env(None, None, Some("zh_CN.UTF-8"), Some("en:zh_CN")),
            Language::En
        );
        // Unsupported entries in LANGUAGE are skipped until a supported language is found.
        assert_eq!(
            language_from_env(None, None, None, Some("fr:zh_CN")),
            Language::ZhCn
        );
        assert_eq!(
            language_from_env(None, None, Some("en_US.UTF-8"), Some("ja_JP:fr:zh-Hans")),
            Language::ZhCn
        );
        assert_eq!(
            language_from_env(None, None, None, Some(":zh_SG:en")),
            Language::ZhCn
        );
        assert_eq!(
            language_from_env(None, None, None, Some("en_US:zh_CN")),
            Language::En
        );
        // C / POSIX / C.* message locales bypass LANGUAGE and return English immediately.
        assert_eq!(
            language_from_env(Some("C"), None, Some("zh_CN.UTF-8"), Some("zh_CN")),
            Language::En
        );
        assert_eq!(
            language_from_env(Some("C.UTF-8"), None, None, Some("zh_CN:en")),
            Language::En
        );
        assert_eq!(
            language_from_env(None, Some("POSIX"), Some("zh_CN.UTF-8"), Some("zh_CN")),
            Language::En
        );
        assert_eq!(
            language_from_env(None, None, Some("C"), Some("zh_CN")),
            Language::En
        );
        // When LANGUAGE has no supported match (or is unset), fall back to LC_ALL > LC_MESSAGES > LANG.
        assert_eq!(
            language_from_env(
                Some("zh_CN.UTF-8"),
                Some("en_US.UTF-8"),
                Some("en_US.UTF-8"),
                Some("fr:de")
            ),
            Language::ZhCn
        );
        assert_eq!(
            language_from_env(
                Some("en_US.UTF-8"),
                Some("zh_CN.UTF-8"),
                Some("zh_CN.UTF-8"),
                None
            ),
            Language::En
        );
        assert_eq!(
            language_from_env(Some(""), Some("zh_CN.UTF-8"), Some("en_US.UTF-8"), None),
            Language::ZhCn
        );
        assert_eq!(
            language_from_env(None, Some("  "), Some("zh-Hans"), None),
            Language::ZhCn
        );
        // Nothing set defaults to English.
        assert_eq!(language_from_env(None, None, None, None), Language::En);
    }

    #[test]
    fn windows_preferred_ui_languages_multi_sz_parsing() {
        let multi_sz = |entries: &[&str]| -> Vec<u16> {
            let mut out = Vec::new();
            for e in entries {
                out.extend(e.encode_utf16());
                out.push(0);
            }
            out.push(0);
            out
        };
        assert_eq!(
            language_from_utf16_multi_sz(&multi_sz(&["zh-Hans-CN", "en-US"])),
            Language::ZhCn
        );
        assert_eq!(
            language_from_utf16_multi_sz(&multi_sz(&["en-US", "zh-CN"])),
            Language::En
        );
        // Skips unsupported display languages until hitting a supported one.
        assert_eq!(
            language_from_utf16_multi_sz(&multi_sz(&["fr-FR", "ja-JP", "zh-CN"])),
            Language::ZhCn
        );
        assert_eq!(
            language_from_utf16_multi_sz(&multi_sz(&["de-DE", "en-GB", "zh-CN"])),
            Language::En
        );
        // Stops at double-NUL even if trailing garbage follows.
        let mut with_trailing = multi_sz(&["fr-FR"]);
        with_trailing.extend("zh-CN".encode_utf16());
        with_trailing.push(0);
        assert_eq!(language_from_utf16_multi_sz(&with_trailing), Language::En);
        // Empty buffer defaults to English.
        assert_eq!(language_from_utf16_multi_sz(&[0, 0]), Language::En);
        assert_eq!(language_from_utf16_multi_sz(&[]), Language::En);
    }

    #[test]
    fn slint_l10n_populates_non_empty_strings_for_both_languages() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().unwrap();
        for (choice, lang) in [
            (LanguageChoice::English, Language::En),
            (LanguageChoice::ZhCn, Language::ZhCn),
        ] {
            apply_resolved(&ui, choice, lang);
            assert_eq!(current(), lang);
            let l10n = ui.global::<L10n>();
            assert_eq!(l10n.get_choice(), choice);
            assert_eq!(l10n.get_cjk(), lang.is_cjk());
            for (name, val) in [
                ("tab_ram", l10n.get_tab_ram()),
                ("tab_vram", l10n.get_tab_vram()),
                ("tab_disk", l10n.get_tab_disk()),
                ("menu_label", l10n.get_menu_label()),
                ("theme_heading", l10n.get_theme_heading()),
                ("language_heading", l10n.get_language_heading()),
                ("language_system", l10n.get_language_system()),
                ("shortcut_heading", l10n.get_shortcut_heading()),
                ("version_heading", l10n.get_version_heading()),
                ("network_heading", l10n.get_network_heading()),
                ("search_placeholder", l10n.get_search_placeholder()),
                ("col_name", l10n.get_col_name()),
                ("col_ram", l10n.get_col_ram()),
                ("disk_scan", l10n.get_disk_scan()),
                ("pause", l10n.get_pause()),
                ("resume", l10n.get_resume()),
                ("cancel", l10n.get_cancel()),
            ] {
                assert!(!val.is_empty(), "{lang:?}: {name} is empty");
            }
        }
        // Check concrete Simplified Chinese labels.
        assert_eq!(ui.global::<L10n>().get_tab_ram(), "内存");
        assert_eq!(ui.global::<L10n>().get_tab_vram(), "显存");
        assert_eq!(ui.global::<L10n>().get_tab_disk(), "磁盘");
        assert_eq!(ui.global::<L10n>().get_language_heading(), "语言");
        assert_eq!(ui.global::<L10n>().get_theme_heading(), "主题");

        // Switch back to English and verify live update.
        apply_resolved(&ui, LanguageChoice::English, Language::En);
        assert_eq!(ui.global::<L10n>().get_tab_ram(), "RAM");
        assert_eq!(ui.global::<L10n>().get_language_heading(), "Language");
    }

    /// Reads every string property on `L10n` so tests can verify `l10n.slint` defaults never
    /// drift from `populate_slint(..., Language::En)`.
    fn l10n_snapshot(l10n: &L10n<'_>) -> Vec<(&'static str, String)> {
        vec![
            ("win_minimise", l10n.get_win_minimise().into()),
            ("win_maximise", l10n.get_win_maximise().into()),
            ("win_restore", l10n.get_win_restore().into()),
            ("win_close", l10n.get_win_close().into()),
            ("tab_ram", l10n.get_tab_ram().into()),
            ("tab_vram", l10n.get_tab_vram().into()),
            ("tab_disk", l10n.get_tab_disk().into()),
            ("no_gpu", l10n.get_no_gpu().into()),
            ("totals_label", l10n.get_totals_label().into()),
            ("pressure_high", l10n.get_pressure_high().into()),
            ("most_in_swap", l10n.get_most_in_swap().into()),
            ("swap_col_ram", l10n.get_swap_col_ram().into()),
            ("swap_col_swap", l10n.get_swap_col_swap().into()),
            ("menu_label", l10n.get_menu_label().into()),
            ("theme_heading", l10n.get_theme_heading().into()),
            ("theme_system", l10n.get_theme_system().into()),
            (
                "theme_system_note_desktop",
                l10n.get_theme_system_note_desktop().into(),
            ),
            (
                "theme_system_note_windows",
                l10n.get_theme_system_note_windows().into(),
            ),
            ("theme_light", l10n.get_theme_light().into()),
            ("theme_light_windows", l10n.get_theme_light_windows().into()),
            ("theme_dark", l10n.get_theme_dark().into()),
            ("theme_dark_windows", l10n.get_theme_dark_windows().into()),
            ("theme_sebchat", l10n.get_theme_sebchat().into()),
            ("language_heading", l10n.get_language_heading().into()),
            ("language_system", l10n.get_language_system().into()),
            (
                "language_system_note_desktop",
                l10n.get_language_system_note_desktop().into(),
            ),
            (
                "language_system_note_windows",
                l10n.get_language_system_note_windows().into(),
            ),
            ("shortcut_heading", l10n.get_shortcut_heading().into()),
            ("shortcut_open_with", l10n.get_shortcut_open_with().into()),
            ("shortcut_change", l10n.get_shortcut_change().into()),
            ("shortcut_press", l10n.get_shortcut_press().into()),
            ("shortcut_use", l10n.get_shortcut_use().into()),
            ("version_heading", l10n.get_version_heading().into()),
            (
                "version_updating_prefix",
                l10n.get_version_updating_prefix().into(),
            ),
            ("version_try_again", l10n.get_version_try_again().into()),
            (
                "version_release_page",
                l10n.get_version_release_page().into(),
            ),
            (
                "version_update_prefix",
                l10n.get_version_update_prefix().into(),
            ),
            ("version_patch_notes", l10n.get_version_patch_notes().into()),
            ("version_check", l10n.get_version_check().into()),
            ("version_auto_check", l10n.get_version_auto_check().into()),
            (
                "version_auto_check_desc",
                l10n.get_version_auto_check_desc().into(),
            ),
            ("network_heading", l10n.get_network_heading().into()),
            ("network_helper", l10n.get_network_helper().into()),
            ("network_enabling", l10n.get_network_enabling().into()),
            ("network_updating", l10n.get_network_updating().into()),
            (
                "network_not_installed",
                l10n.get_network_not_installed().into(),
            ),
            ("network_out_of_date", l10n.get_network_out_of_date().into()),
            ("network_running", l10n.get_network_running().into()),
            ("network_enable", l10n.get_network_enable().into()),
            ("menu_desc_theme", l10n.get_menu_desc_theme().into()),
            ("menu_desc_language", l10n.get_menu_desc_language().into()),
            ("menu_desc_shortcut", l10n.get_menu_desc_shortcut().into()),
            (
                "menu_desc_version_net",
                l10n.get_menu_desc_version_net().into(),
            ),
            ("menu_desc_version", l10n.get_menu_desc_version().into()),
            (
                "menu_desc_update_prefix",
                l10n.get_menu_desc_update_prefix().into(),
            ),
            (
                "menu_desc_update_suffix",
                l10n.get_menu_desc_update_suffix().into(),
            ),
            ("patch_notes_title", l10n.get_patch_notes_title().into()),
            (
                "patch_notes_new_suffix",
                l10n.get_patch_notes_new_suffix().into(),
            ),
            (
                "patch_notes_running_suffix",
                l10n.get_patch_notes_running_suffix().into(),
            ),
            ("patch_notes_empty", l10n.get_patch_notes_empty().into()),
            ("close", l10n.get_close().into()),
            ("drive_label", l10n.get_drive_label().into()),
            (
                "disk_space_by_folder",
                l10n.get_disk_space_by_folder().into(),
            ),
            ("disk_scan", l10n.get_disk_scan().into()),
            ("disk_rescan", l10n.get_disk_rescan().into()),
            ("disk_cancel", l10n.get_disk_cancel().into()),
            ("disk_scan_as_admin", l10n.get_disk_scan_as_admin().into()),
            (
                "disk_not_scanned_yet",
                l10n.get_disk_not_scanned_yet().into(),
            ),
            ("col_name", l10n.get_col_name().into()),
            ("col_ram", l10n.get_col_ram().into()),
            ("col_swap", l10n.get_col_swap().into()),
            ("col_cache", l10n.get_col_cache().into()),
            ("col_cpu", l10n.get_col_cpu().into()),
            ("col_disk", l10n.get_col_disk().into()),
            ("col_down", l10n.get_col_down().into()),
            ("col_up", l10n.get_col_up().into()),
            ("col_gpu", l10n.get_col_gpu().into()),
            ("col_nvidia", l10n.get_col_nvidia().into()),
            ("col_vram", l10n.get_col_vram().into()),
            ("col_ram_about", l10n.get_col_ram_about().into()),
            ("col_cpu_about", l10n.get_col_cpu_about().into()),
            ("columns_label", l10n.get_columns_label().into()),
            ("apps_label", l10n.get_apps_label().into()),
            ("row_expanded", l10n.get_row_expanded().into()),
            ("row_collapsed", l10n.get_row_collapsed().into()),
            ("row_igpu_suffix", l10n.get_row_igpu_suffix().into()),
            ("row_gpu_prefix", l10n.get_row_gpu_prefix().into()),
            (
                "row_nvidia_gpu_prefix",
                l10n.get_row_nvidia_gpu_prefix().into(),
            ),
            ("search_placeholder", l10n.get_search_placeholder().into()),
            ("clear_search", l10n.get_clear_search().into()),
            ("end_prefix", l10n.get_end_prefix().into()),
            ("kill_prefix", l10n.get_kill_prefix().into()),
            ("end_tip_note", l10n.get_end_tip_note().into()),
            ("kill_tip_note", l10n.get_kill_tip_note().into()),
            ("pause", l10n.get_pause().into()),
            ("resume", l10n.get_resume().into()),
            ("pause_note", l10n.get_pause_note().into()),
            ("resume_note", l10n.get_resume_note().into()),
            ("paused_at_prefix", l10n.get_paused_at_prefix().into()),
            ("paused_at_suffix", l10n.get_paused_at_suffix().into()),
            ("kill_refused_prefix", l10n.get_kill_refused_prefix().into()),
            ("unsplit_title", l10n.get_unsplit_title().into()),
            ("unsplit_body", l10n.get_unsplit_body().into()),
            ("warning_label", l10n.get_warning_label().into()),
            ("confirm_end_prefix", l10n.get_confirm_end_prefix().into()),
            ("confirm_kill_prefix", l10n.get_confirm_kill_prefix().into()),
            (
                "confirm_question_suffix",
                l10n.get_confirm_question_suffix().into(),
            ),
            ("confirm_kill_body", l10n.get_confirm_kill_body().into()),
            ("confirm_end_body", l10n.get_confirm_end_body().into()),
            ("confirm_end_btn", l10n.get_confirm_end_btn().into()),
            ("confirm_kill_btn", l10n.get_confirm_kill_btn().into()),
            ("cancel", l10n.get_cancel().into()),
        ]
    }

    #[test]
    fn l10n_slint_defaults_match_english_population() {
        i_slint_backend_testing::init_no_event_loop();
        let ui = MainWindow::new().unwrap();
        let l10n = ui.global::<L10n>();
        assert!(!l10n.get_cjk(), "default L10n.cjk should be false");
        let defaults = l10n_snapshot(&l10n);
        populate_slint(&l10n, Language::En);
        assert!(!l10n.get_cjk(), "English L10n.cjk should be false");
        let populated = l10n_snapshot(&l10n);
        for ((name, def), (_, pop)) in defaults.iter().zip(populated.iter()) {
            assert_eq!(
                def, pop,
                "l10n.slint default for `{name}` drifted from populate_slint(Language::En)"
            );
        }
    }

    #[test]
    fn detail_and_about_helpers_translate_in_chinese() {
        set(Language::En);
        assert_eq!(app_detail("17 agents"), "17 agents");
        assert_eq!(app_detail("2 groups"), "2 groups");
        assert_eq!(app_detail("· guide35"), "· guide35");
        assert_eq!(
            process_about(Some("shell"), Some("Nov 29 18:40"), Some("adb")),
            "shell · started Nov 29 18:40 · adb"
        );

        set(Language::ZhCn);
        assert_eq!(app_detail("17 agents"), "17 个代理");
        assert_eq!(app_detail("2 groups"), "2 个分组");
        assert_eq!(app_detail("· guide35"), "· guide35");
        assert_eq!(
            process_about(None, Some("09:12"), Some("~/app")),
            "启动于 09:12 · ~/app"
        );
        assert_eq!(
            process_about(Some("shell"), Some("Nov 29 18:40"), Some("adb")),
            "shell · 启动于 11月29日 18:40 · adb"
        );
        assert_eq!(
            process_about(None, Some("Dec 31 2026 23:58"), Some("prog")),
            "启动于 2026年12月31日 23:58 · prog"
        );
        // Command-line args containing literal " · started " are never rewritten.
        assert_eq!(
            process_about(
                None,
                Some("09:12"),
                Some("echo 'foo · started Nov 29 18:40 · bar'")
            ),
            "启动于 09:12 · echo 'foo · started Nov 29 18:40 · bar'"
        );
        set(Language::En);
    }
}
