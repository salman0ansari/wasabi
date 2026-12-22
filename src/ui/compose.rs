//! Writing a template, list or buttons message: a form over the chat, opened
//! from the + menu when a plugin adds those entries. Nothing is sent without
//! pressing Send.
use rune::{ScrollSpec, Transition};

use super::rt::{field_box, pill_button};
use super::*;
use crate::model::{ComposeKind, Composed, ComposedAction, ComposedButton, ComposedSection};
use crate::wa::compose::{MAX_BUTTONS, MAX_ROWS, check};

type FieldGetter = fn(&mut Wasabi) -> Option<&mut TextField>;

/// The field named by the key in slot `N`, if the open form has it.
fn field<const N: usize>(s: &mut Wasabi) -> Option<&mut TextField> {
    let key = SLOTS[N].0;
    let form = s.compose_form.as_mut()?;
    form.fields().into_iter().find(|f| f.key == key)
}

/// Element keys are fixed names, so the form's fields share these: enough for
/// the largest list.
macro_rules! slots {
    ($($n:literal)*) => {
        const SLOTS: &[(&str, FieldGetter)] =
            &[$((concat!("compose-", $n), field::<$n> as FieldGetter)),*];
    };
}
slots!(0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39);

struct ButtonFields {
    action: ComposedAction,
    label: TextField,
    target: TextField,
}

struct SectionFields {
    title: TextField,
    /// Each row's title and description.
    rows: Vec<(TextField, TextField)>,
}

pub(super) struct ComposeForm {
    chat: String,
    kind: ComposeKind,
    header: TextField,
    body: TextField,
    footer: TextField,
    list_label: TextField,
    buttons: Vec<ButtonFields>,
    sections: Vec<SectionFields>,
    /// Why the last Send didn't work.
    problem: Option<String>,
    /// Waiting to hear that the message was queued.
    sending: Option<Task>,
}

impl ComposeForm {
    fn new(chat: String, kind: ComposeKind) -> Self {
        let mut used = Vec::new();
        let header = new_field(&mut used, "");
        let body = new_field(&mut used, "Message").multiline();
        let footer = new_field(&mut used, "Footer (optional)");
        let list_label = new_field(&mut used, "Text of the button that opens the list");
        let mut form = ComposeForm {
            chat,
            kind,
            header,
            body,
            footer,
            list_label,
            buttons: Vec::new(),
            sections: Vec::new(),
            problem: None,
            sending: None,
        };
        form.header.placeholder = match kind {
            ComposeKind::List => "Title (optional)".into(),
            _ => "Header (optional)".into(),
        };
        match kind {
            ComposeKind::Template => {}
            ComposeKind::Buttons => form.add_button(),
            ComposeKind::List => form.add_section(),
        }
        form
    }

    /// Every field, in the order they're on screen.
    pub(super) fn fields(&mut self) -> Vec<&mut TextField> {
        let mut out = Vec::new();
        if self.kind != ComposeKind::Buttons {
            out.push(&mut self.header);
        }
        out.push(&mut self.body);
        out.push(&mut self.footer);
        if self.kind == ComposeKind::List {
            out.push(&mut self.list_label);
        }
        for b in &mut self.buttons {
            out.push(&mut b.label);
            if b.action != ComposedAction::Reply {
                out.push(&mut b.target);
            }
        }
        for s in &mut self.sections {
            out.push(&mut s.title);
            for (title, description) in &mut s.rows {
                out.push(title);
                out.push(description);
            }
        }
        out
    }

