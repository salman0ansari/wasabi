//! Keep enough space for the composer. On narrow windows chat info floats
//! above the right edge instead of squeezing the thread.
use super::*;
use gpui::MouseButton;

#[derive(Clone, Copy)]
pub(super) enum Divider {
    Inbox,
    Info,
}

pub(super) struct Layout {
    pub inbox: f32,
    pub info: f32,
    pub overlay: bool,
}
impl Layout {
    pub fn new(width: f32, inbox: f32, info: f32) -> Self {
        let inbox = inbox.clamp(328., (width - 80. - 360.).clamp(328., 512.));
        let info = info.clamp(300., (width - 80. - inbox).clamp(300., 500.));
        Self {
            inbox,
            info,
            overlay: width - 80. - inbox - info < 440.,
        }
    }
}

impl Wasabi {
    pub(super) fn divider(
        &self,
        side: Divider,
        position: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        div()
            .absolute()
            .top_0()
            .bottom_0()
            .w(px(7.))
            .map(|d| match side {
                Divider::Inbox => d.left(px(position - 3.)),
                Divider::Info => d.right(px(position - 3.)),
            })
            .cursor(gpui::CursorStyle::ResizeColumn)
            .flex()
            .justify_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.resizing = Some(side);
                    cx.notify();
                }),
            )
            .child(div().h_full().w(px(1.)).bg(rgb(theme::border())))
    }

    pub(super) fn resizing_layer(&self, side: Divider, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .absolute()
            .inset_0()
            .occlude()
            .cursor(gpui::CursorStyle::ResizeColumn)
            .on_mouse_move(
                cx.listener(move |this, event: &gpui::MouseMoveEvent, w, cx| {
                    if !event.dragging() {
                        this.resizing = None;
                    } else {
                        let x = f32::from(event.position.x);
                        let width = f32::from(w.viewport_size().width);
                        match side {
                            Divider::Inbox => {
                                this.placement.inbox =
                                    Layout::new(width, x - 80., this.placement.info).inbox
                            }
                            Divider::Info => {
                                this.placement.info =
                                    Layout::new(width, this.placement.inbox, width - x).info
                            }
                        }
                        this.save_placement(cx);
                    }
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.resizing = None;
                    cx.notify();
                    cx.stop_propagation();
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    this.resizing = None;
                    cx.notify();
                }),
            )
    }

    pub(super) fn panel_layer(
        &self,
        l: &Layout,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<gpui::AnyElement> {
        let content = self.info_panel(l.info, window, cx)?;
        // Clip a full-width page. Only the portion already on screen
        // takes space away from the conversation.
        let progress = self.motion.info.value;
        let panel = div()
            .relative()
            .flex_none()
            .h_full()
            .w(px(l.info * progress))
            .overflow_hidden()
            .occlude()
            .child(div().h_full().w(px(l.info)).child(content))
            .when(!self.info.open, |d| {
                d.child(div().absolute().inset_0().occlude())
            });
        if !l.overlay {
            return Some(panel.into_any_element());
        }
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .justify_end()
                .child(
                    div()
                        .absolute()
                        .inset_0()
                        .occlude()
                        .bg(rgba((22. * progress) as u32))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                if this.info.open {
                                    this.toggle_info(cx);
                                }
                            }),
                        ),
                )
                .child(panel)
                .into_any_element(),
        )
    }

    pub(super) fn header_padding(&self) -> f32 {
        // Leave room for the window controls until the panel covers them.
        (106. - 300. * self.motion.info.value).max(14.)
    }

    pub(super) fn thread_header(
        &self,
        thread: &Thread,
        compact: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let unfollow = super::updates::is_channel(&thread.jid)
            .then(|| self.unfollow_button(&thread.jid, cx).into_any_element());
        let action = |id: &'static str, name| {
            motion::button(id, cx)
                .size(px(34.))
                .flex_none()
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(|s| s.bg(rgb(theme::raised())))
                .child(
                    self.motion
                        .icon(id, name, 19.)
                        .text_color(rgb(theme::text())),
                )
        };
        let names = self.member_line();
        // Channels: no calls, info or chat menu here.
        let channel = super::updates::is_channel(&thread.jid);
        div()
            .h(px(64.))
            .flex_none()
            .items_center()
            .border_b_1()
            .border_color(rgb(theme::border()))
            .bg(rgb(theme::panel()))
            .flex()
            .pl_4()
            .pr(px(self.header_padding()))
            .gap_1()
            .child(
                div()
                    .id("thread-name")
                    .flex()
                    .items_center()
                    .gap_3()
                    .min_w_0()
                    .when(!channel, |d| {
                        d.cursor_pointer()
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_info(cx)))
                    })
                    .child(self.portrait(&thread.jid, &thread.name, 43., cx))
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(15.5))
                                    .font_weight(gpui::FontWeight::SEMIBOLD)
                                    .child(thread.name.clone()),
                            )
                            .when(!names.is_empty(), |d| {
                                d.child(
                                    div()
                                        .text_xs()
                                        .truncate()
                                        .text_color(rgb(theme::muted()))
                                        .child(names),
                                )
                            }),
                    ),
            )
            .child(frame::drag().flex_1().min_w(px(15.)).h_full())
            .when(!compact && !channel, |d| {
                d.children([Icon::Video, Icon::Phone].map(|name| {
                    div()
                        .size(px(36.))
                        .flex_none()
                        .flex()
                        .items_center()
                        .justify_center()
                        .opacity(0.5)
                        .child(icon(name, 20.))
                }))
            })
            .child(
                action("search-in-chat", Icon::Search)
                    .on_click(cx.listener(|this, _, _, cx| this.search_open_chat(cx))),
            )
            .children(unfollow)
            .when(!channel, |d| {
                d.child(
                    action("chat-options", Icon::EllipsisVertical).on_click(cx.listener(
                        |this, e: &gpui::ClickEvent, w, cx| {
                            this.show_popup(popup::Target::Header, e.position(), w, cx)
                        },
                    )),
                )
            })
    }
}

pub(super) fn wallpaper(width: f32, height: f32) -> gpui::Div {
    let cols = (width / 174.).ceil() as usize;
    let rows = (height / 160.).ceil() as usize;
    div()
        .absolute()
        .inset_0()
        .overflow_hidden()
        .children((0..rows * cols).map(move |i| {
            gpui::svg()
                .data(include_bytes!("../../assets/chat-pattern.svg"))
                .absolute()
                .left(px((i % cols) as f32 * 174.))
                .top(px((i / cols) as f32 * 160.))
                .w(px(174.))
                .h(px(160.))
                .text_color(rgb(theme::text()))
                .opacity(0.039)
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
        assert!(narrow.info + narrow.inbox + 80. <= 800.);
    }
}
