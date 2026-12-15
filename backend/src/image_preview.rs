//! Bounded still previews of verified local PNG attachments, not files
//! or URLs. This is synchronous worker-thread work, never an in-frame decode.
//!
//! Only a tightly sized straight-alpha RGBA8 raster and orientation status
//! leave this module. Encoded images, EXIF, text, ICC profiles, filenames and
//! identifiers are not included. Color is represented as decoded samples,
//! not ICC-calibrated. These format/size checks are not a malware guarantee,
//! process sandbox, or total allocator/CPU-time bound.

use std::{fmt, io::Cursor};

use image::{DynamicImage, RgbaImage, metadata::Orientation};

use crate::attachments::{self, AttachmentCache, AttachmentId, Kind};

pub const MAX_PREVIEW_EDGE: u32 = 320;
pub const MAX_SOURCE_EDGE: u32 = 4096;
pub const MAX_SOURCE_PIXELS: u64 = 8 * 1024 * 1024;
const PNG_WORK_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONTAINER_PARTS: usize = 4096;

#[derive(Debug)]
pub enum Error {
    Attachment(attachments::Error),
    ResourceLimit,
    UnsupportedStill,
    UnsupportedJpeg,
    Animation,
    InvalidImage,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Attachment(_) => "Could not verify the local attachment",
            Self::ResourceLimit => "The image exceeds the local preview limits",
            Self::UnsupportedStill => "This PNG variant cannot be previewed",
            Self::UnsupportedJpeg => "JPEG previews are not supported yet",
            Self::Animation => "Animated PNG previews are not supported",
            Self::InvalidImage => "Could not decode a complete still image",
        })
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Attachment(error) => Some(error),
            _ => None,
        }
    }
}

impl From<attachments::Error> for Error {
    fn from(error: attachments::Error) -> Self {
        Self::Attachment(error)
    }
}

type Result<T> = std::result::Result<T, Error>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OrientationStatus {
    Encoded,
    Applied,
    /// Orientation could not be determined from the supplied EXIF fields.
    /// The preview uses the encoded layout, without guessing a rotation.
    Unresolved,
}

#[derive(Clone, PartialEq, Eq)]
pub struct ImagePreview {
    width: u32,
    height: u32,
    rgba: Vec<u8>,
    orientation: OrientationStatus,
}

impl fmt::Debug for ImagePreview {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImagePreview")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("orientation", &self.orientation)
            .finish_non_exhaustive()
    }
}

impl ImagePreview {
    pub fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn rgba(&self) -> &[u8] {
        &self.rgba
    }

    pub fn into_rgba(self) -> Vec<u8> {
        self.rgba
    }

    pub fn orientation(&self) -> OrientationStatus {
        self.orientation
    }
}

/// Decode and reduce a re-verified local PNG. Never upscales or crops.
/// JPEG remains stageable, but preview is deliberately unsupported: the
/// JPEG decoder accepted incomplete entropy data with a forged EOI.
pub fn thumbnail(cache: &AttachmentCache, id: AttachmentId, kind: Kind) -> Result<ImagePreview> {
    thumbnail_with_size(cache, id, kind, None)
}

pub(crate) fn thumbnail_with_size(
    cache: &AttachmentCache,
    id: AttachmentId,
    kind: Kind,
    expected_size: Option<u64>,
) -> Result<ImagePreview> {
    if kind == Kind::Jpeg {
        return Err(Error::UnsupportedJpeg);
    }
    let encoded = cache.read(id, Kind::Png)?;
    if expected_size.is_some_and(|expected| expected != encoded.len() as u64) {
        return Err(attachments::Error::Corrupt.into());
    }
    let decoded = decode_png(&encoded)?;
    drop(encoded);
    decoded.thumbnail()
}

fn check_dimensions(w: u32, h: u32) -> Result<()> {
    if w == 0 || h == 0 {
        return Err(Error::InvalidImage);
    }
    if w > MAX_SOURCE_EDGE || h > MAX_SOURCE_EDGE || u64::from(w) * u64::from(h) > MAX_SOURCE_PIXELS
    {
        return Err(Error::ResourceLimit);
    }
    Ok(())
}

