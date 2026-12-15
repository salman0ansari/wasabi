use super::*;
use std::{fs, os::unix::fs::PermissionsExt};

fn cache() -> (tempfile::TempDir, AttachmentCache) {
    let profile = tempfile::tempdir().unwrap();
    fs::set_permissions(profile.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let cache = AttachmentCache::open(profile.path()).unwrap();
    (profile, cache)
}

fn submit(cache: &AttachmentCache, encoded: &[u8], kind: Kind) -> Result<ImagePreview> {
    let staged = cache.stage(encoded, kind, encoded.len() as u64)?;
    thumbnail(cache, staged.id, kind)
}

fn png(width: u32, height: u32, pixels: &[u8]) -> Vec<u8> {
    let mut encoded = Vec::new();
    let mut encoder = png::Encoder::new(&mut encoded, width, height);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(pixels).unwrap();
    writer.finish().unwrap();
    encoded
}

fn asym_pixels(width: u32, height: u32) -> Vec<u8> {
    let palette = [
        [255, 20, 0, 255],
        [5, 250, 35, 220],
        [20, 35, 250, 178],
        [230, 220, 17, 255],
    ];
    (0..height)
        .flat_map(|y| {
            (0..width).flat_map(move |x| {
                let index = usize::from(y >= height / 2) * 2 + usize::from(x >= width / 2);
                palette[index]
            })
        })
        .collect()
}

fn pixel(preview: &ImagePreview, x: u32, y: u32) -> [u8; 4] {
    let i = (y * preview.width + x) as usize * 4;
    preview.rgba[i..i + 4].try_into().unwrap()
}

#[test]
fn actual_png_stays_within_320_and_keeps_every_visible_corner() {
    let (_profile, cache) = cache();
    let (source_w, source_h) = (481, 243);
    let source = asym_pixels(source_w, source_h);
    let encoded = png(source_w, source_h, &source);

    // The public preview can be called by a background worker; no display,
    // GUI runtime, filesystem decoder or account fixture participates.
    let preview = std::thread::scope(|scope| {
        scope
            .spawn(|| submit(&cache, &encoded, Kind::Png))
            .join()
            .unwrap()
            .unwrap()
    });
    assert_eq!(preview.dimensions(), (320, 162));
    assert_eq!(preview.rgba().len(), 320 * 162 * 4);
    assert_eq!(pixel(&preview, 0, 0), [255, 20, 0, 255]);
    assert_eq!(pixel(&preview, 319, 0), [5, 250, 35, 220]);
    assert_eq!(pixel(&preview, 0, 161), [20, 35, 250, 178]);
    assert_eq!(pixel(&preview, 319, 161), [230, 220, 17, 255]);
    assert_eq!(preview.orientation(), OrientationStatus::Encoded);
    assert_eq!(submit(&cache, &encoded, Kind::Png).unwrap(), preview);
}

#[test]
fn straight_alpha_has_no_transparent_color_bleed_and_small_images_are_not_upscaled() {
    let (_profile, cache) = cache();
    let small = png(2, 1, &[255, 88, 44, 0, 13, 44, 224, 97]);
    let preview = submit(&cache, &small, Kind::Png).unwrap();
    assert_eq!(preview.dimensions(), (2, 1));
    assert_eq!(preview.rgba(), [0, 0, 0, 0, 13, 44, 224, 97]);

    let alpha_edge = [255, 50, 10, 0, 0, 0, 255, 255].repeat(320);
    let encoded = png(640, 1, &alpha_edge);
    let preview = submit(&cache, &encoded, Kind::Png).unwrap();
    assert_eq!(preview.dimensions(), (320, 1));
    assert!(
        preview
            .rgba()
            .chunks_exact(4)
            .all(|p| p == [0, 0, 255, 128])
    );
}

fn tiff(orientation: u8) -> [u8; 26] {
    // Little-endian TIFF with a single IFD entry, EXIF orientation.
    [
        b'I',
        b'I',
        42,
        0,
        8,
        0,
        0,
        0,
        1,
        0,
        0x12,
        1,
        3,
        0,
        1,
        0,
        0,
        0,
        orientation,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    ]
}

fn png_chunk(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut out = (payload.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(kind);
    out.extend_from_slice(payload);
    let crc = out[4..].iter().fold(u32::MAX, |mut acc, byte| {
        acc ^= u32::from(*byte);
        for _ in 0..8 {
            acc = (acc >> 1) ^ if acc & 1 == 1 { 0xedb8_8320 } else { 0 };
        }
        acc
    });
    out.extend_from_slice(&(!crc).to_be_bytes());
    out
}

fn after_ihdr(png: &[u8], chunk: &[u8]) -> Vec<u8> {
    [png[..33].as_ref(), chunk, &png[33..]].concat()
}

#[test]
fn every_png_exif_orientation_is_applied_without_returning_metadata() {
    let (_profile, cache) = cache();
    let (w, h) = (20, 12);
    let original = png(w, h, &asym_pixels(w, h));
    let base = submit(&cache, &original, Kind::Png).unwrap();
    assert_eq!(base.dimensions(), (w, h));
    assert_eq!(base.orientation(), OrientationStatus::Encoded);

    for tag in 1..=8 {
        let encoded = after_ihdr(&original, &png_chunk(b"eXIf", &tiff(tag)));
        let preview = submit(&cache, &encoded, Kind::Png).unwrap();
        assert_eq!(
            preview.orientation(),
            if tag == 1 {
                OrientationStatus::Encoded
            } else {
                OrientationStatus::Applied
            }
        );
        let (ow, oh) = if tag < 5 { (w, h) } else { (h, w) };
        assert_eq!(preview.dimensions(), (ow, oh), "EXIF orientation {tag}");
        assert_eq!(preview.rgba().len(), (ow * oh * 4) as usize);
        for y in 0..oh {
            for x in 0..ow {
                let (base_x, base_y) = match tag {
                    1 => (x, y),
                    2 => (w - 1 - x, y),
                    3 => (w - 1 - x, h - 1 - y),
                    4 => (x, h - 1 - y),
                    5 => (y, x),
                    6 => (y, h - 1 - x),
                    7 => (w - 1 - y, h - 1 - x),
                    8 => (w - 1 - y, x),
                    _ => unreachable!(),
                };
                assert_eq!(
                    pixel(&preview, x, y),
                    pixel(&base, base_x, base_y),
                    "EXIF orientation {tag} ({x},{y})"
                );
            }
        }
    }
    let mut malformed = tiff(9).to_vec();
    malformed.extend_from_slice(b"PRIVATE-EXIF-TEST");
    let encoded = after_ihdr(&original, &png_chunk(b"eXIf", &malformed));
    let unresolved = submit(&cache, &encoded, Kind::Png).unwrap();
    assert_eq!(unresolved.orientation(), OrientationStatus::Unresolved);
    assert_eq!(unresolved.rgba(), base.rgba());
    assert!(!format!("{unresolved:?}").contains("PRIVATE-EXIF-TEST"));
}

#[test]
fn huge_dimension_and_pixel_headers_are_rejected_before_full_decode() {
    let (_profile, cache) = cache();
    let raw = png(2, 2, &asym_pixels(2, 2));
    for (width, height) in [(4097_u32, 1_u32), (4096, 4096), (0x7fff_ffff, 0x7fff_ffff)] {
        let mut ihdr = raw[16..29].to_vec();
        ihdr[..4].copy_from_slice(&width.to_be_bytes());
        ihdr[4..8].copy_from_slice(&height.to_be_bytes());
        let data = [&raw[..8], &png_chunk(b"IHDR", &ihdr), &raw[33..]].concat();
        let staged = cache
            .stage(&data[..], Kind::Png, data.len() as u64)
            .unwrap();
        assert!(matches!(
            thumbnail(&cache, staged.id, Kind::Png),
            Err(Error::ResourceLimit)
        ));
    }
}

#[test]
fn animated_png_and_appended_streams_do_not_yield_stills() {
    let (_profile, cache) = cache();
    let mut animated = Vec::new();
    let mut encoder = png::Encoder::new(&mut animated, 4, 2);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_animated(2, 0).unwrap();
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&asym_pixels(4, 2)).unwrap();
    writer.write_image_data(&[255; 32]).unwrap();
    writer.finish().unwrap();
    assert!(matches!(
        submit(&cache, &animated, Kind::Png),
        Err(Error::Animation)
    ));

    let mut double_png = png(2, 2, &asym_pixels(2, 2));
    double_png.extend_from_slice(&png_chunk(b"IEND", &[]));
    assert!(matches!(
        submit(&cache, &double_png, Kind::Png),
        Err(Error::InvalidImage)
    ));
}

#[test]
fn truncated_png_and_corrupt_compressed_data_are_not_previewed() {
    let (_profile, cache) = cache();
    let mut raw_png = png(32, 24, &asym_pixels(32, 24));
    assert!(matches!(
        submit(&cache, &raw_png[..raw_png.len() - 1], Kind::Png),
        Err(Error::Attachment(attachments::Error::KindMismatch))
    ));
    let idat = raw_png.windows(4).position(|data| data == b"IDAT").unwrap();

    // Envelope and CRCs are internally consistent, but the zlib stream is
    // cut short. Only decoding the complete image can reject this case.
    let idat_size = u32::from_be_bytes(raw_png[idat - 4..idat].try_into().unwrap()) as usize;
    let cut = [
        &raw_png[..idat - 4],
        &png_chunk(b"IDAT", &raw_png[idat + 4..idat + 8]),
        &raw_png[idat + 8 + idat_size..],
    ]
    .concat();
    let info = cache.stage(&cut[..], Kind::Png, cut.len() as u64).unwrap();
    assert!(matches!(
        thumbnail(&cache, info.id, Kind::Png),
        Err(Error::InvalidImage)
    ));

    raw_png[idat + 7] ^= 1;
    assert!(matches!(
        submit(&cache, &raw_png, Kind::Png),
        Err(Error::InvalidImage)
    ));
}

#[test]
fn preview_never_bypasses_type_or_integrity_verification() {
    let (profile, cache) = cache();
    let encoded = png(8, 8, &asym_pixels(8, 8));
    let item = cache
        .stage(&encoded[..], Kind::Png, encoded.len() as u64)
        .unwrap();
    let path = profile
        .path()
        .join("attachments-v1")
        .join(item.id.to_string());
    let mut tampered = encoded;
    // Identical width and height, but unrelated persisted bytes.
    tampered[43] ^= 1;
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    fs::write(&path, tampered).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    assert!(matches!(
        thumbnail(&cache, item.id, Kind::Png),
        Err(Error::Attachment(attachments::Error::Corrupt))
    ));
}

#[test]
fn jpeg_can_be_staged_but_is_never_decoded_as_a_preview() {
    // Synthetic one-pixel grayscale JPEG.
    let jpeg = &[
        0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, 0x4a, 0x46, 0x49, 0x46, 0x00, 0x01, 0x01, 0x00, 0x00,
        0x01, 0x00, 0x01, 0x00, 0x00, 0xff, 0xdb, 0x00, 0x43, 0x00, 0x08, 0x06, 0x06, 0x07, 0x06,
        0x05, 0x08, 0x07, 0x07, 0x07, 0x09, 0x09, 0x08, 0x0a, 0x0c, 0x14, 0x0d, 0x0c, 0x0b, 0x0b,
        0x0c, 0x19, 0x12, 0x13, 0x0f, 0x14, 0x1d, 0x1a, 0x1f, 0x1e, 0x1d, 0x1a, 0x1c, 0x1c, 0x20,
        0x24, 0x2e, 0x27, 0x20, 0x22, 0x2c, 0x23, 0x1c, 0x1c, 0x28, 0x37, 0x29, 0x2c, 0x30, 0x31,
        0x34, 0x34, 0x34, 0x1f, 0x27, 0x39, 0x3d, 0x38, 0x32, 0x3c, 0x2e, 0x33, 0x34, 0x32, 0xff,
        0xc0, 0x00, 0x0b, 0x08, 0x00, 0x01, 0x00, 0x01, 0x01, 0x01, 0x11, 0x00, 0xff, 0xc4, 0x00,
        0x14, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x04, 0xff, 0xc4, 0x00, 0x14, 0x10, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xda, 0x00, 0x08,
        0x01, 0x01, 0x00, 0x00, 0x3f, 0x00, 0x4b, 0xff, 0xd9,
    ];

    let (_profile, cache) = cache();
    let staged = cache
        .stage(&jpeg[..], Kind::Jpeg, jpeg.len() as u64)
        .unwrap();
    assert_eq!(cache.read(staged.id, Kind::Jpeg).unwrap(), jpeg);
    assert!(matches!(
        thumbnail(&cache, staged.id, Kind::Jpeg),
        Err(Error::UnsupportedJpeg)
    ));
    assert!(matches!(
        thumbnail(&cache, staged.id, Kind::Png),
        Err(Error::Attachment(attachments::Error::KindMismatch))
    ));
    assert!(matches!(
        submit(&cache, &jpeg[..jpeg.len() - 1], Kind::Jpeg),
        Err(Error::Attachment(attachments::Error::KindMismatch))
    ));
}

#[test]
fn indexed_transparency_and_high_bit_depth_reduce_to_canonical_rgba8() {
    let (_profile, cache) = cache();
    let mut indexed = Vec::new();
    let mut encoder = png::Encoder::new(&mut indexed, 2, 1);
    encoder.set_color(png::ColorType::Indexed);
    encoder.set_depth(png::BitDepth::One);
    encoder.set_palette(vec![255, 0, 0, 2, 100, 220]);
    encoder.set_trns(vec![0, 173]);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[0b0100_0000]).unwrap();
    writer.finish().unwrap();
    assert_eq!(
        submit(&cache, &indexed, Kind::Png).unwrap().rgba(),
        [0, 0, 0, 0, 2, 100, 220, 173]
    );

    let mut high_depth = Vec::new();
    let mut encoder = png::Encoder::new(&mut high_depth, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Sixteen);
    let mut writer = encoder.write_header().unwrap();
    writer
        .write_image_data(&[0x21, 0xff, 0x55, 0x19, 0xaf, 0x28, 0xcf, 0xf0])
        .unwrap();
    writer.finish().unwrap();
    assert_eq!(
        submit(&cache, &high_depth, Kind::Png).unwrap().rgba(),
        [0x21, 0x55, 0xaf, 0xcf]
    );
}

