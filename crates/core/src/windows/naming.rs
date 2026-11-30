//! Apps' names and icons on Windows. A service is named by its display name, with "+N services"
//! for the others its process runs, and gets the generic icon. A Store app by its package
//! manifest's display name, with the manifest's logo. A program by its version info's
//! `FileDescription` (else `ProductName`, else its file name without `.exe`), with the icon
//! in the program file itself, which the app extracts at the size it draws ([`exe_icon`]).

use std::path::Path;

/// "+N services" for a process running `count` services, the first named before it.
pub fn more_services(count: usize) -> Option<String> {
    match count {
        0 | 1 => None,
        2 => Some("+1 service".into()),
        n => Some(format!("+{} services", n - 1)),
    }
}

/// A service's display name, without the per-user instance's suffix the system adds to both its
/// names (`Clipboard User Service_d322a` for `cbdhsvc_d322a`).
pub fn service_name(name: &str, display_name: &str) -> String {
    let suffix = name.rfind('_').map(|i| &name[i..]);
    match suffix.and_then(|s| display_name.strip_suffix(s)) {
        Some(display) if !display.is_empty() => display.into(),
        _ if display_name.is_empty() => name.into(),
        _ => display_name.into(),
    }
}

/// A program's name from its version info's `FileDescription` and `ProductName`, else its file
/// name without the extension.
pub fn program_name(path: &str, description: Option<&str>, product: Option<&str>) -> String {
    [description, product]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| {
            let file = path.rsplit(['\\', '/']).next().unwrap_or(path);
            Path::new(file)
                .file_stem()
                .map_or(file.into(), |s| s.to_string_lossy().into_owned())
        })
}

/// The `<Properties>` `DisplayName` and `Logo` of an `AppxManifest.xml`.
pub fn manifest_properties(xml: &str) -> (Option<String>, Option<String>) {
    let properties = between(xml, "<Properties>", "</Properties>").unwrap_or_default();
    let field = |tag: &str| {
        between(properties, &format!("<{tag}>"), &format!("</{tag}>"))
            .map(|v| unescape(v.trim()))
            .filter(|v| !v.is_empty())
    };
    (field("DisplayName"), field("Logo"))
}

fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let from = s.find(start)? + start.len();
    let to = s[from..].find(end)? + from;
    Some(&s[from..to])
}

fn unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// The indirect string `SHLoadIndirectString` resolves for a manifest's `ms-resource:` value in
/// package `full_name` (whose identity name is `name`); None for a plain value.
pub fn resource_source(value: &str, full_name: &str, name: &str) -> Option<String> {
    let rest = value.strip_prefix("ms-resource:")?;
    // A bare key is in the package's `resources`; a path (`Start/PkgDisplayName`) names its
    // own resource map.
    let uri = if rest.starts_with("//") {
        format!("ms-resource:{rest}")
    } else if let Some(path) = rest.strip_prefix('/') {
        format!("ms-resource://{name}/{path}")
    } else if rest.contains('/') {
        format!("ms-resource://{name}/{rest}")
    } else {
        format!("ms-resource://{name}/resources/{rest}")
    };
    Some(format!("@{{{full_name}?{uri}}}"))
}

/// Of the files in a logo's folder, the one for logo file `logo` (`StoreLogo.png`): the file
/// itself, else its variant of the largest scale (`StoreLogo.scale-200.png`), leaving out
/// high-contrast variants.
pub fn pick_logo<'a>(logo: &str, files: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let (stem, ext) = logo.rsplit_once('.')?;
    let (stem, ext) = (stem.to_lowercase(), ext.to_lowercase());
    let scale = |file: &str| -> Option<u32> {
        let lower = file.to_lowercase();
        let qualifiers = lower
            .strip_prefix(&stem)?
            .strip_suffix(&ext)?
            .strip_prefix('.')?
            .strip_suffix('.')
            .unwrap_or("");
        if qualifiers.contains("contrast") {
            return None;
        }
        // The file itself sorts above every variant.
        if qualifiers.is_empty() {
            return Some(u32::MAX);
        }
        Some(
            qualifiers
                .split(['.', '_'])
                .find_map(|q| q.strip_prefix("scale-")?.parse().ok())
                .unwrap_or(100),
        )
    };
    files
        .into_iter()
        .filter_map(|f| Some((scale(f)?, f)))
        .max_by_key(|&(s, _)| s)
        .map(|(_, f)| f)
}

#[cfg(windows)]
pub use native::*;