fn buffer(len: usize, max: usize) -> Result<Vec<u8>> {
    if len == 0 || len > max {
        return Err(Error::ResourceLimit);
    }
    let mut data = Vec::new();
    data.try_reserve_exact(len)
        .map_err(|_| Error::ResourceLimit)?;
    data.resize(len, 0);
    Ok(data)
}

#[derive(Clone, Copy)]
enum Layout {
    Gray,
    GrayAlpha,
    Rgb,
    Rgba,
}

impl Layout {
    fn stride(self) -> usize {
        match self {
            Self::Gray => 1,
            Self::GrayAlpha => 2,
            Self::Rgb => 3,
            Self::Rgba => 4,
        }
    }

    fn rgba(self, bytes: &[u8]) -> [u8; 4] {
        match self {
            Self::Gray => [bytes[0], bytes[0], bytes[0], 255],
            Self::GrayAlpha => [bytes[0], bytes[0], bytes[0], bytes[1]],
            Self::Rgb => [bytes[0], bytes[1], bytes[2], 255],
            Self::Rgba => [bytes[0], bytes[1], bytes[2], bytes[3]],
        }
    }
}

struct Decoded {
    width: u32,
    height: u32,
    layout: Layout,
    samples: Vec<u8>,
    orientation: Orientation,
    status: OrientationStatus,
}

impl Decoded {
    fn thumbnail(self) -> Result<ImagePreview> {
        let (w, h) = (self.width, self.height);
        let longer = w.max(h);
        let scale = |n: u32| {
            if longer <= MAX_PREVIEW_EDGE {
                n
            } else {
                ((n * MAX_PREVIEW_EDGE + longer / 2) / longer).max(1)
            }
        };
        let (out_w, out_h) = (scale(w), scale(h));
        let channels = self.layout.stride();
        if self.samples.len() != w as usize * h as usize * channels {
            return Err(Error::InvalidImage);
        }
        let mut rgba = buffer(
            out_w as usize * out_h as usize * 4,
            (MAX_PREVIEW_EDGE * MAX_PREVIEW_EDGE * 4) as usize,
        )?;
        for y in 0..out_h {
            let y0 = y * h / out_h;
            let y1 = (y + 1) * h / out_h;
            for x in 0..out_w {
                let x0 = x * w / out_w;
                let x1 = (x + 1) * w / out_w;
                let count = u64::from((x1 - x0) * (y1 - y0));
                let mut premul = [0_u64; 3];
                let mut alpha = 0_u64;
                for src_y in y0..y1 {
                    for src_x in x0..x1 {
                        let i = (src_y * w + src_x) as usize * channels;
                        let [r, g, b, a] = self.layout.rgba(&self.samples[i..i + channels]);
                        let a = u64::from(a);
                        for (sum, ch) in premul.iter_mut().zip([r, g, b]) {
                            *sum += u64::from(ch) * a;
                        }
                        alpha += a;
                    }
                }
                let o = (y * out_w + x) as usize * 4;
                let a8 = ((alpha + count / 2) / count) as u8;
                if a8 != 0 {
                    for (dst, sum) in rgba[o..o + 3].iter_mut().zip(premul) {
                        *dst = ((sum + alpha / 2) / alpha) as u8;
                    }
                    rgba[o + 3] = a8;
                }
                // Fully transparent pixels use canonical zero RGB. No
                // invisible color contribution or fringe in smaller previews.
            }
        }
        // Apply orientation only to the small output, not a source-size copy.
        let mut pixels = DynamicImage::ImageRgba8(
            RgbaImage::from_raw(out_w, out_h, rgba).ok_or(Error::InvalidImage)?,
        );
        pixels.apply_orientation(self.orientation);
        let (width, height) = (pixels.width(), pixels.height());
        Ok(ImagePreview {
            width,
            height,
            rgba: pixels.into_rgba8().into_raw(),
            orientation: self.status,
        })
    }
}

