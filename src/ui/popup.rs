//! Floating menus live above the lists so they don't change row heights.
use super::*;
use crate::media::Pick;
use gpui::{MouseButton, Pixels, Point};

pub(super) enum Target {
    /// The menu by the Chats title.
    Main,
    Header,
    Chat(String),
    Attach,
    Message(i64),
    Reactions(i64),
}

pub(super) struct Popup {
    target: Target,
    anchor: Point<Pixels>,
    muted_choices: bool,
    /// Showing how long to pin the message for.
    pin_choices: bool,
    cursor: Option<usize>,
    closing: bool,
    progress: motion::Transition,
}

#[derive(Clone, Copy)]
enum Action {
    Info,
    Search,
    Select,
    Close,
    Chat(ChatAction),
    MuteChoices,
    Pick(Pick),
    Poll,
    Reply,
    React,
    Copy,
    Download,
    Forward,
    Edit,
    Receipts,
    Star(bool),
    PinChoices,
    /// Pin for this many seconds, or unpin with None.
    Pin(Option<u32>),
    Delete(bool),
    MarkRead,
    ClearChat,
    DeleteChat,
    NewGroup,
    MarkAllRead,
    Starred,
    Settings,
    Logout,
}

/// How long a message can be pinned for, as on the phone.
const PIN_CHOICES: [(&str, u32); 3] = [
    ("24 hours", 24 * 60 * 60),
    ("7 days", 7 * 24 * 60 * 60),
    ("30 days", 30 * 24 * 60 * 60),
];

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
                    (Icon::FileText, "Document", Pick(crate::media::Pick::File)),
                    (
                        Icon::Image,
                        "Photos and videos",
                        Pick(crate::media::Pick::Media),
                    ),
                    (Icon::ChartColumn, "Poll", Poll),
                    (Icon::Sticker, "Sticker", Pick(crate::media::Pick::Sticker)),
                ];
            }
            Target::Message(_) if self.pin_choices => {
                return PIN_CHOICES
                    .map(|(label, secs)| (Icon::Pin, label, Pin(Some(secs))))
                    .into();
            }
            Target::Main => return app.main_options(),
            Target::Message(row) => return app.message_options(*row),
            Target::Reactions(_) => return vec![],
            Target::Header => app.selected_chat(),
            Target::Chat(jid) => app.chats.iter().find(|c| &c.jid == jid),
        };
        let Some(chat) = chat else { return Vec::new() };
        if self.muted_choices {
            return mute_choices()
                .map(|(label, until)| (Icon::BellOff, label, Chat(ChatAction::Mute(until))))
                .into();
        }
        let header = matches!(self.target, Target::Header);
        let mut rows = vec![];
        if header {
            rows.push((Icon::Info, "Chat info", Info));
            rows.push((Icon::Search, "Search", Search));
            rows.push((Icon::Check, "Select messages", Select));
        }
        // In the phone's order.
        rows.push((
            Icon::Archive,
            if chat.archived {
                "Unarchive chat"
            } else {
                "Archive chat"
            },
            Chat(ChatAction::Archive(!chat.archived)),
        ));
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
        rows.push(if chat.unread == 0 {
            (
                Icon::MessageSquare,
                "Mark as unread",
                Chat(ChatAction::MarkUnread),
            )
        } else {
            (Icon::CheckCheck, "Mark as read", MarkRead)
        });
        rows.push((
            Icon::Heart,
            if chat.favorite {
                "Remove from favourites"
            } else {
                "Add to favourites"
            },
            Chat(ChatAction::Favorite(!chat.favorite)),
        ));
        if header {
            rows.push((Icon::X, "Close chat", Close));
        }
        rows.push((Icon::CircleMinus, "Clear chat", ClearChat));
        rows.push((Icon::Trash, "Delete chat", DeleteChat));
        rows
    }
}

impl Wasabi {
    fn popup_message(&self, row: i64) -> Option<&Message> {
        self.thread.as_ref()?.messages.iter().find(|m| {
            m.row == row
                && (self.revealed.contains(&row)
                    || !m.plugin.as_ref().is_some_and(|p| p.hidden_by.is_some()))
        })
    }

    /// Chats with something unread, archived ones included.
    fn unread_chats(&self) -> Vec<String> {
        self.chats
            .iter()
            .filter(|c| c.unread > 0)
            .map(|c| c.jid.clone())
            .collect()
    }

