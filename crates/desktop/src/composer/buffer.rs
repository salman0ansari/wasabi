use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;
use wasabi_domain::outbox::DirectText;

// Keep preedit, line layout and allocations bounded independently of link state.
pub(super) const MAX_BREAKS: usize = 511;

#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub(super) struct Selection {
    pub anchor: usize,
    pub head: usize,
}

impl Selection {
    pub fn at(byte: usize) -> Self {
        Self {
            anchor: byte,
            head: byte,
        }
    }

    pub fn range(self) -> Range<usize> {
        self.anchor.min(self.head)..self.anchor.max(self.head)
    }
}

struct Mark {
    original: Range<usize>,
    candidate: String,
    selection: Selection, // relative UTF-8 offsets, as supplied by the IME
}

#[derive(Default)]
pub(super) struct Buffer {
    committed: String,
    selection: Selection,
    mark: Option<Mark>,
}

impl Buffer {
    pub fn new(text: String) -> Option<Self> {
        let selection = Selection::at(text.len());
        within_bounds(&text, 0..text.len(), &text).then_some(Self {
            committed: text,
            selection,
            mark: None,
        })
    }

    pub fn committed_text(&self) -> &str {
        &self.committed
    }

    pub fn draft(&self) -> Option<DirectText> {
        DirectText::new(self.committed.clone())
    }

    pub fn visible(&self) -> String {
        let mut text = self.committed.clone();
        if let Some(mark) = &self.mark {
            text.replace_range(mark.original.clone(), &mark.candidate);
        }
        text
    }

    pub fn marked_range(&self) -> Option<Range<usize>> {
        let mark = self.mark.as_ref()?;
        Some(mark.original.start..mark.original.start + mark.candidate.len())
    }

    pub fn selection(&self) -> Selection {
        match &self.mark {
            Some(mark) => Selection {
                anchor: mark.original.start + mark.selection.anchor,
                head: mark.original.start + mark.selection.head,
            },
            None => self.selection,
        }
    }

    pub fn cancel_mark(&mut self) -> bool {
        self.mark.take().is_some()
    }

    fn replacement(&self, requested: Option<Range<usize>>) -> Option<Range<usize>> {
        // A new preedit or commit can replace the current marked span, never a
        // different paragraph or an offset that belongs to the projected text's
        // other characters.
        if let Some(mark) = &self.mark {
            if let Some(requested) = requested
                && Some(requested)
                    != self
                        .marked_range()
                        .map(|r| range_to_utf16(&self.visible(), r))
            {
                return None;
            }
            return Some(mark.original.clone());
        }
        match requested {
            Some(range) => range_to_bytes(&self.committed, range),
            None => Some(self.selection.range()),
        }
    }

    pub fn edit(&mut self, range: Option<Range<usize>>, text: &str) -> bool {
        let Some(target) = self.replacement(range.clone()) else {
            return false;
        };
        // GPUI Wayland delivers a cleared preedit as deletion of the exact
        // marked range. This withdraws the overlay, not the covered draft text.
        if self.mark.is_some() && text.is_empty() {
            return self.cancel_mark();
        }
        self.apply(target, text)
    }

    fn apply(&mut self, target: Range<usize>, text: &str) -> bool {
        if !within_bounds(&self.committed, target.clone(), text) {
            return false;
        }
        let end = target.start + text.len();
        self.committed.replace_range(target, text);
        self.selection = Selection::at(grapheme_ceil(&self.committed, end));
        self.mark = None;
        true
    }

    pub fn preedit(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
    ) -> bool {
        let Some(original) = self.replacement(range) else {
            return false;
        };
        if text.is_empty() {
            return self.cancel_mark();
        }
        if !within_bounds(&self.committed, original.clone(), text) {
            return false;
        }
        let selection = match selected {
            None => Selection::at(text.len()),
            Some(range) => {
                let Some(range) = range_to_bytes(text, range) else {
                    return false;
                };
                Selection {
                    anchor: range.start,
                    head: range.end,
                }
            }
        };
        self.mark = Some(Mark {
            original,
            candidate: text.to_owned(),
            selection,
        });
        true
    }

    pub fn select_utf16(&mut self, range: Range<usize>) -> bool {
        if let Some(mark) = &mut self.mark {
            let start = to_utf16(&self.committed, mark.original.start);
            let Some(relative) = range
                .start
                .checked_sub(start)
                .zip(range.end.checked_sub(start))
                .and_then(|(start, end)| range_to_bytes(&mark.candidate, start..end))
            else {
                return false;
            };
            mark.selection = Selection {
                anchor: relative.start,
                head: relative.end,
            };
            return true;
        }
        let Some(range) = range_to_bytes(&self.committed, range) else {
            return false;
        };
        let start = grapheme_floor(&self.committed, range.start);
        let end = if range.is_empty() {
            start
        } else {
            grapheme_ceil(&self.committed, range.end)
        };
        self.selection = Selection {
            anchor: start,
            head: end,
        };
        true
    }