fn orientation(metadata: Option<&[u8]>) -> (Orientation, OrientationStatus) {
    match metadata.map(Orientation::from_exif_chunk) {
        None | Some(Some(Orientation::NoTransforms)) => {
            (Orientation::NoTransforms, OrientationStatus::Encoded)
        }
        Some(Some(transform)) => (transform, OrientationStatus::Applied),
        Some(None) => (Orientation::NoTransforms, OrientationStatus::Unresolved),
    }
}

fn decode_png(encoded: &[u8]) -> Result<Decoded> {
    // Check the whole bounded container for animation tags before scanning
    // compressed data. Reject duplicate/early IEND and bytes after the stream.
    png_still(encoded)?;
    let mut decoder = png::Decoder::new_with_limits(
        Cursor::new(encoded),
        png::Limits {
            bytes: PNG_WORK_BYTES,
        },
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let header = decoder.read_header_info().map_err(png_error)?;
    let (width, height) = (header.width, header.height);
    check_dimensions(width, height)?;

    let mut reader = decoder.read_info().map_err(png_error)?;
    let layout = match reader.output_color_type() {
        (png::ColorType::Grayscale, png::BitDepth::Eight) => Layout::Gray,
        (png::ColorType::GrayscaleAlpha, png::BitDepth::Eight) => Layout::GrayAlpha,
        (png::ColorType::Rgb, png::BitDepth::Eight) => Layout::Rgb,
        (png::ColorType::Rgba, png::BitDepth::Eight) => Layout::Rgba,
        _ => return Err(Error::UnsupportedStill),
    };
    let mut samples = buffer(
        reader.output_buffer_size().ok_or(Error::ResourceLimit)?,
        width as usize * height as usize * layout.stride(),
    )?;
    let output = reader.next_frame(&mut samples).map_err(png_error)?;
    if (output.width, output.height) != (width, height) || output.buffer_size() != samples.len() {
        return Err(Error::InvalidImage);
    }
    reader.finish().map_err(png_error)?;
    let (orientation, status) = orientation(reader.info().exif_metadata.as_deref());
    Ok(Decoded {
        width,
        height,
        layout,
        samples,
        orientation,
        status,
    })
}

fn png_error(error: png::DecodingError) -> Error {
    // Do not log metadata or any codec-provided source bytes.
    if matches!(error, png::DecodingError::LimitsExceeded) {
        Error::ResourceLimit
    } else {
        Error::InvalidImage
    }
}

fn png_still(encoded: &[u8]) -> Result<()> {
    let mut rest = encoded
        .strip_prefix(b"\x89PNG\r\n\x1a\n")
        .ok_or(Error::InvalidImage)?;
    let mut has_data = false;
    for index in 0..MAX_CONTAINER_PARTS {
        let (head, more) = rest.split_first_chunk::<8>().ok_or(Error::InvalidImage)?;
        let [a, b, c, d] = [head[0], head[1], head[2], head[3]];
        let size = u32::from_be_bytes([a, b, c, d]) as usize;
        let Some(needed) = size.checked_add(4) else {
            return Err(Error::ResourceLimit);
        };
        let (payload, after) = more.split_at_checked(needed).ok_or(Error::InvalidImage)?;
        match &head[4..] {
            b"IHDR" if index == 0 && size == 13 => {
                let [w0, w1, w2, w3, h0, h1, h2, h3] =
                    *payload.first_chunk::<8>().ok_or(Error::InvalidImage)?;
                check_dimensions(
                    u32::from_be_bytes([w0, w1, w2, w3]),
                    u32::from_be_bytes([h0, h1, h2, h3]),
                )?;
            }
            b"IHDR" => return Err(Error::InvalidImage),
            _ if index == 0 => return Err(Error::InvalidImage),
            b"acTL" | b"fcTL" | b"fdAT" => return Err(Error::Animation),
            b"IDAT" => has_data = true,
            b"IEND" => {
                return if size == 0 && has_data && after.is_empty() {
                    Ok(())
                } else {
                    Err(Error::InvalidImage)
                };
            }
            _ => (),
        }
        rest = after;
    }
    Err(Error::ResourceLimit)
}

#[cfg(test)]
#[path = "image_preview_tests.rs"]
mod tests;
