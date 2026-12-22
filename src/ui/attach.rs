//! File selection and microphone capture are drafts until an explicit send.
use super::*;
use crate::media::{Attachment, Payload, Pick};
use crate::playback;
use rune::{Cycle, FileDialogOptions, Transition};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

pub(super) enum Draft {
    Picking {
        /// Which request this is, so a late answer can't fill another draft.
        id: u64,
        /// Reading the chosen files; None while the dialog is open.
        task: Option<Task>,
    },
    Recording {
        control: playback::Control,
        started: Instant,
        _task: Task,
        /// Redraws the elapsed time.
        tick: Task,
    },
    Ready {
        files: Vec<Attachment>,
        label: String,
        preview: Option<(playback::Control, Task)>,
    },
}

impl Draft {
    fn caption(&self) -> bool {
        matches!(self, Self::Ready{files,..} if matches!(files[0].payload, Payload::Photo{..}|Payload::Document(_)|Payload::Video))
    }
}

/// The recording dot's opacity over one beat.
const PULSE: &[(f32, f32)] = &[
    (0., 1.),
    (0.125, 0.897),
    (0.25, 0.65),
    (0.375, 0.403),
    (0.5, 0.3),
    (0.625, 0.403),
    (0.75, 0.65),
    (0.875, 0.897),
    (1., 1.),
];

fn button(id: &'static str, label: &'static str) -> El {
    el().key(id)
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .px(8.)
        .py(4.)
        .radius(6.)
        .hover_fill(color(theme::selected()))
        .press_scale(0.96)
        .child(text(label).font(BODY).color(color(theme::accent())))
}

impl Wasabi {
    /// Whether an attachment may be started now.
    fn can_attach(&self) -> bool {
        self.selected.is_some()
            && self.editing.is_none()
            && self.replying_to.is_none()
            && self.attachment.is_none()
    }

    /// A new draft waiting for files, and the number that names it.
    fn start_picking(&mut self) -> u64 {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        self.problem = None;
        self.attachment = Some(Draft::Picking { id, task: None });
        id
    }

    fn picking(&self, wanted: u64) -> bool {
        matches!(&self.attachment, Some(Draft::Picking { id, .. }) if *id == wanted)
    }

    pub(super) fn pick(&mut self, pick: Pick, tx: &mut Tx) {
        if !self.can_attach() {
            return;
        }
        let id = self.start_picking();
        let options = FileDialogOptions {
            title: "Attach".into(),
            confirm_label: Some("Attach".into()),
            ..Default::default()
        };
        let answer = move |s: &mut Wasabi,
                           result: Result<Option<Vec<PathBuf>>, rune::FileDialogError>,
                           tx: &mut Tx| {
            if !s.picking(id) {
                return;
            }
            match result {
                Ok(Some(paths)) if !paths.is_empty() => s.prepare(id, paths, pick, None),
                Ok(_) => {
                    s.attachment = None;
                    s.focus_main(tx);
                }
                Err(_) => {
                    s.attachment = None;
                    s.problem = Some("Could not open the desktop file picker.".into());
                    s.focus_main(tx);
                }
            }
        };
        if pick == Pick::Sticker {
            tx.open_file(options, move |s: &mut Wasabi, result, tx| {
                answer(s, result.map(|path| path.map(|p| vec![p])), tx)
            });
        } else {
            tx.open_files(options, answer);
        }
    }

    /// Attach files dropped on the chat: photos and MP4s as media when they
    /// all are, anything else as files.
    pub(super) fn drop_files(&mut self, paths: Vec<PathBuf>, _tx: &mut Tx) {
        let media = paths.iter().all(|p| {
            p.extension().and_then(|e| e.to_str()).is_some_and(|e| {
                ["jpg", "jpeg", "png", "webp", "mp4"]
                    .iter()
                    .any(|m| e.eq_ignore_ascii_case(m))
            })
        });
        self.attach_paths(paths, if media { Pick::Media } else { Pick::File }, None);
    }

