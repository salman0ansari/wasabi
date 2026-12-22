//! Attachment actions belong to the open chat. Dropping the waiting task
//! cancels a download or stops the player.
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result};
use rune::{Color, Cursor, El, FileDialogOptions, Live, Tx, col, el, row, text};
use tokio::sync::mpsc::UnboundedSender;

use super::media::{self, Abort};
use super::rt::{BODY, SMALL, Task, When, color, spinner, style};
use super::thread::inset;
use super::{Icon, Wasabi, icon, theme, video};
use crate::model::{Kind, MediaKey, Message};
use crate::playback;
use crate::wa::Command;

pub(super) struct Active {
    pub key: MediaKey,
    /// Set once a voice note starts playing in-process.
    pub player: Option<playback::Player>,
    /// Tells this action's answers from those of an earlier one.
    run: u64,
    /// The download and playback; none while the save dialog is open.
    task: Option<Abort>,
    /// The next redraw of a playing voice note.
    tick: Option<Task>,
    /// Moves its progress between redraws.
    pub glide: Option<Glide>,
}

/// Width of a voice note's waveform.
const TRACK: f32 = 198.;
/// The room a received voice note's photo takes at the end of the row.
pub(super) const BESIDE_PHOTO: f32 = 58.;

/// A voice note's progress, moved on every frame without redrawing the
/// chat.
pub(super) struct Glide {
    /// How much of the waveform is filled, in points.
    fill: Live<f32>,
    dot: Live<[f32; 2]>,
    _task: Abort,
}

impl Glide {
    fn new(player: playback::Player) -> Self {
        let (fill, dot) = (Live::new(0.), Live::new([0.; 2]));
        let (to_fill, to_dot) = (fill.clone(), dot.clone());
        let task = Abort::spawn(async move {
            let mut progress = Progress::new(player.fraction());
            let mut last = std::time::Instant::now();
            let mut frames = tokio::time::interval(Duration::from_millis(16));
            frames.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            loop {
                frames.tick().await;
                let step = last.elapsed().as_secs_f32();
                last = std::time::Instant::now();
                let length = player.seconds().max(0.1);
                let moved = if player.paused() {
                    0.
                } else {
                    step * player.speed()
                };
                let shown = progress.step(moved / length, player.fraction(), 1. / length);
                to_fill.set(shown * TRACK);
                to_dot.set([shown * TRACK, 0.]);
            }
        });
        Self {
            fill,
            dot,
            _task: task,
        }
    }
}

/// Where to show a voice note's progress, as fractions of its length.
struct Progress {
    shown: f32,
    /// Where the clock says playback is.
    clock: f32,
    /// How much sound the sound card has taken.
    taken: f32,
}

impl Progress {
    fn new(at: f32) -> Self {
        Self {
            shown: at,
            clock: at,
            taken: at,
        }
    }

    /// Move on by `moved`. The sound card takes sound in lumps and plays
    /// each until the next, so a new lump starts the clock where the last
    /// one ended. `second` is one second of the note.
    fn step(&mut self, moved: f32, taken: f32, second: f32) -> f32 {
        self.clock += moved;
        if taken != self.taken {
            let lump = taken - self.taken;
            // Anything else is a seek.
            let played_on = lump > 0. && lump < 1.5 * second;
            self.clock = if played_on { self.taken } else { taken };
            self.taken = taken;
        }
        self.clock = self.clock.min(taken);
        self.shown += moved;
        let off = self.clock - self.shown;
        self.shown = if off.abs() > 0.3 * second {
            self.clock
        } else {
            (self.shown + off * 0.05).clamp(0., 1.)
        };
        self.shown
    }
}

static RUNS: AtomicU64 = AtomicU64::new(0);

impl Wasabi {
    pub fn close_media(&mut self) {
        self.attachment = None;
        self.active = None;
        self.video = None;
        self.viewer = None;
        self.gifs.clear();
    }

