//! Self-update (#97): asks GitHub for the latest release, and installs it the way SebWatch was
//! installed. HTTPS goes through `curl`, which every desktop has, so SebWatch carries no TLS stack;
//! every package is checked against the release's SHA256SUMS before it replaces anything.

use std::ffi::OsString;
use std::fmt;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Duration;

use sha2::{Digest, Sha256};

use crate::i18n::{self, Language};

/// GitHub's API for the repository's releases.
pub const API: &str = "https://api.github.com/repos/S-Sebb/SebWatch";
/// For installs that can't update themselves.
pub const RELEASE_PAGE: &str = "https://github.com/S-Sebb/SebWatch/releases/latest";
/// How an rpm install gets root: `pkexec`, before the command it runs.
pub const PKEXEC: &[&str] = &["pkexec"];
const SUMS: &str = "SHA256SUMS";
/// Where the rpm puts the binary.
const RPM_BINARY: &str = "/usr/bin/sebwatch";
/// The binary inside the Windows portable zip archive.
const PORTABLE_EXE: &str = "sebwatch.exe";
/// Hard cap on the unpacked `sebwatch.exe` size (256 MiB) to stop zip bombs.
const MAX_EXE_BYTES: u64 = 256 * 1024 * 1024;
/// Stale staging folders older than this are removed at startup.
const STALE_STAGING_AGE: Duration = Duration::from_secs(60 * 60);

/// How SebWatch was installed, which decides how it updates.
#[derive(Clone, Debug, PartialEq)]
pub enum Install {
    /// The AppImage file, from the `APPIMAGE` variable its runtime sets. Programs an AppImage
    /// starts inherit it, so it counts only when this binary is inside the AppImage's mount.
    #[cfg_attr(windows, allow(dead_code))]
    AppImage(PathBuf),
    #[cfg_attr(windows, allow(dead_code))]
    Rpm,
    /// Installed by the Windows per-machine MSI (`HKLM\Software\SebWatch\InstallDir`).
    #[cfg_attr(not(windows), allow(dead_code))]
    Msi(PathBuf),
    /// Portable Windows `sebwatch.exe` outside the MSI folder and outside a Cargo build tree.
    #[cfg_attr(not(windows), allow(dead_code))]
    Portable(PathBuf),
    /// `scripts/install` or a build: updates come from the release page.
    Source,
}

impl Install {
    pub fn detect() -> Install {
        let exe = std::env::current_exe().unwrap_or_default();
        #[cfg(windows)]
        {
            let msi_dir = read_msi_install_dir();
            Install::of_windows(msi_dir.as_deref(), &exe)
        }
        #[cfg(not(windows))]
        {
            let appdir = std::env::var_os("APPDIR").map(PathBuf::from);
            Install::of(std::env::var_os("APPIMAGE"), appdir.as_deref(), &exe)
        }
    }

    #[cfg(any(not(windows), test))]
    fn of(appimage: Option<OsString>, appdir: Option<&Path>, exe: &Path) -> Install {
        match (appimage, appdir) {
            (Some(file), Some(dir)) if !file.is_empty() && exe.starts_with(dir) => {
                Install::AppImage(file.into())
            }
            _ if exe == Path::new(RPM_BINARY) => Install::Rpm,
            _ => Install::Source,
        }
    }

    #[cfg(any(windows, test))]
    fn of_windows(msi_dir: Option<&Path>, exe: &Path) -> Install {
        let (exe_unc, exe_parts) = normalize_windows_path(exe);
        if exe_parts.len() < 2 {
            return Install::Source;
        }
        let exe_parent = &exe_parts[..exe_parts.len() - 1];
        if let Some(dir) = msi_dir {
            let (msi_unc, msi_parts) = normalize_windows_path(dir);
            if !msi_parts.is_empty() && exe_unc == msi_unc && exe_parent == msi_parts.as_slice() {
                return Install::Msi(exe.to_path_buf());
            }
        }
        if is_cargo_build(exe_parent) {
            return Install::Source;
        }
        Install::Portable(exe.to_path_buf())
    }
}

