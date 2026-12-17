# Wasabi M0 · Bounded still-PNG process

Isolated Linux feasibility candidate, not wired into Wasabi. One trusted supervisor supplies one already-open byte stream as stdin; the decoder cannot take a path, filename, URL, media-device selector, arbitrary codec, or external application from the request. Nothing starts a decode automatically and no provider transport exists here.

## Narrow byte contract

- Request: the ASCII tag `WDP1`, a 32-bit big-endian byte count, exactly that many PNG bytes, then EOF. The compressed input ceiling is 4 MiB. No second request or trailing bytes.
- PNG: one noninterlaced RGB8 or RGBA8 still; 1–1024 pixels per side; up to 256 chunks; first IHDR, contiguous nonempty IDAT, then IEND/EOF. This intentionally refuses all ancillary metadata, animation, palette, other bit depths and formats rather than guessing how to render them. CRC and Adler-32 are verified. The exact filtered raster size and end of the single zlib stream are independently validated with the pinned Rust inflater.
- Response: the ASCII tag `WDR1`, big-endian `u32` width, height, and byte count, exact packed unpremultiplied RGBA8 bytes in row order, EOF and child exit 0. RGB8 gets alpha 255. The raster ceiling is 4 MiB. No success header before the full decode passes. On refusal (exit 2 for invalid/unsupported, 3 for a known size limit, 4 for a local process or output error), timeout, or any nonzero/signal status, the supervisor discards all bytes, including a possible interrupted pipe prefix. No file path or media content is logged.
- The supervisor must bound reads, require payload length equals width × height × 4, EOF and exit 0, hold only one exact request, and erase/drop late results on account/generation/navigation/privacy changes. This tool does not implement a UI lease or source permission. The caller must obtain explicit permission for the exact eligible input before any decoding.

## Resource control is not a sandbox

The child lowers hard and soft Linux ceilings before reading: 2 seconds CPU time, 96 MiB virtual address space, 3 descriptors, zero regular-file growth, zero coredump bytes, and `no_new_privs`. A tighter inherited ceiling stays tighter. PNG intermediate buffers have a separate best-effort library cap; input, output and inflated scanlines are independently checked. The launcher must use only inherited stdin/stdout/stderr pipes, close all extra descriptors and own a hard wall timeout, because idle reads need not consume CPU.

These controls are not a filesystem, process, or network sandbox. The temporary trusted fixture supervisor uses only generated inputs. Production preview remains disabled until a packaged restricted launcher can prove file/network/device isolation, bounded read/kill behavior, and exact current authorization. Do not feed user or peer media to this prototype.

## Synthetic local check

From this directory, with the locked runtime crates already cached:

```sh
cargo build --release --locked --offline
python3 -B verify.py ./target/release/wasabi-decoder
```

The fixture checks exact RGB/RGBA bytes, the 1024×1024 output ceiling, damaged/truncated/oversized/control-marked samples, rejection without useful output and the actual kernel limits via its own child's procfs record. It deliberately stalls only its own empty synthetic pipe, kills that child and checks no output. It never opens a media device or accepts media files. This is not a FILE-05, AV-01, or other product pass. Broader PNG support, JPEG/WebP, unavailable upload semantics, incoming call decline, events and GPUI preview are not enabled.
