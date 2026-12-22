//! The chat list, search results and starred messages.
use std::borrow::Cow;

use rune::{Effect, Transition, Vec2};

use super::thread::tick;
use super::*;

/// Height of a chat in the list.
const CHAT_ROW: f32 = 76.;

/// A name in the list, 16 px.
const NAME: rune::TextStyle = rune::TextStyle::new(16., 400.).lh(24.);

/// Comes in from `(x, y)` while fading in; leaves with a plain fade.
fn enter(x: f32, y: f32) -> Transition {
    let mut transition = Transition::opacity();
    transition.insertion = Effect {
        opacity: 0.,
        offset: Vec2::new(x, y),
        ..Effect::IDENTITY
    };
    transition
}

impl Wasabi {
    /// While searching: chats whose names match, then matching messages.
    fn render_search_results(&self) -> El {
        let needle = self.search.query.trim().to_lowercase();
        let chats: Vec<&ChatSummary> = self
            .chats
            .iter()
            .filter(|c| self.search.scope.is_none() && c.name.to_lowercase().contains(&needle))
            .take(20)
            .collect();
        let hits = self.search.hits.clone();
        let nothing = chats.is_empty() && hits.is_empty() && self.search.contacts.is_empty();
        let section = |title: &'static str| {
            col().px(16.).pt(12.).pb(4.).child(
                text(title)
                    .font(style(12., 600.))
                    .color(color(theme::accent())),
            )
        };
        col()
            .key("search-results")
            .grow(1.)
            .min_h(0.)
            .scroll(ScrollSpec::default())
            .transition(enter(0., 8.))
            .when(!chats.is_empty(), |d| {
                let rows: Vec<_> = chats
                    .into_iter()
                    .map(|c| {
                        let selected = self.selected.as_deref() == Some(c.jid.as_str());
                        self.chat_row(c, selected)
                    })
                    .collect();
                d.child(section("Chats")).children(rows)
            })
            .when(!self.search.contacts.is_empty(), |d| {
                d.child(section("Start new chat"))
                    .children(self.search.contacts.iter().map(|c| {
                        let jid = c.jid.clone();
                        row()
                            .key(format!("contact-{jid}"))
                            .center_y()
                            .gap(12.)
                            .px(16.)
                            .py(8.)
                            .role("button")
                            .label(c.name.clone())
                            .focusable(true)
                            .cursor(Cursor::Pointer)
                            .hover_fill(color(theme::raised()))
                            .child(self.portrait(&jid, &c.name, 44.))
                            .child(
                                col().grow(1.).min_w(0.).child(
                                    text(c.name.clone())
                                        .font(BODY)
                                        .color(color(theme::text()))
                                        .truncate(),
                                ),
                            )
                            .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                                s.clear_search(tx);
                                s.open_chat(jid.clone(), tx);
                                tx.focus_when_shown(s.composer.key, false);
                            })
                    }))
            })
            .when(!hits.is_empty(), |d| {
                let rows: Vec<_> = hits
                    .iter()
                    .map(|h| hit_row(h, self.highlight == Some(h.row)))
                    .collect();
                d.child(section("Messages")).children(rows)
            })
            .when(nothing, |d| {
                d.child(col().px(16.).py(24.).child(muted("Nothing found")))
            })
    }

    pub(super) fn render_sidebar(&self, width: f32) -> El {
        let panel = col()
            .key("sidebar")
            .w(width)
            .h_full()
            .fill(color(theme::panel()))
            .px(1.)
            .border_sides([0., 1., 0., 1.], color(theme::border()))
            .clip_soft(0.);
        if let Some(plugins) = self.plugins_view() {
            return panel.child(
                col()
                    .key("plugins-in")
                    .grow(1.)
                    .min_h(0.)
                    .transition(enter(-14., 0.))
                    .child(plugins.grow(1.).min_h(0.)),
            );
        }
        if self.page == nav::Page::Starred {
            return panel.child(self.starred_page().grow(1.).min_h(0.));
        }
        if self.page == nav::Page::Updates {
            return panel
                .child(frame::drag(
                    col().px(20.).pt(16.).pb(12.).child(
                        text("Updates")
                            .font(style(18., 600.))
                            .color(color(theme::text())),
                    ),
                ))
                .child(self.status_strip())
                .child(self.channels_heading())
                .child(if self.inbox.is_empty() {
                    nothing_here("Channels you follow on your phone show here")
                } else {
                    self.chat_list()
                });
        }
        if self.page != nav::Page::Chats {
            return panel.child(
                col()
                    .key(format!("preferences-in-{}", self.page as usize))
                    .grow(1.)
                    .min_h(0.)
                    .transition(enter(-14., 0.))
                    .child(self.preferences()),
            );
        }
        let searching = !self.search.query.trim().is_empty();
        panel
            .child(
                row()
                    .h(64.)
                    .px(20.)
                    .gap(8.)
                    .center_y()
                    // The title moves the window; the button beside it can't.
                    .child(frame::drag(
                        col().grow(1.).min_w(0.).h_full().justify_center().child(
                            text(if self.show_archived {
                                "Archived"
                            } else {
                                "Chats"
                            })
                            .font(style(22., 700.))
                            .color(color(theme::text())),
                        ),
                    ))
                    .child(
                        el().key("main-menu")
                            .size(40., 40.)
                            .center()
                            .radius(999.)
                            .role("button")
                            .label("Menu")
                            .focusable(true)
                            .cursor(Cursor::Pointer)
                            .hover_fill(color(theme::raised()))
                            .press_scale(0.96)
                            .child(icon(Icon::EllipsisVertical, 24.).color(color(theme::text())))
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| {
                                let (x, y) = tx
                                    .press_point()
                                    .map_or((0., 0.), |p| (p.window_x, p.window_y));
                                s.show_popup(popup::Target::Main, x, y, tx)
                            }),
                    )
                    .child(
                        // Search also finds people there's no chat with yet.
                        el().key("new-chat")
                            .size(40., 40.)
                            .center()
                            .radius(999.)
                            .role("button")
                            .label("New chat")
                            .focusable(true)
                            .cursor(Cursor::Pointer)
                            .fill(color(theme::accent()))
                            .press_scale(0.96)
                            .child(icon(Icon::Plus, 24.).color(color(theme::panel())))
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| {
                                tx.focus(s.search.input.key, false)
                            }),
                    ),
            )
            .child(self.search_box())
            .when(searching, |d| d.child(self.render_search_results()))
            .when(!searching, |d| {
                d.child(self.filters())
                    .when_some(self.archived_row(), |d, row| d.child(row))
                    .child(if self.inbox.is_empty() {
                        nothing_here("No chats here")
                    } else {
                        self.chat_list()
                    })
            })
    }

    fn search_box(&self) -> El {
        let idle = self.search.query.is_empty() && self.search.scope.is_none();
        col().px(20.).pt(2.).pb(10.).child(
            row()
                .px(16.)
                .h(40.)
                .radius(20.)
                .fill(color(theme::selected()))
                .center_y()
                .gap(14.)
                .child(icon(Icon::Search, 18.))
                .when_some(self.search.scope.as_ref(), |d, (_, name)| {
                    d.child(
                        row()
                            .key("search-scope")
                            .max_w(120.)
                            .px(8.)
                            .radius(6.)
                            .fill(color(theme::bg()))
                            .role("button")
                            .label("Search all chats")
                            .focusable(true)
                            .cursor(Cursor::Pointer)
                            .child(
                                text(format!("in {name} ✕"))
                                    .font(SMALL)
                                    .color(color(theme::accent()))
                                    .truncate()
                                    .shrink()
                                    .min_w(0.),
                            )
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.scope_search(None, tx)),
                    )
                })
                .child(
                    col()
                        .grow(1.)
                        .min_w(0.)
                        .child(self.search.input.view(|s| Some(&mut s.search.input))),
                )
                .when(!idle, |d| {
                    d.child(
                        el().key("clear-search")
                            .hover_group()
                            .role("button")
                            .label("Clear search")
                            .focusable(true)
                            .cursor(Cursor::Pointer)
                            .child(
                                text("✕")
                                    .font(BODY)
                                    .color(color(theme::muted()))
                                    .group_color(color(theme::text())),
                            )
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.clear_search(tx)),
                    )
                }),
        )
    }

    /// The chats of this view. Rows that change places glide to the new one.
    fn chat_list(&self) -> El {
        col()
            .key("chats")
            .grow(1.)
            .min_h(0.)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    // Another view is another list: nothing glides between them.
                    .key(format!(
                        "rows-{}-{}-{}",
                        self.page as usize, self.show_archived, self.chat_filter as usize
                    ))
                    .growth(GrowthSpec::default())
                    .transition(Transition::none())
                    .mount_whole()
                    .virtual_rows(
                        self.inbox.len(),
                        CHAT_ROW,
                        |s: &Wasabi, i| match s.inbox.get(i) {
                            Some(chat) => Cow::Borrowed(chat.jid.as_str()),
                            None => Cow::Owned(format!("gone-{i}")),
                        },
                        |s: &Wasabi, i| match s.inbox.get(i) {
                            Some(chat) => {
                                let selected = s.selected.as_deref() == Some(chat.jid.as_str());
                                s.chat_row(chat, selected)
                            }
                            None => el().h(CHAT_ROW),
                        },
                    ),
            )
    }

    /// Like the phone: archived chats sit behind one row at the top of the
    /// list, counting those with something unread.
    fn archived_row(&self) -> Option<El> {
        if self.show_archived || self.chat_filter != nav::Filter::All {
            return None;
        }
        let mut archived = self.chats.iter().filter(|c| c.archived).peekable();
        archived.peek()?;
        let unread = archived.filter(|c| c.unread > 0).count();
        Some(
            col().px(10.).pb(2.).child(
                row()
                    .key("archived-row")
                    .h(48.)
                    .radius(12.)
                    .pl(13.)
                    .pr(15.)
                    .center_y()
                    .gap(15.)
                    .role("button")
                    .label("Archived")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .hover_fill(color(theme::raised()))
                    .on_press(|s: &mut Wasabi, tx: &mut Tx| s.toggle_archive(tx))
                    .child(
                        row()
                            .w(48.)
                            .justify_center()
                            .child(icon(Icon::Archive, 20.)),
                    )
                    .child(
                        col()
                            .grow(1.)
                            .child(text("Archived").font(NAME).color(color(theme::muted()))),
                    )
                    .when(unread > 0, |d| {
                        d.child(
                            text(unread.to_string())
                                .font(style(12., 600.))
                                .color(color(theme::muted())),
                        )
                    }),
            ),
        )
    }

    fn chat_row(&self, chat: &ChatSummary, selected: bool) -> El {
        let jid = chat.jid.clone();
        let preview = chat.last_preview.clone().unwrap_or_default();
        let last_tick = chat.last_from_me.then(|| tick(chat.last_status)).flatten();
        let draft = chat.draft.clone().filter(|_| !selected);
        let grey = color(theme::muted());

        let top = row()
            .justify_between()
            .gap(8.)
            .child(
                col().grow(1.).min_w(0.).child(
                    text(chat.name.clone())
                        .font(NAME)
                        .color(color(theme::text()))
                        .truncate(),
                ),
            )
            // A followed channel may have no posts yet.
            .when(chat.last_ts > 0, |d| {
                let (weight, tint) = if chat.unread > 0 {
                    (600., theme::accent())
                } else {
                    (400., theme::muted())
                };
                d.child(
                    text(short_time(chat.last_ts))
                        .font(style(12., weight))
                        .color(color(tint)),
                )
            });

        let message = row().grow(1.).min_w(0.).gap(4.).center_y();
        let line = |content: String| {
            col()
                .grow(1.)
                .min_w(0.)
                .child(text(content).font(BODY).color(grey).truncate())
        };
        // Unsent text matters more than the last message.
        let message = match draft {
            Some(draft) => message
                .child(text("Draft:").font(BODY).color(color(theme::accent())))
                .child(line(draft)),
            None => message
                .when_some(last_tick, |d, tick| d.child(tick))
                .child(line(preview)),
        };

        let options_jid = chat.jid.clone();
        let marks = row()
            .center_y()
            .gap(4.)
            .child(
                el().key(format!("chat-options-{}", chat.jid))
                    .group_opacity(0., 1.)
                    .role("button")
                    .label("Chat options")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .child(icon(Icon::ChevronDown, 16.))
                    .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                        let (x, y) = tx
                            .press_point()
                            .map_or((0., 0.), |p| (p.window_x, p.window_y));
                        s.show_popup(popup::Target::Chat(options_jid.clone()), x, y, tx);
                    }),
            )
            .when(chat.muted, |d| d.child(icon(Icon::BellOff, 15.)))
            .when(chat.pinned, |d| d.child(icon(Icon::Pin, 15.)))
            .when(chat.unread > 0, |d| {
                d.child(
                    row()
                        .h(20.)
                        .min_w(20.)
                        .px(5.)
                        .center()
                        .radius(999.)
                        // Muted chats count quietly, as on the phone.
                        .fill(color(if chat.muted {
                            theme::muted()
                        } else {
                            theme::accent()
                        }))
                        .child(
                            text(chat.unread.to_string())
                                .font(style(12., 600.))
                                .color(color(theme::panel())),
                        ),
                )
            });

        let menu_jid = chat.jid.clone();
        col()
            .key(chat.jid.clone())
            .h(CHAT_ROW)
            .px(10.)
            .py(2.)
            .child(
                row()
                    .key(format!("chat-row-{}", chat.jid))
                    .hover_group()
                    .grow(1.)
                    .radius(12.)
                    .pl(13.)
                    .pr(15.)
                    .center_y()
                    .gap(15.)
                    .role("button")
                    .label(chat.name.clone())
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .when(selected, |d| d.fill(color(theme::selected())))
                    .when(!selected, |d| d.hover_fill(color(theme::raised())))
                    .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                        s.open_chat(jid.clone(), tx);
                        tx.focus_when_shown(s.composer.key, false);
                    })
                    // Pin, archive, mute and the rest are for chats, not channels.
                    .on_secondary_press(move |s: &mut Wasabi, p, tx| {
                        if !updates::is_channel(&menu_jid) {
                            s.show_popup(popup::Target::Chat(menu_jid.clone()), p.x, p.y, tx);
                        }
                    })
                    .child(self.portrait(&chat.jid, &chat.name, 48.))
                    .child(
                        col()
                            .grow(1.)
                            .min_w(0.)
                            .gap(2.)
                            .child(top)
                            .child(row().justify_between().gap(8.).child(message).child(marks)),
                    ),
            )
    }

    pub(super) fn load_starred(&mut self) {
        let paths = self.paths.clone();
        self.work(
            move || read(&paths, |s| s.starred(500)),
            |this, starred, _tx| match starred {
                Ok(starred) => this.starred = Rc::new(starred),
                Err(e) => log::warn!("could not read starred messages: {e:#}"),
            },
        )
        .detach();
    }

    /// Starred messages from every chat, newest first. Clicking one opens
    /// its chat at that message.
    pub(super) fn starred_page(&self) -> El {
        let starred = self.starred.clone();
        let header = row()
            .px(16.)
            .pt(16.)
            .pb(12.)
            .center_y()
            .gap(8.)
            .child(
                el().key("starred-back")
                    .size(32., 32.)
                    .radius(999.)
                    .center()
                    .role("button")
                    .label("Back")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .hover_fill(color(theme::raised()))
                    .child(icon(Icon::ArrowLeft, 18.).color(color(theme::text())))
                    .on_press(|s: &mut Wasabi, tx: &mut Tx| {
                        s.navigate(nav::Page::Chats, false, tx)
                    }),
            )
            .child(
                text("Starred messages")
                    .font(style(18., 600.))
                    .color(color(theme::text())),
            );
        col()
            .child(frame::drag(header))
            .child(if starred.is_empty() {
                nothing_here("No starred messages")
            } else {
                col()
                    .key("starred-list")
                    .grow(1.)
                    .min_h(0.)
                    .scroll(ScrollSpec::default())
                    .children(
                        starred
                            .iter()
                            .map(|h| hit_row(h, self.highlight == Some(h.row))),
                    )
            })
    }
}

