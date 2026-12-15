//! Studio-only private annotations. Stored state is never routed through
//! the JSON reaction toggle, outgoing payload, delivery marker or receipts.

use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU64,
    time::Duration,
};

use eframe::egui::{self, Context, Event, Id, Key, Modifiers, PointerButton, Response, Ui};
use wasabi_backend::{
    ConversationId, MessageId,
    application::{LocalApplication, Ticket},
    message_reactions::{LocalReaction, ReactionOutcome, ReactionRevision, ReactionState},
};

const MAX_VISIBLE: usize = 32;
const MAX_READS: usize = 4;
const POLL: Duration = Duration::from_millis(30);
pub(crate) const MENU: &str = "Local reaction…";
pub(crate) const CHOICES: [(LocalReaction, &str); 5] = [
    (LocalReaction::Love, "Love"),
    (LocalReaction::Like, "Like"),
    (LocalReaction::Laugh, "Laugh"),
    (LocalReaction::Thanks, "Thanks"),
    (LocalReaction::Fire, "Fire"),
];

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Pane {
    Ordinary,
    Earlier,
    Context(MessageId),
    Archived,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct PaneKey {
    pub(crate) window: NonZeroU64,
    pub(crate) actor: u128,
    pub(crate) selection: u64,
    pub(crate) chat: ConversationId,
    pub(crate) pane: Pane,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Visit {
    key: PaneKey,
    generation: u64,
}

#[derive(Default)]
pub(crate) struct ViewEpoch {
    live: Option<Visit>,
    next: u64,
}

impl ViewEpoch {
    /// None means route hidden, ambiguous, changed or no verified workspace.
    /// Leaving and returning to even the same numeric pane gets a new owner.
    pub(crate) fn synchronize(&mut self, key: Option<PaneKey>) -> Option<Visit> {
        let Some(key) = key else {
            self.live = None;
            return None;
        };
        if self.live.is_some_and(|live| live.key == key) {
            return self.live;
        }
        self.live = None;
        self.next = self.next.checked_add(1)?;
        self.live = Some(Visit {
            key,
            generation: self.next,
        });
        self.live
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Target {
    visit: Visit,
    message: MessageId,
}

/// Host supplies only clipped, exact persisted rows, in timeline order. This
/// is not a history scan, and cannot read all messages or any message body.
pub(crate) struct Visible {
    pub(crate) visit: Visit,
    rows: Vec<MessageId>,
}

impl Visible {
    pub(crate) fn new(visit: Visit) -> Self {
        Self {
            visit,
            rows: Vec::new(),
        }
    }

    pub(crate) fn add_verified_row(&mut self, id: u64) -> bool {
        let Ok(id) = MessageId::try_from(id) else {
            return false;
        };
        if id <= 0 {
            return false;
        }
        if self.rows.contains(&id) {
            return true;
        }
        if self.rows.len() >= MAX_VISIBLE {
            return false;
        }
        self.rows.push(id);
        true
    }

    fn includes(&self, target: Target) -> bool {
        self.visit == target.visit && self.rows.contains(&target.message)
    }
}

enum BadgeRead {
    Pending(Ticket<ReactionState>),
    Ready(Option<LocalReaction>),
    Unavailable,
}

#[derive(Clone, Copy)]
enum ReadReason {
    Initial,
    Stale,
    Unknown,
    Applied,
    Unchanged,
}

enum Stage {
    Reading(ReadReason, Ticket<ReactionState>),
    Recheck(ReadReason),
    Ready(ReactionState, ReadReason),
    Saving(Ticket<ReactionOutcome>),
    Observed(ReadReason),
}

struct Panel {
    target: Target,
    id: Id,
    stage: Stage,
    armed: bool,
    keyboard: Option<usize>,
    focus_queued: bool,
    keyboard_owned: bool,
    note: Option<&'static str>,
}

impl Panel {
    fn read(app: &LocalApplication, target: Target, reason: ReadReason) -> Stage {
        match app.local_message_reaction(target.visit.key.chat, target.message) {
            Ok(ticket) => Stage::Reading(reason, ticket),
            Err(_) => Stage::Recheck(reason),
        }
    }

    fn transition(&mut self, stage: Stage) {
        self.stage = stage;
        self.armed = false;
        self.keyboard = None;
        self.focus_queued = false;
        self.keyboard_owned = false;
        self.note = None;
    }
}

enum Foreground {
    Read(Ticket<ReactionState>),
    Write(Ticket<ReactionOutcome>),
}

impl Foreground {
    fn complete(&self) -> bool {
        match self {
            Self::Read(ticket) => ticket.poll().is_some(),
            Self::Write(ticket) => ticket.poll().is_some(),
        }
    }
}

fn accept_version(
    revisions: &mut BTreeMap<MessageId, ReactionRevision>,
    id: MessageId,
    next: ReactionRevision,
) -> bool {
    if revisions.get(&id).is_some_and(|old| {
        !matches!(
            next.compare(*old),
            Some(Ordering::Equal | Ordering::Greater)
        )
    }) {
        return false;
    }
    revisions.insert(id, next);
    true
}

#[derive(Default)]
pub(crate) struct LocalReactions {
    visit: Option<Visit>,
    entries: BTreeMap<MessageId, BadgeRead>,
    retired: Vec<Ticket<ReactionState>>,
    retired_foreground: Option<Foreground>,
    revisions: BTreeMap<MessageId, ReactionRevision>,
    visible: BTreeSet<MessageId>,
    probe_paused: bool,
    panel: Option<Panel>,
    epoch: u64,
}

impl LocalReactions {
    pub(crate) fn is_open(&self) -> bool {
        self.panel.is_some()
    }

    fn can_begin(&self) -> bool {
        !self.is_open() && self.retired_foreground.is_none()
    }

    /// No mutable/toggle action is exposed by the badge. The live owner comes
    /// from the rendering pane (not the previous frame or cached row).
    pub(crate) fn badge(&self, visit: Visit, id: u64) -> Option<LocalReaction> {
        let id = MessageId::try_from(id).ok()?;
        if self.visit != Some(visit) || self.masked(id) {
            return None;
        }
        match self.entries.get(&id)? {
            BadgeRead::Ready(reaction) => *reaction,
            BadgeRead::Pending(_) | BadgeRead::Unavailable => None,
        }
    }

    fn masked(&self, id: MessageId) -> bool {
        self.panel.as_ref().is_some_and(|panel| {
            panel.target.message == id
                && !matches!(panel.stage, Stage::Ready(..) | Stage::Observed(_))
        })
    }

    fn reset_if_owner_changed(&mut self, visit: Option<Visit>) {
        if self.visit != visit {
            self.visit = visit;
            for entry in std::mem::take(&mut self.entries).into_values() {
                if let BadgeRead::Pending(ticket) = entry {
                    self.retired.push(ticket);
                }
            }
            self.visible.clear();
            self.revisions.clear();
            self.probe_paused = false;
            self.dismiss();
        }
    }

    fn expire(&mut self, id: MessageId) {
        if let Some(BadgeRead::Pending(ticket)) = self.entries.remove(&id) {
            self.retired.push(ticket);
        }
    }

    fn dismiss(&mut self) {
        let Some(panel) = self.panel.take() else {
            return;
        };
        let retired = match panel.stage {
            Stage::Reading(_, ticket) => Some(Foreground::Read(ticket)),
            Stage::Saving(ticket) => Some(Foreground::Write(ticket)),
            _ => None,
        };
        if retired.is_some() {
            // begin() refuses a new actor intent while the old ticket is
            // still outstanding, across pane/selection/close changes.
            debug_assert!(self.retired_foreground.is_none());
            self.retired_foreground = retired;
        }
    }

    /// Early shell guard, before shortcut/media/history ownership. Never
    /// include this panel itself in the caller's foreign-modal state.
    pub(crate) fn prune(&mut self, visit: Option<Visit>, editor_permitted: bool) {
        self.reset_if_owner_changed(visit);
        if !editor_permitted {
            self.dismiss();
        }
    }

    /// After actual timeline layout. A widget reconstructed from stale
    /// geometry or another scope cannot gain actionable ownership.
    pub(crate) fn project(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        frame: Option<&Visible>,
        editor_permitted: bool,
    ) {
        self.prune(frame.map(|frame| frame.visit), editor_permitted);
        // Retired handles occupy the same read budget until acknowledged.
        // Never apply these results; scrolling and switching cannot flood
        // the actor by dropping tickets before submitting more.
        self.retired.retain(|ticket| ticket.poll().is_none());
        if let Some(retired) = &self.retired_foreground {
            if retired.complete() {
                self.retired_foreground = None;
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(POLL);
            }
        }
        let Some(frame) = frame else {
            return;
        };
        if self
            .panel
            .as_ref()
            .is_some_and(|panel| !frame.includes(panel.target))
        {
            self.dismiss();
        }
        let visible = frame.rows.iter().copied().collect();
        if self.visible != visible {
            self.probe_paused = false;
            self.visible = visible;
        }
        let expired: Vec<_> = self
            .entries
            .keys()
            .filter(|id| !self.visible.contains(id))
            .copied()
            .collect();
        for id in expired {
            self.expire(id);
        }
        self.revisions.retain(|id, _| self.visible.contains(id));
        self.poll_panel(app, ctx);
        for (&id, entry) in &mut self.entries {
            if let BadgeRead::Pending(ticket) = entry
                && let Some(result) = ticket.poll()
            {
                *entry = match result {
                    Ok(state) if accept_version(&mut self.revisions, id, state.version) => {
                        BadgeRead::Ready(state.reaction)
                    }
                    _ => BadgeRead::Unavailable,
                };
                ctx.request_repaint();
            }
        }
        let mut remaining = MAX_READS.saturating_sub(
            self.retired.len()
                + self
                    .entries
                    .values()
                    .filter(|r| matches!(r, BadgeRead::Pending(_)))
                    .count(),
        );
        for &id in &frame.rows {
            if remaining == 0 || self.probe_paused {
                break;
            }
            if self.masked(id) {
                continue;
            }
            if let std::collections::btree_map::Entry::Vacant(slot) = self.entries.entry(id) {
                match app.local_message_reaction(frame.visit.key.chat, id) {
                    Ok(ticket) => {
                        slot.insert(BadgeRead::Pending(ticket));
                        remaining -= 1;
                    }
                    Err(_) => {
                        // Do not spin an unavailable actor, or present a
                        // stale value as verified. A new visit/foreground
                        // exact read may try again without a mutation.
                        slot.insert(BadgeRead::Unavailable);
                        self.probe_paused = true;
                        break;
                    }
                }
            }
        }
        if !self.retired.is_empty()
            || self
                .entries
                .values()
                .any(|r| matches!(r, BadgeRead::Pending(_)))
        {
            ctx.request_repaint_after(POLL);
        }
    }

    pub(crate) fn begin(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        visit: Visit,
        id: u64,
    ) -> bool {
        let Ok(message) = MessageId::try_from(id) else {
            return false;
        };
        let Some(epoch) = self.epoch.checked_add(1) else {
            return false;
        };
        if self.panel.is_some()
            || self.retired_foreground.is_some()
            || visit.key.pane != Pane::Ordinary
            || self.visit != Some(visit)
            || !self.visible.contains(&message)
        {
            return false;
        }
        self.epoch = epoch;
        let target = Target { visit, message };
        // Drops an older background reply for this exact row.
        self.expire(message);
        self.panel = Some(Panel {
            target,
            id: Id::new((
                "workspace-local-reaction",
                visit.key.window,
                visit.key.actor,
                visit.generation,
                epoch,
            )),
            stage: Panel::read(app, target, ReadReason::Initial),
            armed: false,
            keyboard: None,
            focus_queued: false,
            keyboard_owned: false,
            note: None,
        });
        ctx.memory_mut(|memory| memory.close_popup());
        ctx.request_repaint();
        true
    }

    fn poll_panel(&mut self, app: &LocalApplication, ctx: &Context) {
        let Some(panel) = &mut self.panel else {
            return;
        };
        let stage = match &panel.stage {
            Stage::Reading(reason, ticket) => match ticket.poll() {
                Some(Ok(state))
                    if accept_version(&mut self.revisions, panel.target.message, state.version) =>
                {
                    self.entries
                        .insert(panel.target.message, BadgeRead::Ready(state.reaction));
                    match reason {
                        ReadReason::Applied | ReadReason::Unchanged => Stage::Observed(*reason),
                        _ => Stage::Ready(state, *reason),
                    }
                }
                Some(_) => {
                    self.entries
                        .insert(panel.target.message, BadgeRead::Unavailable);
                    Stage::Recheck(*reason)
                }
                None => {
                    ctx.request_repaint_after(POLL);
                    return;
                }
            },
            Stage::Saving(ticket) => match ticket.poll() {
                Some(Ok(ReactionOutcome::Applied(state))) => {
                    if accept_version(&mut self.revisions, panel.target.message, state.version) {
                        Panel::read(app, panel.target, ReadReason::Applied)
                    } else {
                        Stage::Recheck(ReadReason::Unknown)
                    }
                }
                Some(Ok(ReactionOutcome::Unchanged(state))) => {
                    if accept_version(&mut self.revisions, panel.target.message, state.version) {
                        Panel::read(app, panel.target, ReadReason::Unchanged)
                    } else {
                        Stage::Recheck(ReadReason::Unknown)
                    }
                }
                Some(Ok(ReactionOutcome::Stale(state))) => {
                    accept_version(&mut self.revisions, panel.target.message, state.version);
                    Stage::Recheck(ReadReason::Stale)
                }
                Some(Err(_)) => Stage::Recheck(ReadReason::Unknown),
                None => {
                    ctx.request_repaint_after(POLL);
                    return;
                }
            },
            _ => return,
        };
        panel.transition(stage);
        ctx.request_repaint();
    }

    /// Show only after the shell checks final row/owner and modal status.
    /// Every write remains attached to the exact typed state read in this
    /// session; neither a ready background badge nor stale result authorizes it.
    pub(crate) fn show(&mut self, app: &LocalApplication, ctx: &Context) {
        let Some(panel) = &mut self.panel else {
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
            });
        });
        let native_focus_gesture = ctx.input(|input| {
            input.key_pressed(Key::Tab)
                || input.pointer.any_pressed()
                || input.pointer.any_released()
        });
        if native_focus_gesture {
            panel.focus_queued = false;
            if ctx.input(|input| input.key_pressed(Key::Tab)) {
                panel.keyboard_owned = true;
            }
        }
        let step = if !native_focus_gesture && matches!(panel.stage, Stage::Ready(..)) {
            ctx.input_mut(|input| {
                if input.consume_key(Modifiers::NONE, Key::ArrowDown) {
                    1
                } else if input.consume_key(Modifiers::NONE, Key::ArrowUp) {
                    -1
                } else {
                    0
                }
            })
        } else {
            0
        };
        if step != 0 {
            panel.focus_queued = true;
            // egui latches arrows at begin_pass. Do not give its end_pass
            // a directional anchor or it moves twice, possibly into Cancel.
            ctx.memory_mut(|memory| {
                if let Some(id) = memory.focused() {
                    memory.surrender_focus(id);
                }
            });
            ctx.request_repaint();
        }
        let fresh = step == 0 && panel.keyboard_owned && ctx.input(|input| {
            !input.key_pressed(Key::Tab)
                && input.events.iter().any(|e| matches!(
                    e,
                    Event::Key { key: Key::Enter | Key::Space, pressed: true, repeat: false, modifiers, .. }
                        if modifiers.matches_exact(Modifiers::NONE)
                ))
        });
        let neutral = ctx.input(|input| {
            !input.key_down(Key::Enter)
                && !input.key_down(Key::Space)
                && !input.pointer.primary_down()
                && !input.pointer.secondary_down()
                && !input.events.iter().any(|e| {
                    matches!(
                        e,
                        Event::Key {
                            key: Key::Enter | Key::Space,
                            ..
                        } | Event::PointerButton {
                            button: PointerButton::Primary | PointerButton::Secondary,
                            ..
                        }
                    )
                })
        });
        let focus_neutral = step == 0
            && !native_focus_gesture
            && neutral
            && ctx.input(|input| {
                !input.key_down(Key::ArrowUp)
                    && !input.key_down(Key::ArrowDown)
                    && !input.events.iter().any(|event| {
                        matches!(
                            event,
                            Event::Key {
                                key: Key::ArrowUp | Key::ArrowDown,
                                ..
                            }
                        )
                    })
            });
        let restore_focus = focus_neutral
            && std::mem::take(&mut panel.focus_queued)
            && ctx.memory(|memory| memory.focused().is_none());
        panel.keyboard_owned |= restore_focus;
        let mut intent = None;
        let modal = egui::Modal::new(panel.id).show(ctx, |ui| {
            ui.set_min_width(290.);
            ui.heading("Local reaction");
            ui.weak("Only in this Workspace. Not sent.");
            match &panel.stage {
                Stage::Reading(..) => {
                    ui.spinner();
                    ui.label("Reading the saved reaction…");
                }
                Stage::Saving(_) => {
                    ui.spinner();
                    ui.label("Saving locally. Closing won't stop an accepted request.");
                }
                Stage::Ready(state, reason) => {
                    if matches!(reason, ReadReason::Unknown) {
                        ui.weak("Showing the current reaction, not proof of the earlier edit.");
                    }
                    let count = CHOICES.len() + usize::from(state.reaction.is_some());
                    if step != 0 {
                        panel.keyboard = Some(match (panel.keyboard, step) {
                            (None, 1) => 0,
                            (None, _) => count - 1,
                            (Some(i), 1) => (i + 1).min(count - 1),
                            (Some(i), _) => i.saturating_sub(1),
                        });
                    }
                    for (index, (value, name)) in CHOICES.into_iter().enumerate() {
                        if activated(
                            choice(
                                ui,
                                panel.armed,
                                (index, panel.keyboard, restore_focus),
                                (value, name),
                                state.reaction,
                            ),
                            fresh,
                        ) {
                            intent = Some(Intent::Set(Some(value)));
                        }
                    }
                    let remove = ui
                        .push_id("remove-annotation", |ui| {
                            ui.add_enabled(
                                panel.armed && state.reaction.is_some(),
                                egui::Button::new("Remove local reaction"),
                            )
                        })
                        .inner;
                    if restore_focus && panel.keyboard == Some(CHOICES.len()) {
                        remove.request_focus();
                    }
                    if activated(remove, fresh) {
                        intent = Some(Intent::Set(None));
                    }
                }
                Stage::Recheck(reason) => {
                    ui.label(match reason {
                        ReadReason::Stale => {
                            "The reaction changed. Read it before making another choice."
                        }
                        ReadReason::Unknown => "Couldn't confirm the change. Nothing was retried.",
                        _ => "Couldn't read a verified local reaction.",
                    });
                    if activated(
                        ui.add_enabled(panel.armed, egui::Button::new("Read current reaction")),
                        fresh,
                    ) {
                        intent = Some(Intent::Check);
                    }
                }
                Stage::Observed(ReadReason::Applied) => {
                    ui.label("Local reaction updated.");
                }
                Stage::Observed(_) => {
                    ui.label("No local reaction change needed.");
                }
            }
            if let Some(note) = panel.note {
                ui.weak(note);
            }
            let label = match panel.stage {
                Stage::Observed(_) => "Done",
                Stage::Saving(_) => "Close",
                _ => "Cancel",
            };
            if activated(ui.button(label), fresh) {
                intent = Some(Intent::Close);
            }
        });
        if modal.is_top_modal
            && !modal.any_popup_open
            && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
        {
            intent = Some(Intent::Close);
        }
        match intent {
            Some(Intent::Close) => self.dismiss(),
            Some(Intent::Check) => {
                if let Stage::Recheck(reason) = panel.stage {
                    panel.transition(Panel::read(app, panel.target, reason));
                }
            }
            Some(Intent::Set(value)) => {
                if let Stage::Ready(state, _) = panel.stage {
                    match app.set_local_message_reaction(state.version, value) {
                        Ok(ticket) => {
                            // Accepted, not confirmed. The older probe was
                            // retired at begin; drop its ready value now.
                            // FIFO orders the next same-actor read after
                            // this mutation, with no old revision in flight
                            // able to repaint or acquire a write token.
                            self.entries.remove(&panel.target.message);
                            panel.transition(Stage::Saving(ticket));
                        }
                        Err(_) => {
                            panel.note = Some("No change was accepted. Choose again when ready.")
                        }
                    }
                }
            }
            None if !panel.armed && neutral => panel.armed = true,
            None => return,
        }
        ctx.request_repaint();
    }
}

enum Intent {
    Set(Option<LocalReaction>),
    Check,
    Close,
}

fn activated(response: Response, fresh: bool) -> bool {
    response.clicked_by(PointerButton::Primary)
        || (fresh && response.clicked() && response.has_focus() && !response.gained_focus())
}

fn choice(
    ui: &mut Ui,
    enabled: bool,
    (index, focused, restore_focus): (usize, Option<usize>, bool),
    (value, name): (LocalReaction, &'static str),
    current: Option<LocalReaction>,
) -> Response {
    let response = ui
        .push_id(("typed-local-choice", name), |ui| {
            ui.add_enabled(
                enabled,
                egui::Button::new(format!("{}  {name}", value.glyph()))
                    .selected(current == Some(value)),
            )
        })
        .inner;
    if restore_focus && focused == Some(index) {
        response.request_focus();
    }
    response
}

/// Durable annotation, not a clickable sample badge. Caller supplies the
/// reserved optional badge position outside the message body and metadata;
/// its appearance must not change the row height, reading anchor or chips.
pub(crate) fn draw_badge(ui: &Ui, rect: egui::Rect, message: u64, reaction: LocalReaction) {
    if !ui.clip_rect().contains_rect(rect) {
        return;
    }
    let name = match reaction {
        LocalReaction::Love => "Love",
        LocalReaction::Like => "Like",
        LocalReaction::Laugh => "Laugh",
        LocalReaction::Thanks => "Thanks",
        LocalReaction::Fire => "Fire",
    };
    let label = format!("Local reaction: {name}. Only in this Workspace.");
    let response = ui.interact(
        rect,
        ui.make_persistent_id(("private-reaction-badge", message)),
        egui::Sense::hover(),
    );
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Label, true, &label));
    response.on_hover_text(label);
    let palette = crate::shell::palette(ui.visuals().dark_mode);
    ui.painter().rect(
        rect,
        9,
        palette.surface,
        egui::Stroke::new(1_f32, palette.stroke),
        egui::StrokeKind::Inside,
    );
    ui.painter().text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        reaction.glyph().trim_end_matches('\u{fe0f}'),
        egui::FontId::proportional(14.),
        palette.accent,
    );
}

