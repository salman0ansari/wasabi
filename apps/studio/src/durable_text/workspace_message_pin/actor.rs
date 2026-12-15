use super::{
    BannerIntent, FocusBookmark, Foreground, Marker, PinSnapshot, PinState, PinTarget, PinVisit,
    ReadFailure, RevealAnswer, Stamp, WorkspaceMessagePin,
};
use crate::{
    command_palette, composer, durable_text::DurableText, inbox, model::Model, shell, timeline,
};
use eframe::egui::{Context, Event, Id, Ui};
use std::{num::NonZeroU128, time::Duration};
use wasabi_backend::{
    Error as StoreError,
    application::{Error, LocalApplication, Ticket},
    workspace_message_pins::{
        self as stored, WorkspacePinReveal, WorkspacePinSnapshot, WorkspacePinVersion,
    },
};

const POLL: Duration = Duration::from_millis(24);
pub(crate) const BANNER_HEIGHT: f32 = 33.;

#[derive(Default)]
pub(in crate::durable_text) struct WorkspacePinUi {
    state: WorkspaceMessagePin<WorkspacePinVersion>,
    scope: Option<PinVisit>,
    next_pane: u64,
    visit: Option<PinVisit>,
    press_focus: Option<FocusBookmark>,
    read: Option<(Stamp, Ticket<WorkspacePinSnapshot>)>,
    reveal: Option<(Stamp, Ticket<WorkspacePinReveal>)>,
}

fn failure(error: Error) -> ReadFailure {
    match error {
        Error::QueueFull => ReadFailure::Busy,
        _ => ReadFailure::Unavailable,
    }
}

fn marker(state: stored::WorkspacePinState) -> PinState<WorkspacePinVersion> {
    PinState {
        version: state.version,
        target: match state.target {
            stored::PinTarget::None => PinTarget::None,
            stored::PinTarget::Saved(id) => PinTarget::Saved(id),
            stored::PinTarget::Unavailable => PinTarget::Unavailable,
        },
    }
}

impl WorkspacePinUi {
    fn synchronize_scope(&mut self, scope: Option<PinVisit>) -> Option<PinVisit> {
        if self.scope != scope {
            self.scope = scope;
            self.visit = scope.and_then(|mut visit| {
                self.next_pane = self.next_pane.checked_add(1)?;
                visit.pane = self.next_pane;
                Some(visit)
            });
        }
        self.visit
    }

    fn read(&mut self, app: &LocalApplication, stamp: Stamp) {
        self.read = match app.workspace_pin(stamp.visit.chat) {
            Ok(ticket) => Some((stamp, ticket)),
            Err(error) => {
                self.state.finish_read(stamp, Err(failure(error)));
                None
            }
        };
    }

    fn tick(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        visit: Option<PinVisit>,
        foreground: Foreground,
    ) {
        if self.state.visit != visit {
            self.read = None;
            self.reveal = None;
            self.press_focus = None;
        }
        if let Some(stamp) = self.state.sync_visit(visit) {
            self.read(app, stamp);
        }
        self.state.yield_foreground(foreground);
        if foreground == Foreground::OtherOwner {
            self.reveal = None;
        }
        if let Some((stamp, answer)) = self
            .read
            .as_ref()
            .and_then(|(stamp, ticket)| ticket.poll().map(|answer| (*stamp, answer)))
        {
            self.read = None;
            match answer {
                // Scope could vanish after the verified layout read. This
                // is unsupported, not the state of a retained/invalid pin.
                Err(Error::Local(StoreError::MissingReference)) => {
                    if matches!(self.state.marker, Marker::Pending(owner, _) if owner == stamp) {
                        self.state.marker = Marker::Inactive;
                    }
                }
                answer => self.state.finish_read(
                    stamp,
                    answer
                        .map(|snapshot| PinSnapshot {
                            state: marker(snapshot.state),
                            summary: snapshot.summary,
                        })
                        .map_err(failure),
                ),
            }
        }
        if let Some((stamp, answer)) = self
            .reveal
            .as_ref()
            .and_then(|(stamp, ticket)| ticket.poll().map(|answer| (*stamp, answer)))
        {
            self.reveal = None;
            let answer = answer
                .map(|result| match result {
                    WorkspacePinReveal::Exact { state, context } => RevealAnswer::Exact {
                        state: marker(state),
                        context,
                    },
                    WorkspacePinReveal::Stale(state) => RevealAnswer::Stale(marker(state)),
                    WorkspacePinReveal::Unavailable(state) => {
                        RevealAnswer::Unavailable(marker(state))
                    }
                })
                .map_err(failure);
            self.state.finish_reveal(stamp, answer, foreground);
        }
        if self.read.is_some() || self.reveal.is_some() {
            ctx.request_repaint_after(POLL);
        }
    }
}