    /// Attach an image pasted into the message box, as a photo. The clipboard
    /// hands images over as PNG.
    pub(super) fn paste_image(&mut self, png: &[u8], _tx: &mut Tx) {
        // Kept until the attachment is read, then removed with the folder.
        let saved = tempfile::tempdir().and_then(|dir| {
            let path = dir.path().join("pasted.png");
            std::fs::write(&path, png)?;
            Ok((dir, path))
        });
        match saved {
            Ok((dir, path)) => self.attach_paths(vec![path], Pick::Media, Some(dir)),
            Err(e) => self.problem = Some(format!("Couldn't paste the image: {e}").into()),
        }
    }

    fn attach_paths(&mut self, paths: Vec<PathBuf>, pick: Pick, temp: Option<tempfile::TempDir>) {
        if !self.can_attach() || paths.is_empty() {
            return;
        }
        let id = self.start_picking();
        self.prepare(id, paths, pick, temp);
    }

    /// Read the chosen files into the draft, off the UI thread.
    fn prepare(
        &mut self,
        id: u64,
        paths: Vec<PathBuf>,
        pick: Pick,
        temp: Option<tempfile::TempDir>,
    ) {
        let label = paths
            .iter()
            .filter_map(|p| p.file_name())
            .map(|p| playback::filename(&p.to_string_lossy()))
            .collect::<Vec<_>>()
            .join(", ");
        let reading = self.work(
            move || {
                let files = crate::media::prepare(paths, pick);
                drop(temp);
                files
            },
            move |this, files, tx| {
                if !this.picking(id) {
                    return;
                }
                this.attachment = match files {
                    Ok(files) => Some(Draft::Ready {
                        files,
                        label,
                        preview: None,
                    }),
                    Err(e) => {
                        this.problem = Some(format!("{e:#}").into());
                        None
                    }
                };
                this.focus_main(tx);
            },
        );
        if let Some(Draft::Picking { task, .. }) = &mut self.attachment {
            *task = Some(reading);
        }
    }

    fn recording_tick(&self) -> Task {
        self.after(Duration::from_secs(1), |this, _| {
            if matches!(this.attachment, Some(Draft::Recording { .. })) {
                let next = this.recording_tick();
                if let Some(Draft::Recording { tick, .. }) = &mut this.attachment {
                    *tick = next;
                }
            }
        })
    }

    pub(super) fn record(&mut self, _tx: &mut Tx) {
        if !self.can_attach() {
            return;
        }
        self.problem = None;
        self.active = None;
        let (control, done) = playback::record();
        let task = self.wait(done, |this, result, _| {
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
        });
        self.attachment = Some(Draft::Recording {
            started: Instant::now(),
            control,
            _task: task,
            tick: self.recording_tick(),
        });
    }

    /// End a recording under way, keeping what was said, and any playing
    /// back of one.
    pub(super) fn stop_recording(&mut self) {
        match &mut self.attachment {
            Some(Draft::Recording { control, .. }) => control.stop(),
            Some(Draft::Ready { preview, .. }) => *preview = None,
            _ => {}
        }
    }

    fn listen(&mut self, _tx: &mut Tx) {
        let bytes = match &mut self.attachment {
            Some(Draft::Ready { files, preview, .. }) => {
                if preview.take().is_some() {
                    return;
                }
                files[0].bytes.clone()
            }
            _ => return,
        };
        let (control, _, done) = playback::play(bytes);
        let task = self.wait(done, |this, result, _| {
            if let Some(Draft::Ready { preview, .. }) = &mut this.attachment {
                *preview = None;
            }
            if !matches!(result, Ok(Ok(_))) {
                this.problem = Some("Unable to play recording.".into());
            }
        });
        if let Some(Draft::Ready { preview, .. }) = &mut self.attachment {
            *preview = Some((control, task));
        }
    }

