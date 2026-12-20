//! The Settings page: grouped, each choice shown with its current value.

use gpui::{Context, SharedString, div, prelude::*, px, rgb};

use super::{Wasabi, theme};
use crate::settings::Preview;

impl Wasabi {
    pub(super) fn settings_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let dark = self.settings.dark_mode;
        let preview = self.settings.notification_preview;
        div()
            .flex()
            .flex_col()
            .gap_5()
            .pt_2()
            .child(section("Appearance").child(row(
                "Theme",
                None,
                segmented(
                    "theme",
                    [("Light", !dark), ("Dark", dark)],
                    cx.listener(|this, i: &usize, _, cx| {
                        let dark = *i == 1;
                        if this.settings.dark_mode != dark {
                            this.settings.dark_mode = dark;
                            this.set_theme(theme::load(dark), cx);
                            this.save_settings();
                        }
                        cx.notify();
                    }),
                ),
            )))
            .child(section("Notifications").child(row(
                "Show",
                Some(match preview {
                    Preview::Full => "Chat, sender and message",
                    Preview::SenderOnly => "Only who it's from",
                    Preview::Hidden => "Only \u{201c}New message\u{201d}",
                }),
                segmented(
                    "preview",
                    [
                        ("Message", preview == Preview::Full),
                        ("Sender", preview == Preview::SenderOnly),
                        ("Nothing", preview == Preview::Hidden),
                    ],
                    cx.listener(|this, i: &usize, _, cx| {
                        this.settings.notification_preview =
                            [Preview::Full, Preview::SenderOnly, Preview::Hidden][*i];
                        this.save_settings();
                        cx.notify();
                    }),
                ),
            )))
            .when(self.has_tray, |d| {
                let on = self.settings.close_to_tray;
                d.child(
                    section("Window").child(row(
                        "Close to tray",
                        Some(if on {
                            "Closing the window keeps wasabi connected"
                        } else {
                            "Closing the window quits wasabi"
                        }),
                        switch("close-to-tray", on)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_close_to_tray(cx))),
                    )),
                )
            })
            .child(
                section("Account").child(
                    div()
                        .id("unlink")
                        .px_1()
                        .py_1()
                        .cursor_pointer()
                        .text_color(rgb(theme::danger()))
                        .when(self.unlink_armed, |d| {
                            d.font_weight(gpui::FontWeight::SEMIBOLD)
                        })
                        .hover(|s| s.opacity(0.8))
                        .on_click(cx.listener(|this, _, _, cx| this.unlink(cx)))
                        .child(if self.unlink_armed {
                            "Click again to unlink and delete everything here"
                        } else {
                            "Unlink this device"
                        }),
                ),
            )
    }

    fn save_settings(&self) {
        if let Err(e) = self.settings.save() {
            log::warn!("could not save settings: {e:#}");
        }
    }
}

fn section(title: &'static str) -> gpui::Div {
    div().flex().flex_col().gap_1().child(
        div()
            .px_1()
            .pb_1()
            .text_xs()
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_color(rgb(theme::muted()))
            .child(title),
    )
}

/// A label, an optional line explaining the current value, and a control.
fn row(label: &'static str, note: Option<&'static str>, control: impl IntoElement) -> gpui::Div {
    div()
        .px_1()
        .py_1()
        .flex()
        .items_center()
        .justify_between()
        .gap_3()
        .child(
            div()
                .min_w_0()
                .flex()
                .flex_col()
                .child(label)
                .children(note.map(|n| div().text_xs().text_color(rgb(theme::muted())).child(n))),
        )
        .child(div().flex_none().child(control))
}

/// Choices side by side, the current one raised.
fn segmented<const N: usize>(
    id: &'static str,
    options: [(&'static str, bool); N],
    on_pick: impl Fn(&usize, &mut gpui::Window, &mut gpui::App) + 'static,
) -> impl IntoElement {
    let on_pick = std::rc::Rc::new(on_pick);
    div()
        .p(px(3.))
        .rounded_lg()
        .bg(rgb(theme::raised()))
        .flex()
        .gap(px(2.))
        .text_xs()
        .children(options.into_iter().enumerate().map(|(i, (label, on))| {
            let on_pick = on_pick.clone();
            div()
                .id(SharedString::from(format!("{id}-{i}")))
                .px_2p5()
                .py_1()
                .rounded_md()
                .cursor_pointer()
                .when(on, |d| {
                    d.bg(rgb(theme::selected()))
                        .text_color(rgb(theme::accent()))
                        .font_weight(gpui::FontWeight::SEMIBOLD)
                })
                .when(!on, |d| {
                    d.text_color(rgb(theme::muted()))
                        .hover(|s| s.text_color(rgb(theme::text())))
                })
                .on_click(move |_, window, cx| on_pick(&i, window, cx))
                .child(label)
        }))
}

fn switch(id: &'static str, on: bool) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .w(px(38.))
        .h(px(22.))
        .p(px(3.))
        .rounded_full()
        .cursor_pointer()
        .bg(rgb(if on { theme::accent() } else { theme::border() }))
        .flex()
        .when(on, |d| d.justify_end())
        .child(div().size(px(16.)).rounded_full().bg(rgb(0xffffff)))
}
