//! The group info panel beside a group's messages: what the group says
//! about itself and who is in it, and, for admins, ways to change that.
use super::*;
use crate::store::{GroupInfo, MemberReceipt};
use crate::wa::GroupAct;

#[derive(Default)]
pub(super) struct InfoPanel {
    pub(super) open: bool,
    pub(super) items: Rc<Vec<Message>>,
    gallery: bool,
    /// Page boundaries let us go back without retaining decoded photos.
    cursors: Vec<(i64, i64)>,
    more: bool,
    loading: Option<gpui::Task<()>>,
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

impl InfoPanel {
    pub(super) fn clear_details(&mut self) {
        self.gallery = false;
        self.cursors.clear();
        self.loading = None;
        if !self.items.is_empty() {
            self.items = Rc::default();
        }
        self.receipts = None;
        self.member = None;
        self.leave_armed = false;
    }
}

impl Wasabi {
    pub(super) fn toggle_info(&mut self, cx: &mut Context<Self>) {
        self.info.open = !self.info.open;
        if self.info.open {
            self.info.clear_details();
            self.load_info(cx);
        } else {
            // Keep the visible page until the panel slides out.
            self.info.loading = None;
        }
        cx.notify();
    }

    pub(super) fn back_from_info(&mut self, cx: &mut Context<Self>) {
        if self.info.gallery && self.info.receipts.is_none() {
            self.info.gallery = false;
            self.info.cursors.clear();
            self.load_gallery(cx);
            cx.notify();
        } else {
            self.toggle_info(cx);
        }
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
        if self.info.open
            && let Some((row, _)) = self.info.receipts
        {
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
        if self.info.open && self.info.receipts.is_none() {
            self.load_gallery(cx);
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
    pub(super) fn info_panel(
        &self,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        use gpui::AnimationExt;
        let chat = self.selected.as_deref()?;
        if !self.info.open && self.motion.info.value == 0. {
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
            (None, _) if self.info.gallery => self.gallery(width, window, cx).into_any_element(),
            (None, None) => self
                .summary(chat, None, width, window, cx)
                .into_any_element(),
            (None, Some(info)) => {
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
                            .child(self.portrait(&m.jid, &m.name, 32., cx))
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
                                        .child("Group Admin"),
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
                    .child(self.summary(chat, Some(&info), width, window, cx))
                    .child(
                        div()
                            .px_4()
                            .pt_3()
                            .pb_1()
                            .flex()
                            .justify_between()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Participants")
                            .child(
                                div()
                                    .text_color(rgb(theme::muted()))
                                    .child(info.members.len().to_string()),
                            ),
                    )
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
        // Keep the fixed window controls clear as this page enters.
        let visible = width * self.motion.info.value;
        let title_opacity = ((visible - 238.) / 48.).clamp(0., 1.);
        let subpage = self.info.gallery || self.info.receipts.is_some();
        Some(
            div()
                .id("group-info")
                .w_full()
                .h_full()
                .flex_none()
                .border_l_1()
                .border_color(rgb(theme::border()))
                .bg(rgb(theme::panel()))
                .flex()
                .flex_col()
                .child(
                    div()
                        .pl_4()
                        .pr(px(102.))
                        .opacity(title_opacity)
                        .h(px(64.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_between()
                        .border_b_1()
                        .border_color(rgb(theme::border()))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                        .when(self.info.gallery && self.info.receipts.is_none(), |d| {
                            d.child(
                                motion::button("back-info", cx)
                                    .pr_2()
                                    .cursor_pointer()
                                    .on_click(cx.listener(|this, _, _, cx| this.back_from_info(cx)))
                                    .child(self.motion.icon("back-info", Icon::ArrowLeft, 18.)),
                            )
                        })
                        .child(if self.info.receipts.is_some() {
                            "Message info"
                        } else if self.info.gallery {
                            "Shared items"
                        } else {
                            "Chat info"
                        })
                        .child(frame::drag().flex_1().h_full())
                        .child(
                            motion::button("close-info", cx)
                                .size(px(30.))
                                .rounded_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .opacity((1. - (width - visible) / 12.).clamp(0., 1.))
                                .cursor_pointer()
                                .text_color(rgb(theme::muted()))
                                .hover(|s| {
                                    s.bg(rgb(theme::raised())).text_color(rgb(theme::text()))
                                })
                                .on_click(cx.listener(|this, _, _, cx| this.toggle_info(cx)))
                                .child(self.motion.icon("close-info", Icon::X, 18.)),
                        ),
                )
                .child(
                    div()
                        .id((
                            "info-body",
                            if self.info.gallery {
                                self.info.cursors.len() + 1
                            } else {
                                0
                            },
                        ))
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .child(body)
                        .with_animation(
                            ("info-page", subpage as usize),
                            motion::BUTTON.animation(),
                            move |d, t| {
                                if subpage {
                                    d.relative().left(px(16. * (1. - t))).opacity(t)
                                } else {
                                    d
                                }
                            },
                        ),
                )
                .into_any_element(),
        )
    }
}

impl Wasabi {
    fn load_gallery(&mut self, cx: &mut Context<Self>) {
        let Some(chat) = self.selected.clone() else {
            return;
        };
        let paths = self.paths.clone();
        let limit = if self.info.gallery { 18 } else { 6 };
        let before = self.info.cursors.last().copied();
        self.info.loading = Some(cx.spawn(async move |this, cx| {
            let page = cx
                .background_executor()
                .spawn(async move { read(&paths, |s| s.shared(&chat, before, limit + 1)) })
                .await;
            this.update(cx, |this, cx| {
                match page {
                    Ok(mut items) => {
                        this.info.more = items.len() > limit;
                        items.truncate(limit);
                        if this.viewer.as_ref().is_some_and(|v| {
                            v.still_present(&this.info.items)
                                && !v.still_present(&items)
                                && !this
                                    .thread
                                    .as_ref()
                                    .is_some_and(|t| v.still_present(&t.messages))
                        }) {
                            this.viewer = None;
                        }
                        this.info.items = Rc::new(items);
                    }
                    Err(e) => log::warn!("could not read shared items: {e:#}"),
                }
                this.info.loading = None;
                cx.notify();
            })
            .ok();
        }));
    }

    fn gallery(&self, width: f32, window: &mut Window, cx: &mut Context<Self>) -> gpui::Div {
        let all = self.info.gallery;
        let side = ((width - 44.) / 3.).floor();
        let view = cx.weak_entity();
        let mut grid = div().id("gallery-grid").flex().flex_wrap().gap(px(4.));
        for m in self
            .info
            .items
            .iter()
            .take(if all { usize::MAX } else { 6 })
        {
            if m.kind == Kind::Image {
                grid = grid.child(
                    media::tile(m, Some((side, side)), &self.commands, &view, window, cx)
                        .rounded(px(10.)),
                );
                continue;
            }
            let (symbol, label) = match m.kind {
                Kind::Video => (Icon::Play, "Video".to_owned()),
                Kind::Document => (
                    Icon::FileText,
                    m.details
                        .filename
                        .clone()
                        .unwrap_or_else(|| "Document".into()),
                ),
                _ => (
                    Icon::Link,
                    m.details
                        .link
                        .as_ref()
                        .map(|l| l.host.clone())
                        .unwrap_or_default(),
                ),
            };
            let item = m.clone();
            grid = grid.child(
                div()
                    .id(("shared-item", m.row as u64))
                    .size(px(side))
                    .p_1()
                    .rounded(px(10.))
                    .bg(rgb(theme::raised()))
                    .hover(|s| s.bg(rgb(theme::selected())))
                    .cursor_pointer()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .items_center()
                    .justify_center()
                    .child(icon(symbol, 24.))
                    .child(div().max_w_full().truncate().text_xs().child(label))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if let Some(link) = &item.details.link {
                            cx.open_url(&link.url);
                        } else {
                            this.get_file(&item, item.kind == Kind::Document, cx);
                        }
                    })),
            );
        }
        let empty = self.info.items.is_empty();
        let loading = self.info.loading.is_some();
        div()
            .px(px(14.))
            .pb_3()
            .when(!all, |d| {
                d.rounded(px(14.))
                    .border_1()
                    .border_color(rgb(theme::border()))
            })
            .child(
                div()
                    .h(px(46.))
                    .flex()
                    .justify_between()
                    .items_center()
                    .text_size(px(13.))
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .child("Media, links and docs")
                    .when(!all && !empty, |d| {
                        d.child(
                            div()
                                .id("show-gallery")
                                .cursor_pointer()
                                .flex()
                                .items_center()
                                .text_color(rgb(theme::accent()))
                                .child("Show all")
                                .child(
                                    icon(Icon::ChevronRight, 16.).text_color(rgb(theme::accent())),
                                )
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.info.gallery = true;
                                    this.load_gallery(cx);
                                    cx.notify();
                                })),
                        )
                    }),
            )
            .when(empty, |d| {
                d.child(
                    div()
                        .text_xs()
                        .text_color(rgb(theme::muted()))
                        .child(if loading {
                            "Loading…"
                        } else {
                            "No shared items yet"
                        }),
                )
            })
            .child(grid)
            .when(
                all && (self.info.more || !self.info.cursors.is_empty()),
                |d| {
                    let button = |label: &'static str| {
                        div()
                            .id(label)
                            .py_3()
                            .text_color(rgb(theme::accent()))
                            .cursor_pointer()
                            .child(label)
                    };
                    d.child(
                        div()
                            .flex()
                            .justify_between()
                            .when(!self.info.cursors.is_empty(), |d| {
                                d.child(button("Newer").on_click(cx.listener(|this, _, _, cx| {
                                    if this.info.loading.is_none() {
                                        this.info.cursors.pop();
                                        this.info.items = Rc::default();
                                        this.load_gallery(cx);
                                        cx.notify();
                                    }
                                })))
                            })
                            .when(self.info.more && !empty, |d| {
                                d.child(button("Older").on_click(cx.listener(|this, _, _, cx| {
                                    if this.info.loading.is_none()
                                        && let Some(last) = this.info.items.last()
                                    {
                                        this.info.cursors.push((last.ts, last.row));
                                        this.info.items = Rc::default();
                                        this.load_gallery(cx);
                                        cx.notify();
                                    }
                                })))
                            }),
                    )
                },
            )
    }

