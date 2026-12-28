//! Parts of the info panel about one person or group: About, disappearing
//! messages, groups in common, blocking, clearing, and the member list.
use std::collections::{HashMap, HashSet};

use super::media::Abort;
use super::rt::{field_box, line_icon};
use super::*;
use crate::store::{GroupInfo, GroupMember, Member};
use crate::wa::GroupAct;

/// The timers WhatsApp offers, in seconds.
const TIMERS: [u32; 4] = [0, 24 * 3600, 7 * 24 * 3600, 90 * 24 * 3600];

/// What the panel knows beyond the group's own info.
pub(super) struct State {
    /// The chat this is all about.
    chat: Option<String>,
    about: Option<String>,
    /// What each person's About said last, to show while asking again.
    abouts: HashMap<String, String>,
    about_request: Option<Abort>,
    /// None until WhatsApp has told us.
    timer: Option<u32>,
    locked: Option<bool>,
    common: Vec<Member>,
    pub(super) blocked: Rc<HashSet<String>>,
    /// The disappearing-message choices are showing.
    choosing: bool,
    pub(super) filter: TextField,
}

impl Default for State {
    fn default() -> Self {
        Self {
            chat: None,
            about: None,
            abouts: HashMap::new(),
            about_request: None,
            timer: None,
            locked: None,
            common: Vec::new(),
            blocked: Rc::default(),
            choosing: false,
            filter: TextField::new("member-search", "Search members"),
        }
    }
}

impl State {
    /// The panel closed or moved on.
    pub(super) fn reset(&mut self) {
        let blocked = std::mem::take(&mut self.blocked);
        let abouts = std::mem::take(&mut self.abouts);
        *self = State {
            blocked,
            abouts,
            ..State::default()
        };
    }
}

/// How a timer reads.
fn timer_label(secs: u32) -> String {
    let (day, hour) = (24 * 3600, 3600);
    match secs {
        0 => "Off".into(),
        s if s <= day && s % hour == 0 => format!("{} hours", s / hour),
        s if s % day == 0 => format!("{} days", s / day),
        s => format!("{s} seconds"),
    }
}

/// Whether we may change a chat's timer. In a group that takes membership,
/// and an admin unless the group lets everyone edit its settings.
fn may_set_timer(group: bool, admin: Option<bool>, locked: Option<bool>) -> bool {
    !group || admin.is_some_and(|admin| admin || locked == Some(false))
}

/// Deleting a chat is offered for people, and for groups we're no longer in.
fn may_delete(group: bool, members_known: bool, member: bool) -> bool {
    !group || (members_known && !member)
}

fn same_user(a: &str, b: &str) -> bool {
    let user = |j: &str| j.split(['@', ':']).next().unwrap_or_default().to_owned();
    user(a) == user(b)
}

/// Whether a member matches what's typed: part of the name or the number.
fn matches(member: &GroupMember, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    query.is_empty()
        || member.name.to_lowercase().contains(&query)
        || member
            .jid
            .split('@')
            .next()
            .unwrap_or_default()
            .contains(&query)
}

/// One tappable line of the panel.
fn action(key: &'static str, symbol: Icon, label: String, danger: bool) -> El {
    let tint = color(if danger {
        theme::danger()
    } else {
        theme::text()
    });
    row()
        .key(key)
        .role("button")
        .label(label.clone())
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover_fill(color(theme::raised()))
        .px(20.)
        .h(56.)
        .center_y()
        .gap(20.)
        .child(line_icon(symbol, tint))
        .child(
            text(label)
                .font(style(16., 400.))
                .color(tint)
                .grow(1.)
                .min_w(0.)
                .truncate(),
        )
}

fn quiet(label: impl Into<String>) -> El {
    text(label.into())
        .font(SMALL)
        .color(color(theme::muted()))
        .wrap()
}

impl Wasabi {
    /// Read what the panel shows about `chat`, asking WhatsApp for a
    /// person's About the first time.
    pub(super) fn load_contact(&mut self, chat: &str) {
        if self.info.contact.chat.as_deref() != Some(chat) {
            self.info.contact.reset();
            self.info.contact.chat = Some(chat.to_owned());
            if !chat.ends_with("@g.us") {
                let state = &mut self.info.contact;
                state.about = state.abouts.get(chat).cloned();
                self.ask_about(chat.to_owned());
            }
        }
        let paths = self.paths.clone();
        let (wanted, chat) = (chat.to_owned(), chat.to_owned());
        self.work(
            move || {
                read(&paths, |s| {
                    let common = if wanted.ends_with("@g.us") {
                        Vec::new()
                    } else {
                        s.common_groups(&wanted)?
                    };
                    Ok((s.timer(&wanted)?, s.group_locked(&wanted)?, common))
                })
            },
            move |this, facts, _| {
                let state = &mut this.info.contact;
                if state.chat.as_deref() != Some(chat.as_str()) {
                    return;
                }
                match facts {
                    Ok((timer, locked, common)) => {
                        state.timer = timer;
                        state.locked = locked;
                        state.common = common;
                    }
                    Err(e) => log::warn!("could not read contact info: {e:#}"),
                }
            },
        )
        .detach();
    }

