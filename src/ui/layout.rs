//! Keep enough space for the composer. On narrow windows chat info floats
//! above the right edge instead of squeezing the thread.
use std::sync::OnceLock;

use rune::{Drag, Phase, Transition};

use super::*;

#[derive(Clone, Copy)]
pub(super) enum Divider {
    Inbox,
    Info,
}

/// How wide the icon bar is.
pub(super) const RAIL: f32 = 64.;

pub(super) struct Layout {
    pub inbox: f32,
    pub info: f32,
    pub overlay: bool,
}
impl Layout {
    pub fn new(width: f32, inbox: f32, info: f32) -> Self {
        let inbox = inbox.clamp(328., (width - RAIL - 360.).clamp(328., 512.));
        let info = info.clamp(300., (width - RAIL - inbox).clamp(300., 500.));
        Self {
            inbox,
            info,
            overlay: width - RAIL - inbox - info < 440.,
        }
    }
}

impl Wasabi {
    /// The handle between two columns, centred on `x`.
    pub(super) fn divider(&self, side: Divider, x: f32) -> El {
        el().key(match side {
            Divider::Inbox => "divider-inbox",
            Divider::Info => "divider-info",
        })
        .pin(Some(x - 3.), Some(0.), None, Some(0.))
        .w(7.)
        .justify_center()
        .cursor(Cursor::ResizeColumn)
        .on_drag(move |s: &mut Wasabi, drag: &mut Drag, _| s.resize_column(side, drag))
        .child(el().w(1.).h_full().fill(color(theme::border())))
    }

    /// Follow a divider being dragged, and keep the width once let go.
    fn resize_column(&mut self, side: Divider, drag: &mut Drag) {
        let (width, _) = self.window.get();
        let l = Layout::new(width, self.placement.inbox, self.placement.info);
        match drag.phase {
            // The width the drag started from.
            Phase::Down => {
                drag.data = match side {
                    Divider::Inbox => l.inbox,
                    Divider::Info => l.info,
                }
            }
            _ => {
                let moved = if drag.cancelled() { 0. } else { drag.dx };
                match side {
                    Divider::Inbox => {
                        self.placement.inbox =
                            Layout::new(width, drag.data + moved, self.placement.info).inbox
                    }
                    Divider::Info => {
                        self.placement.info =
                            Layout::new(width, self.placement.inbox, drag.data - moved).info
                    }
                }
                if matches!(drag.phase, Phase::Up) {
                    self.save_placement();
                }
            }
        }
    }

    pub(super) fn panel_layer(&self, l: &Layout) -> Option<El> {
        if !self.info.open {
            return None;
        }
        let content = self.info_panel(l.info)?;
        let panel = col()
            .key("info-panel")
            .w(l.info)
            .h_full()
            .clip_soft(0.)
            .hit()
            // A press on a bare part of the panel stops here, or the backdrop
            // under it would close the panel.
            .on_background_press(|_: &mut Wasabi| {})
            .transition(Transition::opacity())
            .child(content);
        if !l.overlay {
            return Some(panel);
        }
        Some(
            row()
                .key("info-overlay")
                .pin(Some(0.), Some(0.), Some(0.), Some(0.))
                .justify_end()
                .child(
                    el().key("info-backdrop")
                        .pin(Some(0.), Some(0.), Some(0.), Some(0.))
                        .fill(color(0x000000).alpha(22. / 255.))
                        .transition(Transition::opacity())
                        .on_background_press(|s: &mut Wasabi, tx: &mut Tx| {
                            if s.info.open {
                                s.toggle_info(tx);
                            }
                        }),
                )
                .child(panel),
        )
    }

    /// Floats above the composer card while the newest message is out of view.
    pub(super) fn latest_button(&self) -> El {
        el().key("latest")
            .pin(None, Some(-60.), Some(4.), None)
            .size(42., 42.)
            .radius(21.)
            .center()
            .shadow(4., 6., color(0x000000).alpha(0.1))
            .fill(thread::surface())
            .cursor(Cursor::Pointer)
            .hover_fill(color(theme::selected()))
            .press_scale(0.96)
            .role("button")
            .label("Latest messages")
            .focusable(true)
            .transition(Transition::offset(0., 10.).combined(Transition::opacity()))
            .child(icon(Icon::ChevronDown, 24.).color(color(theme::muted())))
            .on_press(|s: &mut Wasabi, tx: &mut Tx| {
                if let Some(thread) = &s.thread {
                    s.highlight = None;
                    tx.scroll_to_bottom(thread_key(&thread.jid));
                }
            })
    }

    pub(super) fn header_padding(&self) -> f32 {
        // Leave room for the window controls until the panel covers them.
        if self.info.open { 14. } else { 112. }
    }

