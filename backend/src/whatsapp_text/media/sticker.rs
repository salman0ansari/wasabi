//! Bounded RIFF/WebP container recognition (RFC 9649). No pixel decoder,
//! playback, thumbnail generation, or claim that external decoding is safe.
const MAX_EDGE: u32 = 1024;
const MAX_ANCILLARY: usize = 64 * 1024;

struct Chunk<'a> {
    tag: &'a [u8; 4],
    data: &'a [u8],
}

fn chunk<'a>(rest: &mut &'a [u8]) -> Option<Chunk<'a>> {
    let current = *rest;
    let (header, tail) = current.split_at_checked(8)?;
    let tag = header[..4].try_into().ok()?;
    let length = usize::try_from(u32::from_le_bytes(header[4..].try_into().ok()?)).ok()?;
    let (data, tail) = tail.split_at_checked(length)?;
    *rest = if length % 2 == 0 {
        tail
    } else {
        tail.strip_prefix(&[0])?
    };
    Some(Chunk { tag, data })
}

fn required_ancillary(rest: &mut &[u8], tag: &[u8; 4]) -> Option<()> {
    let value = chunk(rest)?;
    (value.tag == tag && (1..=MAX_ANCILLARY).contains(&value.data.len())).then_some(())
}

fn u24([a, b, c]: [u8; 3]) -> u32 {
    u32::from_le_bytes([a, b, c, 0])
}

fn dimensions(value: &Chunk<'_>) -> Option<(u32, u32)> {
    let data = value.data;
    match value.tag {
        b"VP8 " if data.len() > 10 && data[0] & 1 == 0 && data[3..6] == [0x9d, 0x01, 0x2a] => {
            let width = u16::from_le_bytes(data[6..8].try_into().ok()?) & 0x3fff;
            let height = u16::from_le_bytes(data[8..10].try_into().ok()?) & 0x3fff;
            Some((width.into(), height.into()))
        }
        b"VP8L" if data.len() > 5 && data[0] == 0x2f => {
            let flags = u32::from_le_bytes(data[1..5].try_into().ok()?);
            (flags >> 29 == 0).then_some(((flags & 0x3fff) + 1, ((flags >> 14) & 0x3fff) + 1))
        }
        _ => None,
    }
}

pub(super) fn static_webp(bytes: &[u8]) -> bool {
    fn recognize(bytes: &[u8]) -> Option<()> {
        if !(1..=super::MAX_STATIC_STICKER_BYTES).contains(&(bytes.len() as u64)) {
            return None;
        }
        let (head, mut rest) = bytes.split_at_checked(12)?;
        let size = usize::try_from(u32::from_le_bytes(head[4..8].try_into().ok()?)).ok()?;
        if &head[..4] != b"RIFF" || &head[8..] != b"WEBP" || size != bytes.len() - 8 {
            return None;
        }
        let first = chunk(&mut rest)?;
        let image_size = if first.tag == b"VP8X" {
            let data = first.data;
            if data.len() != 10 || data[0] & !0x3c != 0 || data[1..4] != [0; 3] {
                return None; // including the Animation flag, never tolerated
            }
            let flag = data[0];
            let canvas = (
                u24(data[4..7].try_into().ok()?) + 1,
                u24(data[7..10].try_into().ok()?) + 1,
            );
            if flag & 0x20 != 0 {
                required_ancillary(&mut rest, b"ICCP")?;
            }
            let alpha = rest.starts_with(b"ALPH");
            if alpha {
                if flag & 0x10 == 0 {
                    return None;
                }
                let value = chunk(&mut rest)?;
                if value.data.len() < 2 {
                    return None;
                }
            }
            let image = chunk(&mut rest)?;
            if (alpha && image.tag != b"VP8 ")
                || (image.tag == b"VP8 " && alpha != (flag & 0x10 != 0))
            {
                return None;
            }
            if dimensions(&image)? != canvas {
                return None;
            }
            if flag & 0x08 != 0 {
                required_ancillary(&mut rest, b"EXIF")?;
            }
            if flag & 0x04 != 0 {
                required_ancillary(&mut rest, b"XMP ")?;
            }
            canvas
        } else {
            dimensions(&first)?
        };
        // Exact end and one image: no animation chunks, trailing payload,
        // unknown format chunks, or repeated image/metadata entries.
        (rest.is_empty()
            && (1..=MAX_EDGE).contains(&image_size.0)
            && (1..=MAX_EDGE).contains(&image_size.1))
        .then_some(())
    }
    recognize(bytes).is_some()
}
