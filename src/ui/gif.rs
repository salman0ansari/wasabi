//! GIFs play by themselves in the chat, over and over and without sound,
//! while they're on screen. WhatsApp sends them as short videos.
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use rune::Pixels;

use super::Wasabi;
use super::rt::Task;
use crate::media::LoadError;
use crate::model::{Kind, MediaKey, Message};
use crate::video::{self, Playback};
use crate::wa::Command;

/// How many play at once: each has its own decoder.
const MOST: usize = 4;
/// Longer side they're decoded at, sharp enough for a bubble.
const LONGEST: u32 = 576;
/// How often a download that couldn't start is tried again.
const TRIES: u8 = 5;

/// The GIFs on screen, by row.
#[derive(Default)]
pub(super) struct Gifs(BTreeMap<i64, Gif>);

struct Gif {
    key: MediaKey,
    pixels: Pixels,
    tries: u8,
    state: State,
}

enum State {
    Waiting,
    /// Holds the download, which stops if the GIF leaves the screen.
    Loading {
        _task: Option<Task>,
    },
    Playing {
        playback: Playback,
        ready: bool,
    },
    Failed,
}

/// What a GIF's tile shows.
pub(super) enum Look {
    /// Its small picture and a play button, like any video.
    Still,
    Loading,
    Moving(Pixels),
}

impl Gifs {
    pub fn clear(&mut self) {
        self.0.clear();
    }

    /// The next to load: one at a time, so a download someone asked for
    /// always finds room.
    fn next(&self) -> Option<i64> {
        let busy = |g: &&Gif| matches!(g.state, State::Loading { .. } | State::Playing { .. });
        let loading = |g: &Gif| matches!(g.state, State::Loading { .. });
        if self.0.values().any(loading) || self.0.values().filter(busy).count() >= MOST {
            return None;
        }
        self.0
            .iter()
            .find(|(_, g)| matches!(g.state, State::Waiting))
            .map(|(row, _)| *row)
    }
}

impl Wasabi {
    /// Whether GIFs load and move without being asked.
    fn gifs_move(&self) -> bool {
        !self.reduced_motion.get() && self.settings.animate_stickers && self.settings.auto_photos
    }

    /// How a GIF looks now. Also stops the ones nobody is watching.
    pub(super) fn gif(&self, message: &Message) -> Look {
        let Some(gif) = self.gifs.0.get(&message.row) else {
            return Look::Still;
        };
        if !self.gifs_move() {
            if let State::Playing { playback, .. } = &gif.state {
                playback.set_paused(true);
            }
            return Look::Still;
        }
        match &gif.state {
            State::Playing { playback, ready } => {
                let hidden =
                    self.viewer.is_some() || self.status.is_some() || self.call_screen_open();
                playback.set_paused(hidden || !self.focused);
                if *ready {
                    Look::Moving(gif.pixels.clone())
                } else {
                    Look::Loading
                }
            }
            State::Failed => Look::Still,
            _ => Look::Loading,
        }
    }

    /// A GIF came on screen, or left it.
    pub(super) fn gif_seen(&mut self, key: MediaKey, visible: bool) {
        if visible {
            self.gifs.0.entry(key.row).or_insert_with(|| Gif {
                key,
                pixels: Pixels::new(),
                tries: 0,
                state: State::Waiting,
            });
        } else {
            self.gifs.0.remove(&key.row);
        }
        self.start_gifs();
    }

    /// Only the rows `visible` of the open chat are on screen now. A row that
    /// goes away in one jump doesn't say so itself.
    pub(super) fn stop_gifs_outside(&mut self, visible: &std::ops::Range<usize>) {
        if self.gifs.0.is_empty() {
            return;
        }
        let Some(thread) = &self.thread else { return };
        let end = visible.end.min(thread.messages.len());
        let shown = &thread.messages[visible.start.min(end)..end];
        self.gifs
            .0
            .retain(|row, _| shown.iter().any(|m| m.row == *row));
        self.start_gifs();
    }

    /// Load the next GIF waiting, if there's room for it.
    pub(super) fn start_gifs(&mut self) {
        if !self.gifs_move() {
            return;
        }
        let Some(row) = self.gifs.next() else { return };
        let Some(key) = self.gifs.0.get(&row).map(|g| g.key.clone()) else {
            return;
        };
        let (reply, result) = tokio::sync::oneshot::channel();
        let _ = self.commands.send(Command::GetFile {
            key,
            kind: Kind::Video,
            reply,
        });
        let account = self.paths.account.clone();
        let task = self.wait(
            async move {
                let data = result.await.unwrap_or(Err(LoadError::Unavailable))?;
                tokio::task::spawn_blocking(move || {
                    video::Private::new(&data.bytes, Some(&account))
                        .map_err(|_| LoadError::Unavailable)
                })
                .await
                .unwrap_or(Err(LoadError::Unavailable))
            },
            move |this, file, _| this.gif_arrived(row, file),
        );
        if let Some(gif) = self.gifs.0.get_mut(&row) {
            gif.state = State::Loading { _task: Some(task) };
        }
    }

