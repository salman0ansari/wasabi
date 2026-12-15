//! Source-only Studio controller for private SQLite edits before first claim.
//! The caller owns foreground selection, rendering order and durable reloads.
//! This never edits a compose draft, stage-sends a message or draws over a
//! different modal. It exports no profiles, bodies or message data.

use std::{num::NonZeroU64, ops::Range, time::Duration};

use eframe::egui::{self, Context, Event, Id, Key, Modifiers, PointerButton, Response, TextBuffer};
use wasabi_backend::{
    ConversationId, MessageId,
    application::{Error, LocalApplication, Ticket},
    queued_text_edit::{
        EditQueuedText, EditQueuedTextOutcome, EditableQueuedText, QueuedTextVersion,
    },
};

const MAX_TEXT_BYTES: usize = 16_384;

/// App-owned view epochs; they are not profile identifiers or authentication.
/// Advance selection on every change of active chat/search/route/selection;
/// advance profile generation on replacing the actual SQLite actor.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct EditScope {
    owner: NonZeroU64,
    profile: u128,
    selection: u64,
    chat: ConversationId,
}

#[derive(Default)]
pub(crate) struct Occlusion {
    pub(crate) media: bool,
    pub(crate) forward: bool,
    pub(crate) other: bool,
}

impl EditScope {
    pub(crate) fn current(
        owner: NonZeroU64,
        profile: u128,
        selection: u64,
        chat: u64,
        ordinary_sqlite: bool,
        blocked: Occlusion,
    ) -> Option<Self> {
        let chat = ConversationId::try_from(chat).ok().filter(|id| *id > 0)?;
        (ordinary_sqlite && !blocked.media && !blocked.forward && !blocked.other).then_some(Self {
            owner,
            profile,
            selection,
            chat,
        })
    }
}

/// Exact cache invalidation, not text or navigation. Accepted only while
/// the original window/profile/selection remains live at consumption.
#[derive(Clone, Copy)]
pub(crate) struct ReloadEdited {
    scope: EditScope,
    pub(crate) chat: ConversationId,
    pub(crate) message: MessageId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadPurpose {
    Initial,
    VerifyUnknown,
    Conflict,
}

enum Stage {
    Reading(ReadPurpose, Ticket<Option<EditableQueuedText>>),
    ReadFailed(ReadPurpose),
    Review {
        current: EditableQueuedText,
        purpose: ReadPurpose,
    },
    Editing {
        expected: QueuedTextVersion,
        working: WorkingText,
    },
    Saving(Ticket<EditQueuedTextOutcome>),
    Uncertain,
    Applied,
    Unchanged,
    Unavailable,
}

#[derive(Default)]
struct WorkingText {
    text: String,
    rejected_input: bool,
}

impl TextBuffer for WorkingText {
    fn is_mutable(&self) -> bool {
        true
    }
    fn as_str(&self) -> &str {
        &self.text
    }
    fn insert_text(&mut self, text: &str, at: usize) -> usize {
        if text.len() > MAX_TEXT_BYTES.saturating_sub(self.text.len()) || text.contains('\0') {
            self.rejected_input = true;
            return 0;
        }
        TextBuffer::insert_text(&mut self.text, text, at)
    }
    fn delete_char_range(&mut self, range: Range<usize>) {
        TextBuffer::delete_char_range(&mut self.text, range);
    }
}

#[derive(Clone, Copy)]
enum Intent {
    BeginEditing,
    Save,
    Check,
    RetryRead,
    Close,
}

struct Session {
    scope: EditScope,
    message: MessageId,
    widget: Id,
    stage: Stage,
    armed: bool,
    notice: Option<&'static str>,
}

impl Session {
    fn transition(&mut self, ctx: &Context, stage: Stage) {
        if matches!(&self.stage, Stage::Editing { .. }) {
            self.forget_widget(ctx);
        }
        self.stage = stage;
        self.armed = false;
        self.notice = None;
    }

