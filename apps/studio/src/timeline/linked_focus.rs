//! F6 moves native focus, never the viewport or the selected conversation.
//! Only an opaque widget cursor survives a pass. Enter must obtain a new,
//! still-actionable snapshot from that exact row before opening the menu.
use super::{DurableActionMenu, DurableMessageMenu, message_menu_id};
use eframe::egui::{self, Context, Event, Id, Key, Modifiers, Rect, Ui, text_edit::TextEditState};

#[derive(Clone, Copy)]
struct Cursor {
    scope: Id,
    pass: u64,
    widget: Id,
    rect: Rect,
}

fn key(ctx: &Context) -> Id {
    Id::new(("linked-message-focus", ctx.viewport_id()))
}

fn available(ctx: &Context) -> bool {
    !ctx.memory(|m| m.any_popup_open()) && window_ready(ctx)
}

fn window_ready(ctx: &Context) -> bool {
    let (covered, focused) = ctx.memory(|m| (m.top_modal_layer().is_some(), m.focused()));
    !covered
        && focused.is_none_or(|id| TextEditState::load(ctx, id).is_none())
        && ctx.input(|i| {
            i.focused
                && !i.viewport().close_requested()
                && !i.pointer.any_down()
                && i.smooth_scroll_delta == egui::Vec2::ZERO
        })
}

#[derive(Clone, Copy, PartialEq)]
enum Shortcut {
    Step(Modifiers),
    Open,
    Cancel,
}

fn shortcut(ctx: &Context) -> Option<Shortcut> {
    ctx.input(|input| {
        let mut pressed = None;
        for e in &input.raw.events {
            match e {
                Event::PointerMoved(_) | Event::Key { pressed: false, .. } => {}
                Event::Key {
                    key,
                    pressed: true,
                    repeat: false,
                    modifiers,
                    ..
                } if pressed.is_none() => {
                    pressed = Some(match key {
                        Key::F6
                            if (modifiers.matches_exact(Modifiers::NONE)
                                || modifiers.matches_exact(Modifiers::SHIFT))
                                && !input.key_down(Key::Enter)
                                && !input.key_down(Key::Space) =>
                        {
                            Shortcut::Step(*modifiers)
                        }
                        Key::Enter
                            if modifiers.matches_exact(Modifiers::NONE)
                                && !input.key_down(Key::F6)
                                && !input.key_down(Key::Space) =>
                        {
                            Shortcut::Open
                        }
                        Key::Escape
                            if modifiers.matches_exact(Modifiers::NONE)
                                && !input.key_down(Key::Enter)
                                && !input.key_down(Key::Space)
                                && !input.key_down(Key::Tab) =>
                        {
                            Shortcut::Cancel
                        }
                        _ => return None,
                    });
                }
                _ => return None,
            }
        }
        pressed
    })
}

#[derive(Clone, Copy, PartialEq)]
enum Phase {
    AwaitFocus,
    Inside,
    Return,
}

// Issued only when F6 and a fresh Enter opened a menu. No contents,
// capabilities or pending commands survive here, only its origin.
#[derive(Clone, Copy)]
struct Ticket {
    origin: Cursor,
    phase: Phase,
}

struct Menu {
    ticket: Ticket,
    first: Option<Id>,
    had_focus: bool,
    has_focus: bool,
    cancelled: bool,
}

fn quiet(ctx: &Context) -> bool {
    ctx.memory(|m| m.focused().is_none())
        && ctx.input(|i| {
            !i.key_down(Key::Enter)
                && !i.key_down(Key::Space)
                && !i.key_down(Key::Tab)
                && i.raw.events.iter().all(|event| {
                    matches!(
                        event,
                        Event::PointerMoved(_) | Event::Key { pressed: false, .. }
                    )
                })
        })
}

impl Menu {
    fn finish(mut self, ctx: &Context) {
        let origin = &mut self.ticket.origin;
        let slot = key(ctx);
        origin.pass = ctx.cumulative_pass_nr();
        if self.cancelled {
            self.ticket.phase = Phase::Return;
            ctx.request_repaint();
        } else if self.ticket.phase == Phase::Return {
            if !available(ctx) || !quiet(ctx) {
                return;
            }
            // Never return focus until Escape itself is released. A new
            // press or a new focus owner cancels this one-shot handoff.
            if !ctx.input(|i| i.key_down(Key::Escape)) {
                ctx.memory_mut(|m| m.request_focus(origin.widget));
                ctx.data_mut(|d| d.insert_temp(slot, *origin));
                ctx.request_repaint();
                return;
            }
        } else if !ctx.memory(|m| m.is_popup_open(origin.widget.with("menu"))) {
            return;
        } else if self.ticket.phase == Phase::AwaitFocus && self.has_focus {
            // A deliberate Tab reached this menu before automatic focus.
            // Respect that selection, without activating on the same pass.
            self.ticket.phase = Phase::Inside;
        } else if self.ticket.phase == Phase::AwaitFocus
            && let Some(first) = self.first
            && quiet(ctx)
            && !ctx.input(|i| i.key_down(Key::Escape))
        {
            ctx.memory_mut(|m| m.request_focus(first));
            self.ticket.phase = Phase::Inside;
            ctx.request_repaint();
        }
        ctx.data_mut(|d| d.insert_temp(slot.with("popup"), self.ticket));
    }
}

