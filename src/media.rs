//! Decode photos and bounded sticker animations away from the UI thread.

use std::io::Cursor;

use image::{
    AnimationDecoder, DynamicImage, ImageDecoder, ImageFormat, ImageReader, Limits, RgbaImage,
};

pub const MAX_BYTES: u64 = 16 * 1024 * 1024;
pub const FILE_LIMIT: u64 = 64 * 1024 * 1024;

#[derive(Debug)]
pub struct FileData {
    pub kind: crate::model::Kind,
    pub bytes: Vec<u8>,
}

const MAX_PIXELS: u64 = 20_000_000;

pub struct Preview {
    /// GPUI expects blue and red swapped, including on transparent pixels.
    pub frames: Vec<image::Frame>,
    pub thumbnail: bool,
}

impl std::fmt::Debug for Preview {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Preview")
            .field("frames", &self.frames.len())
            .finish()
    }
}

impl Preview {
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        if bytes.len() as u64 > MAX_BYTES {
            return None;
        }
        if image::guess_format(bytes).ok()? == ImageFormat::WebP {
            let decoder = image::codecs::webp::WebPDecoder::new(Cursor::new(bytes)).ok()?;
            if decoder.has_animation() && decoder.dimensions().0.max(decoder.dimensions().1) <= 512
            {
                let mut frames = Vec::new();
                let mut budget = 24 * 1024 * 1024;
                for frame in decoder.into_frames().take(120) {
                    let frame = frame.ok()?;
                    let min = image::Delay::from_numer_denom_ms(20, 1);
                    let delay = if frame.delay() < min {
                        min
                    } else {
                        frame.delay()
                    };
                    let mut pixels = image::imageops::thumbnail(
                        frame.buffer(),
                        frame.buffer().width().div_ceil(2),
                        frame.buffer().height().div_ceil(2),
                    );
                    if pixels.len() > budget {
                        break;
                    }
                    budget -= pixels.len();
                    for p in pixels.pixels_mut() {
                        p.0.swap(0, 2);
                    }
                    frames.push(image::Frame::from_parts(pixels, 0, 0, delay));
                }
                return (!frames.is_empty()).then_some(Self {
                    frames,
                    thumbnail: false,
                });
            }
        }
        decode(bytes).map(|pixels| Self::new(pixels, false))
    }

    pub fn new(mut pixels: RgbaImage, thumbnail: bool) -> Self {
        for pixel in pixels.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        Self {
            frames: vec![image::Frame::new(pixels)],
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

#[derive(Debug)]
pub struct Attachment {
    pub payload: Payload,
    pub bytes: Vec<u8>,
}

#[derive(Debug)]
pub enum Payload {
    Photo {
        width: u32,
        height: u32,
        thumbnail: Vec<u8>,
    },
    Sticker {
        animated: bool,
    },
    Document(String),
    Video,
    Voice {
        seconds: u32,
        waveform: Vec<u8>,
    },
}