#[test]
fn excessive_chunk_counts_fail_before_decode_even_below_the_byte_cap() {
    let (_profile, cache) = cache();
    let small = png(1, 1, &[4, 20, 80, 255]);
    let unusual_chunk = png_chunk(b"vpAg", &[]);
    let lots = after_ihdr(&small, &unusual_chunk.repeat(MAX_CONTAINER_PARTS));
    assert!(matches!(
        submit(&cache, &lots, Kind::Png),
        Err(Error::ResourceLimit)
    ));
}

fn submit_expanded(cache: &AttachmentCache, encoded: &[u8]) -> Result<ImagePreview> {
    let staged = cache.stage(encoded, Kind::Png, encoded.len() as u64)?;
    preview_exact_size(
        cache,
        staged.id,
        staged.kind,
        staged.size,
        PreviewSize::Expanded,
    )
}

#[test]
fn expanded_maximum_square_and_asymmetric_rotation_have_one_bounded_output() {
    let (_profile, cache) = cache();
    assert_eq!(PreviewSize::Thumbnail.max_edge(), MAX_PREVIEW_EDGE);
    assert_eq!(PreviewSize::Expanded.max_edge(), 1280);
    assert_eq!(MAX_EXPANDED_BYTES, 6_553_600);
    assert_eq!(
        attachments::MAX_ATTACHMENT_BYTES as usize + SOURCE_SAMPLE_BYTES,
        48 * 1024 * 1024
    );
    assert_eq!(SOURCE_SAMPLE_BYTES + MAX_EXPANDED_BYTES, 40_108_032);

    let side = 1344;
    let source = asym_pixels(side, side);
    let encoded = png(side, side, &source);
    let expanded = submit_expanded(&cache, &encoded).unwrap();
    assert_eq!(expanded.dimensions(), (1280, 1280));
    assert_eq!(expanded.rgba().len(), MAX_EXPANDED_BYTES);
    assert_eq!(pixel(&expanded, 0, 0), [255, 20, 0, 255]);
    assert_eq!(pixel(&expanded, 1279, 0), [5, 250, 35, 220]);
    assert_eq!(pixel(&expanded, 0, 1279), [20, 35, 250, 178]);
    assert_eq!(pixel(&expanded, 1279, 1279), [230, 220, 17, 255]);
    drop(expanded);

    let raw = png(1536, 1024, &asym_pixels(1536, 1024));
    let rotated = after_ihdr(&raw, &png_chunk(b"eXIf", &tiff(6)));
    let expanded = submit_expanded(&cache, &rotated).unwrap();
    assert_eq!(expanded.dimensions(), (853, 1280));
    assert_eq!(expanded.orientation(), OrientationStatus::Applied);
    assert_eq!(expanded.rgba().len(), 853 * 1280 * 4);
    assert_eq!(pixel(&expanded, 0, 0), [20, 35, 250, 178]);
    assert_eq!(pixel(&expanded, 852, 0), [255, 20, 0, 255]);
    assert_eq!(pixel(&expanded, 0, 1279), [230, 220, 17, 255]);
    assert_eq!(pixel(&expanded, 852, 1279), [5, 250, 35, 220]);
}

