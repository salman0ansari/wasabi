//! Attachment actions belong to the open chat. Dropping the waiting task
//! cancels a download or stops the player.
use super::*;
use crate::model::MediaKey;
use crate::playback;
use anyhow::{Context as _, Result};

pub(super) struct Active {
    pub key: MediaKey,
    /// Set once a voice note starts playing in-process.
    pub player: Option<playback::Player>,
    _task: gpui::Task<()>,
}

impl Wasabi {
    pub fn close_media(&mut self) {
        self.attachment = None;
        self.active = None;
        self.video = None;
        self.viewer = None;
    }

    pub(super) fn get_file(&mut self, message: &Message, save: bool, cx: &mut Context<Self>) {
        let key = message.media_key();
        let kind = message.kind;
        if self.active.take().is_some_and(|a| a.key == key) {
            cx.notify();
            return;
        }
        let once = kind == Kind::ViewOnce;
        if save && once {
            return;
        }
        self.problem = None;
        let prompt = save.then(|| {
            let name =
                playback::filename(message.details.filename.as_deref().unwrap_or(match kind {
                    Kind::Image => "photo.jpg",
                    Kind::Video => "video.mp4",
                    Kind::Sticker => "sticker.webp",
                    Kind::Voice => "voice.ogg",
                    Kind::Audio => "audio.ogg",
                    _ => "document",
                }));
            let dir = dirs::download_dir()
                .or_else(dirs::home_dir)
                .unwrap_or_default();
            cx.prompt_for_new_path(&dir, Some(&name))
        });
        let commands = self.commands.clone();
        let paths = self.paths.clone();
        let active_key = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let run: Result<()> = async {
                let dest = match prompt {
                    Some(dialog) => match dialog.await.context("File picker closed")?? {
                        Some(path) => Some(path),
                        None => return Ok(()),
                    },
                    None => None,
                };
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
                    return cx
                        .background_executor()
                        .spawn(async move { playback::save(&path, &file.bytes) })
                        .await;
                }
                match file.kind {
                    Kind::Image if once => {
                        let image = cx
                            .background_executor()
                            .spawn(async move { crate::media::Preview::decode(&file.bytes) })
                            .await
                            .context("Unsupported photo")?;
                        this.update(cx, |this, cx| {
                            this.viewer = Some(media::Viewer::once(key.clone(), image, cx));
                            cx.notify();
                        })?;
                    }
                    Kind::Video if !once => {
                        let temp = cx
                            .background_executor()
                            .spawn(
                                async move { playback::system_video(&paths.account, &file.bytes) },
                            )
                            .await?;
                        this.update(cx, |this, _| this.video = Some((key.clone(), temp)))?;
                        return Ok(());
                    }
                    Kind::Audio | Kind::Voice | Kind::Video => {
                        let (_control, started, done) =
                            playback::play(file.bytes, file.kind == Kind::Video);
                        if let Ok(player) = started.await {
                            this.update(cx, |this, cx| {
                                if let Some(active) = this.active.as_mut() {
                                    active.player = Some(player);
                                }
                                cx.notify();
                            })?;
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
            .await;
            this.update(cx, |this, cx| {
                this.active = None;
                if let Err(error) = run {
                    this.problem = Some(format!("{error:#}").into());
                }
                cx.notify();
            })
            .ok();
        });
        self.active = Some(Active {
            key: active_key,
            player: None,
            _task: task,
        });
        cx.notify();
    }
}

pub(super) fn waveform(samples: &[u8]) -> impl IntoElement {
    let peak = samples.iter().copied().max().unwrap_or(1).max(1) as f32;
    div()
        .flex()
        .items_center()
        .h(px(28.))
        .gap(px(1.))
        .children(samples.iter().take(64).map(|sample| {
            div()
                .w(px(2.))
                .h(px(2. + 24. * f32::from(*sample) / peak))
                .rounded_full()
                .bg(rgb(theme::accent()))
        }))
}

pub(super) fn actions(m: &Message, view: &WeakEntity<Wasabi>, busy: bool) -> impl IntoElement {
    let button = |id: &'static str, label: &'static str, save| {
        let message = m.clone();
        let view = view.clone();
        div()
            .id((id, m.row as u64))
            .cursor_pointer()
            .text_color(rgb(theme::accent()))
            .hover(|d| d.text_color(rgb(theme::text())))
            .child(label)
            .on_click(move |_, _, cx| {
                view.update(cx, |this, cx| this.get_file(&message, save, cx))
                    .ok();
            })
    };
    let play = matches!(
        m.kind,
        Kind::Video | Kind::Voice | Kind::Audio | Kind::ViewOnce
    );
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap_2()
        .text_xs()
        .text_color(rgb(theme::muted()))
        .when(play, |d| {
            d.child(button(
                "play",
                if busy {
                    "■ Stop"
                } else {
                    match m.kind {
                        Kind::Video => "▶ Open video",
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
        .children(
            m.details
                .seconds
                .map(|s| format!("{}:{:02}", s / 60, s % 60)),
        )
        .children(m.details.size.map(|s| match s {
            0..1024 => format!("{s} B"),
            1024..1048576 => format!("{:.1} KiB", s as f64 / 1024.),
            _ => format!("{:.1} MiB", s as f64 / 1048576.),
        }))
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
    photo: gpui::AnyElement,
    view: &WeakEntity<Wasabi>,
) -> impl IntoElement {
    const BARS: usize = 40;
    let played = player.map_or(0., |p| p.fraction());
    let playing = player.is_some_and(|p| !p.paused());
    let bars = bars(&m.details.waveform, BARS);
    let toggle = {
        let (message, view, player) = (m.clone(), view.clone(), player.cloned());
        move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut gpui::App| {
            cx.stop_propagation();
            match &player {
                Some(p) => p.set_paused(!p.paused()),
                None => {
                    view.update(cx, |this, cx| this.get_file(&message, false, cx))
                        .ok();
                }
            }
        }
    };
    // While it plays (or is paused), the photo makes way for the speed.
    let avatar = match player {
        Some(p) => {
            let (p, view) = (p.clone(), view.clone());
            let label = match p.speed() {
                s if s >= 2. => "2×",
                s if s > 1. => "1.5×",
                _ => "1×",
            };
            div()
                .flex_none()
                .size(px(46.))
                .flex()
                .items_center()
                .justify_center()
                .child(
                    div()
                        .id(("voice-speed", m.row as u64))
                        .h(px(26.))
                        .min_w(px(40.))
                        .px_2()
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(gpui::rgba(0x0000_0080))
                        .text_color(rgb(0xffffff))
                        .text_xs()
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .cursor_pointer()
                        .child(label)
                        .on_click(move |_, _, cx| {
                            cx.stop_propagation();
                            p.cycle_speed();
                            // Paused, nothing else would redraw the label.
                            view.update(cx, |_, cx| cx.notify()).ok();
                        }),
                )
        }
        None => div()
            .relative()
            .flex_none()
            .size(px(46.))
            .child(photo)
            .child(
                div()
                    .absolute()
                    .bottom(px(-2.))
                    .left(px(-2.))
                    .child(icon(Icon::Mic, 16.).text_color(rgb(theme::accent()))),
            ),
    };
    let track = div()
        .relative()
        .h(px(26.))
        .flex()
        .items_center()
        .children(bars.into_iter().enumerate().map(|(i, height)| {
            let done = (i as f32 + 0.5) / BARS as f32 <= played;
            let seek = player.cloned();
            div()
                .id(("voice-seek", (m.row as u64) << 8 | i as u64))
                .flex_1()
                .h_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when_some(seek, |d, p| {
                    d.on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        p.seek(i as f32 / BARS as f32);
                    })
                })
                .child(
                    div()
                        .w(px(3.))
                        .h(px(height))
                        .rounded_full()
                        .bg(rgb(if done {
                            theme::accent()
                        } else {
                            theme::muted()
                        }))
                        .opacity(if done { 1. } else { 0.55 }),
                )
        }))
        .child(
            div()
                .absolute()
                .top(px(7.))
                .left(gpui::relative(played))
                .ml(px(-6.))
                .size(px(12.))
                .rounded_full()
                .bg(rgb(theme::accent())),
        );
    // Our own notes show our photo first, as on the phone.
    let (lead, trail) = if m.from_me {
        (Some(avatar), None)
    } else {
        (None, Some(avatar))
    };
    div()
        .flex()
        .items_center()
        .gap_3()
        .w(px(300.))
        .max_w_full()
        .py_0p5()
        .children(lead)
        .child(
            div()
                .id(("voice-play", m.row as u64))
                .flex_none()
                .size(px(32.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .rounded_full()
                .hover(|s| s.bg(rgb(theme::raised())))
                .on_click(toggle)
                .child(
                    icon(if playing { Icon::Pause } else { Icon::Play }, 22.)
                        .text_color(rgb(theme::text())),
                ),
        )
        .child(div().flex_1().min_w_0().child(track))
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
pub(super) fn document(m: &Message, busy: bool, view: &WeakEntity<Wasabi>) -> impl IntoElement {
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
    let tint = match ext.as_deref() {
        Some("PDF") => 0xe5534b,
        Some("DOC" | "DOCX" | "ODT" | "RTF") => 0x4a90e2,
        Some("XLS" | "XLSX" | "ODS" | "CSV") => 0x2ea44f,
        Some("PPT" | "PPTX" | "ODP") => 0xe08a2c,
        Some("ZIP" | "RAR" | "7Z" | "TAR" | "GZ") => 0xb08d57,
        _ => 0x3b9fd8,
    };
    let facts = [ext, m.details.size.map(size)]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" • ");
    let (message, view) = (m.clone(), view.clone());
    div()
        .w(px(300.))
        .max_w_full()
        .p_2()
        .rounded(px(8.))
        .bg(gpui::rgba(0x0000_0024))
        .flex()
        .items_center()
        .gap_3()
        .child(icon(Icon::FileText, 30.).text_color(rgb(tint)))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .child(div().truncate().child(name))
                .child(
                    div()
                        .text_size(px(11.))
                        .text_color(rgb(theme::muted()))
                        .child(facts),
                ),
        )
        .when(m.has_original, |d| {
            d.child(
                div()
                    .id(("save-document", m.row as u64))
                    .flex_none()
                    .size(px(34.))
                    .rounded_full()
                    .border_1()
                    .border_color(rgb(theme::muted()))
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(theme::raised())))
                    .on_click(move |_, _, cx| {
                        cx.stop_propagation();
                        view.update(cx, |this, cx| this.get_file(&message, true, cx))
                            .ok();
                    })
                    .child(icon(if busy { Icon::X } else { Icon::Download }, 17.)),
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