    fn summary(
        &self,
        chat: &str,
        group: Option<&GroupInfo>,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let selected = self.selected_chat();
        let name = selected
            .map(|c| c.name.clone())
            .or_else(|| self.thread.as_ref().map(|t| t.name.to_string()))
            .unwrap_or_else(|| crate::store::display_jid(chat));
        let muted = selected.is_some_and(|c| c.muted);
        let admin = group.is_some_and(|g| g.members.iter().any(|m| m.me && m.admin));
        let description = group
            .and_then(|g| g.description.clone())
            .filter(|s| !s.is_empty());
        let subtitle = if let Some(g) = group {
            match g.members.len() {
                1 => "Group  ·  1 participant".into(),
                n => format!("Group  ·  {n} participants"),
            }
        } else if chat.ends_with("@g.us") {
            "Group".into()
        } else {
            crate::store::display_jid(chat)
        };
        let created = group
            .and_then(|g| g.created)
            .and_then(|t| chrono::DateTime::from_timestamp(t, 0))
            .map(|t| {
                t.with_timezone(&chrono::Local)
                    .format("Created %-m/%-d/%Y")
                    .to_string()
            });
        let row = |symbol, label: &'static str| {
            div()
                .id(label)
                .px_4()
                .h(px(44.))
                .flex()
                .items_center()
                .gap_3()
                .border_b_1()
                .border_color(rgb(theme::border()))
                .text_size(px(13.))
                .child(
                    icon(symbol, 18.)
                        .when(label == "Starred messages", |i| i.text_color(rgb(0xf6aa16))),
                )
                .child(div().flex_1().child(label))
        };
        div()
            .child(
                div()
                    .flex()
                    .flex_col()
                    .items_center()
                    .px_4()
                    .pt_4()
                    .pb_5()
                    .gap_1()
                    .child(self.portrait(chat, &name, 94., cx))
                    .child(
                        div()
                            .flex()
                            .max_w_full()
                            .mt_1()
                            .items_center()
                            .gap_2()
                            .text_base()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(div().min_w_0().truncate().child(name))
                            .when(admin, |d| {
                                d.child(
                                    div()
                                        .id("rename-chat")
                                        .cursor_pointer()
                                        .child(icon(Icon::Pencil, 15.))
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            if let Some(c) = this.selected_chat() {
                                                let name = c.name.clone();
                                                this.ask(
                                                    prompt::Ask::Rename(c.jid.clone()),
                                                    &name,
                                                    cx,
                                                );
                                            }
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(rgb(theme::muted()))
                            .child(subtitle),
                    )
                    .when_some(created, |d, date| {
                        d.child(
                            div()
                                .text_size(px(13.))
                                .text_color(rgb(theme::muted()))
                                .child(date),
                        )
                    })
                    .when_some(description.clone(), |d, text| {
                        d.child(div().text_sm().child(super::rich_text(-1, &text)))
                    })
                    .when(admin, |d| {
                        d.child(
                            div()
                                .id("info-describe")
                                .mt_1()
                                .text_size(px(13.))
                                .text_color(rgb(theme::accent()))
                                .cursor_pointer()
                                .child(if description.is_some() {
                                    "Edit description"
                                } else {
                                    "Add description"
                                })
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if let Some(jid) = this.selected.clone() {
                                        let now = this.group_description().unwrap_or_default();
                                        this.ask(prompt::Ask::Describe(jid), &now, cx);
                                    }
                                })),
                        )
                    }),
            )
            .child(self.gallery(width, window, cx))
            .child(
                row(Icon::Star, "Starred messages")
                    .opacity(0.58)
                    .child(icon(Icon::ChevronRight, 16.)),
            )
            .child(
                row(Icon::Bell, "Mute notifications")
                    .when(selected.is_some(), |d| {
                        d.cursor_pointer()
                            .hover(|s| s.bg(rgb(theme::raised())))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.act_on_open_chat(
                                    |c| ChatAction::Mute(if c.muted { 0 } else { -1 }),
                                    cx,
                                )
                            }))
                    })
                    .child(
                        div()
                            .w(px(42.))
                            .h(px(23.))
                            .p(px(2.))
                            .rounded_full()
                            .flex()
                            .bg(rgb(if muted {
                                theme::accent()
                            } else {
                                theme::border()
                            }))
                            .child(
                                div()
                                    .size(px(19.))
                                    .relative()
                                    .left(px(19. * self.motion.mute.value))
                                    .rounded_full()
                                    .bg(rgb(0xffffff))
                                    .shadow_sm(),
                            ),
                    ),
            )
    }
}
