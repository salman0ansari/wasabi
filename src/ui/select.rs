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
    pub(super) fn start_selecting(&mut self, tx: &mut Tx) {
        self.selecting = Some(Selection::default());
        tx.focus_when_shown(self.composer.key, false);
    }

    pub(super) fn stop_selecting(&mut self, tx: &mut Tx) {
        self.selecting = None;
        tx.focus_when_shown(self.composer.key, false);
    }

    fn toggle_selected(&mut self, row: i64) {
        if let Some(sel) = &mut self.selecting {
            if !sel.rows.remove(&row) {
                sel.rows.insert(row);
            }
            sel.armed = false;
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

    fn copy_selected(&mut self, tx: &mut Tx) {
        let text = self
            .selected_messages()
            .into_iter()
            .filter(|m| m.kind == Kind::Text)
            .filter_map(|m| m.body.clone())
            .collect::<Vec<_>>()
            .join("\n");
        if !text.is_empty() {
            tx.copy(text);
        }
        self.stop_selecting(tx);
    }

    fn forward_selected(&mut self, tx: &mut Tx) {
        let rows: Vec<i64> = self
            .selected_messages()
            .into_iter()
            .filter(|m| {
                !matches!(
                    m.kind,
                    Kind::Deleted | Kind::ViewOnce | Kind::Album | Kind::Call
                )
            })
            .map(|m| m.row)
            .collect();
        if rows.is_empty() {
            return;
        }
        self.selecting = None;
        self.open_picker(PickerMode::Forward(rows), tx);
    }

    /// Delete for me, after a second press to confirm.
    fn delete_selected(&mut self, tx: &mut Tx) {
        let rows: Vec<i64> = self.selected_messages().iter().map(|m| m.row).collect();
        let Some(sel) = &mut self.selecting else {
            return;
        };
        if rows.is_empty() {
            return;
        }
        if !sel.armed {
            sel.armed = true;
            return;
        }
        for row in rows {
            let _ = self.commands.send(Command::Delete {
                row,
                for_everyone: false,
            });
        }
        self.stop_selecting(tx);
    }

    /// Takes the message box's place while selecting.
    pub(super) fn selection_bar(&self) -> El {
        let selected = self.selected_messages();
        let count = selected.len();
        let copyable = selected
            .iter()
            .any(|m| m.kind == Kind::Text && m.body.is_some());
        let forwardable = selected.iter().any(|m| {
            !matches!(
                m.kind,
                Kind::Deleted | Kind::ViewOnce | Kind::Album | Kind::Call
            )
        });
        let armed = self.selecting.as_ref().is_some_and(|s| s.armed);
        let action = |id: &'static str, name: Icon, label: &'static str, enabled: bool| {
            el().key(id)
                .size(40., 40.)
                .radius(20.)
                .center()
                .label(label)
                .child(icon(name, 24.).color(color(if enabled {
                    theme::text()
                } else {
                    theme::muted()
                })))
                .when(enabled, |d| {
                    d.cursor(Cursor::Pointer)
                        .hover_fill(color(theme::selected()))
                        .role("button")
                        .focusable(true)
                })
        };
        row()
            .h(40.)
            .center_y()
            .gap(8.)
            .child(
                action("select-close", Icon::X, "Stop selecting", true)
                    .on_press(|s: &mut Wasabi, tx: &mut Tx| s.stop_selecting(tx)),
            )
            .child(
                text(match count {
                    0 => "Select messages".to_owned(),
                    1 => "1 selected".to_owned(),
                    n => format!("{n} selected"),
                })
                .font(BODY)
                .color(color(theme::text()))
                .truncate()
                .grow(1.)
                .min_w(0.),
            )
            .child(
                action("select-copy", Icon::Copy, "Copy", copyable).when(copyable, |d| {
                    d.on_press(|s: &mut Wasabi, tx: &mut Tx| s.copy_selected(tx))
                }),
            )
            .child(
                action("select-forward", Icon::Forward, "Forward", forwardable)
                    .when(forwardable, |d| {
                        d.on_press(|s: &mut Wasabi, tx: &mut Tx| s.forward_selected(tx))
                    }),
            )
            .child(if armed {
                el().key("select-delete")
                    .px(12.)
                    .h(32.)
                    .radius(16.)
                    .center()
                    .cursor(Cursor::Pointer)
                    .hover_fill(color(theme::selected()))
                    .role("button")
                    .label("Confirm delete")
                    .focusable(true)
                    .child(
                        text(if count == 1 {
                            "Delete for me?".to_owned()
                        } else {
                            format!("Delete {count} for me?")
                        })
                        .font(BODY)
                        .color(color(theme::danger())),
                    )
                    .on_press(|s: &mut Wasabi, tx: &mut Tx| s.delete_selected(tx))
            } else {
                action("select-delete", Icon::Trash, "Delete for me", count > 0)
                    .when(count > 0, |d| {
                        d.on_press(|s: &mut Wasabi, tx: &mut Tx| s.delete_selected(tx))
                    })
            })
    }
}

/// A message row while selecting: a checkbox beside it, and a cover that
/// takes every click, so clicking anywhere on the row toggles it.
pub(super) fn selectable(content: El, at: i64, checked: bool) -> El {
    row()
        .w_full()
        .center_y()
        .gap(12.)
        .pl(16.)
        .when(checked, |d| {
            d.fill(color(theme::accent()).alpha(20. / 255.))
        })
        .child(
            el().size(20., 20.)
                .radius(5.)
                .center()
                .when(checked, |d| {
                    d.fill(color(theme::accent()))
                        .border(2., color(theme::accent()))
                        .child(icon(Icon::Check, 14.).color(color(theme::bg())))
                })
                .when(!checked, |d| d.border(2., color(theme::muted()))),
        )
        // A column stretches the row to the full width, so own messages
        // stay on the right.
        .child(col().grow(1.).min_w(0.).child(content))
        .child(
            el().key(format!("select-{at}"))
                .pin(Some(0.), Some(0.), Some(0.), Some(0.))
                .cursor(Cursor::Pointer)
                .role("button")
                .label(if checked {
                    "Deselect message"
                } else {
                    "Select message"
                })
                .on_press(move |s: &mut Wasabi| s.toggle_selected(at)),
        )
}
