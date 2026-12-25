//! A Unix socket in the data folder.

use std::io;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Where the socket for the data folder `dir` is.
pub fn file(dir: &Path) -> PathBuf {
    let path = dir.join("open.sock");
    // A socket's path is short on macOS, and `Application Support` plus a
    // long user name can pass it. The temporary folder is the user's own.
    #[cfg(target_os = "macos")]
    if path.as_os_str().len() >= 104 {
        use sha2::{Digest, Sha256};
        let name: String = Sha256::digest(dir.as_os_str().as_encoded_bytes())[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        return std::env::temp_dir().join(format!("wasabi-{name}.sock"));
    }
    path
}

/// Ask the wasabi listening for `dir` to show itself. True if one is there.
pub fn call(dir: &Path) -> bool {
    UnixStream::connect(file(dir)).is_ok()
}

pub struct Listener(UnixListener);

pub fn listen(dir: &Path) -> io::Result<Listener> {
    let path = file(dir);
    let _ = std::fs::remove_file(&path);
    UnixListener::bind(path).map(Listener)
}

impl Listener {
    /// Call `open` for every second start, for as long as the process runs.
    pub fn serve(self, open: impl Fn()) {
        for call in self.0.incoming() {
            match call {
                Ok(_) => open(),
                // Out of file handles, say: don't spin.
                Err(_) => std::thread::sleep(Duration::from_secs(1)),
            }
        }
    }
}
