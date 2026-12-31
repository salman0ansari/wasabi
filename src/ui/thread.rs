//! The open chat: header, messages and what each message shows.
use std::borrow::Cow;
use std::collections::BTreeSet;

use rune::{Link, Span, TextStyle, Transition};

use super::*;

/// What to do with no chat open.
fn shortcuts() -> El {
    let tile = |id: &'static str, label: &'static str, name: Icon| {
        col()
            .key(id)
            .w(80.)
            .center_y()
            .gap(10.)
            .role("button")
            .label(label)
            .focusable(true)
            .cursor(Cursor::Pointer)
            .press_scale(0.96)
            .child(
                el().size(64., 64.)
                    .center()
                    .radius(16.)
                    .fill(color(theme::panel()))
                    .border(1., color(theme::border()))
                    .hover_fill(color(theme::raised()))
                    .child(icon(name, 24.).color(color(theme::muted()))),
            )
            .child(muted(label))
    };
    row()
        .pt(24.)
        .gap(4.)
        .child(
            tile("empty-new-chat", "New chat", Icon::Plus)
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.open_new_chat(tx)),
        )
        .child(
            tile("empty-new-group", "New group", Icon::Users)
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.ask(prompt::Ask::NewGroup, "", tx)),
        )
        .child(
            tile("empty-starred", "Starred", Icon::Star)
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.navigate(nav::Page::Starred, false, tx)),
        )
        .child(
            tile("empty-settings", "Settings", Icon::Settings)
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.navigate(nav::Page::Settings, false, tx)),
        )
}

impl Wasabi {
    pub(super) fn render_thread(&self, width: f32) -> El {
        let Some(thread) = &self.thread else {
            return col()
                .grow(1.)
                .min_w(0.)
                .h_full()
                .fill(color(theme::chrome()))
                .child(centered(if self.selected.is_some() {
                    super::rt::spinner(32., color(theme::accent()))
                } else {
                    col()
                        .center_y()
                        .gap(8.)
                        .child(icon(Icon::MessageCircleMore, 48.).color(color(theme::accent())))
                        .child(
                            text("wasabi")
                                .font(style(20., 600.))
                                .color(color(theme::text())),
                        )
                        .child(muted("Select a chat to start messaging"))
                        .child(shortcuts())
                }))
                .child(frame::drag(
                    el().pin(Some(0.), Some(0.), Some(0.), None).h(64.),
                ));
        };
        let is_channel = updates::is_channel(&thread.jid);
        let older = (thread.reached_start
            && !thread.messages.is_empty()
            && self.link == crate::model::Link::Online
            && !is_channel)
            .then(|| {
                if thread.phone.is_some() {
                    el().key("older")
                        .px(12.)
                        .py(6.)
                        .radius(14.)
                        .fill(surface())
                        .child(
                            text("Waiting for phone…")
                                .font(SMALL)
                                .color(color(theme::accent())),
                        )
                } else {
                    let label = if thread.asked {
                        "Try older messages again"
                    } else {
                        "Load older messages"
                    };
                    el().key("older")
                        .px(12.)
                        .py(6.)
                        .radius(14.)
                        .fill(surface())
                        .shadow(1., 1., color(0x000000).alpha(0.1))
                        .hover_fill(color(theme::selected()))
                        .cursor(Cursor::Pointer)
                        .role("button")
                        .label(label)
                        .focusable(true)
                        .on_press(|s: &mut Wasabi, tx: &mut Tx| s.ask_phone(tx))
                        .child(text(label).font(SMALL).color(color(theme::accent())))
                }
            });
        col()
            .grow(1.)
            .min_w(0.)
            .h_full()
            .child(self.thread_header(thread, width < 400. + self.header_padding()))
            .children(thread.pinned.as_ref().map(|p| pinned_bar(&thread.jid, p)))
            .children(older.map(|older| row().justify_center().py(6.).child(older)))
            .child(self.message_list(thread, width))
            .child(
                col()
                    .key("compose-card")
                    .mx(12.)
                    .mb(12.)
                    .mt(4.)
                    .padding(6.)
                    .radius(26.)
                    .fill(surface())
                    .shadow(1., 3., color(0x000000).alpha(0.08))
                    .gap(8.)
                    .children(self.problem.clone().map(problem_bar))
                    .children(self.replying_to.as_ref().map(|m| compose_bar(m, false)))
                    .children(self.editing.as_ref().map(|m| compose_bar(m, true)))
                    .children(self.mention_list())
                    .when(is_channel, |d| d.child(updates::read_only()))
                    .when(self.selecting.is_some(), |d| d.child(self.selection_bar()))
                    .when(self.selecting.is_none() && !is_channel, |d| {
                        d.child(if self.is_blocked(&thread.jid) {
                            self.unblock_bar(&thread.jid)
                        } else {
                            self.composer_bar()
                        })
                    })
                    .when(!thread.at_bottom, |d| d.child(self.latest_button())),
            )
    }

    /// The colour a quoted sender's name has on their own messages.
    fn quote_color(&self, quote: &crate::model::Quote) -> rune::Color {
        let author = quote.author.as_deref().unwrap_or_default();
        if author == "You" {
            return color(theme::accent());
        }
        let sender = self.thread.as_ref().and_then(|t| {
            t.messages
                .iter()
                .find(|m| m.sender_name.as_deref() == Some(author))
        });
        sender_color(sender.map_or(author, |m| &m.sender_jid))
    }

