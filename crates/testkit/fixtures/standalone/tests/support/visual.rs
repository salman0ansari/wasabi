//! Exact PNG comparisons for deterministic synthetic screens. Never use live chat captures.
use image::{Rgba, RgbaImage};
use std::path::Path;

/// Compare against a manually selected baseline. Never auto-approve a change.
/// For equal-sized images, write only the changed-pixel mask on failure.
pub fn compare(expected: &Path, actual: &RgbaImage, diff: &Path) -> Result<(), String> {
    let want = image::open(expected)
        .map_err(|e| format!("baseline {}: {e}", expected.display()))?
        .to_rgba8();
    if want.dimensions() != actual.dimensions() {
        return Err(format!(
            "expected {:?}, got {:?}",
            want.dimensions(),
            actual.dimensions()
        ));
    }
    let mut n = 0;
    let mask = RgbaImage::from_fn(actual.width(), actual.height(), |x, y| {
        if actual.get_pixel(x, y) != want.get_pixel(x, y) {
            n += 1;
            Rgba([240, 40, 60, 255])
        } else {
            Rgba([0, 0, 0, 0])
        }
    });
    if n == 0 {
        return Ok(());
    }
    if diff.exists() {
        return Err("choose a new diff path".into());
    }
    mask.save(diff).map_err(|e| e.to_string())?;
    Err(format!("{n} changed pixels, see {}", diff.display()))
}