#[test]
fn expanded_thumb_equivalence_and_straight_alpha_hold_under_every_orientation() {
    let (_profile, cache) = cache();
    let pixels = [
        255, 88, 44, 0, 13, 44, 224, 97, 23, 50, 2, 255, 55, 90, 188, 160, 1, 2, 3, 1, 19, 38, 17,
        255,
    ];
    let raw = png(3, 2, &pixels);
    for tag in 1..=8 {
        let encoded = after_ihdr(&raw, &png_chunk(b"eXIf", &tiff(tag)));
        let expanded = submit_expanded(&cache, &encoded).unwrap();
        let thumb = submit(&cache, &encoded, Kind::Png).unwrap();
        assert_eq!(expanded, thumb, "EXIF orientation {tag}");
    }
    let exact = submit_expanded(&cache, &raw).unwrap();
    assert_eq!(exact.dimensions(), (3, 2));
    assert_eq!(exact.rgba()[..4], [0, 0, 0, 0]);
    assert_eq!(exact.rgba()[4..], pixels[4..]);

    let alpha_edge = [255, 50, 10, 0, 0, 0, 255, 255].repeat(1280);
    let one_row = png(2560, 1, &alpha_edge);
    let preview = submit_expanded(&cache, &one_row).unwrap();
    assert_eq!(preview.dimensions(), (1280, 1));
    assert!(
        preview
            .rgba()
            .chunks_exact(4)
            .all(|pixel| pixel == [0, 0, 255, 128])
    );
}

