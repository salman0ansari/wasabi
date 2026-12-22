//! Who sees what, read from WhatsApp each time the page opens. Nothing is
//! assumed: what couldn't be read says so.

use std::collections::HashSet;

use rune::{El, Tx, col, row, text};

use super::prefs::{Confirm, Load, fixed_radio, radio, switch, two_lines};
use super::rt::{BODY, When, color, list_row, pill_button};
use super::updates::heading;
use super::{Wasabi, muted, theme};
use crate::wa::account::{Blocked, Item, Privacy, Request, Who};

/// The default disappearing-message timers WhatsApp offers, in seconds.
const TIMERS: [(u32, &str); 4] = [
    (0, "Off"),
    (86_400, "24 hours"),
    (604_800, "7 days"),
    (7_776_000, "90 days"),
];

/// A page reached from the Privacy list.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Choosing {
    Item(Item),
    Timer,
    Blocked,
}

/// Something being saved, so it isn't changed twice at once.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Saving {
    Item(Item),
    Timer,
    Unblock(String),
}

#[derive(Default)]
pub(super) struct State {
    data: Load<Privacy>,
    pub choosing: Option<Choosing>,
    saving: HashSet<Saving>,
    problem: Option<String>,
}

pub(super) fn title(page: Choosing) -> &'static str {
    match page {
        Choosing::Item(item) => name(item),
        Choosing::Timer => "Default message timer",
        Choosing::Blocked => "Blocked contacts",
    }
}

fn name(item: Item) -> &'static str {
    match item {
        Item::LastSeen => "Last seen",
        Item::Online => "Online",
        Item::Photo => "Profile photo",
        Item::About => "About",
        Item::Groups => "Groups",
        Item::ReadReceipts => "Read receipts",
        Item::Calls => "Calls",
        Item::BlockUnknown => "Block unknown account messages",
    }
}

fn question(item: Item) -> &'static str {
    match item {
        Item::LastSeen => "Who can see when you were last online",
        Item::Online => "Who can see when you're online",
        Item::Photo => "Who can see your profile photo",
        Item::About => "Who can see your About",
        Item::Groups => "Who can add you to groups",
        Item::Calls => "Who can call me",
        Item::ReadReceipts | Item::BlockUnknown => "",
    }
}

fn choice(who: Who) -> &'static str {
    match who {
        Who::Everyone => "Everyone",
        Who::Contacts => "My contacts",
        Who::Except => "My contacts except…",
        Who::Nobody => "Nobody",
        Who::SameAsLastSeen => "Same as last seen",
        Who::Known => "People you know",
        Who::On => "On",
        Who::Off => "Off",
    }
}

fn timer(secs: u32) -> String {
    TIMERS
        .iter()
        .find(|(s, _)| *s == secs)
        .map_or_else(|| format!("{} days", secs / 86_400), |(_, l)| (*l).into())
}

fn key(item: Item) -> String {
    format!("privacy-{item:?}")
}

impl Wasabi {
    pub(super) fn load_privacy(&mut self) {
        // An answer from before a change would put the old value back.
        if !self.prefs.privacy.saving.is_empty() {
            return;
        }
        self.prefs.privacy.problem = None;
        self.prefs.privacy.data = Load::Loading;
        self.ask_account(Request::Privacy, |this, answer, _tx| {
            this.prefs.privacy.data = match answer {
                Ok(privacy) => Load::Ready(privacy),
                Err(e) => Load::Failed(e),
            };
        });
    }

    fn privacy_data(&mut self) -> Option<&mut Privacy> {
        match &mut self.prefs.privacy.data {
            Load::Ready(data) => Some(data),
            _ => None,
        }
    }

    /// Show the new choice at once, and put the old one back if it isn't taken.
    fn set_privacy(&mut self, item: Item, who: Who) {
        let Some(data) = self.privacy_data() else {
            return;
        };
        let old = data.values.get(&item).copied();
        if old == Some(who) || !self.prefs.privacy.saving.insert(Saving::Item(item)) {
            return;
        }
        self.prefs.privacy.problem = None;
        if let Some(data) = self.privacy_data() {
            data.values.insert(item, who);
        }
        self.ask_account(
            move |reply| Request::SetPrivacy(item, who, reply),
            move |this, answer, _tx| {
                this.prefs.privacy.saving.remove(&Saving::Item(item));
                let Err(e) = answer else { return };
                if let Some(data) = this.privacy_data() {
                    match old {
                        Some(old) => data.values.insert(item, old),
                        None => data.values.remove(&item),
                    };
                }
                this.prefs.privacy.problem = Some(format!("{} wasn't changed. {e}", name(item)));
            },
        );
    }