/// What an empty list says, in the middle of the space it would take.
fn nothing_here(label: &'static str) -> El {
    col().grow(1.).min_h(0.).center().child(muted(label))
}

/// A message found by search: its chat and time, then who said what.
pub(super) fn hit_row(hit: &SearchHit, selected: bool) -> El {
    let (jid, row_id, ts) = (hit.chat_jid.clone(), hit.row, hit.ts);
    col()
        .key(format!("hit-{row_id}"))
        .px(16.)
        .py(8.)
        .gap(2.)
        .role("button")
        .label(hit.chat_name.clone())
        .focusable(true)
        .cursor(Cursor::Pointer)
        .when(selected, |d| d.fill(color(theme::selected())))
        .when(!selected, |d| d.hover_fill(color(theme::raised())))
        .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
            s.open_chat_at(jid.clone(), Some((row_id, ts)), tx);
        })
        .child(
            row()
                .justify_between()
                .gap(8.)
                .child(
                    col().grow(1.).min_w(0.).child(
                        text(hit.chat_name.clone())
                            .font(style(14., 500.))
                            .color(color(theme::text()))
                            .truncate(),
                    ),
                )
                .child(
                    text(short_time(hit.ts))
                        .font(SMALL)
                        .color(color(theme::muted())),
                ),
        )
        .child(
            text(format!("{}: {}", hit.author, hit.snippet))
                .font(BODY)
                .color(color(theme::muted()))
                .truncate(),
        )
}

/// How long a chat can be muted for, as on the phone: the label and the
/// end time (unix ms, -1 for always).
pub(super) fn mute_choices() -> [(&'static str, i64); 3] {
    const HOUR_MS: i64 = 60 * 60 * 1000;
    let now = chrono::Utc::now().timestamp_millis();
    [
        ("8 hours", now + 8 * HOUR_MS),
        ("1 week", now + 7 * 24 * HOUR_MS),
        ("Always", -1),
    ]
}
