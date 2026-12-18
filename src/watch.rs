//! Live changes to files, through the system's file notifications
//! (inotify on Linux) rather than checking on a timer.

use std::path::{Path, PathBuf};

use ::notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use futures::channel::mpsc::{UnboundedReceiver, unbounded};

/// Watch `dir` and everything under it, creating it if need be. Each path
/// that changes arrives on the receiver, for as long as the watcher lives.
pub fn watch(dir: &Path) -> ::notify::Result<(RecommendedWatcher, UnboundedReceiver<PathBuf>)> {
    std::fs::create_dir_all(dir).map_err(::notify::Error::io)?;
    let (tx, rx) = unbounded();
    let mut watcher =
        ::notify::recommended_watcher(move |event: ::notify::Result<::notify::Event>| {
            match event {
                // Reads and opens change nothing.
                Ok(event) if matches!(event.kind, EventKind::Access(_)) => {}
                Ok(event) => {
                    for path in event.paths {
                        let _ = tx.unbounded_send(path);
                    }
                }
                Err(e) => log::warn!("watching files: {e}"),
            }
        })?;
    watcher.watch(dir, RecursiveMode::Recursive)?;
    Ok((watcher, rx))
}

#[cfg(test)]
mod tests {
    use super::watch;
    use futures::StreamExt;
    use std::time::Duration;

    #[test]
    fn changes_below_the_folder_are_seen() {
        let dir = tempfile::tempdir().unwrap();
        let (_watcher, mut changes) = watch(dir.path()).unwrap();
        std::fs::create_dir(dir.path().join("plugins")).unwrap();
        // A folder made after watching started is watched too.
        std::thread::sleep(Duration::from_millis(100));
        let file = dir.path().join("plugins").join("plugin.toml");
        std::fs::write(&file, "id = \"x\"").unwrap();
        let seen = futures::executor::block_on(async {
            let deadline = std::time::Instant::now() + Duration::from_secs(5);
            while std::time::Instant::now() < deadline {
                match changes.next().await {
                    Some(path) if path == file => return true,
                    Some(_) => continue,
                    None => return false,
                }
            }
            false
        });
        assert!(seen);
    }
}
