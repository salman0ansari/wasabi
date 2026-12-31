//! Floating menus live above the lists so they don't change row heights.
use super::sidebar::mute_choices;
use super::thread::{
    EDIT_WINDOW_SECS, QUICK_REACTIONS, REVOKE_WINDOW_SECS, reaction_glyph, toggle_reaction,
};
use super::*;
use crate::media::Pick;
use crate::model::ComposeKind;
use crate::store::Reactor;
use rune::{Key, Transition};

pub(super) enum Target {
    /// The menu by the Chats title.
    Main,
    Header,
    Chat(String),
    Attach,
    Message(i64),
    Reactions(i64),
    Reactors(Reactors),
    /// The viewer's menu: what its bar has no button for.
    Viewer(i64),
    /// How long to pin what the viewer shows.
    ViewerPin(i64),
}

/// Who reacted to a message.
pub(super) struct Reactors {
    row: i64,
    people: Vec<Reactor>,
    /// Only those with this emoji.
    only: Option<String>,
}

pub(super) struct Popup {
    target: Target,
    /// Where it was opened, in window points.
    x: f32,
    y: f32,
    muted_choices: bool,
    /// Showing how long to pin the message for.
    pin_choices: bool,
    cursor: Option<usize>,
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
    ShareContacts,
    Compose(ComposeKind),
    /// Open the chat with whoever sent it.
    ReplyPrivately,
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
    /// A menu is dropped as soon as it closes, so one that's here is open.
    pub fn active(&self) -> bool {
        true
    }

