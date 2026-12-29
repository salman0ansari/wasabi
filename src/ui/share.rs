//! Picking contacts to share with a chat. Nothing is sent until Send.
use super::rt::pill_button;
use super::*;
use crate::store::Member;

/// How many matches are listed at once.
const LISTED: usize = 100;

pub(super) struct Sharing {
    /// The chat they go to: the one open when this began.
    chat: String,
    /// Everyone who has a number to share, by name. `None` while loading.
    people: Option<Vec<Member>>,
    /// Who's ticked, in the order they were.
    picked: Vec<Member>,
}

impl Sharing {
    /// Those ticked come first, so they stay in sight, then the matches.
    pub(super) fn choices(&self, query: &str) -> Vec<Choice> {
        let people = self.people.as_deref().unwrap_or_default();
        let ticked = self.picked.iter().filter(|_| query.is_empty()).cloned();
        let rest = new_chat::matching(people, query)
            .into_iter()
            .filter(|p| !query.is_empty() || !self.has(&p.jid));
        ticked
            .chain(rest)
            .take(LISTED.max(self.picked.len()))
            .map(|p| Choice::Chat {
                jid: p.jid,
                name: p.name,
            })
            .collect()
    }

    pub(super) fn toggle(&mut self, jid: &str) {
        if self.has(jid) {
            self.picked.retain(|p| p.jid != jid);
        } else if let Some(person) = self.people.iter().flatten().find(|p| p.jid == jid) {
            self.picked.push(person.clone());
        }
    }

    fn has(&self, jid: &str) -> bool {
        self.picked.iter().any(|p| p.jid == jid)
    }
}

impl Wasabi {
    pub(super) fn start_sharing(&mut self, tx: &mut Tx) {
        let Some(chat) = self.selected.clone() else {
            return;
        };
        let sharing = Sharing {
            chat,
            people: None,
            picked: Vec::new(),
        };
        self.open_picker(PickerMode::Contacts(sharing), tx);
        let paths = self.paths.clone();
        self.work(
            move || read(&paths, |s| s.saved_contacts(20_000)),
            |this, people, _tx| {
                let Some(PickerMode::Contacts(sharing)) = &mut this.picker.mode else {
                    return;
                };
                match people {
                    Ok(mut people) => {
                        people.retain(|p| p.jid.ends_with("@s.whatsapp.net"));
                        sharing.people = Some(people);
                    }
                    Err(e) => {
                        log::warn!("could not read contacts: {e:#}");
                        this.picker.mode = None;
                        this.problem = Some("Couldn't read your contacts. Try again.".into());
                    }
                }
            },
        )
        .detach();
    }

    /// Whether this person is ticked to be shared.
    pub(super) fn sharing_has(&self, jid: &str) -> bool {
        matches!(&self.picker.mode, Some(PickerMode::Contacts(s)) if s.has(jid))
    }

    fn share_picked(&mut self, tx: &mut Tx) {
        let Some(PickerMode::Contacts(sharing)) = self.picker.mode.take() else {
            return;
        };
        if !sharing.picked.is_empty() {
            let _ = self.commands.send(Command::SendContacts {
                chat: sharing.chat,
                people: sharing.picked,
            });
        }
        self.focus_main(tx);
    }

    /// Under the list: who it goes to, and the button that sends.
    pub(super) fn share_footer(&self) -> Option<El> {
        let Some(PickerMode::Contacts(sharing)) = &self.picker.mode else {
            return None;
        };
        let to = self
            .chats
            .iter()
            .find(|c| c.jid == sharing.chat)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| crate::store::display_jid(&sharing.chat));
        let line = match (&sharing.people, sharing.picked.len()) {
            (None, _) => "Loading your contacts…".to_owned(),
            (Some(p), _) if p.is_empty() => "No saved contacts yet".to_owned(),
            (_, 0) => format!("Pick who to share with {to}"),
            (_, 1) => format!("1 contact, to {to}"),
            (_, n) => format!("{n} contacts, to {to}"),
        };
        Some(
            row()
                .px(20.)
                .py(12.)
                .gap(12.)
                .center_y()
                .child(
                    text(line)
                        .font(BODY)
                        .color(color(theme::muted()))
                        .truncate()
                        .grow(1.)
                        .min_w(0.),
                )
                .when(!sharing.picked.is_empty(), |d| {
                    d.child(
                        pill_button("share-send", "Send", Some(theme::accent()))
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.share_picked(tx)),
                    )
                }),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(choices: Vec<Choice>) -> Vec<String> {
        choices
            .into_iter()
            .filter_map(|c| match c {
                Choice::Chat { name, .. } => Some(name),
                Choice::Command(..) => None,
            })
            .collect()
    }

    #[test]
    fn ticked_people_stay_in_sight_and_go_once() {
        let person = |n: usize, name: &str| Member {
            jid: format!("1555010{n}@s.whatsapp.net"),
            name: name.into(),
        };
        let mut s = Sharing {
            chat: "1@s.whatsapp.net".into(),
            people: Some(vec![
                person(0, "Asha"),
                person(1, "Meera"),
                person(2, "Ravi"),
            ]),
            picked: Vec::new(),
        };
        s.toggle("15550102@s.whatsapp.net");
        assert_eq!(names(s.choices("")), ["Ravi", "Asha", "Meera"]);
        assert_eq!(names(s.choices("ra")), ["Meera", "Ravi"]);
        assert_eq!(names(s.choices("0100")), ["Asha"]);
        s.toggle("15550102@s.whatsapp.net");
        assert!(s.picked.is_empty());
        // Someone who isn't listed can't be ticked.
        s.toggle("nobody@lid");
        assert!(s.picked.is_empty());
    }
}
