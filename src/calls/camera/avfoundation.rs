//! AVFoundation (macOS). `ffmpeg` lists screens among the cameras, so no
//! camera asked for may ever open one: only [`screen`] does.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::listing::{self, Listed};
use super::{Camera, Choice, Encoder, Window};

pub(super) const DEVICE: &str = "avfoundation";
pub(super) const SCREEN_DEVICE: &str = DEVICE;
pub(super) const SCREEN_NOT_OPENED: &str = "Allow wasabi to record the screen in System Settings, Privacy & Security, Screen & System Audio Recording";
pub(super) const ENCODERS: &[Encoder] = &[Encoder::VideoToolbox, Encoder::X264, Encoder::OpenH264];
/// Silence here is the question to the person, left unanswered: every other
/// camera would wait on it as long.
pub(super) const NEXT_AFTER_SILENCE: bool = false;
/// The first time, macOS asks the person, and no picture comes until they
/// answer. Turning the camera off still stops it at once.
pub(super) const OPENING: Duration = Duration::from_secs(60);
const NOT_OPENED: &str = super::NOT_OPENED;
const NOT_ALLOWED: &str =
    "Allow wasabi to use the camera in System Settings, Privacy & Security, Camera";

static LISTED: Listed = Listed::new();

/// The cameras and the number `ffmpeg` knows each by.
fn look() -> Option<Vec<(u32, String)>> {
    listing::ask(DEVICE, "").map(|said| parse(&said))
}

fn named(found: &[(u32, String)]) -> Vec<Camera> {
    let mut cameras: Vec<Camera> = found
        .iter()
        .map(|(_, name)| Camera {
            name: name.clone(),
            path: PathBuf::new(),
        })
        .collect();
    listing::tell_apart(&mut cameras);
    for camera in &mut cameras {
        camera.path = camera.name.clone().into();
    }
    cameras
}

pub(super) fn cameras() -> Vec<Camera> {
    LISTED.get(|| named(&look().unwrap_or_default()))
}

pub(super) fn choice(name: &str) -> Choice {
    if name.is_empty() {
        Choice::Default
    } else {
        Choice::Device(name.into())
    }
}

pub(super) fn found(wanted: Option<PathBuf>) -> Option<Vec<PathBuf>> {
    let found = look()?;
    LISTED.put(named(&found));
    Some(order(&found, wanted.as_deref()))
}

/// What to give `-i` for the camera wanted, or else for the system's own
/// choice and then every camera.
pub(super) fn order(found: &[(u32, String)], wanted: Option<&Path>) -> Vec<PathBuf> {
    let cameras = named(found);
    let all: Vec<PathBuf> = found
        .iter()
        .zip(&cameras)
        .map(|((number, name), camera)| target(*number, name, *name != camera.name).into())
        .collect();
    let chosen = wanted.and_then(|w| cameras.iter().position(|c| c.path == w));
    match chosen {
        Some(at) => vec![all[at].clone()],
        None if all.is_empty() => all,
        None => [PathBuf::from("default")].into_iter().chain(all).collect(),
    }
}

/// A camera is asked for by name, which can't turn into a screen if another
/// is unplugged. The number is used only where a name won't do: a second of
/// the same name, or one `ffmpeg` would read as a number or cut at a colon
/// down to nothing.
fn target(number: u32, name: &str, repeated: bool) -> String {
    let start = name.split(':').next().unwrap_or_default();
    let numeral = name
        .trim_start()
        .starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '+');
    if repeated || numeral || start.is_empty() {
        number.to_string()
    } else {
        // A name is matched by its start.
        start.to_owned()
    }
}

/// The video devices in what `-list_devices` prints, without the screens.
pub(super) fn parse(said: &str) -> Vec<(u32, String)> {
    let mut video = false;
    let mut found = Vec::new();
    for line in said.lines() {
        if line.contains("AVFoundation video devices") {
            video = true;
        } else if line.contains("AVFoundation audio devices") {
            video = false;
        } else if video
            && let Some((from, rest)) = line.trim_end().split_once("] [")
            && from.starts_with('[')
            && let Some((number, name)) = rest.split_once("] ")
            && let Ok(number) = number.parse()
            && !name.starts_with("Capture screen")
        {
            // Newer builds add what tells a device apart after its name.
            let name = name.split_once("  [uid:").map_or(name, |(name, _)| name);
            found.push((number, name.to_owned()));
        }
    }
    found
}

fn input(camera: &Path, rate: &str, size: Option<&str>) -> Vec<OsString> {
    let mut args: Vec<OsString> = ["-f", "avfoundation", "-pixel_format", "nv12", "-framerate"]
        .map(OsString::from)
        .into();
    args.push(rate.into());
    if let Some(size) = size {
        args.extend(["-video_size", size].map(OsString::from));
    }
    let mut spec = camera.as_os_str().to_owned();
    // No sound.
    spec.push(":none");
    args.extend(["-i".into(), spec]);
    args
}

pub(super) fn inputs(camera: &Path) -> Vec<Vec<OsString>> {
    vec![
        input(camera, "30", Some("640x480")),
        input(camera, "30", None),
    ]
}

/// A camera that hasn't the mode asked for lists those it has: the smallest
/// that covers our picture at a good rate, at the rate it says.
pub(super) fn other_input(camera: &Path, said: &str) -> Option<Vec<OsString>> {
    let modes = said.lines().filter_map(|line| {
        let (mode, rates) = line.split_once("@[")?;
        let (width, height) = mode.split_whitespace().last()?.split_once('x')?;
        let (width, height): (u32, u32) = (width.parse().ok()?, height.parse().ok()?);
        let rate: f64 = rates
            .split_once("]fps")?
            .0
            .split_whitespace()
            .last()?
            .parse()
            .ok()?;
        Some((width, height, rate))
    });
    let (width, height, rate) = modes.min_by_key(|&(width, height, rate)| {
        let small = width < super::WIDTH || height < super::HEIGHT;
        let area = i64::from(width) * i64::from(height);
        (
            small,
            rate < 23.0,
            if small { -area } else { area },
            -(rate * 1000.0) as i64,
        )
    })?;
    Some(input(
        camera,
        &format!("{rate:.6}"),
        Some(&format!("{width}x{height}")),
    ))
}

pub(super) fn failed(said: &str, timed_out: bool) -> &'static str {
    // Refused, the camera can't be taken as an input; unanswered, nothing
    // comes at all.
    if timed_out || said.contains("Failed to create AV capture input device") {
        NOT_ALLOWED
    } else {
        NOT_OPENED
    }
}

/// A window can't be asked for by itself.
pub(super) fn windows() -> Vec<Window> {
    Vec::new()
}

/// What to give `ffmpeg` for the main screen.
pub(super) fn screen(_window: Option<&str>) -> Result<Vec<OsString>, &'static str> {
    Ok([
        "-f",
        "avfoundation",
        "-pixel_format",
        "nv12",
        "-framerate",
        "20",
        "-capture_cursor",
        "1",
        "-i",
        "Capture screen 0:none",
    ]
    .map(OsString::from)
    .into())
}
