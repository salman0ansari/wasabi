//! A port on this machine only, written to a file in the data folder with a
//! token. Only who can read that file (the user, in their own folder) can ask
//! the window to show: the port alone is open to anyone on the machine.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Both sides are on this machine: longer than this and nobody is there.
const WAIT: Duration = Duration::from_millis(500);
/// The token's length as written, in hex.
const TOKEN: usize = 64;
const ANSWER: &[u8; 2] = b"ok";

pub fn file(dir: &Path) -> PathBuf {
    dir.join("open.port")
}

/// Ask the wasabi listening for `dir` to show itself. True if it answered.
pub fn call(dir: &Path) -> bool {
    let Ok(written) = std::fs::read_to_string(file(dir)) else {
        return false;
    };
    let mut parts = written.split_whitespace();
    let (Some(port), Some(pid), Some(token)) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    let (Ok(port), Ok(pid)) = (port.parse::<u16>(), pid.parse()) else {
        return false;
    };
    // Windows lets only the program just started come to the front; pass
    // that on to the one that has the window.
    rune::allow_foreground(Some(pid));
    ask(port, token).unwrap_or(false)
}

fn ask(port: u16, token: &str) -> io::Result<bool> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let mut stream = TcpStream::connect_timeout(&address, WAIT)?;
    stream.set_read_timeout(Some(WAIT * 2))?;
    stream.write_all(token.as_bytes())?;
    let mut answer = [0; 2];
    stream.read_exact(&mut answer)?;
    Ok(&answer == ANSWER)
}

pub struct Listener {
    socket: TcpListener,
    token: String,
}

pub fn listen(dir: &Path) -> io::Result<Listener> {
    let path = file(dir);
    let _ = std::fs::remove_file(&path);
    let socket = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let mut random = [0; TOKEN / 2];
    getrandom::fill(&mut random).map_err(|e| io::Error::other(e.to_string()))?;
    let token: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let written = format!(
        "{} {} {token}",
        socket.local_addr()?.port(),
        std::process::id()
    );
    // Whole or not at all, for a start reading it right now.
    let part = path.with_extension("part");
    std::fs::write(&part, written)?;
    std::fs::rename(part, path)?;
    Ok(Listener { socket, token })
}

impl Listener {
    /// Call `open` for every second start, for as long as the process runs.
    pub fn serve(self, open: impl Fn()) {
        for stream in self.socket.incoming() {
            match stream {
                Ok(mut stream) => {
                    if self.knows(&mut stream).unwrap_or(false) {
                        let _ = stream.write_all(ANSWER);
                        open();
                    }
                }
                // Out of file handles, say: don't spin.
                Err(_) => std::thread::sleep(Duration::from_secs(1)),
            }
        }
    }

    fn knows(&self, stream: &mut TcpStream) -> io::Result<bool> {
        stream.set_read_timeout(Some(WAIT))?;
        let mut sent = [0; TOKEN];
        stream.read_exact(&mut sent)?;
        Ok(sent[..] == *self.token.as_bytes())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_token_opens_the_window() {
        let dir = tempfile::tempdir().unwrap();
        let listener = listen(dir.path()).unwrap();
        let port = listener.socket.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || listener.serve(move || tx.send(()).unwrap()));
        assert!(!ask(port, &"0".repeat(TOKEN)).unwrap_or(false));
        assert!(rx.try_recv().is_err());
        assert!(call(dir.path()));
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
    }
}
