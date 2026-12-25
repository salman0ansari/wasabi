//! One wasabi per data folder. WhatsApp drops a session that connects twice,
//! so starting wasabi again shows the window of the one already running.

use std::fs::{File, TryLockError};
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};

// How a second start reaches the first: a socket on Unix, a port on this
// machine on Windows.
#[cfg(unix)]
#[path = "instance/socket.rs"]
mod channel;
#[cfg(windows)]
#[path = "instance/port.rs"]
mod channel;
// Tried by its own tests here too.
#[cfg(all(test, unix))]
#[allow(dead_code)]
#[path = "instance/port.rs"]
mod port;

/// How long to wait for a wasabi that is still starting or shutting down.
const PATIENCE: Duration = Duration::from_secs(5);

pub enum Claim {
    /// This is the only one. Keep the guard until exit.
    First(Guard),
    /// Another one is running, and was asked to show its window.
    Running,
}

/// Holds the lock. The system releases it however the process ends, so a
/// crash never blocks the next start.
pub struct Guard {
    _lock: File,
    listener: Option<channel::Listener>,
}

pub fn claim(dir: &Path) -> Result<Claim> {
    claim_within(dir, PATIENCE)
}

fn claim_within(dir: &Path, patience: Duration) -> Result<Claim> {
    let lock = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("lock"))
        .context("open the lock file")?;
    let deadline = Instant::now() + patience;
    loop {
        match lock.try_lock() {
            Ok(()) => break,
            Err(TryLockError::WouldBlock) => {}
            // Some network folders can't lock. Better to start than not.
            Err(TryLockError::Error(e)) => {
                log::warn!("could not check for another wasabi: {e}");
                break;
            }
        }
        if channel::call(dir) {
            return Ok(Claim::Running);
        }
        if Instant::now() >= deadline {
            bail!("wasabi is already running, but does not answer");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Holding the lock, so anything still here was left by a dead process.
    let listener = channel::listen(dir)
        .inspect_err(|e| log::warn!("a second start can't show this window: {e}"))
        .ok();
    Ok(Claim::First(Guard {
        _lock: lock,
        listener,
    }))
}

impl Guard {
    /// Call `open` each time wasabi is started again. The lock is held for
    /// the rest of the process.
    pub fn on_open(self, open: impl Fn() + Send + 'static) {
        let Guard { _lock, listener } = self;
        std::mem::forget(_lock);
        let Some(listener) = listener else { return };
        let spawned = std::thread::Builder::new()
            .name("wasabi-instance".into())
            .spawn(move || listener.serve(open));
        if let Err(e) = spawned {
            log::warn!("could not listen for a second start: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHORT: Duration = Duration::from_millis(120);

    #[test]
    fn a_second_start_opens_the_first() {
        let dir = tempfile::tempdir().unwrap();
        let Claim::First(guard) = claim(dir.path()).unwrap() else {
            panic!("nothing else is running");
        };
        let (tx, rx) = std::sync::mpsc::channel();
        guard.on_open(move || tx.send(()).unwrap());
        assert!(matches!(claim(dir.path()).unwrap(), Claim::Running));
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
    }

    #[test]
    fn a_dead_one_leaves_nothing_in_the_way() {
        let dir = tempfile::tempdir().unwrap();
        // Dropping the guard closes both, but leaves the channel's file, as a crash does.
        drop(claim(dir.path()).unwrap());
        assert!(channel::file(dir.path()).exists());
        assert!(matches!(
            claim_within(dir.path(), SHORT).unwrap(),
            Claim::First(_)
        ));
    }

    #[test]
    fn a_silent_one_is_an_error_not_a_second_session() {
        let dir = tempfile::tempdir().unwrap();
        let _held = claim(dir.path()).unwrap();
        std::fs::remove_file(channel::file(dir.path())).unwrap();
        assert!(claim_within(dir.path(), SHORT).is_err());
    }
}
