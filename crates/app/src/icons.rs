//! App icons: the file the platform finds for an icon's name (`platform::icons`), else a generic
//! app icon shipped in the app. A bitmap is taken at the size the row shows in device pixels, as
//! Plasma does, and shrunk to it by averaging: the renderer samples it bilinearly without
//! mipmaps, so a 256 px icon drawn at 22 px looks harsh. Loaded once per name and scale.

use std::collections::HashMap;
use std::path::Path;

use slint::{Image, Rgba8Pixel, SharedPixelBuffer};

/// The row's icon size in logical pixels (`main.slint`).
const ROW_ICON: f32 = 22.0;

pub struct Icons {
    loaded: HashMap<String, Image>,
    /// The window's scale factor.
    scale: f32,
}

impl Default for Icons {
    fn default() -> Self {
        Icons {
            loaded: HashMap::new(),
            scale: 1.0,
        }
    }
}

/// An icon's size: in device pixels, and the scale of the theme folders that fit it best.
#[derive(Clone, Copy)]
pub struct Want {
    pub px: u32,
    #[cfg_attr(
        not(target_os = "linux"),
        expect(dead_code, reason = "for icon themes, Linux's")
    )]
    pub scale: u32,
}

impl Icons {
    /// Follows the window's scale factor, loading the icons again when it changes; whether it did.
    pub fn scale(&mut self, scale_factor: f32) -> bool {
        let changed = scale_factor != self.scale;
        if changed {
            self.scale = scale_factor;
            self.loaded.clear();
        }
        changed
    }

    pub fn get(&mut self, icon: &str) -> Image {
        let want = Want {
            px: (ROW_ICON * self.scale).round() as u32,
            scale: self.scale.ceil().max(1.0) as u32,
        };
        self.loaded
            .entry(icon.to_string())
            .or_insert_with(|| {
                crate::platform::icons::find(icon, want)
                    .and_then(|path| load(&path, want.px))
                    .unwrap_or_else(generic)
            })
            .clone()
    }
}

/// The image at `path`, a bitmap larger than `px` square shrunk to fit it.
fn load(path: &Path, px: u32) -> Option<Image> {
    let image = Image::load_from_path(path).ok()?;
    if path.extension().is_some_and(|e| e == "svg") {
        return Some(image);
    }
    let size = image.size();
    let scale = px as f32 / size.width.max(size.height) as f32;
    if scale >= 1.0 {
        return Some(image);
    }
    let width = ((size.width as f32 * scale).round() as u32).max(1);
    let height = ((size.height as f32 * scale).round() as u32).max(1);
    let pixels = image.to_rgba8_premultiplied()?;
    Some(Image::from_rgba8_premultiplied(shrink(
        &pixels, width, height,
    )))
}

/// `pixels` shrunk to `width` × `height`, each pixel the average of the area it covers.
/// Premultiplied, so transparent pixels don't darken the edges.
fn shrink(
    pixels: &SharedPixelBuffer<Rgba8Pixel>,
    width: u32,
    height: u32,
) -> SharedPixelBuffer<Rgba8Pixel> {
    let (src_w, src_h) = (pixels.width() as usize, pixels.height() as usize);
    let src = pixels.as_slice();
    // Rows first, then columns: floats only for the narrowed image.
    let byte = |k: usize| [src[k].r, src[k].g, src[k].b, src[k].a].map(f32::from);
    let wide = average(byte, src_w, src_h, width as usize, 1, src_w);
    let out = average(
        |k| wide[k],
        src_h,
        width as usize,
        height as usize,
        width as usize,
        1,
    );
    let mut buffer = SharedPixelBuffer::new(width, height);
    for (p, [r, g, b, a]) in buffer.make_mut_slice().iter_mut().zip(out) {
        *p = Rgba8Pixel::new(
            r.round() as u8,
            g.round() as u8,
            b.round() as u8,
            a.round() as u8,
        );
    }
    buffer
}

/// Shrinks `lines` lines of `len` values each, read with `src`, to `new_len` values, by area. A
/// line's values are `step` apart and lines `stride` apart; the result keeps the layout with `new_len` in place of
/// `len`.
fn average(
    src: impl Fn(usize) -> [f32; 4],
    len: usize,
    lines: usize,
    new_len: usize,
    step: usize,
    stride: usize,
) -> Vec<[f32; 4]> {
    let ratio = len as f32 / new_len as f32;
    let (out_step, out_stride) = if step == 1 { (1, new_len) } else { (step, 1) };
    let mut out = vec![[0.0; 4]; new_len * lines];
    for line in 0..lines {
        for i in 0..new_len {
            let (start, end) = (i as f32 * ratio, (i + 1) as f32 * ratio);
            let mut sum = [0.0; 4];
            for j in start as usize..(end.ceil() as usize).min(len) {
                let weight = (end.min(j as f32 + 1.0) - start.max(j as f32)).max(0.0);
                let value = src(line * stride + j * step);
                for c in 0..4 {
                    sum[c] += value[c] * weight;
                }
            }
            out[line * out_stride + i * out_step] = sum.map(|v| v / ratio);
        }
    }
    out
}

/// A gear on a grey square, for apps and services without a usable icon.
fn generic() -> Image {
    Image::load_from_svg_data(include_bytes!("../icons/generic-app.svg")).expect("a valid SVG")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shrinks_by_averaging() {
        // 4 × 2: two opaque white pixels, two clear ones, then two opaque black, two clear.
        let white = Rgba8Pixel::new(255, 255, 255, 255);
        let clear = Rgba8Pixel::new(0, 0, 0, 0);
        let black = Rgba8Pixel::new(0, 0, 0, 255);
        let mut pixels = SharedPixelBuffer::new(4, 2);
        pixels
            .make_mut_slice()
            .copy_from_slice(&[white, white, clear, clear, black, black, clear, clear]);
        let shrunk = shrink(&pixels, 2, 1);
        let grey = Rgba8Pixel::new(128, 128, 128, 255);
        assert_eq!(shrunk.as_slice(), [grey, clear]);
    }
}
