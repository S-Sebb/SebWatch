//! The chosen theme, language, table order, window size, update check, bars card page, Disk page
//! drive, and global shortcut, kept in `sebwatch/settings` in the user's settings folder
//! (`$XDG_CONFIG_HOME`, `%APPDATA%`) as `theme=<name>`, `language=<system|en|zh-CN>`,
//! `sort=<column>[ ascending]`, `size=<width>x<height>` (logical pixels), `update-check=off`,
//! `page=<ram|gpu|disk>`, `drive=<mount point>`, `shortcut=<keys>` (`Win+Esc`) and
//! `use-shortcut=off` lines.

use std::path::PathBuf;

use crate::model::{Column, Sort};
use crate::{LanguageChoice, ThemeChoice};

fn path() -> Option<PathBuf> {
    Some(
        crate::platform::files::config_dir()?
            .join("sebwatch")
            .join("settings"),
    )
}

const THEMES: [(ThemeChoice, &str); 4] = [
    (ThemeChoice::System, "system"),
    (ThemeChoice::Light, "light"),
    (ThemeChoice::Dark, "dark"),
    (ThemeChoice::Sebchat, "sebchat"),
];

const LANGUAGES: [(LanguageChoice, &str); 3] = [
    (LanguageChoice::System, "system"),
    (LanguageChoice::English, "en"),
    (LanguageChoice::ZhCn, "zh-CN"),
];

const COLUMNS: [(Column, &str); 10] = [
    (Column::Ram, "ram"),
    (Column::Swap, "swap"),
    (Column::Cache, "cache"),
    (Column::Cpu, "cpu"),
    (Column::Disk, "disk"),
    (Column::Download, "download"),
    (Column::Upload, "upload"),
    (Column::Igpu, "igpu"),
    (Column::Gpu, "gpu"),
    (Column::Vram, "vram"),
];

fn read() -> String {
    path()
        .and_then(|p| std::fs::read_to_string(p).ok())
        .unwrap_or_default()
}

fn get<'a>(text: &'a str, key: &str) -> &'a str {
    text.lines()
        .find_map(|line| line.trim().strip_prefix(key)?.strip_prefix('='))
        .unwrap_or_default()
        .trim()
}

/// The text with `key` set to `value`, other lines kept.
fn set(text: &str, key: &str, value: &str) -> String {
    let mut out: String = text
        .lines()
        .filter(|line| !line.trim().starts_with(&format!("{key}=")))
        .map(|line| format!("{line}\n"))
        .collect();
    out.push_str(&format!("{key}={value}\n"));
    out
}

fn save(key: &str, value: &str) {
    let Some(path) = path() else { return };
    let saved = path
        .parent()
        .map_or(Ok(()), std::fs::create_dir_all)
        .and_then(|()| std::fs::write(&path, set(&read(), key, value)));
    if let Err(error) = saved {
        eprintln!(
            "sebwatch: could not save the {key} to {}: {error}",
            path.display()
        );
    }
}

fn parse_theme(text: &str) -> ThemeChoice {
    let name = get(text, "theme");
    THEMES
        .iter()
        .find(|(_, n)| *n == name)
        .map_or(ThemeChoice::System, |(choice, _)| *choice)
}

fn format_theme(choice: ThemeChoice) -> &'static str {
    THEMES
        .iter()
        .find(|(c, _)| *c == choice)
        .map_or("system", |(_, n)| n)
}

fn parse_language(text: &str) -> LanguageChoice {
    let name = get(text, "language");
    LANGUAGES
        .iter()
        .find(|(_, n)| *n == name)
        .map_or(LanguageChoice::System, |(choice, _)| *choice)
}

fn format_language(choice: LanguageChoice) -> &'static str {
    LANGUAGES
        .iter()
        .find(|(c, _)| *c == choice)
        .map_or("system", |(_, n)| n)
}

