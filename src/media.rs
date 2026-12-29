//! Decode photos and bounded sticker animations away from the UI thread.

use std::io::Cursor;
use std::sync::atomic::{AtomicBool, Ordering};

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

/// What a picture may cost to decode.
struct Bounds {
    bytes: u64,
    side: u32,
    pixels: u64,
}

/// For pictures that came from others.
const RECEIVED: Bounds = Bounds {
    bytes: MAX_BYTES,
    side: 8192,
    pixels: MAX_PIXELS,
};

/// For our own photos being sent: phone cameras make 50 megapixels.
const SENDING: Bounds = Bounds {
    bytes: FILE_LIMIT,
    side: 16384,
    pixels: 60_000_000,
};

/// The longer side of a sent photo, in standard quality and in HD.
const STANDARD_SIDE: u32 = 1600;
const HD_SIDE: u32 = 4096;

// Read where attachments are made, which includes the plugin thread.
static HD_UPLOADS: AtomicBool = AtomicBool::new(false);

/// Send photos in HD from now on, or not.
pub fn set_hd_uploads(on: bool) {
    HD_UPLOADS.store(on, Ordering::Relaxed);
}

pub struct Preview {
    /// Straight-alpha RGBA, more than one for an animated sticker.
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

/// How large a photo is decoded, by its longer side.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    /// In a message bubble (288 px wide), sharp on 2x screens too.
    Bubble,
    /// In the photo viewer.
    Full,
    /// An HD copy in the photo viewer. Not at its full 4096: drawn that
    /// much smaller than it is, fine detail turns jagged.
    Hd,
}

impl Fit {
    pub fn longest(self) -> u32 {
        match self {
            Fit::Bubble => 640,
            Fit::Full => FULL,
            Fit::Hd => 2560,
        }
    }
}

const FULL: u32 = 1280;