/// Strips an ASCII case-insensitive `UNC\` prefix without ever slicing across a UTF-8 boundary.
#[cfg(any(windows, test))]
fn strip_unc_prefix(s: &str) -> Option<&str> {
    s.get(..4)?
        .eq_ignore_ascii_case(r"unc\")
        .then(|| s.get(4..))?
}

/// Normalizes a Windows path string for OS-neutral comparison: strips `\\?\` / `\\.\` verbatim
/// prefixes (preserving UNC vs drive paths), folds slashes and splits into lowercased segments.
#[cfg(any(windows, test))]
fn normalize_windows_path(path: &Path) -> (bool, Vec<String>) {
    let raw = path.to_string_lossy().replace('/', "\\");
    let (unc, body) = if let Some(rest) = raw
        .strip_prefix(r"\\?\")
        .or_else(|| raw.strip_prefix(r"\\.\"))
    {
        match strip_unc_prefix(rest) {
            Some(unc_rest) => (true, unc_rest),
            None => (false, rest),
        }
    } else if let Some(rest) = raw.strip_prefix(r"\\") {
        (true, rest)
    } else {
        (false, raw.as_str())
    };
    let parts = body
        .split('\\')
        .filter(|segment| !segment.is_empty() && *segment != ".")
        .map(str::to_lowercase)
        .collect();
    (unc, parts)
}

/// Whether `dirs` (the executable's parent directory chain, lowercased) is a local Cargo build
/// folder (`target\debug`, `target\release`, `target\<triple>\debug|release`, or their `deps` /
/// `examples` subfolders).
#[cfg(any(windows, test))]
fn is_cargo_build(dirs: &[String]) -> bool {
    let dirs = match dirs.last().map(String::as_str) {
        Some("deps" | "examples") => &dirs[..dirs.len() - 1],
        _ => dirs,
    };
    let n = dirs.len();
    let profile = |s: &str| matches!(s, "debug" | "release");
    (n >= 2 && dirs[n - 2] == "target" && profile(&dirs[n - 1]))
        || (n >= 3 && dirs[n - 3] == "target" && profile(&dirs[n - 1]))
}

/// Strips Windows' `\\?\` verbatim prefix (converting `\\?\UNC\...` to `\\...`) so tools like
/// `msiexec.exe` that reject verbatim paths can open the file.
#[cfg(any(windows, test))]
fn strip_verbatim(path: &Path) -> PathBuf {
    let Some(text) = path.to_str() else {
        return path.to_path_buf();
    };
    if let Some(rest) = text.strip_prefix(r"\\?\") {
        if let Some(unc_rest) = strip_unc_prefix(rest) {
            return PathBuf::from(format!(r"\\{unc_rest}"));
        }
        return PathBuf::from(rest);
    }
    path.to_path_buf()
}

/// Reads `HKLM\Software\SebWatch\InstallDir` written by the MSI (`packaging/windows/sebwatch.wxs`).
#[cfg(windows)]
fn read_msi_install_dir() -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};

    let key: Vec<u16> = r"Software\SebWatch".encode_utf16().chain([0]).collect();
    let value: Vec<u16> = "InstallDir".encode_utf16().chain([0]).collect();
    let mut bytes = 0u32;
    // SAFETY: key and value are NUL-terminated; pvData is NULL to query the required buffer size.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut bytes,
        )
    };
    if status != ERROR_SUCCESS || bytes < 2 {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    // SAFETY: `buf` holds at least `bytes` bytes; RegGetValueW writes a NUL-terminated UTF-16 string.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ,
            std::ptr::null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let len = ((bytes as usize) / 2).min(buf.len());
    buf.truncate(len);
    while buf.last() == Some(&0) {
        buf.pop();
    }
    (!buf.is_empty()).then(|| PathBuf::from(OsString::from_wide(&buf)))
}

/// Whether `latest` is a newer X.Y.Z than `running`; a version that doesn't parse never is.
pub fn newer(latest: &str, running: &str) -> bool {
    let parse = |v: &str| -> Option<(u64, u64, u64)> {
        let mut parts = v.trim().trim_start_matches('v').split('.');
        let version = (
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
            parts.next()?.parse().ok()?,
        );
        parts.next().is_none().then_some(version)
    };
    matches!((parse(latest), parse(running)), (Some(l), Some(r)) if l > r)
}

#[derive(Clone, Debug, PartialEq)]
pub struct Release {
    /// X.Y.Z, without the tag's `v`.
    pub version: String,
    /// The release's body: its patch notes, in Markdown.
    pub notes: String,
    assets: Vec<Asset>,
}

#[derive(Clone, Debug, PartialEq)]
struct Asset {
    name: String,
    url: String,
    size: u64,
}

impl Release {
    fn parse(json: &str) -> Result<Release, Error> {
        let value: serde_json::Value =
            serde_json::from_str(json).map_err(|e| Error::UnreadableAnswer(Some(e.to_string())))?;
        let tag = value["tag_name"].as_str().ok_or(Error::NoVersion)?;
        let assets = value["assets"]
            .as_array()
            .map(|assets| {
                assets
                    .iter()
                    .filter_map(|a| {
                        Some(Asset {
                            name: a["name"].as_str()?.into(),
                            url: a["browser_download_url"].as_str()?.into(),
                            size: a["size"].as_u64().unwrap_or(0),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Release {
            version: tag.trim_start_matches('v').into(),
            notes: value["body"]
                .as_str()
                .unwrap_or_default()
                .replace("\r\n", "\n"),
            assets,
        })
    }

    fn asset(&self, name: &str) -> Result<&Asset, Error> {
        self.assets
            .iter()
            .find(|a| a.name == name)
            .ok_or_else(|| Error::MissingAsset(name.into()))
    }

    /// The package for `install`, by the names `scripts/package` gives them.
    fn package(&self, install: &Install) -> Option<String> {
        let v = &self.version;
        match install {
            Install::AppImage(_) => Some(format!("SebWatch-{v}-x86_64.AppImage")),
            Install::Rpm => Some(format!("sebwatch-{v}-1.x86_64.rpm")),
            Install::Msi(_) => Some(format!("SebWatch-{v}-x86_64.msi")),
            Install::Portable(_) => Some(format!("SebWatch-{v}-x86_64.zip")),
            Install::Source => None,
        }
    }
}

/// The latest published release, from `api` (`API`, or a folder of files in tests).
pub fn latest(api: &str) -> Result<Release, Error> {
    Release::parse(&fetch(&format!("{api}/releases/latest"))?)
}

/// The release of `version`, for the running version's patch notes.
pub fn tagged(api: &str, version: &str) -> Result<Release, Error> {
    Release::parse(&fetch(&format!("{api}/releases/tags/v{version}"))?)
}

fn curl() -> Command {
    let mut command = Command::new(if cfg!(windows) { "curl.exe" } else { "curl" });
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    // Fails on HTTP errors, follows GitHub's redirects to its download servers, and gives up on a
    // connection that stalls rather than hanging the update.
    command
        .args(["--fail", "--silent", "--show-error", "--location"])
        .args([
            "--connect-timeout",
            "15",
            "--speed-limit",
            "1024",
            "--speed-time",
            "30",
        ])
        .args([
            "--user-agent",
            "SebWatch",
            "--header",
            "Accept: application/vnd.github+json",
        ])
        .stdin(Stdio::null());
    command
}

/// The last line curl wrote to stderr, as the reason.
fn curl_reason(stderr: &[u8]) -> String {
    let err = String::from_utf8_lossy(stderr);
    let line = err
        .lines()
        .last()
        .unwrap_or("")
        .trim_start_matches("curl: ");
    line.trim().to_string()
}

fn fetch(url: &str) -> Result<String, Error> {
    let output = curl()
        .args(["--max-time", "30", url])
        .output()
        .map_err(|e| Error::CurlStart(e.to_string()))?;
    if !output.status.success() {
        return Err(Error::ReachGitHub(curl_reason(&output.stderr)));
    }
    String::from_utf8(output.stdout).map_err(|_| Error::UnreadableAnswer(None))
}

/// Reads `pipe` to its end on a thread of its own, so a full pipe never stalls the child.
fn drain(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut out);
        }
        out
    })
}

/// Downloads `asset` into `file`, which this process created, hashing it on the way, and tells
/// `progress` the share done about every 200 ms. Gives the download's SHA-256.
fn download(
    asset: &Asset,
    file: &mut std::fs::File,
    progress: &dyn Fn(f32),
) -> Result<String, Error> {
    use std::io::Write;
    let mut child = curl()
        .arg(&asset.url)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::CurlStart(e.to_string()))?;
    let stderr = drain(child.stderr.take());
    let mut stdout = child.stdout.take().expect("piped");
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut done = 0u64;
    let mut told = std::time::Instant::now();
    let written: std::io::Result<()> = loop {
        let n = match stdout.read(&mut buffer) {
            Ok(0) => break Ok(()),
            Ok(n) => n,
            Err(e) => break Err(e),
        };
        if let Err(e) = file.write_all(&buffer[..n]) {
            break Err(e);
        }
        hasher.update(&buffer[..n]);
        done += n as u64;
        if asset.size > 0 && told.elapsed() >= Duration::from_millis(200) {
            progress((done as f32 / asset.size as f32).min(1.0));
            told = std::time::Instant::now();
        }
    };
    if written.is_err() {
        let _ = child.kill();
    }
    drop(stdout);
    let status = child.wait().map_err(|e| Error::Raw(e.to_string()))?;
    let stderr = stderr.join().unwrap_or_default();
    written.map_err(|e| Error::DownloadFailed(e.to_string()))?;
    if !status.success() {
        return Err(Error::DownloadFailed(curl_reason(&stderr)));
    }
    Ok(hex(&hasher.finalize()))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The SHA-256 the sums file (`sha256sum`'s format) gives for `name`.
fn listed(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|line| {
        let (hash, file) = line.split_once(char::is_whitespace)?;
        (file.trim_start().trim_start_matches('*') == name).then(|| hash.to_lowercase())
    })
}

/// Whether `sha256` is the one the sums list for `name`.
fn verify(sha256: &str, sums: &str, name: &str) -> Result<(), Error> {
    let expected = listed(sums, name).ok_or_else(|| Error::MissingChecksum(name.into()))?;
    match sha256 == expected {
        true => Ok(()),
        false => Err(Error::ChecksumMismatch),
    }
}

/// A name no other attempt uses: this process, the time, and a count.
fn unique(stem: &str) -> String {
    static COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let count = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("{stem}-{}-{nanos}-{count}", std::process::id())
}

/// A file only this process made: fails if `path` exists, so nobody else's file or link is used.
fn create_new(path: &Path) -> Result<std::fs::File, Error> {
    crate::platform::files::private_file(std::fs::OpenOptions::new().write(true).create_new(true))
        .open(path)
        .map_err(|e| Error::CreatePath {
            path: path.to_path_buf(),
            error: e.to_string(),
        })
}

/// A folder only this user can enter, made new: fails if `path` exists, so a folder another user
/// made first is never used to hold what root installs.
fn create_private(path: &Path) -> Result<(), Error> {
    crate::platform::files::private_dir(&mut std::fs::DirBuilder::new())
        .create(path)
        .map_err(|e| Error::CreatePath {
            path: path.to_path_buf(),
            error: e.to_string(),
        })
}

/// Where staged downloads wait, without creating it: on Linux the user's runtime folder or cache
/// (never `/tmp`); on Windows `%LOCALAPPDATA%\sebwatch`.
fn staging_dir() -> Option<PathBuf> {
    #[cfg(not(windows))]
    {
        // An empty variable counts as unset, as the XDG spec says.
        std::env::var_os("XDG_RUNTIME_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(crate::platform::files::cache_dir)
    }
    #[cfg(windows)]
    {
        crate::platform::files::cache_dir()
            .filter(|p| !p.as_os_str().is_empty())
            .map(|dir| dir.join("sebwatch"))
    }
}

/// Where staged downloads wait, made if missing (a fresh user cache has no folder yet).
fn staging_root() -> Result<PathBuf, Error> {
    let root = staging_dir().ok_or(Error::NoStagingDir)?;
    std::fs::create_dir_all(&root).map_err(|e| Error::CreatePath {
        path: root.clone(),
        error: e.to_string(),
    })?;
    Ok(root)
}

/// Structured update / release-check error so the Version section and Patch Notes dialog re-render
/// cleanly in the active language without restarting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    CurlStart(String),
    ReachGitHub(String),
    UnreadableAnswer(Option<String>),
    NoVersion,
    MissingAsset(String),
    DownloadFailed(String),
    MissingChecksum(String),
    ChecksumMismatch,
    CreatePath {
        path: PathBuf,
        error: String,
    },
    NoStagingDir,
    BuiltFromSource,
    ReplacePath {
        path: PathBuf,
        error: String,
    },
    OpenPath {
        path: PathBuf,
        error: String,
    },
    ArchiveUnreadable(String),
    ArchiveDuplicateEntries,
    ArchiveDuplicateExe,
    ArchiveInvalidExe,
    ArchiveUnexpectedExe(String),
    ArchiveMissingExe,
    ArchiveExeTooLarge,
    UnpackExe(String),
    FinishWritingExe(String),
    RemovePath {
        path: PathBuf,
        error: String,
    },
    MoveAside {
        path: PathBuf,
        error: String,
    },
    RestoreFailed {
        path: PathBuf,
        replace: String,
        rollback: String,
        old: PathBuf,
    },
    RunCommand {
        program: String,
        error: String,
    },
    PasswordRejected,
    DnfFailed(String),
    Raw(String),
}

impl Error {
    pub fn message(&self) -> String {
        match (self, i18n::current()) {
            (Error::CurlStart(e), Language::En) => format!("Can't run curl: {e}."),
            (Error::CurlStart(e), Language::ZhCn) => format!("无法运行 curl：{e}。"),
            (Error::ReachGitHub(reason), Language::En) => format!("Can't reach GitHub ({reason})."),
            (Error::ReachGitHub(reason), Language::ZhCn) => {
                format!("无法连接 GitHub（{reason}）。")
            }
            (Error::UnreadableAnswer(None), Language::En) => {
                "GitHub's answer is unreadable.".into()
            }
            (Error::UnreadableAnswer(None), Language::ZhCn) => {
                "无法解析 GitHub 返回的数据。".into()
            }
            (Error::UnreadableAnswer(Some(e)), Language::En) => {
                format!("GitHub's answer is unreadable: {e}")
            }
            (Error::UnreadableAnswer(Some(e)), Language::ZhCn) => {
                format!("无法解析 GitHub 返回的数据：{e}")
            }
            (Error::NoVersion, Language::En) => "GitHub's answer names no version".into(),
            (Error::NoVersion, Language::ZhCn) => "GitHub 返回的数据中未包含版本号".into(),
            (Error::MissingAsset(name), Language::En) => format!("The release has no {name}."),
            (Error::MissingAsset(name), Language::ZhCn) => format!("此版本中不包含 {name}。"),
            (Error::DownloadFailed(reason), Language::En) => {
                format!("The download failed ({reason}).")
            }
            (Error::DownloadFailed(reason), Language::ZhCn) => format!("下载失败（{reason}）。"),
            (Error::MissingChecksum(name), Language::En) => {
                format!("The release's checksums don't list {name}.")
            }
            (Error::MissingChecksum(name), Language::ZhCn) => {
                format!("此版本的校验和列表中不包含 {name}。")
            }
            (Error::ChecksumMismatch, Language::En) => {
                "The download didn't match its checksum, so nothing was changed.".into()
            }
            (Error::ChecksumMismatch, Language::ZhCn) => {
                "下载文件的校验和不匹配，未作任何更改。".into()
            }
            (Error::CreatePath { path, error }, Language::En) => {
                format!("Can't create {}: {error}.", path.display())
            }
            (Error::CreatePath { path, error }, Language::ZhCn) => {
                format!("无法创建 {}：{error}。", path.display())
            }
            (Error::NoStagingDir, Language::En) => {
                "No runtime or cache folder to download into.".into()
            }
            (Error::NoStagingDir, Language::ZhCn) => "找不到用于下载的运行时或缓存目录。".into(),
            (Error::BuiltFromSource, Language::En) => "This copy was built from source.".into(),
            (Error::BuiltFromSource, Language::ZhCn) => {
                "当前版本由源代码构建，不支持自动更新。".into()
            }
            (Error::ReplacePath { path, error }, Language::En) => {
                format!("Can't replace {}: {error}.", path.display())
            }
            (Error::ReplacePath { path, error }, Language::ZhCn) => {
                format!("无法替换 {}：{error}。", path.display())
            }
            (Error::OpenPath { path, error }, Language::En) => {
                format!("Can't open {}: {error}.", path.display())
            }
            (Error::OpenPath { path, error }, Language::ZhCn) => {
                format!("无法打开 {}：{error}。", path.display())
            }
            (Error::ArchiveUnreadable(e), Language::En) => {
                format!("The update archive is unreadable: {e}.")
            }
            (Error::ArchiveUnreadable(e), Language::ZhCn) => format!("无法读取更新压缩包：{e}。"),
            (Error::ArchiveDuplicateEntries, Language::En) => {
                "The update archive has duplicate entries.".into()
            }
            (Error::ArchiveDuplicateEntries, Language::ZhCn) => "更新压缩包包含重复条目。".into(),
            (Error::ArchiveDuplicateExe, Language::En) => {
                format!("The update archive has duplicate {PORTABLE_EXE} entries.")
            }
            (Error::ArchiveDuplicateExe, Language::ZhCn) => {
                format!("更新压缩包包含重复的 {PORTABLE_EXE} 条目。")
            }
            (Error::ArchiveInvalidExe, Language::En) => {
                format!("The update archive has an invalid {PORTABLE_EXE}.")
            }
            (Error::ArchiveInvalidExe, Language::ZhCn) => {
                format!("更新压缩包中的 {PORTABLE_EXE} 无效。")
            }
            (Error::ArchiveUnexpectedExe(name), Language::En) => {
                format!("The update archive has an unexpected executable: {name}.")
            }
            (Error::ArchiveUnexpectedExe(name), Language::ZhCn) => {
                format!("更新压缩包包含意外的可执行文件：{name}。")
            }
            (Error::ArchiveMissingExe, Language::En) => {
                format!("The update archive has no {PORTABLE_EXE}.")
            }
            (Error::ArchiveMissingExe, Language::ZhCn) => {
                format!("更新压缩包中缺少 {PORTABLE_EXE}。")
            }
            (Error::ArchiveExeTooLarge, Language::En) => {
                format!("{PORTABLE_EXE} in the update archive is too large.")
            }
            (Error::ArchiveExeTooLarge, Language::ZhCn) => {
                format!("更新压缩包中的 {PORTABLE_EXE} 体积过大。")
            }
            (Error::UnpackExe(e), Language::En) => format!("Can't unpack {PORTABLE_EXE}: {e}."),
            (Error::UnpackExe(e), Language::ZhCn) => format!("无法解压 {PORTABLE_EXE}：{e}。"),
            (Error::FinishWritingExe(e), Language::En) => {
                format!("Can't finish writing {PORTABLE_EXE}: {e}.")
            }
            (Error::FinishWritingExe(e), Language::ZhCn) => {
                format!("无法完成写入 {PORTABLE_EXE}：{e}。")
            }
            (Error::RemovePath { path, error }, Language::En) => {
                format!("Can't remove {}: {error}.", path.display())
            }
            (Error::RemovePath { path, error }, Language::ZhCn) => {
                format!("无法删除 {}：{error}。", path.display())
            }
            (Error::MoveAside { path, error }, Language::En) => {
                format!("Can't move {} aside: {error}.", path.display())
            }
            (Error::MoveAside { path, error }, Language::ZhCn) => {
                format!("无法移开 {}：{error}。", path.display())
            }
            (
                Error::RestoreFailed {
                    path,
                    replace,
                    rollback,
                    old,
                },
                Language::En,
            ) => format!(
                "Can't replace {} ({replace}) and couldn't restore it ({rollback}); \
                 the previous copy is at {}.",
                path.display(),
                old.display()
            ),
            (
                Error::RestoreFailed {
                    path,
                    replace,
                    rollback,
                    old,
                },
                Language::ZhCn,
            ) => format!(
                "无法替换 {}（{replace}），且未能恢复原文件（{rollback}）；旧版本位于 {}。",
                path.display(),
                old.display()
            ),
            (Error::RunCommand { program, error }, Language::En) => {
                format!("Can't run {program}: {error}.")
            }
            (Error::RunCommand { program, error }, Language::ZhCn) => {
                format!("无法运行 {program}：{error}。")
            }
            (Error::PasswordRejected, Language::En) => {
                "The password wasn't accepted, so nothing was changed.".into()
            }
            (Error::PasswordRejected, Language::ZhCn) => "密码未通过验证，未作任何更改。".into(),
            (Error::DnfFailed(line), Language::En) => format!("dnf couldn't install it: {line}."),
            (Error::DnfFailed(line), Language::ZhCn) => format!("dnf 无法安装更新：{line}。"),
            (Error::Raw(raw), _) => raw.clone(),
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message())
    }
}

/// Where an update is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Step {
    /// The share downloaded.
    Downloading(f32),
    /// pkexec asks for the password.
    Password,
    Installing,
}

#[derive(Debug, PartialEq)]
pub enum Failure {
    /// The password prompt was dismissed: nothing to report.
    Cancelled,
    Failed(Error),
}

impl From<Error> for Failure {
    fn from(why: Error) -> Failure {
        Failure::Failed(why)
    }
}

/// A verified Windows MSI waiting to run once SebWatch exits.
#[derive(Clone, Debug, PartialEq)]
pub struct StagedMsi {
    /// Staging folder holding `package`, removed after `msiexec` ends or on discard. On Windows it
    /// sits under `%LOCALAPPDATA%\sebwatch`, inheriting the user + `SYSTEM` + `Administrators`
    /// ACLs so the elevated Windows Installer service can read the `.msi`.
    pub folder: PathBuf,
    pub package: PathBuf,
    /// The installed `sebwatch.exe` to relaunch once `msiexec` finishes.
    pub program: PathBuf,
}

/// What happens once SebWatch hides its window and releases its single-instance lock.
#[derive(Clone, Debug, PartialEq)]
pub enum After {
    /// The new binary is already on disk: start it.
    Restart(PathBuf),
    /// A verified Windows MSI is staged on disk: exit so it doesn't hit "Files in Use", run
    /// `msiexec`, clean up the staged folder, and relaunch SebWatch once it finishes.
    Msi(StagedMsi),
}

impl After {
    /// Cleans up staged files when the window was closed mid-download and the handoff won't run.
    pub fn discard(self) {
        if let After::Msi(staged) = self {
            let _ = std::fs::remove_dir_all(&staged.folder);
        }
    }
}

/// The sibling backup name `<exe>.sebwatch-old` used when swapping a running Windows portable exe
/// (scoped so startup cleanup never touches an unrelated user `.old` file).
fn old_path(exe: &Path) -> PathBuf {
    let mut name = exe.as_os_str().to_os_string();
    name.push(".sebwatch-old");
    PathBuf::from(name)
}

/// Downloads `release`'s package for `install`, checks it against the release's checksums and
/// installs (or, for a Windows MSI, stages) it: an AppImage replaces the running one with one
/// rename, an rpm goes through `pkexec dnf install` (`pkexec` the command that gets root, a stub
/// in tests), a portable Windows zip extracts `sebwatch.exe` and swaps it via `.sebwatch-old`,
/// and a Windows MSI stages the verified `.msi` for launch on exit. Nothing changes unless the
/// checksum matches.
pub fn install(
    release: &Release,
    install: &Install,
    pkexec: &[&str],
    progress: &dyn Fn(Step),
) -> Result<After, Failure> {
    let name = release.package(install).ok_or(Error::BuiltFromSource)?;
    let asset = release.asset(&name)?;
    let sums = fetch(&release.asset(SUMS)?.url)?;
    let downloading = |done| progress(Step::Downloading(done));
    match install {
        Install::AppImage(running) => {
            // Beside the running one, so the rename that swaps them stays on one file system.
            let folder = running.parent().unwrap_or(Path::new("."));
            let part = folder.join(format!(".{}.part", unique(&name)));
            let mut file = create_new(&part)?;
            let swapped = download(asset, &mut file, &downloading)
                .and_then(|sha256| verify(&sha256, &sums, &name))
                .and_then(|()| {
                    crate::platform::files::make_executable(&file)
                        .and_then(|()| std::fs::rename(&part, running))
                        .map_err(|e| Error::ReplacePath {
                            path: running.clone(),
                            error: e.to_string(),
                        })
                });
            if swapped.is_err() {
                let _ = std::fs::remove_file(&part);
            }
            swapped?;
            Ok(After::Restart(running.clone()))
        }
        Install::Portable(running) => install_portable(running, asset, &name, &sums, progress),
        Install::Msi(running) => stage_msi(running, asset, &name, &sums, progress),
        // A source build has no package, so it never gets here.
        Install::Rpm | Install::Source => {
            let folder = staging_root()?.join(unique("sebwatch-update"));
            create_private(&folder)?;
            let path = folder.join(&name);
            let installed = create_new(&path)
                .and_then(|mut file| download(asset, &mut file, &downloading))
                .and_then(|sha256| verify(&sha256, &sums, &name))
                .map_err(Failure::Failed)
                .and_then(|()| dnf(&path, pkexec, progress));
            let _ = std::fs::remove_dir_all(&folder);
            installed?;
            Ok(After::Restart(RPM_BINARY.into()))
        }
    }
}

/// Downloads and verifies the portable zip, extracts `sebwatch.exe` into `running`'s folder, and
/// swaps it into place via `<running>.sebwatch-old`.
fn install_portable(
    running: &Path,
    asset: &Asset,
    name: &str,
    sums: &str,
    progress: &dyn Fn(Step),
) -> Result<After, Failure> {
    let downloading = |done| progress(Step::Downloading(done));
    let folder = staging_root()?.join(unique("sebwatch-update"));
    create_private(&folder)?;
    let zip_path = folder.join(name);
    let target_dir = running.parent().unwrap_or(Path::new("."));
    let part = target_dir.join(format!(".{}.part", unique(PORTABLE_EXE)));
    let swapped = create_new(&zip_path)
        .and_then(|mut file| download(asset, &mut file, &downloading))
        .and_then(|sha256| verify(&sha256, sums, name))
        .and_then(|()| {
            progress(Step::Installing);
            extract_portable_exe(&zip_path, &part)
        })
        .and_then(|()| swap_portable(running, &part));
    let _ = std::fs::remove_dir_all(&folder);
    if swapped.is_err() {
        let _ = std::fs::remove_file(&part);
    }
    swapped?;
    Ok(After::Restart(running.to_path_buf()))
}

/// Extracts top-level `sebwatch.exe` from the verified zip into a new file at `dest`. Rejects any
/// archive missing that exact entry, containing duplicate or unexpected `.exe` entries, or
/// exceeding [`MAX_EXE_BYTES`].
fn extract_portable_exe(zip_path: &Path, dest: &Path) -> Result<(), Error> {
    extract_portable_exe_limited(zip_path, dest, MAX_EXE_BYTES)
}

fn extract_portable_exe_limited(zip_path: &Path, dest: &Path, max_bytes: u64) -> Result<(), Error> {
    let file = std::fs::File::open(zip_path).map_err(|e| Error::OpenPath {
        path: zip_path.to_path_buf(),
        error: e.to_string(),
    })?;
    let mut archive =
        zip::ZipArchive::new(file).map_err(|e| Error::ArchiveUnreadable(e.to_string()))?;
    if archive.has_duplicate_names() {
        return Err(Error::ArchiveDuplicateEntries);
    }
    let mut found = None;
    for i in 0..archive.len() {
        let entry = archive
            .by_index(i)
            .map_err(|e| Error::ArchiveUnreadable(e.to_string()))?;
        let name = entry
            .name()
            .map_err(|e| Error::ArchiveUnreadable(e.to_string()))?;
        if name.eq_ignore_ascii_case(PORTABLE_EXE) {
            if found.is_some() {
                return Err(Error::ArchiveDuplicateExe);
            }
            if name != PORTABLE_EXE
                || !entry.is_file()
                || entry.enclosed_name().as_deref() != Some(Path::new(PORTABLE_EXE))
            {
                return Err(Error::ArchiveInvalidExe);
            }
            found = Some(i);
        } else if name.to_ascii_lowercase().ends_with(".exe") {
            return Err(Error::ArchiveUnexpectedExe(name.into()));
        }
    }
    let Some(index) = found else {
        return Err(Error::ArchiveMissingExe);
    };
    let entry = archive
        .by_index(index)
        .map_err(|e| Error::ArchiveUnreadable(e.to_string()))?;
    if entry.size() > max_bytes {
        return Err(Error::ArchiveExeTooLarge);
    }
    let written = (|| -> Result<(), Error> {
        let mut out = create_new(dest)?;
        let copied = std::io::copy(&mut entry.take(max_bytes.saturating_add(1)), &mut out)
            .map_err(|e| Error::UnpackExe(e.to_string()))?;
        if copied > max_bytes {
            return Err(Error::ArchiveExeTooLarge);
        }
        crate::platform::files::make_executable(&out)
            .map_err(|e| Error::UnpackExe(e.to_string()))?;
        out.sync_all()
            .map_err(|e| Error::FinishWritingExe(e.to_string()))?;
        Ok(())
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(dest);
    }
    written
}

/// Replaces `running` with `staged` on the same filesystem: moves `running` to
/// `<running>.sebwatch-old` first (Windows allows renaming a running exe, not overwriting it),
/// then moves `staged` into place, rolling back if the second rename fails.
fn swap_portable(running: &Path, staged: &Path) -> Result<(), Error> {
    let old = old_path(running);
    if let Err(e) = std::fs::remove_file(&old)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(Error::RemovePath {
            path: old,
            error: e.to_string(),
        });
    }
    std::fs::rename(running, &old).map_err(|e| Error::MoveAside {
        path: running.to_path_buf(),
        error: e.to_string(),
    })?;
    if let Err(replace_err) = std::fs::rename(staged, running) {
        return match std::fs::rename(&old, running) {
            Ok(()) => Err(Error::ReplacePath {
                path: running.to_path_buf(),
                error: replace_err.to_string(),
            }),
            Err(rollback_err) => Err(Error::RestoreFailed {
                path: running.to_path_buf(),
                replace: replace_err.to_string(),
                rollback: rollback_err.to_string(),
                old,
            }),
        };
    }
    Ok(())
}

/// Downloads and verifies the Windows MSI into a private staging folder, leaving installation for
/// exit so `msiexec` never sees `sebwatch.exe` in use.
fn stage_msi(
    running: &Path,
    asset: &Asset,
    name: &str,
    sums: &str,
    progress: &dyn Fn(Step),
) -> Result<After, Failure> {
    let root = staging_root()?;
    stage_msi_in(running, asset, name, sums, progress, &root)
}

fn stage_msi_in(
    running: &Path,
    asset: &Asset,
    name: &str,
    sums: &str,
    progress: &dyn Fn(Step),
    root: &Path,
) -> Result<After, Failure> {
    let downloading = |done| progress(Step::Downloading(done));
    let folder = root.join(unique("sebwatch-update"));
    create_private(&folder)?;
    let package = folder.join(name);
    let verified = create_new(&package)
        .and_then(|mut file| download(asset, &mut file, &downloading))
        .and_then(|sha256| verify(&sha256, sums, name));
    if let Err(why) = verified {
        let _ = std::fs::remove_dir_all(&folder);
        return Err(Failure::Failed(why));
    }
    Ok(After::Msi(StagedMsi {
        folder,
        package,
        program: running.to_path_buf(),
    }))
}

/// `pkexec dnf install -y <file>`: dnf checks the package's dependencies, pkexec asks for the
/// password in the desktop's own prompt.
fn dnf(file: &Path, pkexec: &[&str], progress: &dyn Fn(Step)) -> Result<(), Failure> {
    progress(Step::Password);
    let mut child = Command::new(pkexec[0])
        .args(&pkexec[1..])
        .args(["dnf", "install", "-y"])
        .arg(file)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::RunCommand {
            program: pkexec[0].into(),
            error: e.to_string(),
        })?;
    let stderr = drain(child.stderr.take());
    // dnf's first line comes once the password is in.
    let mut stdout = child.stdout.take().expect("piped");
    let mut first = [0u8; 1];
    if stdout.read(&mut first).unwrap_or(0) > 0 {
        progress(Step::Installing);
    }
    let _ = std::io::copy(&mut stdout, &mut std::io::sink());
    let status = child.wait().map_err(|e| Error::Raw(e.to_string()))?;
    let stderr = stderr.join().unwrap_or_default();
    let err = String::from_utf8_lossy(&stderr);
    match status.code() {
        Some(0) => Ok(()),
        // pkexec: 126 when the prompt was dismissed.
        Some(126) => Err(Failure::Cancelled),
        // pkexec's 127, not dnf's own: not authorised, or no prompt to ask with.
        Some(127) if err.contains("Not authorized") => {
            Err(Failure::Failed(Error::PasswordRejected))
        }
        _ => {
            let line = err
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("dnf failed");
            Err(Failure::Failed(Error::DnfFailed(
                line.trim().trim_end_matches('.').into(),
            )))
        }
    }
}