    fn forget_widget(&self, ctx: &Context) {
        let id = self.widget;
        ctx.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(id));
        ctx.memory_mut(|memory| memory.surrender_focus(id));
    }

    fn open_read(
        app: &LocalApplication,
        scope: EditScope,
        message: MessageId,
        purpose: ReadPurpose,
    ) -> Stage {
        match app.editable_queued_text(scope.chat, message) {
            Ok(read) => Stage::Reading(purpose, read),
            Err(_) => Stage::ReadFailed(purpose),
        }
    }

    fn submit(&mut self, app: &LocalApplication, ctx: &Context, now_ms: Option<i64>) -> bool {
        let Stage::Editing { expected, working } = &self.stage else {
            return false;
        };
        if !self.armed || !valid_working_text(&working.text) {
            return false;
        }
        let Some(now_ms) = now_ms.filter(|time| *time >= 0) else {
            self.notice = Some("Couldn't read the local edit clock.");
            return false;
        };
        let result = app.edit_queued_text(EditQueuedText {
            expected: *expected,
            text: &working.text,
            now_ms,
        });
        match result {
            Ok(write) => {
                self.transition(ctx, Stage::Saving(write));
                true
            }
            Err(error) => {
                // Failure to submit differs from a failure *on* the ticket.
                // No enqueue occurred. Preserve the editor, not auto-retry.
                self.armed = false;
                self.notice = Some(match error {
                    Error::QueueFull => "Local storage is busy. No edit was accepted.",
                    _ => "Couldn't request the edit. Nothing was accepted.",
                });
                false
            }
        }
    }
}

struct DetachedWrite {
    target: ReloadEdited,
    ticket: Ticket<EditQueuedTextOutcome>,
}

#[derive(Default)]
pub(crate) struct QueuedTextEditor {
    epoch: u64,
    session: Option<Session>,
    detached: Option<DetachedWrite>,
    accepted: Option<EditScope>,
    reload: Option<ReloadEdited>,
}

impl QueuedTextEditor {
    pub(crate) fn is_open(&self) -> bool {
        self.session.is_some()
    }

    /// A visible row can suggest an edit, never certify it is pristine. Only
    /// the exact actor snapshot opens Review with content.
    pub(crate) fn begin(
        &mut self,
        app: &LocalApplication,
        live: Option<EditScope>,
        message: u64,
    ) -> bool {
        let (Some(scope), Some(message), Some(epoch)) = (
            live,
            MessageId::try_from(message).ok().filter(|id| *id > 0),
            self.epoch.checked_add(1),
        ) else {
            return false;
        };
        if self.is_open() || self.detached.is_some() {
            return false;
        }
        self.epoch = epoch;
        self.session = Some(Session {
            scope,
            message,
            widget: Id::new((
                "sqlite-queued-edit-input",
                scope.owner,
                scope.profile,
                epoch,
            )),
            stage: Session::open_read(app, scope, message, ReadPurpose::Initial),
            armed: false,
            notice: None,
        });
        true
    }

    /// Revocation discards the visible buffer and all stale callback effects.
    /// A submitted actor command is not canceled by dropping its reply.
    fn retain_owner(&mut self, ctx: &Context, live: Option<EditScope>) -> bool {
        if self.reload.is_some_and(|reload| Some(reload.scope) != live) {
            self.reload = None;
        }
        if self.accepted.is_some_and(|owner| Some(owner) != live) {
            self.accepted = None;
        }
        if self
            .detached
            .as_ref()
            .is_some_and(|detached| Some(detached.target.scope) != live)
        {
            self.detached = None;
        }
        if self
            .session
            .as_ref()
            .is_some_and(|session| Some(session.scope) != live)
        {
            self.close(ctx);
            return true;
        }
        false
    }

    fn close(&mut self, ctx: &Context) {
        if let Some(session) = self.session.take() {
            session.forget_widget(ctx);
        }
    }

