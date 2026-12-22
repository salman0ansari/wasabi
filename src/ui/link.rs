//! The link screen: QR code or phone number.
use super::*;

impl Wasabi {
    pub(super) fn render_link(&self, qr: Option<String>) -> El {
        let code = match qr {
            Some(qr) => qr_code(&qr),
            None => el()
                .size(264., 264.)
                .center()
                .child(muted("Waiting for a code…")),
        };
        centered(
            col()
                .center_y()
                .gap(20.)
                .w_full()
                .max_w(440.)
                .child(
                    text("Link wasabi")
                        .font(style(24., 600.))
                        .color(color(theme::text())),
                )
                .child(
                    col()
                        .padding(12.)
                        .radius(6.)
                        .border(1., color(theme::warn()))
                        .child(
                            text(
                                "wasabi is an unofficial WhatsApp client. It isn't made or \
                                 approved by WhatsApp or Meta, and using it could get your \
                                 account restricted.",
                            )
                            .font(BODY)
                            .color(color(theme::warn()))
                            .wrap(),
                        ),
                )
                .when(!self.phone.active, |d| {
                    d.child(
                        el().padding(12.)
                            .radius(8.)
                            .fill(color(0xffffff))
                            .child(code),
                    )
                    .child(steps(&[
                        "1. Open WhatsApp on your phone",
                        "2. Settings → Linked devices → Link a device",
                        "3. Point your phone at this code",
                    ]))
                })
                .when(self.phone.active, |d| d.child(self.render_phone_link()))
                .child(
                    text(if self.phone.active {
                        "Use a QR code instead"
                    } else {
                        "Link with phone number instead"
                    })
                    .font(BODY)
                    .color(color(theme::accent()))
                    .key("link-mode")
                    .role("button")
                    .focusable(true)
                    .cursor(Cursor::Pointer)
                    .hover_brightness(1.2)
                    .on_press(|s: &mut Wasabi, tx: &mut Tx| {
                        s.phone.active = !s.phone.active;
                        if s.phone.active {
                            tx.focus_when_shown(s.phone.input.key, false);
                        }
                    }),
                ),
        )
    }

    fn render_phone_link(&self) -> El {
        let status = match (&self.phone.result, self.phone.waiting) {
            (_, true) => muted("Asking WhatsApp for a code…"),
            (Some(Ok(code)), _) => col()
                .center_y()
                .gap(12.)
                .child(
                    text(format_pair_code(code))
                        .font(style(30., 700.))
                        .color(color(theme::accent())),
                )
                .child(steps(&[
                    "1. WhatsApp on your phone should show a notification: tap it",
                    "   (or Settings → Linked devices → Link a device →",
                    "   Link with phone number instead)",
                    "2. Enter this code",
                ])),
            (Some(Err(e)), _) => text(e.clone())
                .font(BODY)
                .color(color(theme::danger()))
                .wrap(),
            (None, false) => muted("Press Enter to get a code"),
        };
        col()
            .w_full()
            .center_y()
            .gap(16.)
            .child(
                col()
                    .w_full()
                    .px(16.)
                    .py(8.)
                    .radius(8.)
                    .fill(color(theme::raised()))
                    .child(self.phone.input.view(|s| Some(&mut s.phone.input))),
            )
            .child(status)
    }
}

/// Numbered instructions, one per line.
fn steps(lines: &[&'static str]) -> El {
    col().gap(4.).children(
        lines
            .iter()
            .map(|line| text(*line).font(BODY).color(color(theme::muted())).wrap()),
    )
}

/// Draw a QR code as black squares on white.
fn qr_code(data: &str) -> El {
    let code = qrcode::QrCode::new(data.as_bytes()).ok();
    rune::canvas_with(move |size, _scale| {
        let mut shape = rune::Shape::new();
        let Some(code) = &code else { return shape };
        let width = code.width();
        let cell = size[0] / width as f32;
        for (i, module) in code.to_colors().iter().enumerate() {
            if *module == qrcode::Color::Dark {
                let (x, y) = ((i % width) as f32, (i / width) as f32);
                shape = shape.rect([cell * x, cell * y, cell, cell], color(0x000000));
            }
        }
        shape
    })
    .size(240., 240.)
}
