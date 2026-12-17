//! Native composition for one exact chat visit. This editor owns no writer,
//! transport, outbound message commands, or account picker.

mod buffer;
mod draft_save;
mod element;
#[cfg(test)]
pub(crate) mod tests;
pub mod workspace_draft;

use std::{ops::Range, rc::Rc};

use gpui::{
    AccessibleAction, App, Bounds, ClipboardEntry, ClipboardItem, Context, CursorStyle, Div,
    Entity, EntityInputHandler, FocusHandle, Focusable, IntoElement, KeyBinding, KeyDownEvent,
    Modifiers, MouseButton, MouseDownEvent, Pixels, Point, Role, Subscription, TextInputAction,
    TextInputConfiguration, UTF16Selection, Window, WindowId, actions, div, prelude::*, px, rgb,
};
use wasabi_application::outbox::Draft;
use wasabi_domain::outbox::{DirectText, Scope};

use buffer::{Buffer, query_range_to_bytes, range_to_utf16, to_utf16};
use draft_save::DraftSave;
pub use draft_save::DraftSavePort;
use element::{Layout, TextSurface};
use workspace_draft::WorkspaceDraftApproval;

actions!(
    wasabi_composer,
    [
        Backspace,
        Delete,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        Home,
        End,
        SelectAll,
        Up,
        Down,
        Newline,
        CancelPreedit,
    ]
);

/// Install once at the native desktop composition root. All chords are local
/// to the exact editor's key context; neither Enter nor any IME callback sends.
pub fn bind_editor_keys(cx: &mut App) {
    let context = Some("WasabiComposer");
    cx.bind_keys([
        KeyBinding::new("backspace", Backspace, context),
        KeyBinding::new("delete", Delete, context),
        KeyBinding::new("left", Left, context),
        KeyBinding::new("right", Right, context),
        KeyBinding::new("shift-left", SelectLeft, context),
        KeyBinding::new("shift-right", SelectRight, context),
        KeyBinding::new("up", Up, context),
        KeyBinding::new("down", Down, context),
        KeyBinding::new("home", Home, context),
        KeyBinding::new("end", End, context),
        KeyBinding::new("ctrl-a", SelectAll, context),
        KeyBinding::new("enter", Newline, context),
        KeyBinding::new("shift-enter", Newline, context),
        KeyBinding::new("escape", CancelPreedit, context),
    ]);
}

/// One immutable scope and child focus, never reused for the next chat.
pub struct Composer {
    scope: Scope,
    window: WindowId,
    focus: FocusHandle,
    buffer: Buffer,
    layout: Option<Layout>,
    scroll: Pixels,
    retired: bool,
    draft_save: Option<DraftSave>,
    workspace_approval: Option<Rc<WorkspaceDraftApproval>>,
    input_epoch: u64,
    _blur: Subscription,
}

impl Composer {
    /// None means the saved draft exceeds this editor's layout limit. The
    /// caller keeps the original draft unchanged; this never trims a draft.
    pub fn open(
        scope: Scope,
        saved: Option<&DirectText>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        let buffer = Buffer::new(saved.map_or_else(String::new, |text| text.as_str().to_owned()))?;
        Some(cx.new(|cx| Self::new(scope, buffer, window, cx)))
    }