    /// Downloads a message's file once it's drawn on screen, if that's
    /// wanted for its kind. It doesn't open or play anything.
    pub(super) fn auto_fetch(&self, m: &Message) -> Option<El> {
        let s = &self.settings;
        let wanted = match m.kind {
            Kind::Voice | Kind::Audio => s.auto_audio,
            Kind::Video => s.auto_videos,
            Kind::Document => s.auto_documents,
            _ => false,
        };
        if !wanted || !m.has_original || s.media_cache_mib == 0 {
            return None;
        }
        let (key, kind) = (m.media_key(), m.kind);
        Some(
            el().key(format!("auto-fetch-{}", m.row))
                .pin(Some(0.), Some(0.), None, None)
                .size(1., 1.)
                .on_visible(move |s: &mut Wasabi, visible, _| {
                    if visible {
                        let key = key.clone();
                        let _ = s.commands.send(Command::Prefetch { key, kind });
                    }
                }),
        )
    }

    pub(super) fn get_file(&mut self, message: &Message, save: bool, tx: &mut Tx) {
        let key = message.media_key();
        let kind = message.kind;
        if !save {
            // Videos play in the viewer.
            if kind == Kind::Video {
                return self.open_video(message, tx);
            }
            // A voice note and a video never play at once.
            if self.viewer.as_ref().is_some_and(|v| v.video.is_some()) {
                self.viewer = None;
            }
        }
        if self.active.take().is_some_and(|a| a.key == key) {
            return;
        }
        if save && kind == Kind::ViewOnce {
            return;
        }
        self.problem = None;
        let run = RUNS.fetch_add(1, Ordering::Relaxed);
        self.active = Some(Active {
            key: key.clone(),
            player: None,
            run,
            task: None,
            tick: None,
            glide: None,
        });
        if !save {
            return self.fetch(run, key, kind, None);
        }
        let name = playback::filename(message.details.filename.as_deref().unwrap_or(match kind {
            Kind::Image => "photo.jpg",
            Kind::Video => "video.mp4",
            Kind::Sticker => "sticker.webp",
            Kind::Voice => "voice.ogg",
            Kind::Audio => "audio.ogg",
            _ => "document",
        }));
        let options = FileDialogOptions {
            directory: Some(
                dirs::download_dir()
                    .or_else(dirs::home_dir)
                    .unwrap_or_default(),
            ),
            file_name: Some(name),
            ..Default::default()
        };
        tx.save_file(options, move |this: &mut Wasabi, answer, _| {
            if !this.is_running(run) {
                return;
            }
            match answer {
                Ok(Some(path)) => this.fetch(run, key, kind, Some(path)),
                Ok(None) => this.active = None,
                Err(error) => {
                    this.active = None;
                    this.problem = Some(format!("File picker closed: {error}").into());
                }
            }
        });
    }

    fn is_running(&self, run: u64) -> bool {
        self.active.as_ref().is_some_and(|a| a.run == run)
    }

    /// Download the attachment, then save, show or play it.
    fn fetch(&mut self, run: u64, key: MediaKey, kind: Kind, dest: Option<PathBuf>) {
        let app = self.app.clone();
        let commands = self.commands.clone();
        let task = Abort::spawn(async move {
            let done = transfer(&app, run, commands, key, kind, dest).await;
            app.update_if(move |this, _| {
                if !this.is_running(run) {
                    return false;
                }
                this.active = None;
                if let Err(error) = done {
                    this.problem = Some(format!("{error:#}").into());
                }
                true
            });
        });
        if let Some(active) = self.active.as_mut() {
            active.task = Some(task);
        }
    }

    /// Redraw a few times a second while a voice note plays, so its clock
    /// moves. [`Glide`] moves the rest.
    fn tick_voice(&mut self) {
        let playing = self
            .active
            .as_ref()
            .and_then(|a| a.player.as_ref())
            .is_some_and(|p| !p.paused());
        let tick =
            playing.then(|| self.after(Duration::from_millis(150), |this, _| this.tick_voice()));
        if let Some(active) = self.active.as_mut() {
            active.tick = tick;
        }
    }
}