/// Constant PowerShell handoff for Windows MSI updates: waits up to 30 s for SebWatch to exit,
/// aborts without running `msiexec` or relaunching if the old PID is still alive, otherwise runs
/// `msiexec.exe /i "<msi>" /qb /norestart`, deletes the staged folder in `finally`, and always
/// relaunches SebWatch (even if UAC/MSI was cancelled or failed) so the user isn't left stranded.
/// All paths come from environment variables (never interpolated into script text) and `[char]34`
/// avoids double quotes in the command-line argument.
#[cfg(any(windows, test))]
const MSI_HANDOFF_SCRIPT: &str = concat!(
    "$p=[int]$env:SEBWATCH_UPDATE_PID;",
    "$m=$env:SEBWATCH_UPDATE_MSI;",
    "$s=$env:SEBWATCH_UPDATE_STAGE;",
    "$e=$env:SEBWATCH_UPDATE_EXE;",
    "Remove-Item Env:SEBWATCH_UPDATE_PID,Env:SEBWATCH_UPDATE_MSI,Env:SEBWATCH_UPDATE_STAGE,Env:SEBWATCH_UPDATE_EXE -ErrorAction SilentlyContinue;",
    "$still=$false;",
    "if($p -gt 0){",
    "try{Wait-Process -Id $p -Timeout 30 -ErrorAction SilentlyContinue}catch{};",
    "if(Get-Process -Id $p -ErrorAction SilentlyContinue){$still=$true}",
    "};",
    "try{",
    "if(-not $still){",
    "$x=if($env:SystemRoot){Join-Path $env:SystemRoot 'System32\\msiexec.exe'}else{'msiexec.exe'};",
    "Start-Process -FilePath $x -ArgumentList ('/i {0}{1}{0} /qb /norestart' -f [char]34,$m) -Wait",
    "}",
    "}catch{}finally{",
    "if($s){Remove-Item -LiteralPath $s -Recurse -Force -ErrorAction SilentlyContinue}",
    "};",
    "if(-not $still -and $e){",
    "$d=Split-Path -Parent $e;",
    "if($d){Start-Process -FilePath $e -WorkingDirectory $d}else{Start-Process -FilePath $e}",
    "}",
);

