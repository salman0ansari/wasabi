//! Exact local title editor and scoped, monotone SQLite display projection.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU64,
    ops::Range,
    time::Duration,
};

use eframe::egui::{self, Context, Event, Id, Key, Modifiers, PointerButton, Response, TextBuffer};
use wasabi_backend::{
    ConversationId,
    application::{LocalApplication, Ticket},
    local_chat_names::{
        LocalChatName, LocalChatNameVersion, LocalChatRenameOutcome as Outcome, RenameLocalChat,
    },
};

use super::DurableText;
use crate::model::Model;

pub(super) const ACTION: &str = "Rename local chat…";
const MAX_LABEL: usize = 160;

/// Bind every editor ticket to the window, actor, selection and exact chat.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct RenameVisit {
    pub(crate) owner: NonZeroU64,
    pub(crate) actor: u128,
    pub(crate) selection: u64,
    pub(crate) chat: ConversationId,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ReadPurpose {
    Initial,
    Stale,
    Unknown,
    Renamed,
    Unchanged,
}

enum Phase {
    Reading(ReadPurpose, Ticket<Option<LocalChatName>>),
    ReadNeeded(ReadPurpose),
    Edit {
        from: LocalChatName,
        field: NameField,
        purpose: ReadPurpose,
    },
    Saving(Ticket<Outcome>),
    Observed(ReadPurpose),
    Unavailable,
}

struct NameField {
    working: String,
    rejected: bool,
}

impl TextBuffer for NameField {
    fn is_mutable(&self) -> bool {
        true
    }
    fn as_str(&self) -> &str {
        &self.working
    }
    fn insert_text(&mut self, insert: &str, at: usize) -> usize {
        if insert.len() > MAX_LABEL.saturating_sub(self.working.len()) || bad_character(insert) {
            self.rejected = true;
            return 0;
        }
        TextBuffer::insert_text(&mut self.working, insert, at)
    }
    fn delete_char_range(&mut self, range: Range<usize>) {
        TextBuffer::delete_char_range(&mut self.working, range);
    }
}

fn bad_character(text: &str) -> bool {
    text.chars()
        .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
}

struct Session {
    visit: RenameVisit,
    id: Id,
    phase: Phase,
    armed: bool,
    note: Option<&'static str>,
}

impl Session {
    fn read(app: &LocalApplication, visit: RenameVisit, purpose: ReadPurpose) -> Phase {
        match app.local_chat_name(visit.chat) {
            Ok(ticket) => Phase::Reading(purpose, ticket),
            Err(_) => Phase::ReadNeeded(purpose),
        }
    }

    fn clear_field(&self, ctx: &Context) {
        let id = self.id.with("name");
        ctx.data_mut(|data| data.remove::<egui::text_edit::TextEditState>(id));
        ctx.memory_mut(|memory| memory.surrender_focus(id));
    }

    fn transition(&mut self, ctx: &Context, phase: Phase) {
        if matches!(&self.phase, Phase::Edit { .. }) {
            self.clear_field(ctx);
        }
        self.phase = phase;
        self.armed = false;
        self.note = None;
    }
}

#[derive(Default)]
pub(crate) struct RenamePanel {
    epoch: u64,
    session: Option<Session>,
    dirty: BTreeSet<ConversationId>,
    refresh: Option<(RenameVisit, Ticket<Option<LocalChatName>>)>,
    attempted_refresh: Option<RenameVisit>,
    title: Option<(RenameVisit, LocalChatName)>,
}

impl RenamePanel {
    pub(crate) fn is_open(&self) -> bool {
        self.session.is_some()
    }

    /// Only call from a genuine same-row Workspace chat-menu action. Typed
    /// `local_chat_name` then proves creation provenance and yields the CAS.
    pub(crate) fn begin(&mut self, app: &LocalApplication, live: Option<RenameVisit>) -> bool {
        let (Some(visit), Some(epoch)) = (live, self.epoch.checked_add(1)) else {
            return false;
        };
        if self.session.is_some() || visit.chat <= 0 {
            return false;
        }
        self.epoch = epoch;
        self.refresh = None;
        self.attempted_refresh = None;
        self.session = Some(Session {
            visit,
            id: Id::new(("workspace-local-chat-name", visit.owner, visit.actor, epoch)),
            phase: Session::read(app, visit, ReadPurpose::Initial),
            armed: false,
            note: None,
        });
        true
    }

    fn dismiss(&mut self, ctx: &Context) {
        if let Some(session) = self.session.take() {
            session.clear_field(ctx);
        }
    }

