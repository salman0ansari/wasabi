//! V4L2, and X11 for the screen. The cameras are read from `/sys`: quick, and nothing is run or opened.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use super::{ANSWER, Camera, Choice, Encoder, NOT_OPENED, Window, run};

/// What `ffmpeg -devices` calls it.
pub(super) const DEVICE: &str = "v4l2";
pub(super) const SCREEN_DEVICE: &str = "x11grab";
pub(super) const SCREEN_NOT_OPENED: &str = "The screen couldn’t be captured";
const WAYLAND: &str = "Sharing the screen needs an X11 session: Wayland isn’t supported yet";
/// Least delay first.
pub(super) const ENCODERS: &[Encoder] = &[
    Encoder::X264,
    Encoder::OpenH264,
    Encoder::Nvenc,
    Encoder::Vaapi,
];
/// A camera that never answers says nothing about the others.
pub(super) const NEXT_AFTER_SILENCE: bool = true;
/// How long a camera may take to give its first frame.
pub(super) const OPENING: Duration = Duration::from_secs(4);

pub(super) fn cameras() -> Vec<Camera> {
    cameras_in(Path::new("/sys/class/video4linux"), Path::new("/dev"))
}

pub(super) fn cameras_in(system: &Path, devices: &Path) -> Vec<Camera> {
    let read = |path: PathBuf| std::fs::read_to_string(path).unwrap_or_default();
    let mut found: Vec<(u32, Camera)> = std::fs::read_dir(system)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let file = entry.file_name().into_string().ok()?;
            let number = file.strip_prefix("video")?.parse().ok()?;
            // A camera's further nodes carry only data about its pictures.
            if read(entry.path().join("index")).trim() != "0" {
                return None;
            }
            let path = devices.join(&file);
            path.exists().then(|| {
                let name = read(entry.path().join("name")).trim().to_owned();
                (number, Camera { name, path })
            })
        })
        .collect();
    found.sort_by_key(|(number, _)| *number);
    found.into_iter().map(|(_, camera)| camera).collect()
}

pub(super) fn choice(name: &str) -> Choice {
    cameras()
        .into_iter()
        .find(|c| c.name == name)
        .map_or(Choice::Default, |c| Choice::Device(c.path))
}

/// The cameras to try, in order.
pub(super) fn found(wanted: Option<PathBuf>) -> Option<Vec<PathBuf>> {
    Some(match wanted {
        Some(path) => vec![path],
        None => cameras().into_iter().map(|c| c.path).collect(),
    })
}

/// The ways to ask `ffmpeg` for this camera, in order.
pub(super) fn inputs(camera: &Path) -> Vec<Vec<OsString>> {
    // A size every camera has; it gives the nearest it can.
    let mut args: Vec<OsString> = [
        "-f",
        "v4l2",
        "-framerate",
        "30",
        "-video_size",
        "640x480",
        "-i",
    ]
    .map(OsString::from)
    .into();
    args.push(camera.into());
    vec![args]
}

/// One more way to try, from what was said about the first.
pub(super) fn other_input(_camera: &Path, _said: &str) -> Option<Vec<OsString>> {
    None
}

/// What to tell the person when no camera would open.
pub(super) fn failed(_said: &str, _timed_out: bool) -> &'static str {
    NOT_OPENED
}

/// What to give `ffmpeg` for the whole screen, or one window.
pub(super) fn screen(window: Option<&str>) -> Result<Vec<OsString>, &'static str> {
    let (wayland, display) = session();
    screen_on(wayland, display, window)
}

fn session() -> (bool, Option<OsString>) {
    let set = |name| std::env::var_os(name).filter(|v| !v.is_empty());
    (set("WAYLAND_DISPLAY").is_some(), set("DISPLAY"))
}

/// Under Wayland X11 may be there too, but sees only its own windows: what it
/// gives is black where the others are.
pub(super) fn screen_on(
    wayland: bool,
    display: Option<OsString>,
    window: Option<&str>,
) -> Result<Vec<OsString>, &'static str> {
    if wayland {
        return Err(WAYLAND);
    }
    let mut args: Vec<OsString> = ["-f", "x11grab", "-framerate", "20", "-draw_mouse", "1"]
        .map(OsString::from)
        .into();
    if let Some(window) = window {
        args.extend(["-window_id".into(), window.into()]);
    }
    args.extend(["-i".into(), display.ok_or(SCREEN_NOT_OPENED)?]);
    Ok(args)
}

/// Asked of `xprop`, which comes with X11. Without it there are none.
pub(super) fn windows() -> Vec<Window> {
    if session().0 {
        return Vec::new();
    }
    let ask = |args: &[&str]| {
        let mut command = Command::new("xprop");
        command.env("LC_ALL", "C.UTF-8").args(args);
        let ran = run(command, 0, ANSWER)?;
        Some(String::from_utf8_lossy(&ran.out).into_owned())
    };
    let Some(list) = ask(&["-root", "-notype", "_NET_CLIENT_LIST"]) else {
        return Vec::new();
    };
    let ids = list.split([' ', ',', '\n']).filter(|w| w.starts_with("0x"));
    ids.filter_map(|id| {
        let said = ask(&[
            "-id",
            id,
            "-notype",
            "_NET_WM_NAME",
            "WM_NAME",
            "WM_CLASS",
            "_NET_WM_STATE",
        ])?;
        window_from(id, &said)
    })
    .collect()
}

/// What `xprop` says of a window, unless it is ours or can't be seen.
pub(super) fn window_from(id: &str, said: &str) -> Option<Window> {
    let value = |name: &str| {
        said.lines()
            .find_map(|l| l.strip_prefix(name)?.strip_prefix(" = "))
    };
    let hidden = value("_NET_WM_STATE").is_some_and(|s| s.contains("_NET_WM_STATE_HIDDEN"));
    if hidden || value("WM_CLASS").is_some_and(|c| c.contains("\"wasabi\"")) {
        return None;
    }
    let number = u32::from_str_radix(id.strip_prefix("0x")?, 16).ok()?;
    let title = value("_NET_WM_NAME").or_else(|| value("WM_NAME"))?;
    let title = title.strip_prefix('"')?.strip_suffix('"')?;
    let title = title.replace("\\\"", "\"").replace("\\\\", "\\");
    (!title.is_empty()).then(|| Window {
        id: number.to_string(),
        title,
    })
}
