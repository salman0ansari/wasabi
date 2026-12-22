//! Where the decoder is. wasabi's download brings a small ffmpeg of its own,
//! in `lib/wasabi` beside `bin`; a build from source uses the system's.
use std::path::{Path, PathBuf};
use std::process::Command;

/// `ffmpeg` or `ffprobe`: from `WASABI_FFMPEG` (a folder, for trying another
/// build), then our own, then the system's.
pub fn command(program: &str) -> Command {
    let chosen = std::env::var_os("WASABI_FFMPEG").map(PathBuf::from);
    let exe = std::env::current_exe().ok();
    Command::new(find(program, chosen.as_deref(), exe.as_deref()).unwrap_or_else(|| program.into()))
}

fn find(program: &str, chosen: Option<&Path>, exe: Option<&Path>) -> Option<PathBuf> {
    let ours = exe
        .and_then(|exe| Some(exe.parent()?.parent()?.join("lib/wasabi")))
        .map(|dir| dir.join(program));
    chosen
        .map(|dir| dir.join(program))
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
        assert_eq!(find("ffmpeg", None, Some(&exe)), None);
        let ours = dir.path().join("lib/wasabi");
        std::fs::create_dir_all(&ours).unwrap();
        std::fs::write(ours.join("ffmpeg"), b"").unwrap();
        assert_eq!(find("ffmpeg", None, Some(&exe)), Some(ours.join("ffmpeg")));
        assert_eq!(find("ffprobe", None, Some(&exe)), None);
        let chosen = dir.path().join("chosen");
        std::fs::create_dir_all(&chosen).unwrap();
        std::fs::write(chosen.join("ffmpeg"), b"").unwrap();
        assert_eq!(
            find("ffmpeg", Some(&chosen), Some(&exe)),
            Some(chosen.join("ffmpeg"))
        );
    }
}