#[derive(Default)]
pub(super) struct Rows {
    scope: Option<Id>,
    cursor: Option<Cursor>,
    shortcut: Option<Shortcut>,
    visible: Vec<(Id, Rect)>,
    open: Option<DurableMessageMenu>,
    menu: Option<Menu>,
}

impl Rows {
    pub(super) fn begin(ui: &Ui, scope: Option<Id>, popup: Option<Id>) -> Self {
        let ctx = ui.ctx();
        let slot = key(ctx);
        let (old, ticket) = ctx.data_mut(|d| {
            let old = d.get_temp::<Cursor>(slot);
            let ticket = d.get_temp::<Ticket>(slot.with("popup"));
            d.remove::<Cursor>(slot);
            d.remove::<Ticket>(slot.with("popup"));
            (old, ticket)
        });
        let shortcut = scope.and_then(|_| shortcut(ctx));
        if let Some(ticket) = ticket
            && scope == Some(ticket.origin.scope)
            && ticket.origin.pass.checked_add(1) == Some(ctx.cumulative_pass_nr())
            && ui.is_enabled()
            && window_ready(ctx)
            && if ticket.phase == Phase::Return {
                popup.is_none() && available(ctx) && quiet(ctx)
            } else {
                popup == Some(ticket.origin.widget.with("menu"))
            }
        {
            return Self {
                scope,
                cursor: Some(ticket.origin),
                shortcut,
                menu: Some(Menu {
                    ticket,
                    first: None,
                    had_focus: false,
                    has_focus: false,
                    cancelled: false,
                }),
                ..Self::default()
            };
        }
        let old = old.filter(|old| ctx.memory(|m| m.has_focus(old.widget)));
        if old.is_none() && !matches!(shortcut, Some(Shortcut::Step(_))) {
            return Self::default();
        }
        let scope = scope.filter(|_| ui.is_enabled() && available(ctx));
        if let Some(old) = old
            && (scope != Some(old.scope)
                || old.pass.checked_add(1) != Some(ctx.cumulative_pass_nr())
                || !ctx.memory(|m| m.had_focus_last_frame(old.widget)))
        {
            ctx.memory_mut(|m| m.surrender_focus(old.widget));
            return Self {
                cursor: Some(old),
                ..Self::default()
            };
        }
        Self {
            scope,
            cursor: old,
            // Take the key before registering clickable widgets, but require
            // this pass's geometry and capabilities before opening anything.
            shortcut: shortcut.filter(|s| {
                scope.is_some()
                    && (*s != Shortcut::Open
                        || ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter)))
            }),
            ..Self::default()
        }
    }

    pub(super) fn opening_menu(&self) -> bool {
        self.menu
            .as_ref()
            .is_some_and(|m| m.ticket.phase == Phase::AwaitFocus)
    }

    pub(super) fn menu_button(
        &mut self,
        ui: &mut Ui,
        popup: Id,
        label: &str,
        p: &super::Palette,
    ) -> egui::Response {
        let Some(menu) = self
            .menu
            .as_mut()
            .filter(|m| m.ticket.origin.widget.with("menu") == popup)
        else {
            return super::menu_response(ui, label, p);
        };
        // A capability disappearing must not silently move focus to the
        // next menu item in the same positional slot.
        let id = popup.with(("keyboard-action", label));
        let response = super::menu_button(ui, label, p, Some(id));
        if response.enabled()
            && ui.is_rect_visible(response.rect)
            && ui.clip_rect().contains_rect(response.rect)
        {
            menu.first.get_or_insert(id);
            menu.had_focus |= ui.memory(|m| m.had_focus_last_frame(id));
            menu.has_focus |= response.has_focus();
        }
        response
    }

    pub(super) fn cancel_menu(&mut self, ui: &Ui, popup: Id) {
        let Some(menu) = self.menu.as_mut() else {
            return;
        };
        // egui clears ordinary focus at the start of an Escape pass. Its
        // previous owner must be an actual button in this exact menu.
        if self.shortcut == Some(Shortcut::Cancel)
            && menu.ticket.origin.widget.with("menu") == popup
            && menu.had_focus
            && self
                .visible
                .contains(&(menu.ticket.origin.widget, menu.ticket.origin.rect))
            && ui.memory(|m| m.is_popup_open(popup) && m.focused().is_none())
            && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            ui.memory_mut(|m| m.close_popup());
            menu.cancelled = true;
        }
    }

    // Called only on actual menu widgets. Polls, locations and other-device
    // history never create one. Navigation never invents an available action.
    pub(super) fn register(
        &mut self,
        ui: &Ui,
        widget: Id,
        rect: Rect,
        row: &super::Message,
        menu: &DurableActionMenu,
    ) -> bool {
        let owned = self.cursor.is_some_and(|c| c.widget == widget);
        if self.scope.is_none()
            || !(owned || matches!(self.shortcut, Some(Shortcut::Step(_))))
            || row.revoked_on_whatsapp
            || !ui.is_enabled()
            || !ui.clip_rect().contains_rect(rect)
            || !menu.linked_chat
            || !menu.has_linked_action()
        {
            return owned;
        }
        self.visible.push((widget, rect));
        if self.menu.is_none()
            && self.shortcut == Some(Shortcut::Open)
            && self
                .cursor
                .is_some_and(|c| c.widget == widget && c.rect == rect)
        {
            self.open = Some(menu.snapshot(row.id, widget.with("menu")));
        }
        owned
    }

    pub(super) fn finish(
        mut self,
        ui: &Ui,
        viewport: Rect,
        stationary: bool,
        obstacle: Option<Rect>,
    ) {
        let ctx = ui.ctx();
        if self.cursor.is_none() && !matches!(self.shortcut, Some(Shortcut::Step(_))) {
            return;
        }
        let release = || {
            if let Some(old) = self.cursor {
                ctx.memory_mut(|m| m.surrender_focus(old.widget));
            }
        };
        self.visible.retain(|(_, target)| {
            viewport.contains_rect(*target) && obstacle.is_none_or(|rect| !rect.intersects(*target))
        });
        if let Some(menu) = self.menu {
            let origin = menu.ticket.origin;
            if stationary
                && window_ready(ctx)
                && self.visible.contains(&(origin.widget, origin.rect))
            {
                menu.finish(ctx);
            }
            return;
        }
        let Some(scope) = self.scope.filter(|_| stationary && available(ctx)) else {
            release();
            return;
        };
        let current = self.cursor.and_then(|old| {
            self.visible
                .iter()
                .position(|(widget, _)| *widget == old.widget)
                .filter(|_| ctx.memory(|m| m.has_focus(old.widget)))
        });
        if self.visible.is_empty() || (self.cursor.is_some() && current.is_none()) {
            release();
            return;
        }
        let n = self.visible.len();
        let index = match (self.shortcut, self.open) {
            (Some(Shortcut::Step(modifiers)), _)
                if ctx.input_mut(|input| input.consume_key(modifiers, Key::F6)) =>
            {
                let next = if modifiers.shift {
                    current.map_or(n - 1, |i| (i + n - 1) % n)
                } else {
                    current.map_or(0, |i| (i + 1) % n)
                };
                ctx.memory_mut(|m| m.request_focus(self.visible[next].0));
                ctx.request_repaint();
                next
            }
            (Some(Shortcut::Open), Some(snapshot)) => {
                // The popup renders next pass. The triggering key is gone
                // and the underlying button no longer owns keyboard focus.
                release();
                let Some(mut origin) = self.cursor else {
                    return;
                };
                origin.pass = ctx.cumulative_pass_nr();
                let slot = message_menu_id(ctx);
                let handoff = key(ctx).with("popup");
                ctx.data_mut(|d| {
                    d.insert_temp(slot, snapshot);
                    d.insert_temp(
                        handoff,
                        Ticket {
                            origin,
                            phase: Phase::AwaitFocus,
                        },
                    );
                });
                ctx.memory_mut(|m| m.open_popup(snapshot.popup));
                ctx.request_repaint();
                return;
            }
            _ => match current {
                Some(i) => i,
                None => return,
            },
        };
        let (widget, rect) = self.visible[index];
        let cursor = Cursor {
            scope,
            pass: ctx.cumulative_pass_nr(),
            widget,
            rect,
        };
        let slot = key(ctx);
        ctx.data_mut(|d| d.insert_temp(slot, cursor));
    }
}

impl DurableActionMenu {
    fn has_linked_action(&self) -> bool {
        self.linked_download
            || self.linked_preview
            || self.linked_reply
            || self.linked_star
            || self.linked_react
            || self.linked_pin
            || self.linked_group_sender
            || self.linked_reaction_details
            || self.linked_read_receipt
            || self.linked_delete_for_me
            || self.linked_own != (false, false)
            || self.linked_own_forward
            || self.linked_own_copy
            || self.linked_group_receipts
    }
}
