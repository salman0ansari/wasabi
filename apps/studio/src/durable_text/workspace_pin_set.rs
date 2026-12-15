//! Mutation-only editor for one Workspace-local message pin. Opening the
//! editor, rechecking and closing never queue a write or a navigation.

use std::{cmp::Ordering, time::Duration};

use eframe::egui::{self, Context, Event, Id, Key, Modifiers, PointerButton, Response};
use wasabi_backend::{
    MessageContext, MessageId,
    application::{LocalApplication, Ticket},
    workspace_message_pins::{
        PinTarget, SetWorkspacePinOutcome, WorkspacePinSnapshot, WorkspacePinVersion,
    },
};

use super::workspace_message_pin::PinVisit;

const POLL: Duration = Duration::from_millis(25);
const PREVIEW_BYTES: usize = 384;
pub(crate) const ACTION: &str = "Pin local message…";

#[derive(Clone, Copy)]
pub(crate) enum PinRequest {
    Set(MessageId),
    // Do not interpret an old Remove click as permission to clear the
    // replacement. The fresh snapshot must match this exact displayed pin.
    Clear(WorkspacePinVersion),
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Target {
    visit: PinVisit,
    message: MessageId,
}

impl PinRequest {
    fn desired(self) -> Option<MessageId> {
        match self {
            Self::Set(id) => Some(id),
            Self::Clear(_) => None,
        }
    }
}

#[derive(Clone, Copy)]
enum Reason {
    Applied,
    Unchanged,
    Stale,
    Unknown,
}

#[derive(Clone, Copy)]
struct Check {
    reason: Reason,
    floor: WorkspacePinVersion,
}

enum State {
    Reading(Ticket<WorkspacePinSnapshot>),
    ReadingText {
        pin: WorkspacePinSnapshot,
        ticket: Ticket<MessageContext>,
    },
    Review {
        pin: WorkspacePinSnapshot,
        candidate: Option<String>,
    },
    Saving(WorkspacePinVersion, Ticket<SetWorkspacePinOutcome>),
    Check(Check),
    Checking(Check, Ticket<WorkspacePinSnapshot>),
    Written(Check, bool),
    CloseNotice(&'static str),
}

struct Session {
    visit: PinVisit,
    widget: Id,
    request: PinRequest,
    state: State,
    armed: bool,
    keyboard_owned: bool,
    notice: Option<&'static str>,
}

impl Session {
    fn enter(&mut self, state: State) {
        self.state = state;
        self.armed = false;
        self.keyboard_owned = false;
        self.notice = None;
    }
}

enum Retired {
    Pin(Ticket<WorkspacePinSnapshot>),
    Text(Ticket<MessageContext>),
    Write(Ticket<SetWorkspacePinOutcome>),
}

impl Retired {
    fn complete(&self) -> bool {
        match self {
            Self::Pin(ticket) => ticket.poll().is_some(),
            Self::Text(ticket) => ticket.poll().is_some(),
            Self::Write(ticket) => ticket.poll().is_some(),
        }
    }
}

#[derive(Default)]
pub(super) struct WorkspacePinEditor {
    epoch: u64,
    active: Option<Session>,
    retired: Option<Retired>,
    invalidation: Option<PinVisit>,
}

impl WorkspacePinEditor {
    pub(super) fn is_open(&self) -> bool {
        self.active.is_some()
    }

    pub(super) fn can_open(&self) -> bool {
        self.active.is_none() && self.retired.is_none()
    }

    pub(super) fn desired_row(&self) -> Option<MessageId> {
        self.active
            .as_ref()
            .and_then(|session| session.request.desired())
    }

