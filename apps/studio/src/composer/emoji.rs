//! A small searchable palette of single-codepoint glyphs supported by the
//! bundled fonts. This is not a system keyboard or an external data service.
use super::{editor_id, focus, plain_enter};
use crate::{model::Model, shell::palette};
use eframe::egui::{
    self, Align2, FontId, Id, Key, Modifiers, Rect, Response, Sense, TextBuffer, TextEdit, Ui,
    text::{CCursor, CCursorRange},
    text_edit::TextEditState,
    vec2,
};

const COLUMNS: usize = 8;
const CELL: f32 = 34.0;
type Glyph = (char, &'static str);

const FACES: &[Glyph] = &[
    ('😊', "smile blush happy"),
    ('😂', "joy laugh tears lol"),
    ('😍', "love heart eyes"),
    ('😎', "cool sunglasses"),
    ('😉', "wink"),
    ('😅', "sweat smile"),
    ('😁', "grin happy"),
    ('😘', "kiss love"),
    ('😇', "angel halo"),
    ('😋', "yum delicious"),
    ('😜', "tongue wink"),
    ('😱', "scream scared"),
    ('😢', "cry sad"),
    ('😭', "cry sob"),
    ('😴', "sleep tired"),
    ('😡', "angry mad"),
    ('😮', "wow surprised"),
    ('😐', "neutral meh"),
    ('😷', "mask sick"),
    ('😳', "blush shy"),
    ('😏', "smirk"),
    ('😆', "laugh haha"),
    ('😈', "devil"),
    ('😻', "cat heart eyes"),
];
const GESTURES: &[Glyph] = &[
    ('👍', "thumbs up like +1 thumbsup"),
    ('👎', "thumbs down dislike -1 thumbsdown"),
    ('👋', "wave hello hi bye"),
    ('🙏', "thanks pray namaste please"),
    ('👌', "ok perfect"),
    ('👏', "clap applause"),
    ('🙌', "hooray celebrate"),
    ('💪', "muscle flex strong"),
    ('👊', "fist bump"),
    ('👉', "point right"),
    ('👈', "point left"),
    ('👆', "point up"),
    ('👇', "point down"),
    ('👀', "eyes look"),
    ('🙈', "monkey shy"),
    ('🙋', "hand raised"),
];
const LOVE: &[Glyph] = &[
    ('❤', "heart love red"),
    ('💕', "two hearts"),
    ('💞', "revolving hearts"),
    ('💔', "broken heart"),
    ('💖', "sparkling heart"),
    ('💘', "cupid heart"),
    ('💋', "kiss lips"),
    ('💌', "love letter"),
    ('🌹', "rose flower"),
    ('💐', "bouquet flowers"),
    ('🎁', "gift present"),
    ('🎈', "balloon"),
    ('🎉', "party celebrate tada"),
    ('🎂', "birthday cake"),
    ('⭐', "star"),
    ('✨', "sparkles magic"),
];
const LIFE: &[Glyph] = &[
    ('🔥', "fire hot lit"),
    ('🚀', "rocket space"),
    ('💡', "idea bulb"),
    ('💯', "hundred 100"),
    ('🎯', "target goal"),
    ('🏆', "trophy winner"),
    ('🎵', "music note"),
    ('🎧', "headphones"),
    ('📷', "camera photo"),
    ('📍', "pin location"),
    ('🌍', "earth world"),
    ('🌙', "moon night"),
    ('🌈', "rainbow"),
    ('🌻', "sunflower"),
    ('🌱', "plant sprout"),
    ('🍀', "luck clover"),
    ('🐱', "cat kitten"),
    ('🐶', "dog puppy"),
    ('🐼', "panda"),
    ('👻', "ghost"),
    ('🍕', "pizza"),
    ('🍔', "burger"),
    ('🍵', "tea chai"),
    ('🍫', "chocolate"),
];
const GROUPS: [(&str, &[Glyph]); 4] = [
    ("Faces", FACES),
    ("Hands", GESTURES),
    ("Love", LOVE),
    ("Life", LIFE),
];

#[derive(Clone, Default)]
struct Picker {
    chat: u64,
    group: usize,
    query: String,
    selected: usize,
}

impl Picker {
    fn results(&self) -> Vec<Glyph> {
        if self.query.trim().is_empty() {
            return GROUPS[self.group].1.to_vec();
        }
        let normalized = self
            .query
            .trim()
            .trim_matches(':')
            .replace('_', " ")
            .to_ascii_lowercase();
        let words: Vec<_> = normalized.split_whitespace().collect();
        let mut items: Vec<Glyph> = GROUPS
            .iter()
            .flat_map(|(_, list)| list.iter().copied())
            .filter(|&(glyph, tags)| {
                !words.is_empty()
                    && words.iter().all(|word| {
                        word.trim_end_matches('\u{fe0f}').chars().eq([glyph])
                            || tags
                                .split_ascii_whitespace()
                                .any(|tag| tag.starts_with(word))
                    })
            })
            .collect();
        items.sort_by_key(|(_, tags)| !tags.starts_with(&normalized));
        items
    }
}

fn popup_id() -> Id {
    Id::new("draft-emoji")
}

pub(super) fn is_open(ui: &Ui) -> bool {
    ui.memory(|mem| mem.is_popup_open(popup_id()))
}

pub(super) fn show(ui: &mut Ui, model: &mut Model, button: &Response) {
    let id = popup_id();
    let mut picker = ui
        .data_mut(|data| data.remove_temp::<Picker>(id))
        .unwrap_or_default();
    // Search fields run earlier and may have consumed Cmd/Ctrl+K or F.
    // Observe that transition without stealing focus back from them.
    let switching = is_open(ui)
        && ui.input(|i| {
            i.raw.events.iter().any(|event| {
                matches!(event,
            egui::Event::Key { key: Key::K | Key::F, pressed: true, modifiers, .. }
            if modifiers.command || modifiers.ctrl)
            })
        });
    if (picker.chat != model.active || switching) && is_open(ui) {
        ui.memory_mut(|mem| mem.close_popup());
    }

    let search = id.with("query");
    let shortcut = ui.memory(|mem| mem.has_focus(editor_id(model.active)) || mem.has_focus(search))
        && ui.input_mut(|i| i.consume_key(Modifiers::CTRL, Key::Period));
    let opened = button.clicked() || shortcut;
    if opened {
        if is_open(ui) {
            ui.memory_mut(|mem| mem.close_popup());
            focus(ui, model.active);
            return;
        }
        picker = Picker {
            chat: model.active,
            ..Picker::default()
        };
        TextEditState::default().store(ui.ctx(), search);
        ui.memory_mut(|mem| mem.open_popup(id));
    }
    if !is_open(ui) {
        return;
    }
    let escaped = ui.input(|i| i.key_pressed(Key::Escape));
    let choice = egui::popup_above_or_below_widget(
        ui,
        id,
        button,
        egui::AboveOrBelow::Above,
        egui::PopupCloseBehavior::CloseOnClickOutside,
        |ui| contents(ui, &mut picker, search, model.dark),
    )
    .flatten();

    if escaped || choice.is_some() {
        ui.memory_mut(|mem| mem.close_popup());
        if let Some(glyph) = choice.filter(|_| !escaped) {
            insert(ui, model, glyph);
        }
        focus(ui, model.active);
    } else if is_open(ui) {
        // Area's first layout pass is invisible. Requesting focus before
        // that pass lets the disabled sizing widget immediately clear it.
        if opened {
            ui.memory_mut(|mem| mem.request_focus(search));
        }
        ui.data_mut(|data| data.insert_temp(id, picker));
    }
}

fn contents(ui: &mut Ui, picker: &mut Picker, search: Id, dark: bool) -> Option<char> {
    let p = palette(dark);
    let width = COLUMNS as f32 * CELL;
    ui.set_width(width);
    ui.spacing_mut().item_spacing.y = 6.0;
    let edit = ui.add(
        TextEdit::singleline(&mut picker.query)
            .id(search)
            .hint_text("Search emoji")
            .desired_width(width)
            .char_limit(48)
            .return_key(None),
    );
    if edit.changed() {
        picker.selected = 0;
    }
    ui.horizontal(|ui| {
        for (i, (label, _)) in GROUPS.iter().enumerate() {
            let active = picker.query.trim().is_empty() && picker.group == i;
            if ui.selectable_label(active, *label).clicked() {
                picker.group = i;
                picker.selected = 0;
                picker.query.clear();
                edit.request_focus();
            }
        }
    });
    let items = picker.results();
    let mut changed = edit.changed();
    if edit.has_focus() && !items.is_empty() {
        for (key, step) in [(Key::ArrowUp, items.len() - 1), (Key::ArrowDown, 1)] {
            if ui.input_mut(|i| i.consume_key(Modifiers::NONE, key)) {
                picker.selected = (picker.selected + step) % items.len();
                changed = true;
            }
        }
        if plain_enter(ui) {
            return Some(items[picker.selected].0);
        }
    }
    let mut choice = None;
    egui::ScrollArea::vertical()
        .max_height(3.0 * CELL)
        .auto_shrink([false; 2])
        .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysHidden)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            if items.is_empty() {
                ui.centered_and_justified(|ui| ui.label("No emoji found"));
            }
            for (row, chunk) in items.chunks(COLUMNS).enumerate() {
                let (rect, _) = ui.allocate_exact_size(vec2(width, CELL), Sense::hover());
                for (col, &(glyph, tags)) in chunk.iter().enumerate() {
                    let cell = Rect::from_min_size(
                        rect.min + vec2(col as f32 * CELL, 0.0),
                        vec2(CELL, CELL),
                    );
                    let hit = ui
                        .interact(cell, search.with(glyph), Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand)
                        .on_hover_text(tags);
                    hit.widget_info(|| {
                        egui::WidgetInfo::labeled(egui::WidgetType::Button, true, tags)
                    });
                    if hit.clicked() {
                        choice = Some(glyph);
                    }
                    if row * COLUMNS + col == picker.selected {
                        ui.painter().rect_filled(cell.shrink(1.0), 8, p.tint);
                        if changed {
                            hit.scroll_to_me(None);
                        }
                    } else if hit.hovered() || hit.has_focus() {
                        ui.painter().rect_filled(cell.shrink(1.0), 8, p.hover);
                    }
                    ui.painter().text(
                        cell.center(),
                        Align2::CENTER_CENTER,
                        glyph,
                        FontId::proportional(20.0),
                        p.ink,
                    );
                }
            }
        });
    ui.label(
        egui::RichText::new("Up/Down: choose     Enter: insert     Esc: close")
            .size(12.0)
            .color(p.muted),
    );
    choice
}

