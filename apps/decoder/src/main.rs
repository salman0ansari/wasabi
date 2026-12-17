#![forbid(unsafe_code)]

use std::io::{self, Cursor, Read, Write};
use std::process::ExitCode;

use flate2::{Decompress, FlushDecompress, Status};
use png::{BitDepth, ColorType, DecodeOptions, Decoder, Limits};
use rustix::process::{Resource, Rlimit, getrlimit, setrlimit};
use rustix::thread::set_no_new_privs;

const REQUEST: [u8; 4] = *b"WDP1";
const RESPONSE: [u8; 4] = *b"WDR1";
const PNG_MAGIC: [u8; 8] = *b"\x89PNG\r\n\x1a\n";
const MAX_REQUEST_BYTES: usize = 4 * 1024 * 1024;
const MAX_RGBA_BYTES: usize = 4 * 1024 * 1024;
const MAX_SIDE: u32 = 1024;
const MAX_CHUNKS: usize = 256;
const PNG_LIBRARY_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy)]
enum Failure {
    Invalid = 2,
    Limit = 3,
    Process = 4,
}

type Result<T> = std::result::Result<T, Failure>;

fn establish_limits() -> Result<()> {
    // Never weaken a tighter inherited limit. These kernel limits are not an
    // OS sandbox. A trusted launcher must close all inherited descriptors
    // except the standard pipes and own wall deadline and actual isolation.
    for (resource, maximum) in [
        (Resource::Cpu, 2),
        (Resource::As, 96 * 1024 * 1024),
        (Resource::Core, 0),
        (Resource::Nofile, 3),
        (Resource::Fsize, 0),
    ] {
        let inherited = getrlimit(resource);
        let current = inherited.current.unwrap_or(maximum);
        let hard = inherited.maximum.unwrap_or(maximum);
        let cap = maximum.min(current).min(hard);
        setrlimit(
            resource,
            Rlimit {
                current: Some(cap),
                maximum: Some(cap),
            },
        )
        .map_err(|_| Failure::Process)?;
    }
    set_no_new_privs(true).map_err(|_| Failure::Process)
}

fn zeroed(size: usize) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    data.try_reserve_exact(size).map_err(|_| Failure::Limit)?;
    data.resize(size, 0);
    Ok(data)
}

fn u32_be(bytes: &[u8]) -> Result<u32> {
    Ok(u32::from_be_bytes(
        bytes.try_into().map_err(|_| Failure::Invalid)?,
    ))
}

fn read_request(mut input: impl Read) -> Result<Vec<u8>> {
    let mut fixed = [0; 8];
    input.read_exact(&mut fixed).map_err(|_| Failure::Invalid)?;
    if fixed[..4] != REQUEST {
        return Err(Failure::Invalid);
    }
    let encoded = u32_be(&fixed[4..])? as usize;
    if !(1..=MAX_REQUEST_BYTES).contains(&encoded) {
        return Err(Failure::Limit);
    }
    let mut bytes = zeroed(encoded)?;
    input.read_exact(&mut bytes).map_err(|_| Failure::Invalid)?;
    if input.read(&mut [0; 1]).map_err(|_| Failure::Process)? != 0 {
        return Err(Failure::Invalid);
    }
    Ok(bytes)
}

struct Shape {
    width: u32,
    height: u32,
    channels: usize,
    scan_bytes: usize,
    packed_bytes: usize,
    rgba_bytes: usize,
}