    fn set_timer(&mut self, secs: u32) {
        let Some(old) = self.privacy_data().map(|d| d.timer) else {
            return;
        };
        if old == Some(secs) || !self.prefs.privacy.saving.insert(Saving::Timer) {
            return;
        }
        self.prefs.privacy.problem = None;
        if let Some(data) = self.privacy_data() {
            data.timer = Some(secs);
        }
        self.ask_account(
            move |reply| Request::SetTimer(secs, reply),
            move |this, answer, _tx| {
                this.prefs.privacy.saving.remove(&Saving::Timer);
                let Err(e) = answer else { return };
                if let Some(data) = this.privacy_data() {
                    data.timer = old;
                }
                this.prefs.privacy.problem = Some(format!("The timer wasn't changed. {e}"));
            },
        );
    }

    fn unblock(&mut self, jid: String) {
        self.prefs.confirm = None;
        self.prefs.privacy.problem = None;
        if !self
            .prefs
            .privacy
            .saving
            .insert(Saving::Unblock(jid.clone()))
        {
            return;
        }
        let sent = jid.clone();
        self.ask_account(
            move |reply| Request::Unblock(sent, reply),
            move |this, answer, _tx| {
                this.prefs
                    .privacy
                    .saving
                    .remove(&Saving::Unblock(jid.clone()));
                match answer {
                    Ok(()) => {
                        if let Some(list) = this.privacy_data().and_then(|d| d.blocked.as_mut()) {
                            list.retain(|b| b.jid != jid);
                        }
                    }
                    Err(e) => {
                        this.prefs.privacy.problem = Some(format!("Couldn't unblock. {e}"));
                    }
                }
            },
        );
    }

    pub(super) fn privacy_page(&self) -> El {
        let state = &self.prefs.privacy;
        let page = col().when_some(state.problem.clone(), |d, problem| {
            d.child(
                col().px(20.).py(8.).child(
                    text(problem)
                        .font(BODY)
                        .color(color(theme::danger()))
                        .wrap(),
                ),
            )
        });
        match &state.data {
            Load::Ready(data) => page.child(match state.choosing {
                None => self.privacy_list(data),
                Some(Choosing::Item(item)) => item_choices(item, data.values.get(&item).copied()),
                Some(Choosing::Timer) => timer_choices(data.timer),
                Some(Choosing::Blocked) => self.blocked_list(data.blocked.as_deref()),
            }),
            Load::Failed(e) => page.child(
                col()
                    .px(20.)
                    .py(8.)
                    .gap(12.)
                    .child(two_lines("Couldn't load", e.clone()))
                    .child(
                        row().child(
                            pill_button("privacy-retry", "Retry", None)
                                .on_press(|s: &mut Wasabi| s.load_privacy()),
                        ),
                    ),
            ),
            _ => page.child(super::rt::loading()),
        }
    }

    fn privacy_list(&self, data: &Privacy) -> El {
        let value = |item: Item| data.values.get(&item).map_or("Unknown", |w| choice(*w));
        let item = |item: Item| {
            opens(
                key(item),
                name(item),
                value(item).into(),
                Choosing::Item(item),
            )
        };
        let receipts = data.values.get(&Item::ReadReceipts).copied();
        let status = data.status.clone().unwrap_or_else(|| "Unknown".to_owned());
        let blocked = match data.blocked.as_ref().map(Vec::len) {
            None => "Couldn't load".to_owned(),
            Some(0) => "None".to_owned(),
            Some(1) => "1 contact".to_owned(),
            Some(n) => format!("{n} contacts"),
        };
        col()
            .child(heading("Who can see my personal info"))
            .child(
                col()
                    .px(10.)
                    .child(item(Item::LastSeen))
                    .child(item(Item::Online))
                    .child(item(Item::Photo))
                    .child(item(Item::About))
                    .child(row().px(10.).py(10.).child(two_lines(
                        "Status",
                        format!("{status}. Change this on your phone."),
                    ))),
            )
            .child(heading("Messages"))
            .child(
                row()
                    .px(20.)
                    .py(10.)
                    .gap(16.)
                    .center_y()
                    .child(two_lines(
                        "Read receipts",
                        match receipts {
                            Some(Who::Everyone) => "On",
                            Some(_) => "Off: you won't see others' either",
                            None => "Unknown",
                        },
                    ))
                    // With no answer there is nothing to switch from.
                    .when_some(receipts, |d, now| {
                        let on = now == Who::Everyone;
                        d.child(switch("read-receipts", "Read receipts", on).on_press(
                            move |s: &mut Wasabi| {
                                let to = if on { Who::Nobody } else { Who::Everyone };
                                s.set_privacy(Item::ReadReceipts, to);
                            },
                        ))
                    }),
            )
            .child(
                col()
                    .px(10.)
                    .child(opens(
                        "privacy-timer".into(),
                        "Default message timer",
                        data.timer.map_or_else(|| "Couldn't load".into(), timer),
                        Choosing::Timer,
                    ))
                    .child(item(Item::Groups))
                    .child(item(Item::Calls))
                    .child(opens(
                        "privacy-blocked".into(),
                        "Blocked contacts",
                        blocked,
                        Choosing::Blocked,
                    )),
            )
            .child(heading("Advanced"))
            .child(self.block_unknown(data.values.get(&Item::BlockUnknown).copied()))
    }