fn insert(ui: &Ui, model: &mut Model, glyph: char) {
    let id = editor_id(model.active);
    let mut state = TextEditState::load(ui.ctx(), id).unwrap_or_default();
    let draft = &mut model.selected_mut().draft;
    let len = draft.chars().count();
    let [start, end] = state
        .cursor
        .char_range()
        .map(|range| range.sorted())
        .unwrap_or([CCursor::new(len); 2]);
    let at = start.index.min(len);
    draft.delete_char_range(at..end.index.min(len));
    draft.insert_text(&glyph.to_string(), at);
    state
        .cursor
        .set_char_range(Some(CCursorRange::one(CCursor::new(at + 1))));
    state.store(ui.ctx(), id);
}

// The linked editor never borrows the local-outbox Model or its popup.
// Its owning form retains the query and the original selection only while
// the exact conversation is still active and the editor is covered.
#[cfg(target_os = "linux")]
pub(crate) struct LinkedEmoji {
    picker: Picker,
    selection: CCursorRange,
}

#[cfg(target_os = "linux")]
impl LinkedEmoji {
    pub(crate) fn open(ctx: &egui::Context, field: Id, body: &str) -> Self {
        let selection = TextEditState::load(ctx, field)
            .and_then(|state| state.cursor.char_range())
            .unwrap_or_else(|| CCursorRange::one(CCursor::new(body.chars().count())));
        Self {
            picker: Picker::default(),
            selection,
        }
    }