#[test]
fn expanded_checksum_and_prescan_refuse_corrupt_png_payloads_without_affecting_thumbnail() {
    let (_profile, cache) = cache();
    let raw = png(3, 2, &asym_pixels(3, 2));
    assert!(submit_expanded(&cache, &raw).is_ok());

    let oversized_exif = after_ihdr(&raw, &png_chunk(b"eXIf", &vec![0; EXPANDED_EXIF_BYTES + 1]));
    assert!(matches!(
        submit_expanded(&cache, &oversized_exif),
        Err(Error::ResourceLimit)
    ));
    assert!(submit(&cache, &oversized_exif, Kind::Png).is_ok());

    let mut invalid_crc = png_chunk(b"eXIf", &tiff(6));
    *invalid_crc.last_mut().unwrap() ^= 1;
    let damaged_metadata = after_ihdr(&raw, &invalid_crc);
    assert!(matches!(
        submit_expanded(&cache, &damaged_metadata),
        Err(Error::InvalidImage)
    ));
    assert!(submit(&cache, &damaged_metadata, Kind::Png).is_ok());

    // Keep the container CRC valid while deliberately breaking only the zlib
    // Adler-32 field. The staging digest will match the malformed file, so a
    // successful store verification alone would not reject this specific PNG.
    assert_eq!(&raw[37..41], b"IDAT");
    let len = u32::from_be_bytes(raw[33..37].try_into().unwrap()) as usize;
    let mut idat = raw[41..41 + len].to_vec();
    assert_eq!(&raw[41 + len + 8..41 + len + 12], b"IEND");
    *idat.last_mut().unwrap() ^= 1;
    let broken_idat = [
        raw[..33].as_ref(),
        &png_chunk(b"IDAT", &idat),
        &raw[45 + len..],
    ]
    .concat();
    assert!(matches!(
        submit_expanded(&cache, &broken_idat),
        Err(Error::InvalidImage)
    ));
    assert!(submit(&cache, &broken_idat, Kind::Png).is_ok());

    let mut animation = Vec::new();
    let mut encoder = png::Encoder::new(&mut animation, 3, 2);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_animated(2, 0).unwrap();
    let mut encoder = encoder.write_header().unwrap();
    encoder.write_image_data(&[0; 24]).unwrap();
    encoder.write_image_data(&[0; 24]).unwrap();
    encoder.finish().unwrap();
    assert!(matches!(
        submit_expanded(&cache, &animation),
        Err(Error::Animation)
    ));

    let mut ihdr = raw[16..29].to_vec();
    ihdr[..4].copy_from_slice(&4096_u32.to_be_bytes());
    ihdr[4..8].copy_from_slice(&4096_u32.to_be_bytes());
    let huge = [&raw[..8], &png_chunk(b"IHDR", &ihdr), &raw[33..]].concat();
    assert!(matches!(
        submit_expanded(&cache, &huge),
        Err(Error::ResourceLimit)
    ));
}

