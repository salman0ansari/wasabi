//! Navigation stays independent of the current conversation.
use super::*;

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Page {
    #[default]
    Chats,
    Settings,
    Profile,
    Updates,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Filter {
    #[default]
    All,
    Unread,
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
            Self::Groups => c.is_group,
            Self::Pinned => c.pinned,
            Self::Muted => c.muted,
            Self::Direct => !c.is_group,
        }
    }
}

impl Wasabi {
    pub(super) fn rail(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let standard = !self.plugins.open && self.page == Page::Chats;
        let item = |id: &'static str, name: Icon, selected: bool| {
            motion::button(id, cx)
                .size(px(46.))
                .flex_none()
                .rounded(px(13.))
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .when(selected, |d| {
                    d.bg(rgb(theme::selected()))
                        .text_color(rgb(theme::accent()))
                })
                .when(!selected, |d| {
                    d.hover(|s| s.bg(rgb(theme::raised())).text_color(rgb(theme::text())))
                })
                .child(self.motion.icon(id, name, 23.).text_color(rgb(if selected {
                    theme::accent()
                } else {
                    theme::muted()
                })))
        };
        let disabled = |name| {
            div()
                .flex()
                .items_center()
                .justify_center()
                .size(px(46.))
                .flex_none()
                .opacity(0.55)
                .child(icon(name, 22.))
        };
        div()
            .w(px(80.))
            .h_full()
            .flex_none()
            .bg(rgb(theme::panel()))
            .flex()
            .flex_col()
            .items_center()
            .py_4()
            .gap(px(13.))
            .text_color(rgb(theme::muted()))
            .child(
                item(
                    "chats",
                    Icon::MessageCircleMore,
                    standard && !self.show_archived,
                )
                .on_click(cx.listener(|this, _, _, cx| this.navigate(Page::Chats, false, cx))),
            )
            .child(
                item(
                    "updates-rail",
                    Icon::CircleDashed,
                    !self.plugins.open && self.page == Page::Updates,
                )
                .on_click(cx.listener(|this, _, _, cx| this.navigate(Page::Updates, false, cx))),
            )
            .child(disabled(Icon::Phone))
            .child(disabled(Icon::Users))
            .child(disabled(Icon::Star))
            .child(
                item("archive", Icon::Archive, standard && self.show_archived)
                    .on_click(cx.listener(|this, _, _, cx| this.navigate(Page::Chats, true, cx))),
            )
            .child(frame::drag().flex_1().w_full())
            .child(
                item("plugins-rail", Icon::Puzzle, self.plugins.open)
                    .on_click(cx.listener(|this, _, _, cx| this.open_plugins(cx))),
            )
            .child(
                item(
                    "settings-rail",
                    Icon::Settings,
                    !self.plugins.open && self.page == Page::Settings,
                )
                .on_click(cx.listener(|this, _, _, cx| this.navigate(Page::Settings, false, cx))),
            )
            .child(
                div()
                    .id("profile-rail")
                    .cursor_pointer()
                    .rounded_full()
                    .p_1()
                    .hover(|s| s.bg(rgb(theme::raised())))
                    .child(self.own_photo(36., cx))
                    .on_click(
                        cx.listener(|this, _, _, cx| this.navigate(Page::Profile, false, cx)),
                    ),
            )
    }

    pub(super) fn navigate(&mut self, page: Page, archive: bool, cx: &mut Context<Self>) {
        if page == Page::Updates {
            self.refresh_updates();
        }
        self.page = page;
        self.plugins.open = false;
        self.show_archived = archive;
        self.chat_filter = Filter::All;
        self.more_filters = false;
        self.unlink_armed = false;
        self.popup = None;
        self.rebuild_inbox();
        self.focus_window = true;
        cx.notify();
    }

    pub(super) fn preferences(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let row = |id: &'static str, name, label: &str| {
            div()
                .id(id)
                .p_3()
                .rounded_lg()
                .flex()
                .items_center()
                .gap_3()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(theme::raised())))
                .child(icon(name, 18.))
                .child(label.to_string())
        };
        let profile = self.page == Page::Profile;
        div()
            .flex()
            .flex_col()
            .p_4()
            .gap_3()
            .child(
                frame::drag()
                    .text_lg()
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(if profile { "Profile" } else { "Settings" }),
            )
            .when(profile, |d| {
                d.child(
                    div()
                        .flex()
                        .flex_col()
                        .items_center()
                        .py_5()
                        .gap_3()
                        .child(self.own_photo(94., cx))
                        .child("You")
                        .when_some(self.own_jid.as_deref(), |d, jid| {
                            d.child(
                                div()
                                    .text_color(rgb(theme::muted()))
                                    .child(crate::store::display_jid(jid)),
                            )
                        }),
                )
                .child(muted("Manage your profile on your phone."))
            })
            .when(!profile, |d| {
                d.child(
                    row(
                        "appearance",
                        if self.settings.dark_mode {
                            Icon::Sun
                        } else {
                            Icon::Moon
                        },
                        if self.settings.dark_mode {
                            "Use light theme"
                        } else {
                            "Use dark theme"
                        },
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.settings.dark_mode = !this.settings.dark_mode;
                        this.set_theme(theme::load(this.settings.dark_mode), cx);
                        if let Err(e) = this.settings.save() {
                            log::warn!("Could not save theme: {e}");
                        }
                        cx.notify();
                    })),
                )
                .when(self.has_tray, |d| {
                    d.child(
                        row(
                            "tray-preference",
                            Icon::Archive,
                            if self.settings.close_to_tray {
                                "Close to tray · On"
                            } else {
                                "Close to tray · Off"
                            },
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_close_to_tray(cx))),
                    )
                })
                .child(
                    row(
                        "unlink",
                        Icon::LogOut,
                        if self.unlink_armed {
                            "Confirm unlink and delete local data"
                        } else {
                            "Unlink this device"
                        },
                    )
                    .text_color(rgb(theme::danger()))
                    .on_click(cx.listener(|this, _, _, cx| this.unlink(cx))),
                )
            })
    }

    pub(super) fn filters(&self, cx: &mut Context<Self>) -> impl IntoElement {
        use Filter::*;
        let chip = |label: &'static str, filter: Option<Filter>| {
            let selected = filter == Some(self.chat_filter);
            let pressure = self.motion.pressure(label);
            if filter.is_some() {
                motion::button(label, cx)
            } else {
                div().id(label)
            }
            .h(px(32.))
            .px(px(12. + label.len() as f32 * pressure * 0.25))
            .flex()
            .items_center()
            .rounded_full()
            .text_size(px(13. - pressure))
            .font_weight(gpui::FontWeight::MEDIUM)
            .bg(rgb(if selected {
                theme::bubble_out()
            } else {
                theme::raised()
            }))
            .when(filter.is_none(), |d| d.opacity(0.53))
            .when_some(filter, |d, f| {
                d.cursor_pointer()
                    .hover(|s| s.bg(rgb(theme::selected())))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.chat_filter = f;
                        this.more_filters = false;
                        this.rebuild_inbox();
                        cx.notify();
                    }))
            })
            .child(label)
        };
        let extra = matches!(self.chat_filter, Pinned | Muted | Direct);
        let progress = self.motion.filters.value;
        div()
            .flex()
            .flex_col()
            .gap(px(8. * progress))
            .border_b_1()
            .border_color(rgb(theme::border()))
            .pb(px(14.))
            .child(
                div()
                    .px_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(chip("All", Some(All)))
                    .child(chip("Unread", Some(Unread)))
                    .child(chip("Favorites", None))
                    .child(chip("Groups", Some(Groups)))
                    .child(
                        motion::button("more-filters", cx)
                            .p_1()
                            .rounded_md()
                            .cursor_pointer()
                            .when(extra || self.more_filters, |d| {
                                d.bg(rgb(theme::bubble_out()))
                            })
                            .child(self.motion.icon("more-filters", Icon::ListFilter, 18.))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.more_filters = !this.more_filters;
                                cx.notify();
                            })),
                    ),
            )
            .when(progress > 0., |d| {
                d.child(
                    div()
                        .h(px(32. * progress))
                        .overflow_hidden()
                        .opacity(progress)
                        .px_3()
                        .flex()
                        .gap_2()
                        .child(chip("Pinned", Some(Pinned)))
                        .child(chip("Muted", Some(Muted)))
                        .child(chip("Direct", Some(Direct))),
                )
            })
    }
}