    fn main_options(&self) -> Vec<(Icon, &'static str, Action)> {
        let mut rows = vec![
            (Icon::Users, "New group", Action::NewGroup),
            (Icon::Star, "Starred messages", Action::Starred),
        ];
        if !self.unread_chats().is_empty() {
            rows.push((Icon::CheckCheck, "Mark all as read", Action::MarkAllRead));
        }
        rows.push((Icon::Settings, "Settings", Action::Settings));
        rows.push((
            Icon::LogOut,
            if self.unlink_armed {
                "Click again to log out"
            } else {
                "Log out"
            },
            Action::Logout,
        ));
        rows
    }

    fn message_options(&self, row: i64) -> Vec<(Icon, &'static str, Action)> {
        let Some(m) = self.popup_message(row) else {
            return vec![];
        };
        let age = chrono::Utc::now().timestamp() - m.ts;
        let sent = !matches!(m.status, Status::Queued | Status::Failed | Status::Unknown);
        let mut rows = vec![];
        if m.kind != Kind::Deleted {
            if self.attachment.is_none() {
                rows.push((Icon::Reply, "Reply", Action::Reply));
            }
            rows.push((Icon::FaceSlightlySmiling, "React", Action::React));
        }
        if m.kind == Kind::Text && m.body.is_some() {
            rows.push((Icon::Copy, "Copy", Action::Copy));
            if m.from_me && sent && age < EDIT_WINDOW_SECS && self.attachment.is_none() {
                rows.push((Icon::Pencil, "Edit", Action::Edit));
            }
        }
        if m.has_original
            && matches!(
                m.kind,
                Kind::Image
                    | Kind::Sticker
                    | Kind::Video
                    | Kind::Audio
                    | Kind::Voice
                    | Kind::Document
            )
        {
            rows.push((Icon::Download, "Download", Action::Download));
        }
        if !matches!(m.kind, Kind::Deleted | Kind::ViewOnce | Kind::Album) {
            rows.push((Icon::Forward, "Forward", Action::Forward));
        }
        if m.from_me && sent && m.chat_jid.ends_with("@g.us") {
            rows.push((Icon::Info, "Message info", Action::Receipts));
        }
        // Pins go to everyone in the chat; Status and Channels have none.
        let pinnable = sent
            && !matches!(m.kind, Kind::Deleted | Kind::ViewOnce | Kind::Album)
            && m.chat_jid != crate::store::STATUS
            && !updates::is_channel(&m.chat_jid);
        if m.pinned {
            rows.push((Icon::Pin, "Unpin", Action::Pin(None)));
        } else if pinnable {
            rows.push((Icon::Pin, "Pin", Action::PinChoices));
        }
        if m.kind != Kind::Deleted {
            rows.push(if m.starred {
                (Icon::Star, "Unstar", Action::Star(false))
            } else {
                (Icon::Star, "Star", Action::Star(true))
            });
        }
        rows.push((Icon::Trash, "Delete for me", Action::Delete(false)));
        if (m.from_me && sent && age < REVOKE_WINDOW_SECS)
            || (self.admin_here() && !m.from_me && m.kind != Kind::Deleted)
        {
            rows.push((Icon::Trash, "Delete for everyone", Action::Delete(true)));
        }
        rows
    }

    pub(super) fn show_popup(
        &mut self,
        target: Target,
        anchor: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.popup = Some(Popup {
            target,
            anchor,
            muted_choices: false,
            pin_choices: false,
            cursor: None,
            closing: false,
            progress: Default::default(),
        });
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn dismiss_popup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(popup) = &mut self.popup {
            if matches!(popup.target, Target::Main) {
                self.unlink_armed = false;
            }
            popup.closing = true;
            self.focus_main(window, cx);
            cx.notify();
        }
    }

    pub(super) fn popup_key(&mut self, key: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(popup) = self.popup.as_ref().filter(|p| p.active()) else {
            return;
        };
        let quick = matches!(popup.target, Target::Reactions(_));
        let options = popup.options(self);
        let count = if quick {
            QUICK_REACTIONS.len() + 1
        } else {
            options.len()
        };
        if count == 0 {
            self.dismiss_popup(window, cx);
            return;
        }
        let cursor = popup.cursor.filter(|&ix| ix < count);
        if key == "enter" {
            cx.stop_propagation();
            if let Some(ix) = cursor {
                if quick {
                    self.pick_reaction(ix, window, cx);
                } else {
                    self.popup_action(options[ix].2, window, cx);
                }
            }
            return;
        }
        if let Some(next) = move_cursor(cursor, key, count) {
            cx.stop_propagation();
            if let Some(popup) = &mut self.popup {
                popup.cursor = Some(next);
            }
            cx.notify();
        }
    }