async fn transfer(
    app: &rune::AppHandle<Wasabi>,
    run: u64,
    commands: UnboundedSender<Command>,
    key: MediaKey,
    kind: Kind,
    dest: Option<PathBuf>,
) -> Result<()> {
    let once = kind == Kind::ViewOnce;
    let (reply, result) = tokio::sync::oneshot::channel();
    let _ = commands.send(Command::GetFile {
        key: key.clone(),
        kind,
        reply,
    });
    let failed = if once {
        "Unavailable here. Check your phone."
    } else {
        "Couldn’t download attachment. Check the connection or the 64 MiB limit."
    };
    let file = result
        .await
        .context("Connection interrupted")?
        .ok()
        .context(failed)?;
    if let Some(path) = dest {
        return tokio::task::spawn_blocking(move || playback::save(&path, &file.bytes)).await?;
    }
    match file.kind {
        Kind::Image if once => {
            let image =
                tokio::task::spawn_blocking(move || crate::media::Preview::decode(&file.bytes))
                    .await?
                    .context("Unsupported photo")?;
            let shown = key.clone();
            app.update_if(move |this, _| {
                if !this.is_running(run) {
                    return false;
                }
                this.viewer = Some(media::Viewer::once(shown, image));
                true
            });
        }
        Kind::Video if once => {
            let copy =
                tokio::task::spawn_blocking(move || crate::video::private_copy(&file.bytes, None))
                    .await??;
            let shown = key.clone();
            app.update_if(move |this, _| {
                if !this.is_running(run) {
                    return false;
                }
                let video = video::Video::new(None, None);
                this.viewer = Some(media::Viewer::video(shown.clone(), video));
                this.start_video(&shown, copy);
                true
            });
            // Marked as played only once it has been watched to the end.
            return Ok(());
        }
        Kind::Audio | Kind::Voice => {
            let (_control, started, done) = playback::play(file.bytes);
            if let Ok(player) = started.await {
                app.update_if(move |this, _| {
                    let Some(active) = this.active.as_mut().filter(|a| a.run == run) else {
                        return false;
                    };
                    active.glide = Some(Glide::new(player.clone()));
                    active.player = Some(player);
                    this.tick_voice();
                    true
                });
            }
            if !done.await.context("Playback interrupted")?? {
                return Ok(());
            }
        }
        _ => anyhow::bail!("This format cannot be played"),
    }
    let _ = commands.send(Command::Played(key));
    Ok(())
}

pub(super) fn waveform(samples: &[u8]) -> El {
    let peak = samples.iter().copied().max().unwrap_or(1).max(1) as f32;
    row()
        .center_y()
        .h(28.)
        .gap(1.)
        .children(samples.iter().take(64).map(|sample| {
            let height = 2. + 24. * f32::from(*sample) / peak;
            el().size(2., height)
                .radius(1.)
                .fill(color(theme::accent()))
        }))
}

pub(super) fn actions(m: &Message, busy: bool) -> El {
    let button = |id: &'static str, label: &'static str, save: bool| {
        let message = m.clone();
        el().key(format!("{id}-{}", m.row))
            .cursor(Cursor::Pointer)
            .hover_group()
            .role("button")
            .focusable(true)
            .label(label)
            .child(
                text(label)
                    .font(SMALL)
                    .color(color(theme::accent()))
                    .group_color(color(theme::text())),
            )
            .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.get_file(&message, save, tx))
    };
    let fact = |label: String| text(label).font(SMALL).color(color(theme::muted()));
    let play = matches!(m.kind, Kind::Voice | Kind::Audio | Kind::ViewOnce);
    row()
        .flex_wrap()
        .center_y()
        .gap(8.)
        .when(play, |d| {
            d.child(button(
                "play",
                if busy {
                    "■ Stop"
                } else {
                    match m.kind {
                        Kind::ViewOnce => "① Open once",
                        _ => "▶ Play",
                    }
                },
                false,
            ))
        })
        .when(!m.details.waveform.is_empty(), |d| {
            d.child(waveform(&m.details.waveform))
        })
        .when_some(m.details.seconds, |d, s| {
            d.child(fact(format!("{}:{:02}", s / 60, s % 60)))
        })
        .when_some(m.details.size, |d, s| {
            d.child(fact(match s {
                0..1024 => format!("{s} B"),
                1024..1048576 => format!("{:.1} KiB", s as f64 / 1024.),
                _ => format!("{:.1} MiB", s as f64 / 1048576.),
            }))
        })
        // Saving lives in the message menu; a running download can be
        // cancelled here.
        .when(m.kind != Kind::ViewOnce && busy && !play, |d| {
            d.child(button("save-file", "Cancel", true))
        })
}