impl DurableText {
    fn workspace_pin_scope(&self, ctx: &Context, model: &Model, visible: bool) -> Option<PinVisit> {
        let chat = model.active_chat()?;
        if !visible
            || !self.is_workspace()
            || self.broken
            || chat.group
            || !self.local_chat_is_loaded(chat.id)
            || !self.archive_contains(chat.id, false)
            || !inbox::ordinary_all_route(ctx)
            || !model.query.trim().is_empty()
            || timeline::find_open(ctx, chat.id)
            || self
                .context_chat(chat.id)
                .is_some_and(|(_, anchor)| anchor.is_some())
            || ctx.input(|input| input.viewport().close_requested())
        {
            return None;
        }
        Some(PinVisit {
            actor_epoch: NonZeroU128::new(self.reading_scope_nonce())?,
            view_session: shell::view_session_id(ctx),
            selection: shell::selection_generation(ctx),
            chat: i64::try_from(chat.id).ok().filter(|id| *id > 0)?,
            pane: 0,
        })
    }

    pub(crate) fn workspace_pin_visit(
        &self,
        ctx: &Context,
        model: &Model,
        visible: bool,
    ) -> Option<PinVisit> {
        let scope = self.workspace_pin_scope(ctx, model, visible)?;
        (self.workspace_message_pin.scope == Some(scope))
            .then_some(self.workspace_message_pin.visit)
            .flatten()
    }

    pub(crate) fn workspace_pin_menu_visit(
        &self,
        ctx: &Context,
        model: &Model,
        visible: bool,
    ) -> Option<PinVisit> {
        let visit = self.workspace_pin_visit(ctx, model, visible)?;
        // A mutation's editor independently reads the current Store
        // snapshot. Its own accepted mutation invalidates this banner,
        // so banner loading must not take away an open editor's visit.
        (!self.pin_competing_dialog(ctx)
            && self.pin_view_settled(model, visit)
            && self.context_chat(visit.chat as u64).is_none())
        .then_some(visit)
    }

    /// Stable extent even on the first meaningful selected frame, before
    /// the next actor epoch/pane tick loads a marker. A missing marker paints
    /// nothing; its later appearance never resizes the underlying timeline.
    pub(crate) fn workspace_pin_layout(&self, ctx: &Context, model: &Model, visible: bool) -> bool {
        self.workspace_pin_scope(ctx, model, visible).is_some()
    }

    fn pin_competing_dialog(&self, ctx: &Context) -> bool {
        self.workspace_forward_batch_open()
            || self.message_info_open()
            || self.image_dialog_open()
            || self.group_dialog_open()
            || self.new_chat_dialog_open()
            || self.message_stars_open()
            || self.forward_dialog_open()
            || self.queued_mutation_open()
            || self.rename_dialog_open()
            || self.local_reaction_open()
            || timeline::dialog_open(ctx)
            || command_palette::is_open(ctx)
    }

    fn pin_has_foreign_owner(&self, ctx: &Context, visit: PinVisit) -> bool {
        self.pin_competing_dialog(ctx)
            || self.workspace_pin_set_open()
            || timeline::durable_message_menu_open(ctx, visit.chat as u64, visit.selection)
            || ctx.memory(|memory| memory.any_popup_open())
    }

    fn pin_view_settled(&self, model: &Model, visit: PinVisit) -> bool {
        model.jump_to.is_none()
            && !self.history_pending(visit.chat as u64)
            && self.workspace_pin_reading_settled(visit.chat as u64, visit.selection)
    }

    pub(crate) fn drop_workspace_pin_view(&mut self) {
        self.workspace_message_pin.synchronize_scope(None);
        let _ = self.workspace_message_pin.state.sync_visit(None);
        self.workspace_message_pin.read = None;
        self.workspace_message_pin.reveal = None;
        self.workspace_message_pin.press_focus = None;
    }

    /// Resolve before the normal frame can take a scroll/restore/jump or
    /// process a key. Nothing from this guard is consumed as an input event.
    pub(crate) fn tick_workspace_pin(
        &mut self,
        ctx: &Context,
        model: &Model,
        visible: bool,
    ) -> Option<PinVisit> {
        let scope = self.workspace_pin_scope(ctx, model, visible);
        let visit = self.workspace_message_pin.synchronize_scope(scope);
        let blocked = visit.is_none_or(|visit| {
            let already_open = self.workspace_message_pin.state.covers_chat(visit);
            self.pin_has_foreign_owner(ctx, visit)
                || (!already_open && !self.pin_view_settled(model, visit))
                || (self.workspace_message_pin.reveal.is_some() && pin_open_interrupted(ctx))
        });
        let foreground = if blocked {
            Foreground::OtherOwner
        } else {
            Foreground::Free
        };
        self.workspace_message_pin
            .tick(&self.app, ctx, visit, foreground);
        visit.filter(|visit| self.workspace_message_pin.state.covers_chat(*visit))
    }

