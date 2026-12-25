//! Where the decoder is. wasabi's download brings a small ffmpeg of its own
//! (on Linux in `lib/wasabi` beside `bin`, on macOS in the app's
//! `Resources`, on Windows beside `wasabi.exe`); a build from source uses the
//! system's.
use std::env::consts::EXE_SUFFIX;
use std::path::{Path, PathBuf};
use std::process::Command;

/// `ffmpeg` or `ffprobe`: from `WASABI_FFMPEG` (a folder, for trying another
/// build), then our own, then the system's.
pub fn command(program: &str) -> Command {
    let chosen = std::env::var_os("WASABI_FFMPEG").map(PathBuf::from);
    let exe = std::env::current_exe().ok();
    let found = find(program, chosen.as_deref(), exe.as_deref());
    let mut command = Command::new(found.unwrap_or_else(|| program.into()));
    no_console(&mut command);
    command
}

/// Without this each child of a program with no console opens one.
#[cfg(windows)]
fn no_console(command: &mut Command) {
    use std::os::windows::process::CommandExt;
    command.creation_flags(rune::process::CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn no_console(_: &mut Command) {}

/// Where our own are, for the program at `exe`.
fn bundled(exe: &Path) -> Option<PathBuf> {
    let beside = exe.parent()?;
    if cfg!(windows) {
        Some(beside.into())
    } else if cfg!(target_os = "macos") {
        Some(beside.parent()?.join("Resources"))
    } else {
        Some(beside.parent()?.join("lib/wasabi"))
    }
}

fn find(program: &str, chosen: Option<&Path>, exe: Option<&Path>) -> Option<PathBuf> {
    let file = format!("{program}{EXE_SUFFIX}");
    let ours = exe.and_then(bundled).map(|dir| dir.join(&file));
    chosen
        .map(|dir| dir.join(&file))
        .into_iter()
        .chain(ours)
        .find(|path| path.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn our_own_comes_before_the_systems() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("bin/wasabi");
        let ffmpeg = format!("ffmpeg{EXE_SUFFIX}");
        assert_eq!(find("ffmpeg", None, Some(&exe)), None);
        let ours = bundled(&exe).unwrap();
        std::fs::create_dir_all(&ours).unwrap();
        std::fs::write(ours.join(&ffmpeg), b"").unwrap();
        assert_eq!(find("ffmpeg", None, Some(&exe)), Some(ours.join(&ffmpeg)));
        assert_eq!(find("ffprobe", None, Some(&exe)), None);
        let chosen = dir.path().join("chosen");
        std::fs::create_dir_all(&chosen).unwrap();
        std::fs::write(chosen.join(&ffmpeg), b"").unwrap();
        assert_eq!(
            find("ffmpeg", Some(&chosen), Some(&exe)),
            Some(chosen.join(&ffmpeg))
        );
    }
}