    pub(super) fn thread_header(&self, thread: &Thread, compact: bool) -> El {
        // Channels: no calls, info or chat menu here.
        let channel = updates::is_channel(&thread.jid);
        let action = |id: &'static str, name: Icon, label: &'static str| {
            el().key(id)
                .size(40., 40.)
                .radius(20.)
                .center()
                .cursor(Cursor::Pointer)
                .hover_fill(color(theme::raised()))
                .press_scale(0.96)
                .role("button")
                .label(label)
                .focusable(true)
                .child(icon(name, 20.).color(color(theme::text())))
        };
        let names = self.member_line();
        let mut title = col().min_w(0.).shrink().child(
            text(thread.name.to_string())
                .font(rune::TextStyle::new(16., 500.).lh(22.))
                .color(color(theme::text()))
                .truncate(),
        );
        if !names.is_empty() {
            title = title.child(
                text(names)
                    .font(rune::TextStyle::new(13., 400.).lh(18.))
                    .color(color(theme::muted()))
                    .truncate(),
            );
        }
        let name = row()
            .key("thread-name")
            .center_y()
            .gap(if compact { 10. } else { 15. })
            .min_w(0.)
            .shrink()
            .when(!channel, |d| {
                d.cursor(Cursor::Pointer)
                    .role("button")
                    .label("Chat info")
                    .focusable(true)
                    .on_press(|s: &mut Wasabi, tx: &mut Tx| s.toggle_info(tx))
            })
            .child(self.portrait(&thread.jid, &thread.name, 40.))
            .child(title);
        row()
            .h(64.)
            .center_y()
            .border_sides([0., 0., 1., 0.], color(theme::border()))
            .fill(color(theme::panel()))
            .pl(16.)
            .pr(self.header_padding())
            .gap(4.)
            .child(name)
            .child(frame::drag(
                el().grow(1.).min_w(if compact { 0. } else { 15. }).h_full(),
            ))
            .when(!channel, |d| {
                let unavailable = |label: &'static str, name: Icon| {
                    el().size(40., 40.)
                        .center()
                        .opacity(0.5)
                        .label(label)
                        .child(icon(name, 20.))
                };
                let chat = thread.jid.clone();
                let can = self.can_call(&thread.jid);
                let video = thread.jid.clone();
                d.child(if can {
                    action("video-call", Icon::Video, "Video call").on_press(
                        move |s: &mut Wasabi, _: &mut Tx| s.start_call(video.clone(), true),
                    )
                } else {
                    unavailable("Video call (not available)", Icon::Video)
                })
                .child(if can {
                    action("voice-call", Icon::Phone, "Voice call").on_press(
                        move |s: &mut Wasabi, _: &mut Tx| s.start_call(chat.clone(), false),
                    )
                } else {
                    unavailable("Voice call (not available)", Icon::Phone)
                })
            })
            // A narrow chat keeps room for the calls: search is in its menu.
            .when(channel || !compact, |d| {
                d.child(
                    action("search-in-chat", Icon::Search, "Search in chat")
                        .on_press(|s: &mut Wasabi, tx: &mut Tx| s.search_open_chat(tx)),
                )
            })
            .when_some(
                channel.then(|| self.unfollow_button(&thread.jid)),
                |d, unfollow| d.child(unfollow),
            )
            .when(!channel, |d| {
                d.child(
                    action("chat-options", Icon::EllipsisVertical, "Chat options").on_press(
                        |s: &mut Wasabi, tx: &mut Tx| {
                            let (x, y) = tx
                                .press_point()
                                .map_or((0., 0.), |p| (p.window_x, p.window_y));
                            s.show_popup(popup::Target::Header, x, y, tx);
                        },
                    ),
                )
            })
    }
}

/// The doodles behind the open chat, tiled.
pub(super) fn wallpaper(width: f32, height: f32) -> El {
    static PATTERN: OnceLock<rune::OwnedIcon> = OnceLock::new();
    let pattern = PATTERN.get_or_init(|| {
        // Drawn in the element's colour, not the file's.
        let svg = include_str!("../../assets/chat-pattern.svg")
            .replace("stroke=\"black\"", "stroke=\"currentColor\"");
        rune::OwnedIcon::svg("chat-pattern", svg)
    });
    let cols = (width / 174.).ceil() as usize;
    let rows = (height / 160.).ceil() as usize;
    // Light needs less: dark lines on cream read stronger.
    let dark = theme::current().text > 0x888888;
    let tint = color(theme::text()).alpha(if dark { 0.03 } else { 0.028 });
    el().size(width, height)
        .clip_soft(0.)
        .children((0..rows * cols).map(|i| {
            // The tile is 174 by 160; an icon's box is square, so it is
            // centred 7 above and below.
            rune::icon(pattern.clone(), 174.)
                .color(tint)
                .absolute((i % cols) as f32 * 174., (i / cols) as f32 * 160. - 7.)
        }))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn info_only_shares_space_when_the_thread_fits() {
        assert!(!Layout::new(1360., 376., 356.).overlay);
        assert!(Layout::new(1100., 376., 356.).overlay);
        let narrow = Layout::new(800., 500., 480.);
        assert!(narrow.info + narrow.inbox + RAIL <= 800.);
    }
}
