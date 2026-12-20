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
const PER_ROW: usize = 13;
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

    pub(super) fn emoji_panel(&self, window: &Window, cx: &mut Context<Self>) -> gpui::AnyElement {
        let viewport = window.viewport_size();
        let width = f32::from(viewport.width);
        let layout = layout::Layout::new(width, self.placement.inbox, self.placement.info);
        let progress = self.motion.emoji.value;
        // Grows from nothing and fades in, as WhatsApp's does; a floor keeps
        // the grid's rows from being zero high.
        let scale = progress.max(0.05);
        let center = (80. + layout.inbox + 41.).clamp(292., (width - 292.).max(292.));
        let height = (f32::from(viewport.height) - 104.).clamp(180., 549.);
        let open = self.picker.mode.is_some();
        div()
            .absolute()
            .inset_0()
            .when(open, |d| {
                d.child(div().absolute().inset_0().occlude().on_mouse_down(
                    gpui::MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.close_picker(window, cx);
                    }),
                ))
            })
            .child(
                div()
                    .absolute()
                    .bottom(px(80.))
                    .left(px(center - 280. * scale))
                    .w(px(560. * scale))
                    .h(px(height * scale))
                    .opacity((progress * 1.6).min(1.))
                    .occlude()
                    .overflow_hidden()
                    .rounded(px(16.))
                    .shadow_lg()
                    .bg(rgb(theme::panel()))
                    .border_1()
                    .border_color(rgb(theme::border()))
                    .flex()
                    .flex_col()
                    .py_2()
                    .child(
                        div()
                            .px_3()
                            .py_1()
                            .flex()
                            .gap_2()
                            .items_center()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .px_3()
                                    .py_2()
                                    .rounded_lg()
                                    .bg(rgb(theme::raised()))
                                    .child(self.picker.filter.clone()),
                            )
                            .child(
                                motion::button("close-emoji", cx)
                                    .cursor_pointer()
                                    .p_1()
                                    .rounded_full()
                                    .hover(|s| s.bg(rgb(theme::raised())))
                                    .child(self.motion.icon("close-emoji", Icon::X, 18.))
                                    .on_click(
                                        cx.listener(|this, _, w, cx| this.close_picker(w, cx)),
                                    ),
                            ),
                    )
                    .child(self.emoji_grid(scale, cx))
                    .when(!open, |d| d.child(div().absolute().inset_0().occlude())),
            )
            .into_any_element()
    }

    fn emoji_grid(&self, scale: f32, cx: &mut Context<Self>) -> gpui::AnyElement {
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
                            .h(px(ROW_HEIGHT * scale))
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
                            .h(px(ROW_HEIGHT * scale))
                            .px(px(16. * scale))
                            .flex()
                            .children(row.iter().map(|emoji| {
                                let emoji: &'static str = emoji;
                                div()
                                    .id(SharedString::from(format!("emoji-{emoji}")))
                                    .size(px(ROW_HEIGHT * scale))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded_md()
                                    .text_size(px(23. * scale))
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
        let count: usize = all
            .iter()
            .map(|line| match line {
                Line::Heading(_) => 0,
                Line::Emojis(row) => row.len(),
            })
            .sum();
        assert_eq!(
            count,
            Group::iter().map(|g| g.emojis().count()).sum::<usize>()
        );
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