#[cfg(windows)]
mod native {
    use std::ffi::c_void;
    use std::path::{Path, PathBuf};

    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, DIB_RGB_COLORS, DeleteObject, GetDC,
        GetDIBits, GetObjectW, ReleaseDC,
    };
    use windows_sys::Win32::Storage::FileSystem::{
        GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
    };
    use windows_sys::Win32::Storage::Packaging::Appx::{
        GetPackageFamilyName, GetPackageFullName, GetPackagePathByFullName,
    };
    use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
    use windows_sys::Win32::UI::Shell::{SHDefExtractIconW, SHLoadIndirectString};
    use windows_sys::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};

    use super::{manifest_properties, pick_logo, program_name, resource_source};

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain([0]).collect()
    }

    /// The program at `path`'s name; see [`program_name`].
    pub fn exe_name(path: &str) -> String {
        let info = version_info(path);
        let get = |key| info.as_deref().and_then(|i| version_string(i, key));
        program_name(
            path,
            get("FileDescription").as_deref(),
            get("ProductName").as_deref(),
        )
    }

    /// The version info block, in `u32`s so the `u16` strings in it are aligned.
    fn version_info(path: &str) -> Option<Vec<u32>> {
        let name = wide(path);
        // SAFETY: `name` ends in NUL; the buffer holds the size the first call gave.
        let size = unsafe { GetFileVersionInfoSizeW(name.as_ptr(), std::ptr::null_mut()) };
        if size == 0 {
            return None;
        }
        let mut info = vec![0u32; (size as usize).div_ceil(4)];
        let ok = unsafe { GetFileVersionInfoW(name.as_ptr(), 0, size, info.as_mut_ptr().cast()) };
        (ok != 0).then_some(info)
    }

    /// `key` in the version info's first language, else US English.
    fn version_string(info: &[u32], key: &str) -> Option<String> {
        let query = |sub: &str| -> Option<(*const c_void, u32)> {
            let sub = wide(sub);
            let (mut ptr, mut len) = (std::ptr::null_mut(), 0u32);
            // SAFETY: `info` is a version info block; the pointer returned points into it.
            let ok =
                unsafe { VerQueryValueW(info.as_ptr().cast(), sub.as_ptr(), &mut ptr, &mut len) };
            (ok != 0 && !ptr.is_null() && len > 0).then_some((ptr.cast_const(), len))
        };
        let mut languages = vec![(0x0409u16, 0x04b0u16)];
        if let Some((ptr, len)) = query(r"\VarFileInfo\Translation") {
            // SAFETY: the block holds `len` bytes of (language, code page) pairs.
            let pairs = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), len as usize / 2) };
            languages.splice(0..0, pairs.as_chunks().0.iter().map(|&[l, c]| (l, c)));
        }
        languages.into_iter().find_map(|(lang, cp)| {
            let (ptr, len) = query(&format!(r"\StringFileInfo\{lang:04x}{cp:04x}\{key}"))?;
            // SAFETY: a string value of `len` UTF-16 units, its NUL included.
            let units = unsafe { std::slice::from_raw_parts(ptr.cast::<u16>(), len as usize) };
            let units = units.split(|&c| c == 0).next().unwrap_or_default();
            Some(String::from_utf16_lossy(units))
        })
    }

    /// The Store package of process `pid`, as (family name, full name); None for any other
    /// process and one this user can't open.
    pub fn package_of(pid: u32) -> Option<(String, String)> {
        // SAFETY: a handle only for querying, closed below.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return None;
        }
        let read = |f: unsafe extern "system" fn(HANDLE, *mut u32, *mut u16) -> u32| {
            let mut buf = [0u16; 256];
            let mut len = buf.len() as u32;
            // SAFETY: `buf` holds `len` units; on success `len` counts them with the NUL.
            let err = unsafe { f(process, &mut len, buf.as_mut_ptr()) };
            (err == 0).then(|| String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1)]))
        };
        let package = read(GetPackageFamilyName).zip(read(GetPackageFullName));
        // SAFETY: opened above.
        unsafe { CloseHandle(process) };
        package
    }

    /// A Store package's name and logo file.
    pub fn package_name(full_name: &str) -> (Option<String>, Option<PathBuf>) {
        let Some(root) = package_path(full_name) else {
            return (None, None);
        };
        let Ok(xml) = std::fs::read_to_string(root.join("AppxManifest.xml")) else {
            return (None, None);
        };
        let (display, logo) = manifest_properties(&xml);
        let identity = full_name.split('_').next().unwrap_or(full_name);
        let name = display.and_then(|d| match resource_source(&d, full_name, identity) {
            Some(source) => load_indirect(&source),
            None => Some(d),
        });
        (name, logo.and_then(|l| logo_file(&root, &l)))
    }

    fn package_path(full_name: &str) -> Option<PathBuf> {
        let name = wide(full_name);
        let mut buf = vec![0u16; 1024];
        let mut len = buf.len() as u32;
        // SAFETY: `buf` holds `len` units.
        let err = unsafe { GetPackagePathByFullName(name.as_ptr(), &mut len, buf.as_mut_ptr()) };
        (err == 0).then(|| {
            PathBuf::from(String::from_utf16_lossy(
                &buf[..(len as usize).saturating_sub(1)],
            ))
        })
    }

    fn load_indirect(source: &str) -> Option<String> {
        let source = wide(source);
        let mut buf = vec![0u16; 512];
        // SAFETY: `source` ends in NUL; `buf` holds the count given.
        let hr = unsafe {
            SHLoadIndirectString(
                source.as_ptr(),
                buf.as_mut_ptr(),
                buf.len() as u32,
                std::ptr::null_mut(),
            )
        };
        let text = buf.split(|&c| c == 0).next().unwrap_or_default();
        (hr >= 0 && !text.is_empty()).then(|| String::from_utf16_lossy(text))
    }

    /// The file for a manifest's logo (`Assets\StoreLogo.png`), whose scale variants replace it.
    fn logo_file(root: &Path, logo: &str) -> Option<PathBuf> {
        let logo = root.join(logo.replace('/', "\\"));
        let dir = logo.parent()?;
        let wanted = logo.file_name()?.to_str()?;
        let files: Vec<String> = std::fs::read_dir(dir)
            .ok()?
            .filter_map(|e| e.ok()?.file_name().into_string().ok())
            .collect();
        let file = pick_logo(wanted, files.iter().map(String::as_str))?;
        Some(dir.join(file))
    }

    /// The icon in the program at `path`, `px` square, as straight RGBA rows; None where it has
    /// none.
    pub fn exe_icon(path: &str, px: u32) -> Option<(u32, u32, Vec<u8>)> {
        let name = wide(path);
        let mut icon: HICON = std::ptr::null_mut();
        // SAFETY: `name` ends in NUL; one icon is written to `icon`. The size's low word asks
        // for the large icon at `px`.
        let hr =
            unsafe { SHDefExtractIconW(name.as_ptr(), 0, 0, &mut icon, std::ptr::null_mut(), px) };
        if hr != 0 || icon.is_null() {
            return None;
        }
        let pixels = icon_pixels(icon);
        // SAFETY: the icon was extracted above and isn't used after.
        unsafe { DestroyIcon(icon) };
        pixels
    }

    fn icon_pixels(icon: HICON) -> Option<(u32, u32, Vec<u8>)> {
        // SAFETY: zeroed is a valid ICONINFO; GetIconInfo makes two bitmaps the caller deletes.
        let mut info: ICONINFO = unsafe { std::mem::zeroed() };
        if unsafe { GetIconInfo(icon, &mut info) } == 0 {
            return None;
        }
        let color = bitmap_bgra(info.hbmColor);
        let mask = bitmap_bgra(info.hbmMask);
        unsafe {
            DeleteObject(info.hbmColor);
            DeleteObject(info.hbmMask);
        }
        let (w, h, mut bgra) = color?;
        // Icons without alpha take it from their mask: black in the mask is opaque.
        let (pixels, _) = bgra.as_chunks_mut::<4>();
        if pixels.iter().all(|p| p[3] == 0) {
            // Opaque where the mask can't be read.
            let mask = mask.map_or(Vec::new(), |(_, _, m)| m);
            let (mask, _) = mask.as_chunks::<4>();
            for (i, p) in pixels.iter_mut().enumerate() {
                p[3] = if mask.get(i).is_some_and(|m| m[0] != 0) {
                    0
                } else {
                    255
                };
            }
        }
        for p in pixels {
            p.swap(0, 2);
        }
        Some((w, h, bgra))
    }

    /// A bitmap's pixels as top-down 32-bit BGRA.
    fn bitmap_bgra(
        bitmap: windows_sys::Win32::Graphics::Gdi::HBITMAP,
    ) -> Option<(u32, u32, Vec<u8>)> {
        if bitmap.is_null() {
            return None;
        }
        // SAFETY: zeroed is a valid BITMAP for GetObjectW to fill.
        let mut bm: BITMAP = unsafe { std::mem::zeroed() };
        let ok = unsafe { GetObjectW(bitmap, size_of::<BITMAP>() as i32, (&raw mut bm).cast()) };
        if ok == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
            return None;
        }
        let (w, h) = (bm.bmWidth as u32, bm.bmHeight as u32);
        // SAFETY: zeroed is a valid BITMAPINFO; the header asks for top-down 32-bit rows.
        let mut bmi: BITMAPINFO = unsafe { std::mem::zeroed() };
        bmi.bmiHeader = BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB,
            ..unsafe { std::mem::zeroed() }
        };
        let mut pixels = vec![0u8; (w * h * 4) as usize];
        // SAFETY: the screen DC is released below; `pixels` holds `h` rows of `w` 32-bit pixels.
        let dc = unsafe { GetDC(std::ptr::null_mut()) };
        let lines = unsafe {
            GetDIBits(
                dc,
                bitmap,
                0,
                h,
                pixels.as_mut_ptr().cast(),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        };
        unsafe { ReleaseDC(std::ptr::null_mut(), dc) };
        (lines == h as i32).then_some((w, h, pixels))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_programs_and_services() {
        let code = r"C:\Users\Seb\AppData\Local\Programs\Microsoft VS Code\Code.exe";
        assert_eq!(
            program_name(code, Some("Visual Studio Code"), None),
            "Visual Studio Code"
        );
        assert_eq!(program_name(code, Some(" "), Some("VS Code")), "VS Code");
        assert_eq!(program_name(r"C:\WSL\vmmemWSL", None, None), "vmmemWSL");
        assert_eq!(program_name("notepad.exe", None, None), "notepad");
        assert_eq!(
            service_name("cbdhsvc_d322a", "Clipboard User Service_d322a"),
            "Clipboard User Service"
        );
        assert_eq!(service_name("wuauserv", "Windows Update"), "Windows Update");
        assert_eq!(service_name("Foo_Bar", ""), "Foo_Bar");
        assert_eq!(more_services(1), None);
        assert_eq!(more_services(3).as_deref(), Some("+2 services"));
    }

    #[test]
    fn reads_a_package_manifest() {
        let xml = r#"<?xml version="1.0" encoding="utf-8"?>
<Package xmlns="http://schemas.microsoft.com/appx/manifest/foundation/windows10">
  <Identity Name="MSTeams" Publisher="CN=Microsoft" Version="25290.205.4069.4894" />
  <Properties>
    <DisplayName>ms-resource:AppName</DisplayName>
    <PublisherDisplayName>Microsoft Corporation</PublisherDisplayName>
    <Logo>Assets\StoreLogo.png</Logo>
  </Properties>
  <Applications><Application Id="MSTeams"><uap:VisualElements DisplayName="Teams &amp; more" /></Application></Applications>
</Package>"#;
        let (name, logo) = manifest_properties(xml);
        assert_eq!(name.as_deref(), Some("ms-resource:AppName"));
        assert_eq!(logo.as_deref(), Some(r"Assets\StoreLogo.png"));

        let full = "MSTeams_25290.205.4069.4894_x64__8wekyb3d8bbwe";
        assert_eq!(
            resource_source("ms-resource:AppName", full, "MSTeams").as_deref(),
            Some(
                "@{MSTeams_25290.205.4069.4894_x64__8wekyb3d8bbwe?ms-resource://MSTeams/resources/AppName}"
            )
        );
        assert_eq!(
            resource_source("ms-resource:/Strings/Title", full, "MSTeams").unwrap(),
            format!("@{{{full}?ms-resource://MSTeams/Strings/Title}}")
        );
        assert_eq!(
            resource_source("ms-resource:Start/PkgDisplayName", full, "MSTeams").unwrap(),
            format!("@{{{full}?ms-resource://MSTeams/Start/PkgDisplayName}}")
        );
        assert_eq!(resource_source("WhatsApp", full, "MSTeams"), None);
    }

    #[test]
    fn picks_the_largest_logo() {
        let files = [
            "StoreLogo.scale-100.png",
            "StoreLogo.scale-200.png",
            "StoreLogo.scale-400_contrast-black.png",
            "StoreLogoWide.scale-400.png",
            "Square44x44Logo.png",
        ];
        assert_eq!(
            pick_logo("StoreLogo.png", files),
            Some("StoreLogo.scale-200.png")
        );
        assert_eq!(
            pick_logo(
                "storelogo.png",
                ["StoreLogo.png", "StoreLogo.scale-400.png"]
            ),
            Some("StoreLogo.png")
        );
        assert_eq!(pick_logo("Other.png", files), None);
    }
}
