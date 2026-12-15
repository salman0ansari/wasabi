//! Opt-in supervision of the separately built, inert, logged-out fixture host.
//! No transport is wired to Studio. The ordinary app never enters this code.
use std::{
    fmt,
    fs::File,
    io::{self, Read, Write},
    os::{fd::AsRawFd, unix::fs::PermissionsExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use eframe::egui::{self, Context};
use rustix::{
    fs::{self, CWD, MemfdFlags, Mode, OFlags, SealFlags},
    io::Errno,
};
use sha2::{Digest, Sha256};

use crate::shell::Studio;

const NAME: &str = "wasabi-closed-fixture-host";
const PIN: Option<&str> = option_env!("WASABI_FENCED_CLIENT_HOST_SHA256");
const MAX_HOST_BYTES: u64 = 64 * 1024 * 1024;
const READY: &[u8] = b"WASABI_FIXTURE_HOST_V1 READY\n";
const STOP: &[u8] = b"WASABI_FIXTURE_HOST_V1 STOP\n";
const STOPPED: &[u8] = b"WASABI_FIXTURE_HOST_V1 STOPPED\n";
const START_TIMEOUT: Duration = Duration::from_secs(5);
const STOP_TIMEOUT: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(10);
const LOGGED_OUT: &str = "Logged out · Local fixture only · No delivery";
const UNAVAILABLE: &str = "Fixture host unavailable · Local only · No delivery";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Error {
    Pin,
    Sibling,
    Digest,
    Staging,
    Scratch,
    OpenStudio,
    Spawn,
    Pipe,
    Protocol,
    Exit,
    Timeout,
    MissingFrame,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Pin => "This Studio build does not have a valid fixture-host SHA-256 pin.",
            Self::Sibling => "The verified fixture host must be a bounded regular sibling file.",
            Self::Digest => "The fixture host does not match this Studio build.",
            Self::Staging => "Could not stage a sealed executable for the fixture host.",
            Self::Scratch => "Could not create or remove the private fixture scratch directory.",
            Self::OpenStudio => "Could not open the fixture's temporary SQLite preview.",
            Self::Spawn => "Could not start the verified fixture host.",
            Self::Pipe => "The fixture host control pipe failed.",
            Self::Protocol => "The fixture host did not follow the closed control protocol.",
            Self::Exit => "The fixture host exited unexpectedly.",
            Self::Timeout => "The fixture host did not acknowledge before the deadline.",
            Self::MissingFrame => "The fixture's logged-out Studio frame did not render.",
        })
    }
}
impl fmt::Debug for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}
impl std::error::Error for Error {}

fn digest_pin(value: Option<&str>) -> Result<[u8; 32], Error> {
    let value = value.ok_or(Error::Pin)?.as_bytes();
    if value.len() != 64 {
        return Err(Error::Pin);
    }
    let digit = |ch| match ch {
        b'0'..=b'9' => Ok(ch - b'0'),
        b'a'..=b'f' => Ok(ch - b'a' + 10),
        _ => Err(Error::Pin),
    };
    let mut digest = [0; 32];
    for (out, hex) in digest.iter_mut().zip(value.chunks_exact(2)) {
        *out = (digit(hex[0])? << 4) | digit(hex[1])?;
    }
    Ok(digest)
}

fn sibling(directory: &Path) -> Result<File, Error> {
    let base = fs::openat(
        CWD,
        directory,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| Error::Sibling)?;
    // Inspect an O_PATH inode first. Neither opening a FIFO/device nor
    // following a same-name symlink is permitted even before hashing.
    let fd = fs::openat(
        &base,
        NAME,
        OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| Error::Sibling)?;
    let file = File::from(fd);
    let metadata = file.metadata().map_err(|_| Error::Sibling)?;
    if !metadata.is_file() || !(64..=MAX_HOST_BYTES).contains(&metadata.len()) {
        return Err(Error::Sibling);
    }
    // Reopen this same regular inode; a sibling swap cannot affect the FD.
    File::open(fd_path(&file)).map_err(|_| Error::Sibling)
}