    fn options(&self, app: &Wasabi) -> Vec<(Icon, &'static str, Action)> {
        use Action::*;
        let chat = match &self.target {
            Target::Attach => {
                let mut rows = vec![
                    (Icon::FileText, "Document", Pick(crate::media::Pick::File)),
                    (
                        Icon::Image,
                        "Photos and videos",
                        Pick(crate::media::Pick::Media),
                    ),
                    (Icon::CircleUserRound, "Contact", ShareContacts),
                    (Icon::ChartColumn, "Poll", Poll),
                    (Icon::Sticker, "Sticker", Pick(crate::media::Pick::Sticker)),
                ];
                rows.extend(app.compose_kinds().into_iter().map(|kind| match kind {
                    ComposeKind::Template => (Icon::LayoutTemplate, "Template", Compose(kind)),
                    ComposeKind::List => (Icon::List, "List", Compose(kind)),
                    ComposeKind::Buttons => (Icon::RectangleEllipsis, "Buttons", Compose(kind)),
                }));
                return rows;
            }
            Target::Viewer(row) => return app.viewer_options(*row),
            Target::Message(_) | Target::ViewerPin(_)
                if self.pin_choices || matches!(self.target, Target::ViewerPin(_)) =>
            {
                return PIN_CHOICES
                    .map(|(label, secs)| (Icon::Pin, label, Pin(Some(secs))))
                    .into();
            }
            Target::Main => return app.main_options(),
            Target::Message(row) => return app.message_options(*row),
            Target::Reactions(_) | Target::Reactors(_) | Target::ViewerPin(_) => return vec![],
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
        // The viewer also shows what the chat's media page lists.
        let listed = self.viewer.iter().flat_map(|_| self.info.items.iter());
        let thread = self.thread.iter().flat_map(|t| t.messages.iter());
        thread.chain(listed).find(|m| {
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
        // A call's line is no message: nothing to reply to or pass on.
        let call = m.kind == Kind::Call;
        if m.kind != Kind::Deleted && !call {
            if self.attachment.is_none() {
                rows.push((Icon::Reply, "Reply", Action::Reply));
                if !m.from_me && m.chat_jid.ends_with("@g.us") {
                    rows.push((
                        Icon::MessageSquare,
                        "Reply privately",
                        Action::ReplyPrivately,
                    ));
                }
            }
            rows.push((Icon::FaceSlightlySmiling, "React", Action::React));
        }
        if m.kind == Kind::Text && m.body.is_some() {
            rows.push((Icon::Copy, "Copy", Action::Copy));
            // Editing would turn a business message into plain text.
            if m.from_me
                && sent
                && age < EDIT_WINDOW_SECS
                && self.attachment.is_none()
                && m.details.interactive.is_none()
            {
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
        if !call && !matches!(m.kind, Kind::Deleted | Kind::ViewOnce | Kind::Album) {
            rows.push((Icon::Forward, "Forward", Action::Forward));
        }
        if m.from_me && sent && m.chat_jid.ends_with("@g.us") {
            rows.push((Icon::Info, "Message info", Action::Receipts));
        }
        // Pins go to everyone in the chat; Status and Channels have none.
        let pinnable = sent
            && !call
            && !matches!(m.kind, Kind::Deleted | Kind::ViewOnce | Kind::Album)
            && m.chat_jid != crate::store::STATUS
            && !updates::is_channel(&m.chat_jid);
        if m.pinned {
            rows.push((Icon::Pin, "Unpin", Action::Pin(None)));
        } else if pinnable {
            rows.push((Icon::Pin, "Pin", Action::PinChoices));
        }
        if m.kind != Kind::Deleted && !call {
            rows.push(if m.starred {
                (Icon::Star, "Unstar", Action::Star(false))
            } else {
                (Icon::Star, "Star", Action::Star(true))
            });
        }
        rows.push((Icon::Trash, "Delete for me", Action::Delete(false)));
        if (m.from_me && sent && !call && age < REVOKE_WINDOW_SECS)
            || (self.admin_here() && !m.from_me && m.kind != Kind::Deleted)
        {
            rows.push((Icon::Trash, "Delete for everyone", Action::Delete(true)));
        }
        rows
    }

    fn viewer_options(&self, row: i64) -> Vec<(Icon, &'static str, Action)> {
        self.message_options(row)
            .into_iter()
            .filter(|(_, _, a)| {
                matches!(
                    a,
                    Action::ReplyPrivately | Action::Receipts | Action::Delete(_)
                )
            })
            .collect()
    }

    /// Whether this message could be pinned, or unpinned.
    pub(super) fn can_pin(&self, row: i64) -> bool {
        self.message_options(row)
            .iter()
            .any(|(_, _, a)| matches!(a, Action::PinChoices | Action::Pin(_)))
    }

    /// Open a menu at a point in the window.
    pub(super) fn show_popup(&mut self, target: Target, x: f32, y: f32, tx: &mut Tx) {
        self.popup = Some(Popup {
            target,
            x,
            y,
            muted_choices: false,
            pin_choices: false,
            cursor: None,
        });
        tx.blur();
    }

    pub(super) fn dismiss_popup(&mut self, tx: &mut Tx) {
        if let Some(popup) = self.popup.take() {
            if matches!(popup.target, Target::Main) {
                self.unlink_armed = false;
            }
            self.focus_main(tx);
        }
    }

    /// A key while a menu is open. Returns whether the menu used it.
    pub(super) fn popup_key(&mut self, event: &rune::KeyEvent, tx: &mut Tx) -> bool {
        let Some(popup) = self.popup.as_ref() else {
            return false;
        };
        let key = match &event.key {
            Key::Enter => "enter",
            Key::Text(t) if t == " " => "enter",
            Key::Up => "up",
            Key::Down => "down",
            Key::Left => "left",
            Key::Right => "right",
            Key::Home => "home",
            Key::End => "end",
            _ => return false,
        };
        let quick = matches!(popup.target, Target::Reactions(_));
        let options = popup.options(self);
        let count = if quick {
            QUICK_REACTIONS.len() + 1
        } else {
            options.len()
        };
        if count == 0 {
            self.dismiss_popup(tx);
            return false;
        }
        let cursor = popup.cursor.filter(|&ix| ix < count);
        if key == "enter" {
            if let Some(ix) = cursor {
                if quick {
                    self.pick_reaction(ix, tx);
                } else {
                    self.popup_action(options[ix].2, tx);
                }
            }
            return true;
        }
        let Some(next) = move_cursor(cursor, key, count) else {
            return false;
        };
        if let Some(popup) = &mut self.popup {
            popup.cursor = Some(next);
        }
        true
    }

    fn pick_reaction(&mut self, ix: usize, tx: &mut Tx) {
        let Some(Popup {
            target: Target::Reactions(row) | Target::Message(row),
            ..
        }) = self.popup.as_ref()
        else {
            return;
        };
        let row = *row;
        self.dismiss_popup(tx);
        let Some(m) = self.popup_message(row).cloned() else {
            return;
        };
        if let Some(emoji) = QUICK_REACTIONS.get(ix) {
            toggle_reaction(&m, emoji, &self.commands);
        } else {
            self.open_emoji(emoji::EmojiTarget::React(Box::new(m)), tx);
        }
    }

    fn popup_action(&mut self, action: Action, tx: &mut Tx) {
        if self.popup.is_none() {
            return;
        }
        // Logging out takes a second click, as in Settings: the menu stays
        // open for it.
        if matches!(action, Action::Logout) && !self.unlink_armed {
            self.unlink(tx);
            return;
        }
        let Some(popup) = self.popup.as_mut() else {
            return;
        };
        if matches!(action, Action::MuteChoices | Action::PinChoices) {
            popup.muted_choices = matches!(action, Action::MuteChoices);
            popup.pin_choices = matches!(action, Action::PinChoices);
            popup.cursor = None;
            return;
        }
        let chat = match &popup.target {
            Target::Chat(jid) => Some(jid.clone()),
            _ => self.selected.clone(),
        };
        let row = match popup.target {
            Target::Message(row) | Target::Viewer(row) | Target::ViewerPin(row) => Some(row),
            _ => None,
        };
        let (x, y) = (popup.x, popup.y);
        self.dismiss_popup(tx);
        if let Some(row) = row {
            let Some(m) = self.popup_message(row).cloned() else {
                return;
            };
            match action {
                Action::Reply => self.start_reply(m, tx),
                Action::React => self.show_popup(Target::Reactions(row), x, y, tx),
                Action::Forward => self.start_forward(m, tx),
                Action::Edit => self.start_edit(m, tx),
                Action::Copy => {
                    if let Some(body) = m.body {
                        tx.copy(body);
                    }
                }
                Action::Download => self.get_file(&m, true, tx),
                Action::Receipts => {
                    self.viewer = None;
                    self.show_receipts(row, tx);
                }
                Action::ReplyPrivately => {
                    self.viewer = None;
                    self.reply_privately(m);
                }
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
            Action::Info => self.open_info(tx),
            Action::Search => self.search_open_chat(tx),
            Action::Select => self.start_selecting(tx),
            Action::Close => self.close_chat(tx),
            Action::NewGroup => self.ask(prompt::Ask::NewGroup, "", tx),
            Action::Settings => self.navigate(nav::Page::Settings, false, tx),
            Action::Starred => self.navigate(nav::Page::Starred, false, tx),
            Action::Logout => {
                // Dismissing disarmed it: arm again so this click counts.
                self.unlink_armed = true;
                self.unlink(tx);
            }
            Action::MarkAllRead => {
                let chats = self.unread_chats();
                if chats.len() > 1 {
                    self.ask(prompt::Ask::MarkAllRead(chats), "", tx);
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
                    Action::ClearChat => self.ask(prompt::Ask::ClearChat(chat, name), "", tx),
                    _ => self.ask(prompt::Ask::DeleteChat(chat, name), "", tx),
                }
            }
            Action::Pick(pick) => self.pick(pick, tx),
            Action::Poll => self.start_poll(tx),
            Action::ShareContacts => self.start_sharing(tx),
            Action::Compose(kind) => self.start_compose(kind, tx),
            Action::Chat(action) => {
                if let Some(chat) = chat {
                    let _ = self.commands.send(Command::ChatAction { chat, action });
                }
            }
            _ => {}
        }
    }

    pub(super) fn popup_layer(&self) -> Option<El> {
        let popup = self.popup.as_ref()?;
        let (width, height) = self.window.get();
        let backdrop = el()
            .key("popup-backdrop")
            .absolute(0., 0.)
            .size(width, height)
            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.dismiss_popup(tx))
            .on_secondary_press(|s: &mut Wasabi, _, tx| s.dismiss_popup(tx));
        let layer = el().key("popup-layer").size(width, height).child(backdrop);
        Some(match popup.target {
            Target::Reactors(ref who) => layer.child(self.reactors_card(popup, who)),
            Target::Reactions(row) => {
                let m = self.popup_message(row)?;
                layer.child(self.quick_reactions(popup, m, None))
            }
            // Like the phone, a message's menu comes with the reactions
            // above it.
            Target::Message(row) => {
                let menu = self.menu_card(popup)?;
                let options = popup.options(self);
                let reacts = options.iter().any(|(_, _, a)| matches!(a, Action::React));
                let m = self.popup_message(row)?;
                let extra = divider_at(&options).map_or(0., |_| DIVIDER);
                let (left, top, _) = menu_frame(popup, options.len(), extra, (width, height));
                layer
                    .when(reacts, |d| {
                        d.child(self.quick_reactions(popup, m, Some((left, top))))
                    })
                    .child(menu)
            }
            _ => layer.child(self.menu_card(popup)?),
        })
    }

    /// List who reacted to a message, by its reactions.
    pub(super) fn show_reactors(&mut self, row: i64, x: f32, y: f32) {
        let paths = self.paths.clone();
        let chat = self.selected.clone();
        self.work(
            move || read(&paths, |s| s.reactors(row)),
            move |this, people, tx| match people {
                // Unless something else was opened meanwhile.
                Ok(people)
                    if !people.is_empty() && this.popup.is_none() && this.selected == chat =>
                {
                    let only = None;
                    let target = Target::Reactors(Reactors { row, people, only });
                    this.show_popup(target, x, y, tx);
                }
                Ok(_) => {}
                Err(e) => log::warn!("could not list reactions: {e:#}"),
            },
        )
        .detach();
    }

    fn reactors_card(&self, popup: &Popup, who: &Reactors) -> El {
        const ROW: f32 = 56.;
        let width = 320.;
        let view = self.window.get();
        let shown: Vec<&Reactor> = who
            .people
            .iter()
            .filter(|p| who.only.as_ref().is_none_or(|e| *e == p.emoji))
            .collect();
        // As tall as the whole list, so choosing an emoji doesn't move it.
        let list = (ROW * who.people.len() as f32).min(ROW * 5.5);
        let height = 48. + list + 10.;
        let below = popup.y + 14.;
        let top = if below + height > view.1 {
            popup.y - 14. - height
        } else {
            below
        };
        let mut tabs = vec![(None, format!("All {}", who.people.len()))];
        for (emoji, count) in tally(&who.people) {
            let label = format!("{emoji} {count}");
            tabs.push((Some(emoji), label));
        }
        // One kind only: choosing it would change nothing.
        if tabs.len() == 2 {
            tabs.truncate(1);
        }
        col()
            .key("reactors")
            .absolute(
                fit(popup.x - width / 2., width, view.0),
                fit(top, height, view.1),
            )
            .size(width, height)
            .radius(16.)
            .padding(4.)
            .border(1., color(theme::border()))
            .shadow(4., 12., color(0).alpha(0.25))
            .fill(color(theme::panel()))
            .hit()
            .on_press(|_: &mut Wasabi| {})
            .transition(Transition::opacity().combined(Transition::offset(0., 8.)))
            .child(
                row()
                    .h(48.)
                    .px(8.)
                    .gap(4.)
                    .center_y()
                    .clip_x()
                    .children(tabs.into_iter().map(|(emoji, label)| {
                        let chosen = who.only == emoji;
                        row()
                            .key(format!("reactors-{label}"))
                            .role("button")
                            .label(label.clone())
                            .focusable(true)
                            .h(32.)
                            .px(10.)
                            .radius(16.)
                            .center_y()
                            .cursor(Cursor::Pointer)
                            .when(chosen, |d| d.fill(color(theme::selected())))
                            .hover_fill(color(theme::raised()))
                            .child(text(label).font(BODY).color(color(theme::text())))
                            .on_press(move |s: &mut Wasabi| {
                                if let Some(Popup {
                                    target: Target::Reactors(who),
                                    ..
                                }) = &mut s.popup
                                {
                                    who.only = emoji.clone();
                                }
                            })
                    })),
            )
            .child(
                col()
                    .key("reactors-list")
                    .h(list)
                    .scroll(ScrollSpec::default())
                    .children(shown.into_iter().map(|p| self.reactor_row(who.row, p, ROW))),
            )
    }

    fn reactor_row(&self, message: i64, p: &Reactor, height: f32) -> El {
        let mine = p.jid == crate::store::ME;
        let emoji = p.emoji.clone();
        row()
            .key(format!("reactor-{}", p.jid))
            .h(height)
            .px(12.)
            .gap(12.)
            .center_y()
            .radius(12.)
            .child(if mine {
                self.own_photo(36.)
            } else {
                self.portrait(&p.jid, &p.name, 36.)
            })
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .child(
                        text(p.name.clone())
                            .font(BODY)
                            .color(color(theme::text()))
                            .truncate(),
                    )
                    .when(mine, |d| {
                        d.child(
                            text("Click to remove")
                                .font(SMALL)
                                .color(color(theme::muted())),
                        )
                    }),
            )
            .child(reaction_glyph(&p.emoji).font(style(20., 400.)))
            .when(mine, |d| {
                d.role("button")
                    .label("Remove your reaction")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .hover_fill(color(theme::raised()))
                    .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                        s.dismiss_popup(tx);
                        // As it is now: it may have changed since.
                        if let Some(m) = s.popup_message(message)
                            && m.reactions.iter().any(|r| r.mine && r.emoji == emoji)
                        {
                            toggle_reaction(m, &emoji, &s.commands);
                        }
                    })
            })
    }

    /// The row of quick reactions. With a menu (`beside`, its top-left),
    /// it sits just above the menu, aligned to its right edge.
    fn quick_reactions(&self, popup: &Popup, m: &Message, beside: Option<(f32, f32)>) -> El {
        let width = 298.;
        let view = self.window.get();
        let y = popup.y;
        let (left, top) = match beside {
            Some((menu_left, menu_top)) => (
                fit(menu_left + 216. - width, width, view.0),
                (menu_top - 62.).max(8.),
            ),
            None => (
                fit(popup.x - width / 2., width, view.0),
                fit(if y > 78. { y - 72. } else { y + 18. }, 54., view.1),
            ),
        };
        row()
            .key(format!("quick-reactions-{}", m.row))
            .absolute(left, top)
            .size(width, 54.)
            .radius(27.)
            .fill(color(theme::panel()))
            .shadow(4., 12., color(0).alpha(0.25))
            .center()
            .hit()
            .on_press(|_: &mut Wasabi| {})
            .transition(if self.reduced_motion.get() {
                Transition::none()
            } else {
                Transition::asymmetric(
                    Transition::scale(0.92).combined(Transition::offset(0., 5.)),
                    Transition::opacity(),
                )
            })
            .children(
                QUICK_REACTIONS
                    .into_iter()
                    .chain(["more"])
                    .enumerate()
                    .map(|(ix, emoji)| {
                        let mine = m.reactions.iter().any(|r| r.mine && r.emoji == emoji);
                        let tint = if emoji == "❤️" {
                            0xe3404b
                        } else {
                            theme::text()
                        };
                        el().key(format!("quick-{ix}"))
                            .when(!self.reduced_motion.get(), |d| {
                                d.transition(Transition::scale(0.72).allow_small_scale())
                                    .enter_delay(ix as f32 * 0.012)
                            })
                            .role("button")
                            .label(if ix < QUICK_REACTIONS.len() {
                                emoji
                            } else {
                                "More reactions"
                            })
                            .focusable(true)
                            .size(40., 40.)
                            .radius(20.)
                            .center()
                            .cursor(Cursor::Pointer)
                            .when(mine, |d| d.fill(color(theme::selected())))
                            .when(beside.is_none() && popup.cursor == Some(ix), |d| {
                                d.fill(color(theme::raised()))
                            })
                            .hover_fill(color(theme::raised()))
                            .hover_scale(1.15)
                            .press_scale(0.96)
                            .child(if ix < QUICK_REACTIONS.len() {
                                text(emoji).font(style(24., 400.)).color(color(tint))
                            } else {
                                icon(Icon::Plus, 22.)
                            })
                            .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.pick_reaction(ix, tx))
                    }),
            )
    }

    fn menu_card(&self, popup: &Popup) -> Option<El> {
        let options = popup.options(self);
        if options.is_empty() {
            return None;
        }
        if matches!(popup.target, Target::Reactions(_)) {
            return None;
        }
        let divider = divider_at(&options);
        let extra = divider.map_or(0., |_| DIVIDER);
        let (left, top, width) = menu_frame(popup, options.len(), extra, self.window.get());
        let card = col()
            .key("popup-menu")
            .absolute(left, top)
            .w(width)
            .radius(16.)
            .padding(4.)
            .border(1., color(theme::border()))
            .shadow(4., 12., color(0).alpha(0.25))
            .fill(color(theme::panel()))
            .hit()
            .on_press(|_: &mut Wasabi| {})
            .transition(Transition::opacity().combined(Transition::offset(0., 8.)))
            .children(
                options
                    .into_iter()
                    .enumerate()
                    .map(|(ix, (name, label, action))| {
                        let danger = matches!(action, Action::Delete(_) | Action::DeleteChat)
                            || (matches!(action, Action::Logout) && self.unlink_armed);
                        let tint = if matches!(popup.target, Target::Attach) {
                            attach_tint(action)
                        } else if danger {
                            theme::danger()
                        } else {
                            theme::text()
                        };
                        let item = row()
                            .key(format!("menu-{label}"))
                            .role("button")
                            .label(label)
                            .focusable(true)
                            .when(popup.cursor == Some(ix), |d| d.fill(color(theme::raised())))
                            .h(36.)
                            .px(12.)
                            .center_y()
                            .gap(10.)
                            .radius(12.)
                            .cursor(Cursor::Pointer)
                            .hover_fill(color(theme::raised()))
                            .child(icon(name, 20.).color(color(tint)))
                            .child(text(label).font(BODY).color(color(if danger {
                                theme::danger()
                            } else {
                                theme::text()
                            })))
                            .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                                s.popup_action(action, tx)
                            });
                        // A line sets the destructive actions apart.
                        col()
                            .key(format!("menu-slot-{label}"))
                            .when(divider == Some(ix), |d| {
                                d.child(
                                    col()
                                        .h(DIVIDER)
                                        .px(8.)
                                        .justify_center()
                                        .child(el().h(1.).fill(color(theme::border()))),
                                )
                            })
                            .child(item)
                    }),
            );
        Some(card)
    }
}

