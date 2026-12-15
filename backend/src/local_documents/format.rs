//! Bounded structural recognition, not a PDF parser or a safety judgment.

use std::{
    fs::{File, Metadata},
    io::{ErrorKind, Read, Seek, SeekFrom},
    os::unix::fs::MetadataExt,
};

use super::{Error, MAX_PDF_BYTES, PdfFileProof, Result};

const TAIL: usize = 1024;
const XREF_WINDOW: usize = 512;
const READ_CHUNK: usize = 32 * 1024;

fn same_file(a: &Metadata, b: &Metadata) -> bool {
    a.is_file()
        && b.is_file()
        && (
            a.dev(),
            a.ino(),
            a.len(),
            a.mtime(),
            a.mtime_nsec(),
            a.ctime(),
            a.ctime_nsec(),
        ) == (
            b.dev(),
            b.ino(),
            b.len(),
            b.mtime(),
            b.mtime_nsec(),
            b.ctime(),
            b.ctime_nsec(),
        )
}

fn matches_proof(meta: &Metadata, proof: PdfFileProof) -> bool {
    meta.is_file()
        && meta.uid() == rustix::process::geteuid().as_raw()
        && meta.nlink() == 1
        && (
            meta.dev(),
            meta.ino(),
            meta.len(),
            meta.mtime(),
            meta.mtime_nsec(),
        ) == (
            proof.device,
            proof.inode,
            proof.byte_size,
            proof.modified_secs,
            proof.modified_nsecs,
        )
}

pub(super) fn snapshot(
    mut file: File,
    proof: PdfFileProof,
    canceled: impl Fn() -> bool,
) -> Result<Box<[u8]>> {
    let before = file.metadata()?;
    if !matches_proof(&before, proof) {
        return Err(Error::Invalid("local PDF source changed"));
    }
    file.seek(SeekFrom::Start(0))?;
    let mut bytes = vec![0; proof.byte_size as usize];
    for chunk in bytes.chunks_mut(READ_CHUNK) {
        if canceled() {
            return Err(Error::Invalid("local PDF preparation canceled"));
        }
        file.read_exact(chunk).map_err(|error| {
            if error.kind() == ErrorKind::UnexpectedEof {
                Error::Invalid("local PDF source changed")
            } else {
                Error::from(error)
            }
        })?;
    }
    if file.read(&mut [0])? != 0 {
        return Err(Error::Invalid("local PDF source changed"));
    }
    let after = file.metadata()?;
    if !matches_proof(&after, proof) || !same_file(&before, &after) {
        return Err(Error::Invalid("local PDF source changed"));
    }
    if !envelope(&bytes) {
        return Err(Error::Invalid("local PDF envelope"));
    }
    Ok(bytes.into_boxed_slice())
}

fn space(byte: u8) -> bool {
    matches!(byte, b'\t' | b'\n' | b'\x0c' | b'\r' | b' ')
}

fn offset(line: &[u8]) -> Option<usize> {
    let line = line.trim_ascii();
    if line.is_empty() || line.len() > 10 {
        return None;
    }
    line.iter().try_fold(0_usize, |n, &ch| {
        if !ch.is_ascii_digit() {
            return None;
        }
        n.checked_mul(10)?.checked_add(usize::from(ch - b'0'))
    })
}

fn xref_anchor(bytes: &[u8]) -> bool {
    if let Some(rest) = bytes.strip_prefix(b"xref") {
        return rest.first().copied().is_some_and(space);
    }
    // PDF 1.5+ can use an indirect xref stream. Check only a bounded object
    // prelude/dictionary anchor; do not read, parse, or decompress any stream.
    let mut words = bytes[..bytes.len().min(XREF_WINDOW)]
        .split(|&ch| space(ch) || matches!(ch, b'<' | b'>'))
        .filter(|word| !word.is_empty());
    if !words.next().is_some_and(|s| offset(s).is_some())
        || !words.next().is_some_and(|s| offset(s).is_some())
        || words.next() != Some(&b"obj"[..])
    {
        return false;
    }
    let mut kind = false;
    for word in words.take_while(|word| *word != b"stream") {
        if kind && word == b"/XRef" {
            return true;
        }
        kind = word == b"/Type";
    }
    false
}

pub(super) fn envelope(bytes: &[u8]) -> bool {
    if !(32..=MAX_PDF_BYTES).contains(&bytes.len())
        || !matches!(
            &bytes[..8],
            b"%PDF-1.0"
                | b"%PDF-1.1"
                | b"%PDF-1.2"
                | b"%PDF-1.3"
                | b"%PDF-1.4"
                | b"%PDF-1.5"
                | b"%PDF-1.6"
                | b"%PDF-1.7"
                | b"%PDF-2.0"
        )
        || !matches!(bytes[8], b'\r' | b'\n')
    {
        return false;
    }
    let tail_start = bytes.len().saturating_sub(TAIL);
    let tail = &bytes[tail_start..];
    let Some(last) = tail.iter().rposition(|&ch| !space(ch)) else {
        return false;
    };
    let Some(before_eof) = tail[..=last].strip_suffix(b"%%EOF") else {
        return false;
    };
    if !matches!(before_eof.last(), Some(b'\r' | b'\n')) {
        return false;
    }
    let mut lines = before_eof
        .rsplit(|&ch| matches!(ch, b'\n' | b'\r'))
        .map(|line| line.trim_ascii())
        .filter(|line| !line.is_empty());
    let Some(at) = lines.next().and_then(offset) else {
        return false;
    };
    if lines.next() != Some(&b"startxref"[..]) {
        return false;
    }
    let Some(marker) = before_eof
        .windows(b"startxref".len())
        .rposition(|w| w == b"startxref")
    else {
        return false;
    };
    let marker = tail_start + marker;
    marker > 0
        && matches!(bytes[marker - 1], b'\r' | b'\n')
        && (9..marker).contains(&at)
        && xref_anchor(&bytes[at..marker])
}