    pub fn select_all(&mut self) -> bool {
        if self.mark.is_some() {
            return false;
        }
        self.selection = Selection {
            anchor: 0,
            head: self.committed.len(),
        };
        true
    }

    pub fn move_to(&mut self, byte: usize, extend: bool) -> bool {
        if self.mark.is_some() {
            return false;
        }
        let head = grapheme_floor(&self.committed, byte.min(self.committed.len()));
        let anchor = if extend { self.selection.anchor } else { head };
        self.selection = Selection { anchor, head };
        true
    }

    pub fn horizontal(&mut self, right: bool, extend: bool) -> bool {
        let current = self.selection.range();
        let head = self.selection.head;
        let next = match (extend || current.is_empty(), right) {
            (false, false) => current.start,
            (false, true) => current.end,
            (true, false) => previous_grapheme(&self.committed, head),
            (true, true) => next_grapheme(&self.committed, head),
        };
        self.move_to(next, extend)
    }

    pub fn line_edge(&mut self, end: bool) -> bool {
        let head = self.selection.head;
        let edge = if end {
            self.committed[head..]
                .find('\n')
                .map_or(self.committed.len(), |i| head + i)
        } else {
            self.committed[..head].rfind('\n').map_or(0, |i| i + 1)
        };
        self.move_to(edge, false)
    }

    pub fn delete(&mut self, forward: bool) -> bool {
        if self.mark.is_some() {
            return false;
        }
        let mut range = self.selection.range();
        if range.is_empty() {
            if forward {
                range.end = next_grapheme(&self.committed, range.end);
            } else {
                range.start = previous_grapheme(&self.committed, range.start);
            }
        }
        !range.is_empty() && self.apply(range, "")
    }

    pub fn newline(&mut self) -> bool {
        self.mark.is_none() && self.apply(self.selection.range(), "\n")
    }
}

fn within_bounds(old: &str, replaced: Range<usize>, inserted: &str) -> bool {
    if inserted.len() > DirectText::MAX_BYTES
        || old.len() - replaced.len() + inserted.len() > DirectText::MAX_BYTES
        || inserted.contains('\0')
    {
        return false;
    }
    old[..replaced.start]
        .bytes()
        .chain(inserted.bytes())
        .chain(old[replaced.end..].bytes())
        .filter(|&b| b == b'\n')
        .take(MAX_BREAKS + 1)
        .count()
        <= MAX_BREAKS
}

pub(super) fn to_utf16(text: &str, byte: usize) -> usize {
    text[..byte].encode_utf16().count()
}

pub(super) fn range_to_utf16(text: &str, range: Range<usize>) -> Range<usize> {
    to_utf16(text, range.start)..to_utf16(text, range.end)
}

fn byte_at_utf16(text: &str, unit: usize, round_up: bool) -> Option<(usize, bool)> {
    if unit > text.len() {
        return None;
    }
    let mut units = 0;
    for (byte, scalar) in text.char_indices() {
        if units == unit {
            return Some((byte, true));
        }
        units += scalar.len_utf16();
        if units > unit {
            return Some((
                if round_up {
                    byte + scalar.len_utf8()
                } else {
                    byte
                },
                false,
            ));
        }
    }
    (units == unit).then_some((text.len(), true))
}

pub(super) fn range_to_bytes(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    if range.start > range.end {
        return None;
    }
    let (start, true) = byte_at_utf16(text, range.start, false)? else {
        return None;
    };
    let (end, true) = byte_at_utf16(text, range.end, false)? else {
        return None;
    };
    Some(start..end)
}

pub(super) fn query_range_to_bytes(text: &str, range: Range<usize>) -> Option<Range<usize>> {
    if range.start > range.end {
        return None;
    }
    let start = byte_at_utf16(text, range.start, false)?.0;
    let end = if range.is_empty() {
        start
    } else {
        byte_at_utf16(text, range.end, true)?.0
    };
    Some(start..end)
}

fn grapheme_floor(text: &str, byte: usize) -> usize {
    if byte == text.len() {
        return byte;
    }
    text.grapheme_indices(true)
        .map(|(i, _)| i)
        .take_while(|&i| i <= byte)
        .last()
        .unwrap_or(0)
}

fn grapheme_ceil(text: &str, byte: usize) -> usize {
    text.grapheme_indices(true)
        .map(|(i, _)| i)
        .find(|&i| i >= byte)
        .unwrap_or(text.len())
}

fn previous_grapheme(text: &str, byte: usize) -> usize {
    text.grapheme_indices(true)
        .map(|(i, _)| i)
        .take_while(|&i| i < byte)
        .last()
        .unwrap_or(0)
}

fn next_grapheme(text: &str, byte: usize) -> usize {
    text.grapheme_indices(true)
        .map(|(i, _)| i)
        .find(|&i| i > byte)
        .unwrap_or(text.len())
}