    pub(super) fn begin(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        current: Option<PinVisit>,
        request: PinRequest,
    ) -> bool {
        let (Some(visit), Some(epoch)) = (current, self.epoch.checked_add(1)) else {
            return false;
        };
        if !self.can_open() || visit.chat <= 0 || request.desired().is_some_and(|id| id <= 0) {
            return false;
        }
        let state = match app.workspace_pin(visit.chat) {
            Ok(ticket) => State::Reading(ticket),
            Err(_) => {
                State::CloseNotice("Couldn't start reading the local pin. No change was made.")
            }
        };
        self.epoch = epoch;
        self.active = Some(Session {
            visit,
            widget: Id::new(("workspace-message-pin-editor", visit, epoch)),
            request,
            state,
            armed: false,
            keyboard_owned: false,
            notice: None,
        });
        ctx.memory_mut(|memory| memory.close_popup());
        ctx.request_repaint();
        true
    }

    fn dismiss(&mut self) {
        let Some(session) = self.active.take() else {
            return;
        };
        let retired = match session.state {
            State::Reading(ticket) | State::Checking(_, ticket) => Some(Retired::Pin(ticket)),
            State::ReadingText { ticket, .. } => Some(Retired::Text(ticket)),
            State::Saving(_, ticket) => Some(Retired::Write(ticket)),
            _ => None,
        };
        if retired.is_some() {
            debug_assert!(self.retired.is_none());
            self.retired = retired;
        }
    }

    pub(super) fn retain_owner(&mut self, ctx: &Context, current: Option<PinVisit>) {
        if self
            .active
            .as_ref()
            .is_some_and(|session| Some(session.visit) != current)
        {
            self.dismiss();
            ctx.request_repaint();
        }
    }

    /// Emit only after admission, even if visual ownership is lost. The
    /// banner owner uses this to retire stale reads, then enqueue a fresh
    /// same-actor read behind the accepted command. No optimistic label.
    pub(super) fn take_invalidation(&mut self) -> Option<PinVisit> {
        self.invalidation.take()
    }

    pub(super) fn poll(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        current: Option<PinVisit>,
    ) {
        self.retain_owner(ctx, current);
        if let Some(ticket) = &self.retired {
            if ticket.complete() {
                self.retired = None;
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(POLL);
            }
        }
        let Some(session) = &mut self.active else {
            return;
        };
        let next = match &session.state {
            State::Reading(ticket) => match ticket.poll() {
                Some(Ok(pin)) => match session.request {
                    PinRequest::Set(id) if pin.state.target == PinTarget::Saved(id) => {
                        State::CloseNotice("This exact message is already pinned locally.")
                    }
                    PinRequest::Set(id) => match app.context_around(session.visit.chat, id, 0) {
                        Ok(ticket) => State::ReadingText { pin, ticket },
                        Err(_) => State::CloseNotice(
                            "Couldn't read the exact saved text. No change was made.",
                        ),
                    },
                    PinRequest::Clear(expected)
                        if pin.state.version.compare(expected) == Some(Ordering::Equal)
                            && pin.state.target != PinTarget::None =>
                    {
                        State::Review {
                            pin,
                            candidate: None,
                        }
                    }
                    PinRequest::Clear(_) => State::CloseNotice(
                        "The displayed pin has changed. Open the current banner before removing it.",
                    ),
                },
                Some(Err(_)) => {
                    State::CloseNotice("Couldn't verify the local pin. No change was made.")
                }
                None => {
                    ctx.request_repaint_after(POLL);
                    return;
                }
            },
            State::ReadingText { pin, ticket } => match ticket.poll() {
                Some(Ok(context)) => match session
                    .request
                    .desired()
                    .and_then(|id| exact_preview(&context, session.visit.chat, id))
                {
                    Some(candidate) => State::Review {
                        pin: WorkspacePinSnapshot {
                            state: pin.state,
                            summary: pin.summary.clone(),
                        },
                        candidate: Some(candidate),
                    },
                    None => State::CloseNotice(
                        "This exact message is not saved plain text here. No change was made.",
                    ),
                },
                Some(Err(_)) => {
                    State::CloseNotice("The saved message is unavailable. No change was made.")
                }
                None => {
                    ctx.request_repaint_after(POLL);
                    return;
                }
            },
            State::Saving(expected, ticket) => match ticket.poll() {
                Some(Ok(SetWorkspacePinOutcome::Applied(state))) => {
                    let check = confirmed_check(*expected, state.version, Reason::Applied);
                    Session::check_saved_pin(app, session.visit, check)
                }
                Some(Ok(SetWorkspacePinOutcome::Unchanged(state))) => {
                    let check = confirmed_check(*expected, state.version, Reason::Unchanged);
                    Session::check_saved_pin(app, session.visit, check)
                }
                Some(Ok(SetWorkspacePinOutcome::Stale(state))) => {
                    State::Check(confirmed_check(*expected, state.version, Reason::Stale))
                }
                Some(Err(_)) => State::Check(Check {
                    reason: Reason::Unknown,
                    floor: *expected,
                }),
                None => {
                    ctx.request_repaint_after(POLL);
                    return;
                }
            },
            State::Checking(check, ticket) => match ticket.poll() {
                Some(Ok(pin)) if advances(pin.state.version, check.floor) => {
                    let wanted = session
                        .request
                        .desired()
                        .map_or(PinTarget::None, PinTarget::Saved);
                    State::Written(*check, pin.state.target == wanted)
                }
                Some(Ok(_)) => State::CloseNotice(
                    "This read did not match the original local chat and pin revision. Nothing was retried.",
                ),
                Some(Err(_)) => State::Check(*check),
                None => {
                    ctx.request_repaint_after(POLL);
                    return;
                }
            },
            _ => return,
        };
        session.enter(next);
        ctx.request_repaint();
    }

