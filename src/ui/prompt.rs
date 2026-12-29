//! One line of text asked for over the chat: a group's name or
//! description, an invite link to join, or a Status post. Or a yes before
//! something that can't be undone.
use super::rt::{field_box, pill_button};
use super::*;
use crate::wa::{ChatAction, GroupAct};
use rune::{Pixels, SurfaceFit, Transition};

#[derive(Clone)]
pub(super) enum Ask {
    NewGroup,
    Join,
    Rename(String),
    Describe(String),
    Status,
    FollowChannel,
    /// Confirmations: the chat and its name, or the chats to mark read.
    Block(String, SharedString),
    ClearChat(String, SharedString),
    DeleteChat(String, SharedString),
    /// Ring everyone in this group, with video or not.
    CallGroup(String, SharedString, bool),
    /// Join the call this link leads to.
    JoinCall(String),
    /// A call link just made, already copied.
    CallLink(String),
    MarkAllRead(Vec<String>),
}

pub(super) struct Prompt {
    ask: Ask,
    pub(super) input: TextField,
    /// Who a Status post would reach, once known, or why it can't be posted.
    audience: Option<Result<String, String>>,
    /// The photo or video a Status post carries.
    file: Attached,
}

/// A Status post's photo or video.
enum Attached {
    None,
    /// The desktop's file picker is open.
    Choosing,
    /// Being read; dropping the task stops it from being used.
    Reading {
        _task: Task,
    },
    Ready {
        name: String,
        file: Box<crate::media::StatusFile>,
        preview: Option<Pixels>,
    },
    Failed(String),
}

impl Ask {
    fn title(&self) -> &'static str {
        match self {
            Ask::NewGroup => "New group",
            Ask::Join => "Join a group or call",
            Ask::Rename(_) => "Rename group",
            Ask::Describe(_) => "Group description",
            Ask::Status => "New status",
            Ask::FollowChannel => "Follow a channel",
            Ask::ClearChat(..) => "Clear this chat?",
            Ask::DeleteChat(..) => "Delete this chat?",
            Ask::MarkAllRead(_) => "Mark all as read?",
            Ask::Block(..) => "Block this contact?",
            Ask::CallGroup(_, _, true) => "Start a group video call?",
            Ask::CallGroup(_, _, false) => "Start a group voice call?",
            Ask::JoinCall(_) => "Join this call?",
            Ask::CallLink(_) => "Call link copied",
        }
    }

    /// What a confirmation says, or None when a line of text is asked for.
    fn question(&self) -> Option<String> {
        Some(match self {
            Ask::Block(_, name) => {
                format!("{name} will no longer be able to call you or send you messages.")
            }
            Ask::ClearChat(_, name) => format!(
                "All messages in {name} will be deleted from your devices. The chat stays in your list."
            ),
            Ask::DeleteChat(_, name) => {
                format!("{name} and all its messages will be deleted from your devices.")
            }
            Ask::MarkAllRead(chats) => format!(
                "Mark {} chats as read? Their senders will see read receipts if yours are on.",
                chats.len()
            ),
            Ask::CallGroup(_, name, _) => format!("Everyone in {name} will be rung."),
            Ask::JoinCall(link) => match crate::calls::read_link(link) {
                Some((true, _)) => {
                    "Your microphone turns on when you join. Your camera stays off until you turn it on."
                }
                _ => "Your microphone turns on when you join.",
            }
            .into(),
            Ask::CallLink(link) => {
                format!("{link}\n\nAnyone on WhatsApp who has this link can join the call.")
            }
            _ => return None,
        })
    }

    /// The button that does nothing.
    fn dismissal(&self) -> &'static str {
        match self {
            Ask::CallLink(_) => "Done",
            _ => "Cancel",
        }
    }

    fn destructive(&self) -> bool {
        matches!(
            self,
            Ask::Block(..) | Ask::ClearChat(..) | Ask::DeleteChat(..)
        )
    }

    fn placeholder(&self) -> &'static str {
        match self {
            Ask::NewGroup | Ask::Rename(_) => "Group name",
            Ask::Join => "Invite or call link",
            Ask::Describe(_) => "Description (empty removes it)",
            Ask::Status => "Type a status",
            Ask::FollowChannel => "Channel link, like https://whatsapp.com/channel/…",
            Ask::Block(..)
            | Ask::ClearChat(..)
            | Ask::DeleteChat(..)
            | Ask::CallGroup(..)
            | Ask::JoinCall(_)
            | Ask::CallLink(_)
            | Ask::MarkAllRead(_) => "",
        }
    }

    fn action(&self) -> &'static str {
        match self {
            Ask::NewGroup => "Create",
            Ask::Join => "Join",
            Ask::Rename(_) | Ask::Describe(_) => "Save",
            Ask::Status => "Post",
            Ask::FollowChannel => "Follow",
            Ask::ClearChat(..) => "Clear chat",
            Ask::DeleteChat(..) => "Delete chat",
            Ask::MarkAllRead(_) => "Mark as read",
            Ask::Block(..) => "Block",
            Ask::CallGroup(..) => "Call",
            Ask::JoinCall(_) | Ask::CallLink(_) => "Join",
        }
    }
}