    fn dismiss(&mut self, ctx: &Context) {
        let Some(session) = self.session.take() else {
            return;
        };
        session.forget_widget(ctx);
        if let Stage::Saving(ticket) = session.stage {
            // The user closed the dialog, not the Store transaction. Keep a
            // body-free receipt only while this exact visible scope remains.
            self.detached = Some(DetachedWrite {
                target: ReloadEdited {
                    scope: session.scope,
                    chat: session.scope.chat,
                    message: session.message,
                },
                ticket,
            });
        }
    }

    pub(crate) fn take_reload(&mut self, live: Option<EditScope>) -> Option<ReloadEdited> {
        self.reload
            .take()
            .filter(|result| Some(result.scope) == live)
    }

    pub(crate) fn poll(&mut self, ctx: &Context, live: Option<EditScope>) -> bool {
        if self.retain_owner(ctx, live) {
            return true;
        }
        if let Some(detached) = &self.detached {
            let Some(outcome) = detached.ticket.poll() else {
                ctx.request_repaint_after(Duration::from_millis(30));
                return false;
            };
            if matches!(outcome, Ok(EditQueuedTextOutcome::Applied(_))) {
                self.reload = Some(detached.target);
            }
            // No old body, stale/unknown UI or automatic reconciliation from
            // a closed dialog. A later explicit open always reads afresh.
            self.detached = None;
            return true;
        }
        let Some(session) = self.session.as_mut() else {
            return false;
        };
        let stage = match &session.stage {
            Stage::Reading(purpose, ticket) => match ticket.poll() {
                Some(Ok(Some(current))) => Stage::Review {
                    current,
                    purpose: *purpose,
                },
                Some(Ok(None)) => Stage::Unavailable,
                Some(Err(_)) => Stage::ReadFailed(*purpose),
                None => {
                    ctx.request_repaint_after(Duration::from_millis(30));
                    return false;
                }
            },
            Stage::Saving(ticket) => match ticket.poll() {
                Some(Ok(EditQueuedTextOutcome::Applied(_))) => {
                    self.reload = Some(ReloadEdited {
                        scope: session.scope,
                        chat: session.scope.chat,
                        message: session.message,
                    });
                    Stage::Applied
                }
                Some(Ok(EditQueuedTextOutcome::Unchanged)) => Stage::Unchanged,
                Some(Ok(EditQueuedTextOutcome::Stale { current })) => Stage::Review {
                    current,
                    purpose: ReadPurpose::Conflict,
                },
                Some(Ok(EditQueuedTextOutcome::Unavailable)) => Stage::Unavailable,
                Some(Err(_)) => Stage::Uncertain,
                None => {
                    ctx.request_repaint_after(Duration::from_millis(30));
                    return false;
                }
            },
            _ => return false,
        };
        session.transition(ctx, stage);
        true
    }

    fn handle(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        live: Option<EditScope>,
        intent: Intent,
        now_ms: Option<i64>,
    ) {
        if self.retain_owner(ctx, live) {
            return;
        }
        if matches!(intent, Intent::Close) {
            self.dismiss(ctx);
            return;
        }
        let Some(session) = self.session.as_mut() else {
            return;
        };
        if !session.armed {
            return;
        }
        match intent {
            Intent::BeginEditing if matches!(&session.stage, Stage::Review { .. }) => {
                let Stage::Review { current, .. } =
                    std::mem::replace(&mut session.stage, Stage::Unavailable)
                else {
                    return;
                };
                session.transition(
                    ctx,
                    Stage::Editing {
                        expected: current.version,
                        working: WorkingText {
                            text: current.text,
                            rejected_input: false,
                        },
                    },
                );
            }
            Intent::Save => {
                if session.submit(app, ctx, now_ms) {
                    self.accepted = Some(session.scope);
                }
            }
            Intent::Check if matches!(&session.stage, Stage::Uncertain) => {
                let next = Session::open_read(
                    app,
                    session.scope,
                    session.message,
                    ReadPurpose::VerifyUnknown,
                );
                session.transition(ctx, next);
            }
            Intent::RetryRead => {
                if let Stage::ReadFailed(purpose) = &session.stage {
                    let next = Session::open_read(app, session.scope, session.message, *purpose);
                    session.transition(ctx, next);
                }
            }
            _ => {}
        }
    }