    pub(super) fn show(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        current: Option<PinVisit>,
    ) {
        self.retain_owner(ctx, current);
        let Some(session) = &mut self.active else {
            return;
        };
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
        let tab = ctx.input(|input| input.key_pressed(Key::Tab));
        session.keyboard_owned |= tab;
        let fresh = session.keyboard_owned && !tab && ctx.input(|input| {
            !input.events.iter().any(|event| matches!(event, Event::Ime(_)))
                && input.events.iter().any(|event| matches!(
                    event,
                    Event::Key { key: Key::Enter | Key::Space, pressed: true, repeat: false, modifiers, .. }
                        if modifiers.matches_exact(Modifiers::NONE)
                ))
        });
        let neutral = ctx.input(|input| {
            !input.key_down(Key::Enter)
                && !input.key_down(Key::Space)
                && !input.pointer.primary_down()
                && !input.pointer.secondary_down()
                && !input.events.iter().any(|event| {
                    matches!(
                        event,
                        Event::Key {
                            key: Key::Enter | Key::Space,
                            ..
                        } | Event::PointerButton {
                            button: PointerButton::Primary | PointerButton::Secondary,
                            ..
                        } | Event::Ime(_)
                    )
                })
        });
        let mut intent = None;
        let modal = egui::Modal::new(session.widget).show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 44.).clamp(260., 385.));
            ui.heading("Review local message pin");
            ui.weak("Only in this Workspace. Nothing is sent.");
            let mut action = None;
            match &session.state {
                State::Reading(_) | State::ReadingText { .. } => {
                    ui.spinner();
                    ui.label("Reading the current pin and exact saved text…");
                }
                State::Review { pin, candidate } => {
                    match (candidate, pin.state.target) {
                        (Some(_), PinTarget::None) => ui.label("Pin this exact saved message?"),
                        (Some(_), _) => ui.label("Replace the current local pin with this exact message?"),
                        (None, PinTarget::Unavailable) => ui.label("Remove the unavailable local pin? The history stays unchanged."),
                        (None, _) => ui.label("Remove this local pin? The message stays in history."),
                    };
                    match pin.state.target {
                        PinTarget::Saved(_) => {
                            ui.weak("Current pin");
                            ui.label(pin.summary.as_deref().unwrap_or("Saved message (no preview)"));
                        }
                        PinTarget::Unavailable => { ui.weak("Current pinned message is unavailable."); }
                        PinTarget::None => {}
                    }
                    if let Some(preview) = candidate {
                        ui.weak("Selected saved text");
                        ui.label(preview);
                    }
                    action = Some(("confirm-pin-change", "Confirm pin change", Intent::Save));
                }
                State::Saving(..) => {
                    ui.spinner();
                    ui.label("Saving locally. Closing won't stop an accepted change.");
                }
                State::Check(check) => {
                    ui.label(match check.reason {
                        Reason::Stale => "The pin changed after review. The old confirmation was not applied.",
                        _ => "Couldn't verify the outcome. Nothing was retried.",
                    });
                    action = Some(("check-local-pin", "Check saved pin", Intent::Check));
                }
                State::Checking(..) => {
                    ui.spinner();
                    ui.label("Checking the saved pin without changing it…");
                }
                State::Written(check, matches) => {
                    ui.label(match (check.reason, *matches) {
                        (Reason::Applied, true) => "Local pin updated.",
                        (Reason::Unchanged, true) => "No local pin change was needed.",
                        (Reason::Stale, _) => "The current local pin was checked. Start a new review to make any change.",
                        (Reason::Unknown, true) => "The current pin matches the request; the earlier acknowledgement was not verified.",
                        (_, false) => "The current local pin is different. Nothing was retried.",
                    });
                }
                State::CloseNotice(note) => { ui.label(*note); }
            }
            if let Some(note) = session.notice { ui.weak(note); }
            ui.horizontal(|ui| {
                if let Some((salt, label, candidate)) = action {
                    let button = ui.push_id(salt, |ui| {
                        ui.add_enabled(session.armed, egui::Button::new(label))
                    }).inner;
                    if activated(button, fresh) {
                        intent = Some(candidate);
                    }
                }
                let close = match session.state {
                    State::Written(..) | State::CloseNotice(_) => "Done",
                    State::Saving(..) | State::Checking(..) | State::Check(_) => "Close",
                    _ => "Cancel",
                };
                if activated(ui.button(close), fresh) {
                    intent = Some(Intent::Close);
                }
            });
        });
        if modal.is_top_modal
            && !modal.any_popup_open
            && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
        {
            intent = Some(Intent::Close);
        }
        match intent {
            Some(Intent::Close) => self.dismiss(),
            Some(Intent::Check) => {
                if let State::Check(check) = session.state {
                    session.enter(Session::check_saved_pin(app, session.visit, check));
                }
            }
            Some(Intent::Save) => {
                if let State::Review { pin, .. } = &session.state {
                    let expected = pin.state.version;
                    match app.set_workspace_pin(expected, session.request.desired()) {
                        Ok(ticket) => {
                            self.invalidation = Some(session.visit);
                            session.enter(State::Saving(expected, ticket));
                        }
                        Err(_) => {
                            session.armed = false;
                            session.notice =
                                Some("No change was accepted. Review again before confirming.");
                        }
                    }
                }
            }
            None if !session.armed && neutral => session.armed = true,
            None => return,
        }
        ctx.request_repaint();
    }
}

