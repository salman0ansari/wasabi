//! DirectShow (Windows), and GDI for the screen.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::listing::{self, Listed};
use super::{ANSWER, Camera, Choice, Encoder, Window, run};

pub(super) const DEVICE: &str = "dshow";
pub(super) const SCREEN_DEVICE: &str = "gdigrab";
pub(super) const SCREEN_NOT_OPENED: &str = "The screen couldn’t be captured";
/// Windows' own first: it is what our `ffmpeg` has.
pub(super) const ENCODERS: &[Encoder] = &[
    Encoder::MediaFoundation,
    Encoder::Nvenc,
    Encoder::Qsv,
    Encoder::Amf,
    Encoder::X264,
    Encoder::OpenH264,
];
/// A camera that never answers says nothing about the others.
pub(super) const NEXT_AFTER_SILENCE: bool = true;
/// DirectShow cameras can be slow to start.
pub(super) const OPENING: Duration = Duration::from_secs(10);
const NOT_OPENED: &str =
    "The camera couldn’t be opened. It may be in use, or turned off in Windows privacy settings";

static LISTED: Listed = Listed::new();

fn look() -> Option<Vec<Camera>> {
    listing::ask(DEVICE, "dummy").map(|said| parse(&said))
}

pub(super) fn cameras() -> Vec<Camera> {
    LISTED.get(|| look().unwrap_or_default())
}

/// The name is looked up when the camera is opened, off the caller's thread.
pub(super) fn choice(name: &str) -> Choice {
    if name.is_empty() {
        Choice::Default
    } else {
        Choice::Device(name.into())
    }
}

pub(super) fn found(wanted: Option<PathBuf>) -> Option<Vec<PathBuf>> {
    let cameras = look()?;
    LISTED.put(cameras.clone());
    Some(order(cameras, wanted.as_deref()))
}

/// The camera wanted, or else all of them, those plugged in before those
/// made of software (which may only show a logo).
pub(super) fn order(mut cameras: Vec<Camera>, wanted: Option<&Path>) -> Vec<PathBuf> {
    if let Some(wanted) = wanted
        && let Some(camera) = cameras
            .iter()
            .find(|c| c.path == wanted || Path::new(&c.name) == wanted)
    {
        return vec![camera.path.clone()];
    }
    cameras.sort_by_key(|c| c.path.to_string_lossy().starts_with("@device_sw"));
    cameras.into_iter().map(|c| c.path).collect()
}

/// The video devices in what `-list_devices` prints. `path` is what opens
/// one: the "alternative name", which no two share and which has no colon.
pub(super) fn parse(said: &str) -> Vec<Camera> {
    let mut found: Vec<Camera> = Vec::new();
    // Older builds say the kind in a heading, newer ones beside each name.
    let mut heading_audio = false;
    // Whether the last name was a camera's, so the next line is about it.
    let mut last = false;
    for line in said.lines() {
        let line = match line.trim_end().split_once("] ") {
            Some((from, rest)) if from.starts_with('[') => rest,
            _ => line.trim_end(),
        }
        .trim_start();
        if line.starts_with("DirectShow audio devices") {
            heading_audio = true;
        } else if line.starts_with("DirectShow video devices") {
            heading_audio = false;
        } else if let Some(alternative) = line.strip_prefix("Alternative name \"") {
            let alternative = alternative.strip_suffix('"').unwrap_or(alternative);
            if let Some(camera) = found.last_mut().filter(|_| last) {
                // One with no kinds listed is told apart by its class.
                if alternative.contains("{33D9A762-") {
                    found.pop();
                } else {
                    camera.path = alternative.into();
                }
            }
            last = false;
        } else if let Some((name, kinds)) = line.strip_prefix('"').and_then(|l| l.rsplit_once('"'))
        {
            let kinds = kinds.trim();
            last = !heading_audio
                && (kinds.is_empty() || kinds.contains("video") || kinds == "(none)");
            if last {
                found.push(Camera {
                    name: name.to_owned(),
                    path: name.into(),
                });
            }
        }
    }
    listing::tell_apart(&mut found);
    found
}

pub(super) fn inputs(camera: &Path) -> Vec<Vec<OsString>> {
    // A camera has fixed modes: two common ones, then whatever it starts
    // with. The picture is scaled and thinned out afterwards in any case.
    [Some("640x480"), Some("1280x720"), None]
        .map(|size| {
            let mut args: Vec<OsString> = ["-f", "dshow", "-rtbufsize", "16M"]
                .map(OsString::from)
                .into();
            if let Some(size) = size {
                args.extend(["-framerate", "30", "-video_size", size].map(OsString::from));
            }
            let mut input = OsString::from("video=");
            input.push(camera);
            args.extend(["-i".into(), input]);
            args
        })
        .into()
}

pub(super) fn other_input(_camera: &Path, _said: &str) -> Option<Vec<OsString>> {
    None
}

pub(super) fn failed(_said: &str, _timed_out: bool) -> &'static str {
    NOT_OPENED
}

/// What to give `ffmpeg` for the whole screen, or one window.
pub(super) fn screen(window: Option<&str>) -> Result<Vec<OsString>, &'static str> {
    let what = window.map_or_else(|| "desktop".to_owned(), |w| format!("hwnd={w}"));
    let args = [
        "-f",
        "gdigrab",
        "-framerate",
        "20",
        "-draw_mouse",
        "1",
        "-i",
    ];
    let mut args: Vec<OsString> = args.map(OsString::from).into();
    args.push(what.into());
    Ok(args)
}

/// Names and numbers of the windows of other programs, one to a line.
const WINDOWS: &str = "[Console]::OutputEncoding = [Text.Encoding]::UTF8; \
    Get-Process | Where-Object { $_.MainWindowHandle -ne 0 -and $_.MainWindowTitle } | \
    ForEach-Object { \"$($_.Id) $($_.MainWindowHandle) $($_.MainWindowTitle)\" }";

pub(super) fn windows() -> Vec<Window> {
    let mut command = Command::new("powershell.exe");
    command.args(["-NoProfile", "-NonInteractive", "-Command", WINDOWS]);
    run(command, 0, ANSWER).map_or_else(Vec::new, |ran| {
        windows_from(&String::from_utf8_lossy(&ran.out), std::process::id())
    })
}

pub(super) fn windows_from(said: &str, ours: u32) -> Vec<Window> {
    said.lines()
        .filter_map(|line| {
            let mut parts = line.trim().splitn(3, ' ');
            let process: u32 = parts.next()?.parse().ok()?;
            let id: u64 = parts.next()?.parse().ok()?;
            let title = parts.next()?.trim().to_owned();
            (process != ours && !title.is_empty()).then(|| Window {
                id: id.to_string(),
                title,
            })
        })
        .collect()
}
