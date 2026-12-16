//! Bounded ISO BMFF recognition for an explicitly requested local copy.
//! No sample decoding, expansion of metadata, external reference resolution,
//! or claim that the file is safe to play. Accept only self-contained,
//! non-fragmented MP4 audio/video tracks.
const MAX_BOXES: usize = 1024;
const MAX_TRACKS: usize = 8;
const MAX_ENTRIES: usize = 8;

struct BoxView<'a> {
    kind: &'a [u8; 4],
    payload: &'a [u8],
}

fn next_box<'a>(rest: &mut &'a [u8], budget: &mut usize, final_mdat: bool) -> Option<BoxView<'a>> {
    *budget = budget.checked_sub(1)?;
    let bytes = *rest;
    let (head, tail) = bytes.split_at_checked(8)?;
    let kind: &[u8; 4] = head[4..].try_into().ok()?;
    let (size, header) = match u32::from_be_bytes(head[..4].try_into().ok()?) {
        0 if final_mdat && kind == b"mdat" => (bytes.len(), 8),
        0 => return None,
        1 => (
            usize::try_from(u64::from_be_bytes(tail.get(..8)?.try_into().ok()?)).ok()?,
            16,
        ),
        n => (usize::try_from(n).ok()?, 8),
    };
    let (whole, remainder) = bytes.split_at_checked(size)?;
    let payload = whole.get(header..)?;
    *rest = remainder;
    Some(BoxView { kind, payload })
}

fn unique<'a>(mut data: &'a [u8], name: &[u8; 4], budget: &mut usize) -> Option<&'a [u8]> {
    let mut found = None;
    while !data.is_empty() {
        let item = next_box(&mut data, budget, false)?;
        if item.kind == name && found.replace(item.payload).is_some() {
            return None;
        }
    }
    found
}

fn entries(payload: &[u8]) -> Option<(usize, &[u8])> {
    let (head, tail) = payload.split_at_checked(8)?;
    if head[..4] != [0; 4] {
        return None;
    }
    let count = usize::try_from(u32::from_be_bytes(head[4..].try_into().ok()?)).ok()?;
    (1..=MAX_ENTRIES).contains(&count).then_some((count, tail))
}

fn local_track(track: &[u8], budget: &mut usize) -> Option<bool> {
    let media = unique(track, b"mdia", budget)?;
    let handler = unique(media, b"hdlr", budget)?.get(8..12)?;
    let video = match handler {
        b"vide" => true,
        b"soun" => false,
        _ => return None,
    };
    let minf = unique(media, b"minf", budget)?;
    let mut dinf = unique(minf, b"dinf", budget)?;
    let dref = next_box(&mut dinf, budget, false)?;
    if dref.kind != b"dref" || !dinf.is_empty() {
        return None;
    }
    let (references, mut refs) = entries(dref.payload)?;
    for _ in 0..references {
        let entry = next_box(&mut refs, budget, false)?;
        // Only URL entries with the self-contained flag and no location.
        if entry.kind != b"url " || entry.payload != [0, 0, 0, 1] {
            return None;
        }
    }
    if !refs.is_empty() {
        return None;
    }
    let stbl = unique(minf, b"stbl", budget)?;
    let (descriptions, mut desc) = entries(unique(stbl, b"stsd", budget)?)?;
    for _ in 0..descriptions {
        let entry = next_box(&mut desc, budget, false)?;
        let head = entry.payload.get(..8)?;
        let index = usize::from(u16::from_be_bytes(head[6..8].try_into().ok()?));
        let known = if video {
            matches!(
                entry.kind,
                b"avc1" | b"avc3" | b"hvc1" | b"hev1" | b"av01" | b"vp09" | b"mp4v"
            ) && entry.payload.len() >= 78
        } else {
            matches!(entry.kind, b"mp4a" | b"Opus" | b"ac-3" | b"ec-3") && entry.payload.len() >= 28
        };
        if !known || head[..6] != [0; 6] || !(1..=references).contains(&index) {
            return None;
        }
    }
    desc.is_empty().then_some(video)
}

fn ordinary_movie(mut moov: &[u8], budget: &mut usize) -> Option<()> {
    let mut movie_header = false;
    let mut tracks = 0;
    let mut has_video = false;
    while !moov.is_empty() {
        let item = next_box(&mut moov, budget, false)?;
        match item.kind {
            b"mvhd" if !movie_header => {
                let &version = item.payload.first()?;
                if !matches!(version, 0 | 1)
                    || item.payload.len() < if version == 0 { 100 } else { 112 }
                {
                    return None;
                }
                movie_header = true;
            }
            b"trak" => {
                tracks += 1;
                if tracks > MAX_TRACKS {
                    return None;
                }
                has_video |= local_track(item.payload, budget)?;
            }
            b"udta" | b"meta" | b"free" | b"skip" => (),
            // In particular no compressed/encrypted headers, fragment
            // extension, duplicate movie header or alternate movie.
            _ => return None,
        }
    }
    (movie_header && has_video).then_some(())
}

pub(super) fn ordinary_mp4(bytes: &[u8]) -> bool {
    fn recognize(mut bytes: &[u8]) -> Option<()> {
        if !(1..=super::MAX_LINKED_COPY).contains(&(bytes.len() as u64)) {
            return None;
        }
        let mut budget = MAX_BOXES;
        let ftyp = next_box(&mut bytes, &mut budget, false)?;
        if ftyp.kind != b"ftyp"
            || !(8..=512).contains(&ftyp.payload.len())
            || !ftyp.payload.len().is_multiple_of(4)
            || !matches!(
                &ftyp.payload[..4],
                b"isom"
                    | b"iso2"
                    | b"iso3"
                    | b"iso4"
                    | b"iso5"
                    | b"iso6"
                    | b"mp41"
                    | b"mp42"
                    | b"avc1"
                    | b"M4V "
            )
        {
            return None;
        }
        let mut movie = false;
        let mut local_data = false;
        while !bytes.is_empty() {
            let item = next_box(&mut bytes, &mut budget, true)?;
            match item.kind {
                b"moov" if !movie => {
                    ordinary_movie(item.payload, &mut budget)?;
                    movie = true;
                }
                b"mdat" if !item.payload.is_empty() => local_data = true,
                b"free" | b"skip" | b"wide" => (),
                _ => return None,
            }
        }
        (movie && local_data).then_some(())
    }
    recognize(bytes).is_some()
}