    fn pick_reaction(&mut self, ix: usize, w: &mut Window, cx: &mut Context<Self>) {
        let Some(Popup {
            target: Target::Reactions(row) | Target::Message(row),
            closing: false,
            ..
        }) = self.popup.as_ref()
        else {
            return;
        };
        let row = *row;
        self.dismiss_popup(w, cx);
        let Some(m) = self.popup_message(row) else {
            return;
        };
        if let Some(emoji) = QUICK_REACTIONS.get(ix) {
            toggle_reaction(m, emoji, &self.commands);
        } else {
            self.open_emoji(emoji::EmojiTarget::React(Box::new(m.clone())), w, cx);
        }
    }

    fn popup_action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        if !self.popup.as_ref().is_some_and(|p| p.active()) {
            return;
        }
        // Logging out takes a second click, as in Settings: the menu stays
        // open for it.
        if matches!(action, Action::Logout) && !self.unlink_armed {
            self.unlink(cx);
            return;
        }
        let Some(popup) = self.popup.as_mut() else {
            return;
        };
        if matches!(action, Action::MuteChoices | Action::PinChoices) {
            popup.muted_choices = matches!(action, Action::MuteChoices);
            popup.pin_choices = matches!(action, Action::PinChoices);
            popup.cursor = None;
            cx.notify();
            return;
        }
        let chat = match &popup.target {
            Target::Chat(jid) => Some(jid.clone()),
            _ => self.selected.clone(),
        };
        let row = match popup.target {
            Target::Message(row) => Some(row),
            _ => None,
        };
        let anchor = popup.anchor;
        self.dismiss_popup(window, cx);
        if let Some(row) = row {
            let Some(m) = self.popup_message(row).cloned() else {
                return;
            };
            match action {
                Action::Reply => self.start_reply(m, window, cx),
                Action::React => self.show_popup(Target::Reactions(row), anchor, window, cx),
                Action::Forward => self.start_forward(m, window, cx),
                Action::Edit => self.start_edit(m, window, cx),
                Action::Copy => {
                    if let Some(body) = m.body {
                        cx.write_to_clipboard(gpui::ClipboardItem::new_string(body));
                    }
                }
                Action::Download => self.get_file(&m, true, cx),
                Action::Receipts => self.show_receipts(row, cx),
                Action::Star(starred) => {
                    let _ = self.commands.send(Command::Star { row, starred });
                }
                Action::Pin(secs) => {
                    let _ = self.commands.send(Command::Pin { row, secs });
                }
                Action::Delete(for_everyone) => {
                    let _ = self.commands.send(Command::Delete { row, for_everyone });
                }
                _ => {}
            }
            return;
        }
        match action {
            Action::Info => self.open_info(cx),
            Action::Search => self.search_open_chat(cx),
            Action::Select => self.start_selecting(cx),
            Action::Close => self.close_chat(cx),
            Action::NewGroup => self.ask(prompt::Ask::NewGroup, "", cx),
            Action::Settings => self.navigate(nav::Page::Settings, false, cx),
            Action::Starred => self.navigate(nav::Page::Starred, false, cx),
            Action::Logout => {
                // Dismissing disarmed it: arm again so this click counts.
                self.unlink_armed = true;
                self.unlink(cx);
            }
            Action::MarkAllRead => {
                let chats = self.unread_chats();
                if chats.len() > 1 {
                    self.ask(prompt::Ask::MarkAllRead(chats), "", cx);
                } else {
                    for chat in chats {
                        let _ = self.commands.send(Command::MarkRead { chat });
                    }
                }
            }
            Action::MarkRead | Action::ClearChat | Action::DeleteChat => {
                let Some(chat) = chat else { return };
                let name: SharedString = self
                    .chats
                    .iter()
                    .find(|c| c.jid == chat)
                    .map(|c| c.name.clone())
                    .unwrap_or_else(|| crate::store::display_jid(&chat))
                    .into();
                match action {
                    Action::MarkRead => {
                        let _ = self.commands.send(Command::MarkRead { chat });
                    }
                    Action::ClearChat => self.ask(prompt::Ask::ClearChat(chat, name), "", cx),
                    _ => self.ask(prompt::Ask::DeleteChat(chat, name), "", cx),
                }
            }
            Action::Pick(pick) => self.pick(pick, cx),
            Action::Poll => self.start_poll(cx),
            Action::Chat(action) => {
                if let Some(chat) = chat {
                    let _ = self.commands.send(Command::ChatAction { chat, action });
                }
            }
            _ => {}
        }
    }

    pub(super) fn popup_layer(
        &self,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let popup = self.popup.as_ref()?;
        let card = match popup.target {
            Target::Reactions(row) => {
                let m = self.popup_message(row)?;
                self.quick_reactions(popup, m, None, window, cx)
            }
            // Like the phone, a message's menu comes with the reactions
            // above it.
            Target::Message(row) => {
                let menu = self.menu_card(popup, window, cx)?;
                let options = popup.options(self);
                let reacts = options.iter().any(|(_, _, a)| matches!(a, Action::React));
                let m = self.popup_message(row)?;
                let (left, top, ..) = menu_frame(popup, options.len(), window);
                div()
                    .absolute()
                    .inset_0()
                    .when(reacts, |d| {
                        d.child(self.quick_reactions(popup, m, Some((left, top)), window, cx))
                    })
                    .child(menu)
            }
            _ => self.menu_card(popup, window, cx)?,
        };
        Some(self.popup_backdrop(popup, card, cx))
    }

    /// The row of quick reactions. With a menu (`beside`, its top-left),
    /// it sits just above the menu, aligned to its right edge.
    fn quick_reactions(
        &self,
        popup: &Popup,
        m: &Message,
        beside: Option<(f32, f32)>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let t = popup.progress.value;
        let scale = if popup.closing { 1. } else { 0.75 + 0.25 * t };
        let width = 298. * scale;
        let view = window.viewport_size();
        let y = f32::from(popup.anchor.y);
        let (left, top) = match beside {
            Some((menu_left, menu_top)) => (
                fit(menu_left + 216. - width, width, view.width),
                (menu_top - 62.).max(8.),
            ),
            None => (
                fit(f32::from(popup.anchor.x) - width / 2., width, view.width),
                fit(if y > 78. { y - 72. } else { y + 18. }, 54., view.height),
            ),
        };
        div()
            .absolute()
            .left(px(left))
            .top(px(top + 8. * (1. - t)))
            .occlude()
            .w(px(width))
            .h(px(54. * scale))
            .rounded_full()
            .bg(rgb(theme::panel()))
            .shadow_md()
            .opacity(t)
            .flex()
            .items_center()
            .justify_center()
            .children(
                QUICK_REACTIONS
                    .into_iter()
                    .chain(["＋"])
                    .enumerate()
                    .map(|(ix, emoji)| {
                        let mine = m.reactions.iter().any(|r| r.mine && r.emoji == emoji);
                        let size = 24.
                            * scale
                            * (0.6 + 0.4 * ((t - ix as f32 * 0.04) * 1.35).clamp(0., 1.));
                        div()
                            .id(("quick", ix))
                            .size(px(40. * scale))
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .when(mine, |d| d.bg(rgb(theme::selected())))
                            .when(beside.is_none() && popup.cursor == Some(ix), |d| {
                                d.bg(rgb(theme::raised()))
                            })
                            .hover(|s| s.bg(rgb(theme::raised())).text_size(px(29.)))
                            .text_size(px(size))
                            .when(emoji == "❤️", |d| d.text_color(rgb(0xe3404b)))
                            .child(emoji)
                            .on_click(cx.listener(move |this, _, w, cx| {
                                this.pick_reaction(ix, w, cx);
                            }))
                    }),
            )
    }

    fn menu_card(
        &self,
        popup: &Popup,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let options = popup.options(self);
        if options.is_empty() {
            return None;
        }
        if matches!(popup.target, Target::Reactions(_)) {
            return None;
        }
        let progress = popup.progress.value;
        let scale = if popup.closing {
            1.
        } else {
            0.95 + 0.05 * progress
        };
        let (left, top, width) = menu_frame(popup, options.len(), window);
        let card = div()
            .absolute()
            .left(px(left))
            .top(px(top))
            .w(px(width))
            .opacity(progress)
            .occlude()
            .rounded(px(16.))
            .p(px(8. * scale))
            .border_1()
            .border_color(rgb(theme::border()))
            .shadow_md()
            .bg(rgb(theme::panel()))
            .children(
                options
                    .into_iter()
                    .enumerate()
                    .map(|(ix, (name, label, action))| {
                        div()
                            .id(label)
                            .when(popup.cursor == Some(ix), |d| d.bg(rgb(theme::raised())))
                            .h(px(36. * scale))
                            .px_2()
                            .flex()
                            .items_center()
                            .gap_3()
                            .rounded_lg()
                            .text_size(px(14. * scale))
                            .when(
                                matches!(action, Action::Delete(_) | Action::DeleteChat)
                                    || (matches!(action, Action::Logout) && self.unlink_armed),
                                |d| d.text_color(rgb(theme::danger())),
                            )
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(theme::raised())))
                            .child(icon(name, 18. * scale).text_color(rgb(
                                if matches!(popup.target, Target::Attach) {
                                    attach_tint(action)
                                } else {
                                    theme::muted()
                                },
                            )))
                            .child(label)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.popup_action(action, window, cx)
                            }))
                    }),
            );
        Some(card)
    }

    fn popup_backdrop(
        &self,
        popup: &Popup,
        card: gpui::Div,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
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
            .into_any_element()
    }
}

