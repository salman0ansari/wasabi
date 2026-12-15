//! Exact stored-message metadata for an owned offline Workspace. The
//! inspector does not own the timeline, load a body, or write anything.

use std::{num::NonZeroU64, time::Duration};

use eframe::egui::{self, Context, Event, Id, Key, Modifiers, PointerButton};
use wasabi_backend::{
    ConversationId, MessageId,
    application::{LocalApplication, Ticket},
    local_message_info::{LocalMessageContent, LocalMessageInfo, LocalMessageState},
};

use super::DurableText;
use crate::{model::Model, shell, timeline};

pub(crate) const ACTION: &str = "Local message info…";
const UNAVAILABLE: &str = "Message info isn't available for this local row.";
const FOOTER: &str = "Only in this Workspace. No delivery or read receipts are verified here.";
const POLL: Duration = Duration::from_millis(25);

/// The only supported pane is an ordinary, settled Inbox All latest view
/// for an explicitly owned Workspace. Returning to it after a pane/owner/
/// selection change creates a new visit, even if IDs are numerically equal.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct Scope {
    window: NonZeroU64,
    actor: u128,
    selection: u64,
    chat: ConversationId,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Visit {
    scope: Scope,
    generation: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Target {
    visit: Visit,
    message: MessageId,
}

enum State {
    Reading(Ticket<LocalMessageInfo>),
    Ready(LocalMessageInfo),
    Unavailable,
}

#[derive(Clone, Copy)]
struct Bookmark {
    visit: Visit,
    focus: Id,
}

struct Panel {
    target: Target,
    state: State,
    opener_focus: Option<Id>,
    done: Option<Id>,
    armed: bool,
    focus_pending: bool,
}

#[derive(Default)]
pub(super) struct Inspector {
    generation: u64,
    visit: Option<Visit>,
    panel: Option<Panel>,
    retired: Option<Ticket<LocalMessageInfo>>,
    restore: Option<Bookmark>,
}

impl Inspector {
    fn open(&self) -> bool {
        self.panel.is_some()
    }

    fn available(&self) -> bool {
        !self.open() && self.retired.is_none()
    }

    fn synchronize(&mut self, ctx: &Context, scope: Option<Scope>) -> Option<Visit> {
        if scope != self.visit.map(|visit| visit.scope) {
            self.dismiss(ctx, false);
            self.restore = None;
            self.visit = None;
            if let Some(scope) = scope
                && let Some(generation) = self.generation.checked_add(1)
            {
                self.generation = generation;
                self.visit = Some(Visit { scope, generation });
            }
        }
        self.visit
    }

    fn begin(&mut self, app: &LocalApplication, ctx: &Context, target: Target) -> bool {
        if self.visit != Some(target.visit) || !self.available() || target.message <= 0 {
            return false;
        }
        let state = app
            .local_message_info(target.visit.scope.chat, target.message)
            .map_or(State::Unavailable, State::Reading);
        let draft_id = Id::new(("draft", target.visit.scope.chat as u64));
        let opener_focus = ctx
            .memory(|memory| memory.focused())
            .filter(|focus| *focus == draft_id);
        self.panel = Some(Panel {
            target,
            state,
            opener_focus,
            done: None,
            armed: false,
            focus_pending: true,
        });
        ctx.memory_mut(|memory| memory.close_popup());
        ctx.request_repaint();
        true
    }

    fn dismiss(&mut self, ctx: &Context, explicit: bool) {
        let Some(panel) = self.panel.take() else {
            return;
        };
        if let State::Reading(ticket) = panel.state {
            debug_assert!(self.retired.is_none());
            self.retired = Some(ticket);
        }
        if let Some(id) = panel.done {
            ctx.memory_mut(|memory| memory.surrender_focus(id));
        }
        self.restore = if explicit {
            panel.opener_focus.map(|focus| Bookmark {
                visit: panel.target.visit,
                focus,
            })
        } else {
            None
        };
        ctx.request_repaint();
    }

    fn drain(&mut self, ctx: &Context) {
        if let Some(retired) = &self.retired {
            if retired.poll().is_some() {
                self.retired = None;
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(POLL);
            }
        }
    }

    fn show(&mut self, ctx: &Context, palette: shell::Palette) {
        ctx.input_mut(|input| {
            input.events.retain(|event| {
                !matches!(
                    event,
                    Event::Key {
                        key: Key::Enter | Key::Space,
                        pressed: true,
                        repeat: true,
                        ..
                    }
                )
            })
        });
        // Cover owns Escape before adopting a ready worker reply. Closing
        // cannot also activate any underlying row or control this frame.
        if ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
            self.dismiss(ctx, true);
            return;
        }
        let Some(panel) = &mut self.panel else {
            return;
        };
        if let State::Reading(ticket) = &panel.state {
            if let Some(result) = ticket.poll() {
                panel.state = match result {
                    Ok(info) if matches_target(&info, panel.target) => State::Ready(info),
                    _ => State::Unavailable,
                };
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(POLL);
            }
        }
        let (fresh, neutral) = activation(ctx);
        let id = Id::new(("local-message-info", panel.target));
        let mut close = false;
        let arm = !panel.armed && neutral;
        let focus_done = panel.armed && panel.focus_pending && neutral;
        egui::Modal::new(id).show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 52.).clamp(260., 378.));
            ui.horizontal(|ui| {
                ui.heading("Local message info");
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let done = ui.add_enabled(panel.armed, egui::Button::new("Done"));
                    panel.done = Some(done.id);
                    if focus_done {
                        done.request_focus();
                        panel.focus_pending = false;
                    }
                    close = done.clicked_by(PointerButton::Primary)
                        || (fresh && done.clicked() && done.has_focus() && !done.gained_focus());
                });
            });
            if close {
                return;
            }
            ui.separator();
            match &panel.state {
                State::Reading(_) => {
                    ui.spinner();
                    ui.label("Reading stored message info…");
                }
                State::Ready(info) => show_facts(ui, info, palette),
                State::Unavailable => {
                    ui.label(UNAVAILABLE);
                }
            }
            ui.add_space(8.);
            ui.weak(FOOTER);
        });
        if close {
            self.dismiss(ctx, true);
        } else if arm {
            panel.armed = true;
            // Acquire real focus on the next enabled, neutral frame, not
            // while the initial read-only button is still disabled.
            ctx.request_repaint();
        }
    }

    fn restore_focus(&mut self, ctx: &Context, visit: Option<Visit>) {
        if self.open() {
            return;
        }
        let Some(bookmark) = self.restore.take() else {
            return;
        };
        if visit == Some(bookmark.visit) && !ctx.memory(|memory| memory.any_popup_open()) {
            ctx.memory_mut(|memory| {
                if memory.focused().is_none() {
                    memory.request_focus(bookmark.focus);
                }
            });
        }
    }
}

