//! macOS and Windows have no way to reopen a file that has no name, and
//! handles to one open file share their place in it. So the bytes are kept
//! in memory, and each ffmpeg gets a throwaway file of its own to seek in.
//!
//! That file is never opened by name. On macOS it is unlinked as it is made;
//! Windows deletes it when its last handle closes, however wasabi and ffmpeg
//! end.

use std::io::{Seek, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;

use anyhow::{Context, Result};

/// ffmpeg reads its standard input, and can seek in it when it is a file.
pub const INPUT: &str = "fd:";
pub const PROTOCOLS: &str = "fd,pipe";

fn folder() -> PathBuf {
    std::env::temp_dir().join("wasabi-playing")
}

/// Delete what a power cut could have left behind.
pub fn sweep() {
    let Ok(left) = std::fs::read_dir(folder()) else {
        return;
    };
    // One still being played by another wasabi can't be deleted, and stays.
    for entry in left.flatten() {
        let _ = std::fs::remove_file(entry.path());
    }
}

/// A video's or a sound's bytes while it plays.
pub struct Private(Vec<u8>);

impl Private {
    pub fn new(bytes: &[u8], _fallback: Option<&Path>) -> Result<Private> {
        Ok(Private(bytes.to_vec()))
    }

    /// The first bytes, which say what it is.
    pub(super) fn head(&self) -> Result<Vec<u8>> {
        Ok(self.0.iter().take(12).copied().collect())
    }

    pub fn contents(&self) -> Result<Vec<u8>> {
        Ok(self.0.clone())
    }

    /// Standard input for one ffmpeg.
    pub(super) fn stdin(&self) -> Result<Stdio> {
        let folder = folder();
        std::fs::create_dir_all(&folder).context("make a folder for playing")?;
        let mut file = tempfile::tempfile_in(folder)?;
        file.write_all(&self.0)?;
        file.rewind()?;
        Ok(Stdio::from(file))
    }
}
