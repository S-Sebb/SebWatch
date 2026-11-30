//! Icons from the desktop's icon theme: an absolute path as is, else the name looked up in the
//! user's theme (kdeglobals) and the themes it inherits, Breeze, hicolor and pixmaps. Core's
//! generic service icon is never looked up, so it gets the shipped one: themes draw it as a file
//! type (Breeze: a pale box with "!"), not an app.

use std::path::{Path, PathBuf};

use sebwatch_core::model::SERVICE_ICON;
use slint::Image;

/// An icon's size: in device pixels, and the scale of the theme folders that fit it best.
#[derive(Clone, Copy)]
struct Want {
    px: u32,
    scale: u32,
}

/// `icon` at `px` device pixels square for a window at `scale`; None for the shipped generic one.
pub fn find(icon: &str, px: u32, scale: f32) -> Option<Image> {
    let want = Want {
        px,
        scale: scale.ceil().max(1.0) as u32,
    };
    crate::icons::load(&path(icon, want)?, px)
}

/// The file for `icon` at the wanted size.
fn path(icon: &str, want: Want) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let data_home =
        std::env::var_os("XDG_DATA_HOME").map_or(home.join(".local/share"), PathBuf::from);
    let data_dirs = std::env::var("XDG_DATA_DIRS").unwrap_or("/usr/local/share:/usr/share".into());
    let mut bases = vec![home.join(".icons"), data_home.join("icons")];
    bases.extend(data_dirs.split(':').map(|d| Path::new(d).join("icons")));

    lookup(icon, want, &bases, &themes(user_theme(&home), &bases))
}

/// The themes to look in, in order: the user's, those it inherits, Breeze, then hicolor. As in
/// KDE, hicolor comes last even when a theme inherits it, so it doesn't shadow Breeze or a theme
/// inherited after it.
fn themes(user: Option<String>, bases: &[PathBuf]) -> Vec<String> {
    let mut themes = Vec::new();
    if let Some(theme) = user {
        inherited(&theme, bases, &mut themes);
    }
    for theme in ["breeze", "hicolor"] {
        if !themes.iter().any(|t| t == theme) {
            themes.push(theme.into());
        }
    }
    themes
}

/// `theme` and the themes its `index.theme` inherits, depth first, each once, but not hicolor.
fn inherited(theme: &str, bases: &[PathBuf], themes: &mut Vec<String>) {
    if theme == "hicolor" || themes.iter().any(|t| t == theme) {
        return;
    }
    themes.push(theme.into());
    let index = bases
        .iter()
        .find_map(|base| std::fs::read_to_string(base.join(theme).join("index.theme")).ok());
    let parents = index.as_deref().and_then(|text| {
        text.lines()
            .find_map(|line| line.strip_prefix("Inherits="))
            .map(str::to_string)
    });
    for parent in parents.iter().flat_map(|p| p.split(',')).map(str::trim) {
        if !parent.is_empty() {
            inherited(parent, bases, themes);
        }
    }
}

/// `icon` at the wanted size in the themes under the bases, in order, then in pixmaps; `None` for
/// core's service icon, so an app without an icon of its own gets the shipped one.
fn lookup(icon: &str, want: Want, bases: &[PathBuf], themes: &[String]) -> Option<PathBuf> {
    if icon == SERVICE_ICON {
        return None;
    }
    if icon.starts_with('/') {
        return Some(PathBuf::from(icon)).filter(|p| usable(p));
    }
    for theme in themes {
        for base in bases {
            if let Some(path) = in_theme(&base.join(theme), icon, want) {
                return Some(path);
            }
        }
    }
    ["svg", "png"]
        .iter()
        .map(|ext| Path::new("/usr/share/pixmaps").join(format!("{icon}.{ext}")))
        .find(|p| p.exists())
}

/// `[Icons] Theme=` in kdeglobals.
fn user_theme(home: &Path) -> Option<String> {
    let text = std::fs::read_to_string(home.join(".config/kdeglobals")).ok()?;
    let section = text.split("\n[").find(|s| s.starts_with("Icons]"))?;
    section
        .lines()
        .find_map(|line| line.strip_prefix("Theme="))
        .map(str::to_string)
}

/// The icon in a theme laid out as size/category or category/size, as KDE would draw it at the
/// wanted size: one from an `apps` folder first, then one from a folder of the wanted scale
/// (`48x48@2x`), then scalable, then the smallest bitmap at least the wanted device pixels, then
/// the largest smaller one.
fn in_theme(theme: &Path, icon: &str, want: Want) -> Option<PathBuf> {
    let mut best: Option<((bool, bool, i64), PathBuf)> = None;
    for outer in std::fs::read_dir(theme).ok()?.flatten() {
        for inner in std::fs::read_dir(outer.path())
            .into_iter()
            .flatten()
            .flatten()
        {
            for ext in ["svg", "png"] {
                let path = inner.path().join(format!("{icon}.{ext}"));
                if !usable(&path) {
                    continue;
                }
                let apps = path.components().any(|c| c.as_os_str() == "apps");
                let (size, scale) = size_of(path.strip_prefix(theme).unwrap_or(&path));
                let px = i64::from(size * scale);
                let fit = if ext == "svg" {
                    i64::MAX
                } else if px >= i64::from(want.px) {
                    i64::MAX / 2 - px
                } else {
                    px
                };
                let rank = (apps, scale == want.scale, fit);
                if best.as_ref().is_none_or(|(r, _)| rank > *r) {
                    best = Some((rank, path));
                }
            }
        }
    }
    best.map(|(_, path)| path)
}