    pub(crate) fn retain_owner(&mut self, ctx: &Context, live: Option<RenameVisit>) -> bool {
        if self.attempted_refresh != live {
            self.attempted_refresh = None;
        }
        if self
            .refresh
            .as_ref()
            .is_some_and(|(visit, _)| Some(*visit) != live)
        {
            self.refresh = None;
        }
        if self
            .title
            .as_ref()
            .is_some_and(|(visit, _)| Some(*visit) != live)
        {
            self.title = None;
        }
        if self
            .session
            .as_ref()
            .is_some_and(|session| Some(session.visit) != live)
        {
            self.dismiss(ctx);
            return true;
        }
        false
    }

    // At most one read-back per live visit if the modal relinquished its
    // result. Admission never changes a visible title; no writes are retried.
    fn refresh_after_dismissal(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        live: Option<RenameVisit>,
    ) {
        let Some(visit) = live else {
            return;
        };
        if self.session.is_some() {
            return;
        }
        if let Some((_, ticket)) = &self.refresh {
            if let Some(result) = ticket.poll() {
                self.refresh = None;
                if let Ok(Some(name)) = result
                    && name.chat.id == visit.chat
                {
                    self.dirty.remove(&visit.chat);
                    self.title = Some((visit, name));
                }
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(Duration::from_millis(30));
            }
        } else if self.dirty.contains(&visit.chat) && self.attempted_refresh != Some(visit) {
            self.attempted_refresh = Some(visit);
            if let Ok(ticket) = app.local_chat_name(visit.chat) {
                self.refresh = Some((visit, ticket));
                ctx.request_repaint_after(Duration::from_millis(30));
            }
        }
    }

    /// Typed ordered read result only; no proposed text or stale reply can
    /// repaint a different visit. The host additionally compares revisions.
    pub(crate) fn take_title(&mut self, live: Option<RenameVisit>) -> Option<LocalChatName> {
        self.title
            .take()
            .filter(|(visit, _)| Some(*visit) == live)
            .map(|(_, name)| name)
    }

    pub(crate) fn poll(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        live: Option<RenameVisit>,
    ) -> bool {
        if self.retain_owner(ctx, live) {
            return true;
        }
        let Some(session) = &mut self.session else {
            return false;
        };
        let next = match &session.phase {
            Phase::Reading(purpose, ticket) => match ticket.poll() {
                Some(Ok(Some(name))) if name.chat.id == session.visit.chat => {
                    self.dirty.remove(&session.visit.chat);
                    self.title = Some((session.visit, name.clone()));
                    match purpose {
                        ReadPurpose::Renamed | ReadPurpose::Unchanged => Phase::Observed(*purpose),
                        _ => {
                            let field = NameField {
                                working: name.chat.label.clone(),
                                rejected: false,
                            };
                            Phase::Edit {
                                from: name,
                                field,
                                purpose: *purpose,
                            }
                        }
                    }
                }
                Some(Ok(_)) => Phase::Unavailable,
                Some(Err(_)) => Phase::ReadNeeded(*purpose),
                None => {
                    ctx.request_repaint_after(Duration::from_millis(30));
                    return false;
                }
            },
            Phase::Saving(ticket) => match ticket.poll() {
                // Acknowledgement distinguishes outcomes but the viewer gets
                // a fresh same-actor READ, not the now possibly stale result.
                Some(Ok(Outcome::Renamed(_))) => {
                    Session::read(app, session.visit, ReadPurpose::Renamed)
                }
                Some(Ok(Outcome::Unchanged(_))) => {
                    Session::read(app, session.visit, ReadPurpose::Unchanged)
                }
                Some(Ok(Outcome::Stale { .. })) => Phase::ReadNeeded(ReadPurpose::Stale),
                Some(Ok(Outcome::Unavailable)) => Phase::Unavailable,
                Some(Err(_)) => Phase::ReadNeeded(ReadPurpose::Unknown),
                None => {
                    ctx.request_repaint_after(Duration::from_millis(30));
                    return false;
                }
            },
            _ => return false,
        };
        session.transition(ctx, next);
        true
    }

