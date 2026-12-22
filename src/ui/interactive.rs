//! Business messages as WhatsApp shows them: a title, a footer, buttons under
//! the text, and a list that opens a dialog. Nothing is sent without a click.
use std::time::{Duration, Instant};

use rune::{Span, Transition};

use super::*;
use crate::model::{Button, ButtonAction, Interactive, List, ReplyPick};

/// A second press this soon is the same click twice, not a second answer.
const REPEAT: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct State {
    dialog: Option<Dialog>,
    /// The button that just copied something: message row and place.
    copied: Option<(i64, usize)>,
    answered: Option<(i64, Instant)>,
}

impl State {
    /// Whether a list is open to choose from.
    pub(super) fn choosing(&self) -> bool {
        self.dialog.is_some()
    }

    /// A list belongs to its chat: leaving the chat closes it.
    pub(super) fn keep_for(&mut self, selected: Option<&str>) {
        if self
            .dialog
            .as_ref()
            .is_some_and(|d| selected != Some(d.chat.as_str()))
        {
            self.dialog = None;
        }
    }
}

/// An open list.
struct Dialog {
    row: i64,
    chat: String,
    list: List,
    /// Section and row.
    chosen: Option<(usize, usize)>,
}

/// The message's parts, unless a plugin replaced what it says.
fn parts(m: &Message) -> Option<&Interactive> {
    let replaced = m.plugin.as_ref().is_some_and(|p| p.replaced.is_some());
    m.details.interactive.as_ref().filter(|_| !replaced)
}

/// The bold title above the text.
pub(super) fn header(m: &Message) -> Option<El> {
    let title = parts(m)?.header.clone()?;
    let bold = Span::new(0, title.len()).weight(700.);
    Some(
        text(title)
            .font(BODY)
            .color(color(theme::text()))
            .wrap()
            .spans(vec![bold]),
    )
}

/// The small print under the text.
pub(super) fn footer(m: &Message) -> Option<El> {
    let note = parts(m)?.footer.clone()?;
    Some(
        text(note)
            .font(style(12.5, 400.))
            .color(color(theme::muted()))
            .wrap(),
    )
}