/// Whether the file draws a full-colour icon. Not so: missing files; symbolic SVGs, drawn in the
/// desktop's text colour (e.g. Fluent-dark's white `utilities-terminal`, invisible on a light
/// background); SVGs with embedded bitmaps, which Slint's SVG renderer leaves out (Fluent's Steam).
fn usable(path: &Path) -> bool {
    if path.extension().is_none_or(|e| e != "svg") {
        return path.exists();
    }
    std::fs::read_to_string(path).is_ok_and(|svg| {
        !["ColorScheme-Text", "currentColor", "<image"]
            .iter()
            .any(|mark| svg.contains(mark))
    })
}

/// The size and scale from folders such as `48x48`, `48`, `48@2x` or `scalable@2x`: size 0 if
/// none, scale 1 if none.
fn size_of(path: &Path) -> (u32, u32) {
    let mut found = (0, 1);
    for name in path.components().filter_map(|c| c.as_os_str().to_str()) {
        let (size, scale) = name.split_once('@').unwrap_or((name, "1x"));
        if let Some(scale) = scale.strip_suffix('x').and_then(|s| s.parse().ok()) {
            found.1 = found.1.max(scale);
        }
        if let Some(size) = size.split('x').next().and_then(|s| s.parse().ok()) {
            found.0 = found.0.max(size);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The row's icon on a 1× screen.
    const ONE_X: Want = Want { px: 22, scale: 1 };

    #[test]
    fn prefers_a_full_colour_app_icon() {
        let theme = std::env::temp_dir().join(format!("sebwatch-icons-{}", std::process::id()));
        let write = |path: &str, svg: &str| {
            let path = theme.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, svg).unwrap();
        };
        let symbolic = r#"<svg><path class="ColorScheme-Text" style="fill:currentColor"/></svg>"#;
        let embedded = r#"<svg><image href="data:image/png;base64,AAAA"/></svg>"#;
        write("16/actions/term.svg", "<svg/>");
        write("scalable/apps/term.svg", "<svg/>");
        write("scalable/apps/dark.svg", symbolic);
        write("scalable/apps/game.svg", embedded);
        assert_eq!(
            in_theme(&theme, "term", ONE_X),
            Some(theme.join("scalable/apps/term.svg"))
        );
        assert_eq!(in_theme(&theme, "dark", ONE_X), None);
        assert_eq!(in_theme(&theme, "game", ONE_X), None);
        std::fs::remove_dir_all(&theme).unwrap();
    }

    #[test]
    fn takes_the_bitmap_kde_would_draw_at_the_rows_size() {
        // Steam's hicolor PNGs, and a 16 px one for 2× screens.
        let theme = std::env::temp_dir().join(format!("sebwatch-sizes-{}", std::process::id()));
        let write = |dirs: &[&str]| {
            let _ = std::fs::remove_dir_all(&theme);
            for dir in dirs {
                let path = theme.join(dir).join("apps/steam.png");
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(path, "").unwrap();
            }
        };
        let found = |px, scale| in_theme(&theme, "steam", Want { px, scale }).unwrap();
        write(&["16x16", "24x24", "256x256"]);
        // The smallest at least as large; the largest when all are smaller.
        assert_eq!(found(22, 1), theme.join("24x24/apps/steam.png"));
        assert_eq!(found(44, 2), theme.join("256x256/apps/steam.png"));
        assert_eq!(found(512, 1), theme.join("256x256/apps/steam.png"));
        // A folder of the screen's scale first, then unscaled ones.
        write(&["16x16@2x", "48x48"]);
        assert_eq!(found(22, 1), theme.join("48x48/apps/steam.png"));
        assert_eq!(found(44, 2), theme.join("16x16@2x/apps/steam.png"));
        std::fs::remove_dir_all(&theme).unwrap();
    }

    #[test]
    fn hicolor_comes_after_the_inherited_themes_and_breeze() {
        let base = std::env::temp_dir().join(format!("sebwatch-themes-{}", std::process::id()));
        let write = |path: &str, text: &str| {
            let path = base.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        };
        write(
            "Fluent-dark/index.theme",
            "[Icon Theme]\nInherits=hicolor, Adwaita,\n",
        );
        write("Adwaita/scalable/apps/term.svg", "<svg/>");
        write("hicolor/scalable/apps/term.svg", "<svg/>");
        let bases = [base.clone()];
        let themes = themes(Some("Fluent-dark".into()), &bases);
        let found = lookup("term", ONE_X, &bases, &themes);
        std::fs::remove_dir_all(&base).unwrap();
        assert_eq!(themes, ["Fluent-dark", "Adwaita", "breeze", "hicolor"]);
        assert_eq!(found, Some(base.join("Adwaita/scalable/apps/term.svg")));
    }

    #[test]
    fn an_app_without_its_own_icon_gets_the_shipped_one() {
        // Breeze has the service icon, but as a file type: a pale box with "!".
        let base = std::env::temp_dir().join(format!("sebwatch-service-{}", std::process::id()));
        let file = base.join("breeze/mimetypes/32/application-x-executable.svg");
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, "<svg/>").unwrap();
        let found = lookup(
            SERVICE_ICON,
            ONE_X,
            std::slice::from_ref(&base),
            &["breeze".into()],
        );
        std::fs::remove_dir_all(&base).unwrap();
        assert_eq!(found, None);
    }
}