#[cfg(any(windows, test))]
#[derive(Debug, PartialEq)]
struct MsiHandoff {
    program: PathBuf,
    args: Vec<OsString>,
    env: Vec<(&'static str, OsString)>,
}

/// Builds the detached PowerShell command that runs the staged MSI after this process exits.
#[cfg(any(windows, test))]
fn msi_handoff_spec(
    staged: &StagedMsi,
    pid: u32,
    system_root: Option<&std::ffi::OsStr>,
) -> Result<MsiHandoff, String> {
    let package = strip_verbatim(&staged.package);
    let folder = strip_verbatim(&staged.folder);
    let program = strip_verbatim(&staged.program);
    if package.to_string_lossy().contains('"') {
        return Err(format!(
            "Refusing MSI path with quote: {}.",
            package.display()
        ));
    }
    let powershell = match system_root.filter(|root| !root.is_empty()) {
        Some(root) => {
            let mut base = PathBuf::from(root);
            // Keep Windows separators explicit so tests on Linux check the exact path too.
            let mut path = base.into_os_string();
            let text = path.to_string_lossy();
            if !text.ends_with('\\') && !text.ends_with('/') {
                path.push(r"\");
            }
            path.push(r"System32\WindowsPowerShell\v1.0\powershell.exe");
            base = PathBuf::from(path);
            base
        }
        None => PathBuf::from("powershell.exe"),
    };
    Ok(MsiHandoff {
        program: powershell,
        args: vec![
            OsString::from("-NoProfile"),
            OsString::from("-NonInteractive"),
            OsString::from("-WindowStyle"),
            OsString::from("Hidden"),
            OsString::from("-Command"),
            OsString::from(MSI_HANDOFF_SCRIPT),
        ],
        env: vec![
            ("SEBWATCH_UPDATE_PID", OsString::from(pid.to_string())),
            ("SEBWATCH_UPDATE_MSI", package.into_os_string()),
            ("SEBWATCH_UPDATE_STAGE", folder.into_os_string()),
            ("SEBWATCH_UPDATE_EXE", program.into_os_string()),
        ],
    })
}

/// Spawns the hidden detached MSI upgrade handoff on Windows.
#[cfg(windows)]
fn launch_msi_handoff(staged: &StagedMsi) {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let system_root = std::env::var_os("SystemRoot");
    let spec = match msi_handoff_spec(staged, std::process::id(), system_root.as_deref()) {
        Ok(spec) => spec,
        Err(error) => {
            eprintln!("sebwatch: can't start MSI update: {error}");
            let _ = std::fs::remove_dir_all(&staged.folder);
            return;
        }
    };
    // Let the detached handoff and the msiexec / UAC prompt it launches take the foreground.
    // SAFETY: plain Win32 call with the documented ASFW_ANY constant.
    unsafe { AllowSetForegroundWindow(ASFW_ANY) };
    let mut command = Command::new(&spec.program);
    command
        .args(&spec.args)
        .current_dir(std::env::temp_dir())
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for (key, value) in &spec.env {
        command.env(key, value);
    }
    if let Err(error) = command.spawn() {
        eprintln!(
            "sebwatch: downloaded update, but can't start {}: {error}",
            spec.program.display()
        );
        let _ = std::fs::remove_dir_all(&staged.folder);
    }
}

/// Completes the post-exit step of an update after the window is hidden and the single-instance
/// lock is released.
pub fn finish(after: After) {
    match after {
        After::Restart(program) => restart(&program),
        After::Msi(staged) => {
            #[cfg(windows)]
            launch_msi_handoff(&staged);
            #[cfg(not(windows))]
            let _ = std::fs::remove_dir_all(&staged.folder);
        }
    }
}

/// Starts `program` on its own, for the restart after an update. The AppImage runtime's variables
/// point into the old AppImage's mount, which goes when this process ends.
pub fn restart(program: &Path) {
    #[cfg(windows)]
    let program_buf = strip_verbatim(program);
    #[cfg(windows)]
    let program = program_buf.as_path();
    let started = Command::new(program)
        .env_remove("APPIMAGE")
        .env_remove("APPDIR")
        .env_remove("ARGV0")
        .env_remove("OWD")
        .stdin(Stdio::null())
        .spawn();
    if let Err(error) = started {
        eprintln!(
            "sebwatch: updated, but can't start {}: {error}",
            program.display()
        );
    }
}

/// Best-effort startup cleanup: deletes stale `sebwatch-update-*` staging folders older than an
/// hour, and on Windows portable installs removes `<current_exe>.sebwatch-old` left behind by a
/// portable self-update.
pub fn clean_old() {
    if let Some(root) = staging_dir() {
        clean_stale_staging(&root, STALE_STAGING_AGE);
    }
    #[cfg(windows)]
    if let Install::Portable(exe) = Install::detect() {
        let old = old_path(&exe);
        if let Err(err) = std::fs::remove_file(&old)
            && err.kind() == std::io::ErrorKind::PermissionDenied
        {
            // Right after a portable restart, the previous sebwatch.exe may still be releasing its
            // image mapping for a few milliseconds; retry briefly off the startup path.
            std::thread::spawn(move || {
                for _ in 0..20 {
                    std::thread::sleep(Duration::from_millis(100));
                    match std::fs::remove_file(&old) {
                        Ok(()) => break,
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                        Err(_) => {}
                    }
                }
            });
        }
    }
}

/// Removes `sebwatch-update-*` staging folders in `root` whose mtime is at least `max_age` old.
fn clean_stale_staging(root: &Path, max_age: Duration) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if !name.starts_with("sebwatch-update-") {
            continue;
        }
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|m| m.elapsed().ok())
            .is_some_and(|age| age >= max_age);
        if stale {
            let _ = std::fs::remove_dir_all(entry.path());
        }
    }
}

