//! Present the four ordinary WhatsApp marker pairs without changing the
//! message. Keep malformed, unsupported, and oversized markup literal.
use std::ops::Range;

use eframe::egui::{self, Color32, FontId, Stroke, TextFormat, Ui};

const MAX_DISPLAY_BYTES: usize = 16_384;
const MAX_PAIRS: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Mark {
    Bold = 0,
    Italic = 1,
    Strike = 2,
    Mono = 3,
}

impl Mark {
    fn marker(self) -> &'static str {
        match self {
            Self::Bold => "*",
            Self::Italic => "_",
            Self::Strike => "~",
            Self::Mono => "\x60\x60\x60",
        }
    }
}

#[derive(Clone, Copy)]
struct Pair {
    start: usize,
    end: usize,
    kind: Mark,
}

impl Pair {
    fn inner(self) -> Range<usize> {
        let width = self.kind.marker().len();
        (self.start + width)..(self.end - width)
    }
}

fn left_boundary(ch: Option<char>) -> bool {
    ch.is_none_or(|ch| {
        ch.is_whitespace()
            || matches!(
                ch,
                '(' | '['
                    | '{'
                    | '"'
                    | '\''
                    | '“'
                    | '‘'
                    | '«'
                    | '「'
                    | '『'
                    | '—'
                    | '*'
                    | '_'
                    | '~'
            )
    })
}

fn right_boundary(ch: Option<char>) -> bool {
    ch.is_none_or(|ch| {
        ch.is_whitespace()
            || matches!(
                ch,
                ')' | ']'
                    | '}'
                    | '"'
                    | '\''
                    | '”'
                    | '’'
                    | '»'
                    | '」'
                    | '』'
                    | ','
                    | '.'
                    | '!'
                    | '?'
                    | ':'
                    | ';'
                    | '…'
                    | '—'
                    | '。'
                    | '।'
                    | '*'
                    | '_'
                    | '~'
            )
    })
}

fn push(pairs: &mut Vec<Pair>, pair: Pair) -> Option<()> {
    if pairs.len() == MAX_PAIRS {
        return None;
    }
    pairs.push(pair);
    Some(())
}

fn monospace(text: &str) -> Option<Vec<Pair>> {
    let mut markers = text.match_indices(char::from(96_u8)).peekable();
    let mut open = None;
    let mut code = Vec::new();
    while let Some((start, _)) = markers.next() {
        let mut end = start + 1;
        while markers.peek().is_some_and(|(next, _)| *next == end) {
            markers.next();
            end += 1;
        }
        if end - start != 3 || text[..start].ends_with('\\') {
            continue;
        }
        if let Some(begin) = open
            && right_boundary(text[end..].chars().next())
            && !text[(begin + 3)..start].trim().is_empty()
        {
            push(
                &mut code,
                Pair {
                    start: begin,
                    end,
                    kind: Mark::Mono,
                },
            )?;
            open = None;
        } else if left_boundary(text[..start].chars().next_back()) {
            open = Some(start);
        }
    }
    Some(code)
}

fn emphasis(text: &str, segment: Range<usize>, pairs: &mut Vec<Pair>) -> Option<()> {
    let mut opened = [None; 3];
    for (position, ch) in text[segment.clone()].char_indices() {
        let start = segment.start + position;
        let kind = match ch {
            '*' => Mark::Bold,
            '_' => Mark::Italic,
            '~' => Mark::Strike,
            '\r' | '\n' => {
                opened.fill(None);
                continue;
            }
            _ => continue,
        };
        let before = text[..start].chars().next_back();
        let after = text[(start + 1)..].chars().next();
        // A word-internal underscore, bound to a slash, or doubled Markdown
        // delimiter is not a canonical WhatsApp emphasis pair.
        if before == Some(ch) || after == Some(ch) || before == Some('\\') {
            continue;
        }
        let slot = &mut opened[kind as usize];
        if let Some(open) = *slot
            && open + 1 < start
            && before.is_some_and(|prev| !prev.is_whitespace())
            && right_boundary(after)
        {
            push(
                pairs,
                Pair {
                    start: open,
                    end: start + 1,
                    kind,
                },
            )?;
            *slot = None;
        } else if left_boundary(before) && after.is_some_and(|next| !next.is_whitespace()) {
            *slot = Some(start);
        }
    }
    Some(())
}