    pub(crate) fn show(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        live: Option<EditScope>,
        now_ms: Option<i64>,
    ) {
        if self.retain_owner(ctx, live) {
            return;
        }
        let Some(session) = self.session.as_mut() else {
            return;
        };
        // egui counts repeated Enter/Space as clicks on focused controls.
        // Strip these activation repeats *before* creating any modal widgets.
        // Keep character/Paste/IME, releases, Tab navigation, and pointer input.
        ctx.input_mut(|input| input.events.retain(|event| !is_activation_repeat(event)));
        let fresh_key = fresh_activation(ctx);
        let neutral = neutral_frame(ctx);
        let mut intent = None;
        let mut reject_input = false;
        let mut arm_after = !session.armed && neutral;
        let modal = egui::Modal::new(Id::new("sqlite-queued-edit")).show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 60.).clamp(270., 410.));
            ui.heading("Edit queued text");
            ui.weak("Only this saved local message changes. This does not send it.");
            ui.add_space(6.);
            if let Some(notice) = session.notice { ui.label(notice); }
            match &mut session.stage {
                Stage::Reading(_, _) => { ui.spinner(); ui.label("Checking the current local text…"); }
                Stage::ReadFailed(_) => {
                    ui.label("Couldn't check the current queued text.");
                    if activate(ui.add_enabled(session.armed, egui::Button::new("Check current text")), fresh_key) { intent = Some(Intent::RetryRead); }
                }
                Stage::Review { current, purpose } => {
                    let label = match purpose {
                        ReadPurpose::Initial => "Current queued text",
                        ReadPurpose::Conflict => "The saved text changed. Review this version. Your unsaved edit was discarded.",
                        ReadPurpose::VerifyUnknown => "This is the current saved text. It doesn't confirm whether the previous edit saved.",
                    };
                    ui.label(label);
                    egui::ScrollArea::vertical().max_height(184.).show(ui, |ui| { ui.label(&current.text); });
                    if activate(ui.add_enabled(session.armed, egui::Button::new("Edit text")), fresh_key) { intent = Some(Intent::BeginEditing); }
                }
                Stage::Editing { working, .. } => {
                    // If an oversize insertion replaced a selection, restore
                    // the entire prior buffer, not a silently truncated edit.
                    let previous = working.text.clone();
                    ui.add(egui::TextEdit::multiline(working).id(session.widget).desired_rows(5).desired_width(f32::INFINITY));
                    if std::mem::take(&mut working.rejected_input) {
                        working.text = previous;
                        reject_input = true;
                        arm_after = false;
                    }
                    ui.weak(format!("{} / {MAX_TEXT_BYTES} bytes", working.text.len()));
                    let enable = session.armed && !reject_input && valid_working_text(&working.text);
                    if activate(ui.add_enabled(enable, egui::Button::new("Save local edit")), fresh_key) { intent = Some(Intent::Save); }
                }
                Stage::Saving(_) => { ui.spinner(); ui.label("Saving locally… Closing doesn't cancel an accepted edit."); }
                Stage::Uncertain => {
                    ui.label("Couldn't confirm that the edit saved. No edit was retried.");
                    if activate(ui.add_enabled(session.armed, egui::Button::new("Check current text")), fresh_key) { intent = Some(Intent::Check); }
                }
                Stage::Applied => { ui.label("Edited locally."); }
                Stage::Unchanged => { ui.label("No changes to save."); }
                Stage::Unavailable => { ui.label("This message is no longer available to edit."); }
            }
            ui.add_space(6.);
            let close = match &session.stage {
                Stage::Saving(_) | Stage::Uncertain | Stage::Reading(ReadPurpose::VerifyUnknown, _) | Stage::ReadFailed(ReadPurpose::VerifyUnknown) => "Close",
                Stage::Applied | Stage::Unchanged | Stage::Unavailable => "Done",
                _ => "Cancel",
            };
            if activate(ui.button(close), fresh_key) { intent = Some(Intent::Close); }
        });
        if reject_input {
            session.forget_widget(ctx);
            session.notice = Some(
                "That input was too long or contained an unsupported character. Your text was kept.",
            );
            session.armed = false;
            ctx.request_repaint();
        }
        // The invisible backdrop only shields underlying controls. Escape
        // goes to a top popup first and takes priority over Save in this frame.
        if modal.is_top_modal
            && !modal.any_popup_open
            && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape))
        {
            intent = Some(Intent::Close);
        }
        if let Some(intent) = intent {
            self.handle(app, ctx, live, intent, now_ms);
            ctx.request_repaint();
        } else if arm_after {
            // A fresh frame after the transition; no triggering press is
            // transferred to a newly painted Save or Check control.
            session.armed = true;
            ctx.request_repaint();
        }
    }
}

