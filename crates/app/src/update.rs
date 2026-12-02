//! Self-update (#97, #191): asks GitHub for the latest release, and installs it using the same
//! installer SebWatch was installed with. HTTPS goes through `curl`, which every desktop has, so
//! SebWatch carries no TLS stack; every installer is checked against the release's SHA256SUMS
//! before it runs.

#[cfg(any(windows, test))]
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
/// How a Linux package install gets root: `pkexec`, before the command it runs.
pub const PKEXEC: &[&str] = &["pkexec"];
const SUMS: &str = "SHA256SUMS";
/// Where the Linux package puts the binary.
const LINUX_BINARY: &str = "/usr/bin/sebwatch";
/// Stale staging folders older than this are removed at startup.
const STALE_STAGING_AGE: Duration = Duration::from_secs(60 * 60);

/// How SebWatch was installed, which decides how it updates.
#[derive(Clone, Debug, PartialEq)]
pub enum Install {
    /// Installed from the Linux `.sh` installer (RPM at `/usr/bin/sebwatch`).
    #[cfg_attr(windows, allow(dead_code))]
    Linux,
    /// Installed by the Windows per-machine Setup (`HKLM\Software\SebWatch\InstallDir`).
    #[cfg_attr(not(windows), allow(dead_code))]
    Windows(PathBuf),
    /// `scripts/install` or a local build: updates come from the release page.
    Source,
}

impl Install {
    pub fn detect() -> Install {
        let exe = std::env::current_exe().unwrap_or_default();
        #[cfg(windows)]
        {
            let install_dir = read_windows_install_dir();
            Install::of_windows(install_dir.as_deref(), &exe)
        }
        #[cfg(not(windows))]
        {
            Install::of_linux(&exe)
        }
    }

    #[cfg(any(not(windows), test))]
    fn of_linux(exe: &Path) -> Install {
        if exe == Path::new(LINUX_BINARY) {
            Install::Linux
        } else {
            Install::Source
        }
    }

