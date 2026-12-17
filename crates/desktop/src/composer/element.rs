use std::ops::Range;

use gpui::{
    App, Bounds, ContentMask, Element, ElementId, ElementInputHandler, Entity, GlobalElementId,
    InspectorElementId, LayoutId, Pixels, Point, SharedString, Style, TextAlign, TextRun,
    UnderlineStyle, Window, WrappedLine, fill, point, px, relative, rgba, size,
};

use super::Composer;

pub(super) struct TextSurface {
    pub input: Entity<Composer>,
}

struct Paragraph {
    first: usize,
    last: usize,
    top: Pixels,
    height: Pixels,
    line: Option<WrappedLine>,
}

pub(super) struct Layout {
    bounds: Bounds<Pixels>,
    scroll: Pixels,
    line_height: Pixels,
    paragraphs: Vec<Paragraph>,
}

impl Layout {
    #[cfg(test)]
    pub fn element_bounds(&self) -> Bounds<Pixels> {
        self.bounds
    }

    fn position(&self, byte: usize) -> Option<Point<Pixels>> {
        let paragraph = self
            .paragraphs
            .iter()
            .find(|p| p.first <= byte && byte <= p.last)?;
        let local = match &paragraph.line {
            Some(line) => line.position_for_index(byte - paragraph.first, self.line_height)?,
            None => point(px(0.), px(0.)),
        };
        Some(point(local.x, paragraph.top + local.y))
    }

    fn index_at(&self, local: Point<Pixels>) -> Option<usize> {
        let paragraph = self
            .paragraphs
            .iter()
            .find(|p| p.top <= local.y && local.y < p.top + p.height)?;
        let offset = paragraph.line.as_ref().map_or(0, |line| {
            line.closest_index_for_position(
                point(local.x, local.y - paragraph.top),
                self.line_height,
            )
            .unwrap_or_else(|nearest| nearest)
        });
        (paragraph.first + offset <= paragraph.last).then_some(paragraph.first + offset)
    }

    pub fn hit(&self, position: Point<Pixels>) -> Option<usize> {
        if !self.bounds.contains(&position) {
            return None;
        }
        let local = position - self.bounds.origin;
        let hit = self.index_at(point(local.x, local.y + self.scroll));
        hit.or_else(|| self.paragraphs.last().map(|paragraph| paragraph.last))
    }

    pub fn vertical(&self, head: usize, down: bool) -> Option<usize> {
        let point_at = self.position(head)?;
        let y = point_at.y
            + if down {
                self.line_height
            } else {
                -self.line_height
            };
        self.index_at(point(point_at.x, y + self.line_height / 2.))
    }

    pub fn bounds_for_range(&self, range: Range<usize>) -> Option<Bounds<Pixels>> {
        let start = self.position(range.start)?;
        let end = self.position(range.end)?;
        if start.y != end.y {
            // Native IME requests one anchor. For a multiline range use the
            // first visual row; don't advertise a fabricated single selection.
            return self.caret(range.start);
        }
        let x = start
            .x
            .min(end.x)
            .clamp(px(0.), self.bounds.size.width - px(1.));
        let w = ((end.x - start.x).abs())
            .max(px(1.))
            .min(self.bounds.size.width - x);
        self.visible_rect(x, start.y, w)
    }

    fn caret(&self, byte: usize) -> Option<Bounds<Pixels>> {
        let p = self.position(byte)?;
        let x = p.x.clamp(px(0.), self.bounds.size.width - px(1.));
        self.visible_rect(x, p.y, px(1.))
    }

    fn visible_rect(&self, x: Pixels, y: Pixels, width: Pixels) -> Option<Bounds<Pixels>> {
        let y = y - self.scroll;
        if y + self.line_height <= px(0.) || y >= self.bounds.size.height {
            return None;
        }
        let top = y.max(px(0.));
        let bottom = (y + self.line_height).min(self.bounds.size.height);
        Some(Bounds::new(
            self.bounds.origin + point(x, top),
            size(width, bottom - top),
        ))
    }
}