/// RAM, largest first, when nothing is saved yet.
fn parse_sort(text: &str) -> Sort {
    let mut words = get(text, "sort").split_whitespace();
    let name = words.next().unwrap_or_default();
    match COLUMNS.iter().find(|(_, n)| *n == name) {
        Some((column, _)) => Sort {
            column: *column,
            ascending: words.next() == Some("ascending"),
        },
        None => Sort::default(),
    }
}

fn format_sort(sort: Sort) -> String {
    let name = COLUMNS
        .iter()
        .find(|(c, _)| *c == sort.column)
        .map_or("ram", |(_, n)| n);
    if sort.ascending {
        format!("{name} ascending")
    } else {
        name.into()
    }
}

/// None when nothing is saved yet. The window keeps its own minimum size.
fn parse_size(text: &str) -> Option<(f32, f32)> {
    let (width, height) = get(text, "size").split_once('x')?;
    Some((width.parse().ok()?, height.parse().ok()?))
}

fn format_size((width, height): (f32, f32)) -> String {
    format!("{}x{}", width.round(), height.round())
}

pub fn size() -> Option<(f32, f32)> {
    parse_size(&read())
}

pub fn save_size(size: (f32, f32)) {
    save("size", &format_size(size));
}

/// System when nothing is saved yet.
pub fn theme() -> ThemeChoice {
    parse_theme(&read())
}

/// Whether the user has explicitly saved a `theme=` setting.
pub fn has_saved_theme() -> bool {
    !get(&read(), "theme").is_empty()
}

pub fn save_theme(choice: ThemeChoice) {
    save("theme", format_theme(choice));
}

/// System when nothing is saved yet.
pub fn language() -> LanguageChoice {
    parse_language(&read())
}

/// Whether the user has explicitly saved a `language=` setting.
pub fn has_saved_language() -> bool {
    !get(&read(), "language").is_empty()
}

pub fn save_language(choice: LanguageChoice) {
    save("language", format_language(choice));
}

pub fn sort() -> Sort {
    parse_sort(&read())
}

pub fn save_sort(sort: Sort) {
    save("sort", &format_sort(sort));
}

/// On unless turned off.
fn parse_update_check(text: &str) -> bool {
    get(text, "update-check") != "off"
}

fn parse_shortcut(text: &str) -> Option<String> {
    Some(get(text, "shortcut").to_string()).filter(|keys| !keys.is_empty())
}

/// The global shortcut's keys as the menu names them; None when nothing is saved yet.
pub fn shortcut() -> Option<String> {
    parse_shortcut(&read())
}

pub fn save_shortcut(keys: &str) {
    save("shortcut", keys);
}

