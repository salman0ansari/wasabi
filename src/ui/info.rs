//! The group info panel beside a group's messages: what the group says
//! about itself and who is in it, and, for admins, ways to change that.
use super::rt::round_button;
use super::*;
use crate::store::{GroupInfo, MemberReceipt};
use crate::wa::GroupAct;
use rune::Transition;

#[derive(Default)]
pub(super) struct InfoPanel {
    pub(super) open: bool,
    pub(super) items: Rc<Vec<Message>>,
    gallery: bool,
    /// Page boundaries let us go back without retaining decoded photos.
    cursors: Vec<(i64, i64)>,
    more: bool,
    loading: Option<Task>,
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

/// A quiet heading over a part of the panel.
fn heading(label: &'static str) -> El {
    col().px(20.).h(48.).justify_center().child(
        text(label)
            .font(style(14., 600.))
            .color(color(theme::muted())),
    )
}

/// The thick line between the panel's sections.
fn band() -> El {
    el().h(8.).fill(color(theme::chrome()))
}

/// A small text button.
fn small(key: impl Into<String>, label: &'static str, danger: bool) -> El {
    el().key(key.into())
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .h(32.)
        .px(12.)
        .center()
        .radius(999.)
        .hover_fill(color(theme::raised()))
        .press_scale(0.96)
        .child(text(label).font(style(14., 600.)).color(color(if danger {
            theme::danger()
        } else {
            theme::accent()
        })))
}

/// 16 px secondary text.
fn note(t: impl Into<String>) -> El {
    text(t.into())
        .font(style(16., 400.))
        .color(color(theme::muted()))
}

impl Wasabi {
    pub(super) fn toggle_info(&mut self, _tx: &mut Tx) {
        self.info.open = !self.info.open;
        // The page leaving stays on screen as it was last drawn.
        self.info.clear_details();
        if self.info.open {
            self.load_info();
        }
    }

    pub(super) fn back_from_info(&mut self, tx: &mut Tx) {
        if self.info.gallery && self.info.receipts.is_none() {
            self.info.gallery = false;
            self.info.cursors.clear();
            self.load_gallery();
        } else {
            self.toggle_info(tx);
        }
    }

    /// Show the panel on the open group.
    pub(super) fn open_info(&mut self, tx: &mut Tx) {
        if !self.info.open || self.info.receipts.is_some() {
            self.toggle_info(tx);
            if !self.info.open {
                self.toggle_info(tx);
            }
        }
    }

    pub(super) fn arm_leave(&mut self, _tx: &mut Tx) {
        self.info.leave_armed = true;
    }

    /// A group's invite link arrived, and is on the clipboard.
    pub(super) fn show_invite(&mut self, chat: String, link: String, tx: &mut Tx) {
        self.info.invite = Some((chat, link));
        self.open_info(tx);
    }

    /// The open group's description, as last read.
    pub(super) fn group_description(&self) -> Option<String> {
        let (chat, info) = self.info.info.as_ref()?;
        (self.selected.as_deref() == Some(chat.as_str()))
            .then(|| info.description.clone())
            .flatten()
    }

    fn group_command(&mut self, act: GroupAct, _tx: &mut Tx) {
        if let Some(chat) = self.selected.clone() {
            let _ = self.commands.send(Command::Group { chat, act });
        }
        self.info.member = None;
        self.info.leave_armed = false;
    }

    /// Show who has our message in this row.
    pub(super) fn show_receipts(&mut self, row: i64, _tx: &mut Tx) {
        self.info.open = true;
        self.info.receipts = Some((row, Rc::default()));
        self.load_info();
    }

    /// Re-read the open group's info, if the panel is showing.
    pub(super) fn load_info(&mut self) {
        if self.info.open
            && let Some((row, _)) = self.info.receipts
        {
            let paths = self.paths.clone();
            self.work(
                move || read(&paths, |s| s.receipts(row)),
                move |this, receipts, _| match receipts {
                    Ok(receipts) if this.info.receipts.as_ref().is_some_and(|(r, _)| *r == row) => {
                        this.info.receipts = Some((row, Rc::new(receipts)));
                    }
                    Ok(_) => {}
                    Err(e) => log::warn!("could not read receipts: {e:#}"),
                },
            )
            .detach();
        }
        if self.info.open && self.info.receipts.is_none() {
            self.load_gallery();
        }
        let Some(chat) = self.selected.clone().filter(|c| c.ends_with("@g.us")) else {
            self.info.info = None;
            return;
        };
        if !self.info.open {
            return;
        }
        let paths = self.paths.clone();
        let wanted = chat.clone();
        self.work(
            move || read(&paths, |s| s.group_info(&wanted)),
            move |this, info, _| {
                if this.selected.as_deref() != Some(chat.as_str()) {
                    return;
                }
                match info {
                    Ok(info) => this.info.info = info.map(|i| (chat, Rc::new(i))),
                    Err(e) => log::warn!("could not read group info: {e:#}"),
                }
            },
        )
        .detach();
    }