    pub(crate) fn show(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        live: Option<RenameVisit>,
    ) {
        if self.retain_owner(ctx, live) {
            return;
        }
        let Some(session) = &mut self.session else {
            return;
        };
        ctx.input_mut(|i| {
            i.events.retain(|e| {
                !matches!(
                    e,
                    Event::Key {
                        key: Key::Enter | Key::Space,
                        pressed: true,
                        repeat: true,
                        ..
                    }
                )
            })
        });
        let fresh = ctx.input(|i| {
            !i.key_pressed(Key::Tab)
                && !i.events.iter().any(|event| matches!(event, Event::Ime(_)))
                && i.events.iter().any(|event| {
                    matches!(
                        event,
                        Event::Key {
                            key: Key::Enter | Key::Space,
                            pressed: true,
                            repeat: false,
                            modifiers,
                            ..
                        } if modifiers.matches_exact(Modifiers::NONE)
                    )
                })
        });
        let neutral = ctx.input(|i| {
            !i.key_down(Key::Enter)
                && !i.key_down(Key::Space)
                && !i.pointer.primary_down()
                && !i.pointer.secondary_down()
                && !i.events.iter().any(|e| {
                    matches!(
                        e,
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
        let mut save = false;
        let mut read = false;
        let mut close = false;
        let mut bad_insert = false;
        let modal = egui::Modal::new(session.id).show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 60.).clamp(270., 360.));
            ui.heading("Rename local chat");
            ui.weak(format!(
                "Local chat #{} · Only this Workspace",
                session.visit.chat
            ));
            if let Some(note) = session.note {
                ui.label(note);
            }
            match &mut session.phase {
                Phase::Reading(..) => {
                    ui.spinner();
                    ui.label("Reading the current local name…");
                }
                Phase::Saving(_) => {
                    ui.spinner();
                    ui.label("Saving locally. Closing won't stop an accepted request.");
                }
                Phase::ReadNeeded(purpose) => {
                    ui.label(match purpose {
                        ReadPurpose::Stale => {
                            "The name changed. Read the saved name before making another edit."
                        }
                        ReadPurpose::Unknown => {
                            "Couldn't verify the save. Read the current name; nothing was retried."
                        }
                        _ => "Couldn't read the current local name.",
                    });
                    read = press(
                        ui.push_id("read", |ui| {
                            ui.add_enabled(session.armed, egui::Button::new("Read current name"))
                        })
                        .inner,
                        fresh,
                    );
                }
                Phase::Edit { field, purpose, .. } => {
                    if *purpose == ReadPurpose::Unknown {
                        ui.weak("This is the current name, not confirmation of the previous save.");
                    }
                    let label = ui.label("Chat name");
                    let previous = field.working.clone();
                    ui.add(
                        egui::TextEdit::singleline(field)
                            .id(session.id.with("name"))
                            .desired_width(ui.available_width()),
                    )
                    .labelled_by(label.id);
                    if std::mem::take(&mut field.rejected) {
                        field.working = previous;
                        bad_insert = true;
                    }
                    save = press(
                        ui.push_id("save", |ui| {
                            ui.add_enabled(
                                session.armed && !bad_insert && !field.working.trim().is_empty(),
                                egui::Button::new("Save local name"),
                            )
                        })
                        .inner,
                        fresh,
                    );
                }
                Phase::Observed(ReadPurpose::Renamed) => {
                    ui.label("Local rename saved.");
                }
                Phase::Observed(_) => {
                    ui.label("No name change needed.");
                }
                Phase::Unavailable => {
                    ui.label("This chat is not eligible for a local rename.");
                }
            }
            let cancel = match &session.phase {
                Phase::Saving(_) | Phase::ReadNeeded(ReadPurpose::Unknown) => "Close",
                Phase::Observed(_) => "Done",
                _ => "Cancel",
            };
            close = press(ui.button(cancel), fresh);
        });
        if modal.is_top_modal
            && !modal.any_popup_open
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            close = true;
        }
        if close {
            self.dismiss(ctx);
            ctx.request_repaint();
            return;
        }
        if bad_insert {
            session.clear_field(ctx);
            session.armed = false;
            session.note = Some("Use one line, up to 160 bytes. Your previous text was kept.");
            ctx.request_repaint();
        } else if read && let Phase::ReadNeeded(purpose) = &session.phase {
            let phase = Session::read(app, session.visit, *purpose);
            session.transition(ctx, phase);
            ctx.request_repaint();
        } else if save && let Phase::Edit { from, field, .. } = &session.phase {
            match app.rename_local_chat(RenameLocalChat {
                expected: from.version,
                label: &field.working,
            }) {
                Ok(ticket) => {
                    self.dirty.insert(session.visit.chat);
                    session.transition(ctx, Phase::Saving(ticket));
                }
                Err(_) => {
                    session.armed = false;
                    session.note = Some("No rename was accepted. Review and try again.");
                }
            }
            ctx.request_repaint();
        } else if !session.armed && neutral {
            session.armed = true;
            ctx.request_repaint();
        }
    }
}

