//! File selection and microphone capture are drafts until an explicit send.
use super::*;
use crate::media::{Attachment, Payload, Pick};
use crate::playback;
use gpui::Task;
use std::time::{Duration, Instant};

pub(super) enum Draft {
    Menu,
    Picking {
        _task: Task<()>,
    },
    Recording {
        control: playback::Control,
        started: Instant,
        _task: Task<()>,
    },
    Ready {
        files: Vec<Attachment>,
        label: String,
        preview: Option<Task<()>>,
    },
}

impl Draft {
    fn caption(&self) -> bool {
        matches!(self, Self::Ready{files,..} if matches!(files[0].payload, Payload::Photo{..}|Payload::Document(_)|Payload::Video))
    }
}

fn button(id: &'static str, text: &'static str) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .cursor_pointer()
        .px_2()
        .py_1()
        .rounded_md()
        .text_sm()
        .text_color(rgb(theme::accent()))
        .hover(|d| d.bg(rgb(theme::selected())))
        .child(text)
}

impl Wasabi {
    pub(super) fn pick(&mut self, pick: Pick, cx: &mut Context<Self>) {
        if self.selected.is_none()
            || self.editing.is_some()
            || self.replying_to.is_some()
            || !matches!(self.attachment, None | Some(Draft::Menu))
        {
            return;
        }
        self.problem = None;
        let dialog = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: pick != Pick::Sticker,
            prompt: Some("Attach".into()),
        });
        let task = cx.spawn(async move |this, cx| {
            let result = match dialog.await {
                Ok(Ok(Some(paths))) if !paths.is_empty() => prepare(paths, pick, cx).await,
                Ok(Ok(_)) => Ok(None),
                _ => Err(anyhow::anyhow!("Could not open the desktop file picker.")),
            };
            this.update(cx, |this, cx| {
                this.attachment = result.unwrap_or_else(|e| {
                    this.problem = Some(format!("{e:#}").into());
                    None
                });
                this.focus_composer = true;
                cx.notify();
            })
            .ok();
        });
        self.attachment = Some(Draft::Picking { _task: task });
        cx.notify();
    }

    /// Attach files dropped on the chat: photos and MP4s as media when they
    /// all are, anything else as files.
    pub(super) fn drop_files(&mut self, paths: Vec<std::path::PathBuf>, cx: &mut Context<Self>) {
        let media = paths.iter().all(|p| {
            p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                ["jpg", "jpeg", "png", "webp", "mp4"]
                    .iter()
                    .any(|m| e.eq_ignore_ascii_case(m))
            })
        });
        self.attach_paths(
            paths,
            if media { Pick::Media } else { Pick::File },
            None,
            cx,
        );
    }

    /// Attach an image pasted into the message box, as a photo.
    pub(super) fn paste_image(&mut self, image: &gpui::Image, cx: &mut Context<Self>) {
        let ext = match image.format {
            gpui::ImageFormat::Png => "png",
            gpui::ImageFormat::Jpeg => "jpg",
            gpui::ImageFormat::Webp => "webp",
            _ => {
                self.problem = Some("Paste a PNG, JPEG or WebP image.".into());
                cx.notify();
                return;
            }
        };
        // Kept until the attachment is read, then removed with the folder.
        let saved = tempfile::tempdir().and_then(|dir| {
            let path = dir.path().join(format!("pasted.{ext}"));
            std::fs::write(&path, &image.bytes)?;
            Ok((dir, path))
        });
        match saved {
            Ok((dir, path)) => self.attach_paths(vec![path], Pick::Media, Some(dir), cx),
            Err(e) => {
                self.problem = Some(format!("Couldn't paste the image: {e}").into());
                cx.notify();
            }
        }
    }

    fn attach_paths(
        &mut self,
        paths: Vec<std::path::PathBuf>,
        pick: Pick,
        temp: Option<tempfile::TempDir>,
        cx: &mut Context<Self>,
    ) {
        if self.selected.is_none()
            || self.editing.is_some()
            || self.replying_to.is_some()
            || !matches!(self.attachment, None | Some(Draft::Menu))
            || paths.is_empty()
        {
            return;
        }
        self.problem = None;
        let task = cx.spawn(async move |this, cx| {
            let result = prepare(paths, pick, cx).await;
            drop(temp);
            this.update(cx, |this, cx| {
                this.attachment = result.unwrap_or_else(|e| {
                    this.problem = Some(format!("{e:#}").into());
                    None
                });
                this.focus_composer = true;
                cx.notify();
            })
            .ok();
        });
        self.attachment = Some(Draft::Picking { _task: task });
        cx.notify();
    }

    pub(super) fn record(&mut self, cx: &mut Context<Self>) {
        if self.attachment.is_some()
            || self.selected.is_none()
            || self.editing.is_some()
            || self.replying_to.is_some()
        {
            return;
        }
        self.problem = None;
        self.active = None;
        let (control, mut done) = playback::record();
        let task = cx.spawn(async move |this, cx| {
            let result = loop {
                let timer = cx.background_executor().timer(Duration::from_secs(1));
                match futures::future::select(&mut done, timer).await {
                    futures::future::Either::Left((result, _)) => break result,
                    _ => {
                        if this.update(cx, |_, cx| cx.notify()).is_err() {
                            return;
                        }
                    }
                }
            };
            this.update(cx, |this, cx| {
                this.attachment = match result {
                    Ok(Ok(file)) => Some(Draft::Ready {
                        files: vec![file],
                        label: "Voice note".into(),
                        preview: None,
                    }),
                    Ok(Err(e)) => {
                        this.problem = Some(format!("{e:#}").into());
                        None
                    }
                    Err(_) => {
                        this.problem = Some("Recorder stopped unexpectedly.".into());
                        None
                    }
                };
                cx.notify();
            })
            .ok();
        });
        self.attachment = Some(Draft::Recording {
            started: Instant::now(),
            control,
            _task: task,
        });
        cx.notify();
    }

    fn listen(&mut self, cx: &mut Context<Self>) {
        if let Some(Draft::Ready { files, preview, .. }) = &mut self.attachment {
            if preview.take().is_none() {
                let (control, done) = playback::play(files[0].bytes.clone(), false);
                *preview = Some(cx.spawn(async move |this, cx| {
                    let _guard = control;
                    let result = done.await;
                    this.update(cx, |this, cx| {
                        if let Some(Draft::Ready { preview, .. }) = &mut this.attachment {
                            *preview = None;
                        }
                        if !matches!(result, Ok(Ok(_))) {
                            this.problem = Some("Unable to play recording.".into());
                        }
                        cx.notify();
                    })
                    .ok();
                }));
            }
            cx.notify();
        }
    }

    pub(super) fn send_attachment(&mut self, text: Option<String>, cx: &mut Context<Self>) {
        let Some(chat) = self.selected.clone() else {
            return;
        };
        let caption = self.attachment.as_ref().is_some_and(Draft::caption);
        let Some(Draft::Ready { files, .. }) = self.attachment.take() else {
            return;
        };
        let caption = caption
            .then(|| text.unwrap_or_else(|| self.composer.read(cx).text().trim().to_owned()))
            .filter(|s| !s.is_empty());
        if caption.is_some() {
            self.draft_seq += 1;
            self.drafts.insert(chat.clone(), String::new());
            self.composer.update(cx, |c, cx| c.replace("", cx));
        }
        let _ = self.commands.send(Command::SendFiles {
            chat,
            files,
            caption,
        });
        self.focus_composer = true;
        cx.notify();
    }

    pub(super) fn composer_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let mut area = div().flex().flex_col().gap_2();
        let discard = button("discard-file", "Cancel").on_click(cx.listener(|this, _, _, cx| {
            this.attachment = None;
            this.focus_composer = true;
            cx.notify();
        }));
        if let Some(draft) = &self.attachment {
            let row = div().flex().items_center().gap_2().text_sm();
            let controls = match draft {
                Draft::Menu => return self.composer_input(cx).into_any_element(),
                Draft::Picking { .. } => row.child("Preparing attachment…"),
                Draft::Recording { started, .. } => {
                    let elapsed = started.elapsed().as_secs();
                    row.child(div().text_color(rgb(theme::danger())).child(format!(
                        "● Recording  {}:{:02} / 5:00",
                        elapsed / 60,
                        elapsed % 60
                    )))
                    .child(
                        button("stop-record", "Stop").on_click(cx.listener(|this, _, _, _| {
                            if let Some(Draft::Recording { control, .. }) = &this.attachment {
                                control.stop();
                            }
                        })),
                    )
                }
                Draft::Ready {
                    files,
                    label,
                    preview,
                } => {
                    let row = if let Payload::Voice { seconds, waveform } = &files[0].payload {
                        row.child(
                            button("listen", if preview.is_some() { "Stop" } else { "Listen" })
                                .on_click(cx.listener(|this, _, _, cx| this.listen(cx))),
                        )
                        .child(files::waveform(waveform))
                        .child(format!(
                            "{}:{:02}",
                            seconds / 60,
                            seconds % 60
                        ))
                    } else {
                        let kind = match files[0].payload {
                            Payload::Sticker { .. } => "Sticker",
                            Payload::Document(_) => "File",
                            _ if files.len() > 1 => "Album",
                            Payload::Video => "Video",
                            _ => "Photo",
                        };
                        row.child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .child(format!("{kind} · {label}")),
                        )
                    };
                    let send = if files.len() > 1 {
                        format!("Send {}", files.len())
                    } else {
                        "Send".into()
                    };
                    row.child(
                        div()
                            .id("send-file")
                            .cursor_pointer()
                            .px_3()
                            .py_1()
                            .rounded_md()
                            .bg(rgb(theme::accent()))
                            .text_color(rgb(theme::bg()))
                            .child(send)
                            .on_click(cx.listener(|this, _, _, cx| this.send_attachment(None, cx))),
                    )
                }
            };
            area = area.child(controls.child(discard));
            if !draft.caption() {
                return area.into_any_element();
            }
        }
        area.child(self.composer_input(cx)).into_any_element()
    }

    fn composer_input(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use gpui::AnimationExt;
        let open = matches!(self.attachment, Some(Draft::Menu));
        let normal =
            self.editing.is_none() && self.replying_to.is_none() && self.attachment.is_none();
        let text = !self.composer.read(cx).text().trim().is_empty();
        let control = |id: &'static str| {
            motion::button(id, cx)
                .size(px(34.))
                .rounded_full()
                .flex_none()
                .cursor_pointer()
                .flex()
                .items_center()
                .justify_center()
                .hover(move |d| {
                    d.bg(rgb(if id == "send" {
                        0x047443
                    } else {
                        theme::raised()
                    }))
                })
        };
        div()
            .flex()
            .relative()
            .items_center()
            .gap_1()
            .child(
                control("emoji")
                    .child(self.motion.icon("emoji", Icon::FaceSlightlySmiling, 21.))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        if open {
                            this.attachment = None;
                        }
                        this.open_emoji(super::emoji::EmojiTarget::Composer, window, cx)
                    })),
            )
            .when(normal || open, |d| {
                d.child(
                    control("attach")
                        .child(self.motion.icon("attach", Icon::Paperclip, 21.))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.attachment = (!open).then_some(Draft::Menu);
                            cx.notify();
                        })),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .mx_1()
                    .px_4()
                    .py_2()
                    .rounded(px(19.))
                    .border_1()
                    .border_color(rgb(theme::border()))
                    .child(self.composer.clone()),
            )
            .when(normal && !text, |d| {
                d.child(
                    control("record")
                        .child(self.motion.icon("record", Icon::Mic, 21.))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.focus.focus(window, cx);
                            this.record(cx);
                        })),
                )
            })
            .when(text && self.attachment.is_none(), |d| {
                d.child(
                    control("send")
                        .bg(rgb(theme::accent()))
                        .child(
                            self.motion
                                .icon("send", Icon::SendHorizontal, 18.)
                                .text_color(rgb(0xffffff)),
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.composer
                                .update(cx, |input, cx| input.submit_text(window, cx))
                        })),
                )
            })
            .when(open, |d| {
                let option = |name: Icon, label: &'static str| {
                    div()
                        .id(label)
                        .p_2()
                        .rounded_lg()
                        .flex()
                        .items_center()
                        .gap_3()
                        .cursor_pointer()
                        .hover(|d| d.bg(rgb(theme::raised())))
                        .child(icon(name, 18.).text_color(rgb(theme::accent())))
                        .child(label)
                };
                d.child(
                    div()
                        .id("attachments")
                        .absolute()
                        .bottom(px(54.))
                        .left(px(24.))
                        .w(px(216.))
                        .rounded(px(16.))
                        .border_1()
                        .border_color(rgb(theme::border()))
                        .shadow_md()
                        .bg(rgb(theme::panel()))
                        .p_2()
                        .occlude()
                        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                            this.attachment = None;
                            cx.notify();
                        }))
                        .children(
                            [
                                (Icon::Image, "Photos and videos", Pick::Media),
                                (Icon::FileText, "Document", Pick::File),
                                (Icon::Sticker, "Sticker", Pick::Sticker),
                            ]
                            .map(|(name, label, pick)| {
                                option(name, label).on_click(
                                    cx.listener(move |this, _, _, cx| this.pick(pick, cx)),
                                )
                            }),
                        )
                        .child(option(Icon::ChartColumn, "Poll").on_click(cx.listener(
                            |this, _, _, cx| {
                                this.attachment = None;
                                this.start_poll(cx);
                            },
                        )))
                        .with_animation(
                            "fade-attach",
                            gpui::Animation::new(Duration::from_millis(100)),
                            |d, t| d.opacity(t),
                        ),
                )
            })
    }
}

/// Read the chosen files into a draft, off the UI thread.
async fn prepare(
    paths: Vec<std::path::PathBuf>,
    pick: Pick,
    cx: &mut gpui::AsyncApp,
) -> anyhow::Result<Option<Draft>> {
    let label = paths
        .iter()
        .filter_map(|p| p.file_name())
        .map(|p| playback::filename(&p.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(", ");
    cx.background_executor()
        .spawn(async move {
            crate::media::prepare(paths, pick).map(|files| {
                Some(Draft::Ready {
                    files,
                    label,
                    preview: None,
                })
            })
        })
        .await
}
