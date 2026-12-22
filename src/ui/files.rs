//! Attachment actions belong to the open chat. Dropping the waiting task
//! cancels a download or stops the player.
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use anyhow::{Context as _, Result};
use rune::{Color, Cursor, El, FileDialogOptions, Tx, col, el, row, text};
use tokio::sync::mpsc::UnboundedSender;

use super::media::{self, Abort};
use super::rt::{BODY, SMALL, Task, When, color, style};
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
}

static RUNS: AtomicU64 = AtomicU64::new(0);

impl Wasabi {
    pub fn close_media(&mut self) {
        self.attachment = None;
        self.active = None;
        self.video = None;
        self.viewer = None;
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

    /// Redraw a few times a second while a voice note plays, so its
    /// progress moves.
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
pub(super) fn voice(m: &Message, player: Option<&playback::Player>, photo: El) -> El {
    const BARS: usize = 40;
    let played = player.map_or(0., |p| p.fraction());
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
    let track = row()
        .grow(1.)
        .h(26.)
        .children(bars.into_iter().enumerate().map(|(i, height)| {
            let done = (i as f32 + 0.5) / BARS as f32 <= played;
            el().key(format!("voice-seek-{}-{i}", m.row))
                .grow(1.)
                .h(26.)
                .center()
                .cursor(Cursor::Pointer)
                .when_some(player.cloned(), |d, p| {
                    d.label("Seek")
                        .on_press(move |_: &mut Wasabi| p.seek(i as f32 / BARS as f32))
                })
                .child(
                    el().size(3., height)
                        .radius(1.5)
                        .fill(color(if done {
                            theme::accent()
                        } else {
                            theme::muted()
                        }))
                        .opacity(if done { 1. } else { 0.55 }),
                )
        }))
        .child(
            el().pin_frac(Some(played), None, None, None)
                .mt(7.)
                .ml(-6.)
                .size(12., 12.)
                .radius(6.)
                .fill(color(theme::accent())),
        );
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
                .label(if playing { "Pause" } else { "Play" })
                .on_press(toggle)
                .child(
                    icon(if playing { Icon::Pause } else { Icon::Play }, 22.)
                        .color(color(theme::text())),
                ),
        )
        .child(row().grow(1.).min_w(0.).child(track))
        .children(trail)
}

/// The voice note's clock, shown on the time line: elapsed while it
/// plays, its length otherwise.
pub(super) fn voice_clock(m: &Message, player: Option<&playback::Player>, busy: bool) -> String {
    if busy && player.is_none() {
        return "Loading…".into();
    }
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

fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1048576 => format!("{:.1} KB", bytes as f64 / 1024.),
        _ => format!("{:.1} MB", bytes as f64 / 1048576.),
    }
}
