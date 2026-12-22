//! The Settings page: grouped, each choice shown with its current value.

use rune::{Cursor, El, Tx, col, el, row, text};

use super::rt::{BODY, SMALL, When, color, style};
use super::{Wasabi, theme};
use crate::settings::Preview;

impl Wasabi {
    pub(super) fn settings_list(&self) -> El {
        let dark = self.settings.dark_mode;
        let preview = self.settings.notification_preview;
        col()
            .gap(20.)
            .pt(8.)
            .child(section("Appearance").child(setting(
                "Theme",
                None,
                segmented(
                    "theme",
                    [("Light", !dark), ("Dark", dark)],
                    |this, i, _tx| {
                        let dark = i == 1;
                        if this.settings.dark_mode != dark {
                            this.settings.dark_mode = dark;
                            this.set_theme(theme::load(dark));
                            this.save_settings();
                        }
                    },
                ),
            )))
            .child(section("Notifications").child(setting(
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
                    |this, i, _tx| {
                        this.settings.notification_preview =
                            [Preview::Full, Preview::SenderOnly, Preview::Hidden][i];
                        this.save_settings();
                    },
                ),
            )))
            .when(self.has_tray, |d| {
                let on = self.settings.close_to_tray;
                d.child(
                    section("Window").child(setting(
                        "Close to tray",
                        Some(if on {
                            "Closing the window keeps wasabi connected"
                        } else {
                            "Closing the window quits wasabi"
                        }),
                        switch("close-to-tray", "Close to tray", on)
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.toggle_close_to_tray(tx)),
                    )),
                )
            })
            .child(
                section("Account").child(
                    col()
                        .key("unlink")
                        .px(4.)
                        .py(4.)
                        .hover_group()
                        .role("button")
                        .focusable(true)
                        .cursor(Cursor::Pointer)
                        .on_press(|s: &mut Wasabi, tx: &mut Tx| s.unlink(tx))
                        .child(
                            text(if self.unlink_armed {
                                "Click again to unlink and delete everything here"
                            } else {
                                "Unlink this device"
                            })
                            .font(if self.unlink_armed {
                                style(14., 600.)
                            } else {
                                BODY
                            })
                            .color(color(theme::danger()))
                            .group_opacity(1., 0.8)
                            .wrap(),
                        ),
                ),
            )
    }

    fn save_settings(&self) {
        if let Err(e) = self.settings.save() {
            log::warn!("could not save settings: {e:#}");
        }
    }
}

fn section(title: &'static str) -> El {
    col().gap(4.).child(
        col().px(4.).pb(4.).child(
            text(title)
                .font(style(12., 600.))
                .color(color(theme::muted())),
        ),
    )
}

/// A label, an optional line explaining the current value, and a control.
fn setting(label: &'static str, note: Option<&'static str>, control: El) -> El {
    row()
        .px(4.)
        .py(4.)
        .center_y()
        .justify_between()
        .gap(12.)
        .child(
            col()
                .grow(1.)
                .min_w(0.)
                .child(text(label).font(BODY).color(color(theme::text())).wrap())
                .when_some(note, |d, n| {
                    d.child(text(n).font(SMALL).color(color(theme::muted())).wrap())
                }),
        )
        .child(control)
}

/// Choices side by side, the current one raised.
fn segmented<const N: usize>(
    id: &'static str,
    options: [(&'static str, bool); N],
    on_pick: fn(&mut Wasabi, usize, &mut Tx),
) -> El {
    row()
        .padding(3.)
        .radius(8.)
        .fill(color(theme::raised()))
        .gap(2.)
        .children(options.into_iter().enumerate().map(|(i, (label, on))| {
            el().key(format!("{id}-{i}"))
                .px(10.)
                .py(4.)
                .radius(6.)
                .hover_group()
                .role("button")
                .label(label)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .when(on, |d| d.fill(color(theme::selected())))
                .on_press(move |s: &mut Wasabi, tx: &mut Tx| on_pick(s, i, tx))
                .child(if on {
                    text(label)
                        .font(style(12., 600.))
                        .color(color(theme::accent()))
                } else {
                    text(label)
                        .font(SMALL)
                        .color(color(theme::muted()))
                        .group_color(color(theme::text()))
                })
        }))
}

fn switch(key: &'static str, label: &'static str, on: bool) -> El {
    row()
        .key(key)
        .w(38.)
        .h(22.)
        .padding(3.)
        .radius(999.)
        .role("switch")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .fill(color(if on { theme::accent() } else { theme::border() }))
        .when(on, |d| d.justify_end())
        .child(
            el().key("knob")
                .size(16., 16.)
                .radius(999.)
                .fill(color(0xffffff))
                .motion(rune::tok::motion::SNAPPY),
        )
}