    /// Open the editor from an exact current writer visit and its committed
    /// draft revision. Do not rebind this instance to a later visit.
    pub fn open_with_draft_save(
        port: DraftSavePort,
        saved: Option<Draft>,
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Entity<Self>> {
        let buffer = Buffer::new(
            saved
                .as_ref()
                .and_then(|draft| draft.body.as_ref())
                .map_or_else(String::new, |body| body.as_str().to_owned()),
        )?;
        Some(cx.new(|cx| {
            let mut editor = Self::new(port.scope(), buffer, window, cx);
            editor.draft_save = Some(DraftSave::new(port, saved));
            editor
        }))
    }

    fn new(scope: Scope, buffer: Buffer, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle().tab_stop(true);
        let blur = cx.on_blur(&focus, window, |this, _, cx| {
            if this.buffer.cancel_mark() {
                this.layout = None;
                this.input_epoch = this.input_epoch.saturating_add(1);
            }
            cx.notify();
        });
        Self {
            scope,
            window: window.window_handle().window_id(),
            focus,
            buffer,
            layout: None,
            scroll: px(0.),
            retired: false,
            draft_save: None,
            workspace_approval: None,
            input_epoch: 0,
            _blur: blur,
        }
    }

    /// Return exactly committed bytes for the exact account/generation/chat.
    /// This only reads the editor; the owner must separately authorize any
    /// persistence, review, or dispatch. IME candidates never enter this value.
    pub fn committed_draft(&self, scope: Scope) -> Option<DirectText> {
        (!self.retired && scope == self.scope)
            .then(|| self.buffer.draft())
            .flatten()
    }

    /// The window owner calls this before retiring a chat visit. This instance
    /// permanently ignores stale native input, focus and write callbacks.
    pub fn retire(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_window(window) && !self.retired {
            self.clear_retired();
            self.changed(window, cx, true);
        }
    }

    /// Retire save authority on lock/route loss, without erasing local edits.
    /// The window owns visibility and must hide this composer while locked.
    /// A later writable visit uses a fresh editor from a new trusted snapshot.
    pub fn suspend_draft_save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.in_window(window)
            && let Some(save) = self.draft_save.as_mut()
        {
            save.suspend();
            if self.buffer.cancel_mark() {
                self.changed(window, cx, true);
            } else {
                cx.notify();
            }
        }
    }