impl Shape {
    fn from_ihdr(data: &[u8]) -> Result<Self> {
        if data.len() != 13 || data[8] != 8 || data[10..] != [0, 0, 0] {
            return Err(Failure::Invalid);
        }
        let channels = match data[9] {
            2 => 3,
            6 => 4,
            _ => return Err(Failure::Invalid),
        };
        let width = u32_be(&data[..4])?;
        let height = u32_be(&data[4..8])?;
        if !(1..=MAX_SIDE).contains(&width) || !(1..=MAX_SIDE).contains(&height) {
            return Err(Failure::Limit);
        }
        let w = width as usize;
        let h = height as usize;
        let row = w.checked_mul(channels).ok_or(Failure::Limit)?;
        let rgba_bytes = w
            .checked_mul(h)
            .and_then(|pixels| pixels.checked_mul(4))
            .filter(|bytes| *bytes <= MAX_RGBA_BYTES)
            .ok_or(Failure::Limit)?;
        Ok(Self {
            width,
            height,
            channels,
            scan_bytes: row
                .checked_add(1)
                .and_then(|row| row.checked_mul(h))
                .ok_or(Failure::Limit)?,
            packed_bytes: row.checked_mul(h).ok_or(Failure::Limit)?,
            rgba_bytes,
        })
    }

    fn color(&self) -> ColorType {
        if self.channels == 4 {
            ColorType::Rgba
        } else {
            ColorType::Rgb
        }
    }
}

/// Admit a deliberately minimal PNG: first IHDR, consecutive nonempty IDAT
/// chunks, final IEND/EOF. No ancillary metadata, animation or auto-format
/// fallback is available at this boundary. The library separately checks CRC.
fn preflight(input: &[u8]) -> Result<(Shape, Vec<u8>)> {
    let mut suffix = input.strip_prefix(&PNG_MAGIC).ok_or(Failure::Invalid)?;
    let mut shape = None;
    let mut compressed = Vec::new();
    for index in 0..MAX_CHUNKS {
        let header = suffix.get(..8).ok_or(Failure::Invalid)?;
        let len = u32_be(&header[..4])? as usize;
        let data_end = 8_usize.checked_add(len).ok_or(Failure::Invalid)?;
        let chunk_end = data_end.checked_add(4).ok_or(Failure::Invalid)?;
        let data = suffix.get(8..data_end).ok_or(Failure::Invalid)?;
        suffix = suffix.get(chunk_end..).ok_or(Failure::Invalid)?;
        match (&header[4..8], index) {
            (b"IHDR", 0) => shape = Some(Shape::from_ihdr(data)?),
            (b"IDAT", 1..) if shape.is_some() && !data.is_empty() => {
                let size = compressed
                    .len()
                    .checked_add(data.len())
                    .ok_or(Failure::Limit)?;
                if size > MAX_REQUEST_BYTES {
                    return Err(Failure::Limit);
                }
                compressed
                    .try_reserve_exact(data.len())
                    .map_err(|_| Failure::Limit)?;
                compressed.extend_from_slice(data);
            }
            (b"IEND", 2..) if data.is_empty() && suffix.is_empty() && !compressed.is_empty() => {
                return Ok((shape.ok_or(Failure::Invalid)?, compressed));
            }
            _ => return Err(Failure::Invalid),
        }
    }
    Err(Failure::Limit)
}

/// The PNG crate can ignore zlib trailing data. For this narrower contract,
/// independently require one complete zlib stream, exactly the expected
/// filtered raster byte count, and consumption of every admitted IDAT byte.
/// Keep only a fixed scratch buffer, not a second uncompressed raster.
fn verify_zlib(compressed: &[u8], scan_bytes: usize) -> Result<()> {
    let mut z = Decompress::new(true);
    let mut chunk = [0; 8192];
    loop {
        let start_in = usize::try_from(z.total_in()).map_err(|_| Failure::Limit)?;
        let start_out = usize::try_from(z.total_out()).map_err(|_| Failure::Limit)?;
        let input = compressed.get(start_in..).ok_or(Failure::Invalid)?;
        let budget = scan_bytes
            .checked_add(1)
            .and_then(|n| n.checked_sub(start_out))
            .ok_or(Failure::Invalid)?;
        let write = chunk.len().min(budget);
        let status = z
            .decompress(input, &mut chunk[..write], FlushDecompress::None)
            .map_err(|_| Failure::Invalid)?;
        let consumed = usize::try_from(z.total_in()).map_err(|_| Failure::Limit)?;
        let produced = usize::try_from(z.total_out()).map_err(|_| Failure::Limit)?;
        if produced > scan_bytes {
            return Err(Failure::Invalid);
        }
        if status == Status::StreamEnd {
            return if consumed == compressed.len() && produced == scan_bytes {
                Ok(())
            } else {
                Err(Failure::Invalid)
            };
        }
        if (consumed == start_in && produced == start_out) || consumed > compressed.len() {
            return Err(Failure::Invalid);
        }
    }
}