impl Wasabi {
    /// Ask for a line of text, starting from `text`.
    pub(super) fn ask(&mut self, ask: Ask, text: &str, tx: &mut Tx) {
        let mut input = TextField::new("prompt", ask.placeholder());
        input.set(text);
        if matches!(ask, Ask::Status) {
            let (reply, audience) = tokio::sync::oneshot::channel();
            let _ = self.commands.send(Command::StatusAudience { reply });
            self.wait(audience, |this, audience, _tx| {
                let audience = audience.unwrap_or_else(|_| Err("wasabi isn't connected".into()));
                if let Some(p) = this
                    .prompt
                    .as_mut()
                    .filter(|p| matches!(p.ask, Ask::Status))
                {
                    p.audience = Some(audience);
                }
            })
            .detach();
        }
        // A confirmation has no field, and Enter mustn't reach the message box.
        if ask.question().is_some() {
            tx.blur();
        } else {
            tx.focus_when_shown(input.key, false);
        }
        self.prompt = Some(Prompt {
            ask,
            input,
            audience: None,
            file: Attached::None,
        });
    }

    /// The Status form, while it is open.
    fn status_form(&mut self) -> Option<&mut Prompt> {
        self.prompt
            .as_mut()
            .filter(|p| matches!(p.ask, Ask::Status))
    }

    fn pick_status_file(&mut self, tx: &mut Tx) {
        let Some(form) = self.status_form() else {
            return;
        };
        form.file = Attached::Choosing;
        let options = rune::FileDialogOptions {
            title: "Photo or video for your Status".into(),
            confirm_label: Some("Choose".into()),
            filters: vec![(
                "Photos and videos".into(),
                ["jpg", "jpeg", "png", "webp", "mp4"]
                    .map(String::from)
                    .into(),
            )],
            ..Default::default()
        };
        tx.open_file(options, |s: &mut Wasabi, result, tx| {
            // Another form may have been opened while the picker was up.
            if !matches!(s.status_form(), Some(p) if matches!(p.file, Attached::Choosing)) {
                return;
            }
            let file = match result {
                Ok(Some(path)) => s.read_status_file(path),
                Ok(None) => Attached::None,
                Err(_) => Attached::Failed("Could not open the desktop file picker.".into()),
            };
            if let Some(form) = s.status_form() {
                form.file = file;
                tx.focus_when_shown(form.input.key, false);
            }
        });
    }