    fn gif_arrived(&mut self, row: i64, file: Result<video::Private, LoadError>) {
        let app = self.app.clone();
        let Some(gif) = self.gifs.0.get_mut(&row) else {
            return;
        };
        match file {
            Ok(file) => {
                let pixels = gif.pixels.clone();
                let options = video::Options {
                    looped: true,
                    volume: 0.,
                    muted: true,
                    longest: LONGEST,
                };
                let playback = video::play(
                    Arc::new(file),
                    options,
                    move |width, height, rgba| pixels.set(width, height, rgba),
                    move || {
                        app.update_if(move |this, _| this.gif_moved(row));
                    },
                );
                gif.state = State::Playing {
                    playback,
                    ready: false,
                };
            }
            // Busy or offline: again in a while.
            Err(LoadError::Retry) if gif.tries < TRIES => {
                gif.tries += 1;
                let wait = Duration::from_secs(2 * u64::from(gif.tries));
                let again = self.after(wait, move |this, _| {
                    if let Some(gif) = this.gifs.0.get_mut(&row) {
                        gif.state = State::Waiting;
                    }
                    this.start_gifs();
                });
                if let Some(gif) = self.gifs.0.get_mut(&row) {
                    gif.state = State::Loading { _task: Some(again) };
                }
                return;
            }
            Err(_) => gif.state = State::Failed,
        }
        self.start_gifs();
    }

    /// Whether the chat has to be drawn again: its frames draw themselves,
    /// so only for the first, or a failure.
    fn gif_moved(&mut self, row: i64) -> bool {
        let Some(gif) = self.gifs.0.get_mut(&row) else {
            return false;
        };
        let State::Playing { playback, ready } = &mut gif.state else {
            return false;
        };
        let status = playback.status();
        if status.error.is_some() {
            gif.state = State::Failed;
            self.start_gifs();
            return true;
        }
        status.ready && !std::mem::replace(ready, true)
    }
}

/// A GIF's size in a bubble `width` wide: its own shape, within reason.
pub(super) fn size(shape: Option<(u32, u32)>, width: f32, otherwise: f32) -> (f32, f32) {
    let height = shape.map_or(otherwise, |(w, h)| {
        (width * h as f32 / w as f32).clamp(width * 0.35, width * 1.3)
    });
    (width, height.round())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gifs(rows: &[i64]) -> Gifs {
        let gif = |row| Gif {
            key: MediaKey {
                row,
                chat: "a".into(),
                id: String::new(),
                sender: String::new(),
            },
            pixels: Pixels::new(),
            tries: 0,
            state: State::Waiting,
        };
        Gifs(rows.iter().map(|&row| (row, gif(row))).collect())
    }

    #[test]
    fn one_loads_at_a_time_and_few_play() {
        let playing = || {
            let file = Arc::new(video::Private::new(&[], None).unwrap());
            let options = video::Options {
                looped: true,
                volume: 0.,
                muted: true,
                longest: LONGEST,
            };
            State::Playing {
                playback: video::play(file, options, |_, _, _| {}, || {}),
                ready: true,
            }
        };
        let mut g = gifs(&[1, 2, 3, 4, 5, 6]);
        assert_eq!(g.next(), Some(1));
        g.0.get_mut(&1).unwrap().state = playing();
        assert_eq!(g.next(), Some(2));
        g.0.get_mut(&2).unwrap().state = State::Loading { _task: None };
        assert_eq!(g.next(), None);
        for row in [2, 3, 4] {
            g.0.get_mut(&row).unwrap().state = playing();
        }
        assert_eq!(g.next(), None);
        // One scrolls away and makes room.
        g.0.remove(&1);
        assert_eq!(g.next(), Some(5));
        g.0.get_mut(&5).unwrap().state = State::Failed;
        assert_eq!(g.next(), Some(6));
    }

    #[test]
    fn a_gif_keeps_its_shape() {
        assert_eq!(size(Some((640, 320)), 288., 208.), (288., 144.));
        assert_eq!(size(None, 288., 208.), (288., 208.));
        // Neither a ribbon nor a tower.
        assert_eq!(size(Some((4000, 100)), 288., 208.).1, 101.);
        assert_eq!(size(Some((100, 4000)), 288., 208.).1, 374.);
    }
}