    pub(crate) fn choose(&mut self, ui: &mut Ui, search: Id, dark: bool) -> Option<char> {
        contents(ui, &mut self.picker, search, dark)
    }

    // egui stores character positions, but the linked protocol limits UTF-8
    // bytes. Reject an over-limit replacement before touching body or undo.
    pub(crate) fn insert(
        &self,
        ctx: &egui::Context,
        field: Id,
        body: &mut String,
        glyph: char,
        limit: usize,
    ) -> bool {
        let [start, end] = self.selection.sorted();
        let byte_at = |index| {
            body.char_indices()
                .map(|(byte, _)| byte)
                .chain(std::iter::once(body.len()))
                .nth(index)
        };
        let (Some(from), Some(to)) = (byte_at(start.index), byte_at(end.index)) else {
            return false;
        };
        if body.len() - (to - from) + glyph.len_utf8() > limit {
            return false;
        }
        let mut state = TextEditState::load(ctx, field).unwrap_or_default();
        let mut undo = state.undoer();
        undo.add_undo(&(self.selection, body.clone()));
        body.replace_range(from..to, &glyph.to_string());
        let after = CCursorRange::one(CCursor::new(start.index + 1));
        let edited = (after, body.clone());
        undo.feed_state(ctx.input(|input| input.time), &edited);
        undo.add_undo(&edited);
        state.set_undoer(undo);
        state.cursor.set_char_range(Some(after));
        state.store(ctx, field);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_picker_entries_are_unique_and_render_with_default_fonts() {
        let ctx = egui::Context::default();
        let _ = ctx.run(Default::default(), |ctx| {
            let mut seen = std::collections::HashSet::new();
            let font = FontId::proportional(20.0);
            for (_, list) in GROUPS {
                for &(glyph, tags) in list {
                    assert!(!tags.trim().is_empty());
                    assert!(seen.insert(glyph), "{glyph}");
                    assert!(ctx.fonts(|fonts| fonts.has_glyph(&font, glyph)), "{glyph}");
                }
            }
        });
    }

    #[test]
    fn lookup_uses_cross_group_names_and_shortcodes() {
        for (query, expected) in [
            ("thumb up", '👍'),
            (":+1:", '👍'),
            ("red HEART", '❤'),
            ("heart", '❤'),
            ("tada", '🎉'),
            ("🌱", '🌱'),
        ] {
            let picker = Picker {
                query: query.to_string(),
                ..Default::default()
            };
            assert_eq!(picker.results()[0].0, expected);
        }
    }
}
