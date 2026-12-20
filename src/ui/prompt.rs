//! One line of text asked for over the chat: a group's name or
//! description, an invite link to join, or a Status post. Or a yes before
//! something that can't be undone.
use super::*;
use crate::wa::{ChatAction, GroupAct};
use gpui::AnimationExt;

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
    input: Entity<TextInput>,
    /// Who a Status post would reach, once known, or why it can't be posted.
    audience: Option<Result<String, String>>,
    _sub: Subscription,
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
    pub(super) fn ask(&mut self, ask: Ask, text: &str, cx: &mut Context<Self>) {
        let input = cx.new(|cx| {
            let mut input =
                TextInput::new(ask.placeholder(), input_colors(), cx).keep_text_on_submit();
            input.replace(text, cx);
            input
        });
        let sub = cx.subscribe(&input, |this: &mut Self, _, Submitted(_), cx| {
            this.answer(cx);
        });
        if matches!(ask, Ask::Status) {
            let (reply, audience) = tokio::sync::oneshot::channel();
            let _ = self.commands.send(Command::StatusAudience { reply });
            cx.spawn(async move |this, cx| {
                let audience = audience
                    .await
                    .unwrap_or_else(|_| Err("wasabi isn't connected".into()));
                this.update(cx, |this, cx| {
                    if let Some(p) = this
                        .prompt
                        .as_mut()
                        .filter(|p| matches!(p.ask, Ask::Status))
                    {
                        p.audience = Some(audience);
                        cx.notify();
                    }
                })
                .ok();
            })
            .detach();
        }
        self.prompt = Some(Prompt {
            ask,
            input,
            audience: None,
            _sub: sub,
        });
        self.focus_prompt = true;
        self.focus_composer = false;
        cx.notify();
    }

    pub(super) fn close_prompt(&mut self, cx: &mut Context<Self>) {
        self.prompt = None;
        self.focus_composer = true;
        cx.notify();
    }

    pub(super) fn focus_prompt_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.focus_prompt)
            && let Some(prompt) = &self.prompt
        {
            prompt.input.focus_handle(cx).focus(window, cx);
        }
    }

    fn answer(&mut self, cx: &mut Context<Self>) {
        let Some(prompt) = &self.prompt else {
            return;
        };
        let text = prompt.input.read(cx).text().trim().to_owned();
        let command = match prompt.ask.clone() {
            Ask::ClearChat(chat, _) => Command::ChatAction {
                chat,
                action: ChatAction::Clear,
            },
            Ask::DeleteChat(chat, _) => {
                if self.selected.as_ref() == Some(&chat) {
                    self.close_chat(cx);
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
                self.close_prompt(cx);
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
        self.close_prompt(cx);
    }

    /// The prompt, over everything else, while it's open.
    pub(super) fn prompt_view(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let prompt = self.prompt.as_ref()?;
        let question = prompt.ask.question();
        let fill = if prompt.ask.destructive() {
            theme::danger()
        } else {
            theme::accent()
        };
        let button = |id: &'static str, label: &'static str, primary: bool| {
            div()
                .id(id)
                .px_4()
                .py_1p5()
                .rounded_lg()
                .cursor_pointer()
                .when(primary, |d| d.bg(rgb(fill)).text_color(rgb(theme::bg())))
                .when(!primary, |d| d.hover(|s| s.bg(rgb(theme::raised()))))
                .child(label)
        };
        Some(
            div()
                .id("prompt-overlay")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgba(0x00000099))
                .flex()
                .items_center()
                .justify_center()
                .on_click(cx.listener(|this, _, _, cx| this.close_prompt(cx)))
                .child(
                    div()
                        .id("prompt")
                        .w(px(420.))
                        .p_4()
                        .rounded(px(16.))
                        .shadow_lg()
                        .bg(rgb(theme::panel()))
                        .border_1()
                        .border_color(rgb(theme::border()))
                        .flex()
                        .flex_col()
                        .gap_3()
                        .on_click(|_, _, cx| cx.stop_propagation())
                        .child(
                            div()
                                .font_weight(gpui::FontWeight::SEMIBOLD)
                                .child(prompt.ask.title()),
                        )
                        .when_some(question.clone(), |d, q| {
                            d.child(div().text_sm().text_color(rgb(theme::muted())).child(q))
                        })
                        .when(question.is_none(), |d| {
                            d.child(
                                div()
                                    .px_3()
                                    .py_2()
                                    .rounded_lg()
                                    .bg(rgb(theme::raised()))
                                    .child(prompt.input.clone()),
                            )
                        })
                        .when(matches!(prompt.ask, Ask::Status), |d| {
                            let (text, color) = match &prompt.audience {
                                None => ("Checking who this reaches…".to_owned(), theme::muted()),
                                Some(Ok(who)) => (who.clone(), theme::muted()),
                                Some(Err(why)) => (why.clone(), theme::danger()),
                            };
                            d.child(div().text_xs().text_color(rgb(color)).child(text))
                        })
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    button("prompt-cancel", "Cancel", false).on_click(
                                        cx.listener(|this, _, _, cx| this.close_prompt(cx)),
                                    ),
                                )
                                .child(
                                    button("prompt-ok", prompt.ask.action(), true)
                                        .on_click(cx.listener(|this, _, _, cx| this.answer(cx))),
                                ),
                        )
                        .with_animation("prompt-enter", motion::BUTTON.animation(), motion::rise),
                )
                .with_animation("prompt-fade", motion::BUTTON.animation(), |d, t| {
                    d.opacity(t)
                })
                .into_any_element(),
        )
    }
}