fn decode(input: &[u8]) -> Result<(Shape, Vec<u8>)> {
    let (shape, compressed) = preflight(input)?;
    verify_zlib(&compressed, shape.scan_bytes)?;
    drop(compressed);
    let mut options = DecodeOptions::default();
    options.set_ignore_checksums(false);
    options.set_ignore_text_chunk(true);
    options.set_ignore_iccp_chunk(true);
    options.set_skip_ancillary_crc_failures(false);
    let mut decoder = Decoder::new_with_options(Cursor::new(input), options);
    decoder.set_limits(Limits {
        bytes: PNG_LIBRARY_BYTES,
    });
    let mut reader = decoder.read_info().map_err(|_| Failure::Invalid)?;
    let info = reader.info();
    if info.width != shape.width
        || info.height != shape.height
        || info.color_type != shape.color()
        || info.bit_depth != BitDepth::Eight
        || info.interlaced
        || info.animation_control.is_some()
        || reader.output_buffer_size() != Some(shape.packed_bytes)
    {
        return Err(Failure::Invalid);
    }
    let mut packed = zeroed(shape.packed_bytes)?;
    let decoded = reader
        .next_frame(&mut packed)
        .map_err(|_| Failure::Invalid)?;
    if decoded.width != shape.width
        || decoded.height != shape.height
        || decoded.color_type != shape.color()
        || decoded.bit_depth != BitDepth::Eight
        || decoded.line_size != shape.width as usize * shape.channels
        || decoded.buffer_size() != packed.len()
    {
        return Err(Failure::Invalid);
    }
    reader.finish().map_err(|_| Failure::Invalid)?;
    let pixels = if shape.channels == 4 {
        packed
    } else {
        let mut rgba = zeroed(shape.rgba_bytes)?;
        let (src_pixels, src_rest) = packed.as_chunks::<3>();
        let (dst_pixels, dst_rest) = rgba.as_chunks_mut::<4>();
        if !src_rest.is_empty() || !dst_rest.is_empty() || src_pixels.len() != dst_pixels.len() {
            return Err(Failure::Invalid);
        }
        for (src, dst) in src_pixels.iter().zip(dst_pixels) {
            dst[..3].copy_from_slice(src);
            dst[3] = 255;
        }
        rgba
    };
    if pixels.len() != shape.rgba_bytes {
        return Err(Failure::Invalid);
    }
    Ok((shape, pixels))
}

fn write_response(mut output: impl Write, shape: Shape, rgba: Vec<u8>) -> Result<()> {
    let mut header = [0; 16];
    header[..4].copy_from_slice(&RESPONSE);
    header[4..8].copy_from_slice(&shape.width.to_be_bytes());
    header[8..12].copy_from_slice(&shape.height.to_be_bytes());
    header[12..].copy_from_slice(&(rgba.len() as u32).to_be_bytes());
    // No stdout byte is emitted until the entire request and raster pass validation.
    // The supervisor still must require exact frame, EOF and child exit 0.
    output
        .write_all(&header)
        .and_then(|_| output.write_all(&rgba))
        .and_then(|_| output.flush())
        .map_err(|_| Failure::Process)
}

fn run() -> Result<()> {
    establish_limits()?;
    let buffer = read_request(io::stdin().lock())?;
    let (shape, rgba) = decode(&buffer)?;
    drop(buffer);
    write_response(io::stdout().lock(), shape, rgba)
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => ExitCode::from(error as u8),
    }
}