impl Preview {
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        Self::decode_fit(bytes, Fit::Full)
    }

    pub fn decode_fit(bytes: &[u8], fit: Fit) -> Option<Self> {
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
                    let pixels = image::imageops::thumbnail(
                        frame.buffer(),
                        frame.buffer().width().div_ceil(2),
                        frame.buffer().height().div_ceil(2),
                    );
                    if pixels.len() > budget {
                        break;
                    }
                    budget -= pixels.len();
                    frames.push(image::Frame::from_parts(pixels, 0, 0, delay));
                }
                return (!frames.is_empty()).then_some(Self {
                    frames,
                    thumbnail: false,
                });
            }
        }
        decode_within(bytes, fit.longest()).map(|pixels| Self::new(pixels, false))
    }

    pub fn new(pixels: RgbaImage, thumbnail: bool) -> Self {
        Self {
            frames: vec![image::Frame::new(pixels)],
            thumbnail,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadError {
    Unavailable,
    Retry,
}

/// Only accept the image formats used for photos, stickers and thumbnails.
/// Bound dimensions and decoded bytes independently of the network limit.
pub fn decode(bytes: &[u8]) -> Option<RgbaImage> {
    decode_within(bytes, FULL)
}

/// Decode, then shrink so the longer side is at most `longest`.
pub fn decode_within(bytes: &[u8], longest: u32) -> Option<RgbaImage> {
    decode_bounded(bytes, longest, &RECEIVED)
}

fn decode_bounded(bytes: &[u8], longest: u32, bounds: &Bounds) -> Option<RgbaImage> {
    if bytes.len() as u64 > bounds.bytes {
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
    limits.max_image_width = Some(bounds.side);
    limits.max_image_height = Some(bounds.side);
    limits.max_alloc = Some(bounds.pixels * 4);
    reader.limits(limits);
    let mut decoder = reader.into_decoder().ok()?;
    let (width, height) = decoder.dimensions();
    if u64::from(width) * u64::from(height) > bounds.pixels
        || decoder.total_bytes() > bounds.pixels * 4
    {
        return None;
    }
    let orientation = decoder.orientation().ok()?;
    let mut image = DynamicImage::from_decoder(decoder).ok()?;
    image.apply_orientation(orientation);
    if image.width().max(image.height()) > longest {
        image = image.thumbnail(longest, longest);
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
        // An HD copy is shown in HD.
        let hd = Preview::decode_fit(&encoded(4096, 256, ImageFormat::Jpeg), Fit::Hd).unwrap();
        assert_eq!(hd.frames[0].buffer().dimensions(), (2560, 160));
        let sticker = decode(&encoded(8, 8, ImageFormat::WebP)).unwrap();
        assert_eq!(sticker.get_pixel(0, 0)[3], 0);
    }

    #[test]
    fn animated_stickers_bound_frame_count_and_preserve_timing() {
        // Build a tiny 8x8 WebP animation from one lossless image chunk.
        let still = encoded(8, 8, ImageFormat::WebP);
        let mut bytes = b"RIFF____WEBP".to_vec();
        let mut chunk = |tag: &[u8; 4], data: &[u8]| {
            bytes.extend(tag);
            bytes.extend((data.len() as u32).to_le_bytes());
            bytes.extend(data);
            if data.len() % 2 == 1 {
                bytes.push(0);
            }
        };
        chunk(b"VP8X", &[2, 0, 0, 0, 7, 0, 0, 7, 0, 0]);
        chunk(b"ANIM", &[0; 6]);
        for i in 0..121 {
            let mut frame = vec![
                0,
                0,
                0,
                0,
                0,
                0,
                7,
                0,
                0,
                7,
                0,
                0,
                if i == 0 { 1 } else { 80 },
                0,
                0,
                0,
            ];
            frame.extend(&still[12..]);
            chunk(b"ANMF", &frame);
        }
        let length = (bytes.len() - 8) as u32;
        bytes[4..8].copy_from_slice(&length.to_le_bytes());
        let preview = Preview::decode(&bytes).unwrap();
        assert_eq!(preview.frames.len(), 120);
        assert_eq!(
            preview.frames[0].delay(),
            image::Delay::from_numer_denom_ms(20, 1)
        );
        assert_eq!(
            preview.frames[1].delay(),
            image::Delay::from_numer_denom_ms(80, 1)
        );
    }

    #[test]
    fn rejects_broken_or_oversized_images() {
        assert!(decode(b"broken").is_none());
        assert!(decode(&encoded(8193, 1, ImageFormat::Png)).is_none());
        // A photo in a chat bubble is decoded smaller than in the viewer.
        let wide = encoded(2560, 1280, ImageFormat::Jpeg);
        let bubble = Preview::decode_fit(&wide, Fit::Bubble).unwrap();
        assert_eq!(bubble.frames[0].buffer().dimensions(), (640, 320));
        let full = Preview::decode_fit(&wide, Fit::Full).unwrap();
        assert_eq!(full.frames[0].buffer().dimensions(), (1280, 640));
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

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Media,
    File,
    Sticker,
}

/// Snapshot files at selection so sending can't pick up a later change.
pub fn prepare(paths: Vec<std::path::PathBuf>, pick: Pick) -> anyhow::Result<Vec<Attachment>> {
    use anyhow::{Context, ensure};
    use std::io::Read;
    ensure!(
        (1..=10).contains(&paths.len()),
        "Choose between 1 and 10 files"
    );
    let mut budget = FILE_LIMIT;
    let mut files = Vec::new();
    for path in paths {
        let name = crate::playback::filename(
            &path
                .file_name()
                .context("Missing file name")?
                .to_string_lossy(),
        );
        let f = std::fs::File::open(&path)?;
        let meta = f.metadata()?;
        ensure!(
            meta.is_file() && meta.len() <= budget,
            "Choose regular files totalling at most 64 MiB"
        );
        let mut bytes = Vec::new();
        f.take(budget + 1).read_to_end(&mut bytes)?;
        ensure!(
            !bytes.is_empty() && bytes.len() as u64 <= budget,
            "Empty or oversized file"
        );
        let size = bytes.len() as u64;
        let mp4 = path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("mp4"));
        let file = prepare_bytes(name, mp4, bytes, pick)?;
        budget = budget
            .checked_sub(size.max(file.bytes.len() as u64))
            .context("Attachments exceed 64 MiB")?;
        files.push(file);
    }
    Ok(files)
}

/// The longest video WhatsApp takes as one Status post, in seconds.
const STATUS_SECONDS: u32 = 90;

/// A photo or video for Status, with what its message says about it. Status
/// needs a preview picture, so a video that can't be read isn't posted.
pub fn prepare_status(path: std::path::PathBuf) -> anyhow::Result<StatusFile> {
    use anyhow::{Context, ensure};
    let mut files = prepare(vec![path], Pick::Media)?;
    let file = files.pop().context("Choose a photo or video")?;
    Ok(match file.payload {
        Payload::Photo {
            width,
            height,
            thumbnail,
        } => StatusFile {
            bytes: file.bytes,
            width,
            height,
            thumbnail,
            seconds: None,
        },
        _ => {
            let seen = crate::video::glimpse(&file.bytes)?;
            ensure!(
                seen.seconds <= STATUS_SECONDS,
                "A Status video can be up to {STATUS_SECONDS} seconds"
            );
            let picture = RgbaImage::from_raw(seen.width, seen.height, seen.picture)
                .context("This video couldn't be read")?;
            let mut thumbnail = Cursor::new(Vec::new());
            DynamicImage::ImageRgba8(picture)
                .thumbnail(160, 160)
                .into_rgb8()
                .write_to(&mut thumbnail, ImageFormat::Jpeg)?;
            StatusFile {
                bytes: file.bytes,
                width: seen.width,
                height: seen.height,
                thumbnail: thumbnail.into_inner(),
                // Never none: a clip shorter than a second still plays.
                seconds: Some(seen.seconds.max(1)),
            }
        }
    })
}

/// A photo or video ready to be posted to Status.
#[derive(Debug, Clone)]
pub struct StatusFile {
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// JPEG.
    pub thumbnail: Vec<u8>,
    /// How long a video is; `None` for a photo.
    pub seconds: Option<u32>,
}

/// A photo to send: a JPEG no longer than `longest` on its longer side, never
/// enlarged, with what the message says about it.
fn photo(bytes: &[u8], longest: u32) -> anyhow::Result<(Vec<u8>, Payload)> {
    use anyhow::{Context, ensure};
    let pixels = decode_bounded(bytes, longest, &SENDING)
        .context("Choose a JPEG, PNG, WebP or MP4, or send as a file")?;
    let (width, height) = pixels.dimensions();
    let img = DynamicImage::ImageRgba8(pixels);
    let mut thumb = Cursor::new(Vec::new());
    img.thumbnail(160, 160)
        .write_to(&mut thumb, ImageFormat::Jpeg)?;
    let mut jpeg = Vec::new();
    // Very noisy photos are squeezed harder, so wasabi can show what it sends.
    for quality in [90, 80, 65] {
        jpeg.clear();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, quality)
            .encode_image(&img)?;
        if jpeg.len() as u64 <= MAX_BYTES {
            break;
        }
    }
    ensure!(jpeg.len() as u64 <= MAX_BYTES, "Photo is too large to send");
    let payload = Payload::Photo {
        width,
        height,
        thumbnail: thumb.into_inner(),
    };
    Ok((jpeg, payload))
}

/// One file's bytes as an attachment of the chosen kind: photos are
/// re-encoded, stickers fitted to 512 × 512, files sent as they are.
/// `mp4` says the name ends in .mp4, which marks a video.
pub fn prepare_bytes(
    name: String,
    mp4: bool,
    mut bytes: Vec<u8>,
    pick: Pick,
) -> anyhow::Result<Attachment> {
    use anyhow::{Context, ensure};
    let payload = match pick {
        Pick::File => Payload::Document(name),
        Pick::Media if bytes.get(4..8) == Some(b"ftyp") && mp4 => Payload::Video,
        Pick::Media => {
            let longest = if HD_UPLOADS.load(Ordering::Relaxed) {
                HD_SIDE
            } else {
                STANDARD_SIDE
            };
            let (jpeg, payload) = photo(&bytes, longest)?;
            bytes = jpeg;
            payload
        }
        Pick::Sticker => {
            let animated = image::codecs::webp::WebPDecoder::new(Cursor::new(&bytes))
                .is_ok_and(|d| d.has_animation());
            if animated {
                let d = image::codecs::webp::WebPDecoder::new(Cursor::new(&bytes))?;
                ensure!(
                    d.dimensions() == (512, 512) && bytes.len() <= 500 * 1024,
                    "Animated stickers need 512 × 512 WebP, up to 500 KiB"
                );
            } else {
                let pixels = decode(&bytes).context("Choose a JPEG, PNG or WebP sticker")?;
                let mut canvas = RgbaImage::new(512, 512);
                let img = DynamicImage::ImageRgba8(pixels)
                    .thumbnail(512, 512)
                    .into_rgba8();
                image::imageops::overlay(
                    &mut canvas,
                    &img,
                    i64::from(512 - img.width()) / 2,
                    i64::from(512 - img.height()) / 2,
                );
                let mut buf = Cursor::new(Vec::new());
                canvas.write_to(&mut buf, ImageFormat::WebP)?;
                bytes = buf.into_inner();
                ensure!(
                    bytes.len() <= 100 * 1024,
                    "Sticker exceeds 100 KiB. Try a simpler image."
                );
            }
            Payload::Sticker { animated }
        }
    };
    Ok(Attachment { bytes, payload })
}

#[cfg(test)]
mod prepare_tests {
    use super::*;

    #[test]
    fn a_status_photo_is_ready_and_a_broken_video_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let photo = dir.path().join("a.png");
        RgbaImage::from_pixel(40, 20, image::Rgba([9, 90, 9, 255]))
            .save(&photo)
            .unwrap();
        let ready = prepare_status(photo).unwrap();
        assert_eq!((ready.width, ready.height, ready.seconds), (40, 20, None));
        assert!(decode(&ready.thumbnail).is_some());

        let broken = dir.path().join("b.mp4");
        std::fs::write(&broken, b"\0\0\0\x18ftypmp42 and nothing more").unwrap();
        assert!(prepare_status(broken).is_err());
    }

    #[test]
    fn photo_sticker_and_file_have_separate_encodings() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("original.png");
        RgbaImage::new(32, 16).save(&path).unwrap();
        let as_kind = |pick| prepare(vec![path.clone()], pick).unwrap().pop().unwrap();
        assert_eq!(as_kind(Pick::File).bytes, std::fs::read(&path).unwrap());
        assert_eq!(
            image::guess_format(&as_kind(Pick::Media).bytes).unwrap(),
            ImageFormat::Jpeg
        );
        let sticker = as_kind(Pick::Sticker);
        assert_eq!(
            image::guess_format(&sticker.bytes).unwrap(),
            ImageFormat::WebP
        );
        assert_eq!(decode(&sticker.bytes).unwrap().dimensions(), (512, 512));
    }

    #[test]
    fn sent_photos_are_sized_by_quality_and_never_enlarged() {
        let jpeg = |width, height| {
            let mut out = Cursor::new(Vec::new());
            DynamicImage::new_rgb8(width, height)
                .write_to(&mut out, ImageFormat::Jpeg)
                .unwrap();
            out.into_inner()
        };
        let sent = |bytes: &[u8], longest| {
            let (out, payload) = photo(bytes, longest).unwrap();
            let Payload::Photo {
                width,
                height,
                thumbnail,
            } = payload
            else {
                panic!("not a photo")
            };
            // What the message says is what's in it, and we'd show it.
            assert_eq!(
                decode_within(&out, u32::MAX).unwrap().dimensions(),
                (width, height)
            );
            assert!(decode(&thumbnail).unwrap().width() <= 160);
            (width, height)
        };
        let large = jpeg(5000, 2500);
        assert_eq!(sent(&large, STANDARD_SIDE), (1600, 800));
        assert_eq!(sent(&large, HD_SIDE), (4096, 2048));
        assert_eq!(sent(&jpeg(800, 600), HD_SIDE), (800, 600));
        // A 50 megapixel camera photo can be sent, but not received as is.
        let camera = jpeg(8160, 6120);
        assert!(decode(&camera).is_none());
        assert_eq!(sent(&camera, HD_SIDE), (4096, 3072));
    }
}
