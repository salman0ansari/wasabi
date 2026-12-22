//! Navigation stays independent of the current conversation.
use rune::{ScrollSpec, Transition};

use super::rt::header;
use super::*;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Page {
    #[default]
    Chats,
    Settings,
    Profile,
    Updates,
    /// Starred messages from every chat.
    Starred,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Filter {
    #[default]
    All,
    Unread,
    Favourites,
    Groups,
    Pinned,
    Muted,
    Direct,
}

impl Filter {
    pub fn matches(self, c: &ChatSummary) -> bool {
        match self {
            Self::All => true,
            Self::Unread => c.unread > 0,
            Self::Favourites => c.favorite,
            Self::Groups => c.is_group,
            Self::Pinned => c.pinned,
            Self::Muted => c.muted,
            Self::Direct => !c.is_group,
        }
    }
}

/// One button of the rail.
fn item(key: &'static str, label: &'static str, name: Icon, selected: bool) -> El {
    el().key(key)
        .size(40., 40.)
        .radius(20.)
        .center()
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .press_scale(0.96)
        .when(selected, |d| d.fill(color(theme::selected())))
        .when(!selected, |d| d.hover_fill(color(theme::raised())))
        .child(icon(name, 20.).color(color(if selected {
            theme::text()
        } else {
            theme::muted()
        })))
}

impl Wasabi {
    pub(super) fn rail(&self) -> El {
        let standard = !self.plugins.open && self.page == Page::Chats;
        col()
            .w(layout::RAIL)
            .h_full()
            .fill(color(theme::chrome()))
            .items_center()
            // Level with the title beside it.
            .pt(12.)
            .pb(10.)
            .gap(4.)
            .child(
                item(
                    "chats-rail",
                    "Chats",
                    Icon::MessageCircleMore,
                    standard && !self.show_archived,
                )
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.navigate(Page::Chats, false, tx)),
            )
            .child(
                item(
                    "updates-rail",
                    "Updates",
                    Icon::CircleDashed,
                    !self.plugins.open && self.page == Page::Updates,
                )
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.navigate(Page::Updates, false, tx)),
            )
            .child(
                item(
                    "archive-rail",
                    "Archived chats",
                    Icon::Archive,
                    standard && self.show_archived,
                )
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.navigate(Page::Chats, true, tx)),
            )
            .child(frame::drag(el().grow(1.).w_full()))
            .child(
                item("plugins-rail", "Plugins", Icon::Puzzle, self.plugins.open)
                    .on_press(|s: &mut Wasabi, tx: &mut Tx| s.open_plugins(tx)),
            )
            .child(
                item(
                    "settings-rail",
                    "Settings",
                    Icon::Settings,
                    !self.plugins.open && self.page == Page::Settings,
                )
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.navigate(Page::Settings, false, tx)),
            )
            .child(
                el().key("profile-rail")
                    .role("button")
                    .label("Profile")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .radius(999.)
                    .padding(4.)
                    .when(!self.plugins.open && self.page == Page::Profile, |d| {
                        d.fill(color(theme::selected()))
                    })
                    .hover_fill(color(theme::raised()))
                    .child(self.own_photo(28.))
                    .on_press(|s: &mut Wasabi, tx: &mut Tx| s.navigate(Page::Profile, false, tx)),
            )
    }

    pub(super) fn navigate(&mut self, page: Page, archive: bool, tx: &mut Tx) {
        if page == Page::Updates {
            self.refresh_updates();
        }
        if page == Page::Starred {
            self.load_starred();
        }
        self.page = page;
        self.plugins.open = false;
        self.show_archived = archive;
        self.chat_filter = Filter::All;
        self.more_filters = false;
        self.unlink_armed = false;
        self.popup = None;
        self.rebuild_inbox();
        tx.blur();
    }

    pub(super) fn preferences(&self) -> El {
        let profile = self.page == Page::Profile;
        let body = if profile {
            self.profile_card()
        } else {
            self.settings_list()
        };
        col()
            .grow(1.)
            .min_h(0.)
            .child(header(None, if profile { "Profile" } else { "Settings" }))
            .child(
                col()
                    .key("preferences-body")
                    .grow(1.)
                    .min_h(0.)
                    .scroll(ScrollSpec::default())
                    .child(body),
            )
    }

    /// Who we are, as others see it: photo, name and number.
    fn profile_card(&self) -> El {
        col()
            .items_center()
            .px(20.)
            .py(20.)
            .gap(4.)
            .child(self.own_photo(120.))
            .child(
                text(self.own_name.clone().unwrap_or_else(|| "You".into()))
                    .font(style(22., 400.))
                    .color(color(theme::text()))
                    .truncate()
                    .max_w_full()
                    .mt(12.),
            )
            .when_some(self.own_jid.as_deref(), |d, jid| {
                d.child(
                    text(crate::store::display_jid(jid))
                        .font(style(16., 400.))
                        .color(color(theme::muted())),
                )
            })
            .child(muted("Manage your profile on your phone.").wrap().mt(16.))
    }

    pub(super) fn filters(&self) -> El {
        use Filter::*;
        // How many chats wait there, where that says something.
        let waiting = |filter: Filter| match filter {
            Unread | Favourites => self
                .chats
                .iter()
                .filter(|c| !c.archived && c.unread > 0 && filter.matches(c))
                .count(),
            _ => 0,
        };
        let chip = |label: &'static str, filter: Filter| {
            let selected = filter == self.chat_filter;
            let count = waiting(filter);
            let tint = color(if selected {
                theme::on_chosen()
            } else {
                theme::muted()
            });
            row()
                .key(format!("filter-{label}"))
                .h(32.)
                .px(12.)
                .gap(4.)
                .center()
                .radius(999.)
                .border(1., color(theme::border()))
                .when(selected, |d| d.fill(color(theme::chosen())))
                .role("button")
                .label(label)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .when(!selected, |d| d.hover_fill(color(theme::raised())))
                .press_scale(0.96)
                .on_press(move |s: &mut Wasabi| {
                    s.chat_filter = filter;
                    s.more_filters = false;
                    s.rebuild_inbox();
                })
                .child(text(label).font(style(14., 600.)).color(tint))
                .when(count > 0, |d| {
                    d.child(
                        text(count.to_string())
                            .font(style(12., 600.))
                            .color(tint)
                            .pt(1.),
                    )
                })
        };
        // A narrow list has no room for the fourth chip: it joins the others.
        let width = self.window.get().0;
        let list = layout::Layout::new(width, self.placement.inbox, self.placement.info).inbox;
        // The counts take room too: a gap and about 7 px a digit.
        let counts: f32 = [Unread, Favourites]
            .map(waiting)
            .into_iter()
            .filter(|&n| n > 0)
            .map(|n| 4. + 7. * n.to_string().len() as f32)
            .sum();
        let narrow = list < 384. + counts;
        let extra = matches!(self.chat_filter, Pinned | Muted | Direct)
            || (narrow && self.chat_filter == Groups);
        let more = extra || self.more_filters;
        col()
            .gap(8.)
            .pb(8.)
            .child(
                row()
                    .px(20.)
                    .center_y()
                    .gap(8.)
                    .child(
                        // A narrow list scrolls them sideways.
                        row()
                            .key("filters")
                            .min_w(0.)
                            .shrink()
                            .gap(8.)
                            .scroll_x()
                            .child(chip("All", All))
                            .child(chip("Unread", Unread))
                            .child(chip("Favourites", Favourites))
                            .when(!narrow, |d| d.child(chip("Groups", Groups))),
                    )
                    .child(
                        el().key("more-filters")
                            .size(36., 32.)
                            .center()
                            .radius(999.)
                            .border(1., color(theme::border()))
                            .role("button")
                            .label("More filters")
                            .focusable(true)
                            .cursor(Cursor::Pointer)
                            .press_scale(0.96)
                            .when(more, |d| d.fill(color(theme::chosen())))
                            .child(icon(Icon::ChevronDown, 16.))
                            .on_press(|s: &mut Wasabi| s.more_filters = !s.more_filters),
                    ),
            )
            .when(more, |d| {
                d.child(
                    row()
                        .key("extra-filters")
                        .h(32.)
                        .px(20.)
                        .gap(8.)
                        .transition(Transition::opacity())
                        .when(narrow, |d| d.child(chip("Groups", Groups)))
                        .child(chip("Pinned", Pinned))
                        .child(chip("Muted", Muted))
                        .child(chip("Direct", Direct)),
                )
            })
    }
}