fn pairs(text: &str) -> Option<Vec<Pair>> {
    if text.len() > MAX_DISPLAY_BYTES || !text.bytes().any(|b| matches!(b, b'*' | b'_' | b'~' | 96))
    {
        return None;
    }
    let mut result = Vec::new();
    let mut start = 0;
    for code in monospace(text)? {
        emphasis(text, start..code.start, &mut result)?;
        push(&mut result, code)?;
        start = code.end;
    }
    emphasis(text, start..text.len(), &mut result)?;
    result.sort_unstable_by_key(|pair| pair.start);
    // Overlapping but non-nested pairs are ambiguous. Display both literally
    // rather than dropping delimiters or styling the wrong range.
    let mut crossed = [false; MAX_PAIRS];
    for (i, left) in result.iter().enumerate() {
        for (j, right) in result.iter().enumerate().skip(i + 1) {
            if right.start >= left.end {
                break;
            }
            if left.end < right.end {
                crossed[i] = true;
                crossed[j] = true;
            }
        }
    }
    let mut index = 0;
    result.retain(|_| {
        let keep = !crossed[index];
        index += 1;
        keep
    });
    (!result.is_empty()).then_some(result)
}

pub(crate) fn layout(
    ui: &Ui,
    text: &str,
    max_width: f32,
    ink: Color32,
) -> Option<egui::text::LayoutJob> {
    let pairs = pairs(text)?;
    let mut edges = Vec::with_capacity(pairs.len() * 2);
    for pair in pairs {
        let inner = pair.inner();
        edges.push((pair.start, inner.start, pair.kind, true));
        edges.push((inner.end, pair.end, pair.kind, false));
    }
    edges.sort_unstable_by_key(|edge| edge.0);

    let normal = FontId::proportional(15.);
    let strong = edges
        .iter()
        .any(|edge| edge.2 == Mark::Bold)
        .then(|| crate::shell::semibold_font(ui, 15.));
    let mut styles = [false; 4];
    let mut cursor = 0;
    let mut job = egui::text::LayoutJob::default();
    job.wrap.max_width = max_width;
    let append = |job: &mut egui::text::LayoutJob, text: &str, styles: [bool; 4]| {
        if text.is_empty() {
            return;
        }
        let font = if styles[Mark::Mono as usize] {
            FontId::monospace(15.)
        } else if styles[Mark::Bold as usize] {
            strong.as_ref().unwrap_or(&normal).clone()
        } else {
            normal.clone()
        };
        job.append(
            text,
            0.,
            TextFormat {
                font_id: font,
                color: ink,
                italics: styles[Mark::Italic as usize],
                strikethrough: if styles[Mark::Strike as usize] {
                    Stroke::new(1.0, ink)
                } else {
                    Stroke::NONE
                },
                ..Default::default()
            },
        );
    };
    for (from, to, kind, on) in edges {
        append(&mut job, text.get(cursor..from)?, styles);
        cursor = to;
        styles[kind as usize] = on;
    }
    append(&mut job, text.get(cursor..)?, styles);
    Some(job)
}

#[cfg(target_os = "linux")]
fn byte_at(text: &str, character: usize) -> Option<usize> {
    text.char_indices()
        .map(|(byte, _)| byte)
        .chain(std::iter::once(text.len()))
        .nth(character)
}

// Apply only a form the display path actually recognizes. If the selection
// already is the exact body or the whole pair, toggle it back to plain text.
#[cfg(target_os = "linux")]
fn reformat(
    text: &str,
    selected: Range<usize>,
    kind: Mark,
    limit: usize,
) -> Option<(String, Range<usize>)> {
    let selected_text = text.get(selected.clone())?;
    let core = selected_text.trim();
    if core.is_empty() {
        return None;
    }
    let start = selected.start + selected_text.len() - selected_text.trim_start().len();
    let end = start + core.len();
    let selected = start..end;
    if let Some(pair) = pairs(text).into_iter().flatten().find(|pair| {
        pair.kind == kind && (pair.inner() == selected || (pair.start..pair.end) == selected)
    }) {
        let mut result = String::with_capacity(text.len());
        let content = &text[pair.inner()];
        result.push_str(&text[..pair.start]);
        result.push_str(content);
        result.push_str(&text[pair.end..]);
        return Some((result, pair.start..pair.start + content.len()));
    }

    let marker = kind.marker();
    let expected = text.len().checked_add(2 * marker.len())?;
    if expected > limit {
        return None;
    }
    let mut result = String::with_capacity(expected);
    result.push_str(&text[..start]);
    result.push_str(marker);
    result.push_str(core);
    result.push_str(marker);
    result.push_str(&text[end..]);
    let content = (start + marker.len())..(end + marker.len());
    pairs(&result)?
        .into_iter()
        .any(|pair| pair.kind == kind && pair.inner() == content)
        .then_some((result, content))
}