impl Session {
    fn check_saved_pin(app: &LocalApplication, visit: PinVisit, check: Check) -> State {
        match app.workspace_pin(visit.chat) {
            Ok(ticket) => State::Checking(check, ticket),
            Err(_) => State::Check(check),
        }
    }
}

enum Intent {
    Save,
    Check,
    Close,
}

fn activated(response: Response, fresh: bool) -> bool {
    response.clicked_by(PointerButton::Primary)
        || (fresh && response.clicked() && response.has_focus() && !response.gained_focus())
}

fn advances(next: WorkspacePinVersion, previous: WorkspacePinVersion) -> bool {
    matches!(
        next.compare(previous),
        Some(Ordering::Equal | Ordering::Greater)
    )
}

fn confirmed_check(
    expected: WorkspacePinVersion,
    observed: WorkspacePinVersion,
    reason: Reason,
) -> Check {
    if advances(observed, expected) {
        Check {
            reason,
            floor: observed,
        }
    } else {
        Check {
            reason: Reason::Unknown,
            floor: expected,
        }
    }
}

fn exact_preview(context: &MessageContext, chat: i64, id: MessageId) -> Option<String> {
    let [row] = context.rows.as_slice() else {
        return None;
    };
    if context.anchor != id || row.id != id || row.conversation != chat || row.image.is_some() {
        return None;
    }
    let mut result = String::with_capacity(PREVIEW_BYTES);
    for ch in row.body.trim().chars() {
        let ch = if ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}') {
            ' '
        } else {
            ch
        };
        if result.len() + ch.len_utf8() > PREVIEW_BYTES - '…'.len_utf8() {
            result.push('…');
            break;
        }
        result.push(ch);
    }
    if result.trim().is_empty() {
        Some("Saved text (no visible preview)".into())
    } else {
        Some(result)
    }
}