    #[cfg(any(windows, test))]
    fn of_windows(install_dir: Option<&Path>, exe: &Path) -> Install {
        let (exe_unc, exe_parts) = normalize_windows_path(exe);
        if exe_parts.len() < 2 {
            return Install::Source;
        }
        let exe_parent = &exe_parts[..exe_parts.len() - 1];
        if let Some(dir) = install_dir {
            let (dir_unc, dir_parts) = normalize_windows_path(dir);
            if !dir_parts.is_empty() && exe_unc == dir_unc && exe_parent == dir_parts.as_slice() {
                return Install::Windows(exe.to_path_buf());
            }
        }
        Install::Source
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

/// Strips Windows' `\\?\` verbatim prefix (converting `\\?\UNC\...` to `\\...`) so PowerShell and
/// Inno Setup receive a normal Win32 path.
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

/// Reads `HKLM\Software\SebWatch\InstallDir` written by Windows Setup (`packaging/windows/sebwatch.iss`).
#[cfg(windows)]
fn read_windows_install_dir() -> Option<PathBuf> {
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

    /// The installer asset for `install`, matching `scripts/package`.
    fn package(&self, install: &Install) -> Option<String> {
        let v = &self.version;
        match install {
            Install::Linux => Some(format!("SebWatch-setup-{v}-linux-x86_64.sh")),
            Install::Windows(_) => Some(format!("SebWatch-setup-{v}.exe")),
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
    CreatePath { path: PathBuf, error: String },
    NoStagingDir,
    BuiltFromSource,
    RunCommand { program: String, error: String },
    PasswordRejected,
    InstallerFailed(String),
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
            (Error::InstallerFailed(line), Language::En) => {
                format!("The installer couldn't install it: {line}.")
            }
            (Error::InstallerFailed(line), Language::ZhCn) => {
                format!("安装程序无法安装更新：{line}。")
            }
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

/// A verified Windows Setup `.exe` waiting to run once SebWatch exits.
#[derive(Clone, Debug, PartialEq)]
pub struct StagedSetup {
    /// Staging folder holding `package`, removed after Setup ends or on discard. On Windows it sits
    /// under `%LOCALAPPDATA%\sebwatch`.
    pub folder: PathBuf,
    pub package: PathBuf,
    /// The installed `sebwatch.exe` to relaunch once Setup finishes.
    pub program: PathBuf,
}

/// What happens once SebWatch hides its window and releases its single-instance lock.
#[derive(Clone, Debug, PartialEq)]
pub enum After {
    /// The new binary is already on disk: start it.
    Restart(PathBuf),
    /// A verified Windows Setup `.exe` is staged on disk: exit so Setup replaces files cleanly
    /// without hitting locks, clean up the staged folder, and relaunch SebWatch once it finishes.
    Setup(StagedSetup),
}

impl After {
    /// Cleans up staged files when the window was closed mid-download and the handoff won't run.
    pub fn discard(self) {
        if let After::Setup(staged) = self {
            let _ = std::fs::remove_dir_all(&staged.folder);
        }
    }
}

/// Downloads `release`'s installer for `install`, verifies its SHA-256 against `SHA256SUMS`, and
/// installs (or, on Windows, stages) it: on Linux the `.sh` installer runs `--install-rpm-only`
/// through `pkexec` (`pkexec` is a stub in tests); on Windows the verified Setup `.exe` is staged
/// for silent launch on exit. Nothing changes unless the checksum matches.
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
        Install::Windows(running) => stage_setup(running, asset, &name, &sums, progress),
        // A source build has no package, so it never gets here.
        Install::Linux | Install::Source => {
            let folder = staging_root()?.join(unique("sebwatch-update"));
            create_private(&folder)?;
            let path = folder.join(&name);
            let installed = create_new(&path)
                .and_then(|mut file| download(asset, &mut file, &downloading))
                .and_then(|sha256| verify(&sha256, &sums, &name))
                .map_err(Failure::Failed)
                .and_then(|()| run_linux_installer(&path, pkexec, progress));
            let _ = std::fs::remove_dir_all(&folder);
            installed?;
            Ok(After::Restart(LINUX_BINARY.into()))
        }
    }
}

/// Downloads and verifies the Windows Setup `.exe` into a private staging folder, leaving
/// installation for exit so Setup never hits locked files.
fn stage_setup(
    running: &Path,
    asset: &Asset,
    name: &str,
    sums: &str,
    progress: &dyn Fn(Step),
) -> Result<After, Failure> {
    let root = staging_root()?;
    stage_setup_in(running, asset, name, sums, progress, &root)
}

fn stage_setup_in(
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
    Ok(After::Setup(StagedSetup {
        folder,
        package,
        program: running.to_path_buf(),
    }))
}

/// `pkexec /bin/sh <installer.sh> --install-rpm-only`: the installer re-verifies its embedded RPM
/// payload and runs `dnf install -y` while pkexec asks for the password in the desktop's prompt.
fn run_linux_installer(
    file: &Path,
    pkexec: &[&str],
    progress: &dyn Fn(Step),
) -> Result<(), Failure> {
    progress(Step::Password);
    let mut child = Command::new(pkexec[0])
        .args(&pkexec[1..])
        .arg("/bin/sh")
        .arg(file)
        .arg("--install-rpm-only")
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
        // pkexec's 127, not the installer's own: not authorised, or no prompt to ask with.
        Some(127) if err.contains("Not authorized") => {
            Err(Failure::Failed(Error::PasswordRejected))
        }
        _ => {
            let line = err
                .lines()
                .rev()
                .find(|l| !l.trim().is_empty())
                .unwrap_or("installer failed");
            Err(Failure::Failed(Error::InstallerFailed(
                line.trim().trim_end_matches('.').into(),
            )))
        }
    }
}

/// Constant PowerShell handoff for Windows Setup updates: waits up to 30 s for SebWatch to exit,
/// aborts without running Setup or relaunching if the old PID is still alive, otherwise runs
/// `SebWatch-setup-<version>.exe /SILENT /SUPPRESSMSGBOXES /NORESTART /NOUSERSTEPS`, deletes the
/// staged folder in `finally`, and always relaunches SebWatch (even if UAC/Setup was cancelled or
/// failed) so the user isn't left stranded. All paths come from environment variables (never
/// interpolated into script text).
#[cfg(any(windows, test))]
const SETUP_HANDOFF_SCRIPT: &str = concat!(
    "$p=[int]$env:SEBWATCH_UPDATE_PID;",
    "$u=$env:SEBWATCH_UPDATE_SETUP;",
    "$s=$env:SEBWATCH_UPDATE_STAGE;",
    "$e=$env:SEBWATCH_UPDATE_EXE;",
    "Remove-Item Env:SEBWATCH_UPDATE_PID,Env:SEBWATCH_UPDATE_SETUP,Env:SEBWATCH_UPDATE_STAGE,Env:SEBWATCH_UPDATE_EXE -ErrorAction SilentlyContinue;",
    "$still=$false;",
    "if($p -gt 0){",
    "try{Wait-Process -Id $p -Timeout 30 -ErrorAction SilentlyContinue}catch{};",
    "if(Get-Process -Id $p -ErrorAction SilentlyContinue){$still=$true}",
    "};",
    "try{",
    "if(-not $still -and $u){",
    "Start-Process -FilePath $u -ArgumentList '/SILENT','/SUPPRESSMSGBOXES','/NORESTART','/NOUSERSTEPS' -Wait",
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
struct SetupHandoff {
    program: PathBuf,
    args: Vec<OsString>,
    env: Vec<(&'static str, OsString)>,
}

/// Builds the detached PowerShell command that runs the staged Setup `.exe` after this process exits.
#[cfg(any(windows, test))]
fn setup_handoff_spec(
    staged: &StagedSetup,
    pid: u32,
    system_root: Option<&std::ffi::OsStr>,
) -> SetupHandoff {
    let package = strip_verbatim(&staged.package);
    let folder = strip_verbatim(&staged.folder);
    let program = strip_verbatim(&staged.program);
    let powershell = match system_root.filter(|root| !root.is_empty()) {
        Some(root) => {
            let mut path = PathBuf::from(root).into_os_string();
            let text = path.to_string_lossy();
            if !text.ends_with('\\') && !text.ends_with('/') {
                path.push(r"\");
            }
            path.push(r"System32\WindowsPowerShell\v1.0\powershell.exe");
            PathBuf::from(path)
        }
        None => PathBuf::from("powershell.exe"),
    };
    SetupHandoff {
        program: powershell,
        args: vec![
            OsString::from("-NoProfile"),
            OsString::from("-NonInteractive"),
            OsString::from("-WindowStyle"),
            OsString::from("Hidden"),
            OsString::from("-Command"),
            OsString::from(SETUP_HANDOFF_SCRIPT),
        ],
        env: vec![
            ("SEBWATCH_UPDATE_PID", OsString::from(pid.to_string())),
            ("SEBWATCH_UPDATE_SETUP", package.into_os_string()),
            ("SEBWATCH_UPDATE_STAGE", folder.into_os_string()),
            ("SEBWATCH_UPDATE_EXE", program.into_os_string()),
        ],
    }
}

/// Spawns the hidden detached Setup upgrade handoff on Windows.
#[cfg(windows)]
fn launch_setup_handoff(staged: &StagedSetup) {
    use std::os::windows::process::CommandExt;
    use windows_sys::Win32::UI::WindowsAndMessaging::{ASFW_ANY, AllowSetForegroundWindow};
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    let system_root = std::env::var_os("SystemRoot");
    let spec = setup_handoff_spec(staged, std::process::id(), system_root.as_deref());
    // Let the detached handoff and the Setup / UAC prompt it launches take the foreground.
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
        After::Setup(staged) => {
            #[cfg(windows)]
            launch_setup_handoff(&staged);
            #[cfg(not(windows))]
            let _ = std::fs::remove_dir_all(&staged.folder);
        }
    }
}

/// Starts `program` on its own, for the restart after an update.
pub fn restart(program: &Path) {
    #[cfg(windows)]
    let program_buf = strip_verbatim(program);
    #[cfg(windows)]
    let program = program_buf.as_path();
    let started = Command::new(program).stdin(Stdio::null()).spawn();
    if let Err(error) = started {
        eprintln!(
            "sebwatch: updated, but can't start {}: {error}",
            program.display()
        );
    }
}

/// Best-effort startup cleanup: deletes stale `sebwatch-update-*` staging folders older than an
/// hour.
pub fn clean_old() {
    if let Some(root) = staging_dir() {
        clean_stale_staging(&root, STALE_STAGING_AGE);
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
        assert!(newer("0.4.0", "0.3.1"));
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(newer("1.0.0", "0.99.99"));
        assert!(!newer("0.4.0", "0.4.0"));
        assert!(!newer("0.3.1", "0.4.0"));
        assert!(!newer("0.4", "0.3.1"));
        assert!(!newer("0.4.0-rc1", "0.3.1"));
        assert!(!newer("", "0.3.1"));
    }

    #[test]
    fn install_kind_on_linux_detects_installed_and_source() {
        assert_eq!(
            Install::of_linux(Path::new("/usr/bin/sebwatch")),
            Install::Linux
        );
        assert_eq!(
            Install::of_linux(Path::new("/home/me/.local/bin/sebwatch")),
            Install::Source
        );
        assert_eq!(
            Install::of_linux(Path::new("/repo/target/release/sebwatch")),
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
    fn install_kind_on_windows_detects_installed_and_source() {
        let dir = Some(Path::new(r"C:\Program Files\SebWatch\"));
        // Exact install folder, case-insensitive, verbatim prefix, trailing slash and slashes.
        assert_eq!(
            Install::of_windows(dir, Path::new(r"C:\Program Files\SebWatch\sebwatch.exe")),
            Install::Windows(PathBuf::from(r"C:\Program Files\SebWatch\sebwatch.exe"))
        );
        assert_eq!(
            Install::of_windows(
                Some(Path::new(r"c:\program files\SEBWATCH")),
                Path::new(r"\\?\C:\Program Files\SebWatch\SebWatch.EXE"),
            ),
            Install::Windows(PathBuf::from(r"\\?\C:\Program Files\SebWatch\SebWatch.EXE"))
        );
        assert_eq!(
            Install::of_windows(
                Some(Path::new(r"\\server\share\SebWatch\")),
                Path::new(r"\\?\UNC\SERVER\Share\sebwatch\sebwatch.exe"),
            ),
            Install::Windows(PathBuf::from(r"\\?\UNC\SERVER\Share\sebwatch\sebwatch.exe"))
        );
        // Non-ASCII characters right at byte index 3..5 after `\\?\` never panic on UTF-8 boundaries.
        assert_eq!(
            Install::of_windows(
                Some(Path::new(r"C:\Équipe\")),
                Path::new(r"\\?\C:\Équipe\sebwatch.exe"),
            ),
            Install::Windows(PathBuf::from(r"\\?\C:\Équipe\sebwatch.exe"))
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
        // Sibling prefix, subfolder, Cargo build trees, and any other folder stay Source.
        for other in [
            r"C:\Program Files\SebWatch2\sebwatch.exe",
            r"C:\Program Files\SebWatch\portable\sebwatch.exe",
            r"C:\src\SebWatch\target\debug\sebwatch.exe",
            r"C:\src\SebWatch\target\release\sebwatch.exe",
            r"C:\Users\Alice\Downloads\sebwatch.exe",
            "",
        ] {
            assert_eq!(
                Install::of_windows(dir, Path::new(other)),
                Install::Source,
                "{other}"
            );
        }
        assert_eq!(
            Install::of_windows(None, Path::new(r"C:\Program Files\SebWatch\sebwatch.exe")),
            Install::Source
        );
    }

    #[test]
    fn release_package_names_match_all_install_kinds() {
        let release = Release {
            version: "0.4.0".into(),
            notes: String::new(),
            assets: Vec::new(),
        };
        assert_eq!(
            release.package(&Install::Linux).as_deref(),
            Some("SebWatch-setup-0.4.0-linux-x86_64.sh")
        );
        assert_eq!(
            release.package(&Install::Windows("w".into())).as_deref(),
            Some("SebWatch-setup-0.4.0.exe")
        );
        assert_eq!(release.package(&Install::Source), None);
    }

    #[test]
    fn listed_reads_sha256sum_output() {
        let sums = "AB12  SebWatch-setup-0.4.0-linux-x86_64.sh\ncd34 *SebWatch-setup-0.4.0.exe\n";
        assert_eq!(
            listed(sums, "SebWatch-setup-0.4.0-linux-x86_64.sh").as_deref(),
            Some("ab12")
        );
        assert_eq!(
            listed(sums, "SebWatch-setup-0.4.0.exe").as_deref(),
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

    #[test]
    fn windows_setup_update_stages_verified_installer_and_discards_cleanly() {
        let name = "SebWatch-setup-0.4.0.exe";
        let payload = b"fake-inno-setup-0.4.0";
        let fake = Fake::new(
            "setup-stage",
            "0.4.0",
            &[(name, payload)],
            &format!("{}  {name}\n", sum(payload)),
        );
        let release = latest(&fake.api()).unwrap();
        assert_eq!(release.version, "0.4.0");
        assert_eq!(release.notes, "## New\n\n- **Updates.** One click.\n");
        assert_eq!(tagged(&fake.api(), "0.4.0").unwrap(), release);

        let installed = PathBuf::from(r"C:\Program Files\SebWatch\sebwatch.exe");
        let after = install(
            &release,
            &Install::Windows(installed.clone()),
            PKEXEC,
            &|_| {},
        )
        .unwrap();
        let After::Setup(staged) = after else {
            panic!("expected After::Setup, got {after:?}");
        };
        assert_eq!(staged.program, installed);
        assert_eq!(staged.package.file_name().unwrap(), name);
        assert_eq!(std::fs::read(&staged.package).unwrap(), payload);
        assert!(staged.folder.exists());

        let spec = setup_handoff_spec(&staged, 4242, Some(std::ffi::OsStr::new(r"C:\Windows")));
        assert_eq!(
            spec.program,
            PathBuf::from(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe")
        );
        assert_eq!(spec.args[0], "-NoProfile");
        assert_eq!(spec.args[1], "-NonInteractive");
        assert_eq!(spec.args[2], "-WindowStyle");
        assert_eq!(spec.args[3], "Hidden");
        assert_eq!(spec.args[4], "-Command");
        assert_eq!(spec.args[5], SETUP_HANDOFF_SCRIPT);
        assert!(!SETUP_HANDOFF_SCRIPT.contains('"'));
        assert!(SETUP_HANDOFF_SCRIPT.contains("-Timeout 30"));
        assert!(SETUP_HANDOFF_SCRIPT.contains("Get-Process -Id $p"));
        assert!(SETUP_HANDOFF_SCRIPT.contains("/NOUSERSTEPS"));
        assert!(SETUP_HANDOFF_SCRIPT.contains("if(-not $still -and $e)"));
        assert!(
            spec.env
                .iter()
                .any(|(k, v)| *k == "SEBWATCH_UPDATE_PID" && v == "4242")
        );
        assert!(
            spec.env
                .iter()
                .any(|(k, v)| *k == "SEBWATCH_UPDATE_SETUP" && v == staged.package.as_os_str())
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
        After::Setup(staged).discard();
        assert!(!folder.exists());

        // Bad checksum stages nothing and returns an error.
        let fake_bad = Fake::new(
            "setup-bad-sum",
            "0.4.0",
            &[(name, payload)],
            &format!("{}  {name}\n", sum(b"other")),
        );
        let release_bad = latest(&fake_bad.api()).unwrap();
        let err = install(
            &release_bad,
            &Install::Windows(installed.clone()),
            PKEXEC,
            &|_| {},
        );
        assert_eq!(err, Err(Failure::Failed(Error::ChecksumMismatch)));
        let isolated_stage = fake_bad.dir.join("stage");
        std::fs::create_dir_all(&isolated_stage).unwrap();
        let asset = release_bad.asset(name).unwrap();
        let bad_sums = fetch(&release_bad.asset(SUMS).unwrap().url).unwrap();
        let err = stage_setup_in(&installed, asset, name, &bad_sums, &|_| {}, &isolated_stage);
        assert_eq!(err, Err(Failure::Failed(Error::ChecksumMismatch)));
        assert_eq!(std::fs::read_dir(&isolated_stage).unwrap().count(), 0);
    }

    #[test]
    fn setup_handoff_strips_verbatim_prefixes_and_isolates_special_chars() {
        let staged = StagedSetup {
            folder: PathBuf::from(
                r"\\?\C:\Users\O'Brien $1; (x)\AppData\Local\sebwatch\sebwatch-update-1",
            ),
            package: PathBuf::from(
                r"\\?\C:\Users\O'Brien $1; (x)\AppData\Local\sebwatch\sebwatch-update-1\SebWatch-setup-0.4.0.exe",
            ),
            program: PathBuf::from(r"\\?\UNC\filesrv\apps\SebWatch\sebwatch.exe"),
        };
        let spec = setup_handoff_spec(&staged, 99, None);
        assert_eq!(spec.program, PathBuf::from("powershell.exe"));
        // None of the user paths are ever interpolated into the command arguments.
        for arg in &spec.args {
            let s = arg.to_string_lossy();
            assert!(!s.contains("O'Brien"), "{s}");
            assert!(!s.contains("filesrv"), "{s}");
        }
        let env: std::collections::HashMap<_, _> = spec.env.into_iter().collect();
        assert_eq!(
            env["SEBWATCH_UPDATE_SETUP"],
            r"C:\Users\O'Brien $1; (x)\AppData\Local\sebwatch\sebwatch-update-1\SebWatch-setup-0.4.0.exe"
        );
        assert_eq!(
            env["SEBWATCH_UPDATE_STAGE"],
            r"C:\Users\O'Brien $1; (x)\AppData\Local\sebwatch\sebwatch-update-1"
        );
        assert_eq!(
            env["SEBWATCH_UPDATE_EXE"],
            r"\\filesrv\apps\SebWatch\sebwatch.exe"
        );
    }

    #[test]
    fn clean_stale_staging_removes_only_expired_update_dirs() {
        let dir = std::env::temp_dir().join(unique("sebwatch-clean-test"));
        let stale = dir.join("sebwatch-update-123");
        let unrelated = dir.join("keep-me");
        std::fs::create_dir_all(&stale).unwrap();
        std::fs::create_dir_all(&unrelated).unwrap();
        std::fs::write(stale.join("SebWatch-setup-0.4.0.exe"), b"exe").unwrap();

        clean_stale_staging(&dir, Duration::from_secs(3600));
        assert!(stale.exists());
        assert!(unrelated.exists());

        clean_stale_staging(&dir, Duration::ZERO);
        assert!(!stale.exists());
        assert!(unrelated.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Running the Linux `.sh` installer through pkexec with `--install-rpm-only`.
    #[cfg(target_os = "linux")]
    mod installs {
        use super::*;
        use std::os::unix::fs::PermissionsExt;

        #[test]
        fn linux_installer_update_runs_sh_through_pkexec() {
            let name = "SebWatch-setup-0.4.0-linux-x86_64.sh";
            let payload = b"#!/bin/sh\necho fake-installer\n";
            let fake = Fake::new(
                "linux-sh",
                "0.4.0",
                &[(name, payload)],
                &format!("{}  {name}\n", sum(payload)),
            );
            let release = latest(&fake.api()).unwrap();
            let log = fake.dir.join("pkexec.log");
            let stub = fake.dir.join("pkexec");
            // Records its arguments and a copy of the staged installer, then prints a line.
            std::fs::write(
                &stub,
                format!(
                    "#!/bin/sh\necho \"$@\" > {log}\ncp \"$2\" {log}.sh\n\
                     stat -c %a \"$(dirname \"$2\")\" > {log}.mode\necho Installing\n",
                    log = log.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            let stub = ["sh", stub.to_str().unwrap()];

            let steps = std::cell::RefCell::new(Vec::new());
            let after = install(&release, &Install::Linux, &stub, &|step| {
                steps.borrow_mut().push(step)
            })
            .unwrap();
            assert_eq!(after, After::Restart(PathBuf::from(LINUX_BINARY)));
            let args = std::fs::read_to_string(&log).unwrap();
            let parts: Vec<&str> = args.split_whitespace().collect();
            assert_eq!(parts[0], "/bin/sh", "{args}");
            assert!(parts[1].starts_with('/'), "{args}");
            assert!(parts[1].ends_with(name), "{args}");
            assert_eq!(parts[2], "--install-rpm-only", "{args}");
            assert_eq!(
                std::fs::read(format!("{}.sh", log.display())).unwrap(),
                payload
            );
            // Staged in a private folder of the user's own, not in /tmp.
            assert!(!parts[1].starts_with("/tmp/"), "{args}");
            let mode = std::fs::read_to_string(format!("{}.mode", log.display())).unwrap();
            assert_eq!(mode.trim(), "700");
            let steps = steps.borrow();
            assert_eq!(steps[steps.len() - 2..], [Step::Password, Step::Installing]);
            // The downloaded installer doesn't stay behind.
            assert!(!Path::new(parts[1]).exists());

            // Bad checksum never runs pkexec.
            let bad = Fake::new(
                "linux-bad-sum",
                "0.4.0",
                &[(name, payload)],
                &format!("{}  {name}\n", sum(b"wrong")),
            );
            let bad_release = latest(&bad.api()).unwrap();
            assert_eq!(
                install(&bad_release, &Install::Linux, &stub, &|_| {}),
                Err(Failure::Failed(Error::ChecksumMismatch))
            );

            // The prompt dismissed: pkexec exits with 126.
            std::fs::write(fake.dir.join("pkexec"), "#!/bin/sh\nexit 126\n").unwrap();
            assert_eq!(
                install(&release, &Install::Linux, &stub, &|_| {}),
                Err(Failure::Cancelled)
            );
            // 127 from pkexec says so; installer's own 127 is an installer failure.
            let pkexec =
                "echo 'Error executing command as another user: Not authorized' >&2\nexit 127";
            std::fs::write(fake.dir.join("pkexec"), pkexec).unwrap();
            assert_eq!(
                install(&release, &Install::Linux, &stub, &|_| {}),
                Err(Failure::Failed(Error::PasswordRejected))
            );
            std::fs::write(fake.dir.join("pkexec"), "echo 'No match' >&2\nexit 127").unwrap();
            assert_eq!(
                install(&release, &Install::Linux, &stub, &|_| {}),
                Err(Failure::Failed(Error::InstallerFailed("No match".into())))
            );
        }

        #[test]
        fn staging_refuses_what_exists_already() {
            let dir = std::env::temp_dir().join(unique("sebwatch-staging-test"));
            create_private(&dir).unwrap();
            assert!(create_private(&dir).is_err());
            let file = dir.join("sebwatch.sh");
            create_new(&file).unwrap();
            assert!(create_new(&file).is_err());
            assert_eq!(
                std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
                0o700
            );
            std::fs::remove_dir_all(&dir).unwrap();
        }

        /// An installer flooding stderr past the pipe's 64 KiB before it ends doesn't stall.
        #[test]
        fn installer_flooding_stderr_ends() {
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
            let file = dir.join("x.sh");
            std::thread::spawn(move || {
                sent.send(run_linux_installer(&file, &["sh", &program], &|_| {}))
            });
            let result = got
                .recv_timeout(Duration::from_secs(30))
                .expect("installer stalled");
            assert_eq!(
                result,
                Err(Failure::Failed(Error::InstallerFailed("done".into())))
            );
            std::fs::remove_dir_all(&dir).unwrap();
        }
    }
}
