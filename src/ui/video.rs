//! Videos: their picture in a bubble, and playing one in the full-window
//! viewer that photos use.
use std::fs::File;
use std::sync::Arc;
use std::time::{Duration, Instant};

use rune::{Cursor, Drag, El, Phase, Pixels, SurfaceFit, Transition, Tx, col, el, row, text};

use super::gif::{self, Look};
use super::media::Viewer;
use super::rt::{BODY, SMALL, Task, When, color, spinner, style};
use super::{Icon, Wasabi, icon};
use crate::model::{Kind, MediaKey, Message};
use crate::video::{self, Playback};
use crate::wa::Command;

/// How long the controls stay after the pointer last moved.
const REST: Duration = Duration::from_millis(2500);
/// Height of the bar of controls under the picture.
const BAR: f32 = 64.;

/// The video the viewer is on.
pub(super) struct Video {
    /// Frames go here as they're due.
    pixels: Pixels,
    state: State,
    /// View-once: watched one time, without seeking or saving.
    once: bool,
    gif: bool,
    /// The length the message claims, until the file's own is known.
    seconds: u32,
    caption: Option<String>,
    volume: f32,
    muted: bool,
    /// When the pointer last moved.
    moved: Instant,
    /// Where the seek bar is being dragged to.
    scrub: Option<f32>,
}

enum State {
    /// Holds the download, which stops if the viewer closes.
    Loading {
        _task: Option<Task>,
    },
    Playing(Box<Playback>, Arc<File>),
    Failed(String),
}

