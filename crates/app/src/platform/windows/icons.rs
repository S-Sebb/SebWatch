//! App icons on Windows: a program's icon extracted from its file at the size the row draws, or
//! a Store app's logo file. Core's generic service icon gets the shipped one.

use std::path::Path;

use sebwatch_core::windows::naming;
use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// `icon`, a program's or an image file's path, at `px` device pixels square; None for any
/// other.
pub fn find(icon: &str, px: u32, _scale: f32) -> Option<Image> {
    let path = Path::new(icon);
    if !path.is_absolute() {
        return None;
    }
    // A Store logo is an image; any other file is a program, whatever its extension
    // (`steamcommunity_302.cli`).
    let image = path.extension().is_some_and(|e| {
        ["png", "jpg", "jpeg", "svg"]
            .iter()
            .any(|i| e.eq_ignore_ascii_case(i))
    });
    if image {
        return crate::icons::load(path, px);
    }
    let (width, height, rgba) = naming::exe_icon(icon, px)?;
    Some(Image::from_rgba8(
        SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, width, height),
    ))
}
