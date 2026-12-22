//! Shared contacts as WhatsApp shows them: who it is, then buttons to
//! message them or copy the number. Several open as a list. Nothing is sent.
use std::time::Duration;

use rune::Transition;

use super::*;
use crate::model::{Phone, SharedContact};
use crate::wa::contact_summary;

#[derive(Default)]
pub(super) struct State {
    dialog: Option<Dialog>,
    /// The number that was just copied: message row and number.
    copied: Option<(i64, String)>,
}

/// An open list of the contacts in one message.
struct Dialog {
    row: i64,
    chat: String,
    contacts: Vec<SharedContact>,
}

impl State {
    pub(super) fn open(&self) -> bool {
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

/// The contacts to draw, unless a plugin replaced what the message says.
pub(super) fn contacts(m: &Message) -> Option<&[SharedContact]> {
    let replaced = m.plugin.as_ref().is_some_and(|p| p.replaced.is_some());
    (!replaced && !m.details.contacts.is_empty()).then_some(&m.details.contacts)
}

/// The chat address of someone whose card says they're on WhatsApp.
fn address(phone: &Phone) -> Option<String> {
    Some(format!("{}@s.whatsapp.net", phone.waid.as_ref()?))
}

fn numbers(c: &SharedContact) -> String {
    let all: Vec<&str> = c.phones.iter().map(|p| p.number.as_str()).collect();
    all.join(" · ")
}

impl Wasabi {
    fn face(&self, c: &SharedContact, size: f32) -> El {
        match c.phones.iter().find_map(address) {
            Some(jid) => self.portrait(&jid, &c.name, size),
            None => super::thread::avatar_size(&c.name, size),
        }
    }

    /// Who was sent, inside the bubble.
    pub(super) fn contact_card(&self, m: &Message) -> Option<El> {
        let all = contacts(m)?;
        let first = all.first()?;
        let title = contact_summary(all)?;
        let detail = match all {
            [one] => numbers(one),
            _ => format!("{} contacts", all.len()),
        };
        Some(
            row()
                .min_w(248.)
                .gap(10.)
                .py(4.)
                .center_y()
                .child(self.face(first, 48.))
                .child(
                    col()
                        .grow(1.)
                        .min_w(0.)
                        .gap(2.)
                        .child(
                            text(title)
                                .font(style(14., 500.))
                                .color(color(theme::text()))
                                .wrap(),
                        )
                        .when(!detail.is_empty(), |d| {
                            d.child(text(detail).font(SMALL).color(color(theme::muted())).wrap())
                        }),
                ),
        )
    }

    /// The buttons under the card, edge to edge at the bubble's foot.
    pub(super) fn contact_buttons(&self, m: &Message) -> Option<El> {
        let all = contacts(m)?;
        let at = m.row;
        let lines = match all {
            // One person with one number is acted on right here.
            [one] if one.phones.len() < 2 => {
                let phone = one.phones.first()?;
                let message = address(phone).map(|jid| {
                    super::interactive::line(
                        format!("contact-message-{at}"),
                        "Message",
                        Some(Icon::MessageSquare),
                        true,
                    )
                    .on_press(move |s: &mut Wasabi| s.message_member(jid.clone()))
                });
                let number = phone.number.clone();
                let copied = self.copied_number(at, &number);
                let copy = super::interactive::line(
                    format!("contact-copy-{at}"),
                    if copied { "Copied" } else { "Copy number" },
                    Some(if copied { Icon::Check } else { Icon::Copy }),
                    true,
                )
                .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.copy_number(at, &number, tx));
                message.into_iter().chain([copy]).collect()
            }
            _ => {
                let (chat, all) = (m.chat_jid.clone(), all.to_vec());
                vec![
                    super::interactive::line(
                        format!("contact-all-{at}"),
                        "View all",
                        Some(Icon::Users),
                        true,
                    )
                    .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                        tx.blur();
                        s.shared.dialog = Some(Dialog {
                            row: at,
                            chat: chat.clone(),
                            contacts: all.clone(),
                        });
                    }),
                ]
            }
        };
        Some(col().ml(-9.).mr(-8.).mb(-7.).mt(4.).children(lines))
    }

    fn copied_number(&self, at: i64, number: &str) -> bool {
        self.shared
            .copied
            .as_ref()
            .is_some_and(|(row, n)| *row == at && n == number)
    }

    fn copy_number(&mut self, at: i64, number: &str, tx: &mut Tx) {
        tx.copy(number.to_owned());
        let copied = (at, number.to_owned());
        self.shared.copied = Some(copied.clone());
        self.after(Duration::from_millis(1500), move |s, _| {
            if s.shared.copied.as_ref() == Some(&copied) {
                s.shared.copied = None;
            }
        })
        .detach();
    }

    pub(super) fn close_contacts(&mut self, tx: &mut Tx) {
        self.shared.dialog = None;
        self.focus_main(tx);
    }

    fn number_line(&self, at: i64, key: &str, phone: &Phone) -> El {
        let button = |key: String, label: &str, name: Icon| {
            el().key(key)
                .size(32., 32.)
                .radius(16.)
                .center()
                .role("button")
                .label(label.to_owned())
                .focusable(true)
                .cursor(Cursor::Pointer)
                .hover_fill(color(theme::raised()))
                .child(icon(name, 18.).color(color(theme::accent())))
        };
        let number = phone.number.clone();
        let copied = self.copied_number(at, &number);
        row()
            .gap(4.)
            .center_y()
            .child(
                col().grow(1.).min_w(0.).child(
                    text(phone.number.clone())
                        .font(SMALL)
                        .color(color(theme::muted()))
                        .wrap(),
                ),
            )
            .child(
                button(
                    format!("contacts-copy-{key}"),
                    if copied { "Copied" } else { "Copy number" },
                    if copied { Icon::Check } else { Icon::Copy },
                )
                .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.copy_number(at, &number, tx)),
            )
            .children(address(phone).map(|jid| {
                button(
                    format!("contacts-message-{key}"),
                    "Message",
                    Icon::MessageSquare,
                )
                .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                    s.close_contacts(tx);
                    s.message_member(jid.clone());
                })
            }))
    }

    /// Everyone in the message, over everything else.
    pub(super) fn contacts_dialog_view(&self) -> Option<El> {
        let dialog = self.shared.dialog.as_ref()?;
        let (width, height) = self.window.get();
        let people = dialog.contacts.iter().enumerate().map(|(i, c)| {
            row()
                .px(16.)
                .py(8.)
                .gap(12.)
                .child(self.face(c, 40.))
                .child(
                    col()
                        .grow(1.)
                        .min_w(0.)
                        .child(
                            text(c.name.clone())
                                .font(style(14., 500.))
                                .color(color(theme::text()))
                                .wrap(),
                        )
                        .children(c.phones.iter().enumerate().map(|(p, phone)| {
                            self.number_line(dialog.row, &format!("{i}-{p}"), phone)
                        })),
                )
        });
        let title = match dialog.contacts.len() {
            1 => "Contact".to_owned(),
            n => format!("{n} contacts"),
        };
        let card = col()
            .key("contacts-card")
            .w((width - 32.).min(420.))
            .radius(16.)
            .shadow(10., 24., color(0).alpha(0.3))
            .fill(color(theme::panel()))
            .border(1., color(theme::border()))
            .role("dialog")
            .label(title.clone())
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
                        el().key("contacts-close")
                            .size(32., 32.)
                            .radius(16.)
                            .center()
                            .role("button")
                            .label("Close")
                            .focusable(true)
                            .cursor(Cursor::Pointer)
                            .hover_fill(color(theme::raised()))
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_contacts(tx))
                            .child(icon(Icon::X, 20.)),
                    )
                    .child(
                        text(title)
                            .font(style(16., 500.))
                            .color(color(theme::text())),
                    ),
            )
            .child(
                col()
                    .key("contacts-rows")
                    .max_h((height - 140.).max(120.))
                    .scroll(ScrollSpec::default())
                    .pb(8.)
                    .children(people),
            );
        Some(
            el().key("contacts-overlay")
                .size(width, height)
                .fill(color(0).alpha(0.6))
                .center()
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_contacts(tx))
                .on_escape(|s: &mut Wasabi, tx: &mut Tx| s.close_contacts(tx))
                .transition(Transition::opacity())
                .child(card),
        )
    }
}