/// "0:05", "12:00", "1:02:03".
pub(super) fn clock(seconds: f64) -> String {
    let s = seconds.max(0.) as u64;
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

impl Video {
    pub fn new(message: Option<&Message>, previous: Option<&Video>) -> Self {
        let (volume, muted) = previous.map_or((1., false), |v| v.sound());
        Self {
            pixels: Pixels::new(),
            state: State::Loading { _task: None },
            once: message.is_none_or(|m| m.kind == Kind::ViewOnce),
            gif: message.is_some_and(|m| m.details.gif),
            seconds: message.and_then(|m| m.details.seconds).unwrap_or(0),
            caption: message.and_then(|m| m.body.clone()),
            volume,
            muted,
            moved: Instant::now(),
            scrub: None,
        }
    }

    fn sound(&self) -> (f32, bool) {
        match &self.state {
            // A GIF is always silent, which says nothing about the next one.
            State::Playing(p, _) if !self.gif => (p.volume(), p.muted()),
            _ => (self.volume, self.muted),
        }
    }

    fn playback(&self) -> Option<&Playback> {
        match &self.state {
            State::Playing(p, _) => Some(p),
            _ => None,
        }
    }
}

impl Wasabi {
    /// The video open in the viewer or on a Status post, if it's the one
    /// for `key`.
    fn video_at(&mut self, key: &MediaKey) -> Option<&mut Video> {
        if self.status.as_ref().is_some_and(|s| s.shows(key)) {
            return self.status.as_mut()?.video.as_deref_mut();
        }
        self.viewer
            .as_mut()
            .filter(|v| v.key == *key)
            .and_then(|v| v.video.as_deref_mut())
    }

    pub(super) fn viewed_video(&self) -> Option<&Playback> {
        let status = self.status.as_ref().and_then(|s| s.video.as_deref());
        status
            .or_else(|| self.viewer.as_ref().and_then(|v| v.video.as_deref()))
            .and_then(Video::playback)
    }

    /// Open the viewer on a video and fetch it.
    pub(super) fn open_video(&mut self, message: &Message, tx: &mut Tx) {
        let key = message.media_key();
        self.problem = None;
        let previous = self.viewer.as_ref().and_then(|v| v.video.as_deref());
        let mut video = Video::new(Some(message), previous);
        self.fetch_video(&mut video, message);
        tx.scroll_into_view_in("viewer-strip", super::media::thumb_key(key.row));
        tx.blur();
        self.viewer = Some(Viewer::video(key, video));
    }

    /// A Status post's video, on its way. `previous` is the one before it,
    /// for its volume.
    pub(super) fn status_video(
        &mut self,
        message: &Message,
        previous: Option<Box<Video>>,
    ) -> Box<Video> {
        let mut video = Video::new(Some(message), previous.as_deref());
        self.fetch_video(&mut video, message);
        Box::new(video)
    }

    /// Download what `video` is to play, then start it.
    fn fetch_video(&mut self, video: &mut Video, message: &Message) {
        // A voice note and a video never play at once.
        self.active = None;
        let key = message.media_key();
        let (reply, result) = tokio::sync::oneshot::channel();
        let _ = self.commands.send(Command::GetFile {
            key: key.clone(),
            kind: Kind::Video,
            reply,
        });
        let account = self.paths.account.clone();
        let asked = key.clone();
        let task = self.wait(
            async move {
                let data = result.await.ok()?.ok()?;
                tokio::task::spawn_blocking(move || {
                    video::private_copy(&data.bytes, Some(&account)).ok()
                })
                .await
                .ok()?
            },
            move |this, file, _| match file {
                Some(file) => this.start_video(&asked, file),
                None => {
                    if let Some(video) = this.video_at(&asked) {
                        video.state = State::Failed(
                            "Couldn’t download this video. Check the connection or the \
                             64 MiB limit."
                                .into(),
                        );
                    }
                }
            },
        );
        video.state = State::Loading { _task: Some(task) };
    }

    /// The file is here: play it.
    pub(super) fn start_video(&mut self, key: &MediaKey, file: File) {
        let app = self.app.clone();
        let Some(video) = self.video_at(key) else {
            return;
        };
        let file = Arc::new(file);
        let (pixels, shown) = (video.pixels.clone(), key.clone());
        let options = video::Options {
            looped: video.gif,
            volume: video.volume,
            muted: video.muted || video.gif,
            longest: video::MAX_LONG,
        };
        let playback = video::play(
            file.clone(),
            options,
            move |width, height, rgba| pixels.set(width, height, rgba),
            move || {
                let key = shown.clone();
                app.update_if(move |this, tx| this.video_moved(&key, tx));
            },
        );
        video.state = State::Playing(Box::new(playback), file);
        video.moved = Instant::now();
    }

    /// Playback moved on. At its end a view-once video closes, and a Status
    /// video makes way for the next post.
    fn video_moved(&mut self, key: &MediaKey, tx: &mut Tx) -> bool {
        let status = self.status.as_ref().is_some_and(|s| s.shows(key));
        let Some(video) = self.video_at(key) else {
            return false;
        };
        if status {
            if video.playback().is_some_and(|p| p.status().ended) {
                self.step_status(true, tx);
            }
            return true;
        }
        if video.once && video.playback().is_some_and(|p| p.status().ended) {
            self.viewer = None;
            let _ = self.commands.send(Command::Played(key.clone()));
        }
        true
    }

    /// Hand the file to the system's player instead.
    fn open_outside(&mut self, key: MediaKey) {
        let Some(video) = self.video_at(&key) else {
            return;
        };
        let State::Playing(_, file) = &video.state else {
            return;
        };
        if video.once {
            return;
        }
        let (file, paths) = (file.clone(), self.paths.clone());
        self.work(
            move || {
                let bytes = video::contents(&file)?;
                crate::playback::system_video(&paths.account, &bytes)
            },
            move |this, opened, _| match opened {
                Ok(temp) => this.video = Some((key, temp)),
                Err(e) => {
                    if let Some(video) = this.video_at(&key) {
                        video.state = State::Failed(format!("{e:#}"));
                    }
                }
            },
        )
        .detach();
    }

    /// The small picture a video message carries, once decoded.
    pub(super) fn video_thumbnail(&self, message: &Message) -> Option<Pixels> {
        let bytes = message.details.thumbnail.as_ref()?;
        self.thumbnail_pixels(message.media_key(), bytes)
    }
}

/// A Status post's video in its frame, and how far through it is.
pub(super) fn on_status(
    app: &Wasabi,
    post: &Message,
    video: &Video,
    (w, h): (f32, f32),
) -> (El, f32) {
    let status = video.playback().map(Playback::status).unwrap_or_default();
    let paused = video.playback().is_some_and(Playback::paused);
    let failed = match &video.state {
        State::Failed(why) => Some(why.clone()),
        _ => status.error.clone(),
    };
    let full = |pixels: &Pixels| {
        el().pin(Some(0.), Some(0.), Some(0.), Some(0.))
            .pixels_fit(pixels, SurfaceFit::Fit)
    };
    let disc = || {
        el().size(64., 64.)
            .radius(32.)
            .center()
            .fill(color(0x000000).alpha(0.5))
    };
    let length = status.info.map_or(0., |i| i.duration);
    let done = if length > 0. {
        (status.position / length).clamp(0., 1.) as f32
    } else {
        0.
    };
    let picture = el()
        .size(w, h)
        .radius(8.)
        .clip_rounded(8.)
        .center()
        .fill(color(0x000000))
        .when_some(
            app.video_thumbnail(post).filter(|_| !status.ready),
            |d, thumbnail| d.child(full(&thumbnail)),
        )
        .when(status.ready, |d| d.child(full(&video.pixels)))
        .when(!status.ready && failed.is_none(), |d| {
            d.child(disc().child(spinner(34., color(0xffffff))))
        })
        .when(paused && status.ready, |d| {
            d.child(disc().child(icon(Icon::Play, 30.).color(color(0xffffff))))
        })
        .children(failed.map(badge));
    (picture, done)
}

/// Turns a Status video's sound off and on.
pub(super) fn mute_button(video: &Video) -> El {
    let (volume, muted) = video.sound();
    let off = muted || volume <= 0.;
    el().key("status-mute")
        .size(32., 32.)
        .center()
        .radius(999.)
        .role("button")
        .label(if off { "Unmute" } else { "Mute" })
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover_fill(color(0xffffff).alpha(0.14))
        .child(icon(if off { Icon::VolumeX } else { Icon::Volume2 }, 20.).color(color(0xffffff)))
        .on_press(|s: &mut Wasabi| {
            if let Some(p) = s.viewed_video() {
                p.toggle_mute();
            }
        })
}

/// What the viewer shows for a video, between its top bar and `bottom`.
pub(super) fn stage(app: &Wasabi, viewer: &Viewer, video: &Video, bottom: f32) -> Vec<El> {
    let (vw, vh) = app.window.get();
    let key = viewer.key.clone();
    let status = video.playback().map(Playback::status).unwrap_or_default();
    let paused = video.playback().is_some_and(Playback::paused);
    let message = app
        .viewer_messages(viewer)
        .iter()
        .find(|m| m.media_key() == key);
    let thumbnail = message.and_then(|m| app.video_thumbnail(m));
    let caption_h = if video.caption.is_some() { 24. } else { 0. };
    let room_w = (vw - 160.).max(1.);
    let room_h = (vh - 64. - bottom - BAR - caption_h - 16.).max(1.);
    let shape = status
        .info
        .map(|i| (i.width, i.height))
        .or_else(|| thumbnail.as_ref().map(Pixels::size))
        .map_or((16., 9.), |(w, h)| (w.max(1) as f32, h.max(1) as f32));
    // Small videos are enlarged, but not into a blur.
    let largest = if status.info.is_some() { 2. } else { f32::MAX };
    let scale = (room_w / shape.0).min(room_h / shape.1).min(largest);
    let (w, h) = (shape.0 * scale, shape.1 * scale);
    let top = 64. + (room_h - h) * 0.5;
    let failed = match &video.state {
        State::Failed(why) => Some(why.clone()),
        _ => status.error.clone(),
    };
    let shown = paused || !status.ready || video.moved.elapsed() < REST;
    let full = |d: El| d.pin(Some(0.), Some(0.), Some(0.), Some(0.));
    let picture = el()
        .key(format!("video-{}", key.row))
        .absolute((vw - w) * 0.5, top)
        .size(w, h)
        .center()
        .cursor(Cursor::Pointer)
        .label(if paused { "Play video" } else { "Pause video" })
        .on_press(|s: &mut Wasabi| {
            if let Some(p) = s.viewed_video() {
                p.toggle();
            }
        })
        .when_some(thumbnail.filter(|_| !status.ready), |d, thumbnail| {
            d.child(full(el()).pixels_fit(&thumbnail, SurfaceFit::Fit))
        })
        .when(status.ready, |d| {
            d.child(full(el()).pixels_fit(&video.pixels, SurfaceFit::Fit))
        })
        .when(!status.ready && failed.is_none(), |d| {
            d.child(
                el().size(64., 64.)
                    .radius(32.)
                    .center()
                    .fill(color(0x000000).alpha(0.5))
                    .child(spinner(34., color(0xffffff))),
            )
        })
        .when(
            status.ready && failed.is_none() && shown && (!video.gif || paused),
            |d| {
                let glyph = if paused { Icon::Play } else { Icon::Pause };
                d.child(
                    el().key("video-middle")
                        .size(64., 64.)
                        .radius(32.)
                        .center()
                        .fill(color(0x000000).alpha(0.5))
                        .transition(Transition::opacity())
                        .child(icon(glyph, 30.).color(color(0xffffff))),
                )
            },
        );
    let mut out = vec![picture];
    if let Some(why) = failed {
        out.push(failure(video, key, why, (vw, top, h)));
        return out;
    }
    let y = vh - bottom - BAR;
    if let Some(caption) = &video.caption {
        out.push(
            row()
                .absolute(20., y - caption_h)
                .size(vw - 40., caption_h)
                .justify_center()
                .child(
                    text(caption.replace('\n', " "))
                        .font(BODY)
                        .color(color(0xffffff))
                        .truncate(),
                ),
        );
    }
    let width = (vw - 40.).min(760.);
    // Its place is kept while it's faded out, so a click there never
    // closes the viewer by surprise.
    out.push(
        el().key("video-bar")
            .absolute((vw - width) * 0.5, y + 8.)
            .size(width, BAR - 16.)
            .on_press(|_: &mut Wasabi| {})
            .when_some(
                video
                    .playback()
                    .filter(|_| status.ready && shown && !video.gif),
                |d, playback| d.child(controls(video, playback, &status, width)),
            ),
    );
    out
}

fn badge(label: String) -> El {
    el().px(10.)
        .py(4.)
        .radius(12.)
        .fill(color(0x000000).alpha(0.6))
        .child(text(label).font(BODY).color(color(0xffffff)))
}

/// Why it won't play, and the other way to watch it.
fn failure(video: &Video, key: MediaKey, why: String, (vw, top, height): (f32, f32, f32)) -> El {
    let outside = matches!(video.state, State::Playing(..)) && !video.once;
    col()
        .key("video-failed")
        .absolute(20., top + height * 0.5 - 40.)
        .w(vw - 40.)
        .items_center()
        .gap(12.)
        .child(badge(why))
        .when(outside, |d| {
            d.child(
                el().key("video-outside")
                    .h(36.)
                    .px(20.)
                    .center()
                    .radius(18.)
                    .fill(color(0x000000).alpha(0.7))
                    .hover_fill(color(0x000000).alpha(0.85))
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .label("Open in system player")
                    .child(
                        text("Open in system player")
                            .font(style(14., 600.))
                            .color(color(0xffffff)),
                    )
                    .on_press(move |s: &mut Wasabi| s.open_outside(key.clone())),
            )
        })
}

/// Play, the seek bar between its times, sound and speed.
fn controls(video: &Video, playback: &Playback, status: &video::Status, width: f32) -> El {
    let white = color(0xffffff);
    let length = status
        .info
        .map(|i| i.duration)
        .filter(|d| *d > 0.)
        .unwrap_or(f64::from(video.seconds));
    let played = video
        .scrub
        .unwrap_or_else(|| (status.position / length.max(0.001)) as f32)
        .clamp(0., 1.);
    let elapsed = video
        .scrub
        .map_or(status.position, |f| f64::from(f) * length);
    let time = |s: f64| text(clock(s)).font(SMALL).color(white);
    let button = |id: &'static str, name: &'static str, glyph: Icon| {
        el().key(id)
            .size(36., 36.)
            .radius(18.)
            .center()
            .hover_fill(white.alpha(0.12))
            .cursor(Cursor::Pointer)
            .focusable(true)
            .label(name)
            .child(icon(glyph, 20.).color(white))
    };
    let paused = playback.paused();
    let toggle = button(
        "video-play",
        if paused { "Play" } else { "Pause" },
        if paused { Icon::Play } else { Icon::Pause },
    )
    .on_press(|s: &mut Wasabi| {
        if let Some(p) = s.viewed_video() {
            p.toggle();
        }
    });
    // A view-once video can't be wound back.
    let seek = track("video-seek", "Seek", played).grow(1.);
    let seek = seek.when(!video.once, |d| {
        d.cursor(Cursor::Pointer)
            .on_drag(move |s: &mut Wasabi, d: &mut Drag, _| {
                let at = (d.x / d.w.max(1.)).clamp(0., 1.);
                let Some(video) = s.viewer.as_mut().and_then(|v| v.video.as_deref_mut()) else {
                    return;
                };
                video.moved = Instant::now();
                video.scrub = (d.phase != Phase::Up).then_some(at);
                if d.phase == Phase::Up
                    && !d.cancelled()
                    && let Some(p) = video.playback()
                {
                    p.seek(f64::from(at) * length);
                }
            })
    });
    let muted = playback.muted() || playback.volume() == 0.;
    let mute = button(
        "video-mute",
        if muted { "Unmute" } else { "Mute" },
        if muted { Icon::VolumeX } else { Icon::Volume2 },
    )
    .on_press(|s: &mut Wasabi| {
        if let Some(p) = s.viewed_video() {
            p.toggle_mute();
        }
    });
    let level = if muted { 0. } else { playback.volume() };
    let volume = track("video-volume", "Volume", level)
        .w(72.)
        .cursor(Cursor::Pointer)
        .on_drag(|s: &mut Wasabi, d: &mut Drag, _| {
            if let Some(p) = s.viewed_video() {
                p.set_volume(d.x / d.w.max(1.));
            }
        });
    let speed = match playback.speed() {
        s if s >= 2. => "2×",
        s if s > 1. => "1.5×",
        _ => "1×",
    };
    let speed = el()
        .key("video-speed")
        .h(26.)
        .w(44.)
        .center()
        .radius(13.)
        .fill(white.alpha(0.16))
        .cursor(Cursor::Pointer)
        .focusable(true)
        .label(format!("Playback speed {speed}"))
        .child(text(speed).font(style(12., 600.)).color(white))
        .on_press(|s: &mut Wasabi| {
            if let Some(p) = s.viewed_video() {
                p.cycle_speed();
            }
        });
    row()
        .key("video-controls")
        .size(width, BAR - 16.)
        .px(8.)
        .gap(10.)
        .center_y()
        .radius(24.)
        .fill(color(0x000000).alpha(0.55))
        .transition(Transition::opacity())
        .child(toggle)
        .child(time(elapsed))
        .child(seek)
        .child(time(length))
        .child(mute)
        .child(volume)
        .child(speed)
}

/// A line filled to `value`, with a knob.
fn track(key: &'static str, name: &'static str, value: f32) -> El {
    el().key(key)
        .h(24.)
        .label(name)
        .child(
            el().pin(Some(0.), Some(10.), Some(0.), None)
                .h(4.)
                .radius(2.)
                .fill(color(0xffffff).alpha(0.3)),
        )
        .child(
            el().pin(Some(0.), Some(10.), None, None)
                .w_frac(value)
                .h(4.)
                .radius(2.)
                .fill(color(0xffffff)),
        )
        .child(
            el().pin_frac(Some(value), None, None, None)
                .mt(6.)
                .ml(-6.)
                .size(12., 12.)
                .radius(6.)
                .fill(color(0xffffff)),
        )
}

/// The pointer moved over the viewer: bring the controls back.
pub(super) fn pointer_moved(app: &mut Wasabi) {
    if let Some(video) = app.viewer.as_mut().and_then(|v| v.video.as_deref_mut()) {
        video.moved = Instant::now();
    }
}

/// A video in a bubble or an album: its picture, a play button, and how
/// long it is. A GIF plays in it instead.
pub(super) fn tile(app: &Wasabi, message: &Message, bounds: Option<(f32, f32)>) -> El {
    let is_gif = message.details.gif;
    let (width, height) = bounds.unwrap_or_else(|| {
        let shape = message.details.shape.filter(|_| is_gif);
        gif::size(shape, 288., 208.)
    });
    // Small tiles in an album or the media page stay still.
    let plays = is_gif && bounds.is_none();
    let look = if plays { app.gif(message) } else { Look::Still };
    let (still, loading) = (matches!(look, Look::Still), matches!(look, Look::Loading));
    let moving = match look {
        Look::Moving(pixels) => Some(pixels),
        _ => None,
    };
    let white = color(0xffffff);
    let button = if width.min(height) < 120. { 36. } else { 52. };
    let pixels = app.video_thumbnail(message);
    let length = if is_gif {
        "GIF".to_owned()
    } else {
        message
            .details
            .seconds
            .map(|s| clock(f64::from(s)))
            .unwrap_or_default()
    };
    let (open, key) = (message.clone(), message.media_key());
    el().key(format!("video-tile-{}", message.row))
        .size(width, height)
        .max_w_full()
        .center()
        .radius(6.)
        .clip_rounded(6.)
        .fill(color(0x1c1f20))
        .cursor(Cursor::Pointer)
        .label(if is_gif { "Open GIF" } else { "Play video" })
        .focusable(true)
        .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.open_video(&open, tx))
        .when(!plays, |d| d.children(app.auto_fetch(message)))
        .when(plays, |d| {
            d.on_visible(move |s: &mut Wasabi, visible, _| s.gif_seen(key.clone(), visible))
        })
        .when_some(pixels, |d, pixels| {
            d.child(
                el().key(format!("video-in-{}", message.row))
                    .pin(Some(0.), Some(0.), Some(0.), Some(0.))
                    .radius(6.)
                    .pixels_fit(&pixels, SurfaceFit::Fill)
                    .transition(Transition::opacity()),
            )
        })
        .when_some(moving, |d, pixels| {
            d.child(
                el().key(format!("gif-in-{}", message.row))
                    .pin(Some(0.), Some(0.), Some(0.), Some(0.))
                    .radius(6.)
                    .pixels_fit(&pixels, SurfaceFit::Fill),
            )
        })
        .when(still || loading, |d| {
            let middle = el()
                .size(button, button)
                .radius(button / 2.)
                .center()
                .fill(color(0x000000).alpha(0.5));
            d.child(if loading {
                middle.child(spinner(button * 0.5, white))
            } else {
                middle.child(icon(Icon::Play, button * 0.46).color(white))
            })
        })
        .when(still || loading, |d| {
            d.child(
                row()
                    .pin(Some(5.), None, None, Some(5.))
                    .h(18.)
                    .px(6.)
                    .gap(4.)
                    .center_y()
                    .radius(9.)
                    .fill(color(0x000000).alpha(0.45))
                    .child(icon(Icon::Video, 14.).color(white))
                    // A small album tile has room for the time sent only.
                    .when(width >= 120., |d| {
                        d.child(text(length).font(style(11., 400.)).color(white))
                    })
                    .when(message.details.hd, |d| {
                        d.child(text("HD").font(style(11., 700.)).color(white))
                    }),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_read_like_a_phone() {
        assert_eq!(clock(0.), "0:00");
        assert_eq!(clock(5.9), "0:05");
        assert_eq!(clock(725.), "12:05");
        assert_eq!(clock(3723.), "1:02:03");
    }
}