fn move_cursor(cursor: Option<usize>, key: &str, count: usize) -> Option<usize> {
    if count == 0 {
        return None;
    }
    match key {
        "down" | "right" => Some(cursor.map_or(0, |i| (i + 1) % count)),
        "up" | "left" => Some(cursor.map_or(count - 1, |i| (i + count - 1) % count)),
        "home" => Some(0),
        "end" => Some(count - 1),
        _ => None,
    }
}

/// Each kind of attachment has its own colour, so the menu reads at a
/// glance.
fn attach_tint(action: Action) -> u32 {
    use crate::media::Pick;
    match action {
        Action::Pick(Pick::File) => 0x7f66ff,
        Action::Pick(Pick::Media) => 0x007bfc,
        Action::Poll => 0xffbc38,
        Action::Pick(Pick::Sticker) => 0x02a698,
        _ => theme::accent(),
    }
}

/// Where a menu of `count` rows goes: its left, top and width.
fn menu_frame(popup: &Popup, count: usize, window: &Window) -> (f32, f32, f32) {
    let view = window.viewport_size();
    let progress = popup.progress.value;
    let scale = if popup.closing {
        1.
    } else {
        0.95 + 0.05 * progress
    };
    let width = 216. * scale;
    let height = (16. + 36. * count as f32) * scale + 2.;
    let offset = if popup.closing {
        0.
    } else {
        8. * (1. - progress)
    };
    let x = f32::from(popup.anchor.x);
    let y = f32::from(popup.anchor.y);
    let (left, top) = match popup.target {
        Target::Header => (x + 16. - width, 54. - offset),
        Target::Main => (x + 16. - width, y + 18. - offset),
        Target::Chat(_) | Target::Message(_) | Target::Reactions(_) => (x, y - offset),
        // Opens up from the attach button, its left edge on the button's.
        Target::Attach => (x - 20., y - 24. - height + offset),
    };
    (
        fit(left, width, view.width),
        fit(top, height, view.height),
        width,
    )
}

fn fit(position: f32, size: f32, available: Pixels) -> f32 {
    position.clamp(8., (f32::from(available) - size - 8.).max(8.))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_navigation_wraps_without_an_implicit_selection() {
        assert_eq!(move_cursor(None, "enter", 4), None);
        assert_eq!(move_cursor(None, "up", 4), Some(3));
        assert_eq!(move_cursor(Some(3), "down", 4), Some(0));
        assert_eq!(move_cursor(Some(0), "left", 7), Some(6));
        assert_eq!(move_cursor(Some(6), "right", 7), Some(0));
        assert_eq!(move_cursor(None, "up", 0), None);
    }

    #[test]
    fn menus_stay_on_screen_at_edges() {
        assert_eq!(fit(-100., 216., px(800.)), 8.);
        assert_eq!(fit(780., 216., px(800.)), 576.);
        assert_eq!(fit(64., 216., px(800.)), 64.);
        assert_eq!(fit(64., 216., px(200.)), 8.);
    }
}
