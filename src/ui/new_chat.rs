//! The New chat page: who to write to, from the phone's saved contacts.
use std::borrow::Cow;

use super::rt::{header, list_row, round_button};
use super::*;
use crate::store::Member;

const ROW: f32 = 72.;
pub(super) const FILTER: &str = "new-chat-filter";

pub(super) struct State {
    pub filter: TextField,
    contacts: Vec<Member>,
    /// The ones that match what's typed.
    shown: Vec<Member>,
    loaded: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            filter: TextField::new(FILTER, "Search name or number"),
            contacts: Vec::new(),
            shown: Vec::new(),
            loaded: false,
        }
    }
}

/// Whose name or number has `typed` in it. A number may be typed with
/// spaces, dashes or a plus.
pub(super) fn matching(contacts: &[Member], typed: &str) -> Vec<Member> {
    let needle = typed.trim().to_lowercase();
    let digits: String = needle.chars().filter(char::is_ascii_digit).collect();
    let number = !digits.is_empty()
        && needle
            .chars()
            .all(|c| c.is_ascii_digit() || " +-()".contains(c));
    contacts
        .iter()
        .filter(|c| {
            c.name.to_lowercase().contains(&needle)
                || number
                    && c.jid
                        .strip_suffix("@s.whatsapp.net")
                        .is_some_and(|n| n.contains(&digits))
        })
        .cloned()
        .collect()
}

impl Wasabi {
    pub(super) fn open_new_chat(&mut self, tx: &mut Tx) {
        self.navigate(nav::Page::NewChat, false, tx);
        self.new_chat.filter.set("");
        self.filter_new_chat();
        tx.focus_when_shown(FILTER, false);
        let paths = self.paths.clone();
        self.work(
            move || read(&paths, |s| s.saved_contacts(20_000)),
            |this, contacts, _tx| {
                this.new_chat.loaded = true;
                match contacts {
                    Ok(contacts) => this.new_chat.contacts = contacts,
                    Err(e) => log::warn!("could not read contacts: {e:#}"),
                }
                this.filter_new_chat();
            },
        )
        .detach();
    }

    pub(super) fn filter_new_chat(&mut self) {
        let state = &mut self.new_chat;
        state.shown = matching(&state.contacts, state.filter.text());
    }

    pub(super) fn new_chat_page(&self) -> El {
        let state = &self.new_chat;
        let back = round_button("new-chat-back", "Back", Icon::ArrowLeft)
            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.navigate(nav::Page::Chats, false, tx));
        let action = |key: &'static str, label: &'static str, name: Icon| {
            list_row()
                .key(key)
                .h(64.)
                .px(13.)
                .label(label)
                .hover_fill(color(theme::raised()))
                .child(
                    el().size(48., 48.)
                        .radius(24.)
                        .center()
                        .fill(color(theme::accent()))
                        .child(icon(name, 22.).color(color(theme::panel()))),
                )
                .child(
                    text(label)
                        .font(style(16., 400.))
                        .color(color(theme::text())),
                )
        };
        let idle = state.filter.text().trim().is_empty();
        col()
            .child(header(Some(back), "New chat"))
            .child(
                col().px(20.).pt(2.).pb(10.).child(
                    row()
                        .px(16.)
                        .h(40.)
                        .radius(20.)
                        .fill(color(theme::selected()))
                        .center_y()
                        .gap(14.)
                        .child(icon(Icon::Search, 18.))
                        .child(
                            col()
                                .grow(1.)
                                .min_w(0.)
                                .child(state.filter.view(|s| Some(&mut s.new_chat.filter))),
                        ),
                ),
            )
            .when(idle, |d| {
                d.child(
                    col()
                        .px(10.)
                        .child(action("new-chat-group", "New group", Icon::Users).on_press(
                            |s: &mut Wasabi, tx: &mut Tx| s.ask(prompt::Ask::NewGroup, "", tx),
                        ))
                        .child(
                            action("new-chat-join", "Join a group or call by link", Icon::Link)
                                .on_press(|s: &mut Wasabi, tx: &mut Tx| {
                                    s.ask(prompt::Ask::Join, "", tx);
                                }),
                        )
                        .child(
                            action("new-chat-call-link", "New call link", Icon::Video)
                                .on_press(|s: &mut Wasabi, _: &mut Tx| s.new_call_link(true)),
                        ),
                )
            })
            .child(
                col().px(20.).h(40.).justify_center().child(
                    text("Contacts")
                        .font(style(14., 600.))
                        .color(color(theme::muted())),
                ),
            )
            .child(if state.shown.is_empty() {
                col().grow(1.).min_h(0.).center().child(if !state.loaded {
                    super::rt::spinner(28., color(theme::muted()))
                } else if idle {
                    muted("Contacts saved on your phone show here")
                } else {
                    muted("No contacts found")
                })
            } else {
                self.new_chat_list()
            })
    }

    fn new_chat_list(&self) -> El {
        col()
            .key("new-chat-list")
            .grow(1.)
            .min_h(0.)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .key("new-chat-rows")
                    .growth(GrowthSpec::default())
                    .mount_whole()
                    .virtual_rows(
                        self.new_chat.shown.len(),
                        ROW,
                        |s: &Wasabi, i| match s.new_chat.shown.get(i) {
                            Some(c) => Cow::Owned(format!("new-{}", c.jid)),
                            None => Cow::Owned(format!("new-gone-{i}")),
                        },
                        |s: &Wasabi, i| match s.new_chat.shown.get(i) {
                            Some(contact) => s.new_chat_row(contact),
                            None => el().h(ROW),
                        },
                    ),
            )
    }

    fn new_chat_row(&self, contact: &Member) -> El {
        let jid = contact.jid.clone();
        col().h(ROW).px(10.).child(
            list_row()
                .key(format!("new-chat-{jid}"))
                .h(ROW)
                .px(13.)
                .label(contact.name.clone())
                .hover_fill(color(theme::raised()))
                .child(self.portrait(&jid, &contact.name, 48.))
                .child(
                    col().grow(1.).min_w(0.).child(
                        text(contact.name.clone())
                            .font(style(16., 400.))
                            .color(color(theme::text()))
                            .truncate(),
                    ),
                )
                .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                    s.navigate(nav::Page::Chats, false, tx);
                    s.open_chat(jid.clone(), tx);
                    tx.focus_when_shown(s.composer.key, false);
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn people_are_found_by_name_or_number() {
        let person = |jid: &str, name: &str| Member {
            jid: jid.into(),
            name: name.into(),
        };
        let all = [
            person("919876543210@s.whatsapp.net", "Éva"),
            person("447700900123@s.whatsapp.net", "Room 9"),
            person("98765@lid", "Hidden"),
        ];
        let names = |typed: &str| -> Vec<String> {
            matching(&all, typed).into_iter().map(|c| c.name).collect()
        };
        assert_eq!(names("").len(), 3);
        assert_eq!(names("éV"), ["Éva"]);
        assert_eq!(names("+91 98765-43210"), ["Éva"]);
        assert_eq!(names("room 9"), ["Room 9"]);
        // A hidden number is never matched by its private id.
        assert_eq!(names("98765"), ["Éva"]);
        assert!(names("nobody").is_empty());
    }
}
