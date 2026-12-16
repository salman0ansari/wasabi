//! Local-only chat state. IDs and messages are scoped to one Studio profile,
//! with no transport or account handles in the model.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Message {
    pub id: u64,
    pub author: String,
    pub text: String,
    pub mine: bool,
    pub day: String,
    pub time: String,
    // Exact SQLite value, not part of the JSON preview's snapshot.
    #[serde(skip)]
    pub(crate) created_ms: Option<i64>,
    // SQLite provenance is never persisted to or loaded from a JSON snapshot.
    #[serde(skip)]
    pub(crate) forwarded_locally: bool,
    pub starred: bool,
    pub edited: bool,
    pub reaction: Option<String>,
    #[serde(skip)]
    pub(crate) linked_quote: Option<String>,
    #[serde(skip)]
    pub(crate) linked_group_reply: bool,
    #[cfg(target_os = "linux")]
    #[serde(skip)]
    pub(crate) linked_poll: Option<wasabi_backend::whatsapp_text::polls::Definition>,
    #[serde(skip)]
    pub(crate) linked_reactions: [u32; 7],
    #[serde(skip)]
    pub(crate) edited_on_whatsapp: bool,
    #[serde(skip)]
    pub(crate) revoked_on_whatsapp: bool,
    pub reply_to: Option<u64>,
}

