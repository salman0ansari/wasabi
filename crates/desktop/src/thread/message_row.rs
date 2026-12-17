//! Present an exact ordinary saved incoming row. No sender or status is inferred.
use gpui::{Div, Role, Stateful, Text, WindowAppearance, div, prelude::*, px, rgb};
use wasabi_application::inbound::ReceivedRow;

use crate::saved_inbox::utc_minute;

struct BubbleColors {
    surface: u32,
    border: u32,
    ink: u32,
    time: u32,
}

impl BubbleColors {
    fn for_appearance(appearance: WindowAppearance) -> Self {
        if matches!(
            appearance,
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        ) {
            Self {
                surface: 0x242f28,
                border: 0x35433a,
                ink: 0xe4ebe6,
                time: 0xa3b6aa,
            }
        } else {
            Self {
                surface: 0xeaf0eb,
                border: 0xd7e2d9,
                ink: 0x1b2921,
                time: 0x4c6252,
            }
        }
    }
}

pub(super) fn incoming_message(row: &ReceivedRow, appearance: WindowAppearance) -> Stateful<Div> {
    let colors = BubbleColors::for_appearance(appearance);
    let time = utc_minute(row.created_ms);
    // IDs are local to the virtual list; the stored ID is never a visible
    // label or an exposed accessibility identifier. Each text node keeps
    // the same ID relative to the row through scrolling and keyset prepend.
    div()
        .id(("saved-incoming-row", row.id.get() as u64))
        .role(Role::ListItem)
        .flex()
        .items_start()
        .w_full()
        .min_w(px(0.))
        .px_4()
        .py_1()
        .child(
            div()
                .flex()
                .flex_col()
                .gap_1()
                .min_w(px(0.))
                .max_w(px(560.))
                .rounded_lg()
                .border_1()
                .border_color(rgb(colors.border))
                .bg(rgb(colors.surface))
                .px_3()
                .py_2()
                .text_sm()
                .text_color(rgb(colors.ink))
                .whitespace_normal()
                .child(Text::new(
                    "message-body".into(),
                    row.body.as_str().to_owned().into(),
                ))
                .when_some(time, |bubble, time| {
                    bubble.child(
                        div()
                            .self_end()
                            .text_xs()
                            .text_color(rgb(colors.time))
                            .child(Text::new("message-time".into(), time.into())),
                    )
                }),
        )
}

#[cfg(test)]
mod tests {
    use gpui::Element;
    use wasabi_application::inbound::LocalMessageId;
    use wasabi_domain::DirectText;

    use super::*;

    #[test]
    fn ordinary_message_row_keeps_noninteractive_identity_across_appearance() {
        let mut row = ReceivedRow {
            id: LocalMessageId::new(1).unwrap(),
            created_ms: 1_735_689_600_000,
            body: DirectText::new("Owned ordinary saved text".into()).unwrap(),
        };
        let light = incoming_message(&row, WindowAppearance::Light);
        let dark = incoming_message(&row, WindowAppearance::Dark);
        assert_eq!(light.a11y_role(), Some(Role::ListItem));
        assert_eq!(dark.a11y_role(), Some(Role::ListItem));
        assert_eq!(Element::id(&light), Element::id(&dark));
        row.id = LocalMessageId::new(2).unwrap();
        assert_ne!(
            Element::id(&incoming_message(&row, WindowAppearance::Light)),
            Element::id(&light)
        );
    }
}
