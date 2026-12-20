//! Selecting several messages in the open chat, to copy, forward or delete
//! them together.
use super::*;
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Selection {
    /// The selected messages, by row.
    rows: BTreeSet<i64>,
    /// Delete was pressed once: the next press deletes.
    armed: bool,
}

impl Wasabi {
    pub(super) fn start_selecting(&mut self, cx: &mut Context<Self>) {
        self.selecting = Some(Selection::default());
        self.focus_composer = true;
        cx.notify();
    }

    pub(super) fn stop_selecting(&mut self, cx: &mut Context<Self>) {
        self.selecting = None;
        self.focus_composer = true;
        cx.notify();
    }

    fn toggle_selected(&mut self, row: i64, cx: &mut Context<Self>) {
        if let Some(sel) = &mut self.selecting {
            if !sel.rows.remove(&row) {
                sel.rows.insert(row);
            }
            sel.armed = false;
            cx.notify();
        }
    }

    /// The selected messages still in the open chat, oldest first.
    fn selected_messages(&self) -> Vec<&Message> {
        let (Some(sel), Some(thread)) = (&self.selecting, &self.thread) else {
            return Vec::new();
        };
        thread
            .messages
            .iter()
            .filter(|m| sel.rows.contains(&m.row))
            .collect()
    }

    /// The selection as a set the message list can check per row.
    pub(super) fn selection_rows(&self) -> Option<Rc<BTreeSet<i64>>> {
        self.selecting.as_ref().map(|s| Rc::new(s.rows.clone()))
    }

    fn copy_selected(&mut self, cx: &mut Context<Self>) {
        let text = self
            .selected_messages()
            .into_iter()
            .filter(|m| m.kind == Kind::Text)
            .filter_map(|m| m.body.clone())
            .collect::<Vec<_>>()
            .join("\n");
        if !text.is_empty() {
            cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
        }
        self.stop_selecting(cx);
    }

    fn forward_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows: Vec<i64> = self
            .selected_messages()
            .into_iter()
            .filter(|m| !matches!(m.kind, Kind::Deleted | Kind::ViewOnce | Kind::Album))
            .map(|m| m.row)
            .collect();
        if rows.is_empty() {
            return;
        }
        self.selecting = None;
        self.open_picker(PickerMode::Forward(rows), window, cx);
    }

    /// Delete for me, after a second press to confirm.
    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        let rows: Vec<i64> = self.selected_messages().iter().map(|m| m.row).collect();
        let Some(sel) = &mut self.selecting else {
            return;
        };
        if rows.is_empty() {
            return;
        }
        if !sel.armed {
            sel.armed = true;
            cx.notify();
            return;
        }
        for row in rows {
            let _ = self.commands.send(Command::Delete {
                row,
                for_everyone: false,
            });
        }
        self.stop_selecting(cx);
    }

    /// Takes the message box's place while selecting.
    pub(super) fn selection_bar(&self, cx: &mut Context<Self>) -> gpui::AnyElement {
        let selected = self.selected_messages();
        let count = selected.len();
        let copyable = selected
            .iter()
            .any(|m| m.kind == Kind::Text && m.body.is_some());
        let forwardable = selected
            .iter()
            .any(|m| !matches!(m.kind, Kind::Deleted | Kind::ViewOnce | Kind::Album));
        let armed = self.selecting.as_ref().is_some_and(|s| s.armed);
        let action = |id: &'static str, name: Icon, enabled: bool| {
            div()
                .id(id)
                .size(px(36.))
                .flex_none()
                .rounded_full()
                .flex()
                .items_center()
                .justify_center()
                .child(icon(name, 20.).text_color(rgb(if enabled {
                    theme::text()
                } else {
                    theme::muted()
                })))
                .when(enabled, |d| {
                    d.cursor_pointer().hover(|s| s.bg(rgb(theme::raised())))
                })
        };
        div()
            .h(px(40.))
            .flex()
            .items_center()
            .gap_2()
            .child(
                action("select-close", Icon::X, true)
                    .on_click(cx.listener(|this, _, _, cx| this.stop_selecting(cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .child(match count {
                        0 => "Select messages".to_owned(),
                        1 => "1 selected".to_owned(),
                        n => format!("{n} selected"),
                    }),
            )
            .child(
                action("select-copy", Icon::Copy, copyable).when(copyable, |d| {
                    d.on_click(cx.listener(|this, _, _, cx| this.copy_selected(cx)))
                }),
            )
            .child(
                action("select-forward", Icon::Forward, forwardable).when(forwardable, |d| {
                    d.on_click(cx.listener(|this, _, w, cx| this.forward_selected(w, cx)))
                }),
            )
            .child(if armed {
                div()
                    .id("select-delete")
                    .px_3()
                    .h(px(32.))
                    .rounded_full()
                    .flex()
                    .items_center()
                    .text_sm()
                    .text_color(rgb(theme::danger()))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(theme::raised())))
                    .child(if count == 1 {
                        "Delete for me?".to_owned()
                    } else {
                        format!("Delete {count} for me?")
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.delete_selected(cx)))
            } else {
                action("select-delete", Icon::Trash, count > 0).when(count > 0, |d| {
                    d.on_click(cx.listener(|this, _, _, cx| this.delete_selected(cx)))
                })
            })
            .into_any_element()
    }
}

/// A message row while selecting: a checkbox beside it, and a cover that
/// takes every click, so clicking anywhere on the row toggles it.
pub(super) fn selectable(
    content: gpui::AnyElement,
    row: i64,
    checked: bool,
    view: &gpui::WeakEntity<Wasabi>,
) -> gpui::AnyElement {
    let view = view.clone();
    div()
        .w_full()
        .relative()
        .flex()
        .items_center()
        .gap_3()
        .pl_4()
        .when(checked, |d| d.bg(rgba((theme::accent() << 8) | 0x14)))
        .child(
            div()
                .size(px(20.))
                .flex_none()
                .rounded(px(5.))
                .border_2()
                .flex()
                .items_center()
                .justify_center()
                .when(checked, |d| {
                    d.bg(rgb(theme::accent()))
                        .border_color(rgb(theme::accent()))
                        .child(icon(Icon::Check, 14.).text_color(rgb(theme::bg())))
                })
                .when(!checked, |d| d.border_color(rgb(theme::muted()))),
        )
        // A column stretches the row to the full width, so own messages
        // stay on the right.
        .child(div().flex_1().min_w_0().flex().flex_col().child(content))
        .child(
            div()
                .id(("select", row as u64))
                .absolute()
                .inset_0()
                .occlude()
                .cursor_pointer()
                .on_click(move |_, _, cx| {
                    cx.stop_propagation();
                    view.update(cx, |this, cx| this.toggle_selected(row, cx))
                        .ok();
                }),
        )
        .into_any_element()
}