    /// The messages, newest at the bottom. Only rows near the view are built.
    fn message_list(&self, thread: &Thread, width: f32) -> El {
        let selection = self.selection_rows();
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                thread.messages.len(),
                72.,
                row_key,
                move |s: &Wasabi, ix| s.thread_row(ix, width, selection.as_deref()),
            )
            .on_visible_rows(|s: &mut Wasabi, visible| {
                s.stop_gifs_outside(&visible);
                let Some(thread) = &s.thread else {
                    return false;
                };
                // Near the top. At the start of what's stored, only someone
                // who has scrolled up asks the phone for more.
                if visible.start >= 8 || (thread.reached_start && thread.at_bottom) {
                    return false;
                }
                s.load_older();
                true
            });
        col()
            .key(thread_key(&thread.jid))
            .scroll(ScrollSpec::stick_bottom())
            .grow(1.)
            .min_h(0.)
            .px((width * 0.06).clamp(20., 64.))
            .py(8.)
            .on_at_bottom_if(|s: &mut Wasabi, at| match &mut s.thread {
                Some(thread) if thread.at_bottom != at => {
                    thread.at_bottom = at;
                    true
                }
                _ => false,
            })
            .child(rows)
    }

    /// The row for the message at `ix`, which may be gone by now.
    fn thread_row(&self, ix: usize, width: f32, selection: Option<&BTreeSet<i64>>) -> El {
        let Some(thread) = &self.thread else {
            return el();
        };
        let messages = &thread.messages;
        if ix >= messages.len() {
            return el();
        }
        let m = &messages[ix];
        // Security code changes are no messages: each is drawn with the
        // row it happened before, or under the newest.
        let earlier = ix.checked_sub(1).map(|p| messages[p].ts);
        let (above, below) = changes_around(
            &thread.security,
            earlier,
            m.ts,
            thread.reached_start,
            ix + 1 == messages.len(),
        );
        let lines = |count: usize| {
            (0..count).map(|_| {
                row().w_full().justify_center().py(8.).child(chip(format!(
                    "Your security code with {} changed.",
                    thread.name
                )))
            })
        };
        let with_lines = |shown: El| {
            if above + below == 0 {
                return shown;
            }
            col()
                .w_full()
                .children(lines(above))
                .child(shown)
                .children(lines(below))
        };
        let Some(album) = media::album_run(messages, ix) else {
            return with_lines(el());
        };
        let prev = ix.checked_sub(1).and_then(|p| {
            if messages[p].kind == Kind::Album
                && m.details.album.as_ref() == Some(&messages[p].msg_id)
            {
                p.checked_sub(1).map(|n| &messages[n])
            } else {
                Some(&messages[p])
            }
        });
        let busy = self.active.as_ref().is_some_and(|a| a.key.row == m.row);
        let row = Row {
            album,
            width,
            is_group: thread.jid.ends_with("@g.us"),
            once: m.kind == Kind::ViewOnce && self.once.contains(&m.media_key()),
            busy,
            glide: self
                .active
                .as_ref()
                .filter(|_| busy)
                .and_then(|a| a.glide.as_ref()),
            player: self
                .active
                .as_ref()
                .filter(|_| busy)
                .and_then(|a| a.player.as_ref()),
            revealed: self.revealed.contains(&m.row),
        };
        let shown = self.message_row(m, prev, row);
        with_lines(match selection {
            Some(rows) => select::selectable(shown, m.row, rows.contains(&m.row)),
            None => shown,
        })
    }

    fn message_row(&self, m: &Message, prev: Option<&Message>, row_: Row<'_>) -> El {
        let is_group = row_.is_group;
        let mut plugin = m.plugin.clone().unwrap_or_default();
        // The placeholder of a deleted message keeps its own words, so a
        // rewrite of the old text never stands in for it. Notes still show.
        if m.kind == Kind::Deleted {
            plugin.replaced = None;
        }
        if let Some(by) = plugin.hidden_by.clone().filter(|_| !row_.revealed) {
            return hidden_line(m, &by);
        }
        let retryable = m.from_me
            && m.kind == Kind::Text
            && matches!(m.status, Status::Failed | Status::Unknown);
        let new_day = prev.is_none_or(|p| day(p.ts) != day(m.ts));
        let same_sender = !new_day
            && prev.is_some_and(|p| {
                p.kind != Kind::Album && p.from_me == m.from_me && p.sender_jid == m.sender_jid
            });
        let inline = m.has_original && matches!(m.kind, Kind::Image | Kind::Sticker | Kind::Video);
        // No text of its own: show the type label as a muted placeholder.
        let placeholder = m.kind != Kind::Text && m.body.is_none();
        let body: String = match (&m.body, m.kind) {
            _ if plugin.replaced.is_some() => plugin.replaced.clone().unwrap_or_default().0,
            (Some(b), _) if inline => b.clone(),
            (Some(b), Kind::Text | Kind::Document | Kind::Call) => b.clone(),
            (Some(b), k) => format!("{} · {b}", k.label()),
            (None, k) => k.label().to_owned(),
        };
        let mut meta = short_clock(m.ts);
        if m.edited {
            meta = format!("Edited · {meta}");
        }
        if let Some((_, by)) = &plugin.replaced {
            meta = format!("Changed by {by} · {meta}");
        }

        let grouped = !row_.album.is_empty();
        let plain = plugin.notes.is_empty() && !retryable;
        // A shared contact is drawn as a card, not as a line of text.
        let card = super::vcard::contacts(m).is_some();
        // Text comes last, so the time can sit at the end of its last line.
        let compact = plain
            && !card
            && m.poll.is_none()
            && m.details.interactive.is_none()
            && (m.kind == Kind::Text
                || (m.body.is_some() && (inline || grouped || m.kind == Kind::Document)));
        let resend = m.from_me
            && m.has_original
            && m.kind != Kind::Text
            && matches!(m.status, Status::Failed | Status::Unknown);
        // A photo without a caption carries its time on itself.
        let on_photo = plain && !resend && m.body.is_none() && (inline || grouped);
        // Nothing above the media: it sits 3 px from the bubble's top.
        let media_first =
            !(is_group && !m.from_me && !same_sender) && !m.forwarded && m.quote.is_none();
        let author = m
            .sender_name
            .clone()
            .unwrap_or_else(|| crate::store::display_jid(&m.sender_jid));
        let name_color = sender_color(&m.sender_jid);
        let fill = color(if m.from_me {
            theme::bubble_out()
        } else {
            theme::bubble_in()
        });
        let bare = inline && m.kind == Kind::Sticker && m.quote.is_none();
        // The tail grows out of a square corner.
        let corners = match (same_sender, m.from_me) {
            (true, _) => [7.5; 4],
            (false, true) => [7.5, 0., 7.5, 7.5],
            (false, false) => [0., 7.5, 7.5, 7.5],
        };
        let mut bubble = col()
            .max_w_full()
            // As wide as what it shows, so captions wrap under it.
            .when(inline && !grouped && m.kind != Kind::Sticker, |d| {
                d.max_w(294.)
            })
            .when(m.details.link.is_some(), |d| d.max_w(326.))
            .min_w(0.)
            .pl(9.)
            .pr(8.)
            .pt(6.)
            .pb(8.)
            // A sticker stands on the wallpaper by itself.
            .when(!bare, |d| {
                d.corners(corners)
                    .shadow(1., 1., color(0x0b141a).alpha(0.13))
                    .fill(fill)
            })
            // The first of a run points at who sent it.
            .when(!same_sender && !bare, |d| {
                d.child(if m.from_me {
                    icon(Icon::TailOut, 16.)
                        .color(fill)
                        .pin(None, Some(0.), Some(-8.), None)
                } else {
                    icon(Icon::TailIn, 16.)
                        .color(fill)
                        .pin(Some(-8.), Some(0.), None, None)
                })
            })
            .gap(2.)
            .when(is_group && !m.from_me && !same_sender, |d| {
                d.child(
                    // As wide as the name, so the rest of the line isn't a button.
                    el().key(format!("sender-name-{}", m.row))
                        .self_start()
                        .max_w_full()
                        .role("button")
                        .label(format!("Contact info for {author}"))
                        .cursor(Cursor::Pointer)
                        .hover_brightness(1.2)
                        .on_press({
                            let (jid, name) = (m.sender_jid.clone(), author.clone());
                            move |s: &mut Wasabi| s.show_person(&jid, &name)
                        })
                        .child(
                            text(author.clone())
                                .font(style(13., 500.))
                                .color(name_color),
                        ),
                )
            })
            .when(m.forwarded, |d| {
                let label = "Forwarded";
                d.child(
                    row()
                        .center_y()
                        .gap(4.)
                        .child(icon(Icon::Forward, 14.).color(color(theme::muted())))
                        .child(
                            text(label)
                                .font(TextStyle::new(13., 400.).lh(18.))
                                .color(color(theme::muted()))
                                .spans(vec![Span::new(0, label.len()).italic()]),
                        ),
                )
            })
            .when_some(m.quote.as_ref(), |d, quote| {
                let reply = m.row;
                // The preview is cut to fit, so it doesn't widen a short
                // reply's bubble by itself: ask for about its width.
                let wide = |s: &str, each: f32| s.chars().count() as f32 * each + 30.;
                let heading = quote.group.as_ref().and_then(|_| quote.heading());
                let width = wide(&quote.preview, 6.2)
                    .max(heading.map_or(0., |h| wide(&h, 7.4)))
                    .min(280.);
                d.child(
                    col()
                        .key(format!("jump-to-quote-{reply}"))
                        .cursor(Cursor::Pointer)
                        .radius(6.)
                        .hover_fill(inset())
                        .role("button")
                        .label("Go to quoted message")
                        .focusable(true)
                        .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.jump_to_quote(reply, tx))
                        .child(quote_block(quote, self.quote_color(quote)).min_w(width)),
                )
            })
            .when_some(m.details.link.as_ref(), |d, link| {
                d.child(media::link_card(self, m.row, link))
            })
            .when(inline || grouped, |d| {
                let shown = if grouped {
                    let width = (row_.width - 130.).clamp(160., 384.);
                    media::collage(self, row_.album, width)
                } else {
                    media::tile(self, m, None)
                };
                d.child(
                    col()
                        .ml(-6.)
                        .mr(-5.)
                        .when(media_first, |d| d.mt(-3.))
                        .when(on_photo, |d| d.mb(-5.))
                        .child(shown)
                        .when(on_photo, |d| d.child(photo_meta(m, &meta))),
                )
            })
            // Videos ask from their tile, which albums use too.
            .children(self.auto_fetch(m).filter(|_| m.kind != Kind::Video))
            .when(m.kind == Kind::Document, |d| {
                d.child(files::document(m, row_.busy).when(media_first, |d| d.mt(-3.)))
            })
            .children(interactive::header(m))
            .when(compact, |d| d.child(timed_text(m, &body, meta.clone())))
            .children(self.contact_card(m))
            .when(
                !compact
                    && !card
                    && (!inline || m.body.is_some())
                    && !(matches!(m.kind, Kind::Voice | Kind::Document) && m.body.is_none())
                    && !(row_.once || (row_.busy && m.kind == Kind::ViewOnce)),
                |d| {
                    d.child(if placeholder {
                        text(body.clone())
                            .font(prefs::message_style())
                            .color(color(theme::muted()))
                            .wrap()
                            .spans(vec![Span::new(0, body.len()).italic()])
                    } else {
                        rich_text(m.row, &body)
                    })
                },
            )
            .children(interactive::footer(m))
            .children(m.poll.as_ref().map(|p| poll_block(m.row, p)))
            .children(plugin.notes.iter().map(|(note, by)| {
                col()
                    .mt(4.)
                    .pl(8.)
                    .border_sides([0., 0., 0., 2.], color(theme::border()))
                    .child(
                        text(format!("{note} — {by}"))
                            .font(SMALL)
                            .color(color(theme::muted()))
                            // A long link in a kept message must break too.
                            .wrap_anywhere(),
                    )
            }))
            .when(m.kind == Kind::Voice, |d| {
                let (jid, name) = match (m.from_me, self.own_jid.as_deref()) {
                    (true, Some(own)) => (own, "You"),
                    _ => (m.sender_jid.as_str(), author.as_str()),
                };
                let photo = self.portrait(jid, name, 46.);
                d.child(files::voice(m, row_.player, row_.glide, row_.busy, photo))
            })
            .when(
                (!grouped
                    && m.has_original
                    && (m.kind == Kind::Audio
                        || (row_.busy
                            && matches!(m.kind, Kind::Image | Kind::Sticker | Kind::Video))))
                    || (row_.once || (row_.busy && m.kind == Kind::ViewOnce)),
                |d| d.child(files::actions(m, row_.busy)),
            )
            .when(!compact && !on_photo, |d| {
                let at = m.row;
                d.child(
                    row()
                        .mb(-4.)
                        // A voice note's clock sits close under it.
                        .when(m.kind == Kind::Voice, |d| {
                            d.mt(-8.).when(!m.from_me, |d| d.pr(files::BESIDE_PHOTO))
                        })
                        .center_y()
                        .justify_end()
                        .gap(4.)
                        // A voice note's clock sits under its waveform.
                        .when(m.kind == Kind::Voice, |d| {
                            d.child(
                                el().grow(1.)
                                    .pl(if m.from_me { 102. } else { 44. })
                                    .child(meta_text(files::voice_clock(m, row_.player))),
                            )
                        })
                        .when(m.starred, |d| d.child(star_mark()))
                        .child(meta_text(meta))
                        .when(resend, |d| {
                            d.child(
                                el().key(format!("retry-media-{at}"))
                                    .cursor(Cursor::Pointer)
                                    .role("button")
                                    .label("Send again")
                                    .focusable(true)
                                    .on_press(move |s: &mut Wasabi| {
                                        let _ = s.commands.send(Command::Retry { row: at });
                                    })
                                    .child(
                                        text("Send again")
                                            .font(style(11., 400.))
                                            .color(color(theme::accent())),
                                    ),
                            )
                        })
                        .when(m.from_me && m.kind != Kind::Call, |d| {
                            d.children(tick(Some(m.status)))
                        })
                        .when(retryable, |d| {
                            d.child(
                                text("· Tap to retry")
                                    .font(style(11., 400.))
                                    .color(color(theme::accent())),
                            )
                        }),
                )
            })
            .children(self.interactive_buttons(m))
            .children(self.contact_buttons(m));
        if retryable {
            let at = m.row;
            bubble = bubble
                .key(format!("msg-{at}"))
                .cursor(Cursor::Pointer)
                .role("button")
                .label("Retry sending")
                .focusable(true)
                .on_press(move |s: &mut Wasabi| {
                    let _ = s.commands.send(Command::Retry { row: at });
                });
        }

        // Floating menus must not disturb the scroll anchor or bubble width.
        let actions = {
            let deleted = m.kind == Kind::Deleted;
            let call = m.kind == Kind::Call;
            let at = m.row;
            let button = |id: &'static str, label: &'static str, name: Icon| {
                el().key(format!("{id}-{at}"))
                    .size(28., 28.)
                    .radius(14.)
                    .center()
                    .fill(surface())
                    .shadow(1., 2., color(0x000000).alpha(0.1))
                    .hover_fill(color(theme::selected()))
                    .cursor(Cursor::Pointer)
                    .role("button")
                    .label(label)
                    .focusable(true)
                    .hover_group()
                    .child(
                        icon(name, 16.)
                            .color(color(theme::muted()))
                            .group_color(color(theme::text())),
                    )
            };
            // Stacked only beside a collage, which is tall enough for it.
            let actions = if grouped { col() } else { row() };
            actions
                .gap(4.)
                .items_start()
                .self_center()
                .group_opacity(0., 1.)
                // A narrow chat keeps only the menu, which has these too.
                .when(!deleted && !call && row_.width >= 500., |d| {
                    d.child(
                        button("react", "React", Icon::FaceSlightlySmiling).on_press(
                            move |s: &mut Wasabi, tx: &mut Tx| {
                                let (x, y) = press_at(tx);
                                s.show_popup(popup::Target::Reactions(at), x, y, tx);
                            },
                        ),
                    )
                    .child(
                        button("reply", "Reply", Icon::Reply)
                            .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.reply_to_row(at, tx)),
                    )
                })
                .child(
                    button("menu", "Message options", Icon::ChevronDown).on_press(
                        move |s: &mut Wasabi, tx: &mut Tx| {
                            let (x, y) = press_at(tx);
                            s.show_popup(popup::Target::Message(at), x, y, tx);
                        },
                    ),
                )
        };
        // The bubble with its reactions hanging off the bottom edge.
        let id = m.row;
        let can_reply = self.selecting.is_none()
            && self.attachment.is_none()
            && !updates::is_channel(&m.chat_jid)
            && !matches!(m.kind, Kind::Call | Kind::Deleted);
        let bubble = col()
            .key(format!("bubble-{id}"))
            .when(
                !self.reduced_motion.get()
                    && self.arrival.is_some_and(|(row, at)| {
                        row == id && at.elapsed() < Duration::from_millis(350)
                    }),
                |d| {
                    d.transition(Transition::asymmetric(
                        Transition::offset(0., 5.).combined(Transition::opacity()),
                        Transition::none(),
                    ))
                },
            )
            .when(can_reply, |d| {
                d.on_double_press(move |s: &mut Wasabi, tx: &mut Tx| s.reply_to_row(id, tx))
            })
            .on_secondary_press(move |s: &mut Wasabi, p, tx| {
                s.show_popup(popup::Target::Message(id), p.x, p.y, tx)
            })
            .min_w(0.)
            .shrink()
            // A narrow chat can't spare as much.
            .max_w_frac(match row_.width {
                _ if grouped => 0.91,
                w if w < 500. => 0.8,
                _ => 0.65,
            })
            .when(m.from_me, |d| d.items_end())
            .when(!m.from_me, |d| d.items_start())
            .child(bubble)
            .children(reaction_pills(m, self.chat_background()));

        col()
            .w_full()
            .pt(match (same_sender, prefs::compact()) {
                (true, false) => 2.,
                (true, true) => 1.,
                (false, false) => 12.,
                (false, true) => 6.,
            })
            .when(new_day, |d| {
                d.child(row().justify_center().py(8.).child(chip(day_label(m.ts))))
            })
            .child(
                row()
                    .w_full()
                    .center_y()
                    .gap(8.)
                    .hover_group()
                    .when(self.flash == Some(m.row), |d| {
                        d.radius(8.).fill(color(theme::accent()).alpha(50. / 255.))
                    })
                    .when(is_group && !m.from_me, |d| {
                        d.child(el().size(32., 32.).self_start().when(!same_sender, |d| {
                            d.child(self.photo_button(
                                format!("sender-{}", m.row),
                                &m.sender_jid,
                                &author,
                                32.,
                            ))
                        }))
                    })
                    .when(m.from_me, |d| d.justify_end())
                    // The actions sit on the inner side of the bubble.
                    .children(if m.from_me {
                        [actions, bubble]
                    } else {
                        [bubble, actions]
                    }),
            )
    }
}

