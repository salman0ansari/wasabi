//! The Settings page: grouped, each choice shown with its current value.

use rune::{Cursor, El, Tx, col, el, row, text};

use super::rt::{BODY, When, color, list_row, style};
use super::updates::heading;
use super::{Icon, Wasabi, icon, theme};
use crate::settings::Preview;

impl Wasabi {
    pub(super) fn settings_list(&self) -> El {
        let dark = self.settings.dark_mode;
        let preview = self.settings.notification_preview;
        let armed = self.unlink_armed;
        col()
            .pb(16.)
            .child(heading("Appearance"))
            .child(setting("Theme", Some("How wasabi looks")).child(segmented(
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
            )))
            .child(heading("Notifications"))
            // Three choices don't fit beside the text in a narrow list.
            .child(setting(
                "Show in notifications",
                Some(match preview {
                    Preview::Full => "Chat, sender and message",
                    Preview::SenderOnly => "Only who it's from",
                    Preview::Hidden => "Only \u{201c}New message\u{201d}",
                }),
            ))
            .child(row().px(20.).pb(8.).child(segmented(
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
            )))
            .when(self.has_tray, |d| {
                let on = self.settings.close_to_tray;
                d.child(heading("Window")).child(
                    setting(
                        "Close to tray",
                        Some(if on {
                            "Closing the window keeps wasabi connected"
                        } else {
                            "Closing the window quits wasabi"
                        }),
                    )
                    .child(
                        switch("close-to-tray", "Close to tray", on)
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.toggle_close_to_tray(tx)),
                    ),
                )
            })
            .child(heading("Account"))
            .child(
                col().px(10.).child(
                    list_row()
                        .key("unlink")
                        .py(16.)
                        .label("Unlink this device")
                        .hover_fill(color(theme::raised()))
                        .on_press(|s: &mut Wasabi, tx: &mut Tx| s.unlink(tx))
                        .child(icon(Icon::LogOut, 24.).color(color(theme::danger())))
                        .child(
                            col().grow(1.).min_w(0.).child(
                                text(if armed {
                                    "Click again to unlink and delete everything here"
                                } else {
                                    "Unlink this device"
                                })
                                .font(style(16., if armed { 600. } else { 400. }))
                                .color(color(theme::danger()))
                                .wrap(),
                            ),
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

/// A label over an optional line explaining the current value; the control
/// goes in as the next child.
fn setting(label: &'static str, note: Option<&'static str>) -> El {
    row().px(20.).py(10.).center_y().gap(16.).child(
        col()
            .grow(1.)
            .min_w(0.)
            .child(
                text(label)
                    .font(style(16., 400.))
                    .color(color(theme::text()))
                    .wrap(),
            )
            .when_some(note, |d, n| {
                d.child(text(n).font(BODY).color(color(theme::muted())).wrap())
            }),
    )
}

/// Choices side by side, the current one raised.
fn segmented<const N: usize>(
    id: &'static str,
    options: [(&'static str, bool); N],
    on_pick: fn(&mut Wasabi, usize, &mut Tx),
) -> El {
    row()
        .padding(3.)
        .radius(999.)
        .border(1., color(theme::border()))
        .gap(2.)
        .children(options.into_iter().enumerate().map(|(i, (label, on))| {
            let tint = color(if on {
                theme::on_chosen()
            } else {
                theme::muted()
            });
            el().key(format!("{id}-{i}"))
                .h(30.)
                .px(12.)
                .center()
                .radius(999.)
                .role("button")
                .label(label)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .when(on, |d| d.fill(color(theme::chosen())))
                .when(!on, |d| d.hover_fill(color(theme::raised())))
                .on_press(move |s: &mut Wasabi, tx: &mut Tx| on_pick(s, i, tx))
                .child(text(label).font(style(14., 600.)).color(tint))
        }))
}

fn switch(key: &'static str, label: &'static str, on: bool) -> El {
    row()
        .key(key)
        .w(40.)
        .h(24.)
        .padding(3.)
        .radius(999.)
        .role("switch")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .fill(color(if on { theme::accent() } else { theme::muted() }))
        .hover_brightness(1.08)
        .when(on, |d| d.justify_end())
        .child(
            el().key("knob")
                .size(18., 18.)
                .radius(999.)
                .fill(color(0xffffff))
                .motion(rune::tok::motion::SNAPPY),
        )
}