#[test]
fn expanded_reverifies_exact_bound_size_bytes_and_kind() {
    let (profile, cache) = cache();
    let raw = png(2, 1, &[1, 2, 3, 255, 8, 5, 6, 128]);
    let staging = cache.stage(&raw[..], Kind::Png, raw.len() as u64).unwrap();
    let expanded =
        |size| preview_exact_size(&cache, staging.id, Kind::Png, size, PreviewSize::Expanded);
    for wrong in [
        0,
        staging.size - 1,
        staging.size + 1,
        attachments::MAX_ATTACHMENT_BYTES + 1,
    ] {
        assert!(matches!(
            expanded(wrong),
            Err(Error::Attachment(attachments::Error::Corrupt))
        ));
    }
    assert!(matches!(
        preview_exact_size(
            &cache,
            staging.id,
            Kind::Jpeg,
            staging.size,
            PreviewSize::Expanded
        ),
        Err(Error::UnsupportedJpeg)
    ));
    let path = profile
        .path()
        .join("attachments-v1")
        .join(staging.id.to_string());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    let mut substituted = raw.clone();
    substituted[43] ^= 1;
    fs::write(&path, substituted).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    assert!(matches!(
        expanded(staging.size),
        Err(Error::Attachment(attachments::Error::Corrupt))
    ));
}

#[test]
fn expanded_exact_source_pixel_limit_decodes_without_a_second_full_raster() {
    let (_profile, cache) = cache();
    let (w, h) = (4096, 2048);
    assert_eq!(u64::from(w) * u64::from(h), MAX_SOURCE_PIXELS);
    let raw = [19, 81, 43, 121].repeat(MAX_SOURCE_PIXELS as usize);
    assert_eq!(raw.len(), SOURCE_SAMPLE_BYTES);
    let encoded = png(w, h, &raw);
    drop(raw);
    let preview = submit_expanded(&cache, &encoded).unwrap();
    assert_eq!(preview.dimensions(), (1280, 640));
    assert_eq!(preview.rgba().len(), 1280 * 640 * 4);
    assert_eq!(pixel(&preview, 0, 0), [19, 81, 43, 121]);
    assert_eq!(pixel(&preview, 1279, 639), [19, 81, 43, 121]);
}