fn is_activation_repeat(event: &Event) -> bool {
    matches!(
        event,
        Event::Key {
            key: Key::Enter | Key::Space,
            pressed: true,
            repeat: true,
            ..
        }
    )
}

fn fresh_activation(ctx: &Context) -> bool {
    ctx.input(|input| {
        !input.events.iter().any(|event| matches!(event, Event::Ime(_)))
            && !input.key_pressed(Key::Tab)
            && input.events.iter().any(|event| {
        matches!(event, Event::Key { key: Key::Enter | Key::Space, pressed: true, modifiers, .. }
            if modifiers.matches_exact(Modifiers::NONE))
    })
    })
}

fn neutral_frame(ctx: &Context) -> bool {
    ctx.input(|input| {
        !input.key_down(Key::Enter)
            && !input.key_down(Key::Space)
            && !input.pointer.primary_down()
            && !input.events.iter().any(|event| {
                matches!(
                    event,
                    Event::Ime(_)
                        | Event::Key {
                            key: Key::Enter | Key::Space,
                            ..
                        }
                        | Event::PointerButton {
                            button: PointerButton::Primary,
                            ..
                        }
                )
            })
    })
}

fn activate(response: Response, fresh_key: bool) -> bool {
    response.clicked_by(PointerButton::Primary)
        || (fresh_key && response.clicked() && response.has_focus() && !response.gained_focus())
}

fn valid_working_text(text: &str) -> bool {
    text.len() <= MAX_TEXT_BYTES && !text.trim().is_empty() && !text.contains('\0')
}

#[cfg(test)]
fn edited_label(row: &wasabi_backend::Message) -> Option<&'static str> {
    row.edited_locally.then_some("Edited locally")
}

impl super::DurableText {
    pub(crate) fn queued_edit_dialog_open(&self) -> bool {
        self.queued_text_editor.is_open()
    }

    fn queued_edit_scope(
        &self,
        ctx: &Context,
        model: &crate::model::Model,
        ordinary_visible: bool,
    ) -> Option<EditScope> {
        let chat = model.active_id()?;
        let owner = NonZeroU64::new(crate::shell::view_session_id(ctx))?;
        let ordinary = ordinary_visible
            && crate::inbox::ordinary_all_route(ctx)
            && self.archive_contains(chat, false)
            && !self.broken
            && !self.controls.applying()
            && model.query.trim().is_empty()
            && model.jump_to.is_none()
            && self.context_chat(chat).is_none()
            && !self.history_pending(chat)
            && !crate::timeline::find_open(ctx, chat)
            && !ctx.input(|input| input.viewport().close_requested());
        EditScope::current(
            owner,
            self.reading_scope_nonce(),
            crate::shell::selection_generation(ctx),
            chat,
            ordinary,
            Occlusion {
                media: self.image_dialog_open(),
                forward: self.forward_dialog_open(),
                other: self.group_dialog_open()
                    || self.new_chat_dialog_open()
                    || self.message_stars_open()
                    || crate::timeline::dialog_open(ctx)
                    || crate::command_palette::is_open(ctx),
            },
        )
    }