    fn read_status_file(&self, path: std::path::PathBuf) -> Attached {
        let name = path
            .file_name()
            .map(|n| crate::playback::filename(&n.to_string_lossy()))
            .unwrap_or_default();
        let task = self.work(
            move || {
                let file = crate::media::prepare_status(path)?;
                let preview = crate::media::decode(&file.thumbnail)
                    .map(|p| (p.width(), p.height(), p.into_raw()));
                anyhow::Ok((file, preview))
            },
            move |this, read, _tx| {
                let Some(form) = this.status_form() else {
                    return;
                };
                form.file = match read {
                    Ok((file, preview)) => Attached::Ready {
                        name,
                        file: Box::new(file),
                        preview: preview.map(|(w, h, rgba)| Pixels::from_rgba(w, h, rgba)),
                    },
                    Err(e) => Attached::Failed(format!("{e:#}")),
                };
            },
        );
        Attached::Reading { _task: task }
    }

    /// The photo or video in the Status form, or the button that adds one.
    fn status_file(&self, file: &Attached) -> El {
        let note = |line: String, tint: u32| {
            text(line)
                .font(BODY)
                .color(color(tint))
                .wrap()
                .grow(1.)
                .min_w(0.)
        };
        let add = |label: &'static str| {
            pill_button("status-file", label, None)
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.pick_status_file(tx))
        };
        let line = row().gap(12.).center_y();
        match file {
            Attached::None => line.child(add("Add a photo or video")),
            Attached::Choosing => line.child(note("Choosing a file…".into(), theme::muted())),
            Attached::Reading { .. } => {
                line.child(note("Preparing your file…".into(), theme::muted()))
            }
            Attached::Failed(why) => line
                .child(note(why.clone(), theme::danger()))
                .child(add("Choose another")),
            Attached::Ready {
                name,
                file,
                preview,
            } => {
                let kind = match file.seconds {
                    Some(s) => format!("Video, {}:{:02}", s / 60, s % 60),
                    None => "Photo".to_owned(),
                };
                line.when_some(preview.as_ref(), |d, p| {
                    d.child(
                        el().size(56., 56.)
                            .radius(8.)
                            .clip_rounded(8.)
                            .pixels_fit(p, SurfaceFit::Fill),
                    )
                })
                .child(
                    col()
                        .grow(1.)
                        .min_w(0.)
                        .gap(2.)
                        .child(
                            text(name.clone())
                                .font(BODY)
                                .color(color(theme::text()))
                                .truncate(),
                        )
                        .child(text(kind).font(SMALL).color(color(theme::muted()))),
                )
                .child(
                    super::rt::round_button("status-file-remove", "Remove", Icon::X).on_press(
                        |s: &mut Wasabi| {
                            if let Some(form) = s.status_form() {
                                form.file = Attached::None;
                            }
                        },
                    ),
                )
            }
        }
    }

    pub(super) fn close_prompt(&mut self, tx: &mut Tx) {
        self.end_check();
        self.prompt = None;
        self.focus_main(tx);
    }

    pub(super) fn answer(&mut self, tx: &mut Tx) {
        let Some(prompt) = &mut self.prompt else {
            return;
        };
        let text = prompt.input.text().trim().to_owned();
        let command = match prompt.ask.clone() {
            Ask::Block(jid, _) => Command::Block { jid, blocked: true },
            Ask::ClearChat(chat, _) => Command::ChatAction {
                chat,
                action: ChatAction::Clear,
            },
            Ask::DeleteChat(chat, _) => {
                // Offline nothing is deleted, so stay and say why.
                if self.selected.as_ref() == Some(&chat) && self.link == Link::Online {
                    self.close_chat(tx);
                }
                Command::ChatAction {
                    chat,
                    action: ChatAction::Delete,
                }
            }
            Ask::MarkAllRead(chats) => {
                for chat in chats {
                    let _ = self.commands.send(Command::MarkRead { chat });
                }
                self.close_prompt(tx);
                return;
            }
            Ask::CallGroup(chat, _, video) => {
                self.close_prompt(tx);
                self.start_call(chat, video);
                return;
            }
            Ask::JoinCall(link) | Ask::CallLink(link) => {
                self.close_prompt(tx);
                self.join_call(link);
                return;
            }
            Ask::Join if crate::calls::read_link(&text).is_some() => {
                self.close_prompt(tx);
                self.ask(Ask::JoinCall(text), "", tx);
                return;
            }
            // Only once it's clear who it reaches, and with the file it was
            // meant to carry.
            Ask::Status => {
                if !matches!(prompt.audience, Some(Ok(_))) {
                    return;
                }
                let file = match std::mem::replace(&mut prompt.file, Attached::None) {
                    Attached::Ready { file, .. } => Some(file),
                    Attached::None if !text.is_empty() => None,
                    waiting => {
                        prompt.file = waiting;
                        return;
                    }
                };
                Command::PostStatus { text, file }
            }
            // Every field but the description needs something in it.
            _ if text.is_empty() && !matches!(prompt.ask, Ask::Describe(_)) => return,
            Ask::NewGroup => Command::CreateGroup { name: text },
            Ask::Join => Command::JoinGroup { link: text },
            Ask::Rename(chat) => Command::Group {
                chat,
                act: GroupAct::Rename(text),
            },
            Ask::Describe(chat) => Command::Group {
                chat,
                act: GroupAct::Describe(text),
            },
            Ask::FollowChannel => Command::FollowChannel { link: text },
        };
        let _ = self.commands.send(command);
        self.close_prompt(tx);
    }

    /// The prompt, over everything else, while it's open.
    pub(super) fn prompt_view(&self) -> Option<El> {
        let prompt = self.prompt.as_ref()?;
        let (width, height) = self.window.get();
        let question = prompt.ask.question();
        let fill = if prompt.ask.destructive() {
            theme::danger()
        } else {
            theme::accent()
        };
        let card = col()
            .key("prompt-card")
            .w(420.)
            .max_w_full()
            .padding(24.)
            .radius(16.)
            .shadow(10., 24., color(0).alpha(0.3))
            .fill(color(theme::panel()))
            .border(1., color(theme::border()))
            .gap(16.)
            .hit()
            .on_press(|_: &mut Wasabi| {})
            .transition(Transition::offset(0., 8.))
            .child(
                text(prompt.ask.title())
                    .font(style(18., 600.))
                    .color(color(theme::text())),
            )
            .when_some(question.clone(), |d, q| {
                d.child(text(q).font(BODY).color(color(theme::muted())).wrap())
            })
            .when(
                matches!(
                    prompt.ask,
                    Ask::JoinCall(_) | Ask::CallLink(_) | Ask::CallGroup(..)
                ),
                |d| d.child(self.sound_check()),
            )
            .when(question.is_none(), |d| {
                d.child(field_box(
                    prompt
                        .input
                        .view(|s| s.prompt.as_mut().map(|p| &mut p.input)),
                ))
            })
            .when(matches!(prompt.ask, Ask::Status), |d| {
                let (who, tint) = match &prompt.audience {
                    None => ("Checking who this reaches…".to_owned(), theme::muted()),
                    Some(Ok(who)) => (who.clone(), theme::muted()),
                    Some(Err(why)) => (why.clone(), theme::danger()),
                };
                d.child(self.status_file(&prompt.file))
                    .child(text(who).font(SMALL).color(color(tint)).wrap())
            })
            .child(
                row()
                    .justify_end()
                    .gap(8.)
                    .child(
                        pill_button("prompt-cancel", prompt.ask.dismissal(), None)
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_prompt(tx)),
                    )
                    .child(
                        pill_button("prompt-ok", prompt.ask.action(), Some(fill))
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.answer(tx)),
                    ),
            );
        Some(
            el().key("prompt-overlay")
                .size(width, height)
                .fill(color(0).alpha(0.6))
                .center()
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_prompt(tx))
                .transition(Transition::opacity())
                .child(card),
        )
    }
}