    pub(crate) fn workspace_pin_banner(
        &mut self,
        ui: &mut Ui,
        model: &Model,
        visit: PinVisit,
        input_allowed: bool,
    ) -> Option<WorkspacePinVersion> {
        let ctx = ui.ctx();
        let foreground = if input_allowed
            && !self.pin_has_foreign_owner(ctx, visit)
            && self.pin_view_settled(model, visit)
        {
            Foreground::Free
        } else {
            Foreground::OtherOwner
        };
        let allow_remove = self.context_chat(visit.chat as u64).is_none();
        let old_focus = composer::owns_keyboard(ctx, visit.chat as u64).then_some(FocusBookmark {
            visit,
            widget: Id::new(("draft", visit.chat as u64)),
        });
        let pin = &mut self.workspace_message_pin;
        let mut reveal_pressed = false;
        let intent = pin
            .state
            .banner(ui, visit, foreground, allow_remove, &mut reveal_pressed);
        let focus = old_focus.or(pin.press_focus.take().filter(|saved| saved.visit == visit));
        // A pointer press can blur the editor before egui reports clicked
        // on release. Remember only for this button's actual owned gesture.
        if reveal_pressed && intent.is_none() {
            pin.press_focus = focus;
        }
        match intent? {
            BannerIntent::Retry(owner) => {
                if let Some(stamp) = pin.state.retry(owner, foreground) {
                    pin.read(&self.app, stamp);
                    ui.ctx().request_repaint();
                }
            }
            BannerIntent::Reveal {
                visit,
                expected_version,
                target,
            } => {
                if let Some(request) =
                    pin.state
                        .begin_reveal(visit, &expected_version, target, foreground, focus)
                {
                    match self.app.reveal_workspace_pin(request.expected_version) {
                        Ok(ticket) => pin.reveal = Some((request.stamp, ticket)),
                        Err(error) => {
                            pin.state
                                .finish_reveal(request.stamp, Err(failure(error)), foreground)
                        }
                    }
                    ui.ctx().request_repaint();
                }
            }
            BannerIntent::Remove {
                visit,
                expected_version,
            } => {
                if allow_remove
                    && pin
                        .state
                        .allows_removal(visit, &expected_version, foreground)
                {
                    return Some(expected_version);
                }
            }
        }
        None
    }

    /// A real accepted CAS or same-chat text write invalidates on the actor
    /// FIFO. From this observer there is never a retry of the mutation.
    pub(crate) fn invalidate_workspace_pin(&mut self, chat: u64) {
        let pin = &mut self.workspace_message_pin;
        if let Some(visit) = pin.state.visit.filter(|visit| visit.chat as u64 == chat)
            && let Some(stamp) = pin.state.invalidate_after_accepted_change(visit)
        {
            pin.reveal = None;
            pin.read(&self.app, stamp);
        }
    }

    pub(crate) fn paint_workspace_pin_cover(&mut self, ctx: &Context, visit: PinVisit) {
        let Some(closed) = self
            .workspace_message_pin
            .state
            .inspector(ctx, visit, Foreground::Free)
        else {
            return;
        };
        if let Some(bookmark) = closed
            .restore_focus
            .filter(|bookmark| bookmark.visit == visit)
        {
            ctx.memory_mut(|memory| {
                let may_restore = memory.focused().is_none_or(|id| {
                    id == bookmark.widget
                        || closed.cover_focus.is_some_and(|cover| cover.contains(&id))
                });
                if may_restore {
                    memory.request_focus(bookmark.widget);
                }
            });
        }
        ctx.request_repaint();
    }

    #[cfg(test)]
    pub(crate) fn wait_for_workspace_pin_reveal_for_test(&self) {
        let (stamp, _) = self
            .workspace_message_pin
            .reveal
            .as_ref()
            .expect("explicit click queued a reveal");
        // Exact real FIFO barrier, without consuming or copying the reveal.
        self.app
            .conversation_summary(stamp.visit.chat)
            .unwrap()
            .wait()
            .unwrap();
    }
}

fn pin_open_interrupted(ctx: &Context) -> bool {
    ctx.input(|input| {
        !input.raw.dropped_files.is_empty()
            || input.viewport().close_requested()
            || input.events.iter().any(|event| {
                matches!(
                    event,
                    Event::PointerButton { .. }
                        | Event::MouseWheel { .. }
                        | Event::Text(_)
                        | Event::Paste(_)
                        | Event::Ime(_)
                        | Event::Cut
                        | Event::Copy
                        | Event::Key { pressed: true, .. }
                )
            })
    })
}