pub(crate) fn menu_activated(ui: &Ui, response: Response) -> bool {
    let (revoked, fresh) = ui.input(|input| {
        let revoked = input.viewport().close_requested() || input.key_pressed(Key::Escape);
        let fresh = !input.key_pressed(Key::Tab) && input.events.iter().any(|event| {
            matches!(
                event,
                Event::Key { key: Key::Enter | Key::Space, pressed: true, repeat: false, modifiers, .. }
                    if modifiers.matches_exact(Modifiers::NONE)
            )
        });
        (revoked, fresh)
    });
    !revoked && activated(response, fresh)
}

impl super::DurableText {
    pub(crate) fn local_reaction_open(&self) -> bool {
        self.local_reactions.is_open()
    }

    fn reaction_pane_key(
        &self,
        ctx: &Context,
        model: &crate::model::Model,
        visible: bool,
    ) -> Option<PaneKey> {
        let chat = model.active_id()?;
        if !visible
            || !self.is_workspace()
            || self.broken
            || !model.query.trim().is_empty()
            || self.history_pending(chat)
            || crate::timeline::find_open(ctx, chat)
            || ctx.input(|input| input.viewport().close_requested())
            || crate::command_palette::is_open(ctx)
        {
            return None;
        }
        let pane = if self.showing_archive_tray() && self.archive_contains(chat, true) {
            Pane::Archived
        } else if crate::inbox::ordinary_all_route(ctx) && self.archive_contains(chat, false) {
            match self.context_chat(chat) {
                Some((_, Some(anchor))) => Pane::Context(MessageId::try_from(anchor).ok()?),
                Some((_, None)) => Pane::Earlier,
                None => Pane::Ordinary,
            }
        } else {
            return None;
        };
        Some(PaneKey {
            window: NonZeroU64::new(crate::shell::view_session_id(ctx))?,
            actor: self.reading_scope_nonce(),
            selection: crate::shell::selection_generation(ctx),
            chat: ConversationId::try_from(chat).ok()?,
            pane,
        })
    }