/// Whether the colours in use are dark ones.
/// How many security code changes go above and below a row sent at `ts`.
/// Older ones than the first row wait until the start of the chat is loaded.
fn changes_around(
    changes: &[i64],
    earlier: Option<i64>,
    ts: i64,
    at_start: bool,
    last: bool,
) -> (usize, usize) {
    let above = changes
        .iter()
        .filter(|&&c| c < ts && earlier.map_or(at_start, |e| c >= e))
        .count();
    let below = if last {
        changes.iter().filter(|&&c| c >= ts).count()
    } else {
        0
    };
    (above, below)
}

/// A small label across the chat: a day, or something that happened.
fn chip(label: String) -> El {
    el().px(12.)
        .py(4.)
        .max_w_full()
        .center()
        .radius(6.)
        .shadow(1., 1., color(0x000000).alpha(0.1))
        .fill(if dark() {
            color(theme::chrome())
        } else {
            surface()
        })
        .child(
            text(label)
                .font(style(12., 600.))
                .color(color(theme::muted()))
                .wrap(),
        )
}

fn dark() -> bool {
    theme::current().text > 0x888888
}

/// A faint panel set into a bubble: quotes, link cards, documents.
pub(super) fn inset() -> rune::Color {
    color(0x000000).alpha(if dark() { 0.2 } else { 0.05 })
}