    pub(super) fn send_attachment(&mut self, text: Option<String>, tx: &mut Tx) {
        let Some(chat) = self.selected.clone() else {
            return;
        };
        let caption = self.attachment.as_ref().is_some_and(Draft::caption);
        let Some(Draft::Ready { files, .. }) = self.attachment.take() else {
            return;
        };
        let caption = caption
            .then(|| text.unwrap_or_else(|| self.composer.text().trim().to_owned()))
            .filter(|s| !s.is_empty())
            .map(|text| self.outgoing(text));
        if caption.is_some() {
            self.draft_seq += 1;
            self.drafts.insert(chat.clone(), String::new());
            self.set_by_us = Some(String::new());
            self.composer.set("");
        }
        let _ = self.commands.send(Command::SendFiles {
            chat,
            files,
            caption,
        });
        self.focus_main(tx);
    }

    pub(super) fn composer_bar(&self) -> El {
        let mut area = col().gap(8.);
        if let Some(draft) = &self.attachment {
            let line = |s: String| text(s).font(BODY).color(color(theme::text()));
            let controls = row()
                .key("attachment-preview")
                .h(40.)
                .px(8.)
                .center_y()
                .gap(8.);
            let controls = match draft {
                Draft::Picking { .. } => controls.child(line("Preparing attachment…".into())),
                Draft::Recording { started, .. } => {
                    let elapsed = started.elapsed().as_secs();
                    controls
                        .child(
                            el().key("recording-pulse")
                                .size(9., 9.)
                                .radius(4.5)
                                .fill(color(theme::danger()))
                                .cycle(Cycle {
                                    period: 1.2,
                                    phase: 0.,
                                    stops: PULSE,
                                    still: 1.,
                                    fps: 20.,
                                }),
                        )
                        .child(
                            line(format!(
                                "Recording  {}:{:02} / 5:00",
                                elapsed / 60,
                                elapsed % 60
                            ))
                            .color(color(theme::danger())),
                        )
                        .child(button("stop-record", "Stop").on_press(|s: &mut Wasabi| {
                            if let Some(Draft::Recording { control, .. }) = &s.attachment {
                                control.stop();
                            }
                        }))
                }
                Draft::Ready {
                    files,
                    label,
                    preview,
                } => {
                    let controls = if let Payload::Voice { seconds, waveform } = &files[0].payload {
                        controls
                            .child(
                                button("listen", if preview.is_some() { "Stop" } else { "Listen" })
                                    .on_press(|s: &mut Wasabi, tx: &mut Tx| s.listen(tx)),
                            )
                            .child(files::waveform(waveform))
                            .child(line(format!("{}:{:02}", seconds / 60, seconds % 60)))
                    } else {
                        let kind = match files[0].payload {
                            Payload::Sticker { .. } => "Sticker",
                            Payload::Document(_) => "File",
                            _ if files.len() > 1 => "Album",
                            Payload::Video => "Video",
                            _ => "Photo",
                        };
                        controls.child(
                            line(format!("{kind} · {label}"))
                                .grow(1.)
                                .min_w(0.)
                                .truncate(),
                        )
                    };
                    let send = if files.len() > 1 {
                        format!("Send {}", files.len())
                    } else {
                        "Send".into()
                    };
                    controls.child(
                        el().key("send-file")
                            .role("button")
                            .label(send.clone())
                            .focusable(true)
                            .cursor(Cursor::Pointer)
                            .px(12.)
                            .py(4.)
                            .radius(6.)
                            .fill(color(theme::accent()))
                            .hover_fill(color(theme::accent()).alpha(0.85))
                            .press_scale(0.96)
                            .child(text(send).font(BODY).color(color(theme::bg())))
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.send_attachment(None, tx)),
                    )
                }
            };
            let discard =
                button("discard-file", "Cancel").on_press(|s: &mut Wasabi, tx: &mut Tx| {
                    s.attachment = None;
                    s.focus_main(tx);
                });
            area = area.child(
                controls
                    .child(discard)
                    .transition(Transition::offset(0., 8.).combined(Transition::opacity())),
            );
            if !draft.caption() {
                return area;
            }
        }
        area.child(self.composer_input())
    }

    fn composer_input(&self) -> El {
        let normal =
            self.editing.is_none() && self.replying_to.is_none() && self.attachment.is_none();
        let typed = !self.composer.text().trim().is_empty();
        let control = |id: &'static str, label: &'static str| {
            el().key(id)
                .role("button")
                .label(label)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .size(40., 40.)
                .radius(20.)
                .center()
                .press_scale(0.96)
        };
        let field = self
            .composer
            .view(|s| Some(&mut s.composer))
            .return_inserts_newline(self.settings.ctrl_enter_sends)
            .font(rune::TextStyle::new(15., 400.).lh(22.))
            .on_input_paste(|s: &mut Wasabi, content, tx| {
                // Anything with text pastes as text.
                match content.image() {
                    Some(image) if content.text().is_empty() => {
                        s.paste_image(image.png(), tx);
                        true
                    }
                    _ => false,
                }
            });
        // The buttons stay by the last line as the box grows upward.
        row()
            .items_end()
            .gap(4.)
            // Attach first, then emoji, as in WhatsApp.
            .when(normal, |d| {
                d.child(
                    control("attach", "Attach")
                        .hover_fill(color(theme::border()))
                        .child(icon(Icon::Plus, 20.).color(color(theme::text())))
                        .on_press(|s: &mut Wasabi, tx: &mut Tx| {
                            let (x, y) = tx
                                .press_point()
                                .map_or((0., s.window.get().1), |p| (p.window_x, p.window_y));
                            s.show_popup(popup::Target::Attach, x, y, tx);
                        }),
                )
            })
            .child(
                control("emoji", "Emoji")
                    .hover_fill(color(theme::border()))
                    .child(icon(Icon::FaceSlightlySmiling, 20.).color(color(theme::text())))
                    .on_press(|s: &mut Wasabi, tx: &mut Tx| {
                        s.open_emoji(super::emoji::EmojiTarget::Composer, tx)
                    }),
            )
            .child(
                col()
                    .key("composer-box")
                    .grow(1.)
                    .min_w(0.)
                    .px(8.)
                    // One line is as tall as the buttons beside it.
                    .py(9.)
                    .child(rune::auto_grow(field, 1, 6)),
            )
            .when(normal || (typed && self.attachment.is_none()), |d| {
                // One stable target: the action follows the current text at
                // once, even halfway through the visual swap.
                let swap = || Transition::scale(0.6).combined(Transition::opacity());
                let action = if typed {
                    control("composer-action", "Send")
                        .hover_group()
                        .child(
                            el().key("send-face")
                                .size(40., 40.)
                                .radius(20.)
                                .center()
                                .fill(color(theme::accent()))
                                .group_fill(color(0x047443))
                                .transition(swap())
                                .child(
                                    icon(Icon::SendHorizontal, 20.).color(color(theme::panel())),
                                ),
                        )
                        .on_press(|s: &mut Wasabi, tx: &mut Tx| {
                            let text = s.composer.text().trim().to_owned();
                            if !text.is_empty() {
                                s.field_submitted("composer", text, tx);
                            }
                        })
                } else {
                    control("composer-action", "Record voice note")
                        .hover_fill(color(theme::border()))
                        .child(
                            el().key("record-face")
                                .transition(swap())
                                .child(icon(Icon::Mic, 20.).color(color(theme::text()))),
                        )
                        .on_press(|s: &mut Wasabi, tx: &mut Tx| {
                            tx.blur();
                            s.record(tx);
                        })
                };
                d.child(action)
            })
    }
}
