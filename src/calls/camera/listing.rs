//! Where listing the cameras means running `ffmpeg`: the list is kept, and
//! looked up again in the background, so that asking for it doesn't wait.

use std::ffi::OsString;
use std::process::{Command, Stdio};
use std::sync::{Condvar, Mutex};
use std::thread;
use std::time::Duration;

use super::{Camera, lists, programs, quiet};
use crate::calls::picture::lock;

/// How long the very first question waits for an answer.
const PATIENCE: Duration = Duration::from_millis(1500);

#[derive(Default)]
struct State {
    cameras: Option<Vec<Camera>>,
    looking: bool,
}

pub(super) struct Listed {
    state: Mutex<State>,
    changed: Condvar,
}

impl Listed {
    pub(super) const fn new() -> Listed {
        Listed {
            state: Mutex::new(State {
                cameras: None,
                looking: false,
            }),
            changed: Condvar::new(),
        }
    }

    /// What was found last, looking again meanwhile.
    pub(super) fn get(
        &'static self,
        look: impl FnOnce() -> Vec<Camera> + Send + 'static,
    ) -> Vec<Camera> {
        let mut state = lock(&self.state);
        if !state.looking {
            state.looking = true;
            thread::spawn(move || self.put(look()));
        }
        if state.cameras.is_none() {
            state = self
                .changed
                .wait_timeout_while(state, PATIENCE, |s| s.cameras.is_none())
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        state.cameras.clone().unwrap_or_default()
    }

    pub(super) fn put(&self, cameras: Vec<Camera>) {
        let mut state = lock(&self.state);
        state.cameras = Some(cameras);
        state.looking = false;
        self.changed.notify_all();
    }
}

/// What `ffmpeg` says when asked to list the devices of `device`; `None` if
/// none here has it. Listing opens no camera.
pub(super) fn ask(device: &str, input: &str) -> Option<String> {
    let program: OsString = programs()
        .into_iter()
        .find(|p| lists(p, "-devices", device))?;
    let mut command = Command::new(program);
    command
        .args(["-hide_banner", "-loglevel", "info", "-nostdin"])
        .args(["-f", device, "-list_devices", "true", "-i", input])
        .stdin(Stdio::null())
        .stdout(Stdio::null());
    quiet(&mut command);
    // It always "fails": there is nothing to read.
    let out = command.output().ok()?;
    Some(String::from_utf8_lossy(&out.stderr).into_owned())
}

/// Number cameras of the same name, so that each can be chosen.
pub(super) fn tell_apart(cameras: &mut [Camera]) {
    let names: Vec<String> = cameras.iter().map(|c| c.name.clone()).collect();
    for (at, camera) in cameras.iter_mut().enumerate() {
        let before = names[..at].iter().filter(|n| **n == camera.name).count();
        if before > 0 {
            camera.name = format!("{} {}", camera.name, before + 1);
        }
    }
}
