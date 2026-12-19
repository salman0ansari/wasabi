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
    /// Names picked in this message, with whom they stand for.
    picked: Vec<(String, String)>,
    /// We're an admin of this group, so can delete others' messages.
    admin: bool,
    includes_me: bool,
}

/// The most names offered at once.
const SHOWN: usize = 6;

impl Wasabi {
    /// A chat was opened: for a group, get its members.
    pub(super) fn mentions_open(&mut self, chat: &str, cx: &mut Context<Self>) {
        self.mentions = Mentions::default();
        if !chat.ends_with("@g.us") {
            return;
        }
        self.mentions.chat = Some(chat.to_owned());
        let _ = self.commands.send(Command::LoadMembers {
            chat: chat.to_owned(),
        });
        self.load_members(cx);
    }

    /// Data changed: re-read members if they may be wanted now.
    pub(super) fn mentions_refresh(&mut self, cx: &mut Context<Self>) {
        if self.mentions.query.is_some() || self.mentions.members.is_empty() {
            self.load_members(cx);
        }
    }

    /// Read the open group's members from the store.
    pub(super) fn load_members(&mut self, cx: &mut Context<Self>) {
        let Some(chat) = self.mentions.chat.clone() else {
            return;
        };
        let paths = self.paths.clone();
        cx.spawn(async move |this, cx| {
            let wanted = chat.clone();
            let members = cx
                .background_executor()
                .spawn(async move {
                    read(&paths, |s| {
                        Ok((s.members(&wanted)?, s.own_group_role(&wanted)?))
                    })
                })
                .await;
            this.update(cx, |this, cx| match members {
                Ok((members, admin)) if this.mentions.chat.as_deref() == Some(chat.as_str()) => {
                    this.mentions.members = Rc::new(members);
                    this.mentions.includes_me = admin.is_some();
                    this.mentions.admin = admin.unwrap_or(false);
                    cx.notify();
                }
                Ok(_) => {}
                Err(e) => log::warn!("could not read group members: {e:#}"),
            })
            .ok();
        })
        .detach();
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
    pub(super) fn mentions_typed(&mut self, text: &str, cx: &mut Context<Self>) {
        let query = self
            .mentions
            .chat
            .is_some()
            .then(|| mention_query(text))
            .flatten()
            .map(str::to_lowercase);
        if query != self.mentions.query {
            self.mentions.query = query;
            cx.notify();
        }
    }

    /// Members matching a query, best first.
    fn matching(&self, query: &str) -> Vec<Member> {
        let mut fuzzy = super::fuzzy::Fuzzy::new(query);
        let mut found: Vec<(u32, &Member)> = self
            .mentions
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

    /// Put a member's name in place of the "@…" being typed.
    fn pick_member(&mut self, text: &str, member: &Member, cx: &mut Context<Self>) {
        let text = complete(text, &member.name);
        self.mentions
            .picked
            .push((member.name.clone(), member.jid.clone()));
        self.mentions.query = None;
        self.composer.update(cx, |c, cx| c.replace(&text, cx));
        cx.notify();
    }

    /// Enter while names are offered picks the first instead of sending.
    /// True if it did.
    pub(super) fn pick_on_enter(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        if self.mentions.chat.is_none() {
            return false;
        }
        let Some(query) = mention_query(text).map(str::to_lowercase) else {
            return false;
        };
        match self.matching(&query).into_iter().next() {
            Some(first) => {
                self.pick_member(text, &first, cx);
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
    pub(super) fn mention_list(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        use gpui::AnimationExt;
        let query = self.mentions.query.as_deref()?;
        let found = self.matching(query);
        if found.is_empty() {
            return None;
        }
        let rows: Vec<_> = found
            .into_iter()
            .enumerate()
            .map(|(ix, member)| {
                div()
                    .id(("mention", ix))
                    .px_3()
                    .py_1p5()
                    .flex()
                    .items_center()
                    .gap_3()
                    .rounded_md()
                    .cursor_pointer()
                    .when(ix == 0, |d| d.bg(rgb(theme::raised())))
                    .hover(|s| s.bg(rgb(theme::raised())))
                    .child(div().truncate().child(member.name.clone()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let text = this.composer.read(cx).text();
                        this.pick_member(&text, &member, cx);
                        this.composer.focus_handle(cx).focus(window, cx);
                    }))
            })
            .collect();
        Some(
            div()
                .flex()
                .flex_col()
                .p_1()
                .rounded_lg()
                .border_1()
                .border_color(rgb(theme::border()))
                .bg(rgb(theme::bg()))
                .children(rows)
                .with_animation("mention-in", motion::BUTTON.animation(), motion::rise)
                .into_any_element(),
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