/// What floats over the wallpaper: white in light, raised in dark.
pub(super) fn surface() -> rune::Color {
    color(if dark() {
        theme::raised()
    } else {
        theme::panel()
    })
}

/// A sender's name colour, always the same for the same person.
fn sender_color(id: &str) -> rune::Color {
    let hue = id
        .bytes()
        .fold(0u32, |a, b| a.wrapping_mul(31).wrapping_add(b as u32))
        % 360;
    let colors = if dark() {
        [0xa998ff, 0x79c9ff, 0x64d5bb, 0xff9e99, 0xffbb74, 0xfca7df]
    } else {
        [0x7738c2, 0x0068a0, 0x007768, 0xc44231, 0x955800, 0xaf316c]
    };
    color(colors[hue as usize % colors.len()])
}

/// The key of the list row at `ix`.
fn row_key<'a>(s: &'a Wasabi, ix: usize) -> Cow<'a, str> {
    s.thread
        .as_ref()
        .and_then(|t| t.messages.get(ix))
        .map_or_else(|| format!("gone-{ix}"), |m| message_key(m.row))
        .into()
}

/// Where the pointer pressed, for a menu to open there.
fn press_at(tx: &Tx) -> (f32, f32) {
    tx.press_point()
        .map_or((0., 0.), |p| (p.window_x, p.window_y))
}