/// How many chose each emoji, the most chosen first.
fn tally(people: &[Reactor]) -> Vec<(String, usize)> {
    let mut out: Vec<(String, usize)> = Vec::new();
    for p in people {
        match out.iter_mut().find(|(emoji, _)| *emoji == p.emoji) {
            Some((_, count)) => *count += 1,
            None => out.push((p.emoji.clone(), 1)),
        }
    }
    out.sort_by_key(|(_, count)| std::cmp::Reverse(*count));
    out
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
        Action::ShareContacts => 0x009de2,
        Action::Pick(Pick::Sticker) => 0x02a698,
        Action::Compose(ComposeKind::Template) => 0xff2e74,
        Action::Compose(ComposeKind::List) => 0x00a5f4,
        Action::Compose(ComposeKind::Buttons) => 0xfc9775,
        _ => theme::accent(),
    }
}

/// Height of the line in a menu, with its space.
const DIVIDER: f32 = 9.;

/// The row the divider goes above: the first that takes something away.
fn divider_at(options: &[(Icon, &'static str, Action)]) -> Option<usize> {
    options
        .iter()
        .position(|(_, _, action)| {
            matches!(
                action,
                Action::ClearChat | Action::DeleteChat | Action::Delete(_) | Action::Logout
            )
        })
        .filter(|&ix| ix > 0)
}

/// Where a menu of `count` rows goes: its left, top and width. `extra` is
/// the height of anything between the rows.
fn menu_frame(popup: &Popup, count: usize, extra: f32, view: (f32, f32)) -> (f32, f32, f32) {
    let width = 216.;
    let height = 8. + 36. * count as f32 + 2. + extra;
    let (x, y) = (popup.x, popup.y);
    let (left, top) = match popup.target {
        Target::Header => (x + 16. - width, 54.),
        Target::Viewer(_) | Target::ViewerPin(_) => (x + 16. - width, 60.),
        Target::Main => (x + 16. - width, y + 18.),
        Target::Chat(_) | Target::Message(_) | Target::Reactions(_) | Target::Reactors(_) => (x, y),
        // Opens up from the attach button, its left edge on the button's.
        Target::Attach => (x - 20., y - 24. - height),
    };
    (fit(left, width, view.0), fit(top, height, view.1), width)
}

fn fit(position: f32, size: f32, available: f32) -> f32 {
    position.clamp(8., (available - size - 8.).max(8.))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reactions_are_counted_by_emoji() {
        let people = ["😂", "👍", "❤️", "👍"].map(|emoji| Reactor {
            jid: String::new(),
            name: String::new(),
            emoji: emoji.into(),
        });
        let counts = tally(&people);
        assert_eq!(counts[0], ("👍".to_owned(), 2));
        assert_eq!(counts.len(), 3);
    }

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
        assert_eq!(fit(-100., 216., 800.), 8.);
        assert_eq!(fit(780., 216., 800.), 576.);
        assert_eq!(fit(64., 216., 800.), 64.);
        assert_eq!(fit(64., 216., 200.), 8.);
    }
}