fn matches_target(info: &LocalMessageInfo, target: Target) -> bool {
    info.conversation == target.visit.scope.chat && info.message == target.message
}

fn activation(ctx: &Context) -> (bool, bool) {
    ctx.input(|input| {
        let fresh = !input.key_pressed(Key::Tab)
            && !input.events.iter().any(|event| matches!(event, Event::Ime(_)))
            && input.events.iter().any(|event| {
            matches!(
                event,
                Event::Key { key: Key::Enter | Key::Space, pressed: true, repeat: false, modifiers, .. }
                    if modifiers.matches_exact(Modifiers::NONE)
            )
        });
        let neutral = !input.key_pressed(Key::Tab)
            && !input.key_down(Key::Enter) && !input.key_down(Key::Space)
            && !input.pointer.primary_down() && !input.pointer.secondary_down()
            && !input.events.iter().any(|event| matches!(event,
                Event::Key { key: Key::Enter | Key::Space, .. }
                | Event::PointerButton { button: PointerButton::Primary | PointerButton::Secondary, .. }
                | Event::Ime(_)
            ));
        (fresh, neutral)
    })
}

fn state_label(state: LocalMessageState) -> &'static str {
    match state {
        LocalMessageState::IncomingSaved => "Incoming · Recorded locally",
        LocalMessageState::OutgoingQueuedBeforeFirstClaim => "Outgoing · Queued locally",
        LocalMessageState::OutgoingCanceledLocally => "Outgoing · Canceled locally",
        LocalMessageState::OutgoingSaved => "Outgoing · Stored locally",
    }
}

fn message_time(ms: i64) -> String {
    if ms < 0 {
        return "Time unavailable".to_owned();
    }
    jiff::Timestamp::from_millisecond(ms)
        .map_or_else(|_| "Time unavailable".to_owned(), |time| time.to_string())
}