    fn block_unknown(&self, now: Option<Who>) -> El {
        let line = row().px(20.).py(10.).gap(16.).center_y().child(two_lines(
            name(Item::BlockUnknown),
            "Blocks messages from unknown accounts if they send too many.",
        ));
        // With no answer there is nothing to switch from.
        let Some(now) = now else {
            return line.child(muted("Unknown"));
        };
        let on = now == Who::On;
        line.child(
            switch("block-unknown", name(Item::BlockUnknown), on).on_press(
                move |s: &mut Wasabi| {
                    let to = if on { Who::Off } else { Who::On };
                    s.set_privacy(Item::BlockUnknown, to);
                },
            ),
        )
    }

    fn blocked_list(&self, blocked: Option<&[Blocked]>) -> El {
        let Some(blocked) = blocked else {
            return col()
                .px(20.)
                .py(8.)
                .gap(12.)
                .child(two_lines(
                    "Couldn't load",
                    "The blocked list didn't arrive.",
                ))
                .child(
                    row().child(
                        pill_button("blocked-retry", "Retry", None)
                            .on_press(|s: &mut Wasabi| s.load_privacy()),
                    ),
                );
        };
        if blocked.is_empty() {
            return col()
                .px(20.)
                .py(8.)
                .child(muted("You haven't blocked anyone.").wrap());
        }
        col().children(blocked.iter().enumerate().map(|(i, b)| {
            let jid = b.jid.clone();
            let line = row().px(20.).py(8.).gap(12.).center_y();
            if self
                .prefs
                .privacy
                .saving
                .contains(&Saving::Unblock(jid.clone()))
            {
                return line.child(two_lines(b.name.clone(), "Unblocking…"));
            }
            if self.prefs.confirm == Some(Confirm::Unblock(jid.clone())) {
                return col()
                    .px(20.)
                    .py(8.)
                    .gap(8.)
                    .child(two_lines(
                        format!("Unblock {}?", b.name),
                        "They will be able to message and call you.",
                    ))
                    .child(
                        row()
                            .justify_end()
                            .gap(8.)
                            .child(
                                pill_button("unblock-cancel", "Cancel", None)
                                    .on_press(|s: &mut Wasabi| s.prefs.confirm = None),
                            )
                            .child(
                                pill_button("unblock-ok", "Unblock", Some(theme::accent()))
                                    .on_press(move |s: &mut Wasabi| s.unblock(jid.clone())),
                            ),
                    );
            }
            line.child(super::portrait::placeholder(&jid, &b.name, 40.))
                .child(two_lines(b.name.clone(), ""))
                .child(
                    pill_button("unblock", "Unblock", None)
                        .key(format!("unblock-{i}"))
                        .label(format!("Unblock {}", b.name))
                        .on_press(move |s: &mut Wasabi| {
                            s.prefs.confirm = Some(Confirm::Unblock(jid.clone()))
                        }),
                )
        }))
    }
}

/// A row showing its current value, opening the page to change it.
fn opens(key: String, title: &'static str, value: String, page: Choosing) -> El {
    list_row()
        .key(key)
        .py(10.)
        .label(format!("{title}: {value}"))
        .hover_fill(color(theme::raised()))
        .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
            s.prefs.privacy.choosing = Some(page);
            s.prefs.confirm = None;
            tx.blur();
        })
        .child(two_lines(title, value))
}

fn item_choices(item: Item, now: Option<Who>) -> El {
    col()
        .child(col().px(20.).py(8.).child(muted(question(item)).wrap()))
        .child(col().px(10.).children(item.choices().iter().map(|&who| {
            let on = now == Some(who);
            if who == Who::Except {
                return fixed_radio(choice(who), on, "Edit this list on your phone");
            }
            radio(format!("{}-{who:?}", key(item)), choice(who), on)
                .on_press(move |s: &mut Wasabi| s.set_privacy(item, who))
        })))
}

fn timer_choices(now: Option<u32>) -> El {
    col()
        .child(
            col()
                .px(20.)
                .py(8.)
                .child(muted("New chats start with disappearing messages set to this.").wrap()),
        )
        .child(col().px(10.).children(TIMERS.map(|(secs, label)| {
            radio(format!("timer-{secs}"), label, now == Some(secs))
                .on_press(move |s: &mut Wasabi| s.set_timer(secs))
        })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timers_read_as_their_length() {
        assert_eq!(timer(0), "Off");
        assert_eq!(timer(604_800), "7 days");
        // One set elsewhere that wasabi doesn't offer.
        assert_eq!(timer(2_592_000), "30 days");
    }
}