fn parse_shortcut_on_saved(text: &str) -> Option<bool> {
    match get(text, "use-shortcut") {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

/// Explicitly saved shortcut toggle (`use-shortcut=on|off`), or None when unset.
pub fn shortcut_on_saved() -> Option<bool> {
    parse_shortcut_on_saved(&read())
}

/// On unless turned off.
#[cfg(windows)]
pub fn shortcut_on() -> bool {
    parse_shortcut_on_saved(&read()).unwrap_or(true)
}

pub fn save_shortcut_on(on: bool) {
    save("use-shortcut", if on { "on" } else { "off" });
}

/// Whether SebWatch checks for updates on its own.
pub fn update_check() -> bool {
    parse_update_check(&read())
}

pub fn save_update_check(on: bool) {
    save("update-check", if on { "on" } else { "off" });
}

const PAGES: [&str; 3] = ["ram", "gpu", "disk"];

/// The bars card's page, 0 for RAM, as the window numbers them; RAM when nothing is saved yet.
fn parse_page(text: &str) -> i32 {
    let name = get(text, "page");
    PAGES.iter().position(|p| *p == name).unwrap_or(0) as i32
}

pub fn page() -> i32 {
    parse_page(&read())
}

pub fn save_page(page: i32) {
    if let Some(name) = PAGES.get(page as usize) {
        save("page", name);
    }
}

/// The Disk page's drive, by mount point; None when nothing is saved yet.
pub fn drive() -> Option<PathBuf> {
    Some(get(&read(), "drive"))
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

pub fn save_drive(path: &std::path::Path) {
    save("drive", &path.display().to_string());
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_round_trips_and_defaults_to_system() {
        for (choice, _) in THEMES {
            assert_eq!(parse_theme(&set("", "theme", format_theme(choice))), choice);
        }
        assert_eq!(parse_theme(""), ThemeChoice::System);
        assert_eq!(parse_theme("theme=neon\n"), ThemeChoice::System);
    }

    #[test]
    fn language_round_trips_and_defaults_to_system() {
        for (choice, expected_value) in LANGUAGES {
            let text = set("theme=dark\n", "language", format_language(choice));
            assert_eq!(get(&text, "language"), expected_value);
            assert_eq!(parse_language(&text), choice);
            assert_eq!(parse_theme(&text), ThemeChoice::Dark);
        }
        assert_eq!(parse_language(""), LanguageChoice::System);
        assert_eq!(parse_language("theme=dark\n"), LanguageChoice::System);
        assert_eq!(parse_language("language=fr-FR\n"), LanguageChoice::System);
    }

    #[test]
    fn sort_round_trips_beside_the_theme() {
        let text = set("theme=dark\n", "sort", "ram");
        for (column, _) in COLUMNS {
            for ascending in [false, true] {
                let sort = Sort { column, ascending };
                let saved = set(&text, "sort", &format_sort(sort));
                assert_eq!(parse_sort(&saved), sort);
                assert_eq!(parse_theme(&saved), ThemeChoice::Dark);
                assert_eq!(saved.lines().count(), 2);
            }
        }
        assert_eq!(parse_sort("theme=dark\n"), Sort::default());
        assert_eq!(parse_sort("sort=pixels\n"), Sort::default());
    }

    #[test]
    fn size_round_trips_beside_the_other_settings() {
        let text = set(
            "theme=dark\nsort=ram\n",
            "size",
            &format_size((1203.4, 911.6)),
        );
        assert_eq!(parse_size(&text), Some((1203.0, 912.0)));
        assert_eq!(parse_theme(&text), ThemeChoice::Dark);
        assert_eq!(text.lines().count(), 3);
        assert_eq!(parse_size(""), None);
        assert_eq!(parse_size("size=wide\n"), None);
    }

    #[test]
    fn update_check_defaults_to_on() {
        assert!(parse_update_check(""));
        assert!(parse_update_check("theme=dark\n"));
        assert!(!parse_update_check(&set(
            "theme=dark\n",
            "update-check",
            "off"
        )));
        assert!(parse_update_check(&set(
            "update-check=off\n",
            "update-check",
            "on"
        )));
    }

    #[test]
    fn page_round_trips_and_defaults_to_ram() {
        for (i, name) in PAGES.iter().enumerate() {
            assert_eq!(parse_page(&set("theme=dark\n", "page", name)), i as i32);
        }
        assert_eq!(parse_page(""), 0);
        assert_eq!(parse_page("page=net\n"), 0);
    }

    #[test]
    fn shortcut_settings_round_trip() {
        assert_eq!(parse_shortcut(""), None);
        assert_eq!(parse_shortcut_on_saved(""), None);
        let text = set("theme=dark\n", "shortcut", "Ctrl+Alt+M");
        assert_eq!(parse_shortcut(&text).as_deref(), Some("Ctrl+Alt+M"));
        let text = set(&text, "use-shortcut", "off");
        assert_eq!(parse_shortcut_on_saved(&text), Some(false));
        let text = set(&text, "use-shortcut", "on");
        assert_eq!(parse_shortcut_on_saved(&text), Some(true));
        assert_eq!(parse_shortcut(&text).as_deref(), Some("Ctrl+Alt+M"));
    }
}