/// A voice note, drawn like the phone: who sent it, a play button, and a
/// waveform that fills as it plays. Clicking the waveform seeks.
pub(super) fn voice(
    m: &Message,
    player: Option<&playback::Player>,
    glide: Option<&Glide>,
    busy: bool,
    photo: El,
) -> El {
    const BARS: usize = 40;
    // Downloading, or being decoded.
    let waiting = busy && player.is_none();
    let playing = player.is_some_and(|p| !p.paused());
    let bars = bars(&m.details.waveform, BARS);
    // While it plays (or is paused), the photo makes way for the speed.
    let avatar = match player {
        Some(p) => {
            let label = match p.speed() {
                s if s >= 2. => "2×",
                s if s > 1. => "1.5×",
                _ => "1×",
            };
            let p = p.clone();
            el().size(46., 46.).center().child(
                el().key(format!("voice-speed-{}", m.row))
                    .h(26.)
                    .min_w(40.)
                    .px(8.)
                    .center()
                    .radius(13.)
                    .fill(color(0x000000).alpha(0.5))
                    .cursor(Cursor::Pointer)
                    .focusable(true)
                    .label(format!("Playback speed {label}"))
                    .child(text(label).font(style(12., 600.)).color(color(0xffffff)))
                    // Every press redraws, so a paused note shows it too.
                    .on_press(move |_: &mut Wasabi| p.cycle_speed()),
            )
        }
        None => {
            let badge = el().child(icon(Icon::Mic, 16.).color(color(theme::accent())));
            // On the side facing the waveform.
            el().size(46., 46.).child(photo).child(if m.from_me {
                badge.pin(None, None, Some(-3.), Some(-2.))
            } else {
                badge.pin(Some(-3.), None, None, Some(-2.))
            })
        }
    };
    let toggle = {
        let (message, player) = (m.clone(), player.cloned());
        move |s: &mut Wasabi, tx: &mut Tx| match &player {
            Some(p) => {
                p.set_paused(!p.paused());
                s.tick_voice();
            }
            None => s.get_file(&message, false, tx),
        }
    };
    let bar = |height: f32, tint: Color| el().size(3., height).radius(1.5).fill(tint);
    let filled = row()
        .w(TRACK)
        .h(26.)
        .min_w(TRACK)
        .children(bars.iter().map(|height| {
            el().grow(1.)
                .h(26.)
                .center()
                .child(bar(*height, color(theme::accent())))
        }));
    let track = row()
        .w(TRACK)
        .h(26.)
        .children(bars.iter().enumerate().map(|(i, height)| {
            el().key(format!("voice-seek-{}-{i}", m.row))
                .grow(1.)
                .h(26.)
                .center()
                .cursor(Cursor::Pointer)
                .when_some(player.cloned(), |d, p| {
                    d.label("Seek")
                        .on_press(move |_: &mut Wasabi| p.seek(i as f32 / BARS as f32))
                })
                .child(bar(*height, color(theme::muted()).alpha(0.55)))
        }))
        .when_some(glide, |d, g| {
            d.child(
                row()
                    .key("voice-filled")
                    .pin(Some(0.), Some(0.), None, None)
                    .h(26.)
                    .clip_x()
                    .live_width(&g.fill)
                    .child(filled),
            )
        })
        .child({
            let dot = el()
                .key("voice-dot")
                .pin(Some(-6.), Some(7.), None, None)
                .size(12., 12.)
                .radius(6.)
                .fill(color(theme::accent()));
            match glide {
                Some(g) => dot.live_offset(&g.dot),
                None => dot,
            }
        });
    // Our own notes show our photo first, as on the phone.
    let (lead, trail) = if m.from_me {
        (Some(avatar), None)
    } else {
        (None, Some(avatar))
    };
    row()
        .center_y()
        .gap(12.)
        .w(300.)
        .max_w_full()
        .py(2.)
        .children(lead)
        .child(
            el().key(format!("voice-play-{}", m.row))
                .size(32., 32.)
                .center()
                .cursor(Cursor::Pointer)
                .radius(16.)
                .hover_fill(inset())
                .role("button")
                .focusable(true)
                .label(match (waiting, playing) {
                    (true, _) => "Cancel",
                    (_, true) => "Pause",
                    _ => "Play",
                })
                .on_press(toggle)
                .child(if waiting {
                    spinner(22., color(theme::muted()))
                } else {
                    icon(if playing { Icon::Pause } else { Icon::Play }, 22.)
                        .color(color(theme::text()))
                }),
        )
        .child(row().grow(1.).min_w(0.).child(track))
        .children(trail)
}

