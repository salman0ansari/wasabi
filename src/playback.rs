//! Linux media helpers. Audio and one-time video use pipes only.
//! The child is stopped if the owning UI task goes away.
use std::io::Write;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use tokio::sync::oneshot;

pub struct Control(mpsc::Sender<()>);

impl Control {
    pub fn stop(&self) {
        let _ = self.0.send(());
    }
}

impl Drop for Control {
    fn drop(&mut self) {
        self.stop()
    }
}

fn wait(child: &mut Child, stop: mpsc::Receiver<()>) -> Result<bool> {
    loop {
        if let Some(status) = child.try_wait()? {
            ensure!(status.success(), "Media device or format unavailable");
            return Ok(true);
        }
        if !matches!(
            stop.recv_timeout(Duration::from_millis(100)),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            let _ = child.kill();
            child.wait()?;
            return Ok(false);
        }
    }
}

pub fn play(bytes: Vec<u8>, video: bool) -> (Control, oneshot::Receiver<Result<bool>>) {
    let (tx, stop) = mpsc::channel();
    let (done, result) = oneshot::channel();
    std::thread::spawn(move || {
        let _ = done.send((|| {
            let mut player = Command::new("ffplay");
            if !video {
                player.arg("-nodisp");
            }
            let mut child = player
                .args([
                    "-autoexit",
                    "-loglevel",
                    "error",
                    "-protocol_whitelist",
                    "pipe",
                    "-i",
                    "pipe:0",
                ])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .context("Install FFmpeg with ffplay for playback")?;
            let mut stdin = child.stdin.take().unwrap();
            std::thread::spawn(move || {
                let _ = stdin.write_all(&bytes);
            });
            wait(&mut child, stop)
        })());
    });
    (Control(tx), result)
}

/// Save atomically beside the destination. An existing file is never replaced.
pub fn save(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut tmp = tempfile::NamedTempFile::new_in(path.parent().context("Invalid path")?)?;
    tmp.write_all(bytes)?;
    tmp.persist_noclobber(path)
        .context("Choose a new file name")?;
    Ok(())
}

/// The system player needs a path. Keep one private copy while the chat
/// is open and drop it on navigation. Never route a document to xdg-open.
pub fn system_video(account: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    ensure!(
        bytes.get(4..8) == Some(b"ftyp"),
        "Save this video to open its format manually"
    );
    let mut tmp = tempfile::Builder::new()
        .suffix(".mp4")
        .tempfile_in(account)?;
    tmp.write_all(bytes)?;
    let status = Command::new("xdg-open")
        .arg(tmp.path())
        .stdin(Stdio::null())
        .status()?;
    ensure!(status.success(), "Could not open the system video player");
    Ok(tmp)
}

pub fn filename(input: &str) -> String {
    let leaf = input.rsplit(['/', '\\']).next().unwrap_or_default();
    let cleaned: String = leaf
        .chars()
        .filter(|c| !c.is_control() && !matches!(c,'\u{202a}'..='\u{202e}'|'\u{2066}'..='\u{2069}'))
        .take(120)
        .collect();
    let name = cleaned.trim_matches(['.', ' ']);
    if name.is_empty() {
        "attachment".into()
    } else {
        name.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_stay_local_and_saves_do_not_overwrite() {
        assert_eq!(filename("../../etc/../a\\b\u{202e}.txt"), "b.txt");
        assert_eq!(filename(".."), "attachment");
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("test");
        save(&path, b"first").unwrap();
        assert!(save(&path, b"second").is_err());
        assert_eq!(std::fs::read(path).unwrap(), b"first");
        assert!(system_video(dir.path(), b"not a video").is_err());
    }
}