#[cfg(target_os = "linux")]
struct ComposerSelection {
    state: egui::text_edit::TextEditState,
    cursors: egui::text::CCursorRange,
    bytes: Range<usize>,
}

#[cfg(target_os = "linux")]
impl ComposerSelection {
    fn load(ctx: &egui::Context, id: egui::Id, body: &str) -> Option<Self> {
        let state = egui::text_edit::TextEditState::load(ctx, id)?;
        let cursors = state.cursor.char_range()?;
        let [start, end] = cursors.sorted();
        if start.index == end.index {
            return None;
        }
        let bytes = byte_at(body, start.index)?..byte_at(body, end.index)?;
        (!body.get(bytes.clone())?.trim().is_empty()).then_some(Self {
            state,
            cursors,
            bytes,
        })
    }

    fn change(&self, body: &str, kind: Mark, limit: usize) -> Option<(String, Range<usize>)> {
        reformat(body, self.bytes.clone(), kind, limit)
    }

    fn apply(
        mut self,
        ctx: &egui::Context,
        id: egui::Id,
        body: &mut String,
        (next, span): (String, Range<usize>),
    ) {
        let first = next[..span.start].chars().count();
        let last = first + next[span].chars().count();
        let before = self.cursors;
        let mut after = before;
        if before.primary.index < before.secondary.index {
            after.primary.index = first;
            after.secondary.index = last;
        } else {
            after.primary.index = last;
            after.secondary.index = first;
        }
        // Both input paths are one native edit: keep selection direction and
        // an undo boundary for this editor, without saving the draft.
        let mut undo = self.state.undoer();
        undo.add_undo(&(before, body.clone()));
        let new_state = (after, next);
        undo.feed_state(ctx.input(|input| input.time), &new_state);
        undo.add_undo(&new_state);
        *body = new_state.1;
        self.state.set_undoer(undo);
        self.state.cursor.set_char_range(Some(after));
        self.state.store(ctx, id);
        ctx.request_repaint();
    }
}

#[cfg(target_os = "linux")]
pub(crate) fn composer_has_selection(ctx: &egui::Context, id: egui::Id, body: &str) -> bool {
    ComposerSelection::load(ctx, id, body).is_some()
}

#[cfg(target_os = "linux")]
pub(crate) fn format_composer_selection(
    ctx: &egui::Context,
    id: egui::Id,
    body: &mut String,
    kind: Mark,
    limit: usize,
) -> bool {
    let Some(selection) = ComposerSelection::load(ctx, id, body) else {
        return false;
    };
    let Some(change) = selection.change(body, kind, limit) else {
        return false;
    };
    selection.apply(ctx, id, body, change);
    true
}

#[cfg(target_os = "linux")]
pub(crate) fn composer_shortcut(
    ui: &Ui,
    id: egui::Id,
    body: &mut String,
    enabled: bool,
    ime: &mut bool,
    limit: usize,
) {
    use egui::{Event, ImeEvent, Key, Modifiers};

    let focused = ui.memory(|memory| memory.has_focus(id));
    if !focused {
        *ime = false;
        return;
    }
    let event = ui.input(|input| {
        for event in &input.raw.events {
            match event {
                Event::Ime(ImeEvent::Enabled) => *ime = true,
                Event::Ime(ImeEvent::Preedit(value)) => *ime = !value.is_empty(),
                Event::Ime(ImeEvent::Commit(_) | ImeEvent::Disabled) => *ime = false,
                _ => {}
            }
        }
        if !input.focused || input.pointer.any_down() || *ime {
            return None;
        }
        match input.raw.events.as_slice() {
            [
                Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    modifiers,
                    ..
                },
            ] => Some((*key, *modifiers)),
            _ => None,
        }
    });
    if !enabled || !ui.memory(|memory| memory.had_focus_last_frame(id)) {
        return;
    }
    let Some((key, modifiers)) = event else {
        return;
    };
    let command = Modifiers::COMMAND;
    let shifted = command.plus(Modifiers::SHIFT);
    let (kind, exact) = match key {
        Key::B if modifiers.matches_exact(command) => (Mark::Bold, command),
        Key::I if modifiers.matches_exact(command) => (Mark::Italic, command),
        Key::X if modifiers.matches_exact(shifted) => (Mark::Strike, shifted),
        Key::M if modifiers.matches_exact(shifted) => (Mark::Mono, shifted),
        _ => return,
    };
    let Some(selection) = ComposerSelection::load(ui.ctx(), id, body) else {
        return;
    };
    let Some(change) = selection.change(body, kind, limit) else {
        return;
    };
    if ui.input_mut(|input| input.consume_key(exact, key)) {
        selection.apply(ui.ctx(), id, body, change);
    }
}