fn press(response: Response, fresh: bool) -> bool {
    response.clicked_by(PointerButton::Primary)
        || (fresh && response.clicked() && response.has_focus() && !response.gained_focus())
}

/// Never advance title precedence for an older revision, another exact ID or
/// a different profile. Raw page and create responses only fill unseen IDs.
#[derive(Default)]
pub(super) struct TitleVersions(BTreeMap<ConversationId, LocalChatNameVersion>);

impl TitleVersions {
    pub(super) fn observe(&mut self, expected: ConversationId, name: &LocalChatName) -> bool {
        if expected != name.chat.id {
            return false;
        }
        if let Some(prior) = self.0.get(&expected)
            && name.version.compare(*prior) != Some(Ordering::Greater)
        {
            return false;
        }
        self.0.insert(expected, name.version);
        true
    }
}

impl DurableText {
    pub(crate) fn rename_dialog_open(&self) -> bool {
        self.local_chat_rename.is_open()
    }

    fn rename_visit(
        &self,
        ctx: &Context,
        model: &Model,
        ordinary_visible: bool,
    ) -> Option<RenameVisit> {
        let chat = model.active_id()?;
        if !ordinary_visible
            || !self.is_workspace()
            || self.broken
            || !self.local_chat_is_loaded(chat)
            || !self.archive_contains(chat, false)
            || !crate::inbox::ordinary_all_route(ctx)
            || !model.query.trim().is_empty()
            || model.jump_to.is_some()
            || self.context_chat(chat).is_some()
            || self.history_pending(chat)
            || crate::timeline::find_open(ctx, chat)
            || ctx.input(|input| input.viewport().close_requested())
            || self.controls.applying()
            || self.image_dialog_open()
            || self.forward_dialog_open()
            || self.queued_mutation_open()
            || self.local_reaction_open()
            || self.workspace_pin_set_open()
            || self.message_info_open()
            || self.workspace_forward_batch_open()
            || self.group_dialog_open()
            || self.new_chat_dialog_open()
            || self.message_stars_open()
            || crate::timeline::dialog_open(ctx)
            || crate::timeline::durable_message_menu_open(
                ctx,
                chat,
                crate::shell::selection_generation(ctx),
            )
            || crate::command_palette::is_open(ctx)
        {
            return None;
        }
        Some(RenameVisit {
            owner: NonZeroU64::new(crate::shell::view_session_id(ctx))?,
            actor: self.reading_scope_nonce(),
            selection: crate::shell::selection_generation(ctx),
            chat: i64::try_from(chat).ok()?,
        })
    }

    pub(super) fn may_rename_chat(
        &self,
        ctx: &Context,
        model: &Model,
        ordinary_visible: bool,
    ) -> bool {
        !self.rename_dialog_open() && self.rename_visit(ctx, model, ordinary_visible).is_some()
    }

    pub(super) fn begin_local_chat_rename(
        &mut self,
        ctx: &Context,
        model: &Model,
        ordinary_visible: bool,
    ) {
        let live = self.rename_visit(ctx, model, ordinary_visible);
        if self.local_chat_rename.begin(&self.app, live) {
            ctx.memory_mut(|memory| memory.close_popup());
            ctx.request_repaint();
        }
    }

    pub(crate) fn prune_local_chat_rename(
        &mut self,
        ctx: &Context,
        model: &Model,
        ordinary_visible: bool,
    ) {
        let live = self.rename_visit(ctx, model, ordinary_visible);
        if self.local_chat_rename.retain_owner(ctx, live) {
            ctx.request_repaint();
        }
    }

    pub(crate) fn finish_local_chat_rename(
        &mut self,
        ctx: &Context,
        model: &mut Model,
        ordinary_visible: bool,
    ) {
        let live = self.rename_visit(ctx, model, ordinary_visible);
        if self.local_chat_rename.poll(&self.app, ctx, live) {
            ctx.request_repaint();
        }
        self.local_chat_rename
            .refresh_after_dismissal(&self.app, ctx, live);
        if let Some(name) = self.local_chat_rename.take_title(live)
            && self.apply_local_chat_name(model, name)
        {
            ctx.request_repaint();
        }
        self.local_chat_rename.show(&self.app, ctx, live);
    }
}

#[cfg(test)]
mod tests;