    /// The keys taken, hidden fields' included.
    fn used(&self) -> Vec<&'static str> {
        let fixed = [&self.header, &self.body, &self.footer, &self.list_label];
        let buttons = self.buttons.iter().flat_map(|b| [&b.label, &b.target]);
        let sections = self
            .sections
            .iter()
            .flat_map(|s| std::iter::once(&s.title).chain(s.rows.iter().flat_map(|(t, d)| [t, d])));
        fixed
            .into_iter()
            .chain(buttons)
            .chain(sections)
            .map(|f| f.key)
            .collect()
    }

    fn row_count(&self) -> usize {
        self.sections.iter().map(|s| s.rows.len()).sum()
    }

    fn add_button(&mut self) {
        if self.buttons.len() >= MAX_BUTTONS {
            return;
        }
        let mut used = self.used();
        let label = new_field(&mut used, "Button text");
        let target = new_field(&mut used, "");
        self.buttons.push(ButtonFields {
            action: ComposedAction::Reply,
            label,
            target,
        });
    }

    fn add_row(&mut self, section: usize) {
        if self.row_count() >= MAX_ROWS {
            return;
        }
        let mut used = self.used();
        let row = new_row(&mut used);
        if let Some(s) = self.sections.get_mut(section) {
            s.rows.push(row);
        }
    }

    /// A new section, with a row to fill in.
    fn add_section(&mut self) {
        if self.row_count() >= MAX_ROWS {
            return;
        }
        let mut used = self.used();
        let title = new_field(&mut used, "Section title");
        let row = new_row(&mut used);
        self.sections.push(SectionFields {
            title,
            rows: vec![row],
        });
    }

    /// Take a row out; its section goes with its last one.
    fn remove_row(&mut self, section: usize, row: usize) {
        let Some(s) = self.sections.get_mut(section) else {
            return;
        };
        if row < s.rows.len() {
            s.rows.remove(row);
        }
        if s.rows.is_empty() {
            self.sections.remove(section);
        }
    }

    /// What the form says now.
    fn draft(&self) -> Composed {
        let text = |f: &TextField| f.text().to_owned();
        Composed {
            kind: self.kind,
            header: text(&self.header),
            body: text(&self.body),
            footer: text(&self.footer),
            buttons: self
                .buttons
                .iter()
                .map(|b| ComposedButton {
                    action: b.action,
                    label: text(&b.label),
                    target: text(&b.target),
                })
                .collect(),
            list_label: text(&self.list_label),
            sections: self
                .sections
                .iter()
                .map(|s| ComposedSection {
                    title: text(&s.title),
                    rows: s.rows.iter().map(|(t, d)| (text(t), text(d))).collect(),
                })
                .collect(),
        }
    }
}

/// A field in the first free slot.
fn new_field(used: &mut Vec<&'static str>, placeholder: &str) -> TextField {
    let key = SLOTS
        .iter()
        .map(|(key, _)| *key)
        .find(|key| !used.contains(key))
        .expect("there's a slot for every field the limits allow");
    used.push(key);
    TextField::new(key, placeholder)
}

fn new_row(used: &mut Vec<&'static str>) -> (TextField, TextField) {
    (
        new_field(used, "Row title"),
        new_field(used, "Description (optional)"),
    )
}

/// A field in its box.
fn boxed(f: &TextField) -> El {
    let slot = SLOTS.iter().find(|(key, _)| *key == f.key);
    field_box(f.view(slot.expect("made from a slot").1))
}

/// A word that does something when pressed.
fn link(key: impl Into<String>, label: &'static str) -> El {
    el().key(key.into())
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .press_scale(0.96)
        .child(
            text(label)
                .font(style(14., 600.))
                .color(color(theme::accent())),
        )
}

/// A small round button that takes a button or row away.
fn remove(key: String, label: &'static str) -> El {
    el().key(key)
        .size(32., 32.)
        .center()
        .radius(16.)
        .role("button")
        .label(label)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .hover_fill(color(theme::raised()))
        .press_scale(0.96)
        .child(icon(Icon::X, 16.))
}

/// One of the choices for what a template's button does.
fn choice(at: usize, action: ComposedAction, label: &'static str, on: bool) -> El {
    el().key(format!("compose-action-{at}-{label}"))
        .h(32.)
        .px(12.)
        .center()
        .radius(999.)
        .role("radio")
        .label(label)
        .checked(on)
        .focusable(true)
        .cursor(Cursor::Pointer)
        .border(1., color(theme::border()))
        .when(on, |d| d.fill(color(theme::raised())))
        .hover_fill(color(theme::raised()))
        .child(text(label).font(SMALL).color(color(if on {
            theme::text()
        } else {
            theme::muted()
        })))
        .on_press(move |s: &mut Wasabi| {
            if let Some(b) = s.compose_form.as_mut().and_then(|f| f.buttons.get_mut(at)) {
                b.action = action;
                b.target.placeholder = match action {
                    ComposedAction::Call => "Phone number, with country code".into(),
                    _ => "Link, like https://example.com".into(),
                };
            }
        })
}