/// Only web addresses are opened.
fn web_address(url: &str) -> bool {
    url::Url::parse(url).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

/// One row under the bubble: a divider, then an icon and a label.
pub(super) fn line(key: String, label: &str, name: Option<Icon>, enabled: bool) -> El {
    let tint = if enabled {
        theme::accent()
    } else {
        theme::muted()
    };
    col()
        .key(key)
        .border_sides([1., 0., 0., 0.], color(theme::text()).alpha(0.1))
        .role("button")
        .label(label.to_owned())
        .disabled(!enabled)
        .focusable(enabled)
        .when(enabled, |d| {
            d.cursor(Cursor::Pointer)
                .hover_fill(color(theme::text()).alpha(0.05))
                .press_fill(color(theme::text()).alpha(0.1))
        })
        .child(
            row()
                .h(39.)
                .px(8.)
                .center()
                .gap(6.)
                .children(name.map(|n| icon(n, 16.).color(color(tint))))
                .child(
                    text(label.to_owned())
                        .font(style(14., 500.))
                        .color(color(tint)),
                ),
        )
}

impl Wasabi {
    /// The buttons and list button, edge to edge at the bubble's foot.
    pub(super) fn interactive_buttons(&self, m: &Message) -> Option<El> {
        let parts = parts(m)?;
        if parts.buttons.is_empty() && parts.list.is_none() {
            return None;
        }
        // Channels can't be answered, and our own message isn't ours to answer.
        let answerable = !m.from_me && !updates::is_channel(&m.chat_jid);
        let list = parts.list.as_ref().map(|list| {
            let (at, chat, list) = (m.row, m.chat_jid.clone(), list.clone());
            line(
                format!("list-{at}"),
                &list.label,
                Some(Icon::List),
                answerable,
            )
            .when(answerable, |d| {
                d.on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                    tx.blur();
                    s.interactive.dialog = Some(Dialog {
                        row: at,
                        chat: chat.clone(),
                        list: list.clone(),
                        chosen: None,
                    });
                })
            })
        });
        Some(
            col()
                .min_w(240.)
                .ml(-9.)
                .mr(-8.)
                .mb(-7.)
                .mt(4.)
                .children(list)
                .children(
                    parts
                        .buttons
                        .iter()
                        .enumerate()
                        .map(|(ix, b)| self.button_line(m.row, ix, b, answerable)),
                ),
        )
    }

    fn button_line(&self, at: i64, ix: usize, button: &Button, answerable: bool) -> El {
        let (name, enabled) = match &button.action {
            ButtonAction::Reply { .. } => (Some(Icon::Reply), answerable),
            ButtonAction::Url(url) => (Some(Icon::Link), web_address(url)),
            ButtonAction::Call(_) => (Some(Icon::Phone), true),
            ButtonAction::Copy(_) => (Some(Icon::Copy), true),
            ButtonAction::Other => (None, false),
        };
        let copied = self.interactive.copied == Some((at, ix));
        let label = if copied { "Copied" } else { &button.label };
        let name = if copied { Some(Icon::Check) } else { name };
        let action = button.action.clone();
        line(format!("button-{at}-{ix}"), label, name, enabled).when(enabled, |d| {
            d.on_press(move |s: &mut Wasabi, tx: &mut Tx| match &action {
                ButtonAction::Reply { .. } => s.respond(at, ReplyPick::Button(ix)),
                ButtonAction::Url(url) => {
                    if let Err(e) = tx.open_url(url) {
                        log::warn!("could not open a link: {e}");
                    }
                }
                // Calls aren't supported: hand over the number instead.
                ButtonAction::Call(value) | ButtonAction::Copy(value) => {
                    tx.copy(value.clone());
                    s.show_copied(at, ix);
                }
                ButtonAction::Other => {}
            })
        })
    }

    fn show_copied(&mut self, at: i64, ix: usize) {
        self.interactive.copied = Some((at, ix));
        self.after(Duration::from_millis(1500), move |s, _| {
            if s.interactive.copied == Some((at, ix)) {
                s.interactive.copied = None;
            }
        })
        .detach();
    }

    fn respond(&mut self, row: i64, pick: ReplyPick) {
        let again = self
            .interactive
            .answered
            .is_some_and(|(last, when)| last == row && when.elapsed() < REPEAT);
        if !again {
            self.interactive.answered = Some((row, Instant::now()));
            let _ = self.commands.send(Command::Respond { row, pick });
        }
    }

    pub(super) fn close_list(&mut self, tx: &mut Tx) {
        self.interactive.dialog = None;
        self.focus_main(tx);
    }

    fn send_choice(&mut self, tx: &mut Tx) {
        let Some(dialog) = &self.interactive.dialog else {
            return;
        };
        if let Some((section, row)) = dialog.chosen {
            self.respond(dialog.row, ReplyPick::Row { section, row });
            self.close_list(tx);
        }
    }

    /// The list, over everything else, while its chat is open.
    pub(super) fn list_dialog_view(&self) -> Option<El> {
        let dialog = self.interactive.dialog.as_ref()?;
        let (width, height) = self.window.get();
        let ready = dialog.chosen.is_some();
        let sections = dialog.list.sections.iter().enumerate().map(|(s, section)| {
            col()
                .when(!section.title.is_empty(), |d| {
                    d.child(
                        col().px(16.).pt(12.).pb(4.).child(
                            text(section.title.clone())
                                .font(style(14., 600.))
                                .color(color(theme::accent()))
                                .wrap(),
                        ),
                    )
                })
                .children(section.rows.iter().enumerate().map(|(r, entry)| {
                    let on = dialog.chosen == Some((s, r));
                    row()
                        .key(format!("list-row-{s}-{r}"))
                        .px(16.)
                        .py(8.)
                        .gap(12.)
                        .center_y()
                        .role("radio")
                        .label(entry.title.clone())
                        .checked(on)
                        .focusable(true)
                        .cursor(Cursor::Pointer)
                        .hover_fill(color(theme::raised()))
                        .on_press(move |w: &mut Wasabi| {
                            if let Some(d) = w.interactive.dialog.as_mut() {
                                d.chosen = Some((s, r));
                            }
                        })
                        .child(
                            col()
                                .grow(1.)
                                .min_w(0.)
                                .gap(2.)
                                .child(
                                    text(entry.title.clone())
                                        .font(BODY)
                                        .color(color(theme::text()))
                                        .wrap(),
                                )
                                .when(!entry.description.is_empty(), |d| {
                                    d.child(
                                        text(entry.description.clone())
                                            .font(SMALL)
                                            .color(color(theme::muted()))
                                            .wrap(),
                                    )
                                }),
                        )
                        .child(
                            el().size(20., 20.)
                                .radius(10.)
                                .center()
                                .border(
                                    2.,
                                    color(if on { theme::accent() } else { theme::muted() }),
                                )
                                .when(on, |d| {
                                    d.child(
                                        el().size(10., 10.).radius(5.).fill(color(theme::accent())),
                                    )
                                }),
                        )
                }))
        });
        let card = col()
            .key("list-card")
            .w((width - 32.).min(420.))
            .radius(16.)
            .shadow(10., 24., color(0).alpha(0.3))
            .fill(color(theme::panel()))
            .border(1., color(theme::border()))
            .role("dialog")
            .label(dialog.list.label.clone())
            .hit()
            .on_press(|_: &mut Wasabi| {})
            .transition(Transition::offset(0., 8.))
            .child(
                row()
                    .px(16.)
                    .pt(12.)
                    .pb(8.)
                    .gap(12.)
                    .center_y()
                    .child(
                        el().key("list-close")
                            .size(32., 32.)
                            .radius(16.)
                            .center()
                            .role("button")
                            .label("Close")
                            .focusable(true)
                            .cursor(Cursor::Pointer)
                            .hover_fill(color(theme::raised()))
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_list(tx))
                            .child(icon(Icon::X, 20.)),
                    )
                    .child(
                        text(dialog.list.label.clone())
                            .font(style(16., 500.))
                            .color(color(theme::text())),
                    ),
            )
            .child(
                col()
                    .key("list-rows")
                    .max_h((height - 200.).max(120.))
                    .scroll(ScrollSpec::default())
                    .children(sections),
            )
            .child(
                row().padding(12.).justify_end().child(
                    el().key("list-send")
                        .px(20.)
                        .py(8.)
                        .radius(18.)
                        .role("button")
                        .label("Send")
                        .disabled(!ready)
                        .focusable(ready)
                        .fill(color(theme::accent()).alpha(if ready { 1. } else { 0.4 }))
                        .when(ready, |d| {
                            d.cursor(Cursor::Pointer)
                                .press_scale(0.96)
                                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.send_choice(tx))
                        })
                        .child(text("Send").font(BODY).color(color(theme::bg()))),
                ),
            );
        Some(
            el().key("list-overlay")
                .size(width, height)
                .fill(color(0).alpha(0.6))
                .center()
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_list(tx))
                .on_escape(|s: &mut Wasabi, tx: &mut Tx| s.close_list(tx))
                .transition(Transition::opacity())
                .child(card),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_addresses_open() {
        assert!(web_address("https://shop.example/a"));
        assert!(web_address("HTTP://shop.example"));
        assert!(!web_address("file:///etc/passwd"));
        assert!(!web_address("javascript:alert(1)"));
        assert!(!web_address("shop.example"));
    }
}