impl super::DurableText {
    pub(crate) fn workspace_pin_set_open(&self) -> bool {
        self.workspace_pin_editor.is_open()
    }

    pub(crate) fn workspace_pin_set_can_open(&self) -> bool {
        self.workspace_pin_editor.can_open()
    }

    fn exact_pin_row(&self, chat: u64, row: &crate::model::Message) -> Option<MessageId> {
        if !self.is_workspace()
            || !self.local_chat_is_loaded(chat)
            || self.displayed_delivery(row.id).is_none()
            || self.is_image(row.id)
        {
            return None;
        }
        MessageId::try_from(row.id).ok().filter(|&id| id > 0)
    }

    pub(crate) fn workspace_pin_target(
        &self,
        visit: PinVisit,
        chat: u64,
        row: &crate::model::Message,
    ) -> Option<Target> {
        if u64::try_from(visit.chat).ok() != Some(chat) {
            return None;
        }
        Some(Target {
            visit,
            message: self.exact_pin_row(chat, row)?,
        })
    }

    fn pin_editor_visit(
        &self,
        ctx: &Context,
        model: &crate::model::Model,
        ordinary_visible: bool,
        desired: Option<MessageId>,
    ) -> Option<PinVisit> {
        let visit = self.workspace_pin_menu_visit(ctx, model, ordinary_visible)?;
        if let Some(id) = desired
            && !model.active_chat().is_some_and(|chat| {
                chat.messages
                    .iter()
                    .any(|row| self.exact_pin_row(chat.id, row) == Some(id))
            })
        {
            return None;
        }
        Some(visit)
    }

    pub(crate) fn begin_workspace_pin_set(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        ordinary_visible: bool,
        request: PinRequest,
    ) {
        let visit = self.pin_editor_visit(ctx, model, ordinary_visible, request.desired());
        self.workspace_pin_editor
            .begin(&self.app, ctx, visit, request);
    }

    pub(crate) fn begin_workspace_pin_from_timeline(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        ordinary_visible: bool,
        target: Target,
    ) {
        if self.workspace_pin_menu_visit(ctx, model, ordinary_visible) == Some(target.visit) {
            self.begin_workspace_pin_set(
                ctx,
                model,
                ordinary_visible,
                PinRequest::Set(target.message),
            );
        }
    }

    pub(crate) fn prune_workspace_pin_set(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        ordinary_visible: bool,
    ) {
        let visit = self.pin_editor_visit(
            ctx,
            model,
            ordinary_visible,
            self.workspace_pin_editor.desired_row(),
        );
        self.workspace_pin_editor.retain_owner(ctx, visit);
    }

    pub(crate) fn show_workspace_pin_set(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        ordinary_visible: bool,
    ) {
        let visit = self.pin_editor_visit(
            ctx,
            model,
            ordinary_visible,
            self.workspace_pin_editor.desired_row(),
        );
        self.workspace_pin_editor.poll(&self.app, ctx, visit);
        self.workspace_pin_editor.show(&self.app, ctx, visit);
        if let Some(accepted) = self.workspace_pin_editor.take_invalidation()
            && Some(accepted) == visit
            && let Ok(chat) = u64::try_from(accepted.chat)
        {
            self.invalidate_workspace_pin(chat);
        }
    }
}

#[cfg(test)]
mod tests;
