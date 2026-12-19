//! One line of text asked for over the chat: a group's name or
//! description, or an invite link to join.
use super::*;
use crate::wa::GroupAct;
use gpui::AnimationExt;

#[derive(Clone)]
pub(super) enum Ask {
    NewGroup,
    Join,
    Rename(String),
    Describe(String),
}

pub(super) struct Prompt {
    ask: Ask,
    input: Entity<TextInput>,
    _sub: Subscription,
}

impl Ask {
    fn title(&self) -> &'static str {
        match self {
            Ask::NewGroup => "New group",
            Ask::Join => "Join a group",
            Ask::Rename(_) => "Rename group",
            Ask::Describe(_) => "Group description",
        }
    }

    fn placeholder(&self) -> &'static str {
        match self {
            Ask::NewGroup | Ask::Rename(_) => "Group name",
            Ask::Join => "Invite link, like https://chat.whatsapp.com/…",
            Ask::Describe(_) => "Description (empty removes it)",
        }
    }

    fn action(&self) -> &'static str {
        match self {
            Ask::NewGroup => "Create",
            Ask::Join => "Join",
            Ask::Rename(_) | Ask::Describe(_) => "Save",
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
        self.prompt = Some(Prompt {
            ask,
            input,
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
        };
        let _ = self.commands.send(command);
        self.close_prompt(cx);
    }

    /// The prompt, over everything else, while it's open.
    pub(super) fn prompt_view(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let prompt = self.prompt.as_ref()?;
        let button = |id: &'static str, label: &'static str, primary: bool| {
            div()
                .id(id)
                .px_4()
                .py_1p5()
                .rounded_lg()
                .cursor_pointer()
                .when(primary, |d| {
                    d.bg(rgb(theme::accent())).text_color(rgb(theme::bg()))
                })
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
                        .child(
                            div()
                                .px_3()
                                .py_2()
                                .rounded_lg()
                                .bg(rgb(theme::raised()))
                                .child(prompt.input.clone()),
                        )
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