fn show_facts(ui: &mut egui::Ui, info: &LocalMessageInfo, palette: shell::Palette) {
    ui.weak("Message time (UTC)");
    ui.label(message_time(info.created_ms));
    ui.label(egui::RichText::new(state_label(info.state)).color(palette.ink));
    match info.content {
        LocalMessageContent::Text => {
            ui.label("Text");
        }
        LocalMessageContent::PngReference { byte_size } => {
            ui.label(format!("PNG reference · {byte_size} bytes"));
        }
    }
    if info.edited_locally {
        ui.label("Edited locally");
    }
    if info.forwarded_locally {
        ui.label("Forwarded locally");
    }
    if info.has_quote {
        ui.label("Quotes a saved local message");
    }
}

impl DurableText {
    pub(crate) fn message_info_open(&self) -> bool {
        self.message_info.open()
    }

    fn message_info_scope(&self, ctx: &Context, model: &Model, visible: bool) -> Option<Scope> {
        let chat = model.active_id()?;
        let selection = shell::selection_generation(ctx);
        if !visible
            || !self.is_workspace()
            || self.broken
            || !crate::inbox::ordinary_all_route(ctx)
            || !self.archive_contains(chat, false)
            || !model.query.trim().is_empty()
            || model.jump_to.is_some()
            || self.context_chat(chat).is_some()
            || self.history_pending(chat)
            || !self.workspace_pin_reading_settled(chat, selection)
            || timeline::find_open(ctx, chat)
            || ctx.input(|input| input.viewport().close_requested())
            || self.image_dialog_open()
            || self.group_dialog_open()
            || self.new_chat_dialog_open()
            || self.message_stars_open()
            || self.forward_dialog_open()
            || self.workspace_forward_batch_open()
            || self.queued_mutation_open()
            || self.rename_dialog_open()
            || self.local_reaction_open()
            || self.workspace_pin_set_open()
            || timeline::dialog_open(ctx)
            || crate::command_palette::is_open(ctx)
        {
            return None;
        }
        Some(Scope {
            window: NonZeroU64::new(shell::view_session_id(ctx))?,
            actor: self.reading_scope_nonce(),
            selection,
            chat: ConversationId::try_from(chat).ok()?,
        })
    }

    pub(crate) fn prune_message_info(&mut self, ctx: &Context, model: &Model, visible: bool) {
        let scope = self.message_info_scope(ctx, model, visible);
        self.message_info.synchronize(ctx, scope);
        if let Some(panel) = &self.message_info.panel
            && !self.exact_message_info_row(model, panel.target)
        {
            self.message_info.dismiss(ctx, false);
        }
        self.message_info.drain(ctx);
    }

    pub(crate) fn prepare_message_info_menu(
        &mut self,
        ctx: &Context,
        model: &Model,
        visible: bool,
    ) -> Option<Visit> {
        self.prune_message_info(ctx, model, visible);
        self.message_info
            .visit
            .filter(|_| self.message_info.available())
    }

    pub(crate) fn message_info_target(&self, visit: Visit, chat: u64, id: u64) -> Option<Target> {
        if u64::try_from(visit.scope.chat).ok() != Some(chat)
            || self.displayed_delivery(id).is_none()
        {
            return None;
        }
        let message = MessageId::try_from(id).ok()?;
        (message > 0).then_some(Target { visit, message })
    }

    fn exact_message_info_row(&self, model: &Model, target: Target) -> bool {
        model.active_chat().is_some_and(|chat| {
            chat.messages
                .iter()
                .any(|row| self.message_info_target(target.visit, chat.id, row.id) == Some(target))
        })
    }

    pub(crate) fn begin_message_info(
        &mut self,
        ctx: &Context,
        model: &Model,
        visible: bool,
        target: Target,
    ) {
        self.prune_message_info(ctx, model, visible);
        if self.exact_message_info_row(model, target) {
            self.message_info.begin(&self.app, ctx, target);
        }
    }

    pub(crate) fn show_message_info_cover(&mut self, ctx: &Context, palette: shell::Palette) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(palette.canvas))
            .show(ctx, |_| {});
        self.message_info.show(ctx, palette);
    }

    pub(crate) fn finish_message_info_focus(
        &mut self,
        ctx: &Context,
        model: &Model,
        visible: bool,
    ) {
        let scope = self.message_info_scope(ctx, model, visible);
        let live = self
            .message_info
            .visit
            .filter(|visit| Some(visit.scope) == scope);
        self.message_info.restore_focus(ctx, live);
    }

    #[cfg(test)]
    pub(crate) fn wait_for_workspace_message_info_for_test(&self, chat: i64, row: i64) {
        self.app
            .local_message_info(chat, row)
            .unwrap()
            .wait()
            .unwrap();
    }
}

#[cfg(test)]
mod tests;