#[cfg(test)]
fn clean_old_at(exe: &Path, staging: Option<&Path>, max_age: Duration) {
    let _ = std::fs::remove_file(old_path(exe));
    if let Some(root) = staging {
        clean_stale_staging(root, max_age);
    }
}

/// A block of patch notes: a section's heading, or one item or paragraph in Markdown.
#[derive(Debug, PartialEq)]
pub enum Note {
    Heading(String),
    Item(String),
    Paragraph(String),
}

/// The patch notes as headings, items and paragraphs, a wrapped item's lines joined.
pub fn notes(markdown: &str) -> Vec<Note> {
    let mut out = Vec::new();
    // Whether the last block takes the next line: an item or paragraph not ended by a blank line.
    let mut open = false;
    for line in markdown.lines() {
        let text = line.trim();
        if text.is_empty() {
            open = false;
        } else if text.starts_with('#') {
            out.push(Note::Heading(text.trim_start_matches('#').trim().into()));
            open = false;
        } else if let Some(item) = text.strip_prefix("- ").or_else(|| text.strip_prefix("* ")) {
            out.push(Note::Item(item.trim().into()));
            open = true;
        } else if let (true, Some(Note::Item(last) | Note::Paragraph(last))) =
            (open, out.last_mut())
        {
            last.push(' ');
            last.push_str(text);
        } else {
            out.push(Note::Paragraph(text.into()));
            open = true;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_compares_numbers_not_text() {
        assert!(newer("0.3.0", "0.2.1"));
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(newer("1.0.0", "0.99.99"));
        assert!(!newer("0.2.1", "0.2.1"));
        assert!(!newer("0.2.0", "0.2.1"));
        assert!(!newer("0.3", "0.2.1"));
        assert!(!newer("0.3.0-rc1", "0.2.1"));
        assert!(!newer("", "0.2.1"));
    }

    #[test]
    fn install_kind_from_appimage_variable_and_binary_path() {
        let file = || Some("/home/me/Apps/SebWatch.AppImage".into());
        let mount = Some(Path::new("/tmp/.mount_x"));
        let usr = Path::new("/usr/bin/sebwatch");
        assert_eq!(
            Install::of(file(), mount, Path::new("/tmp/.mount_x/usr/bin/sebwatch")),
            Install::AppImage("/home/me/Apps/SebWatch.AppImage".into())
        );
        // Started by an AppImage, such as a terminal: the variables are inherited.
        assert_eq!(Install::of(file(), mount, usr), Install::Rpm);
        assert_eq!(Install::of(None, None, usr), Install::Rpm);
        assert_eq!(
            Install::of(None, None, Path::new("/home/me/.local/bin/sebwatch")),
            Install::Source
        );
        assert_eq!(
            Install::of(None, None, Path::new("/repo/target/release/sebwatch")),
            Install::Source
        );
    }

    #[test]
    fn notes_split_into_headings_and_items() {
        let body = "## New\n\n- **See your RAM.** The parts\n  add up.\n- Remembers its size.\n\n## Fixes\nNo more flicker.\n";
        assert_eq!(
            notes(body),
            [
                Note::Heading("New".into()),
                Note::Item("**See your RAM.** The parts add up.".into()),
                Note::Item("Remembers its size.".into()),
                Note::Heading("Fixes".into()),
                Note::Paragraph("No more flicker.".into()),
            ]
        );
    }

    #[test]
    fn install_kind_on_windows_detects_msi_source_and_portable() {
        let msi = Some(Path::new(r"C:\Program Files\SebWatch\"));
        // Exact MSI install folder, case-insensitive, verbatim prefix, trailing slash and slashes.
        assert_eq!(
            Install::of_windows(msi, Path::new(r"C:\Program Files\SebWatch\sebwatch.exe")),
            Install::Msi(PathBuf::from(r"C:\Program Files\SebWatch\sebwatch.exe"))
        );
        assert_eq!(
            Install::of_windows(
                Some(Path::new(r"c:\program files\SEBWATCH")),
                Path::new(r"\\?\C:\Program Files\SebWatch\SebWatch.EXE"),
            ),
            Install::Msi(PathBuf::from(r"\\?\C:\Program Files\SebWatch\SebWatch.EXE"))
        );
        assert_eq!(
            Install::of_windows(
                Some(Path::new(r"\\server\share\SebWatch\")),
                Path::new(r"\\?\UNC\SERVER\Share\sebwatch\sebwatch.exe"),
            ),
            Install::Msi(PathBuf::from(r"\\?\UNC\SERVER\Share\sebwatch\sebwatch.exe"))
        );
        // Non-ASCII characters right at byte index 3..5 after `\\?\` never panic on UTF-8 boundaries.
        assert_eq!(
            Install::of_windows(
                Some(Path::new(r"C:\Équipe\")),
                Path::new(r"\\?\C:\Équipe\sebwatch.exe"),
            ),
            Install::Msi(PathBuf::from(r"\\?\C:\Équipe\sebwatch.exe"))
        );
        assert_eq!(
            Install::of_windows(
                Some(Path::new(r"\\?\C:\Équipe")),
                Path::new(r"C:\équipe\sebwatch.exe"),
            ),
            Install::Msi(PathBuf::from(r"C:\équipe\sebwatch.exe"))
        );
        assert_eq!(
            Install::of_windows(
                Some(Path::new(r"\\Équipe\Share\SebWatch")),
                Path::new(r"\\?\UNC\équipe\share\SebWatch\sebwatch.exe"),
            ),
            Install::Msi(PathBuf::from(r"\\?\UNC\équipe\share\SebWatch\sebwatch.exe"))
        );
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\C:\Équipe\sebwatch.exe")),
            PathBuf::from(r"C:\Équipe\sebwatch.exe")
        );
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\É\sebwatch.exe")),
            PathBuf::from(r"É\sebwatch.exe")
        );
        assert_eq!(
            strip_verbatim(Path::new(r"\\?\UNC\Équipe\Share\sebwatch.exe")),
            PathBuf::from(r"\\Équipe\Share\sebwatch.exe")
        );
        // Sibling prefix and subfolder must NOT match the MSI install folder.
        assert_eq!(
            Install::of_windows(msi, Path::new(r"C:\Program Files\SebWatch2\sebwatch.exe")),
            Install::Portable(PathBuf::from(r"C:\Program Files\SebWatch2\sebwatch.exe"))
        );
        assert_eq!(
            Install::of_windows(
                msi,
                Path::new(r"C:\Program Files\SebWatch\portable\sebwatch.exe")
            ),
            Install::Portable(PathBuf::from(
                r"C:\Program Files\SebWatch\portable\sebwatch.exe"
            ))
        );
        // Local Cargo builds (including scripts/a11y-windows.ps1) stay Source even if MSI exists.
        for dev in [
            r"C:\src\SebWatch\target\debug\sebwatch.exe",
            r"C:\src\SebWatch\target\release\sebwatch.exe",
            r"C:\src\SebWatch\target\x86_64-pc-windows-msvc\debug\sebwatch.exe",
            r"C:\src\SebWatch\target\x86_64-pc-windows-gnu\release\sebwatch.exe",
            r"C:\src\SebWatch\target\debug\deps\sebwatch-1234.exe",
        ] {
            assert_eq!(
                Install::of_windows(msi, Path::new(dev)),
                Install::Source,
                "{dev}"
            );
        }
        // Any other folder is Portable.
        assert_eq!(
            Install::of_windows(None, Path::new(r"C:\Users\Alice\Downloads\sebwatch.exe")),
            Install::Portable(PathBuf::from(r"C:\Users\Alice\Downloads\sebwatch.exe"))
        );
        assert_eq!(
            Install::of_windows(Some(Path::new("")), Path::new(r"D:\Tools\sebwatch.exe")),
            Install::Portable(PathBuf::from(r"D:\Tools\sebwatch.exe"))
        );
        assert_eq!(Install::of_windows(msi, Path::new("")), Install::Source);
    }

    #[test]
    fn release_package_names_match_all_install_kinds() {
        let release = Release {
            version: "0.3.0".into(),
            notes: String::new(),
            assets: Vec::new(),
        };
        assert_eq!(
            release.package(&Install::AppImage("a".into())).as_deref(),
            Some("SebWatch-0.3.0-x86_64.AppImage")
        );
        assert_eq!(
            release.package(&Install::Rpm).as_deref(),
            Some("sebwatch-0.3.0-1.x86_64.rpm")
        );
        assert_eq!(
            release.package(&Install::Msi("m".into())).as_deref(),
            Some("SebWatch-0.3.0-x86_64.msi")
        );
        assert_eq!(
            release.package(&Install::Portable("p".into())).as_deref(),
            Some("SebWatch-0.3.0-x86_64.zip")
        );
        assert_eq!(release.package(&Install::Source), None);
    }

    #[test]
    fn listed_reads_sha256sum_output() {
        let sums = "AB12  SebWatch-0.3.0-x86_64.AppImage\ncd34 *sebwatch-0.3.0-1.x86_64.rpm\n";
        assert_eq!(
            listed(sums, "SebWatch-0.3.0-x86_64.AppImage").as_deref(),
            Some("ab12")
        );
        assert_eq!(
            listed(sums, "sebwatch-0.3.0-1.x86_64.rpm").as_deref(),
            Some("cd34")
        );
        assert_eq!(listed(sums, "other"), None);
    }

    /// A release in a folder, served to curl as file:// URLs: `releases/latest` and its assets.
    struct Fake {
        dir: PathBuf,
    }

    fn file_url(path: &Path) -> String {
        let stripped = strip_verbatim(path);
        let raw = stripped.to_string_lossy().replace('\\', "/");
        let mut encoded = String::with_capacity(raw.len() + 8);
        if raw.starts_with('/') {
            encoded.push_str("file://");
        } else {
            encoded.push_str("file:///");
        }
        for byte in raw.bytes() {
            match byte {
                b'A'..=b'Z'
                | b'a'..=b'z'
                | b'0'..=b'9'
                | b'-'
                | b'_'
                | b'.'
                | b'~'
                | b'/'
                | b':' => encoded.push(byte as char),
                other => encoded.push_str(&format!("%{other:02X}")),
            }
        }
        encoded
    }

    impl Fake {
        fn new(test: &str, version: &str, assets: &[(&str, &[u8])], sums: &str) -> Fake {
            let dir = std::env::temp_dir().join(format!("sebwatch-{test}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(dir.join("releases/tags")).unwrap();
            std::fs::create_dir_all(dir.join("assets")).unwrap();
            let mut listed = Vec::new();
            for (name, bytes) in assets.iter().chain([&(SUMS, sums.as_bytes())]) {
                let file = dir.join("assets").join(name);
                std::fs::write(&file, bytes).unwrap();
                listed.push(serde_json::json!({
                    "name": name,
                    "browser_download_url": file_url(&file),
                    "size": bytes.len(),
                }));
            }
            let json = serde_json::json!({
                "tag_name": format!("v{version}"),
                "body": "## New\r\n\r\n- **Updates.** One click.\r\n",
                "assets": listed,
            });
            std::fs::write(dir.join("releases/latest"), json.to_string()).unwrap();
            std::fs::write(
                dir.join(format!("releases/tags/v{version}")),
                json.to_string(),
            )
            .unwrap();
            Fake { dir }
        }

        fn api(&self) -> String {
            file_url(&self.dir)
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn sum(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    fn build_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        use std::io::Write;
        let mut cursor = std::io::Cursor::new(Vec::new());
        {
            let mut writer = zip::ZipWriter::new(&mut cursor);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated);
            for (name, data) in entries {
                writer.start_file(*name, options).unwrap();
                writer.write_all(data).unwrap();
            }
            writer.finish().unwrap();
        }
        cursor.into_inner()
    }

    #[test]
    fn portable_zip_update_swaps_and_cleans_old() {
        let name = "SebWatch-0.3.0-x86_64.zip";
        let new_exe = b"MZ-new-sebwatch-0.3.0";
        let archive = build_zip(&[("sebwatch.exe", new_exe), ("LICENSE", b"MIT\n")]);
        let fake = Fake::new(
            "portable-swap",
            "0.3.0",
            &[(name, &archive)],
            &format!("{}  {name}\n", sum(&archive)),
        );
        let release = latest(&fake.api()).unwrap();

        let app_dir = fake.dir.join("Portable");
        std::fs::create_dir_all(&app_dir).unwrap();
        let running = app_dir.join("sebwatch.exe");
        std::fs::write(&running, b"MZ-old-0.2.1").unwrap();
        // A stale .old from an earlier update is replaced cleanly.
        let old = old_path(&running);
        std::fs::write(&old, b"stale-0.2.0").unwrap();

        let steps = std::cell::RefCell::new(Vec::new());
        let after = install(
            &release,
            &Install::Portable(running.clone()),
            PKEXEC,
            &|step| steps.borrow_mut().push(step),
        )
        .unwrap();
        assert_eq!(after, After::Restart(running.clone()));
        assert_eq!(std::fs::read(&running).unwrap(), new_exe);
        assert_eq!(std::fs::read(&old).unwrap(), b"MZ-old-0.2.1");
        assert!(steps.borrow().contains(&Step::Installing));
        // Only sebwatch.exe and sebwatch.exe.old remain in the portable folder.
        assert_eq!(std::fs::read_dir(&app_dir).unwrap().count(), 2);

        // Next startup cleans up sebwatch.exe.old.
        clean_old_at(&running, None, STALE_STAGING_AGE);
        assert!(!old.exists());
        assert_eq!(std::fs::read(&running).unwrap(), new_exe);
    }

    #[test]
    fn portable_zip_bad_checksum_and_bad_entries_change_nothing() {
        let name = "SebWatch-0.3.0-x86_64.zip";
        let good_zip = build_zip(&[("sebwatch.exe", b"MZ-new")]);
        let fake_bad_sum = Fake::new(
            "portable-bad-sum",
            "0.3.0",
            &[(name, &good_zip)],
            &format!("{}  {name}\n", sum(b"wrong")),
        );
        let release = latest(&fake_bad_sum.api()).unwrap();
        let app_dir = fake_bad_sum.dir.join("Portable");
        std::fs::create_dir_all(&app_dir).unwrap();
        let running = app_dir.join("sebwatch.exe");
        std::fs::write(&running, b"MZ-orig").unwrap();

        let err = install(
            &release,
            &Install::Portable(running.clone()),
            PKEXEC,
            &|_| {},
        );
        assert_eq!(err, Err(Failure::Failed(Error::ChecksumMismatch)));
        assert_eq!(std::fs::read(&running).unwrap(), b"MZ-orig");
        assert!(!old_path(&running).exists());
        assert_eq!(std::fs::read_dir(&app_dir).unwrap().count(), 1);

        // Missing sebwatch.exe, path traversal, subfolder, duplicate case-variant, and extra .exe
        // entries are all rejected without touching the running binary.
        for (tag, entries, expected_sub) in [
            (
                "portable-missing-exe",
                vec![("LICENSE", b"MIT\n".as_slice())],
                "has no sebwatch.exe",
            ),
            (
                "portable-traversal",
                vec![("../sebwatch.exe", b"MZ-evil".as_slice())],
                "unexpected executable",
            ),
            (
                "portable-subfolder",
                vec![("sub/sebwatch.exe", b"MZ-nested".as_slice())],
                "unexpected executable",
            ),
            (
                "portable-duplicate-case",
                vec![
                    ("sebwatch.exe", b"MZ-one".as_slice()),
                    ("SebWatch.exe", b"MZ-two".as_slice()),
                ],
                "duplicate sebwatch.exe",
            ),
            (
                "portable-extra-exe",
                vec![
                    ("sebwatch.exe", b"MZ-one".as_slice()),
                    ("helper.exe", b"MZ-extra".as_slice()),
                ],
                "unexpected executable",
            ),
        ] {
            let zip_bytes = build_zip(&entries);
            let fake = Fake::new(
                tag,
                "0.3.0",
                &[(name, &zip_bytes)],
                &format!("{}  {name}\n", sum(&zip_bytes)),
            );
            let release = latest(&fake.api()).unwrap();
            let err = install(
                &release,
                &Install::Portable(running.clone()),
                PKEXEC,
                &|_| {},
            );
            match err {
                Err(Failure::Failed(why)) => {
                    let msg = why.message();
                    assert!(
                        msg.contains(expected_sub),
                        "{tag}: expected '{expected_sub}' in '{msg}'"
                    );
                }
                other => panic!("{tag}: expected Failed, got {other:?}"),
            }
            assert_eq!(std::fs::read(&running).unwrap(), b"MZ-orig", "{tag}");
            assert!(!old_path(&running).exists(), "{tag}");
            assert_eq!(std::fs::read_dir(&app_dir).unwrap().count(), 1, "{tag}");
        }
    }

    #[test]
    fn extract_portable_exe_enforces_size_cap() {
        let dir = std::env::temp_dir().join(unique("sebwatch-sizecap-test"));
        std::fs::create_dir_all(&dir).unwrap();
        let zip_path = dir.join("SebWatch-0.3.0-x86_64.zip");
        let dest = dir.join(".sebwatch.exe.part");
        let archive = build_zip(&[("sebwatch.exe", &[b'A'; 64])]);
        std::fs::write(&zip_path, archive).unwrap();

        let err = extract_portable_exe_limited(&zip_path, &dest, 32).unwrap_err();
        assert!(err.message().contains("too large"), "{err}");
        assert!(!dest.exists());

        // Exact cap succeeds.
        extract_portable_exe_limited(&zip_path, &dest, 64).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), [b'A'; 64]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn swap_portable_rolls_back_when_second_rename_fails() {
        let dir = std::env::temp_dir().join(unique("sebwatch-rollback-test"));
        std::fs::create_dir_all(&dir).unwrap();
        let running = dir.join("sebwatch.exe");
        std::fs::write(&running, b"MZ-original").unwrap();
        let missing = dir.join("does-not-exist.part");

        let err = swap_portable(&running, &missing);
        assert!(err.is_err());
        assert_eq!(std::fs::read(&running).unwrap(), b"MZ-original");
        assert!(!old_path(&running).exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn msi_update_stages_verified_package_and_discards_cleanly() {
        let name = "SebWatch-0.3.0-x86_64.msi";
        let msi = b"fake-msi-payload-0.3.0";
        let fake = Fake::new(
            "msi-stage",
            "0.3.0",
            &[(name, msi)],
            &format!("{}  {name}\n", sum(msi)),
        );
        let release = latest(&fake.api()).unwrap();
        let installed = PathBuf::from(r"C:\Program Files\SebWatch\sebwatch.exe");

        let after = install(&release, &Install::Msi(installed.clone()), PKEXEC, &|_| {}).unwrap();
        let After::Msi(staged) = after else {
            panic!("expected After::Msi, got {after:?}");
        };
        assert_eq!(staged.program, installed);
        assert_eq!(staged.package.file_name().unwrap(), name);
        assert_eq!(std::fs::read(&staged.package).unwrap(), msi);
        assert!(staged.folder.exists());

        let spec =
            msi_handoff_spec(&staged, 4242, Some(std::ffi::OsStr::new(r"C:\Windows"))).unwrap();
        assert_eq!(
            spec.program,
            PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
        );
        assert_eq!(spec.args[0], "-NoProfile");
        assert_eq!(spec.args[1], "-NonInteractive");
        assert_eq!(spec.args[2], "-WindowStyle");
        assert_eq!(spec.args[3], "Hidden");
        assert_eq!(spec.args[4], "-Command");
        assert_eq!(spec.args[5], MSI_HANDOFF_SCRIPT);
        assert!(!MSI_HANDOFF_SCRIPT.contains('"'));
        assert!(MSI_HANDOFF_SCRIPT.contains("-Timeout 30"));
        assert!(MSI_HANDOFF_SCRIPT.contains("Get-Process -Id $p"));
        assert!(MSI_HANDOFF_SCRIPT.contains("if(-not $still -and $e)"));
        assert!(!MSI_HANDOFF_SCRIPT.contains("3010"));
        assert!(
            spec.env
                .iter()
                .any(|(k, v)| *k == "SEBWATCH_UPDATE_PID" && v == "4242")
        );
        assert!(
            spec.env
                .iter()
                .any(|(k, v)| *k == "SEBWATCH_UPDATE_MSI" && v == staged.package.as_os_str())
        );
        assert!(
            spec.env
                .iter()
                .any(|(k, v)| *k == "SEBWATCH_UPDATE_STAGE" && v == staged.folder.as_os_str())
        );
        assert!(
            spec.env
                .iter()
                .any(|(k, v)| *k == "SEBWATCH_UPDATE_EXE" && v == installed.as_os_str())
        );

        let folder = staged.folder.clone();
        After::Msi(staged).discard();
        assert!(!folder.exists());

        // Bad checksum stages nothing and returns an error.
        let fake_bad = Fake::new(
            "msi-bad-sum",
            "0.3.0",
            &[(name, msi)],
            &format!("{}  {name}\n", sum(b"other")),
        );
        let release_bad = latest(&fake_bad.api()).unwrap();
        let err = install(
            &release_bad,
            &Install::Msi(installed.clone()),
            PKEXEC,
            &|_| {},
        );
        assert_eq!(err, Err(Failure::Failed(Error::ChecksumMismatch)));
        // Dedicated staging root check (immune to concurrent tests touching the shared root).
        let isolated_stage = fake_bad.dir.join("stage");
        std::fs::create_dir_all(&isolated_stage).unwrap();
        let asset = release_bad.asset(name).unwrap();
        let bad_sums = fetch(&release_bad.asset(SUMS).unwrap().url).unwrap();
        let err = stage_msi_in(&installed, asset, name, &bad_sums, &|_| {}, &isolated_stage);
        assert_eq!(err, Err(Failure::Failed(Error::ChecksumMismatch)));
        assert_eq!(std::fs::read_dir(&isolated_stage).unwrap().count(), 0);
    }

    #[test]
    fn msi_handoff_strips_verbatim_prefixes_and_isolates_special_chars() {
        let staged = StagedMsi {
            folder: PathBuf::from(
                r"\\?\C:\Users\O'Brien $1; (x)\AppData\Local\sebwatch\sebwatch-update-1",
            ),
            package: PathBuf::from(
                r"\\?\C:\Users\O'Brien $1; (x)\AppData\Local\sebwatch\sebwatch-update-1\SebWatch-0.3.0-x86_64.msi",
            ),
            program: PathBuf::from(r"\\?\UNC\filesrv\apps\SebWatch\sebwatch.exe"),
        };
        let spec = msi_handoff_spec(&staged, 99, None).unwrap();
        assert_eq!(spec.program, PathBuf::from("powershell.exe"));
        // None of the user paths are ever interpolated into the command arguments.
        for arg in &spec.args {
            let s = arg.to_string_lossy();
            assert!(!s.contains("O'Brien"), "{s}");
            assert!(!s.contains("filesrv"), "{s}");
        }
        let env: std::collections::HashMap<_, _> = spec.env.into_iter().collect();
        assert_eq!(
            env["SEBWATCH_UPDATE_MSI"],
            r"C:\Users\O'Brien $1; (x)\AppData\Local\sebwatch\sebwatch-update-1\SebWatch-0.3.0-x86_64.msi"
        );
        assert_eq!(
            env["SEBWATCH_UPDATE_STAGE"],
            r"C:\Users\O'Brien $1; (x)\AppData\Local\sebwatch\sebwatch-update-1"
        );
        assert_eq!(
            env["SEBWATCH_UPDATE_EXE"],
            r"\\filesrv\apps\SebWatch\sebwatch.exe"
        );

        let quoted = StagedMsi {
            package: PathBuf::from(r#"C:\bad"path\SebWatch.msi"#),
            ..staged
        };
        assert!(msi_handoff_spec(&quoted, 99, None).is_err());
    }

    #[test]
    fn clean_old_removes_scoped_backup_and_stale_staging_only() {
        let dir = std::env::temp_dir().join(unique("sebwatch-clean-test"));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("sebwatch.exe");
        let old = old_path(&exe);
        assert_eq!(old.file_name().unwrap(), "sebwatch.exe.sebwatch-old");
        let user_old = dir.join("sebwatch.exe.old");
        std::fs::write(&exe, b"new").unwrap();
        std::fs::write(&old, b"old").unwrap();
        std::fs::write(&user_old, b"user backup").unwrap();

        let staging = dir.join("staging");
        let stale = staging.join("sebwatch-update-123");
        let unrelated = staging.join("keep-me");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::create_dir_all(&unrelated).unwrap();
        std::fs::write(stale.join("SebWatch.msi"), b"msi").unwrap();

        // Fresh staging folder is kept when max_age is 1 hour, while .sebwatch-old is removed
        // and any unrelated user .old file stays untouched.
        clean_old_at(&exe, Some(&staging), Duration::from_secs(3600));
        assert!(!old.exists());
        assert!(user_old.exists());
        assert!(exe.exists());
        assert!(stale.exists());
        assert!(unrelated.exists());

        // Once older than max_age, sebwatch-update-* is removed while unrelated folders stay.
        clean_old_at(&exe, Some(&staging), Duration::ZERO);
        assert!(!stale.exists());
        assert!(unrelated.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Installing an rpm through pkexec and dnf, or swapping an AppImage: Linux's.
    #[cfg(target_os = "linux")]
    mod installs {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        const NEW: &[u8] = b"#!/bin/sh\necho 0.3.0\n";

        /// The running AppImage, `old` inside, in a folder of its own.
        fn running(fake: &Fake) -> PathBuf {
            let folder = fake.dir.join("Apps");
            std::fs::create_dir_all(&folder).unwrap();
            let file = folder.join("SebWatch-0.2.1-x86_64.AppImage");
            std::fs::write(&file, b"#!/bin/sh\necho 0.2.1\n").unwrap();
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
            file
        }

        #[test]
        fn appimage_update_swaps_in_the_new_release() {
            let name = "SebWatch-0.3.0-x86_64.AppImage";
            let fake = Fake::new(
                "swap",
                "0.3.0",
                &[(name, NEW)],
                &format!("{}  {name}\n", sum(NEW)),
            );
            let release = latest(&fake.api()).unwrap();
            assert_eq!(release.version, "0.3.0");
            assert_eq!(release.notes, "## New\n\n- **Updates.** One click.\n");
            assert!(newer(&release.version, "0.2.1"));
            assert_eq!(tagged(&fake.api(), "0.3.0").unwrap(), release);

            let file = running(&fake);
            let steps = std::cell::RefCell::new(Vec::new());
            let at = Install::AppImage(file.clone());
            let after =
                install(&release, &at, PKEXEC, &|step| steps.borrow_mut().push(step)).unwrap();
            assert_eq!(after, After::Restart(file.clone()));
            assert_eq!(std::fs::read(&file).unwrap(), NEW);
            let output = Command::new("sh").arg(&file).output().unwrap();
            assert_eq!(output.stdout, b"0.3.0\n");
            // Only the swapped-in file is left in its folder.
            assert_eq!(
                std::fs::read_dir(file.parent().unwrap()).unwrap().count(),
                1
            );
            assert!(
                steps
                    .borrow()
                    .iter()
                    .all(|s| matches!(s, Step::Downloading(_)))
            );
        }

        #[test]
        fn checksum_mismatch_changes_nothing() {
            let name = "SebWatch-0.3.0-x86_64.AppImage";
            let fake = Fake::new(
                "mismatch",
                "0.3.0",
                &[(name, NEW)],
                &format!("{}  {name}\n", sum(b"other")),
            );
            let release = latest(&fake.api()).unwrap();
            let file = running(&fake);
            let failed = install(&release, &Install::AppImage(file.clone()), PKEXEC, &|_| {});
            assert_eq!(failed, Err(Failure::Failed(Error::ChecksumMismatch)));
            assert_eq!(std::fs::read(&file).unwrap(), b"#!/bin/sh\necho 0.2.1\n");
            assert_eq!(
                std::fs::read_dir(file.parent().unwrap()).unwrap().count(),
                1
            );
        }

        /// The rpm path with a stub in place of pkexec, which records what it was asked to run.
        #[test]
        fn rpm_update_runs_dnf_through_pkexec() {
            let name = "sebwatch-0.3.0-1.x86_64.rpm";
            let rpm = b"not really an rpm";
            let fake = Fake::new(
                "rpm",
                "0.3.0",
                &[(name, rpm)],
                &format!("{}  {name}\n", sum(rpm)),
            );
            let release = latest(&fake.api()).unwrap();
            let log = fake.dir.join("pkexec.log");
            let stub = fake.dir.join("pkexec");
            // Records its arguments and a copy of the package, then answers as dnf would.
            std::fs::write(
                &stub,
                format!(
                    "#!/bin/sh\necho \"$@\" > {log}\ncp \"$4\" {log}.rpm\n\
                 stat -c %a \"$(dirname \"$4\")\" > {log}.mode\necho Installing\n",
                    log = log.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            // Run by sh rather than executed: a file just written can't be run while another test's
            // fork still holds it open for writing (ETXTBSY).
            let stub = ["sh", stub.to_str().unwrap()];

            let steps = std::cell::RefCell::new(Vec::new());
            install(&release, &Install::Rpm, &stub, &|step| {
                steps.borrow_mut().push(step)
            })
            .unwrap();
            let args = std::fs::read_to_string(&log).unwrap();
            assert!(args.starts_with("dnf install -y /"), "{args}");
            assert!(args.trim_end().ends_with(name), "{args}");
            assert_eq!(
                std::fs::read(format!("{}.rpm", log.display())).unwrap(),
                rpm
            );
            // Staged in a private folder of the user's own, not in /tmp.
            assert!(!args.contains(" /tmp/"), "{args}");
            let mode = std::fs::read_to_string(format!("{}.mode", log.display())).unwrap();
            assert_eq!(mode.trim(), "700");
            let steps = steps.borrow();
            assert_eq!(steps[steps.len() - 2..], [Step::Password, Step::Installing]);
            // The downloaded package doesn't stay behind.
            assert!(!Path::new(args.trim_end().split(' ').nth(3).unwrap()).exists());

            // The prompt dismissed: pkexec exits with 126.
            std::fs::write(fake.dir.join("pkexec"), "#!/bin/sh\nexit 126\n").unwrap();
            assert_eq!(
                install(&release, &Install::Rpm, &stub, &|_| {}),
                Err(Failure::Cancelled)
            );
            // 127 from pkexec says so; dnf's own 127 is dnf's failure.
            let pkexec =
                "echo 'Error executing command as another user: Not authorized' >&2\nexit 127";
            std::fs::write(fake.dir.join("pkexec"), pkexec).unwrap();
            assert_eq!(
                install(&release, &Install::Rpm, &stub, &|_| {}),
                Err(Failure::Failed(Error::PasswordRejected))
            );
            std::fs::write(fake.dir.join("pkexec"), "echo 'No match' >&2\nexit 127").unwrap();
            assert_eq!(
                install(&release, &Install::Rpm, &stub, &|_| {}),
                Err(Failure::Failed(Error::DnfFailed("No match".into())))
            );
        }

        #[test]
        fn staging_refuses_what_exists_already() {
            let dir = std::env::temp_dir().join(unique("sebwatch-staging-test"));
            // Another user's folder made first, or a file or link planted at the name.
            create_private(&dir).unwrap();
            assert!(create_private(&dir).is_err());
            let file = dir.join("sebwatch.rpm");
            create_new(&file).unwrap();
            assert!(create_new(&file).is_err());
            assert_eq!(
                std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// A dnf that fills stderr past the pipe's 64 KiB before it ends doesn't stall the update.
        #[test]
        fn dnf_flooding_stderr_ends() {
            let dir = std::env::temp_dir().join(unique("sebwatch-flood-test"));
            create_private(&dir).unwrap();
            let stub = dir.join("pkexec");
            std::fs::write(
                &stub,
                "#!/bin/sh\nhead -c 1000000 /dev/zero | tr '\\0' x >&2\necho >&2\necho done >&2\nexit 1\n",
            )
            .unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            let (sent, got) = std::sync::mpsc::channel();
            let program = stub.to_str().unwrap().to_string();
            let file = dir.join("x.rpm");
            std::thread::spawn(move || sent.send(dnf(&file, &["sh", &program], &|_| {})));
            let result = got
                .recv_timeout(Duration::from_secs(30))
                .expect("dnf stalled");
            assert_eq!(
                result,
                Err(Failure::Failed(Error::DnfFailed("done".into())))
            );
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}
