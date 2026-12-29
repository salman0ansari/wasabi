//! Mentioning group members while typing: "@" offers names, and on send
//! each picked "@Name" becomes the "@<number>" WhatsApp expects.
use super::*;
use crate::store::Member;

#[derive(Default)]
pub(super) struct Mentions {
    /// The group whose members are loaded.
    chat: Option<String>,
    members: Rc<Vec<Member>>,
    /// What follows the "@" being typed, lowercase.
    query: Option<String>,
    suggestions: Vec<Member>,
    /// Names picked in this message, with whom they stand for.
    picked: Vec<(String, String)>,
    /// We're an admin of this group, so can delete others' messages.
    admin: bool,
    includes_me: bool,
}

/// The most names offered at once.
const SHOWN: usize = 6;

impl Mentions {
    fn set_query(&mut self, query: Option<String>) {
        if self.query != query {
            self.query = query;
            self.rank();
        }
    }

    fn rank(&mut self) {
        self.suggestions = self
            .query
            .as_deref()
            .map(|q| self.matching(q))
            .unwrap_or_default();
    }

    /// Members matching a query, best first.
    fn matching(&self, query: &str) -> Vec<Member> {
        if query.is_empty() {
            return self.members.iter().take(SHOWN).cloned().collect();
        }
        let mut fuzzy = super::fuzzy::Fuzzy::new(query);
        let mut found: Vec<(u32, &Member)> = self
            .members
            .iter()
            .filter_map(|m| {
                // A typed number finds the member, after any name matches.
                let by_number = m.jid.starts_with(query).then_some(0);
                fuzzy.score(&m.name).or(by_number).map(|score| (score, m))
            })
            .collect();
        found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
        found
            .into_iter()
            .take(SHOWN)
            .map(|(_, m)| m.clone())
            .collect()
    }
}

impl Wasabi {
    /// A chat was opened: for a group, get its members.
    pub(super) fn mentions_open(&mut self, chat: &str) {
        self.mentions = Mentions::default();
        if !chat.ends_with("@g.us") {
            return;
        }
        self.mentions.chat = Some(chat.to_owned());
        let _ = self.commands.send(Command::LoadMembers {
            chat: chat.to_owned(),
        });
        self.load_members();
    }

    /// Data changed: re-read members if they may be wanted now.
    pub(super) fn mentions_refresh(&mut self) {
        if self.mentions.query.is_some() || self.mentions.members.is_empty() {
            self.load_members();
        }
    }

    /// Read the open group's members from the store.
    pub(super) fn load_members(&mut self) {
        let Some(chat) = self.mentions.chat.clone() else {
            return;
        };
        let paths = self.paths.clone();
        let wanted = chat.clone();
        self.reread(
            move || {
                read(&paths, |s| {
                    Ok((s.members(&wanted)?, s.own_group_role(&wanted)?))
                })
            },
            move |this, members, _tx| match members {
                Some((members, admin)) if this.mentions.chat.as_deref() == Some(chat.as_str()) => {
                    let now = &mut this.mentions;
                    let (includes_me, admin) = (admin.is_some(), admin.unwrap_or(false));
                    let changed = *now.members != members;
                    if changed {
                        now.members = Rc::new(members);
                        now.rank();
                    }
                    let role_changed = (now.includes_me, now.admin) != (includes_me, admin);
                    (now.includes_me, now.admin) = (includes_me, admin);
                    changed || role_changed
                }
                _ => false,
            },
        );
    }

    pub(super) fn member_line(&self) -> String {
        self.mentions
            .members
            .iter()
            .take(6)
            .map(|m| m.name.split_whitespace().next().unwrap_or(&m.name))
            .chain(self.mentions.includes_me.then_some("You"))
            .collect::<Vec<_>>()
            .join(", ")
    }
    /// Whether we're an admin of the open group.
    pub(super) fn admin_here(&self) -> bool {
        self.mentions.admin
    }

    /// The composer changed: is a mention being typed?
    pub(super) fn mentions_typed(&mut self, text: &str, _tx: &mut Tx) {
        let query = self
            .mentions
            .chat
            .is_some()
            .then(|| mention_query(text))
            .flatten()
            .map(str::to_lowercase);
        self.mentions.set_query(query);
    }

    /// Put a member's name in place of the "@…" being typed.
    fn pick_member(&mut self, text: &str, member: &Member, _tx: &mut Tx) {
        let text = complete(text, &member.name);
        self.mentions
            .picked
            .push((member.name.clone(), member.jid.clone()));
        self.mentions.set_query(None);
        self.composer.set(&text);
    }