    fn reaction_editor_permitted(
        &self,
        ctx: &Context,
        model: &crate::model::Model,
        key: Option<PaneKey>,
    ) -> bool {
        key.is_some_and(|key| key.pane == Pane::Ordinary)
            && model.jump_to.is_none()
            && !self.image_dialog_open()
            && !self.forward_dialog_open()
            && !self.queued_mutation_open()
            && !self.rename_dialog_open()
            && !self.workspace_pin_set_open()
            && !self.message_info_open()
            && !self.workspace_forward_batch_open()
            && !self.group_dialog_open()
            && !self.new_chat_dialog_open()
            && !self.message_stars_open()
            && !crate::timeline::dialog_open(ctx)
            && !crate::command_palette::is_open(ctx)
    }

    pub(crate) fn prune_local_reaction(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        visible: bool,
    ) {
        let key = self.reaction_pane_key(ctx, model, visible);
        let allow = self.reaction_editor_permitted(ctx, model, key);
        let visit = self.reaction_view.synchronize(key);
        self.local_reactions.prune(visit, allow);
    }

    pub(crate) fn prepare_local_reaction_rows(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        visible: bool,
    ) -> (Option<Visible>, bool) {
        let key = self.reaction_pane_key(ctx, model, visible);
        let allow = self.reaction_editor_permitted(ctx, model, key);
        let visit = self.reaction_view.synchronize(key);
        self.local_reactions.prune(visit, allow);
        (
            visit.map(Visible::new),
            allow && self.local_reactions.can_begin(),
        )
    }

