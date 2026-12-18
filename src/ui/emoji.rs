//! The emoji picker: every emoji by group, or those whose name matches what
//! is typed. It fills the picker overlay, for a reaction or the composer.
use super::*;
use emojis::Group;

/// Where a picked emoji goes.
pub(super) enum EmojiTarget {
    /// React to this message with it.
    React(Box<Message>),
    /// Type it into the message box.
    Composer,
}

/// Emojis per grid row.
const PER_ROW: usize = 9;
/// Grid rows and headings share one height, so the list can be virtual.
const ROW_HEIGHT: f32 = 40.;

/// One line of the grid.
#[derive(Debug, PartialEq)]
enum Line {
    Heading(&'static str),
    Emojis(Vec<&'static str>),
}

fn group_name(group: Group) -> &'static str {
    match group {
        Group::SmileysAndEmotion => "Smileys",
        Group::PeopleAndBody => "People",
        Group::AnimalsAndNature => "Animals and nature",
        Group::FoodAndDrink => "Food and drink",
        Group::TravelAndPlaces => "Travel and places",
        Group::Activities => "Activities",
        Group::Objects => "Objects",
        Group::Symbols => "Symbols",
        Group::Flags => "Flags",
    }
}

/// The grid for a lowercase query: every group with its heading, or with a
/// query, just the matches.
fn lines(query: &str) -> Vec<Line> {
    let rows = |emojis: Vec<&'static str>| {
        emojis
            .chunks(PER_ROW)
            .map(|row| Line::Emojis(row.to_vec()))
            .collect::<Vec<_>>()
    };
    if query.is_empty() {
        return Group::iter()
            .flat_map(|group| {
                let emojis = group.emojis().map(|e| e.as_str()).collect();
                std::iter::once(Line::Heading(group_name(group))).chain(rows(emojis))
            })
            .collect();
    }
    // An exact name or shortcode first, then the best fuzzy matches.
    let mut fuzzy = super::fuzzy::Fuzzy::new(query);
    let mut score = |text: &str| {
        if text.eq_ignore_ascii_case(query) {
            Some(u32::MAX)
        } else {
            fuzzy.score(text)
        }
    };
    let mut found: Vec<(u32, &'static str)> = emojis::iter()
        .filter_map(|e| {
            let by_name = score(e.name());
            let by_code = e
                .shortcodes()
                .filter_map(|c| score(&c.replace('_', " ")))
                .max();
            by_name.max(by_code).map(|s| (s, e.as_str()))
        })
        .collect();
    found.sort_by_key(|(score, _)| std::cmp::Reverse(*score));
    rows(found.into_iter().map(|(_, e)| e).collect())
}

impl Wasabi {
    pub(super) fn open_emoji(
        &mut self,
        target: EmojiTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.reacting = None;
        self.menu = None;
        self.open_picker(PickerMode::Emoji(target), window, cx);
    }

    /// The first emoji for the filter, for Enter.
    pub(super) fn first_emoji(&self) -> Option<&'static str> {
        lines(&self.picker.query)
            .into_iter()
            .find_map(|line| match line {
                Line::Emojis(row) => row.first().copied(),
                Line::Heading(_) => None,
            })
    }

    pub(super) fn choose_emoji(&mut self, emoji: &str, cx: &mut Context<Self>) {
        match self.picker.mode.take() {
            Some(PickerMode::Emoji(EmojiTarget::React(m))) => {
                toggle_reaction(&m, emoji, &self.commands);
            }
            Some(PickerMode::Emoji(EmojiTarget::Composer)) => {
                self.composer.update(cx, |c, cx| c.insert(emoji, cx));
            }
            _ => {}
        }
        self.focus_composer = true;
        cx.notify();
    }

    /// The emoji grid, for the picker overlay.
    pub(super) fn emoji_grid(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let lines = Rc::new(lines(&self.picker.query));
        if lines.is_empty() {
            return div()
                .px_4()
                .py_6()
                .text_color(rgb(theme::muted()))
                .child("No emoji found")
                .into_any_element();
        }
        let count = lines.len();
        uniform_list(
            "emoji-grid",
            count,
            cx.processor(move |_, range: std::ops::Range<usize>, _, cx| {
                range
                    .map(|ix| match &lines[ix] {
                        Line::Heading(name) => div()
                            .h(px(ROW_HEIGHT))
                            .px_4()
                            .flex()
                            .items_end()
                            .pb_1()
                            .text_xs()
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .text_color(rgb(theme::accent()))
                            .child(*name)
                            .into_any_element(),
                        Line::Emojis(row) => div()
                            .h(px(ROW_HEIGHT))
                            .px_3()
                            .flex()
                            .children(row.iter().map(|emoji| {
                                let emoji: &'static str = emoji;
                                div()
                                    .id(SharedString::from(format!("emoji-{emoji}")))
                                    .size(px(ROW_HEIGHT))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .text_xl()
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgb(theme::raised())))
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.choose_emoji(emoji, cx)
                                    }))
                                    .child(emoji)
                            }))
                            .into_any_element(),
                    })
                    .collect()
            }),
        )
        .flex_1()
        .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_group_has_a_heading_and_rows() {
        let all = lines("");
        let headings = all.iter().filter(|l| matches!(l, Line::Heading(_))).count();
        assert_eq!(headings, Group::iter().count());
        assert!(all.len() > 200);
        assert!(all.iter().all(|l| match l {
            Line::Emojis(row) => (1..=PER_ROW).contains(&row.len()),
            Line::Heading(_) => true,
        }));
    }

    #[test]
    fn names_and_shortcodes_find_emoji() {
        let first = |q: &str| match lines(q).into_iter().next() {
            Some(Line::Emojis(row)) => row[0],
            other => panic!("{other:?}"),
        };
        assert_eq!(first("thumbs up"), "👍");
        assert_eq!(first("heart"), "❤️");
        assert!(lines("qqqqqq").is_empty());
        // Exact names win, and a letter or two missing still finds it.
        assert_eq!(first("cat"), "🐱");
        assert_eq!(first("thmbs up"), "👍");
        assert_eq!(first("fire"), "🔥");
    }
}