/// The small muted text on a message's time line.
fn meta_text(label: String) -> El {
    text(label)
        .font(style(11., 400.))
        .color(color(theme::muted()))
}

/// The pinned message under the chat header. It slides down into place;
/// clicking it goes to the message.
fn pinned_bar(chat: &str, pinned: &crate::store::PinnedMessage) -> El {
    let (jid, at, ts) = (chat.to_owned(), pinned.row, pinned.ts);
    row()
        .key(format!("pinned-{at}"))
        .h(46.)
        .px(16.)
        .center_y()
        .gap(12.)
        .fill(color(theme::panel()))
        .border_sides([0., 0., 1., 0.], color(theme::border()))
        .cursor(Cursor::Pointer)
        .hover_fill(color(theme::raised()))
        .role("button")
        .label("Go to pinned message")
        .focusable(true)
        .transition(Transition::offset(0., -46.).combined(Transition::opacity()))
        .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
            s.open_chat_at(jid.clone(), Some((at, ts)), tx);
        })
        .child(icon(Icon::Pin, 16.))
        .child(
            col()
                .min_w(0.)
                .grow(1.)
                .child(
                    text(pinned.author.clone())
                        .font(SMALL)
                        .color(color(theme::accent()))
                        .truncate(),
                )
                .child(
                    text(pinned.preview.clone())
                        .font(BODY)
                        .color(color(theme::text()))
                        .truncate(),
                ),
        )
}