fn fd_path(file: &File) -> PathBuf {
    PathBuf::from(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

fn stage(mut source: File, expected: [u8; 32]) -> Result<File, Error> {
    let flags = MemfdFlags::CLOEXEC | MemfdFlags::ALLOW_SEALING;
    // Older kernels did not require/recognize MFD_EXEC. Any other failure
    // remains closed; there is never a pathname/executable fallback.
    let fd = match fs::memfd_create(NAME, flags | MemfdFlags::EXEC) {
        Err(Errno::INVAL) => fs::memfd_create(NAME, flags),
        result => result,
    }
    .map_err(|_| Error::Staging)?;
    let mut staged = File::from(fd);
    let mut magic = [0; 4];
    source.read_exact(&mut magic).map_err(|_| Error::Sibling)?;
    if &magic != b"\x7fELF" {
        return Err(Error::Sibling);
    }
    let mut hash = Sha256::new();
    hash.update(magic);
    staged.write_all(&magic).map_err(|_| Error::Staging)?;
    let mut total = magic.len() as u64;
    let mut block = [0; 32_768];
    loop {
        let n = source.read(&mut block).map_err(|_| Error::Sibling)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if total > MAX_HOST_BYTES {
            return Err(Error::Sibling);
        }
        hash.update(&block[..n]);
        staged.write_all(&block[..n]).map_err(|_| Error::Staging)?;
    }
    let actual: [u8; 32] = hash.finalize().into();
    if actual != expected {
        return Err(Error::Digest);
    }
    fs::fchmod(&staged, Mode::RUSR | Mode::XUSR).map_err(|_| Error::Staging)?;
    fs::fcntl_add_seals(
        &staged,
        SealFlags::WRITE | SealFlags::GROW | SealFlags::SHRINK | SealFlags::SEAL,
    )
    .map_err(|_| Error::Staging)?;
    // Reopen the same now immutable inode read-only, and release the
    // writable FD before exec (Linux rejects writable executable handles).
    let readonly = File::open(fd_path(&staged)).map_err(|_| Error::Staging)?;
    drop(staged);
    Ok(readonly)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ProcessState {
    Running,
    Finished,
    Failed,
}

struct Transcript {
    expected: &'static [u8],
    used: usize,
    eof: bool,
}
impl Transcript {
    fn new(expected: &'static [u8]) -> Self {
        Self {
            expected,
            used: 0,
            eof: false,
        }
    }
    fn bytes(&mut self, data: &[u8]) -> Result<(), Error> {
        let end = self.used + data.len();
        if self.eof || self.expected.get(self.used..end) != Some(data) {
            return Err(Error::Protocol);
        }
        self.used = end;
        Ok(())
    }
    fn complete(&self, process: ProcessState, expired: bool) -> Result<bool, Error> {
        if expired {
            return Err(Error::Timeout);
        }
        let matched = self.used == self.expected.len();
        if self.eof && !matched {
            return Err(Error::Protocol);
        }
        match (self.expected == READY, process, matched, self.eof) {
            (true, ProcessState::Running, true, false)
            | (false, ProcessState::Finished, true, true) => Ok(true),
            (true, ProcessState::Finished | ProcessState::Failed, ..)
            | (_, ProcessState::Failed, ..)
            | (true, _, _, true) => Err(Error::Exit),
            _ => Ok(false),
        }
    }
}

struct ChildGuard {
    child: Child,
    reaped: bool,
}
impl ChildGuard {
    fn state(&mut self) -> Result<ProcessState, Error> {
        match self.child.try_wait().map_err(|_| Error::Exit)? {
            None => Ok(ProcessState::Running),
            Some(status) => {
                self.reaped = true;
                Ok(if status.success() {
                    ProcessState::Finished
                } else {
                    ProcessState::Failed
                })
            }
        }
    }
}
impl Drop for ChildGuard {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

struct Supervisor {
    guard: ChildGuard,
    input: Option<ChildStdin>,
    output: ChildStdout,
}
impl Supervisor {
    fn spawn(image: File, cwd: &Path) -> Result<Self, Error> {
        // This is a known inherited CLOEXEC descriptor, not a second
        // untrusted path lookup. It remains open through the exec syscall.
        let child = Command::new(fd_path(&image))
            .current_dir(cwd)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Error::Spawn)?;
        let mut guard = ChildGuard {
            child,
            reaped: false,
        };
        let input = guard.child.stdin.take().ok_or(Error::Pipe)?;
        let output = guard.child.stdout.take().ok_or(Error::Pipe)?;
        fs::fcntl_setfl(&input, OFlags::NONBLOCK).map_err(|_| Error::Pipe)?;
        fs::fcntl_setfl(&output, OFlags::NONBLOCK).map_err(|_| Error::Pipe)?;
        let mut session = Self {
            guard,
            input: Some(input),
            output,
        };
        session.await_signal(READY, START_TIMEOUT)?;
        Ok(session)
    }

    fn read(&mut self, buf: &mut [u8]) -> Result<Option<usize>, Error> {
        match self.output.read(buf) {
            Ok(n) => Ok(Some(n)),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                Ok(None)
            }
            Err(_) => Err(Error::Pipe),
        }
    }

    fn await_signal(&mut self, token: &'static [u8], timeout: Duration) -> Result<(), Error> {
        let deadline = Instant::now() + timeout;
        let mut parser = Transcript::new(token);
        let mut buf = [0; 64];
        loop {
            if !parser.eof
                && let Some(size) = self.read(&mut buf)?
            {
                if size == 0 {
                    parser.eof = true;
                } else {
                    parser.bytes(&buf[..size])?;
                }
            }
            let now = Instant::now();
            if parser.complete(self.guard.state()?, now >= deadline)? {
                return Ok(());
            }
            thread::sleep(POLL.min(deadline.saturating_duration_since(now)));
        }
    }

    /// One nonblocking idle probe per real GUI frame. Unexpected output
    /// is never consumed as a subsequent STOPPED acknowledgement.
    fn healthy(&mut self) -> Result<(), Error> {
        match self.read(&mut [0; 1])? {
            Some(0) => Err(Error::Exit),
            Some(_) => Err(Error::Protocol),
            None if self.guard.state()? == ProcessState::Running => Ok(()),
            None => Err(Error::Exit),
        }
    }

    fn stop(mut self) -> Result<(), Error> {
        self.healthy()?;
        let mut input = self.input.take().ok_or(Error::Pipe)?;
        // One fixed sub-PIPE_BUF control record, on an empty nonblocking pipe.
        input.write_all(STOP).map_err(|_| Error::Pipe)?;
        drop(input);
        self.await_signal(STOPPED, STOP_TIMEOUT)
    }
}

fn private_scratch() -> Result<tempfile::TempDir, Error> {
    // No environment/caller-selected profile or worker CWD, and create
    // owner-only at the filesystem boundary instead of tightening it later.
    tempfile::Builder::new()
        .prefix("wasabi-fenced-fixture-")
        .permissions(std::fs::Permissions::from_mode(0o700))
        .tempdir_in("/tmp")
        .map_err(|_| Error::Scratch)
}

pub(crate) struct FencedStudio {
    studio: Studio,
    host: Option<Supervisor>,
    // Keep both alive until full application teardown; only this owned
    // directory (never existing preview or account paths) is removed.
    scratch: Option<tempfile::TempDir>,
    host_failed: bool,
}

impl FencedStudio {
    pub(crate) fn open() -> Result<Self, Error> {
        let expected = digest_pin(PIN)?;
        let exe = std::env::current_exe()
            .and_then(|path| path.canonicalize())
            .map_err(|_| Error::Sibling)?;
        let image = stage(sibling(exe.parent().ok_or(Error::Sibling)?)?, expected)?;
        let scratch = private_scratch()?;
        let studio = Studio::open_durable(&scratch.path().join("sqlite-fixture"))
            .map_err(|_| Error::OpenStudio)?;
        let host = Supervisor::spawn(image, scratch.path())?;
        Ok(Self {
            studio,
            host: Some(host),
            scratch: Some(scratch),
            host_failed: false,
        })
    }

    fn show(&mut self, ctx: &Context) {
        if self
            .host
            .as_mut()
            .is_some_and(|host| host.healthy().is_err())
        {
            self.host = None;
            self.host_failed = true;
        }
        egui::TopBottomPanel::top("fenced-client-fixture").show(ctx, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.strong("Fenced Client preview");
                ui.label(if self.host.is_some() {
                    LOGGED_OUT
                } else {
                    UNAVAILABLE
                });
                if self.host_failed {
                    ui.label("Fixture host stopped; no Client is active.");
                }
            });
        });
        self.studio.show(ctx);
        if self.host.is_some() {
            ctx.request_repaint_after(Duration::from_millis(90));
        }
    }

    fn shutdown(&mut self) -> Result<(), Error> {
        let host = match self.host.take() {
            Some(host) => host.stop(),
            None if self.host_failed => Err(Error::Exit),
            None => Ok(()),
        };
        eframe::App::on_exit(&mut self.studio, None);
        let profile = self.scratch.take().map_or(Ok(()), |scratch| {
            scratch.close().map_err(|_| Error::Scratch)
        });
        host.and(profile)
    }
}