impl Wasabi {
    /// The kinds of message plugins offer in the open chat, in menu order.
    pub(super) fn compose_kinds(&self) -> Vec<ComposeKind> {
        let Some(chat) = self.selected.as_deref() else {
            return Vec::new();
        };
        if updates::is_channel(chat) || chat == crate::store::STATUS {
            return Vec::new();
        }
        let mut kinds: Vec<_> = self
            .plugins
            .compose
            .iter()
            .filter(|e| e.offered_in(chat))
            .map(|e| e.kind)
            .collect();
        kinds.sort();
        kinds.dedup();
        kinds
    }

    pub(super) fn start_compose(&mut self, kind: ComposeKind, tx: &mut Tx) {
        let Some(chat) = self.selected.clone() else {
            return;
        };
        if !self.compose_kinds().contains(&kind) {
            return;
        }
        let mut form = ComposeForm::new(chat, kind);
        if let Some(first) = form.fields().first() {
            tx.focus_when_shown(first.key, false);
        }
        self.compose_form = Some(form);
    }

    /// The plugins' entries changed: a form whose kind is gone closes.
    pub(super) fn set_compose_entries(
        &mut self,
        entries: Vec<crate::plugins::ComposeEntry>,
        tx: &mut Tx,
    ) {
        self.plugins.compose = entries;
        let gone = self.compose_form.as_ref().is_some_and(|f| {
            !self
                .plugins
                .compose
                .iter()
                .any(|e| e.kind == f.kind && e.offered_in(&f.chat))
        });
        if gone {
            self.close_compose(tx);
        }
    }

    /// Whether the form is on screen: it waits, unseen, while another chat
    /// is open.
    pub(super) fn composing(&self) -> bool {
        self.compose_form
            .as_ref()
            .is_some_and(|f| self.selected.as_ref() == Some(&f.chat))
    }

    pub(super) fn close_compose(&mut self, tx: &mut Tx) {
        self.compose_form = None;
        self.focus_main(tx);
    }

    /// Enter in one of the form's fields: a new line in the message,
    /// otherwise on to the next field.
    pub(super) fn compose_submitted(&mut self, key: &'static str, tx: &mut Tx) {
        let Some(form) = self.compose_form.as_mut() else {
            return;
        };
        if key == form.body.key {
            form.body.insert("\n");
            return;
        }
        let keys: Vec<_> = form.fields().iter().map(|f| f.key).collect();
        if let Some(next) = keys.iter().skip_while(|k| **k != key).nth(1) {
            tx.focus_when_shown(*next, false);
        }
    }

    fn send_composed(&mut self) {
        if !self.composing() {
            return;
        }
        let Some(form) = self.compose_form.as_ref() else {
            return;
        };
        let draft = form.draft();
        if form.sending.is_some() || check(&draft).is_err() {
            return;
        }
        let (reply, answer) = tokio::sync::oneshot::channel();
        let _ = self.commands.send(Command::SendComposed {
            chat: form.chat.clone(),
            draft: Box::new(draft),
            reply,
        });
        let waiting = self.wait(answer, |this, answer, tx| {
            let Some(form) = this.compose_form.as_mut() else {
                return;
            };
            form.sending = None;
            match answer {
                Ok(Ok(())) => this.close_compose(tx),
                Ok(Err(why)) => form.problem = Some(why),
                Err(_) => form.problem = Some("Couldn't send. Try again.".into()),
            }
        });
        if let Some(form) = self.compose_form.as_mut() {
            form.problem = None;
            form.sending = Some(waiting);
        }
    }

