//! The group info panel beside a group's messages: what the group says
//! about itself and who is in it, and, for admins, ways to change that.
use super::*;
use crate::store::{GroupInfo, MemberReceipt};
use crate::wa::GroupAct;

#[derive(Default)]
pub(super) struct InfoPanel {
    pub(super) open: bool,
    /// The group shown, and what is known about it.
    info: Option<(String, Rc<GroupInfo>)>,
    /// Showing who has our message in this row, instead of the group.
    receipts: Option<(i64, Rc<Vec<MemberReceipt>>)>,
    /// The member whose actions are showing.
    member: Option<String>,
    /// The group's invite link, once asked for.
    invite: Option<(String, String)>,
    /// Leaving was asked for once: the next click leaves.
    leave_armed: bool,
}

impl Wasabi {
    /// Show or hide the panel for the open group.
    pub(super) fn toggle_info(&mut self, cx: &mut Context<Self>) {
        self.info.open = !self.info.open;
        self.info.receipts = None;
        self.info.member = None;
        self.info.leave_armed = false;
        self.load_info(cx);
        cx.notify();
    }

    /// Show the panel on the open group.
    pub(super) fn open_info(&mut self, cx: &mut Context<Self>) {
        if !self.info.open || self.info.receipts.is_some() {
            self.toggle_info(cx);
            if !self.info.open {
                self.toggle_info(cx);
            }
        }
    }

    pub(super) fn arm_leave(&mut self, cx: &mut Context<Self>) {
        self.info.leave_armed = true;
        cx.notify();
    }

    /// A group's invite link arrived, and is on the clipboard.
    pub(super) fn show_invite(&mut self, chat: String, link: String, cx: &mut Context<Self>) {
        self.info.invite = Some((chat, link));
        self.open_info(cx);
    }

    /// The open group's description, as last read.
    pub(super) fn group_description(&self) -> Option<String> {
        let (chat, info) = self.info.info.as_ref()?;
        (self.selected.as_deref() == Some(chat.as_str()))
            .then(|| info.description.clone())
            .flatten()
    }

    fn group_command(&mut self, act: GroupAct, cx: &mut Context<Self>) {
        if let Some(chat) = self.selected.clone() {
            let _ = self.commands.send(Command::Group { chat, act });
        }
        self.info.member = None;
        self.info.leave_armed = false;
        cx.notify();
    }

    /// Show who has our message in this row.
    pub(super) fn show_receipts(&mut self, row: i64, cx: &mut Context<Self>) {
        self.info.open = true;
        self.info.receipts = Some((row, Rc::default()));
        self.load_info(cx);
        cx.notify();
    }