impl eframe::App for FencedStudio {
    fn update(&mut self, ctx: &Context, _: &mut eframe::Frame) {
        self.show(ctx);
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) {
        if let Err(error) = self.shutdown() {
            eprintln!("Fenced Client preview: {error}");
        }
    }
}

impl Drop for FencedStudio {
    fn drop(&mut self) {
        if self.scratch.is_some() {
            // Also cover eframe failure before App::on_exit.
            let _ = self.shutdown();
        }
    }
}

pub(crate) fn check() -> Result<(), Error> {
    let mut app = FencedStudio::open()?;
    let ctx = Context::default();
    let label_in_shape = |shape: &egui::Shape| has_text(shape, LOGGED_OUT, true);
    for _ in 0..2 {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 800.0),
            )),
            ..Default::default()
        };
        let frame = ctx.run(input, |ctx| app.show(ctx));
        if !frame.shapes.iter().any(|item| label_in_shape(&item.shape))
            || !frame
                .shapes
                .iter()
                .any(|item| has_text(&item.shape, "SQLite preview · Delivery off", false))
        {
            return Err(Error::MissingFrame);
        }
        if app.host.is_none() {
            return Err(Error::Exit);
        }
    }
    app.shutdown()?;
    println!("Fenced Client fixture: READY · logged-out Studio frames · STOPPED");
    Ok(())
}

fn has_text(shape: &egui::Shape, expected: &str, exact: bool) -> bool {
    match shape {
        egui::Shape::Text(label) if exact => label.galley.text() == expected,
        egui::Shape::Text(label) => label.galley.text().starts_with(expected),
        egui::Shape::Vec(items) => items.iter().any(|shape| has_text(shape, expected, exact)),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