impl Message {
    pub(crate) fn is_linked_poll(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            self.linked_poll.is_some() && !self.revoked_on_whatsapp
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Chat {
    pub id: u64,
    pub name: String,
    pub initials: String,
    pub about: String,
    pub unread: usize,
    pub group: bool,
    pub pinned: bool,
    pub muted: bool,
    pub messages: Vec<Message>,
    pub draft: String,
    pub reply_to: Option<u64>,
}

#[derive(Debug)]
pub struct Model {
    pub dark: bool,
    pub active: u64,
    pub query: String,
    pub chats: Vec<Chat>,
    pub jump_to: Option<u64>,
    next_id: u64,
}

impl Model {
    #[cfg(target_os = "linux")]
    pub(crate) fn empty_workspace() -> Self {
        Self {
            dark: false,
            active: 0,
            query: String::new(),
            chats: Vec::new(),
            jump_to: None,
            next_id: 1,
        }
    }

    pub(crate) fn active_chat(&self) -> Option<&Chat> {
        if self.active == 0 {
            return None;
        }
        self.chats.iter().find(|chat| chat.id == self.active)
    }

    /// Existing previews retain their raw snapshot ID ABI; no workspace
    /// caller should interpret the unselected placeholder as a valid ID.
    pub(crate) fn active_id(&self) -> Option<u64> {
        self.active_chat().map(|chat| chat.id)
    }

    // Called only after the profile decoder validates IDs and references.
    pub(crate) fn from_local_state(
        dark: bool,
        active: u64,
        next_id: u64,
        chats: Vec<Chat>,
    ) -> Self {
        Self {
            dark,
            active,
            next_id,
            chats,
            query: String::new(),
            jump_to: None,
        }
    }

    pub(crate) fn next_id(&self) -> u64 {
        self.next_id
    }

    pub fn selected(&self) -> &Chat {
        self.active_chat().expect("selected chat must exist")
    }

    pub fn selected_mut(&mut self) -> &mut Chat {
        self.chats
            .iter_mut()
            .find(|chat| chat.id == self.active)
            .expect("selected chat must exist")
    }

    pub fn select(&mut self, id: u64) {
        if let Some(chat) = self.chats.iter_mut().find(|chat| chat.id == id) {
            chat.unread = 0;
            self.active = id;
            self.jump_to = None;
        }
    }

    pub fn reply(&mut self, id: u64) {
        let chat = self.selected_mut();
        if chat.messages.iter().any(|message| message.id == id) {
            chat.reply_to = Some(id);
        }
    }

    pub fn cancel_reply(&mut self) {
        self.selected_mut().reply_to = None;
    }

    pub fn react(&mut self, id: u64, emoji: &str) {
        if let Some(message) = self.message_mut(id) {
            message.reaction =
                if emoji.trim().is_empty() || message.reaction.as_deref() == Some(emoji) {
                    None
                } else {
                    Some(emoji.into())
                };
        }
    }

    pub fn star(&mut self, id: u64) {
        if let Some(message) = self.message_mut(id) {
            message.starred = !message.starred;
        }
    }

    pub fn edit_message(&mut self, id: u64, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() {
            return false;
        }
        let Some(message) = self.message_mut(id).filter(|m| m.mine && m.text != text) else {
            return false;
        };
        message.text = text.to_owned();
        message.edited = true;
        true
    }

    pub fn delete_message(&mut self, id: u64) -> bool {
        let chat = self.selected_mut();
        let Some(index) = chat.messages.iter().position(|m| m.id == id && m.mine) else {
            return false;
        };
        chat.messages.remove(index);
        for message in &mut chat.messages {
            if message.reply_to == Some(id) {
                message.reply_to = None;
            }
        }
        if chat.reply_to == Some(id) {
            chat.reply_to = None;
        }
        if self.jump_to == Some(id) {
            self.jump_to = None;
        }
        true
    }

    fn message_mut(&mut self, id: u64) -> Option<&mut Message> {
        self.selected_mut()
            .messages
            .iter_mut()
            .find(|message| message.id == id)
    }

    /// Commit only to the open conversation. There is deliberately no
    /// delivery state or remote confirmation in the local preview.
    pub fn send(&mut self) -> bool {
        let text = self.selected().draft.trim().to_owned();
        if text.is_empty() {
            return false;
        }
        let id = self.next_id;
        let Some(next_id) = id.checked_add(1) else {
            return false;
        };
        self.next_id = next_id;
        let chat = self.selected_mut();
        chat.draft.clear();
        let reply_to = chat
            .reply_to
            .take()
            .filter(|id| chat.messages.iter().any(|row| row.id == *id));
        chat.messages.push(Message {
            id,
            author: "You".into(),
            text,
            mine: true,
            day: "Today".into(),
            time: "Now".into(),
            created_ms: None,
            forwarded_locally: false,
            starred: false,
            edited: false,
            reaction: None,
            linked_quote: None,
            linked_group_reply: false,
            #[cfg(target_os = "linux")]
            linked_poll: None,
            linked_reactions: [0; 7],
            edited_on_whatsapp: false,
            revoked_on_whatsapp: false,
            reply_to,
        });
        // Keep any pinned rows first and retain the relative order of other
        // chats. A new local message brings the conversation to the top of
        // the unpinned section without invalidating ID-based selection.
        if !chat.pinned {
            let from = self.chats.iter().position(|c| c.id == self.active).unwrap();
            let to = self.chats.iter().position(|c| !c.pinned).unwrap();
            self.chats[to..=from].rotate_right(1);
        }
        self.jump_to = Some(id);
        true
    }
}

impl Default for Model {
    fn default() -> Self {
        let mut next_id = 1;
        let mut chat = |id,
                        name: &str,
                        initials: &str,
                        about: &str,
                        group,
                        unread,
                        rows: &[(&str, &str, &str, &str)]| {
            let messages = rows
                .iter()
                .map(|&(author, day, time, text)| {
                    let id = next_id;
                    next_id += 1;
                    Message {
                        id,
                        author: author.into(),
                        text: text.into(),
                        mine: author == "You",
                        day: day.into(),
                        time: time.into(),
                        created_ms: None,
                        forwarded_locally: false,
                        reaction: None,
                        linked_quote: None,
                        linked_group_reply: false,
                        #[cfg(target_os = "linux")]
                        linked_poll: None,
                        linked_reactions: [0; 7],
                        edited_on_whatsapp: false,
                        revoked_on_whatsapp: false,
                        starred: false,
                        edited: false,
                        reply_to: None,
                    }
                })
                .collect();
            Chat {
                id,
                name: name.into(),
                initials: initials.into(),
                about: about.into(),
                group,
                unread,
                pinned: id == 1,
                muted: id == 5,
                messages,
                draft: String::new(),
                reply_to: None,
            }
        };
        let mut chats = vec![
            chat(
                1,
                "Mira Kapoor",
                "MK",
                "Out with my camera",
                false,
                0,
                &[
                    (
                        "Mira",
                        "Yesterday",
                        "18:12",
                        "Still on for a photo walk tomorrow?",
                    ),
                    (
                        "You",
                        "Yesterday",
                        "18:15",
                        "Absolutely. The light should be lovely around five.",
                    ),
                    (
                        "Mira",
                        "Today",
                        "10:18",
                        "Found a little bookshop near the river. Want to start there?",
                    ),
                    (
                        "You",
                        "Today",
                        "10:20",
                        "Yes! Is it the one with the blue door?",
                    ),
                    (
                        "Mira",
                        "Today",
                        "10:21",
                        "That's the one. They have a rooftop café, too.",
                    ),
                    (
                        "You",
                        "Today",
                        "10:24",
                        "Perfect. I'll bring the film camera.",
                    ),
                    ("Mira", "Today", "10:26", "Meet you outside at 4:30 then?"),
                ],
            ),
            chat(
                2,
                "Weekend Club",
                "WC",
                "Ari, Dev, Nina and you",
                true,
                3,
                &[
                    ("You", "Yesterday", "19:38", "Any votes for Saturday?"),
                    (
                        "Ari",
                        "Today",
                        "10:11",
                        "I found a spot with picnic tables.",
                    ),
                    ("Dev", "Today", "10:16", "I can bring sandwiches."),
                    ("Nina", "Today", "10:23", "Let's meet by the lake."),
                ],
            ),
            chat(
                3,
                "Noah Reed",
                "NR",
                "Always up for a ride",
                false,
                0,
                &[
                    ("Noah", "Today", "09:25", "How was the new cycling trail?"),
                    (
                        "You",
                        "Today",
                        "10:08",
                        "Quiet, mostly flat. A good one for Sundays.",
                    ),
                ],
            ),
            chat(
                4,
                "Zoya Malik",
                "ZM",
                "Making things by hand",
                false,
                1,
                &[
                    (
                        "You",
                        "Yesterday",
                        "17:24",
                        "Did the ceramic pieces survive the kiln?",
                    ),
                    (
                        "Zoya",
                        "Today",
                        "09:41",
                        "The blue glaze came out beautifully!",
                    ),
                ],
            ),
            chat(
                5,
                "Studio Notes",
                "SN",
                "Jia, Leo and you",
                true,
                0,
                &[
                    (
                        "Jia",
                        "Today",
                        "09:12",
                        "The printer sent two paper samples.",
                    ),
                    ("Leo", "Today", "09:17", "I like the textured one."),
                ],
            ),
            chat(
                6,
                "Ishaan Das",
                "ID",
                "Tea first",
                false,
                0,
                &[
                    (
                        "Ishaan",
                        "Yesterday",
                        "20:31",
                        "Could you send the playlist from Friday?",
                    ),
                    ("You", "Yesterday", "20:39", "I'll bring it to rehearsal."),
                ],
            ),
            chat(
                7,
                "Book Circle",
                "BC",
                "June, Mina, Omar and you",
                true,
                2,
                &[
                    (
                        "June",
                        "Yesterday",
                        "17:08",
                        "How about a short story collection next?",
                    ),
                    (
                        "Omar",
                        "Yesterday",
                        "17:12",
                        "I've got two recommendations.",
                    ),
                ],
            ),
            chat(
                8,
                "Aya Lin",
                "AL",
                "Learning to cook",
                false,
                0,
                &[
                    ("Aya", "Yesterday", "14:08", "Do I toast the spices first?"),
                    ("You", "Yesterday", "14:09", "Yes, just for a minute."),
                ],
            ),
            chat(
                9,
                "Rafi Khan",
                "RK",
                "Sketching the city",
                false,
                0,
                &[(
                    "Rafi",
                    "Yesterday",
                    "12:04",
                    "The exhibition opens on Friday.",
                )],
            ),
            chat(
                10,
                "Sofia Bell",
                "SB",
                "One more chapter",
                false,
                0,
                &[(
                    "Sofia",
                    "Yesterday",
                    "09:42",
                    "The book arrived. Thank you!",
                )],
            ),
        ];
        let first = &mut chats[0].messages;
        first[1].reaction = Some("❤️".into());
        first[2].starred = true;
        first[3].reply_to = Some(first[2].id);
        Self {
            dark: false,
            active: 1,
            query: String::new(),
            chats,
            jump_to: None,
            next_id,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn identity_and_reply_references_are_scoped_and_stable() {
        let model = Model::default();
        let mut chat_ids = HashSet::new();
        let mut ids = HashSet::new();
        for chat in &model.chats {
            assert!(chat_ids.insert(chat.id));
            for (i, message) in chat.messages.iter().enumerate() {
                assert!(ids.insert(message.id));
                assert!(
                    message
                        .reply_to
                        .is_none_or(|id| chat.messages[..i].iter().any(|m| m.id == id))
                );
            }
        }
        assert!(ids.iter().all(|&id| id < model.next_id));
    }

    #[test]
    fn switching_chats_preserves_drafts_and_quotes_but_not_scroll_targets() {
        let mut m = Model::default();
        m.reply(1);
        m.selected_mut().draft = "draft".into();
        m.jump_to = Some(5);
        m.select(2);
        assert_eq!(m.selected().unread, 0);
        assert_eq!(m.jump_to, None);
        assert_eq!(m.selected().draft, "");
        m.reply(1);
        assert_eq!(m.selected().reply_to, None);
        m.cancel_reply();
        m.select(999);
        assert_eq!(m.active, 2);
        m.select(1);
        assert_eq!(m.selected().draft, "draft");
        assert_eq!(m.selected().reply_to, Some(1));
    }

    #[test]
    fn commit_is_local_and_empty_input_does_not_discard_quotes() {
        let mut m = Model::default();
        m.select(4);
        let original = m.selected().messages[0].id;
        m.reply(original);
        m.selected_mut().draft = " \n\t ".into();
        let before = m.selected().clone();
        assert!(!m.send());
        assert_eq!(m.selected(), &before);
        m.selected_mut().draft = "  first\nsecond  ".into();
        assert!(m.send());
        assert!(m.selected().draft.is_empty());
        assert_eq!(m.selected().reply_to, None);
        assert_eq!(m.chats[0].id, 1);
        assert_eq!(m.chats[1].id, 4);
        let last = m.selected().messages.last().unwrap();
        assert_eq!(last.text, "first\nsecond");
        assert!(last.mine);
        assert_eq!(last.reply_to, Some(original));
        assert_eq!(m.jump_to, Some(last.id));
        assert!(!m.send());
    }

    #[test]
    fn actions_only_change_the_addressed_message_in_the_active_chat() {
        let mut m = Model::default();
        let original = m.chats[0].clone();
        m.select(2);
        m.react(1, "👍");
        m.star(1);
        m.select(1);
        assert_eq!(m.selected(), &original);
        m.star(1);
        m.react(1, "👍");
        assert!(m.selected().messages[0].starred);
        assert_eq!(m.selected().messages[0].reaction.as_deref(), Some("👍"));
        m.star(1);
        m.react(1, "👍");
        assert_eq!(m.selected(), &original);
    }

    #[test]
    fn only_current_chat_outgoing_messages_can_be_edited_or_removed() {
        let mut m = Model::default();
        let incoming = m
            .selected()
            .messages
            .iter()
            .find(|msg| !msg.mine)
            .unwrap()
            .id;
        let own = m
            .selected()
            .messages
            .iter()
            .find(|msg| msg.mine)
            .unwrap()
            .id;
        assert!(!m.edit_message(incoming, "wrong author"));
        assert!(!m.delete_message(incoming));
        assert!(!m.edit_message(own, "  "));
        assert!(!m.edit_message(99999, "doesn't exist"));
        m.select(2);
        assert!(!m.edit_message(own, "wrong chat"));
        assert!(!m.delete_message(own));
        m.select(1);
        assert!(m.edit_message(own, "  Better wording 🔆 "));
        assert!(!m.edit_message(own, "Better wording 🔆"));
        let edited = m
            .selected()
            .messages
            .iter()
            .find(|msg| msg.id == own)
            .unwrap();
        assert_eq!(edited.text, "Better wording 🔆");
        assert!(edited.edited);
        m.reply(own);
        m.selected_mut().draft = "a reply".into();
        assert!(m.send());
        let reply_id = m.selected().messages.last().unwrap().id;
        m.reply(own);
        m.selected_mut().draft = "unsubmitted reply".into();
        m.jump_to = Some(own);
        assert!(m.delete_message(own));
        assert!(!m.delete_message(own));
        assert_eq!(m.selected().draft, "unsubmitted reply");
        assert_eq!(m.selected().reply_to, None);
        assert_eq!(m.selected().messages.last().unwrap().reply_to, None);
        assert_eq!(m.jump_to, None);
        assert!(m.send());
        assert_eq!(m.selected().messages.last().unwrap().id, reply_id + 1);
    }

    #[test]
    fn identifier_exhaustion_keeps_the_unsent_text() {
        let mut m = Model {
            next_id: u64::MAX,
            ..Model::default()
        };
        m.selected_mut().draft = "not silently lost".into();
        assert!(!m.send());
        assert_eq!(m.selected().draft, "not silently lost");
    }
}