/// A poll's options under its question: each with a bar and its count,
/// ours ticked.
fn poll_block(at: i64, poll: &crate::model::Poll) -> El {
    let most = poll
        .options
        .iter()
        .map(|o| o.votes)
        .max()
        .unwrap_or(0)
        .max(1);
    let mine: Vec<usize> = (0..poll.options.len())
        .filter(|&ix| poll.options[ix].mine)
        .collect();
    col()
        .min_w(240.)
        .gap(8.)
        .pt(4.)
        .children(poll.options.iter().enumerate().map(|(ix, o)| {
            let share = o.votes as f32 / most as f32;
            // Clicking chooses this option, or takes it back if chosen.
            let choices: Vec<usize> = if o.mine {
                mine.iter().copied().filter(|&c| c != ix).collect()
            } else if poll.multiple {
                mine.iter().copied().chain([ix]).collect()
            } else {
                vec![ix]
            };
            col()
                .key(format!("poll-{at}-{ix}"))
                .cursor(Cursor::Pointer)
                .radius(6.)
                .hover_fill(inset())
                .role("button")
                .label(o.name.clone())
                .focusable(true)
                .on_press(move |s: &mut Wasabi| {
                    let _ = s.commands.send(Command::Vote {
                        row: at,
                        choices: choices.clone(),
                    });
                })
                .gap(4.)
                .child(
                    row()
                        .gap(8.)
                        .child(
                            el().w(14.).child(
                                text(if o.mine { "✓" } else { "" })
                                    .font(BODY)
                                    .color(color(theme::accent())),
                            ),
                        )
                        .child(
                            text(o.name.clone())
                                .font(BODY)
                                .color(color(theme::text()))
                                .wrap()
                                .grow(1.)
                                .min_w(0.),
                        )
                        .child(
                            text(o.votes.to_string())
                                .font(SMALL)
                                .color(color(theme::muted())),
                        ),
                )
                .child(
                    row()
                        .ml(22.)
                        .h(4.)
                        .radius(2.)
                        .fill(color(theme::border()))
                        .child(
                            el().h_full()
                                .radius(2.)
                                .fill(color(theme::accent()))
                                .w_frac(share),
                        ),
                )
        }))
        .child(
            text(match poll.voters {
                0 => "No votes yet".to_owned(),
                1 => "1 person voted".to_owned(),
                n => format!("{n} people voted"),
            })
            .font(SMALL)
            .color(color(theme::muted())),
        )
}

/// The quoted message shown at the top of a reply.
pub(super) fn quote_block(q: &crate::model::Quote, tint: rune::Color) -> El {
    row()
        .my(2.)
        .radius(6.)
        .clip_rounded(6.)
        .fill(inset())
        .child(el().w(4.).fill(tint))
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .pl(8.)
                .pr(12.)
                .py(4.)
                .children(q.heading().map(|heading| {
                    text(heading)
                        .font(TextStyle::new(13., 500.).lh(18.))
                        .color(tint)
                        .truncate()
                }))
                .child(
                    text(q.preview.clone())
                        .font(TextStyle::new(13., 400.).lh(18.))
                        .color(color(theme::muted()))
                        .truncate(),
                ),
        )
}

/// A round ✕ button.
fn dismiss(key: &'static str, label: &'static str) -> El {
    el().key(key)
        .size(32., 32.)
        .radius(16.)
        .center()
        .cursor(Cursor::Pointer)
        .hover_fill(color(theme::selected()))
        .role("button")
        .label(label)
        .focusable(true)
        .child(icon(Icon::X, 20.).color(color(theme::muted())))
}