    /// Enter while names are offered picks the first instead of sending.
    /// True if it did.
    pub(super) fn pick_on_enter(&mut self, text: &str, tx: &mut Tx) -> bool {
        if self.mentions.chat.is_none() {
            return false;
        }
        let Some(query) = mention_query(text).map(str::to_lowercase) else {
            return false;
        };
        self.mentions.set_query(Some(query));
        match self.mentions.suggestions.first().cloned() {
            Some(first) => {
                self.pick_member(text, &first, tx);
                true
            }
            None => false,
        }
    }

    /// The text to send: picked names become numbers.
    pub(super) fn mentions_encode(&mut self, text: String) -> String {
        let picked = std::mem::take(&mut self.mentions.picked);
        encode(&text, &picked)
    }

    /// Names to pick from, above the composer, while "@…" is typed.
    pub(super) fn mention_list(&self) -> Option<El> {
        let found = &self.mentions.suggestions;
        if found.is_empty() {
            return None;
        }
        let rows = found.iter().cloned().enumerate().map(|(ix, member)| {
            row()
                .key(format!("mention-{}", member.jid))
                .px(12.)
                .py(6.)
                .center_y()
                .gap(12.)
                .radius(12.)
                .focusable(true)
                .role("button")
                .label(member.name.clone())
                .cursor(Cursor::Pointer)
                .when(ix == 0, |d| d.fill(color(theme::selected())))
                .hover_fill(color(theme::selected()))
                .child(
                    text(member.name.clone())
                        .font(BODY)
                        .color(color(theme::text()))
                        .truncate()
                        .shrink()
                        .min_w(0.),
                )
                .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                    let text = s.composer.text().to_owned();
                    s.pick_member(&text, &member, tx);
                    tx.focus_when_shown(s.composer.key, false);
                })
        });
        Some(
            col()
                .key("mentions")
                .padding(4.)
                .transition(rune::Transition::opacity())
                .children(rows),
        )
    }
}

/// The "@…" being typed at the end of `text`, without the "@".
fn mention_query(text: &str) -> Option<&str> {
    let word = text.rsplit(char::is_whitespace).next()?;
    let query = word.strip_prefix('@')?;
    (!query.contains('@')).then_some(query)
}

/// `text` with its trailing "@…" replaced by "@name ".
fn complete(text: &str, name: &str) -> String {
    let at = text.rfind('@').unwrap_or(text.len());
    format!("{}@{name} ", &text[..at])
}

/// Each picked "@Name" in `text` turned into "@<number>".
fn encode(text: &str, picked: &[(String, String)]) -> String {
    let mut picked: Vec<&(String, String)> = picked.iter().collect();
    // Longer names first, so "@Ann Lee" isn't taken for "@Ann".
    picked.sort_by_key(|(name, _)| std::cmp::Reverse(name.len()));
    let mut out = text.to_owned();
    for (name, jid) in picked {
        let user = jid.split(['@', ':']).next().unwrap_or_default();
        out = out.replace(&format!("@{name}"), &format!("@{user}"));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn suggestions_follow_the_query_and_late_member_updates() {
        let mut group = Mentions::default();
        group.set_query(Some("ada".into()));
        assert!(group.suggestions.is_empty());
        group.members = Rc::new(
            (0..20)
                .map(|i| Member {
                    jid: format!("{i}@s.whatsapp.net"),
                    name: format!("Ada {i}"),
                })
                .collect(),
        );
        group.rank();
        assert_eq!(group.suggestions, group.members[..SHOWN]);
        group.set_query(Some("19".into()));
        assert_eq!(group.suggestions, group.members[19..]);
        group.set_query(Some(String::new()));
        assert_eq!(group.suggestions, group.members[..SHOWN]);
        group.set_query(None);
        assert!(group.suggestions.is_empty());
    }

    #[test]
    fn mentions_are_typed_at_the_end() {
        assert_eq!(mention_query("hi @as"), Some("as"));
        assert_eq!(mention_query("@"), Some(""));
        assert_eq!(mention_query("hi\n@Raj"), Some("Raj"));
        assert_eq!(mention_query("mail a@b"), None);
        assert_eq!(mention_query("@as done"), None);
    }

    #[test]
    fn picked_names_become_numbers() {
        assert_eq!(complete("hi @as", "Asha"), "hi @Asha ");
        let picked = [
            ("Ann".to_owned(), "111111@lid".to_owned()),
            ("Ann Lee".to_owned(), "222222@s.whatsapp.net".to_owned()),
        ];
        assert_eq!(
            encode("@Ann Lee and @Ann, see @Bob", &picked),
            "@222222 and @111111, see @Bob"
        );
    }
}
