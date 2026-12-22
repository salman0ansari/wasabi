//! One line of text asked for over the chat: a group's name or
//! description, an invite link to join, or a Status post. Or a yes before
//! something that can't be undone.
use super::*;
use crate::wa::{ChatAction, GroupAct};
use rune::Transition;

#[derive(Clone)]
pub(super) enum Ask {
    NewGroup,
    Join,
    Rename(String),
    Describe(String),
    Status,
    FollowChannel,
    /// Confirmations: the chat and its name, or the chats to mark read.
    ClearChat(String, SharedString),
    DeleteChat(String, SharedString),
    MarkAllRead(Vec<String>),
}

pub(super) struct Prompt {
    ask: Ask,
    pub(super) input: TextField,
    /// Who a Status post would reach, once known, or why it can't be posted.
    audience: Option<Result<String, String>>,
}

impl Ask {
    fn title(&self) -> &'static str {
        match self {
            Ask::NewGroup => "New group",
            Ask::Join => "Join a group",
            Ask::Rename(_) => "Rename group",
            Ask::Describe(_) => "Group description",
            Ask::Status => "New status",
            Ask::FollowChannel => "Follow a channel",
            Ask::ClearChat(..) => "Clear this chat?",
            Ask::DeleteChat(..) => "Delete this chat?",
            Ask::MarkAllRead(_) => "Mark all as read?",
        }
    }

    /// What a confirmation says, or None when a line of text is asked for.
    fn question(&self) -> Option<String> {
        Some(match self {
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
            _ => return None,
        })
    }

    fn destructive(&self) -> bool {
        matches!(self, Ask::ClearChat(..) | Ask::DeleteChat(..))
    }

    fn placeholder(&self) -> &'static str {
        match self {
            Ask::NewGroup | Ask::Rename(_) => "Group name",
            Ask::Join => "Invite link, like https://chat.whatsapp.com/…",
            Ask::Describe(_) => "Description (empty removes it)",
            Ask::Status => "Type a status",
            Ask::FollowChannel => "Channel link, like https://whatsapp.com/channel/…",
            Ask::ClearChat(..) | Ask::DeleteChat(..) | Ask::MarkAllRead(_) => "",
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
        });
    }

    pub(super) fn close_prompt(&mut self, tx: &mut Tx) {
        self.prompt = None;
        self.focus_main(tx);
    }

    pub(super) fn answer(&mut self, tx: &mut Tx) {
        let Some(prompt) = &self.prompt else {
            return;
        };
        let text = prompt.input.text().trim().to_owned();
        let command = match prompt.ask.clone() {
            Ask::ClearChat(chat, _) => Command::ChatAction {
                chat,
                action: ChatAction::Clear,
            },
            Ask::DeleteChat(chat, _) => {
                if self.selected.as_ref() == Some(&chat) {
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
            // Only once it's clear who it reaches.
            Ask::Status if !matches!(prompt.audience, Some(Ok(_))) => return,
            Ask::Status => Command::PostStatus { text },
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
        let button = |id: &'static str, label: &'static str, primary: bool| {
            el().key(id)
                .role("button")
                .label(label)
                .focusable(true)
                .px(16.)
                .py(6.)
                .radius(8.)
                .cursor(Cursor::Pointer)
                .press_scale(0.96)
                .when(primary, |d| d.fill(color(fill)))
                .when(!primary, |d| d.hover_fill(color(theme::raised())))
                .child(text(label).font(BODY).color(color(if primary {
                    theme::bg()
                } else {
                    theme::text()
                })))
        };
        let card = col()
            .key("prompt-card")
            .w(420.)
            .padding(16.)
            .radius(16.)
            .shadow(10., 24., color(0).alpha(0.3))
            .fill(color(theme::panel()))
            .border(1., color(theme::border()))
            .gap(12.)
            .hit()
            .on_press(|_: &mut Wasabi| {})
            .transition(Transition::offset(0., 8.))
            .child(
                text(prompt.ask.title())
                    .font(style(14., 600.))
                    .color(color(theme::text())),
            )
            .when_some(question.clone(), |d, q| {
                d.child(text(q).font(BODY).color(color(theme::muted())).wrap())
            })
            .when(question.is_none(), |d| {
                d.child(
                    col()
                        .px(12.)
                        .py(8.)
                        .radius(8.)
                        .fill(color(theme::raised()))
                        .child(
                            prompt
                                .input
                                .view(|s| s.prompt.as_mut().map(|p| &mut p.input)),
                        ),
                )
            })
            .when(matches!(prompt.ask, Ask::Status), |d| {
                let (who, tint) = match &prompt.audience {
                    None => ("Checking who this reaches…".to_owned(), theme::muted()),
                    Some(Ok(who)) => (who.clone(), theme::muted()),
                    Some(Err(why)) => (why.clone(), theme::danger()),
                };
                d.child(text(who).font(SMALL).color(color(tint)).wrap())
            })
            .child(
                row()
                    .justify_end()
                    .gap(8.)
                    .child(
                        button("prompt-cancel", "Cancel", false)
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_prompt(tx)),
                    )
                    .child(
                        button("prompt-ok", prompt.ask.action(), true)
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