/// Above the message box: what went wrong, and ✕.
pub(super) fn problem_bar(problem: SharedString) -> El {
    row()
        .center_y()
        .gap(12.)
        .pl(10.)
        .child(
            text(problem.to_string())
                .font(BODY)
                .color(color(theme::danger()))
                .wrap()
                .grow(1.)
                .min_w(0.),
        )
        .child(dismiss("dismiss-problem", "Dismiss").on_press(|s: &mut Wasabi| s.problem = None))
}

/// Above the message box while replying or editing: the message, and ✕.
pub(super) fn compose_bar(m: &Message, editing: bool) -> El {
    let author = if m.from_me {
        "You".to_owned()
    } else {
        m.sender_name
            .clone()
            .unwrap_or_else(|| crate::store::display_jid(&m.sender_jid))
    };
    let preview = crate::store::preview(m.kind, m.body.as_deref());
    row()
        .key(format!("compose-{}-{editing}", m.row))
        .center_y()
        .gap(8.)
        .px(4.)
        .transition(Transition::offset(0., 8.).combined(Transition::opacity()))
        .child(
            col().grow(1.).min_w(0.).child(
                quote_block(
                    &crate::model::Quote {
                        msg_id: m.msg_id.clone(),
                        author: Some(if editing {
                            "Editing message".to_owned()
                        } else {
                            format!("Replying to {author}")
                        }),
                        group: None,
                        preview,
                    },
                    color(theme::accent()),
                )
                .radius(14.)
                .clip_rounded(14.),
            ),
        )
        .child(
            dismiss("cancel-compose", "Cancel")
                .on_press(|s: &mut Wasabi, tx: &mut Tx| s.cancel_compose(tx)),
        )
}

/// The quick reactions offered by the picker.
pub(super) const QUICK_REACTIONS: [&str; 6] = ["👍", "❤️", "😂", "😮", "😢", "🙏"];

/// What a message row needs besides the message.
struct Row<'a> {
    album: &'a [Message],
    width: f32,
    busy: bool,
    /// The voice note player, on the row that is playing.
    player: Option<&'a crate::playback::Player>,
    glide: Option<&'a files::Glide>,
    once: bool,
    is_group: bool,
    /// Hidden by a plugin, but the user asked to see it.
    revealed: bool,
}

/// A message a plugin hid: one line saying so, which shows it on click.
fn hidden_line(m: &Message, by: &str) -> El {
    let at = m.row;
    let label = format!("1 message hidden by {by} · Show");
    row().py(4.).justify_center().child(
        el().key(format!("hidden-{at}"))
            .px(12.)
            .py(2.)
            .radius(6.)
            .cursor(Cursor::Pointer)
            .hover_fill(color(theme::raised()))
            .role("button")
            .label(label.clone())
            .focusable(true)
            .on_press(move |s: &mut Wasabi| {
                s.revealed.insert(at);
            })
            .child(text(label).font(SMALL).color(color(theme::muted()))),
    )
}

/// React with `emoji`, or take it back if it's already our reaction.
pub(super) fn toggle_reaction(m: &Message, emoji: &str, commands: &UnboundedSender<Command>) {
    let mine = m.reactions.iter().any(|r| r.mine && r.emoji == emoji);
    let _ = commands.send(Command::React {
        row: m.row,
        emoji: if mine {
            String::new()
        } else {
            emoji.to_owned()
        },
    });
}

// Some Linux font stacks supply a monochrome heart even with the
// emoji presentation selector. Keep the red heart distinct from black.
pub(super) fn reaction_glyph(emoji: &str) -> El {
    text(emoji.to_owned())
        .font(style(16., 400.))
        .color(color(if matches!(emoji, "❤️" | "❤") {
            0xe3404b
        } else {
            theme::text()
        }))
}

/// The reactions under a bubble: one pill per emoji, ours shaded.
fn reaction_pills(m: &Message, behind: u32) -> Option<El> {
    if m.reactions.is_empty() {
        return None;
    }
    Some(
        row()
            .gap(2.)
            .flex_wrap()
            .mt(-5.)
            .px(8.)
            .children(m.reactions.iter().enumerate().map(|(i, r)| {
                let message = m.row;
                row()
                    .key(format!("reaction-{}-{i}", m.row))
                    .center_y()
                    .gap(4.)
                    .px(5.)
                    .h(24.)
                    .shadow(1., 2., color(0x000000).alpha(0.1))
                    .radius(12.)
                    .border(2., color(behind))
                    .fill(if r.mine {
                        color(theme::selected())
                    } else {
                        color(theme::bubble_in())
                    })
                    .hover_fill(color(theme::selected()))
                    .cursor(Cursor::Pointer)
                    .role("button")
                    .label(format!("{} {}", r.emoji, r.count))
                    .focusable(true)
                    .press_scale(0.96)
                    .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                        let (x, y) = press_at(tx);
                        s.show_reactors(message, x, y);
                    })
                    .child(reaction_glyph(&r.emoji).font(style(13., 400.)))
                    .when(r.count > 1, |d| {
                        d.child(
                            text(r.count.to_string())
                                .font(SMALL)
                                .color(color(theme::muted())),
                        )
                    })
            })),
    )
}

/// How long WhatsApp lets a message be edited, and deleted for everyone.
pub(super) const EDIT_WINDOW_SECS: i64 = 15 * 60;
pub(super) const REVOKE_WINDOW_SECS: i64 = 48 * 3600;

/// Message text with WhatsApp formatting applied and links clickable.
pub(super) fn rich_text(_row: i64, source: &str) -> El {
    formatted(source, 0)
}