    pub(crate) fn local_reaction_row(
        &self,
        frame: &mut Visible,
        id: u64,
    ) -> (Option<Target>, Option<LocalReaction>) {
        if self.displayed_delivery(id).is_none() || !frame.add_verified_row(id) {
            return (None, None);
        }
        let target = MessageId::try_from(id).ok().map(|message| Target {
            visit: frame.visit,
            message,
        });
        (target, self.local_reactions.badge(frame.visit, id))
    }

    pub(crate) fn project_local_reactions(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        visible: bool,
        rows: Option<&Visible>,
    ) {
        let key = self.reaction_pane_key(ctx, model, visible);
        let allow = self.reaction_editor_permitted(ctx, model, key);
        let visit = self.reaction_view.synchronize(key);
        let rows = rows.filter(|rows| Some(rows.visit) == visit);
        self.local_reactions.project(&self.app, ctx, rows, allow);
    }

    pub(crate) fn begin_local_reaction(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        visible: bool,
        target: Target,
    ) {
        let key = self.reaction_pane_key(ctx, model, visible);
        if self.reaction_editor_permitted(ctx, model, key)
            && self.reaction_view.synchronize(key) == Some(target.visit)
            && let Ok(id) = u64::try_from(target.message)
        {
            self.local_reactions.begin(&self.app, ctx, target.visit, id);
        }
    }

    #[cfg(test)]
    pub(crate) fn verified_local_reaction_absent(
        &self,
        ctx: &Context,
        model: &crate::model::Model,
        message: MessageId,
    ) -> bool {
        let key = self.reaction_pane_key(ctx, model, true);
        self.reaction_view.live.is_some_and(|current| {
            Some(current.key) == key && self.local_reactions.visit == Some(current)
        }) && self.local_reactions.visible.contains(&message)
            && matches!(
                self.local_reactions.entries.get(&message),
                Some(BadgeRead::Ready(None))
            )
    }

    pub(crate) fn show_local_reaction(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        visible: bool,
    ) {
        self.prune_local_reaction(ctx, model, visible);
        self.local_reactions.show(&self.app, ctx);
    }
}

#[cfg(test)]
mod tests;