    /// Re-read the open group's info, if the panel is showing.
    pub(super) fn load_info(&mut self, cx: &mut Context<Self>) {
        if let Some((row, _)) = self.info.receipts {
            let paths = self.paths.clone();
            cx.spawn(async move |this, cx| {
                let receipts = cx
                    .background_executor()
                    .spawn(async move { read(&paths, |s| s.receipts(row)) })
                    .await;
                this.update(cx, |this, cx| match receipts {
                    Ok(receipts) if this.info.receipts.as_ref().is_some_and(|(r, _)| *r == row) => {
                        this.info.receipts = Some((row, Rc::new(receipts)));
                        cx.notify();
                    }
                    Ok(_) => {}
                    Err(e) => log::warn!("could not read receipts: {e:#}"),
                })
                .ok();
            })
            .detach();
        }
        let Some(chat) = self.selected.clone().filter(|c| c.ends_with("@g.us")) else {
            self.info.info = None;
            return;
        };
        if !self.info.open {
            return;
        }
        let paths = self.paths.clone();
        cx.spawn(async move |this, cx| {
            let wanted = chat.clone();
            let info = cx
                .background_executor()
                .spawn(async move { read(&paths, |s| s.group_info(&wanted)) })
                .await;
            this.update(cx, |this, cx| {
                if this.selected.as_deref() != Some(chat.as_str()) {
                    return;
                }
                match info {
                    Ok(info) => this.info.info = info.map(|i| (chat, Rc::new(i))),
                    Err(e) => log::warn!("could not read group info: {e:#}"),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The panel, when it's open on a group.
    pub(super) fn info_panel(&self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let chat = self.selected.as_deref()?;
        if !self.info.open {
            return None;
        }
        let info = self
            .info
            .info
            .as_ref()
            .filter(|(jid, _)| jid == chat)
            .map(|(_, info)| info.clone());
        let heading = |text: String| {
            div()
                .px_4()
                .pt_4()
                .pb_1()
                .text_xs()
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .text_color(rgb(theme::accent()))
                .child(text)
        };
        let when = |ts: i64| {
            chrono::DateTime::from_timestamp(ts, 0)
                .map(|d| {
                    d.with_timezone(&chrono::Local)
                        .format("%-d %b, %H:%M")
                        .to_string()
                })
                .unwrap_or_default()
        };
        let body: gpui::AnyElement = match (&self.info.receipts, info) {
            (Some((_, receipts)), _) => {
                let line = |r: &MemberReceipt, ts: i64| {
                    div()
                        .px_4()
                        .py_1p5()
                        .flex()
                        .items_center()
                        .gap_3()
                        .child(avatar(&r.name))
                        .child(div().flex_1().min_w_0().truncate().child(r.name.clone()))
                        .child(
                            div()
                                .text_xs()
                                .text_color(rgb(theme::muted()))
                                .child(when(ts)),
                        )
                };
                let read: Vec<_> = receipts
                    .iter()
                    .filter_map(|r| r.read.map(|ts| line(r, ts)))
                    .collect();
                let delivered: Vec<_> = receipts
                    .iter()
                    .filter(|r| r.read.is_none())
                    .filter_map(|r| r.delivered.map(|ts| line(r, ts)))
                    .collect();
                let nothing = read.is_empty() && delivered.is_empty();
                div()
                    .when(!read.is_empty(), |d| {
                        d.child(heading("Read by".into())).children(read)
                    })
                    .when(!delivered.is_empty(), |d| {
                        d.child(heading("Delivered to".into())).children(delivered)
                    })
                    .when(nothing, |d| {
                        d.child(
                            div()
                                .p_4()
                                .text_color(rgb(theme::muted()))
                                .child("No receipts yet. Phones that read it will show here."),
                        )
                    })
                    .into_any_element()
            }
            (None, None) if !chat.ends_with("@g.us") => div()
                .p_4()
                .child(crate::store::display_jid(chat))
                .into_any_element(),
            (None, None) => div()
                .p_4()
                .text_color(rgb(theme::muted()))
                .child("Loading group info…")
                .into_any_element(),
            (None, Some(info)) => {
                let created = info.created.map(|t| {
                    let date = chrono::DateTime::from_timestamp(t, 0)
                        .map(|d| {
                            d.with_timezone(&chrono::Local)
                                .format("%-d %B %Y")
                                .to_string()
                        })
                        .unwrap_or_default();
                    match &info.creator {
                        Some(who) => format!("Created by {who}, {date}"),
                        None => format!("Created {date}"),
                    }
                });
                let admin = info.members.iter().any(|m| m.me && m.admin);
                let small = |id: SharedString, label: &'static str, danger: bool| {
                    div()
                        .id(id)
                        .px_2()
                        .py_0p5()
                        .rounded_md()
                        .cursor_pointer()
                        .text_xs()
                        .text_color(rgb(if danger {
                            theme::danger()
                        } else {
                            theme::accent()
                        }))
                        .hover(|s| s.bg(rgb(theme::raised())))
                        .child(label)
                };
                let members: Vec<_> = info
                    .members
                    .iter()
                    .map(|m| {
                        let open =
                            admin && !m.me && self.info.member.as_deref() == Some(m.jid.as_str());
                        let jid = m.jid.clone();
                        let row = div()
                            .id(SharedString::from(format!("member-{}", m.jid)))
                            .when(admin && !m.me, |d| {
                                d.cursor_pointer()
                                    .hover(|s| s.bg(rgb(theme::raised())))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.info.member = (this.info.member.as_deref()
                                            != Some(jid.as_str()))
                                        .then(|| jid.clone());
                                        cx.notify();
                                    }))
                            })
                            .px_4()
                            .py_1p5()
                            .flex()
                            .items_center()
                            .gap_3()
                            .child(avatar(&m.name))
                            .child(div().flex_1().min_w_0().truncate().child(m.name.clone()))
                            .when(m.admin, |d| {
                                d.child(
                                    div()
                                        .px_1p5()
                                        .rounded_md()
                                        .border_1()
                                        .border_color(rgb(theme::border()))
                                        .text_xs()
                                        .text_color(rgb(theme::accent()))
                                        .child("Admin"),
                                )
                            });
                        let (promote, remove) = (m.jid.clone(), m.jid.clone());
                        let is_admin = m.admin;
                        div().child(row).when(open, |d| {
                            d.child(
                                div()
                                    .px_4()
                                    .pb_2()
                                    .pl(px(60.))
                                    .flex()
                                    .gap_1()
                                    .child(
                                        small(
                                            format!("promote-{promote}").into(),
                                            if is_admin {
                                                "Dismiss as admin"
                                            } else {
                                                "Make admin"
                                            },
                                            false,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                let act = if is_admin {
                                                    GroupAct::Demote(promote.clone())
                                                } else {
                                                    GroupAct::Promote(promote.clone())
                                                };
                                                this.group_command(act, cx);
                                            }),
                                        ),
                                    )
                                    .child(
                                        small(format!("remove-{remove}").into(), "Remove", true)
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.group_command(
                                                    GroupAct::Remove(remove.clone()),
                                                    cx,
                                                );
                                            })),
                                    ),
                            )
                        })
                    })
                    .collect();
                let invite = self
                    .info
                    .invite
                    .as_ref()
                    .filter(|(c, _)| c == chat)
                    .map(|(_, link)| link.clone());
                let armed = self.info.leave_armed;
                div()
                    .when_some(info.description.clone(), |d, text| {
                        d.child(heading("Description".into()))
                            .child(div().px_4().text_sm().child(super::rich_text(-1, &text)))
                    })
                    .when_some(created, |d, text| {
                        d.child(
                            div()
                                .px_4()
                                .pt_3()
                                .text_xs()
                                .text_color(rgb(theme::muted()))
                                .child(text),
                        )
                    })
                    .child(heading(match info.members.len() {
                        1 => "1 member".to_owned(),
                        n => format!("{n} members"),
                    }))
                    .children(members)
                    .when(admin, |d| {
                        d.child(
                            div()
                                .px_3()
                                .pt_2()
                                .flex()
                                .flex_wrap()
                                .gap_1()
                                .child(small("info-add".into(), "Add member", false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.add_member_later = this.selected.clone();
                                        cx.notify();
                                    }),
                                ))
                                .child(small("info-rename".into(), "Rename", false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        if let Some(chat) = this.selected_chat() {
                                            let (jid, name) = (chat.jid.clone(), chat.name.clone());
                                            this.ask(prompt::Ask::Rename(jid), &name, cx);
                                        }
                                    }),
                                ))
                                .child(
                                    small("info-describe".into(), "Edit description", false)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(jid) = this.selected.clone() {
                                                let now =
                                                    this.group_description().unwrap_or_default();
                                                this.ask(prompt::Ask::Describe(jid), &now, cx);
                                            }
                                        })),
                                )
                                .child(small("info-invite".into(), "Invite link", false).on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.group_command(GroupAct::Invite(false), cx)
                                    }),
                                )),
                        )
                    })
                    .when_some(invite, |d, link| {
                        d.child(heading("Invite link".into()))
                            .child(div().px_4().text_sm().child(link))
                            .child(
                                div()
                                    .px_3()
                                    .pt_1()
                                    .flex()
                                    .gap_1()
                                    .child(
                                        div()
                                            .px_1()
                                            .text_xs()
                                            .text_color(rgb(theme::muted()))
                                            .child("Copied."),
                                    )
                                    .child(
                                        small("info-reset".into(), "Reset link", true).on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.group_command(GroupAct::Invite(true), cx)
                                            }),
                                        ),
                                    ),
                            )
                    })
                    .child(
                        div().px_3().pt_4().pb_4().child(
                            small(
                                "info-leave".into(),
                                if armed {
                                    "Click again to leave the group"
                                } else {
                                    "Leave group"
                                },
                                true,
                            )
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if armed {
                                        this.group_command(GroupAct::Leave, cx);
                                    } else {
                                        this.arm_leave(cx);
                                    }
                                },
                            )),
                        ),
                    )
                    .into_any_element()
            }
        };
        Some(
            div()
                .id("group-info")
                .w_full()
                .h_full()
                .flex_none()
                .border_l_1()
                .border_color(rgb(theme::border()))
                .bg(rgb(theme::panel()))
                .overflow_y_scroll()
                .child(
                    div()
                        .pl_4()
                        .pr(px(108.))
                        .h(px(64.))
                        .flex()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(rgb(theme::border()))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .child(if self.info.receipts.is_some() {
                            "Message info"
                        } else {
                            "Chat info"
                        })
                        .child(frame::drag().flex_1().h_full())
                        .child(
                            div()
                                .id("close-info")
                                .cursor_pointer()
                                .text_color(rgb(theme::muted()))
                                .hover(|s| s.text_color(rgb(theme::text())))
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_info(cx)))
                                .child(icon(Icon::X, 18.)),
                        ),
                )
                .child(body)
                .into_any_element(),
        )
    }
}