/// [`rich_text`] with `room` unbreakable spaces after it.
fn formatted(source: &str, room: usize) -> El {
    let mut f = crate::format::parse(source);
    if room > 0 {
        // The plain space lets the room wrap to a line of its own.
        f.text.push(' ');
        f.text.extend(std::iter::repeat_n('\u{a0}', room));
    }
    let mut spans = Vec::new();
    let mut strikes = Vec::new();
    for (range, m) in &f.runs {
        let mut span = Span::new(range.start, range.end);
        if m.bold {
            span = span.weight(700.);
        }
        if m.italic {
            span = span.italic();
        }
        if m.strike {
            strikes.push((range.start, range.end, None));
        }
        if m.mono {
            span = span.mono().bg(color(theme::text()).alpha(0.08), 2.);
        }
        if m.link {
            let link = color(theme::link());
            span = span.color(link).underline(link);
        }
        spans.push(span);
    }
    let mut shown = text(f.text)
        .font(prefs::message_style())
        .color(color(theme::text()))
        .wrap_anywhere()
        .selectable(true)
        .selection_color(color(theme::accent()).alpha(0.27))
        .spans(spans)
        .strikes(strikes);
    if f.links.is_empty() {
        return shown;
    }
    for (range, url) in f.links {
        shown = shown.link(Link::new(range, url));
    }
    shown.on_link(|s: &mut Wasabi, url, tx| s.open_link(url, tx))
}

/// A message's text with its time at the bottom right, on the last line.
fn timed_text(m: &Message, body: &str, meta: String) -> El {
    // Digits and letters of 11 px are about 5.6 wide, a space 3.4.
    let width = meta.chars().count() as f32 * 5.6
        + if m.starred { 15. } else { 0. }
        + if m.from_me { 20. } else { 0. }
        + 6.;
    let time = row()
        .gap(4.)
        .center_y()
        .when(m.starred, |d| d.child(star_mark()))
        .child(meta_text(meta))
        .when(m.from_me, |d| d.children(tick(Some(m.status))));
    // Right-to-left text ends on the left, where the time would cover it.
    if right_to_left(body) {
        return col()
            .child(rich_text(m.row, body))
            .child(row().justify_end().mb(-4.).child(time));
    }
    col()
        .child(formatted(
            body,
            // A space is wider in larger text.
            (width / (3.4 * prefs::message_scale())).ceil() as usize,
        ))
        .child(time.pin(None, None, Some(0.), Some(-4.)))
}

/// Whether the first letter is Hebrew or Arabic.
fn right_to_left(text: &str) -> bool {
    text.chars().find(|c| c.is_alphabetic()).is_some_and(
        |c| matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{feff}'),
    )
}

/// The time over the bottom corner of a photo without a caption.
fn photo_meta(m: &Message, meta: &str) -> El {
    let white = color(0xffffff);
    row()
        .pin(None, None, Some(5.), Some(5.))
        .h(18.)
        .px(5.)
        .radius(9.)
        .center_y()
        .gap(3.)
        .fill(color(0x000000).alpha(0.45))
        .when(m.starred, |d| d.child(star_mark().color(white)))
        .child(meta_text(meta.to_owned()).color(white))
        .when(m.from_me, |d| {
            let read = matches!(m.status, Status::Read | Status::Played);
            let tint = if read { color(theme::read()) } else { white };
            d.children(match m.status {
                Status::Sent => Some(icon(Icon::Check, 15.).color(tint)),
                Status::Delivered | Status::Read | Status::Played => {
                    Some(icon(Icon::CheckCheck, 15.).color(tint))
                }
                Status::Queued => Some(icon(Icon::Clock, 12.).color(tint)),
                _ => None,
            })
        })
}

/// Starred messages show a small star before their time, as on the phone.
pub(super) fn star_mark() -> El {
    icon(Icon::Star, 11.).mt(1.)
}

/// The delivery mark for an outgoing message, coloured by state.
pub(super) fn tick(status: Option<Status>) -> Option<El> {
    let (mark, tint) = match status? {
        Status::Queued => ("🕓", theme::muted()),
        Status::Sent => ("✓", theme::muted()),
        Status::Delivered => ("✓✓", theme::muted()),
        Status::Read | Status::Played => ("✓✓", theme::read()),
        Status::Failed => ("⚠ Not sent", theme::danger()),
        Status::Unknown => ("? Status unknown", theme::warn()),
    };
    Some(row().center_y().child(match mark {
        "✓" => icon(Icon::Check, 16.).color(color(tint)),
        "✓✓" => icon(Icon::CheckCheck, 16.).color(color(tint)),
        "🕓" => icon(Icon::Clock, 13.).color(color(tint)),
        _ => text(mark).font(style(11., 400.)).color(color(tint)),
    }))
}

pub(super) fn avatar_size(name: &str, diameter: f32) -> El {
    super::portrait::placeholder("", name, diameter)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_security_line_sits_where_it_happened() {
        let changes = [5, 15, 40];
        let rows = [10, 20, 30];
        let around = |ix: usize, at_start| {
            let earlier = ix.checked_sub(1).map(|p| rows[p]);
            changes_around(&changes, earlier, rows[ix], at_start, ix == 2)
        };
        // Older than what is loaded: not yet.
        assert_eq!(around(0, false), (0, 0));
        assert_eq!(around(0, true), (1, 0));
        assert_eq!(around(1, true), (1, 0));
        assert_eq!(around(2, true), (0, 1));
    }
}
