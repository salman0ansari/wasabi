//! Floating menus live above the lists so they don't change row heights.
use super::*;
use crate::media::Pick;
use gpui::{MouseButton, Pixels, Point};

pub(super) enum Target {
    Header,
    Chat(String),
    Attach,
}

pub(super) struct Popup {
    target: Target,
    anchor: Point<Pixels>,
    muted_choices: bool,
    closing: bool,
    progress: motion::Transition,
}

#[derive(Clone, Copy)]
enum Action {
    Info,
    Search,
    Close,
    Chat(ChatAction),
    MuteChoices,
    Pick(Pick),
    Poll,
}

impl Popup {
    pub fn active(&self) -> bool {
        !self.closing
    }

    pub fn advance(&mut self, window: &Window, cx: &gpui::App) -> bool {
        self.progress.menu(!self.closing, window, cx);
        self.active() || self.progress.value > 0.
    }

    fn options(&self, app: &Wasabi) -> Vec<(Icon, &'static str, Action)> {
        use Action::*;
        let chat = match &self.target {
            Target::Attach => {
                return vec![
                    (
                        Icon::Image,
                        "Photos and videos",
                        Pick(crate::media::Pick::Media),
                    ),
                    (Icon::FileText, "Document", Pick(crate::media::Pick::File)),
                    (Icon::Sticker, "Sticker", Pick(crate::media::Pick::Sticker)),
                    (Icon::ChartColumn, "Poll", Poll),
                ];
            }
            Target::Header => app.selected_chat(),
            Target::Chat(jid) => app.chats.iter().find(|c| &c.jid == jid),
        };
        let Some(chat) = chat else { return Vec::new() };
        if self.muted_choices {
            return mute_choices()
                .map(|(label, until)| (Icon::BellOff, label, Chat(ChatAction::Mute(until))))
                .into();
        }
        let mut rows = vec![];
        if matches!(self.target, Target::Header) {
            rows.push((Icon::Info, "Chat info", Info));
            rows.push((Icon::Search, "Search", Search));
        }
        rows.push((
            Icon::Pin,
            if chat.pinned {
                "Unpin chat"
            } else {
                "Pin chat"
            },
            Chat(ChatAction::Pin(!chat.pinned)),
        ));
        rows.push(if chat.muted {
            (
                Icon::Bell,
                "Unmute notifications",
                Chat(ChatAction::Mute(0)),
            )
        } else {
            (Icon::BellOff, "Mute notifications", MuteChoices)
        });
        rows.push((
            Icon::Archive,
            if chat.archived {
                "Unarchive chat"
            } else {
                "Archive chat"
            },
            Chat(ChatAction::Archive(!chat.archived)),
        ));
        if chat.unread == 0 {
            rows.push((
                Icon::MessageSquare,
                "Mark unread",
                Chat(ChatAction::MarkUnread),
            ));
        }
        if matches!(self.target, Target::Header) {
            rows.push((Icon::X, "Close chat", Close));
        }
        rows
    }
}

impl Wasabi {
    pub(super) fn show_popup(
        &mut self,
        target: Target,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.menu = None;
        self.reacting = None;
        self.popup = Some(Popup {
            target,
            anchor,
            muted_choices: false,
            closing: false,
            progress: Default::default(),
        });
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn dismiss_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(popup) = &mut self.popup {
            popup.closing = true;
            self.focus_main(window, cx);
            cx.notify();
        }
    }

    fn popup_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popup) = self.popup.as_mut().filter(|p| p.active()) else {
            return;
        };
        if matches!(action, Action::MuteChoices) {
            popup.muted_choices = true;
            cx.notify();
            return;
        }
        let chat = match &popup.target {
            Target::Chat(jid) => Some(jid.clone()),
            _ => self.selected.clone(),
        };
        self.dismiss_popup(window, cx);
        match action {
            Action::Info => self.open_info(cx),
            Action::Search => self.search_open_chat(cx),
            Action::Close => self.close_chat(cx),
            Action::Pick(pick) => self.pick(pick, cx),
            Action::Poll => self.start_poll(cx),
            Action::Chat(action) => {
                if let Some(chat) = chat {
                    let _ = self.commands.send(Command::ChatAction { chat, action });
                }
            }
            Action::MuteChoices => unreachable!(),
        }
    }

    pub(super) fn popup_layer(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let popup = self.popup.as_ref()?;
        let options = popup.options(self);
        if options.is_empty() {
            return None;
        }
        let view = window.viewport_size();
        let progress = popup.progress.value;
        let scale = if popup.closing {
            1.
        } else {
            0.95 + 0.05 * progress
        };
        let width = 216. * scale;
        let height = (16. + 36. * options.len() as f32) * scale + 2.;
        let offset = if popup.closing {
            0.
        } else {
            8. * (1. - progress)
        };
        let x = f32::from(popup.anchor.x);
        let y = f32::from(popup.anchor.y);
        let (left, top) = match popup.target {
            Target::Header => (x + 16. - width, 54. - offset),
            Target::Chat(_) => (x, y - offset),
            Target::Attach => (x - width * 0.5, y - 32. - height + offset),
        };
        let card =
            div()
                .absolute()
                .left(px(fit(left, width, view.width)))
                .top(px(fit(top, height, view.height)))
                .w(px(width))
                .opacity(progress)
                .occlude()
                .rounded(px(16.))
                .p(px(8. * scale))
                .border_1()
                .border_color(rgb(theme::border()))
                .shadow_md()
                .bg(rgb(theme::panel()))
                .children(options.into_iter().map(|(name, label, action)| {
                    div()
                        .id(label)
                        .h(px(36. * scale))
                        .px_2()
                        .flex()
                        .items_center()
                        .gap_3()
                        .rounded_lg()
                        .text_size(px(14. * scale))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(theme::raised())))
                        .child(icon(name, 18. * scale).text_color(rgb(
                            if matches!(popup.target, Target::Attach) {
                                theme::accent()
                            } else {
                                theme::muted()
                            },
                        )))
                        .child(label)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.popup_action(action, window, cx)
                        }))
                }));
        Some(
            div()
                .absolute()
                .inset_0()
                .when(popup.active(), |d| {
                    d.child(
                        div()
                            .absolute()
                            .inset_0()
                            .occlude()
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, _, w, cx| {
                                    cx.stop_propagation();
                                    this.dismiss_popup(w, cx);
                                }),
                            )
                            .on_mouse_down(
                                MouseButton::Right,
                                cx.listener(|this, _, w, cx| {
                                    cx.stop_propagation();
                                    this.dismiss_popup(w, cx);
                                }),
                            ),
                    )
                })
                .child(card)
                .into_any_element(),
        )
    }
}

fn fit(position: f32, size: f32, available: Pixels) -> f32 {
    position.clamp(8., (f32::from(available) - size - 8.).max(8.))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menus_stay_on_screen_at_edges() {
        assert_eq!(fit(-100., 216., px(800.)), 8.);
        assert_eq!(fit(780., 216., px(800.)), 576.);
        assert_eq!(fit(64., 216., px(800.)), 64.);
        assert_eq!(fit(64., 216., px(200.)), 8.);
    }
}
