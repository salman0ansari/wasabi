//! The emoji picker: every emoji by group, or those whose name matches what
//! is typed. It fills the picker overlay, for a reaction or the composer.
//! For the composer it also has a Stickers tab: stickers from this account's
//! history, sent again as they are. There's no GIF tab: WhatsApp's GIF search
//! goes through outside services, and wasabi keeps no GIF flag to list local
//! ones.
use super::rt::{field_box, round_button};
use super::thread::toggle_reaction;
use super::*;
use emojis::Group;
use rune::{SurfaceFit, Transition};

/// Where a picked emoji goes.
pub(super) enum EmojiTarget {
    /// React to this message with it.
    React(Box<Message>),
    /// Type it into the message box.
    Composer,
}

/// The panel's tab, and stickers read when the Stickers tab opens.
#[derive(Default)]
pub(super) struct EmojiTabs {
    /// The Stickers tab was chosen last; it's kept for the next open.
    stickers_tab: bool,
    /// The panel is open for the composer, so it has tabs.
    composer: bool,
    stickers: Option<Rc<Vec<Message>>>,
    _load: Option<Task>,
    grid: std::cell::RefCell<Option<Grid>>,
}

struct Grid {
    query: String,
    rows: Rc<Vec<Line>>,
}

impl EmojiTabs {
    /// Virtual rows and the Enter key share one ranking until the input changes.
    fn rows(&self, query: &str) -> Rc<Vec<Line>> {
        let mut grid = self.grid.borrow_mut();
        if let Some(current) = grid.as_ref().filter(|g| g.query == query) {
            return current.rows.clone();
        }
        let rows = Rc::new(lines(query));
        *grid = Some(Grid {
            query: query.to_owned(),
            rows: rows.clone(),
        });
        rows
    }
}

