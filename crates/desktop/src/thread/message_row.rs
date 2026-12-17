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

const UTC_DAY_MS: i64 = 86_400_000;
const SHORT_GAP_MS: i64 = 5 * 60_000;

#[derive(Debug, PartialEq, Eq)]
enum AfterRow {
    End,
    Compact,
    Space,
    NextDay(String),
}

fn after_row(row: &ReceivedRow, time: Option<&str>, next: Option<&ReceivedRow>) -> AfterRow {
    let Some(next) = next else {
        return AfterRow::End;
    };
    let Some(gap) = next.created_ms.checked_sub(row.created_ms) else {
        return AfterRow::Space;
    };
    if time.is_none() || gap < 0 {
        return AfterRow::Space;
    }
    if row.created_ms / UTC_DAY_MS == next.created_ms / UTC_DAY_MS {
        // This whole UTC day is representable because the current date is,
        // and the exact ascending received window supplies the successor.
        return if gap <= SHORT_GAP_MS {
            AfterRow::Compact
        } else {
            AfterRow::Space
        };
    }
    let next_time = utc_minute(next.created_ms);
    match next_time.as_deref().and_then(|time| time.split_once(' ')) {
        Some((next_date, _)) => AfterRow::NextDay(format!("{next_date} UTC")),
        None => AfterRow::Space,
    }
}

fn utc_day_boundary(day: String, colors: &BubbleColors) -> Div {
    div()
        .flex()
        .items_center()
        .w_full()
        .gap_3()
        .pt_3()
        .pb_2()
        .text_xs()
        .text_color(rgb(colors.time))
        .child(div().flex_1().h(px(1.)).bg(rgb(colors.border)))
        .child(
            div()
                .id("following-utc-day")
                .role(Role::Heading)
                .aria_level(3)
                .child(Text::new("next-utc-day".into(), day.into())),
        )
        .child(div().flex_1().h(px(1.)).bg(rgb(colors.border)))
}

pub(super) fn incoming_message(
    row: &ReceivedRow,
    next: Option<&ReceivedRow>,
    appearance: WindowAppearance,
) -> Stateful<Div> {
    let colors = BubbleColors::for_appearance(appearance);
    let time = utc_minute(row.created_ms);
    let trailing = after_row(row, time.as_deref(), next);
    // IDs are local to the virtual list; the stored ID is never a visible
    // label or an exposed accessibility identifier. Each text node keeps
    // the same ID relative to the row through scrolling and keyset prepend.
    let rendered = div()
        .id(("saved-incoming-row", row.id.get() as u64))
        .role(Role::ListItem)
        .flex()
        .flex_col()
        .items_start()
        .w_full()
        .min_w(px(0.))
        .px_4()
        .pt(px(2.))
        .child(
            div().flex().w_full().min_w(px(0.)).child(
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
            ),
        );
    match trailing {
        AfterRow::End => rendered.pb_1(),
        AfterRow::Compact => rendered.pb(px(2.)),
        AfterRow::Space => rendered.pb_2(),
        AfterRow::NextDay(day) => rendered.child(utc_day_boundary(day, &colors)),
    }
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
        let light = incoming_message(&row, None, WindowAppearance::Light);
        let dark = incoming_message(&row, None, WindowAppearance::Dark);
        assert_eq!(light.a11y_role(), Some(Role::ListItem));
        assert_eq!(dark.a11y_role(), Some(Role::ListItem));
        assert_eq!(Element::id(&light), Element::id(&dark));
        row.id = LocalMessageId::new(2).unwrap();
        assert_ne!(
            Element::id(&incoming_message(&row, None, WindowAppearance::Light)),
            Element::id(&light)
        );
    }
}

#[cfg(test)]
mod chronology {
    use super::*;
    use wasabi_application::inbound::LocalMessageId;
    use wasabi_domain::DirectText;

    fn row(id: i64, ms: i64) -> ReceivedRow {
        ReceivedRow {
            id: LocalMessageId::new(id).unwrap(),
            created_ms: ms,
            body: DirectText::new("Owned ordinary saved text".into()).unwrap(),
        }
    }

    #[test]
    fn joints_use_the_exact_adjacent_saved_utc_times() {
        const NEW_YEAR: i64 = 1_735_689_600_000;
        let r = row(1, NEW_YEAR - 60_000);
        let classify =
            |next: Option<&ReceivedRow>| after_row(&r, utc_minute(r.created_ms).as_deref(), next);
        assert_eq!(
            classify(Some(&row(2, NEW_YEAR))),
            AfterRow::NextDay("2025-01-01 UTC".into())
        );
        assert_eq!(
            classify(Some(&row(2, 253_402_300_800_000))),
            AfterRow::Space
        );
        assert_eq!(classify(Some(&row(2, NEW_YEAR - 120_000))), AfterRow::Space);
        assert_eq!(classify(None), AfterRow::End);

        let r = row(1, NEW_YEAR + 3_600_000);
        let classify = |gap| {
            after_row(
                &r,
                utc_minute(r.created_ms).as_deref(),
                Some(&row(2, r.created_ms + gap)),
            )
        };
        assert_eq!(classify(0), AfterRow::Compact);
        assert_eq!(classify(SHORT_GAP_MS), AfterRow::Compact);
        assert_eq!(classify(SHORT_GAP_MS + 1), AfterRow::Space);
    }
}