    fn request_draft_save(
        &mut self,
        input_epoch: Option<u64>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.retired
            || !self.workspace_current(cx)
            || !self.in_window(window)
            || self.input_epoch == u64::MAX
            || input_epoch.is_some_and(|epoch| epoch != self.input_epoch)
        {
            return false;
        }
        let Some((request, submit)) = self
            .draft_save
            .as_mut()
            .and_then(|save| save.begin(&self.buffer))
        else {
            return false;
        };
        let key = request.key();
        let reply = submit(request, cx);
        cx.spawn_in(window, async move |entity, cx| {
            let reply = reply.await;
            let _ = entity.update_in(cx, |editor, window, cx| {
                if editor.in_window(window)
                    && !editor.retired
                    && editor.workspace_current(cx)
                    && editor
                        .draft_save
                        .as_mut()
                        .is_some_and(|save| save.finish(key, reply))
                {
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
        true
    }

    fn draft_save_controls(&self, palette: &crate::Palette, cx: &mut Context<Self>) -> Option<Div> {
        let save = self.draft_save.as_ref()?;
        let status = save.status(&self.buffer);
        let enabled = self.input_epoch != u64::MAX && save.can_begin(&self.buffer);
        let epoch = self.input_epoch;
        let button = div()
            .id("save-composer-draft")
            .role(Role::Button)
            .aria_label("Save draft")
            .px(px(9.))
            .py(px(3.))
            .rounded(px(6.))
            .border_1()
            .border_color(rgb(palette.border))
            .child("Save draft");
        let button = if enabled {
            let editor = cx.weak_entity();
            button
                .cursor(CursorStyle::PointingHand)
                .on_click(cx.listener(move |editor, _, window, cx| {
                    editor.request_draft_save(Some(epoch), window, cx);
                }))
                .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                    let _ = editor.update(cx, |editor, cx| {
                        editor.request_draft_save(Some(epoch), window, cx);
                    });
                })
        } else {
            button.text_color(rgb(palette.muted))
        };
        Some(
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .pt(px(8.))
                .text_sm()
                .child(div().text_color(rgb(palette.muted)).child(status))
                .child(button),
        )
    }

    fn clear_retired(&mut self) {
        self.retired = true;
        self.draft_save = None;
        self.workspace_approval = None;
        self.buffer = Buffer::default();
        self.layout = None;
    }

    fn workspace_current(&self, cx: &App) -> bool {
        self.workspace_approval
            .as_ref()
            .is_none_or(|approval| approval.current(cx))
    }

    fn in_window(&self, window: &Window) -> bool {
        self.window == window.window_handle().window_id()
    }

    fn active(&self, window: &Window, cx: &App) -> bool {
        self.in_window(window)
            && !self.retired
            && self.workspace_current(cx)
            && self.focus.is_focused(window)
    }

    fn may_paste(&self, window: &Window, cx: &App) -> bool {
        self.workspace_approval.is_some()
            && self.draft_save.is_some()
            && window.is_window_active()
            && self.active(window, cx)
            && self.input_epoch != u64::MAX
            && self.buffer.marked_range().is_none()
    }

    // No clipboard read except on a fresh user command in this exact
    // focused editor. Even blocked or repeated instances of the same chord
    // are consumed here instead of falling through to a broader paste.
    fn paste_shortcut(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !self.active(window, cx)
            || self.workspace_approval.is_none()
            || event.prefer_character_input
            || event.keystroke.key != "v"
            || event.keystroke.modifiers != Modifiers::secondary_key(cx)
        {
            return false;
        }
        if !event.is_held
            && self.may_paste(window, cx)
            && let Some(item) = cx.read_from_clipboard()
        {
            self.paste(item, window, cx);
        }
        true
    }

    fn changed(&mut self, window: &Window, cx: &mut Context<Self>, text: bool) {
        self.layout = None;
        if text {
            self.input_epoch = self.input_epoch.saturating_add(1);
            window.notify_text_input_changed(&self.focus);
        }
        window.notify_text_selection_changed(&self.focus);
        cx.notify();
    }

    fn keyboard(
        &mut self,
        operation: impl FnOnce(&mut Buffer) -> bool,
        text: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active(window, cx) && operation(&mut self.buffer) {
            self.changed(window, cx, text);
        }
    }

    fn vertical(&mut self, down: bool, window: &Window, cx: &mut Context<Self>) {
        if self.active(window, cx)
            && let Some(byte) = self
                .layout
                .as_ref()
                .and_then(|layout| layout.vertical(self.buffer.selection().head, down))
            && self.buffer.move_to(byte, false)
        {
            self.changed(window, cx, false);
        }
    }

    fn mouse_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.retired || !self.in_window(window) || !self.workspace_current(cx) {
            return;
        }
        self.focus.focus(window, cx);
        if let Some(byte) = self
            .layout
            .as_ref()
            .and_then(|layout| layout.hit(event.position))
            && self.buffer.move_to(byte, event.modifiers.shift)
        {
            self.changed(window, cx, false);
        }
        cx.notify();
    }
}

impl Focusable for Composer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.workspace_current(cx) {
            self.clear_retired();
        }
        if self.retired || !self.in_window(window) {
            return div();
        }
        let palette = crate::Palette::for_window(window);
        let editor = div()
            .w_full()
            .key_context("WasabiComposer")
            .track_focus(&self.focus)
            .cursor(CursorStyle::IBeam)
            .on_mouse_down(MouseButton::Left, cx.listener(Self::mouse_down))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.paste_shortcut(event, window, cx) {
                    window.prevent_default();
                    cx.stop_propagation();
                    return;
                }
                if this.active(window, cx)
                    && this.draft_save.is_some()
                    && !event.prefer_character_input
                    && event.keystroke.key == "s"
                    && event.keystroke.modifiers
                        == (Modifiers {
                            control: true,
                            ..Default::default()
                        })
                {
                    if !event.is_held {
                        this.request_draft_save(None, window, cx);
                    }
                    // This exact editor owns the chord even while saving or
                    // composing. Never fall through to a broader Save action.
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }))
            .on_action(cx.listener(|this, _: &Backspace, win, cx| {
                this.keyboard(|buffer| buffer.delete(false), true, win, cx);
            }))
            .on_action(cx.listener(|this, _: &Delete, win, cx| {
                this.keyboard(|buffer| buffer.delete(true), true, win, cx);
            }))
            .on_action(cx.listener(|this, _: &Left, win, cx| {
                this.keyboard(|buffer| buffer.horizontal(false, false), false, win, cx);
            }))
            .on_action(cx.listener(|this, _: &Right, win, cx| {
                this.keyboard(|buffer| buffer.horizontal(true, false), false, win, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectLeft, win, cx| {
                this.keyboard(|buffer| buffer.horizontal(false, true), false, win, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectRight, win, cx| {
                this.keyboard(|buffer| buffer.horizontal(true, true), false, win, cx);
            }))
            .on_action(cx.listener(|this, _: &Up, win, cx| this.vertical(false, win, cx)))
            .on_action(cx.listener(|this, _: &Down, win, cx| this.vertical(true, win, cx)))
            .on_action(cx.listener(|this, _: &Home, win, cx| {
                this.keyboard(|buffer| buffer.line_edge(false), false, win, cx);
            }))
            .on_action(cx.listener(|this, _: &End, win, cx| {
                this.keyboard(|buffer| buffer.line_edge(true), false, win, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectAll, win, cx| {
                this.keyboard(Buffer::select_all, false, win, cx);
            }))
            .on_action(cx.listener(|this, _: &Newline, win, cx| {
                this.keyboard(Buffer::newline, true, win, cx);
            }))
            .on_action(cx.listener(|this, _: &CancelPreedit, win, cx| {
                if this.active(win, cx) && this.buffer.cancel_mark() {
                    this.changed(win, cx, true);
                } else {
                    cx.propagate();
                }
            }))
            .bg(rgb(palette.panel))
            .border_1()
            .border_color(rgb(if self.active(window, cx) {
                palette.accent
            } else {
                palette.border
            }))
            .rounded(px(8.))
            .p(px(8.))
            .line_height(px(21.))
            .text_size(px(14.))
            .text_color(rgb(palette.ink))
            .child(TextSurface { input: cx.entity() });
        div()
            .w_full()
            .child(editor)
            .children(self.draft_save_controls(&palette, cx))
    }
}

impl EntityInputHandler for Composer {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        adjusted: &mut Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        *adjusted = None;
        if !self.active(window, cx) {
            return None;
        }
        let visible = self.buffer.visible();
        let bytes = query_range_to_bytes(&visible, range)?;
        *adjusted = Some(range_to_utf16(&visible, bytes.clone()));
        Some(visible[bytes].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if !self.active(window, cx) {
            return None;
        }
        let selection = self.buffer.selection();
        Some(UTF16Selection {
            range: range_to_utf16(&self.buffer.visible(), selection.range()),
            reversed: selection.head < selection.anchor,
        })
    }

    fn marked_text_range(
        &self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        if !self.active(window, cx) {
            return None;
        }
        let range = self.buffer.marked_range()?;
        Some(range_to_utf16(&self.buffer.visible(), range))
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.active(window, cx) && self.buffer.cancel_mark() {
            self.changed(window, cx, true);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active(window, cx) && self.buffer.edit(range, text) {
            self.changed(window, cx, true);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selected: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active(window, cx) && self.buffer.preedit(range, text, selected) {
            self.changed(window, cx, true);
        }
    }

    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        _bounds: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        if !self.active(window, cx) {
            return None;
        }
        let visible = self.buffer.visible();
        self.layout
            .as_ref()?
            .bounds_for_range(query_range_to_bytes(&visible, range)?)
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<usize> {
        if !self.active(window, cx) {
            return None;
        }
        let byte = self.layout.as_ref()?.hit(point)?;
        let visible = self.buffer.visible();
        visible
            .is_char_boundary(byte)
            .then(|| to_utf16(&visible, byte))
    }

    fn set_selected_text_range(
        &mut self,
        range: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.active(window, cx) && self.buffer.select_utf16(range) {
            self.changed(window, cx, false);
        }
    }

    fn text_length_utf16(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<usize> {
        self.active(window, cx)
            .then(|| self.buffer.visible().encode_utf16().count())
    }

    fn paste(&mut self, item: ClipboardItem, window: &mut Window, cx: &mut Context<Self>) {
        if !self.may_paste(window, cx) {
            return;
        }
        // ClipboardItem::text() would concatenate entries and can even
        // stringify an ExternalPaths payload. Accept exactly one plain
        // string without metadata and never inspect other items or files.
        let [ClipboardEntry::String(plain)] = item.entries() else {
            return;
        };
        if plain.metadata.is_none() && !plain.text.is_empty() && self.buffer.edit(None, &plain.text)
        {
            self.changed(window, cx, true);
        }
    }

    fn text_input_configuration(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> TextInputConfiguration {
        TextInputConfiguration {
            input_action: TextInputAction::Enter,
            ..Default::default()
        }
    }

    fn accepts_text_input(&self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.active(window, cx)
    }
}
