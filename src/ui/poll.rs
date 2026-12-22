//! Asking a question as a poll: a form over the chat, from the palette.
use super::*;
use rune::Transition;

/// WhatsApp's limits on a poll's options.
const MIN_OPTIONS: usize = 2;
const MAX_OPTIONS: usize = 12;

pub(super) struct PollForm {
    chat: String,
    question: TextField,
    options: TextField,
    multiple: bool,
    problem: Option<&'static str>,
}

impl PollForm {
    pub(super) fn fields(&mut self) -> Vec<&mut TextField> {
        vec![&mut self.question, &mut self.options]
    }
}

impl Wasabi {
    /// Open the form for the open chat.
    pub(super) fn start_poll(&mut self, tx: &mut Tx) {
        let Some(chat) = self.selected.clone() else {
            return;
        };
        let question = TextField::new("poll-question", "Question");
        let options = TextField::new("poll-options", "Options, one per line").multiline();
        tx.focus_when_shown(question.key, false);
        self.poll_form = Some(PollForm {
            chat,
            question,
            options,
            multiple: false,
            problem: None,
        });
    }

    /// Enter in one of the form's fields.
    pub(super) fn poll_submitted(&mut self, key: &'static str, tx: &mut Tx) {
        let Some(form) = self.poll_form.as_mut() else {
            return;
        };
        match key {
            // Enter in the question moves on to the options.
            "poll-question" => tx.focus_when_shown(form.options.key, false),
            // Enter in the options starts the next one.
            "poll-options" => {
                let text = format!("{}\n", form.options.text().trim_end());
                form.options.set(&text);
            }
            _ => {}
        }
    }

    pub(super) fn close_poll(&mut self, tx: &mut Tx) {
        self.poll_form = None;
        self.focus_main(tx);
    }

    fn send_poll(&mut self, tx: &mut Tx) {
        let Some(form) = self.poll_form.as_mut() else {
            return;
        };
        let question = form.question.text().trim().to_owned();
        match parse_options(form.options.text()) {
            _ if question.is_empty() => form.problem = Some("Write a question."),
            Err(problem) => form.problem = Some(problem),
            Ok(options) => {
                let _ = self.commands.send(Command::CreatePoll {
                    chat: form.chat.clone(),
                    question,
                    options,
                    multiple: form.multiple,
                });
                self.close_poll(tx);
            }
        }
    }

    /// The form, over everything else, while it's open.
    pub(super) fn poll_form_view(&self) -> Option<El> {
        let form = self.poll_form.as_ref()?;
        let (width, height) = self.window.get();
        let field = |input: El| {
            col()
                .px(12.)
                .py(8.)
                .radius(8.)
                .fill(color(theme::raised()))
                .child(input)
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
                .when(primary, |d| d.fill(color(theme::accent())))
                .when(!primary, |d| d.hover_fill(color(theme::raised())))
                .child(text(label).font(BODY).color(color(if primary {
                    theme::bg()
                } else {
                    theme::text()
                })))
        };
        let card = col()
            .key("poll-form")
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
                text("New poll")
                    .font(style(14., 600.))
                    .color(color(theme::text())),
            )
            .child(field(
                form.question
                    .view(|s| s.poll_form.as_mut().map(|f| &mut f.question)),
            ))
            .child(field(
                form.options
                    .view(|s| s.poll_form.as_mut().map(|f| &mut f.options)),
            ))
            .child(
                row()
                    .key("poll-multiple")
                    .role("checkbox")
                    .label("Allow more than one answer")
                    .checked(form.multiple)
                    .focusable(true)
                    .center_y()
                    .gap(8.)
                    .cursor(Cursor::Pointer)
                    .on_press(|s: &mut Wasabi| {
                        if let Some(form) = s.poll_form.as_mut() {
                            form.multiple = !form.multiple;
                        }
                    })
                    .child(
                        text(if form.multiple { "☑" } else { "☐" })
                            .font(BODY)
                            .color(color(theme::accent())),
                    )
                    .child(
                        text("Allow more than one answer")
                            .font(BODY)
                            .color(color(theme::text())),
                    ),
            )
            .when_some(form.problem, |d, p| {
                d.child(text(p).font(BODY).color(color(theme::danger())).wrap())
            })
            .child(
                row()
                    .justify_end()
                    .gap(8.)
                    .child(
                        button("poll-cancel", "Cancel", false)
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_poll(tx)),
                    )
                    .child(
                        button("poll-send", "Send poll", true)
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.send_poll(tx)),
                    ),
            );
        Some(
            el().key("poll-overlay")
                .size(width, height)
                .fill(color(0).alpha(0.6))
                .center()
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_poll(tx))
                .transition(Transition::opacity())
                .child(card),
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