    /// The panel, when it's open on a group.
    pub(super) fn info_panel(&self, width: f32) -> Option<El> {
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
        let when = |ts: i64| {
            chrono::DateTime::from_timestamp(ts, 0)
                .map(|d| {
                    d.with_timezone(&chrono::Local)
                        .format("%-d %b, %-I:%M %P")
                        .to_string()
                })
                .unwrap_or_default()
        };
        let body = match (&self.info.receipts, info) {
            (Some((_, receipts)), _) => {
                let line = |r: &MemberReceipt, ts: i64| {
                    row()
                        .h(64.)
                        .px(20.)
                        .center_y()
                        .gap(15.)
                        .child(super::thread::avatar(&r.name))
                        .child(
                            text(r.name.clone())
                                .font(style(16., 400.))
                                .color(color(theme::text()))
                                .grow(1.)
                                .min_w(0.)
                                .truncate(),
                        )
                        .child(text(when(ts)).font(SMALL).color(color(theme::muted())))
                };
                let read: Vec<El> = receipts
                    .iter()
                    .filter_map(|r| r.read.map(|ts| line(r, ts)))
                    .collect();
                let delivered: Vec<El> = receipts
                    .iter()
                    .filter(|r| r.read.is_none())
                    .filter_map(|r| r.delivered.map(|ts| line(r, ts)))
                    .collect();
                let nothing = read.is_empty() && delivered.is_empty();
                col()
                    .when(!read.is_empty(), |d| {
                        d.child(heading("Read by")).children(read)
                    })
                    .when(!delivered.is_empty(), |d| {
                        d.child(heading("Delivered to")).children(delivered)
                    })
                    .when(nothing, |d| {
                        d.child(
                            text("No receipts yet. Phones that read it will show here.")
                                .font(BODY)
                                .color(color(theme::muted()))
                                .wrap()
                                .padding(20.),
                        )
                    })
            }
            (None, _) if self.info.gallery => self.gallery(width),
            (None, None) => self.summary(chat, None, width),
            (None, Some(info)) => {
                let admin = info.members.iter().any(|m| m.me && m.admin);
                let members: Vec<El> = info
                    .members
                    .iter()
                    .map(|m| {
                        let open =
                            admin && !m.me && self.info.member.as_deref() == Some(m.jid.as_str());
                        let jid = m.jid.clone();
                        let line = row()
                            .key(format!("member-{}", m.jid))
                            .when(admin && !m.me, |d| {
                                d.role("button")
                                    .label(m.name.clone())
                                    .focusable(true)
                                    .cursor(Cursor::Pointer)
                                    .hover_fill(color(theme::raised()))
                                    .on_press(move |this: &mut Wasabi| {
                                        this.info.member = (this.info.member.as_deref()
                                            != Some(jid.as_str()))
                                        .then(|| jid.clone());
                                    })
                            })
                            .h(64.)
                            .px(20.)
                            .center_y()
                            .gap(15.)
                            .child(self.portrait(&m.jid, &m.name, 40.))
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
                        let (promote, remove) = (m.jid.clone(), m.jid.clone());
                        let is_admin = m.admin;
                        col().child(line).when(open, |d| {
                            d.child(
                                row()
                                    .pb(8.)
                                    .pl(63.)
                                    .gap(4.)
                                    .child(
                                        small(
                                            format!("promote-{promote}"),
                                            if is_admin {
                                                "Dismiss as admin"
                                            } else {
                                                "Make admin"
                                            },
                                            false,
                                        )
                                        .on_press(
                                            move |this: &mut Wasabi, tx: &mut Tx| {
                                                let act = if is_admin {
                                                    GroupAct::Demote(promote.clone())
                                                } else {
                                                    GroupAct::Promote(promote.clone())
                                                };
                                                this.group_command(act, tx);
                                            },
                                        ),
                                    )
                                    .child(
                                        small(format!("remove-{remove}"), "Remove", true).on_press(
                                            move |this: &mut Wasabi, tx: &mut Tx| {
                                                this.group_command(
                                                    GroupAct::Remove(remove.clone()),
                                                    tx,
                                                );
                                            },
                                        ),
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
                col()
                    .child(self.summary(chat, Some(&info), width))
                    .child(band())
                    .child(
                        row()
                            .px(20.)
                            .h(48.)
                            .center_y()
                            .justify_between()
                            .child(
                                text("Participants")
                                    .font(style(14., 600.))
                                    .color(color(theme::muted())),
                            )
                            .child(
                                text(info.members.len().to_string())
                                    .font(style(14., 600.))
                                    .color(color(theme::muted())),
                            ),
                    )
                    .children(members)
                    .when(admin, |d| {
                        d.child(
                            row()
                                .px(12.)
                                .pt(8.)
                                .flex_wrap()
                                .gap(4.)
                                .child(small("info-add", "Add member", false).on_press(
                                    |this: &mut Wasabi, tx: &mut Tx| {
                                        if let Some(chat) = this.selected.clone() {
                                            this.open_picker(PickerMode::AddMember(chat), tx);
                                        }
                                    },
                                ))
                                .child(small("info-invite", "Invite link", false).on_press(
                                    |this: &mut Wasabi, tx: &mut Tx| {
                                        this.group_command(GroupAct::Invite(false), tx)
                                    },
                                )),
                        )
                    })
                    .when_some(invite, |d, link| {
                        d.child(heading("Invite link"))
                            .child(
                                text(link)
                                    .font(BODY)
                                    .color(color(theme::text()))
                                    .wrap_anywhere()
                                    .selectable(true)
                                    .px(20.),
                            )
                            .child(
                                row()
                                    .px(12.)
                                    .pt(4.)
                                    .gap(4.)
                                    .center_y()
                                    .child(
                                        text("Copied.")
                                            .font(SMALL)
                                            .color(color(theme::muted()))
                                            .px(4.),
                                    )
                                    .child(small("info-reset", "Reset link", true).on_press(
                                        |this: &mut Wasabi, tx: &mut Tx| {
                                            this.group_command(GroupAct::Invite(true), tx)
                                        },
                                    )),
                            )
                    })
                    .child(band())
                    .child(
                        row().px(8.).py(12.).child(
                            small(
                                "info-leave",
                                if armed {
                                    "Click again to leave the group"
                                } else {
                                    "Leave group"
                                },
                                true,
                            )
                            .on_press(
                                move |this: &mut Wasabi, tx: &mut Tx| {
                                    if armed {
                                        this.group_command(GroupAct::Leave, tx);
                                    } else {
                                        this.arm_leave(tx);
                                    }
                                },
                            ),
                        ),
                    )
            }
        };
        let subpage = self.info.gallery || self.info.receipts.is_some();
        let page = if self.info.gallery {
            self.info.cursors.len() + 1
        } else {
            0
        };
        let gallery_back = self.info.gallery && self.info.receipts.is_none();
        Some(
            col()
                .key("group-info")
                .w_full()
                .h_full()
                .border_sides([0., 0., 0., 1.], color(theme::border()))
                .fill(color(theme::panel()))
                .child(
                    row()
                        .pl(12.)
                        // Keep the fixed window controls clear.
                        .pr(102.)
                        .h(64.)
                        .center_y()
                        .gap(8.)
                        .border_sides([0., 0., 1., 0.], color(theme::border()))
                        .child(
                            round_button("close-info", "Close", Icon::X)
                                .on_press(|this: &mut Wasabi, tx: &mut Tx| this.toggle_info(tx)),
                        )
                        .when(gallery_back, |d| {
                            d.child(
                                round_button("back-info", "Back", Icon::ArrowLeft).on_press(
                                    |this: &mut Wasabi, tx: &mut Tx| this.back_from_info(tx),
                                ),
                            )
                        })
                        .child(
                            text(if self.info.receipts.is_some() {
                                "Message info"
                            } else if self.info.gallery {
                                "Shared items"
                            } else if chat.ends_with("@g.us") {
                                "Group info"
                            } else {
                                "Contact info"
                            })
                            .font(style(16., 500.))
                            .color(color(theme::text()))
                            .shrink()
                            .min_w(0.)
                            .truncate(),
                        )
                        .child(frame::drag(el().grow(1.).h_full())),
                )
                .child(
                    col()
                        .key(format!("info-body-{page}-{}", subpage as u8))
                        .grow(1.)
                        .min_h(0.)
                        .scroll(ScrollSpec::default())
                        .when(subpage, |d| {
                            d.transition(
                                Transition::offset(16., 0.).combined(Transition::opacity()),
                            )
                        })
                        .child(body),
                ),
        )
    }
}

impl Wasabi {
    fn load_gallery(&mut self) {
        let Some(chat) = self.selected.clone() else {
            return;
        };
        let paths = self.paths.clone();
        let limit = if self.info.gallery { 18 } else { 6 };
        let before = self.info.cursors.last().copied();
        self.info.loading = Some(self.work(
            move || read(&paths, |s| s.shared(&chat, before, limit + 1)),
            move |this, page, _| {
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
            },
        ));
    }

    fn gallery(&self, width: f32) -> El {
        let all = self.info.gallery;
        let side = ((width - 48.) / 3.).floor();
        let mut grid = row().key("gallery-grid").flex_wrap().gap(4.);
        for m in self
            .info
            .items
            .iter()
            .take(if all { usize::MAX } else { 6 })
        {
            if m.kind == Kind::Image {
                grid = grid.child(media::tile(self, m, Some((side, side))).radius(10.));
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
                col()
                    .key(format!("shared-item-{}", m.row))
                    .role("button")
                    .label(label.clone())
                    .focusable(true)
                    .size(side, side)
                    .padding(4.)
                    .radius(10.)
                    .fill(color(theme::raised()))
                    .hover_fill(color(theme::selected()))
                    .cursor(Cursor::Pointer)
                    .press_scale(0.96)
                    .gap(4.)
                    .center()
                    .child(icon(symbol, 24.))
                    .child(
                        text(label)
                            .font(SMALL)
                            .color(color(theme::text()))
                            .max_w_full()
                            .truncate(),
                    )
                    .on_press(move |this: &mut Wasabi, tx: &mut Tx| {
                        if let Some(link) = &item.details.link {
                            let _ = tx.open_url(&link.url);
                        } else {
                            this.get_file(&item, item.kind == Kind::Document, tx);
                        }
                    }),
            );
        }
        let empty = self.info.items.is_empty();
        let loading = self.info.loading.is_some();
        col()
            .px(20.)
            .pb(12.)
            .child(
                row()
                    .h(48.)
                    .justify_between()
                    .center_y()
                    .child(
                        text("Media, links and docs")
                            .font(style(14., 600.))
                            .color(color(theme::muted())),
                    )
                    .when(!all && !empty, |d| {
                        d.child(
                            row()
                                .key("show-gallery")
                                .role("button")
                                .label("Show all")
                                .focusable(true)
                                .cursor(Cursor::Pointer)
                                .press_scale(0.96)
                                .h(32.)
                                .px(8.)
                                .radius(999.)
                                .hover_fill(color(theme::raised()))
                                .center_y()
                                .child(
                                    text("Show all")
                                        .font(style(14., 600.))
                                        .color(color(theme::accent())),
                                )
                                .child(icon(Icon::ChevronRight, 16.).color(color(theme::accent())))
                                .on_press(|this: &mut Wasabi| {
                                    this.info.gallery = true;
                                    this.load_gallery();
                                }),
                        )
                    }),
            )
            .when(empty, |d| {
                d.child(
                    text(if loading {
                        "Loading…"
                    } else {
                        "No shared items yet"
                    })
                    .font(BODY)
                    .color(color(theme::muted())),
                )
            })
            .child(grid)
            .when(
                all && (self.info.more || !self.info.cursors.is_empty()),
                |d| {
                    let button = |label: &'static str| {
                        el().key(label)
                            .role("button")
                            .label(label)
                            .focusable(true)
                            .py(8.)
                            .px(8.)
                            .radius(999.)
                            .cursor(Cursor::Pointer)
                            .hover_fill(color(theme::raised()))
                            .press_scale(0.96)
                            .child(text(label).font(BODY).color(color(theme::accent())))
                    };
                    d.child(
                        row()
                            .justify_between()
                            .when(!self.info.cursors.is_empty(), |d| {
                                d.child(button("Newer").on_press(|this: &mut Wasabi| {
                                    if this.info.loading.is_none() {
                                        this.info.cursors.pop();
                                        this.info.items = Rc::default();
                                        this.load_gallery();
                                    }
                                }))
                            })
                            .when(self.info.more && !empty, |d| {
                                d.child(button("Older").on_press(|this: &mut Wasabi| {
                                    if this.info.loading.is_none()
                                        && let Some(last) = this.info.items.last()
                                    {
                                        this.info.cursors.push((last.ts, last.row));
                                        this.info.items = Rc::default();
                                        this.load_gallery();
                                    }
                                }))
                            }),
                    )
                },
            )
    }

    fn summary(&self, chat: &str, group: Option<&GroupInfo>, width: f32) -> El {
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
        let line = |symbol: Icon, label: &'static str| {
            row()
                .key(label)
                .px(20.)
                .h(56.)
                .center_y()
                .gap(20.)
                .child(icon(symbol, 24.))
                .child(
                    text(label)
                        .font(style(16., 400.))
                        .color(color(theme::text()))
                        .grow(1.)
                        .min_w(0.)
                        .truncate(),
                )
        };
        col()
            .child(
                col()
                    .items_center()
                    .px(20.)
                    .pt(24.)
                    .pb(20.)
                    .gap(4.)
                    .child(self.portrait(chat, &name, 120.))
                    .child(
                        row()
                            .max_w_full()
                            .mt(12.)
                            .center_y()
                            .gap(8.)
                            .child(
                                text(name)
                                    .font(style(22., 400.))
                                    .color(color(theme::text()))
                                    .truncate(),
                            )
                            .when(admin, |d| {
                                d.child(
                                    el().key("rename-chat")
                                        .size(32., 32.)
                                        .center()
                                        .radius(999.)
                                        .role("button")
                                        .label("Rename")
                                        .focusable(true)
                                        .cursor(Cursor::Pointer)
                                        .hover_fill(color(theme::raised()))
                                        .press_scale(0.96)
                                        .child(icon(Icon::Pencil, 20.))
                                        .on_press(|this: &mut Wasabi, tx: &mut Tx| {
                                            if let Some(c) = this.selected_chat() {
                                                let (jid, name) = (c.jid.clone(), c.name.clone());
                                                this.ask(prompt::Ask::Rename(jid), &name, tx);
                                            }
                                        }),
                                )
                            }),
                    )
                    .child(note(subtitle))
                    .when_some(created, |d, date| d.child(note(date)))
                    .when_some(description.clone(), |d, about| {
                        d.child(super::thread::rich_text(-1, &about).max_w_full())
                    })
                    .when(admin, |d| {
                        let label = if description.is_some() {
                            "Edit description"
                        } else {
                            "Add description"
                        };
                        d.child(
                            el().key("info-describe")
                                .role("button")
                                .label(label)
                                .focusable(true)
                                .h(32.)
                                .px(12.)
                                .center()
                                .radius(999.)
                                .mt(4.)
                                .cursor(Cursor::Pointer)
                                .hover_fill(color(theme::raised()))
                                .press_scale(0.96)
                                .child(
                                    text(label)
                                        .font(style(14., 600.))
                                        .color(color(theme::accent())),
                                )
                                .on_press(|this: &mut Wasabi, tx: &mut Tx| {
                                    if let Some(jid) = this.selected.clone() {
                                        let now = this.group_description().unwrap_or_default();
                                        this.ask(prompt::Ask::Describe(jid), &now, tx);
                                    }
                                }),
                        )
                    }),
            )
            .child(band())
            .child(self.gallery(width))
            .child(band())
            .child(
                line(Icon::Star, "Starred messages")
                    .opacity(0.58)
                    .child(icon(Icon::ChevronRight, 20.)),
            )
            .child(
                line(Icon::Bell, "Mute notifications")
                    .when(selected.is_some(), |d| {
                        d.role("switch")
                            .label("Mute notifications")
                            .focusable(true)
                            .cursor(Cursor::Pointer)
                            .hover_fill(color(theme::raised()))
                            .on_press(|this: &mut Wasabi| {
                                this.act_on_open_chat(|c| {
                                    ChatAction::Mute(if c.muted { 0 } else { -1 })
                                })
                            })
                    })
                    .child(
                        row()
                            .size(42., 23.)
                            .padding(2.)
                            .radius(11.5)
                            .when(muted, |d| d.justify_end())
                            .fill(color(if muted {
                                theme::accent()
                            } else {
                                theme::border()
                            }))
                            .child(
                                el().key("mute-thumb")
                                    .size(19., 19.)
                                    .radius(9.5)
                                    .fill(color(0xffffff))
                                    .shadow(1., 2., color(0x000000).alpha(0.1))
                                    .motion(rune::tok::motion::SNAPPY),
                            ),
                    ),
            )
    }
}
