//! The app icon, for the tray and the window.

use image::{RgbaImage, imageops};

/// The icon at `size` pixels square, or None if it can't be read.
pub fn rgba(size: u32) -> Option<RgbaImage> {
    let icon = image::load_from_memory(include_bytes!("../assets/icon.png")).ok()?;
    Some(imageops::resize(
        &icon.into_rgba8(),
        size,
        size,
        imageops::FilterType::Lanczos3,
    ))
}
