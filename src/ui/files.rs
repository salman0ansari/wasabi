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
        .when(m.kind != Kind::ViewOnce && (!busy || !play), |d| {
            d.child(button(
                "save-file",
                if busy { "Cancel" } else { "Save as…" },
                true,
            ))
        })
}
