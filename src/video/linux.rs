//! Linux: a file with no name, reopened by each ffmpeg.

use std::fs::File;
use std::io::Write;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::process::Stdio;

use anyhow::Result;

/// The file is on standard input. Reopening it this way lets ffmpeg seek,
/// and gives each child its own position.
pub const INPUT: &str = "file:/proc/self/fd/0";
pub const PROTOCOLS: &str = "file,pipe";

/// A video's or a sound's bytes while it plays: a file that has no name, so
/// nothing is left behind however wasabi ends. In memory if it can be.
pub struct Private(File);

impl Private {
    /// `fallback` is used without `/dev/shm`, when the file may touch a disk.
    pub fn new(bytes: &[u8], fallback: Option<&Path>) -> Result<Private> {
        let mut file = tempfile::tempfile_in("/dev/shm").or_else(|e| match fallback {
            Some(dir) => tempfile::tempfile_in(dir),
            None => Err(e),
        })?;
        file.write_all(bytes)?;
        Ok(Private(file))
    }

    /// The first bytes, which say what it is.
    pub(super) fn head(&self) -> Result<Vec<u8>> {
        let mut head = vec![0; 12];
        let read = self.0.read_at(&mut head, 0)?;
        head.truncate(read);
        Ok(head)
    }

    /// All of it, whatever has read it since.
    pub fn contents(&self) -> Result<Vec<u8>> {
        let mut bytes = vec![0; usize::try_from(self.0.metadata()?.len())?];
        self.0.read_exact_at(&mut bytes, 0)?;
        Ok(bytes)
    }

    /// Standard input for one ffmpeg.
    pub(super) fn stdin(&self) -> Result<Stdio> {
        Ok(Stdio::from(self.0.try_clone()?))
    }
}