    fn ask_about(&mut self, jid: String) {
        let (reply, answer) = tokio::sync::oneshot::channel();
        let _ = self.commands.send(Command::ContactInfo {
            jid: jid.clone(),
            reply,
        });
        let app = self.app.clone();
        self.info.contact.about_request = Some(Abort::spawn(async move {
            let Ok(about) = answer.await else { return };
            app.update_if(move |this, _| {
                let state = &mut this.info.contact;
                match &about {
                    Some(about) => state.abouts.insert(jid.clone(), about.clone()),
                    None => state.abouts.remove(&jid),
                };
                let wanted = state.chat.as_deref() == Some(jid.as_str());
                if wanted {
                    state.about = about;
                }
                wanted
            });
        }));
    }

    pub(super) fn is_blocked(&self, chat: &str) -> bool {
        self.info.contact.blocked.contains(chat)
    }

    fn set_blocked(&mut self, jid: String, blocked: bool) {
        let _ = self.commands.send(Command::Block { jid, blocked });
    }

    /// What replaces the message box in a blocked chat.
    pub(super) fn unblock_bar(&self, chat: &str) -> El {
        let jid = chat.to_owned();
        row()
            .key("unblock")
            .role("button")
            .label("Unblock this contact")
            .focusable(true)
            .cursor(Cursor::Pointer)
            .h(40.)
            .radius(20.)
            .center()
            .hover_fill(color(theme::raised()))
            .on_press(move |s: &mut Wasabi| s.set_blocked(jid.clone(), false))
            .child(
                text("You blocked this contact. Tap to unblock.")
                    .font(BODY)
                    .color(color(theme::muted()))
                    .truncate(),
            )
    }

    /// A failed or offline change, said where it was asked for.
    pub(super) fn panel_problem(&self) -> Option<El> {
        let problem = self.problem.clone()?;
        Some(
            row()
                .key("panel-problem")
                .px(20.)
                .py(8.)
                .gap(8.)
                .center_y()
                .fill(color(theme::raised()))
                .child(
                    text(problem.to_string())
                        .font(BODY)
                        .color(color(theme::danger()))
                        .wrap()
                        .grow(1.)
                        .min_w(0.),
                )
                .child(
                    super::rt::round_button("dismiss-panel-problem", "Dismiss", Icon::X)
                        .on_press(|s: &mut Wasabi| s.problem = None),
                ),
        )
    }

    pub(super) fn about_section(&self) -> Option<El> {
        let about = self.info.contact.about.clone()?;
        Some(
            col()
                .px(20.)
                .py(14.)
                .gap(6.)
                .child(quiet("About"))
                .child(super::thread::rich_text(-1, &about).max_w_full()),
        )
    }

    /// The timer, and the choices once asked for. `admin` is our place in
    /// the group, if we have one.
    pub(super) fn disappearing_section(&self, chat: &str, admin: Option<bool>) -> El {
        let state = &self.info.contact;
        let group = chat.ends_with("@g.us");
        let allowed = may_set_timer(group, admin, state.locked);
        let current = state.timer.map_or_else(|| "Not known".into(), timer_label);
        let line = row()
            .key("disappearing")
            .px(20.)
            .h(64.)
            .center_y()
            .gap(20.)
            .child(line_icon(Icon::Clock, color(theme::muted())))
            .child(
                col()
                    .grow(1.)
                    .min_w(0.)
                    .child(
                        text("Disappearing messages")
                            .font(style(16., 400.))
                            .color(color(theme::text()))
                            .truncate(),
                    )
                    .child(quiet(current)),
            )
            .when(allowed, |d| {
                d.role("button")
                    .label("Disappearing messages")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .hover_fill(color(theme::raised()))
                    .child(icon(Icon::ChevronRight, 20.))
                    .on_press(|s: &mut Wasabi| {
                        s.info.contact.choosing = !s.info.contact.choosing;
                    })
            });
        let choices = TIMERS.map(|secs| {
            let chosen = state.timer == Some(secs);
            let jid = chat.to_owned();
            let label = timer_label(secs);
            row()
                .key(format!("timer-{secs}"))
                .role("button")
                .label(label.clone())
                .focusable(true)
                .cursor(Cursor::Pointer)
                .hover_fill(color(theme::raised()))
                .h(40.)
                .pl(64.)
                .pr(20.)
                .center_y()
                .child(
                    text(label)
                        .font(style(15., 400.))
                        .color(color(theme::text()))
                        .grow(1.),
                )
                .when(chosen, |d| {
                    d.child(icon(Icon::Check, 20.).color(color(theme::accent())))
                })
                .on_press(move |s: &mut Wasabi| {
                    s.info.contact.choosing = false;
                    let _ = s.commands.send(Command::SetTimer {
                        chat: jid.clone(),
                        secs,
                    });
                })
        });
        col()
            .key("timer-section")
            .child(line)
            .when(allowed && state.choosing, |d| d.children(choices))
            .when(!allowed && admin.is_some(), |d| {
                d.child(
                    row()
                        .pl(64.)
                        .pr(20.)
                        .pb(8.)
                        .child(quiet("Only admins can change this.")),
                )
            })
    }