impl Element for TextSurface {
    type RequestLayoutState = ();
    type PrepaintState = Option<Layout>;

    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style::default();
        style.size.width = relative(1.).into();
        style.size.height = (window.line_height() * 4.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Layout> {
        let input = self.input.read(cx);
        if input.retired || !input.workspace_current(cx) || bounds.size.width < px(2.) {
            return None;
        }
        let text = input.buffer.visible();
        let marked = input.buffer.marked_range().unwrap_or(0..0);
        let selected = if input.active(window, cx) {
            input.buffer.selection().range()
        } else {
            0..0
        };
        let style = window.text_style();
        let line_height = window.line_height();
        let font_size = style.font_size.to_pixels(window.rem_size());
        let base = TextRun {
            len: 0,
            font: style.font(),
            color: style.color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let mut first = 0;
        let mut top = px(0.);
        let mut paragraphs = Vec::new();
        for paragraph in text.split('\n') {
            let last = first + paragraph.len();
            let line = if paragraph.is_empty() {
                None
            } else {
                let mut cuts = [
                    first,
                    last,
                    marked.start.clamp(first, last),
                    marked.end.clamp(first, last),
                    selected.start.clamp(first, last),
                    selected.end.clamp(first, last),
                ];
                cuts.sort_unstable();
                let runs: Vec<_> = cuts
                    .windows(2)
                    .filter_map(|edge| {
                        let [a, b] = [edge[0], edge[1]];
                        (a != b).then(|| TextRun {
                            len: b - a,
                            underline: marked.contains(&a).then_some(UnderlineStyle {
                                color: Some(base.color),
                                thickness: px(1.),
                                wavy: false,
                            }),
                            background_color: selected
                                .contains(&a)
                                .then_some(rgba(0x58a97765).into()),
                            ..base.clone()
                        })
                    })
                    .collect();
                window
                    .text_system()
                    .shape_text(
                        SharedString::new(paragraph),
                        font_size,
                        &runs,
                        Some(bounds.size.width - px(1.)),
                        None,
                    )
                    .ok()?
                    .pop()
            };
            let height = line
                .as_ref()
                .map_or(line_height, |line| line.size(line_height).height);
            paragraphs.push(Paragraph {
                first,
                last,
                top,
                height,
                line,
            });
            top += height;
            first = last + 1;
        }
        let mut layout = Layout {
            bounds,
            scroll: input.scroll,
            line_height,
            paragraphs,
        };
        if let Some(caret) = layout.position(input.buffer.selection().head) {
            layout.scroll = layout
                .scroll
                .min(caret.y)
                .max(caret.y + line_height - bounds.size.height);
        }
        layout.scroll = layout
            .scroll
            .clamp(px(0.), (top - bounds.size.height).max(px(0.)));
        Some(layout)
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        state: &mut Option<Layout>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let input = self.input.read(cx);
        if input.retired || !input.workspace_current(cx) {
            state.take();
            return;
        }
        window.handle_input(
            &input.focus,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );
        let caret = input.active(window, cx) && input.buffer.selection().range().is_empty();
        let head = input.buffer.selection().head;
        if let Some(layout) = state.as_ref() {
            window.with_content_mask(Some(ContentMask { bounds }), |window| {
                for paragraph in &layout.paragraphs {
                    let top = paragraph.top - layout.scroll;
                    if top >= bounds.size.height || top + paragraph.height <= px(0.) {
                        continue;
                    }
                    if let Some(line) = &paragraph.line {
                        let origin = bounds.origin + point(px(0.), top);
                        let width = Some(bounds);
                        let _ = line.paint_background(
                            origin,
                            layout.line_height,
                            TextAlign::Left,
                            width,
                            window,
                            cx,
                        );
                        let _ = line.paint(
                            origin,
                            layout.line_height,
                            TextAlign::Left,
                            width,
                            window,
                            cx,
                        );
                    }
                }
                if caret && let Some(caret) = layout.caret(head) {
                    window.paint_quad(fill(caret, window.text_style().color));
                }
            });
        }
        self.input.update(cx, |input, _cx| {
            input.layout = state.take();
            if let Some(layout) = &input.layout {
                input.scroll = layout.scroll;
            }
        });
    }
}