/// The voice note's clock, shown on the time line: elapsed while it
/// plays, its length otherwise.
pub(super) fn voice_clock(m: &Message, player: Option<&playback::Player>) -> String {
    let seconds = player.map_or(m.details.seconds.unwrap_or(0), |p| p.elapsed_secs());
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

/// Scale a waveform to `count` bar heights, or a flat line without one.
fn bars(samples: &[u8], count: usize) -> Vec<f32> {
    if samples.is_empty() {
        return vec![3.; count];
    }
    let peak = f32::from(samples.iter().copied().max().unwrap_or(1).max(1));
    (0..count)
        .map(|i| {
            let sample = samples[i * samples.len() / count];
            3. + 19. * f32::from(sample) / peak
        })
        .collect()
}

/// A document, drawn as a card: its type, name and size, with a button
/// that saves it.
pub(super) fn document(m: &Message, busy: bool) -> El {
    let name = m
        .details
        .filename
        .clone()
        .unwrap_or_else(|| "Document".into());
    let ext = std::path::Path::new(&name)
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_uppercase);
    // Colours by family, so a PDF reads as a PDF at a glance.
    let tint: Color = color(match ext.as_deref() {
        Some("PDF") => 0xe5534b,
        Some("DOC" | "DOCX" | "ODT" | "RTF") => 0x4a90e2,
        Some("XLS" | "XLSX" | "ODS" | "CSV") => 0x2ea44f,
        Some("PPT" | "PPTX" | "ODP") => 0xe08a2c,
        Some("ZIP" | "RAR" | "7Z" | "TAR" | "GZ") => 0xb08d57,
        _ => 0x3b9fd8,
    });
    let facts = [ext, m.details.size.map(size)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" • ");
    let message = m.clone();
    let label = if busy { "Cancel" } else { "Save" };
    row()
        .w(306.)
        .ml(-6.)
        .mr(-5.)
        .px(10.)
        .py(8.)
        .radius(6.)
        .fill(inset())
        .center_y()
        .gap(10.)
        .child(icon(Icon::FileText, 30.).color(tint))
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .child(text(name).font(BODY).color(color(theme::text())).truncate())
                .child(
                    text(facts)
                        .font(style(12., 400.))
                        .color(color(theme::muted())),
                ),
        )
        .when(m.has_original, |d| {
            d.child(
                el().key(format!("save-document-{}", m.row))
                    .size(32., 32.)
                    .radius(16.)
                    .center()
                    .cursor(Cursor::Pointer)
                    .hover_fill(inset())
                    .role("button")
                    .focusable(true)
                    .label(label)
                    .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.get_file(&message, true, tx))
                    .child(
                        icon(if busy { Icon::X } else { Icon::Download }, 20.)
                            .color(color(theme::muted())),
                    ),
            )
        })
}

pub(super) fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1048576 => format!("{:.1} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1048576.),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The smallest and biggest step while a ten second note plays, with
    /// the sound taken `lump` seconds at a time.
    fn steps(lump: f32) -> (f32, f32) {
        let mut progress = Progress::new(0.);
        let (mut smallest, mut biggest, mut before) = (1f32, 0f32, 0f32);
        for frame in 1..=500 {
            let now = frame as f32 * 0.016;
            let taken = ((now / lump).floor() + 1.) * lump / 10.;
            let shown = progress.step(0.0016, taken, 0.1);
            if frame > 150 {
                smallest = smallest.min(shown - before);
                biggest = biggest.max(shown - before);
                assert!((shown - now / 10.).abs() < 0.03, "{shown} at {now}");
            }
            before = shown;
        }
        (smallest, biggest)
    }

    #[test]
    fn progress_moves_evenly_whatever_the_sound_card_takes() {
        for lump in [0.02, 0.05, 0.1, 0.5, 1.] {
            let (smallest, biggest) = steps(lump);
            assert!(
                smallest > 0.0008 && biggest < 0.0026,
                "{lump}: {smallest} {biggest}"
            );
        }
    }

    #[test]
    fn progress_follows_a_seek_at_once_and_stays_put_when_paused() {
        let mut progress = Progress::new(0.1);
        assert_eq!(progress.step(0.0016, 0.8, 0.1), 0.8);
        assert_eq!(progress.step(0.0016, 0.2, 0.1), 0.2);
        assert_eq!(progress.step(0., 0.2, 0.1), 0.2);
    }
}