    pub(super) fn common_groups_section(&self) -> Option<El> {
        let groups = &self.info.contact.common;
        if groups.is_empty() {
            return None;
        }
        let lines = groups.iter().map(|g| {
            let jid = g.jid.clone();
            row()
                .key(format!("common-{}", g.jid))
                .role("button")
                .label(g.name.clone())
                .focusable(true)
                .cursor(Cursor::Pointer)
                .hover_fill(color(theme::raised()))
                .h(64.)
                .px(20.)
                .center_y()
                .gap(15.)
                .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.go_to_chat(jid.clone(), tx))
                .child(self.portrait(&g.jid, &g.name, 40.))
                .child(
                    text(g.name.clone())
                        .font(style(16., 400.))
                        .color(color(theme::text()))
                        .grow(1.)
                        .min_w(0.)
                        .truncate(),
                )
        });
        Some(
            col()
                .key("common-section")
                .child(super::info::band())
                .child(
                    row().px(20.).h(48.).center_y().child(
                        text("Groups in common")
                            .font(style(14., 600.))
                            .color(color(theme::muted())),
                    ),
                )
                .children(lines),
        )
    }

    /// Block, exit, clear and delete. Each asks before it does anything.
    pub(super) fn danger_section(&self, chat: &str, info: Option<&GroupInfo>) -> El {
        let group = chat.ends_with("@g.us");
        let name = self
            .selected_chat()
            .map(|c| c.name.clone())
            .or_else(|| self.thread.as_ref().map(|t| t.name.to_string()))
            .unwrap_or_else(|| crate::store::display_jid(chat));
        let member = info.is_some_and(|g| g.members.iter().any(|m| m.me));
        let me = self
            .own_jid
            .as_deref()
            .is_some_and(|own| same_user(own, chat));
        let block = (!group && !me).then(|| {
            let blocked = self.is_blocked(chat);
            let verb = if blocked { "Unblock" } else { "Block" };
            let (jid, who) = (chat.to_owned(), name.clone());
            action("info-block", Icon::Ban, format!("{verb} {name}"), true).on_press(
                move |s: &mut Wasabi, tx: &mut Tx| {
                    if blocked {
                        s.set_blocked(jid.clone(), false);
                    } else {
                        s.ask(prompt::Ask::Block(jid.clone(), who.clone().into()), "", tx);
                    }
                },
            )
        });
        let leave = (group && member).then(|| {
            let armed = self.info.leave_armed;
            let label = if armed {
                "Click again to leave the group"
            } else {
                "Exit group"
            };
            action("info-leave", Icon::LogOut, label.into(), true).on_press(
                move |s: &mut Wasabi, tx: &mut Tx| {
                    if armed {
                        s.group_command(GroupAct::Leave, tx);
                    } else {
                        s.arm_leave(tx);
                    }
                },
            )
        });
        let (jid, who) = (chat.to_owned(), name.clone());
        let clear = action("info-clear", Icon::CircleMinus, "Clear chat".into(), true).on_press(
            move |s: &mut Wasabi, tx: &mut Tx| {
                s.ask(
                    prompt::Ask::ClearChat(jid.clone(), who.clone().into()),
                    "",
                    tx,
                );
            },
        );
        let (jid, who) = (chat.to_owned(), name);
        let delete = may_delete(group, info.is_some(), member).then(|| {
            let label = if group { "Delete group" } else { "Delete chat" };
            action("info-delete", Icon::Trash, label.into(), true).on_press(
                move |s: &mut Wasabi, tx: &mut Tx| {
                    s.ask(
                        prompt::Ask::DeleteChat(jid.clone(), who.clone().into()),
                        "",
                        tx,
                    );
                },
            )
        });
        col()
            .key("danger-section")
            .py(8.)
            .children(block)
            .children(leave)
            .child(clear)
            .children(delete)
    }

    /// Show one person from the open group in the panel.
    pub(super) fn show_person(&mut self, jid: &str, name: &str) {
        self.info.clear_details();
        self.info.open = true;
        self.info.person = Some((jid.to_owned(), name.to_owned()));
        self.load_info();
    }

    /// Their photo, name and About, the groups we share, and what we can do.
    pub(super) fn person_page(&self) -> Option<El> {
        let (jid, name) = self.info.person.as_ref()?;
        let me = self
            .own_jid
            .as_deref()
            .is_some_and(|own| same_user(own, jid));
        let message = {
            let jid = jid.clone();
            action(
                "person-message",
                Icon::MessageSquare,
                "Message".into(),
                false,
            )
            .on_press(move |s: &mut Wasabi| s.message_member(jid.clone()))
        };
        let block = (!me).then(|| {
            let blocked = self.is_blocked(jid);
            let verb = if blocked { "Unblock" } else { "Block" };
            let (jid, who) = (jid.clone(), name.clone());
            action("person-block", Icon::Ban, format!("{verb} {name}"), true).on_press(
                move |s: &mut Wasabi, tx: &mut Tx| {
                    if blocked {
                        s.set_blocked(jid.clone(), false);
                    } else {
                        s.ask(prompt::Ask::Block(jid.clone(), who.clone().into()), "", tx);
                    }
                },
            )
        });
        Some(
            col()
                .key(format!("person-{jid}"))
                .child(
                    col()
                        .items_center()
                        .px(20.)
                        .pt(24.)
                        .pb(20.)
                        .gap(4.)
                        .child(self.photo_button("person-photo".into(), jid, name, 120.))
                        .child(
                            text(name.clone())
                                .font(style(22., 400.))
                                .color(color(theme::text()))
                                .max_w_full()
                                .mt(12.)
                                .truncate(),
                        )
                        .child(quiet(crate::store::display_jid(jid))),
                )
                .children(
                    self.about_section()
                        .map(|about| col().child(super::info::band()).child(about)),
                )
                .child(super::info::band())
                .child(message)
                .children(self.common_groups_section())
                .child(super::info::band())
                .children(block),
        )
    }

    /// Close the panel and open this chat.
    fn go_to_chat(&mut self, jid: String, tx: &mut Tx) {
        if self.info.open {
            self.toggle_info(tx);
        }
        self.open_chat(jid, tx);
        self.focus_main(tx);
    }

    /// Open the chat with a member, who may be listed by another address
    /// than their chat's.
    pub(super) fn message_member(&mut self, jid: String) {
        let paths = self.paths.clone();
        self.work(
            move || read(&paths, |s| s.canonical(&jid)),
            |this, chat, tx| match chat {
                Ok(chat) if !chat.is_empty() => this.go_to_chat(chat, tx),
                Ok(_) => {}
                Err(e) => log::warn!("could not open a member's chat: {e:#}"),
            },
        )
        .detach();
    }

    /// Answer a group's message in the chat with who wrote it, quoting it.
    pub(super) fn reply_privately(&mut self, message: Message) {
        let paths = self.paths.clone();
        let from = self.selected.clone();
        let sender = message.sender_jid.clone();
        self.work(
            move || read(&paths, |s| s.canonical(&sender)),
            move |this, chat, tx| match chat {
                // Unless another chat was opened meanwhile.
                Ok(chat) if !chat.is_empty() && this.selected == from => {
                    this.go_to_chat(chat, tx);
                    this.start_reply(message, tx);
                }
                Ok(_) => {}
                Err(e) => log::warn!("could not open a member's chat: {e:#}"),
            },
        )
        .detach();
    }

    /// The group's members under a search box; tapping one shows what can
    /// be done.
    pub(super) fn member_list(&self, info: &GroupInfo, admin: bool) -> El {
        let query = self.info.contact.filter.text().to_owned();
        let found: Vec<El> = info
            .members
            .iter()
            .filter(|m| matches(m, &query))
            .map(|m| self.member_row(m, admin))
            .collect();
        let none = found.is_empty();
        col()
            .child(
                row().px(12.).pb(8.).child(
                    field_box(
                        self.info
                            .contact
                            .filter
                            .view(|s| Some(&mut s.info.contact.filter)),
                    )
                    .grow(1.),
                ),
            )
            .children(found)
            .when(none, |d| {
                d.child(
                    row()
                        .px(20.)
                        .h(48.)
                        .center_y()
                        .child(quiet("No members found")),
                )
            })
    }

    fn member_row(&self, m: &GroupMember, admin: bool) -> El {
        let open = !m.me && self.info.member.as_deref() == Some(m.jid.as_str());
        let jid = m.jid.clone();
        let line = row()
            .key(format!("member-{}", m.jid))
            .when(!m.me, |d| {
                d.role("button")
                    .label(m.name.clone())
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .hover_fill(color(theme::raised()))
                    .on_press(move |this: &mut Wasabi| {
                        this.info.member = (this.info.member.as_deref() != Some(jid.as_str()))
                            .then(|| jid.clone());
                    })
            })
            .h(64.)
            .px(20.)
            .center_y()
            .gap(15.)
            .child(self.photo_button(format!("member-photo-{}", m.jid), &m.jid, &m.name, 40.))
            .child(
                text(m.name.clone())
                    .font(style(16., 400.))
                    .color(color(theme::text()))
                    .grow(1.)
                    .min_w(0.)
                    .truncate(),
            )
            .when(m.admin, |d| {
                d.child(
                    el().px(6.)
                        .radius(6.)
                        .border(1., color(theme::border()))
                        .child(
                            text("Group Admin")
                                .font(SMALL)
                                .color(color(theme::accent())),
                        ),
                )
            });
        col()
            .child(line)
            .when(open, |d| d.child(self.member_menu(m, admin)))
    }

    fn member_menu(&self, m: &GroupMember, admin: bool) -> El {
        let small = super::info::small;
        let (message, photo, name) = (m.jid.clone(), m.jid.clone(), m.name.clone());
        let (promote, remove) = (m.jid.clone(), m.jid.clone());
        let is_admin = m.admin;
        row()
            .pb(8.)
            .pl(63.)
            .pr(12.)
            .gap(4.)
            .flex_wrap()
            .child(
                small(format!("message-{}", m.jid), "Message", false)
                    .on_press(move |this: &mut Wasabi| this.message_member(message.clone())),
            )
            .when(self.portraits.photo(&m.jid).is_some(), |d| {
                d.child(
                    small(format!("view-{}", m.jid), "View photo", false).on_press(
                        move |this: &mut Wasabi, tx: &mut Tx| this.view_portrait(&photo, &name, tx),
                    ),
                )
            })
            .when(admin, |d| {
                let label = if is_admin {
                    "Dismiss as admin"
                } else {
                    "Make admin"
                };
                d.child(small(format!("promote-{promote}"), label, false).on_press(
                    move |this: &mut Wasabi, tx: &mut Tx| {
                        let act = if is_admin {
                            GroupAct::Demote(promote.clone())
                        } else {
                            GroupAct::Promote(promote.clone())
                        };
                        this.group_command(act, tx);
                    },
                ))
                .child(
                    small(format!("remove-{remove}"), "Remove", true).on_press(
                        move |this: &mut Wasabi, tx: &mut Tx| {
                            this.group_command(GroupAct::Remove(remove.clone()), tx);
                        },
                    ),
                )
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timers_read_as_whatsapp_writes_them() {
        assert_eq!(
            TIMERS.map(timer_label),
            ["Off", "24 hours", "7 days", "90 days"]
        );
        assert_eq!(timer_label(30 * 24 * 3600), "30 days");
        assert_eq!(timer_label(90), "90 seconds");
    }

    #[test]
    fn group_timers_need_an_admin_unless_the_group_is_open() {
        assert!(may_set_timer(false, None, None));
        assert!(may_set_timer(true, Some(true), Some(true)));
        assert!(may_set_timer(true, Some(false), Some(false)));
        assert!(!may_set_timer(true, Some(false), Some(true)));
        assert!(!may_set_timer(true, Some(false), None));
        assert!(!may_set_timer(true, None, Some(false)));
    }

    #[test]
    fn groups_are_deleted_only_after_leaving() {
        assert!(may_delete(false, false, false));
        assert!(may_delete(true, true, false));
        assert!(!may_delete(true, true, true));
        assert!(!may_delete(true, false, false));
    }

    #[test]
    fn members_are_found_by_name_or_number() {
        let m = GroupMember {
            jid: "919876@s.whatsapp.net".into(),
            name: "Asha Rao".into(),
            admin: false,
            me: false,
        };
        assert!(matches(&m, " rao "));
        assert!(matches(&m, "9198"));
        assert!(matches(&m, ""));
        assert!(!matches(&m, "whatsapp"));
    }
}