    fn compose_buttons(&self, form: &ComposeForm) -> El {
        let template = form.kind == ComposeKind::Template;
        col()
            .gap(12.)
            .children(form.buttons.iter().enumerate().map(|(at, b)| {
                let top = row()
                    .gap(8.)
                    .center_y()
                    .child(col().grow(1.).min_w(0.).child(boxed(&b.label)))
                    .child(
                        remove(format!("compose-remove-button-{at}"), "Remove button").on_press(
                            move |s: &mut Wasabi| {
                                if let Some(f) = s.compose_form.as_mut()
                                    && at < f.buttons.len()
                                {
                                    f.buttons.remove(at);
                                }
                            },
                        ),
                    );
                col()
                    .key(format!("compose-button-{}", b.label.key))
                    .gap(8.)
                    .when(template, |d| {
                        d.child(
                            row().gap(8.).children(
                                [
                                    (ComposedAction::Reply, "Quick reply"),
                                    (ComposedAction::Link, "Link"),
                                    (ComposedAction::Call, "Phone number"),
                                ]
                                .map(|(action, label)| {
                                    choice(at, action, label, b.action == action)
                                }),
                            ),
                        )
                    })
                    .child(top)
                    .when(b.action != ComposedAction::Reply, |d| {
                        d.child(boxed(&b.target))
                    })
            }))
            .when(form.buttons.len() < MAX_BUTTONS, |d| {
                d.child(
                    row().child(link("compose-add-button", "Add button").on_press(
                        |s: &mut Wasabi, tx: &mut Tx| {
                            let Some(f) = s.compose_form.as_mut() else {
                                return;
                            };
                            f.add_button();
                            if let Some(b) = f.buttons.last() {
                                tx.focus_when_shown(b.label.key, false);
                            }
                        },
                    )),
                )
            })
    }

    fn compose_sections(&self, form: &ComposeForm) -> El {
        let rows = form.row_count();
        col()
            .gap(12.)
            .children(form.sections.iter().enumerate().map(|(s, section)| {
                col()
                    .key(format!("compose-section-{}", section.title.key))
                    .gap(8.)
                    .child(boxed(&section.title))
                    .children(section.rows.iter().enumerate().map(|(r, (title, about))| {
                        row()
                            .key(format!("compose-row-{}", title.key))
                            .pl(16.)
                            .gap(8.)
                            .center_y()
                            .child(
                                col()
                                    .grow(1.)
                                    .min_w(0.)
                                    .gap(4.)
                                    .child(boxed(title))
                                    .child(boxed(about)),
                            )
                            // The last row stays: a list needs one.
                            .when(rows > 1, |d| {
                                d.child(
                                    remove(format!("compose-remove-row-{s}-{r}"), "Remove row")
                                        .on_press(move |w: &mut Wasabi| {
                                            if let Some(f) = w.compose_form.as_mut() {
                                                f.remove_row(s, r);
                                            }
                                        }),
                                )
                            })
                    }))
                    .when(rows < MAX_ROWS, |d| {
                        d.child(row().pl(16.).child(
                            link(format!("compose-add-row-{s}"), "Add row").on_press(
                                move |w: &mut Wasabi| {
                                    if let Some(f) = w.compose_form.as_mut() {
                                        f.add_row(s);
                                    }
                                },
                            ),
                        ))
                    })
            }))
            .when(rows < MAX_ROWS, |d| {
                d.child(
                    row().child(link("compose-add-section", "Add section").on_press(
                        |w: &mut Wasabi| {
                            if let Some(f) = w.compose_form.as_mut() {
                                f.add_section();
                            }
                        },
                    )),
                )
            })
    }