    pub(crate) fn may_edit_latest_text(
        &self,
        ctx: &Context,
        model: &crate::model::Model,
        ordinary_visible: bool,
    ) -> bool {
        !self.queued_edit_dialog_open()
            && self
                .queued_edit_scope(ctx, model, ordinary_visible)
                .is_some()
    }

    pub(crate) fn is_queued_text_candidate(&self, row: &crate::model::Message) -> bool {
        row.mine
            && !row.forwarded_locally
            && !self.is_image(row.id)
            && self.phases.get(&row.id) == Some(&wasabi_backend::Delivery::Queued)
    }

    pub(crate) fn begin_queued_text_edit(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        ordinary_visible: bool,
        message: u64,
    ) {
        let scope = self.queued_edit_scope(ctx, model, ordinary_visible);
        // Use the exact latest ordinary page, not the fallback context pane.
        let exact_row = model.active_chat().is_some_and(|chat| {
            chat.messages
                .iter()
                .any(|row| row.id == message && self.is_queued_text_candidate(row))
        });
        if exact_row && self.queued_text_editor.begin(&self.app, scope, message) {
            ctx.memory_mut(|memory| memory.close_popup());
            ctx.request_repaint();
        }
    }

    /// Revocation before any competing input consumer. Do not poll or deliver
    /// an outcome until the shell has revalidated the final route.
    pub(crate) fn prune_queued_text_edit(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        ordinary_visible: bool,
    ) {
        let scope = self.queued_edit_scope(ctx, model, ordinary_visible);
        if self.queued_text_editor.retain_owner(ctx, scope) {
            ctx.request_repaint();
        }
    }

    pub(crate) fn finish_queued_text_edit(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        ordinary_visible: bool,
    ) {
        let scope = self.queued_edit_scope(ctx, model, ordinary_visible);
        if self.queued_text_editor.poll(ctx, scope) {
            ctx.request_repaint();
        }
        if let Some(reload) = self.queued_text_editor.take_reload(scope)
            && reload.message > 0
            && let Ok(chat) = u64::try_from(reload.chat)
            && self.chats.contains_key(&chat)
        {
            // Only latest ordinary history was eligible. Refresh its real
            // page, not an anchored/earlier viewport, and don't reveal/jump.
            self.refresh_queued_edit_history(chat);
            ctx.request_repaint();
        }
        self.queued_text_editor
            .show(&self.app, ctx, scope, super::now_millis());
        // Acceptance is not an acknowledgement of a mutation. Retire old
        // FTS tickets now so a subsequent read is queued after this write.
        if let Some(accepted) = self
            .queued_text_editor
            .accepted
            .take()
            .filter(|a| Some(*a) == scope)
            && let Ok(chat) = u64::try_from(accepted.chat)
            && let Some(state) = self.chats.get_mut(&chat)
        {
            state.queued_edit_dirty = true;
            // Discard only the pre-edit reply, not any Store job or reveal.
            // Keep current painted rows until a real scoped reread arrives.
            state.read = None;
            self.search
                .invalidate_after_text_write(std::time::Instant::now());
        }
        // Losing the popup or its result can't leave a stale latest page
        // forever; retry only a READ on the next authorized visit to this chat.
        if !self.queued_edit_dialog_open()
            && let Some(owner) = scope
            && let Ok(chat) = u64::try_from(owner.chat)
            && self
                .chats
                .get(&chat)
                .is_some_and(|state| state.queued_edit_dirty)
        {
            self.refresh_queued_edit_history(chat);
            ctx.request_repaint();
        }
    }

    fn refresh_queued_edit_history(&mut self, chat: u64) {
        if let Some(state) = self.chats.get_mut(&chat) {
            state.queued_edit_dirty = false;
        }
        self.refresh(chat);
    }
}

#[cfg(test)]
mod tests;
