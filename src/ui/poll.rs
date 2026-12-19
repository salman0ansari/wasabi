//! Asking a question as a poll: a form over the chat, from the palette.
use super::*;
use gpui::AnimationExt;

/// WhatsApp's limits on a poll's options.
const MIN_OPTIONS: usize = 2;
const MAX_OPTIONS: usize = 12;

pub(super) struct PollForm {
    chat: String,
    question: Entity<TextInput>,
    options: Entity<TextInput>,
    multiple: bool,
    problem: Option<&'static str>,
    _subs: [Subscription; 2],
}

impl Wasabi {
    /// Open the form for the open chat.
    pub(super) fn start_poll(&mut self, cx: &mut Context<Self>) {
        let Some(chat) = self.selected.clone() else {
            return;
        };
        let question =
            cx.new(|cx| TextInput::new("Question", input_colors(), cx).keep_text_on_submit());
        let options = cx.new(|cx| {
            TextInput::new("Options, one per line", input_colors(), cx)
                .multiline()
                .keep_text_on_submit()
        });
        let subs = [
            // Enter in the question moves on to the options.
            cx.subscribe(&question, |this: &mut Self, _, Submitted(_), cx| {
                this.focus_poll = Some(1);
                cx.notify();
            }),
            // Enter in the options starts the next one.
            cx.subscribe(&options, |_: &mut Self, input, Submitted(text), cx| {
                let text = format!("{}\n", text.trim_end());
                input.update(cx, |input, cx| input.replace(&text, cx));
            }),
        ];
        self.poll_form = Some(PollForm {
            chat,
            question,
            options,
            multiple: false,
            problem: None,
            _subs: subs,
        });
        self.focus_poll = Some(0);
        cx.notify();
    }

    pub(super) fn close_poll(&mut self, cx: &mut Context<Self>) {
        self.poll_form = None;
        self.focus_composer = true;
        cx.notify();
    }

    /// Focus the form's field asked for, now that a window is at hand.
    pub(super) fn focus_poll_field(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(field), Some(form)) = (self.focus_poll.take(), self.poll_form.as_ref()) else {
            return;
        };
        let input = if field == 0 {
            &form.question
        } else {
            &form.options
        };
        input.focus_handle(cx).focus(window, cx);
    }

    fn send_poll(&mut self, cx: &mut Context<Self>) {
        let Some(form) = self.poll_form.as_mut() else {
            return;
        };
        let question = form.question.read(cx).text().trim().to_owned();
        let options = form.options.read(cx).text();
        match parse_options(&options) {
            _ if question.is_empty() => form.problem = Some("Write a question."),
            Err(problem) => form.problem = Some(problem),
            Ok(options) => {
                let _ = self.commands.send(Command::CreatePoll {
                    chat: form.chat.clone(),
                    question,
                    options,
                    multiple: form.multiple,
                });
                self.close_poll(cx);
                return;
            }
        }
        cx.notify();
    }

    /// The form, over everything else, while it's open.
    pub(super) fn poll_form_view(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let form = self.poll_form.as_ref()?;
        let field = |input: &Entity<TextInput>| {
            div()
                .px_3()
                .py_2()
                .rounded_lg()
                .bg(rgb(theme::raised()))
                .child(input.clone())
        };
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
                .id("poll-overlay")
                .occlude()
                .absolute()
                .inset_0()
                .bg(rgba(0x00000099))
                .flex()
                .items_center()
                .justify_center()
                .on_click(cx.listener(|this, _, _, cx| this.close_poll(cx)))
                .child(
                    div()
                        .id("poll-form")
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
                                .child("New poll"),
                        )
                        .child(field(&form.question))
                        .child(field(&form.options))
                        .child(
                            div()
                                .id("poll-multiple")
                                .flex()
                                .items_center()
                                .gap_2()
                                .cursor_pointer()
                                .text_sm()
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(form) = this.poll_form.as_mut() {
                                        form.multiple = !form.multiple;
                                    }
                                    cx.notify();
                                }))
                                .child(
                                    div()
                                        .text_color(rgb(theme::accent()))
                                        .child(if form.multiple { "☑" } else { "☐" }),
                                )
                                .child("Allow more than one answer"),
                        )
                        .children(
                            form.problem
                                .map(|p| div().text_sm().text_color(rgb(theme::danger())).child(p)),
                        )
                        .child(
                            div()
                                .flex()
                                .justify_end()
                                .gap_2()
                                .child(
                                    button("poll-cancel", "Cancel", false).on_click(
                                        cx.listener(|this, _, _, cx| this.close_poll(cx)),
                                    ),
                                )
                                .child(
                                    button("poll-send", "Send poll", true)
                                        .on_click(cx.listener(|this, _, _, cx| this.send_poll(cx))),
                                ),
                        )
                        .with_animation("poll-enter", motion::BUTTON.animation(), motion::rise),
                )
                .with_animation("poll-fade", motion::BUTTON.animation(), |d, t| d.opacity(t))
                .into_any_element(),
        )
    }
}

/// The options typed, one per line: blank lines dropped, repeats refused.
fn parse_options(text: &str) -> Result<Vec<String>, &'static str> {
    let options: Vec<String> = text
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    let mut seen = std::collections::HashSet::new();
    if !options.iter().all(|o| seen.insert(o.to_lowercase())) {
        return Err("Each option must be different.");
    }
    match options.len() {
        n if n < MIN_OPTIONS => Err("Add at least two options."),
        n if n > MAX_OPTIONS => Err("A poll can have at most 12 options."),
        _ => Ok(options),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn options_are_lines() {
        assert_eq!(
            parse_options(" Pizza \n\nSushi\n").unwrap(),
            ["Pizza", "Sushi"]
        );
        assert!(parse_options("Pizza").is_err());
        assert!(parse_options("Pizza\npizza").is_err());
        assert!(parse_options(&"x\n".repeat(13)).is_err());
        let many: String = (0..13).map(|i| format!("{i}\n")).collect();
        assert!(parse_options(&many).is_err());
    }
}