    /// The form, over everything else, while its chat is open.
    pub(super) fn compose_view(&self) -> Option<El> {
        if !self.composing() {
            return None;
        }
        let form = self.compose_form.as_ref()?;
        let (width, height) = self.window.get();
        let title = match form.kind {
            ComposeKind::Template => "New template",
            ComposeKind::List => "New list",
            ComposeKind::Buttons => "New buttons message",
        };
        let missing = check(&form.draft()).err();
        let ready = missing.is_none() && form.sending.is_none();
        let (note, tint) = match (&form.problem, missing) {
            (Some(why), _) => (Some(why.clone()), theme::danger()),
            (None, missing) => (missing, theme::muted()),
        };
        let fields = col()
            .key("compose-fields")
            .max_h((height - 250.).max(120.))
            .scroll(ScrollSpec::default())
            .px(24.)
            .py(4.)
            .gap(12.)
            .when(form.kind != ComposeKind::Buttons, |d| {
                d.child(boxed(&form.header))
            })
            .child(field_box(
                form.body
                    .view(SLOTS.iter().find(|(k, _)| *k == form.body.key)?.1)
                    .return_inserts_newline(true),
            ))
            .child(boxed(&form.footer))
            .when(form.kind == ComposeKind::List, |d| {
                d.child(boxed(&form.list_label))
                    .child(self.compose_sections(form))
            })
            .when(form.kind != ComposeKind::List, |d| {
                d.child(self.compose_buttons(form))
            });
        let send = pill_button("compose-send", "Send", Some(theme::accent()))
            .disabled(!ready)
            .focusable(ready)
            .when(!ready, |d| d.opacity(0.4).cursor(Cursor::Default))
            .when(ready, |d| d.on_press(|s: &mut Wasabi| s.send_composed()));
        let card = col()
            .key("compose-form")
            .w((width - 32.).min(460.))
            .py(20.)
            .gap(12.)
            .radius(16.)
            .shadow(10., 24., color(0).alpha(0.3))
            .fill(color(theme::panel()))
            .border(1., color(theme::border()))
            .role("dialog")
            .label(title)
            .hit()
            .on_press(|_: &mut Wasabi| {})
            .transition(Transition::offset(0., 8.))
            .child(
                col()
                    .key("compose-title")
                    .px(24.)
                    .gap(4.)
                    .child(
                        text(title)
                            .font(style(18., 600.))
                            .color(color(theme::text())),
                    )
                    .child(
                        text("May not show on every phone: WhatsApp means these for businesses.")
                            .font(SMALL)
                            .color(color(theme::muted()))
                            .wrap(),
                    ),
            )
            .child(fields)
            .when_some(note, |d, note| {
                d.child(
                    col()
                        .key("compose-note")
                        .px(24.)
                        .child(text(note).font(BODY).color(color(tint)).wrap()),
                )
            })
            .child(
                row()
                    .key("compose-actions")
                    .px(24.)
                    .justify_end()
                    .gap(8.)
                    .child(
                        pill_button("compose-cancel", "Cancel", None)
                            .on_press(|s: &mut Wasabi, tx: &mut Tx| s.close_compose(tx)),
                    )
                    .child(send),
            );
        Some(
            el().key("compose-overlay")
                .size(width, height)
                .fill(color(0).alpha(0.6))
                .center()
                // A stray click outside keeps what was typed.
                .hit()
                .on_press(|_: &mut Wasabi| {})
                .transition(Transition::opacity())
                .child(card),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_largest_forms_have_a_key_for_every_field() {
        for kind in [
            ComposeKind::Template,
            ComposeKind::List,
            ComposeKind::Buttons,
        ] {
            let mut form = ComposeForm::new("1@s.whatsapp.net".into(), kind);
            for _ in 0..20 {
                if kind == ComposeKind::List {
                    form.add_section();
                } else {
                    form.add_button();
                }
            }
            for b in &mut form.buttons {
                b.action = ComposedAction::Link;
            }
            let used = form.used();
            let unique: std::collections::HashSet<_> = used.iter().collect();
            assert_eq!(unique.len(), used.len());
            assert!(form.buttons.len() <= MAX_BUTTONS && form.row_count() <= MAX_ROWS);
        }
    }

    #[test]
    fn removed_rows_free_their_keys() {
        let mut form = ComposeForm::new("1@s.whatsapp.net".into(), ComposeKind::List);
        form.add_row(0);
        form.add_section();
        assert_eq!(form.row_count(), 3);
        form.remove_row(1, 0);
        assert_eq!(form.sections.len(), 1);
        form.add_section();
        let used = form.used();
        let unique: std::collections::HashSet<_> = used.iter().collect();
        assert_eq!(unique.len(), used.len());
    }
}
