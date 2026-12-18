//! Decode a single still for the thread and the larger photo view.

use std::io::Cursor;

use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage};

pub const MAX_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PIXELS: u64 = 20_000_000;

#[derive(Debug)]
pub struct Preview {
    /// GPUI expects blue and red swapped, including on transparent pixels.
    pub bgra: RgbaImage,
    pub thumbnail: bool,
}

impl Preview {
    pub fn new(mut pixels: RgbaImage, thumbnail: bool) -> Self {
        for pixel in pixels.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Self {
            bgra: pixels,
            thumbnail,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum LoadError {
    Unavailable,
    Retry,
}

/// Only accept the image formats used for photos, stickers and thumbnails.
/// Bound dimensions and decoded bytes independently of the network limit.
pub fn decode(bytes: &[u8]) -> Option<RgbaImage> {
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    let format = image::guess_format(bytes).ok()?;
    if !matches!(
        format,
        ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP
    ) {
        return None;
    }
    let mut reader = ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(MAX_PIXELS * 4);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > MAX_PIXELS || decoder.total_bytes() > MAX_PIXELS * 4 {
        return None;
    }
    let orientation = decoder.orientation().ok()?;
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    if image.width().max(image.height()) > 1280 {
        image = image.thumbnail(1280, 1280);
    }
    Some(image.into_rgba8())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
        let mut bytes = Cursor::new(Vec::new());
        DynamicImage::new_rgba8(width, height)
            .write_to(&mut bytes, format)
            .unwrap();
        bytes.into_inner()
    }

    #[test]
    fn decode_preserves_aspect_ratio_and_sticker_transparency() {
        let photo = decode(&encoded(2560, 128, ImageFormat::Jpeg)).unwrap();
        assert_eq!(photo.dimensions(), (1280, 64));
        let sticker = decode(&encoded(8, 8, ImageFormat::WebP)).unwrap();
        assert_eq!(sticker.get_pixel(0, 0)[3], 0);
    }

    #[test]
    fn rejects_broken_or_oversized_images() {
        assert!(decode(b"broken").is_none());
        assert!(decode(&encoded(8193, 1, ImageFormat::Png)).is_none());
    }
}