/// Emojis per grid row.
const PER_ROW: usize = 13;
/// Stickers per grid row, and the side of each cell.
const STICKERS_PER_ROW: usize = 5;
const STICKER_CELL: f32 = 104.;
/// How many different stickers the tab lists.
const STICKER_LIMIT: usize = 100;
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
    pub(super) fn open_emoji(&mut self, target: EmojiTarget, tx: &mut Tx) {
        self.emoji_tabs.composer = matches!(target, EmojiTarget::Composer);
        if self.emoji_tabs.composer && self.emoji_tabs.stickers_tab {
            self.load_stickers(tx);
        }
        self.open_picker(PickerMode::Emoji(target), tx);
    }

    /// The Stickers tab is showing: typing a search goes back to emoji.
    fn showing_stickers(&self) -> bool {
        self.emoji_tabs.composer && self.emoji_tabs.stickers_tab && self.picker.query.is_empty()
    }

    fn show_stickers(&mut self, on: bool, tx: &mut Tx) {
        if on {
            self.load_stickers(tx);
        }
        self.emoji_tabs.stickers_tab = on;
    }

    fn load_stickers(&mut self, _tx: &mut Tx) {
        let paths = self.paths.clone();
        self.emoji_tabs._load = Some(self.work(
            move || read(&paths, |s| s.recent_stickers(STICKER_LIMIT)).unwrap_or_default(),
            |this, stickers, _tx| this.emoji_tabs.stickers = Some(Rc::new(stickers)),
        ));
    }

    /// Send a sticker from history to the open chat.
    fn send_sticker(&mut self, row: i64, tx: &mut Tx) {
        let Some(chat) = self.selected.clone() else {
            return;
        };
        let _ = self.commands.send(Command::SendSticker { row, chat });
        self.close_picker(tx);
    }

    /// The first emoji for the filter, for Enter.
    pub(super) fn first_emoji(&self) -> Option<&'static str> {
        if self.showing_stickers() {
            return None;
        }
        self.emoji_tabs
            .rows(&self.picker.query)
            .iter()
            .find_map(|line| match line {
                Line::Emojis(row) => row.first().copied(),
                Line::Heading(_) => None,
            })
    }

    pub(super) fn choose_emoji(&mut self, emoji: &str, tx: &mut Tx) {
        match self.picker.mode.take() {
            Some(PickerMode::Emoji(EmojiTarget::React(m))) => {
                toggle_reaction(&m, emoji, &self.commands);
            }
            Some(PickerMode::Emoji(EmojiTarget::Composer)) => {
                self.composer.insert(emoji);
            }
            _ => {}
        }
        self.focus_main(tx);
    }

    pub(super) fn emoji_panel(&self) -> El {
        let (width, window_height) = self.window.get();
        let layout = layout::Layout::new(width, self.placement.inbox, self.placement.info);
        let center = (layout::RAIL + layout.inbox + 41.).clamp(292., (width - 292.).max(292.));
        let height = (window_height - 104.).clamp(180., 549.);
        let panel = col()
            .key("emoji-panel")
            .absolute(center - 280., window_height - 80. - height)
            .size(560., height)
            .radius(16.)
            .clip_rounded(16.)
            .shadow(10., 24., color(0).alpha(0.3))
            .fill(color(theme::panel()))
            .border(1., color(theme::border()))
            .py(8.)
            .hit()
            .on_press(|_: &mut Wasabi| {})
            .transition(Transition::opacity().combined(Transition::offset(0., 8.)))
            .child(
                row()
                    .px(12.)
                    .py(4.)
                    .gap(8.)
                    .center_y()
                    .child(
                        field_box(self.picker.filter.view(|s| Some(&mut s.picker.filter)))
                            .grow(1.)
                            .min_w(0.),
                    )
                    .child(
                        round_button("close-emoji", "Close", Icon::X)
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_picker(tx)),
                    ),
            )
            .child(if self.showing_stickers() {
                self.sticker_grid()
            } else {
                self.emoji_grid()
            })
            .when(self.emoji_tabs.composer, |d| d.child(self.emoji_tab_bar()));
        el().key("emoji-overlay")
            .size(width, window_height)
            .child(
                el().key("emoji-backdrop")
                    .absolute(0., 0.)
                    .size(width, window_height)
                    .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_picker(tx)),
            )
            .child(panel)
    }

    /// Emoji | Stickers, along the bottom as in WhatsApp.
    fn emoji_tab_bar(&self) -> El {
        let stickers = self.showing_stickers();
        let tab = |id: &'static str, name: Icon, label: &'static str, active: bool| {
            let tint = color(if active {
                theme::accent()
            } else {
                theme::muted()
            });
            row()
                .key(id)
                .role("tab")
                .label(label)
                .focusable(true)
                .cursor(Cursor::Pointer)
                .h(32.)
                .px(12.)
                .radius(999.)
                .center_y()
                .gap(4.)
                .press_scale(0.96)
                .when(active, |d| d.fill(color(theme::raised())))
                .when(!active, |d| d.hover_fill(color(theme::raised())))
                .child(icon(name, 18.).color(tint))
                .child(text(label).font(BODY).color(tint))
        };
        row()
            .justify_center()
            .gap(8.)
            .pt(8.)
            .border_sides([1., 0., 0., 0.], color(theme::border()))
            .child(
                tab("emoji-tab", Icon::FaceSlightlySmiling, "Emoji", !stickers)
                    .on_press(|s: &mut Wasabi, tx: &mut Tx| s.show_stickers(false, tx)),
            )
            .child(
                tab("sticker-tab", Icon::Sticker, "Stickers", stickers).on_press(
                    |s: &mut Wasabi, tx: &mut Tx| {
                        // A search shows emoji; picking Stickers clears it.
                        if !s.picker.query.is_empty() {
                            s.picker.filter.set("");
                            s.picker.query.clear();
                        }
                        s.show_stickers(true, tx)
                    },
                ),
            )
    }

    fn sticker_grid(&self) -> El {
        let empty = |label: &'static str| {
            col()
                .grow(1.)
                .min_h(0.)
                .px(16.)
                .py(24.)
                .child(text(label).font(BODY).color(color(theme::muted())).wrap())
        };
        let Some(stickers) = self.emoji_tabs.stickers.clone() else {
            return super::rt::loading();
        };
        if stickers.is_empty() {
            return empty("Stickers you send or receive show up here.");
        }
        let rows = stickers.len().div_ceil(STICKERS_PER_ROW);
        let keys = stickers.clone();
        col()
            .key("sticker-grid")
            .scroll(ScrollSpec::default())
            .grow(1.)
            .min_h(0.)
            .child(
                col()
                    .key("sticker-rows")
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        rows,
                        STICKER_CELL,
                        move |_: &Wasabi, ix| {
                            format!("stickers-{}", keys[ix * STICKERS_PER_ROW].row).into()
                        },
                        move |s: &Wasabi, ix| {
                            let start = ix * STICKERS_PER_ROW;
                            let end = (start + STICKERS_PER_ROW).min(stickers.len());
                            row()
                                .h(STICKER_CELL)
                                .px(16.)
                                .children(stickers[start..end].iter().map(|m| s.sticker_cell(m)))
                        },
                    ),
            )
    }

    /// One sticker in the grid; pressing it sends it.
    fn sticker_cell(&self, m: &Message) -> El {
        let row = m.row;
        let side = STICKER_CELL - 12.;
        let picture = self.picture(&m.media_key(), side);
        let key = m.media_key();
        el().key(format!("send-sticker-{row}"))
            .role("button")
            .label("Send sticker")
            .focusable(true)
            .size(STICKER_CELL, STICKER_CELL)
            .center()
            .radius(6.)
            .cursor(Cursor::Pointer)
            .hover_fill(color(theme::raised()))
            .press_scale(0.96)
            .on_press(move |s: &mut Wasabi, tx: &mut Tx| s.send_sticker(row, tx))
            .on_hover_change(move |s: &mut Wasabi, over, _| s.hover_picture(&key, side, over))
            .when_some(picture, |d, pixels| {
                d.child(el().size(side, side).pixels_fit(&pixels, SurfaceFit::Fit))
            })
    }

    fn emoji_grid(&self) -> El {
        let lines = self.emoji_tabs.rows(&self.picker.query);
        if lines.is_empty() {
            return col().grow(1.).min_h(0.).px(16.).py(24.).child(
                text("No emoji found")
                    .font(BODY)
                    .color(color(theme::muted())),
            );
        }
        let count = lines.len();
        let keys = lines.clone();
        col()
            .key("emoji-grid")
            .scroll(ScrollSpec::default())
            .grow(1.)
            .min_h(0.)
            .child(
                col()
                    .key("emoji-rows")
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        count,
                        ROW_HEIGHT,
                        move |_: &Wasabi, ix| match &keys[ix] {
                            Line::Heading(name) => (*name).into(),
                            Line::Emojis(row) => row[0].into(),
                        },
                        move |_: &Wasabi, ix| match &lines[ix] {
                            Line::Heading(name) => {
                                col().h(ROW_HEIGHT).px(16.).pb(4.).justify_end().child(
                                    text(*name)
                                        .font(style(12., 600.))
                                        .color(color(theme::accent())),
                                )
                            }
                            Line::Emojis(emojis) => {
                                row()
                                    .h(ROW_HEIGHT)
                                    .px(16.)
                                    .children(emojis.iter().map(|emoji| {
                                        let emoji: &'static str = emoji;
                                        el().key(format!("emoji-{emoji}"))
                                            .role("button")
                                            .label(emoji)
                                            .focusable(true)
                                            .size(ROW_HEIGHT, ROW_HEIGHT)
                                            .center()
                                            .radius(6.)
                                            .cursor(Cursor::Pointer)
                                            .hover_fill(color(theme::raised()))
                                            .child(
                                                text(emoji)
                                                    .font(style(23., 400.))
                                                    .color(color(theme::text())),
                                            )
                                            .on_press(move |s: &mut Wasabi, tx: &mut Tx| {
                                                s.choose_emoji(emoji, tx)
                                            })
                                    }))
                            }
                        },
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emoji_rows_are_reused_only_for_the_current_query() {
        let tabs = EmojiTabs::default();
        let all = tabs.rows("");
        assert!(Rc::ptr_eq(&all, &tabs.rows("")));
        let filtered = tabs.rows("heart");
        assert_eq!(*filtered, lines("heart"));
        assert!(Rc::ptr_eq(&filtered, &tabs.rows("heart")));
        assert_eq!(*tabs.rows(""), *all);
    }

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
