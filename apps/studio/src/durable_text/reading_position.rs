//! Scoped local checkpoints for ordinary reading, independent of search.
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use eframe::egui::Context;
use wasabi_backend::{
    MessageContext,
    application::{Error, LocalApplication, Ticket},
    reading_positions::{ReadingOffset, ReadingOutcome, ReadingPosition, SavedReadingPosition},
};

use super::DurableText;
use crate::{model::Model, shell::selection_generation};

const SETTLE: Duration = Duration::from_millis(280);
const POLL: Duration = Duration::from_millis(24);
const RETRY_DELAY: Duration = Duration::from_millis(80);
const WRITE_LIMIT: Duration = Duration::from_millis(1200);
const NOT_SAVED: &str = "Reading position wasn’t saved.";
const CHANGED: &str = "The saved reading position changed elsewhere. This view was kept.";
const RESUME_LIMIT: Duration = Duration::from_millis(650);
const CONTEXT_RADIUS: usize = 64;
const NEAR_LATEST: f32 = 72.0;

#[derive(Clone, Copy, Default, PartialEq)]
pub(crate) enum ViewPlan {
    #[default]
    None,
    Latest,
    Anchor {
        message: u64,
        top: f32,
    },
}

#[derive(Default)]
pub(crate) struct ViewChange {
    pub(crate) position: Option<ReadingPosition>,
}

pub(crate) fn visible_checkpoint(
    first: Option<(u64, f32)>,
    tail: Option<u64>,
    latest: Option<u64>,
    remaining: f32,
) -> Option<ReadingPosition> {
    if !remaining.is_finite() {
        return None;
    }
    if tail.is_some() && tail == latest && remaining <= NEAR_LATEST {
        return Some(ReadingPosition::Latest);
    }
    let (message, top) = first?;
    let message = i64::try_from(message).ok().filter(|&id| id > 0)?;
    // Out-of-range geometry is not evidence of a nearby checkpoint.
    if !(f32::from(ReadingOffset::MIN)..=f32::from(ReadingOffset::MAX)).contains(&top) {
        return None;
    }
    let offset = ReadingOffset::new(top.round() as i16).ok()?;
    Some(ReadingPosition::Anchor { message, offset })
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Scope {
    chat: u64,
    selection: u64,
}
enum Restore {
    Unrequested,
    Read(Ticket<SavedReadingPosition>),
    Fetch {
        plan: ViewPlan,
        ticket: Ticket<MessageContext>,
    },
}
struct Visit {
    scope: Scope,
    until: Instant,
    // None means consumed, cancelled, or expired for this exact visit.
    restore: Option<Restore>,
}
#[derive(Clone, Copy)]
struct Wanted {
    position: ReadingPosition,
    due: Instant,
    expires: Instant,
    retry: Option<Instant>,
}

#[derive(Default)]
struct Entry {
    saved: Option<SavedReadingPosition>,
    wanted: Option<Wanted>,
    loading: Option<Ticket<SavedReadingPosition>>,
    saving: Option<Ticket<ReadingOutcome>>,
    warning: Option<&'static str>,
}
impl Entry {
    fn busy(&self) -> bool {
        self.wanted.is_some() || self.loading.is_some() || self.saving.is_some()
    }

    fn request(&mut self, position: ReadingPosition, now: Instant) {
        if self
            .wanted
            .is_some_and(|wanted| wanted.position == position)
        {
            return;
        }
        self.wanted = if self.saving.is_none() && self.saved.is_some_and(|r| r.position == position)
        {
            None
        } else {
            Some(Wanted {
                position,
                due: now + SETTLE,
                expires: now + SETTLE + WRITE_LIMIT,
                retry: self.wanted.and_then(|wanted| wanted.retry),
            })
        };
    }

    fn reject(&mut self, warning: &'static str) {
        self.wanted = None;
        self.warning = Some(warning);
    }

    fn submission_failed(&mut self, error: Error, now: Instant) {
        // QueueFull guarantees nothing was accepted. Defer only this known
        // refusal, never a lost acknowledgement or changed revision.
        if matches!(error, Error::QueueFull)
            && let Some(wanted) = &mut self.wanted
        {
            wanted.retry = Some(now + RETRY_DELAY);
        } else {
            self.reject(NOT_SAVED);
        }
    }

    fn tick(&mut self, app: &LocalApplication, chat: u64, now: Instant, flush: bool) -> bool {
        if let Some(result) = self.loading.as_ref().and_then(Ticket::poll) {
            self.loading = None;
            self.saved = result
                .ok()
                .filter(|read| read.version.conversation() as u64 == chat);
            if self.saved.is_none() {
                self.reject(NOT_SAVED);
            }
        }
        if let Some(result) = self.saving.as_ref().and_then(Ticket::poll) {
            self.saving = None;
            match result {
                Ok(ReadingOutcome::Applied(saved)) => self.saved = Some(saved),
                Ok(ReadingOutcome::Refresh(current)) => {
                    // Never replay a position against a changed revision.
                    self.saved = Some(current);
                    self.reject(CHANGED);
                }
                Err(_) => self.reject(NOT_SAVED),
            }
        }
        if self.saving.is_some() || self.loading.is_some() {
            return true;
        }
        let Some(wanted) = self.wanted else {
            return false;
        };
        if self
            .saved
            .is_some_and(|saved| saved.position == wanted.position)
        {
            self.wanted = None;
            return false;
        }
        if now >= wanted.expires {
            self.reject(NOT_SAVED);
            return false;
        }
        if (!flush && wanted.due > now) || wanted.retry.is_some_and(|at| at > now) {
            return true;
        }
        if let Some(saved) = self.saved {
            match app.save_reading_position(saved.version, wanted.position) {
                Ok(ticket) => {
                    self.wanted = None;
                    self.saving = Some(ticket);
                }
                Err(error) => self.submission_failed(error, now),
            }
        } else {
            match app.reading_position(chat as i64) {
                Ok(ticket) => self.loading = Some(ticket),
                Err(error) => self.submission_failed(error, now),
            }
        }
        self.busy()
    }
}

#[derive(Default)]
pub(super) struct ReadingPositions {
    visit: Option<Visit>,
    entries: BTreeMap<u64, Entry>,
    warning: Option<(u64, &'static str)>,
}

enum Resume {
    None,
    Pending,
    Latest,
    Anchor(ViewPlan),
    Window(ViewPlan, MessageContext),
}
impl ReadingPositions {
    fn resume(
        &mut self,
        app: &LocalApplication,
        model: &Model,
        scope: Scope,
        eligible: bool,
        user_interacted: bool,
        now: Instant,
    ) -> Resume {
        if self.visit.as_ref().is_none_or(|visit| visit.scope != scope) {
            if let Some(prior) = &self.visit
                && let Some(entry) = self.entries.get_mut(&prior.scope.chat)
                && let Some(wanted) = &mut entry.wanted
            {
                wanted.due = now;
            }
            self.visit = Some(Visit {
                scope,
                until: now + RESUME_LIMIT,
                restore: Some(Restore::Unrequested),
            });
        }
        let visit = self.visit.as_mut().expect("active view just set");
        if !eligible || user_interacted {
            visit.restore = None;
            return Resume::None;
        }
        let Some(restore) = visit.restore.take() else {
            return Resume::None;
        };
        if now >= visit.until {
            // Do not move the view after its bounded opening window.
            return Resume::None;
        }
        match restore {
            Restore::Unrequested => {
                if let Ok(ticket) = app.reading_position(scope.chat as i64) {
                    visit.restore = Some(Restore::Read(ticket));
                    Resume::Pending
                } else {
                    Resume::Latest
                }
            }
            Restore::Read(ticket) => {
                let Some(result) = ticket.poll() else {
                    visit.restore = Some(Restore::Read(ticket));
                    return Resume::Pending;
                };
                let Ok(saved) = result else {
                    return Resume::Latest;
                };
                if saved.version.conversation() as u64 != scope.chat {
                    return Resume::Latest;
                }
                let entry = self.entries.entry(scope.chat).or_default();
                if entry.loading.is_none() && entry.saving.is_none() {
                    entry.saved = Some(saved);
                }
                let ReadingPosition::Anchor { message, offset } = saved.position else {
                    return Resume::Latest;
                };
                let plan = ViewPlan::Anchor {
                    message: message as u64,
                    top: f32::from(offset.points()),
                };
                if model
                    .selected()
                    .messages
                    .iter()
                    .any(|row| row.id == message as u64)
                {
                    return Resume::Anchor(plan);
                }
                if let Ok(ticket) = app.context_around(scope.chat as i64, message, CONTEXT_RADIUS) {
                    visit.restore = Some(Restore::Fetch { plan, ticket });
                    Resume::Pending
                } else {
                    Resume::Latest
                }
            }
            Restore::Fetch { plan, ticket } => {
                let Some(result) = ticket.poll() else {
                    visit.restore = Some(Restore::Fetch { plan, ticket });
                    return Resume::Pending;
                };
                match result {
                    Ok(context) => Resume::Window(plan, context),
                    Err(_) => Resume::Latest,
                }
            }
        }
    }

    fn pause(&mut self) {
        self.visit = None;
    }

    fn request(&mut self, chat: u64, position: ReadingPosition) {
        if let Some(visit) = &mut self.visit
            && visit.scope.chat == chat
        {
            visit.restore = None;
        }
        if chat != 0 && i64::try_from(chat).is_ok() {
            if self.warning.is_some_and(|(for_chat, _)| for_chat == chat) {
                self.warning = None;
            }
            self.entries
                .entry(chat)
                .or_default()
                .request(position, Instant::now());
        }
    }

    fn tick(&mut self, app: &LocalApplication, flush: bool) -> bool {
        let active = self.visit.as_ref().map(|visit| visit.scope.chat);
        let now = Instant::now();
        let mut busy = false;
        self.entries.retain(|&chat, entry| {
            busy |= entry.tick(app, chat, now, flush);
            if let Some(warning) = entry.warning.take() {
                self.warning = Some((chat, warning));
            }
            entry.busy() || active == Some(chat)
        });
        busy
    }
}

impl DurableText {
    #[cfg(target_os = "linux")]
    pub(super) fn refresh_linked_read_restore(&mut self, chat: u64) {
        if let Some(visit) = &mut self.reading.visit
            && visit.scope.chat == chat
            && let Some(Restore::Fetch { .. }) = visit.restore
        {
            // Re-read the same stored checkpoint behind the mutation. Do
            // not invent a new reading position or reset a settled view.
            visit.restore = Some(Restore::Unrequested);
        }
    }

    pub(crate) fn reading_scope_nonce(&self) -> u128 {
        self.media_request_scope
    }

    /// Read-only admission check: a cover must not cancel or outwait the
    /// active ordinary visit's initial viewport restore.
    pub(crate) fn workspace_pin_reading_settled(&self, chat: u64, selection: u64) -> bool {
        self.reading.visit.as_ref().is_some_and(|visit| {
            visit.scope == (Scope { chat, selection }) && visit.restore.is_none()
        })
    }

    pub(crate) fn prepare_reading_view(
        &mut self,
        ctx: &Context,
        model: &Model,
        eligible: bool,
        user_interacted: bool,
    ) -> ViewPlan {
        let chat = model.active;
        let permitted = eligible
            && i64::try_from(chat).is_ok_and(|id| id > 0)
            && !self.history_pending(chat)
            && self
                .context_chat(chat)
                .is_none_or(|(_, anchor)| anchor.is_none());
        let scope = Scope {
            chat,
            selection: selection_generation(ctx),
        };
        match self.reading.resume(
            &self.app,
            model,
            scope,
            permitted,
            user_interacted,
            Instant::now(),
        ) {
            Resume::None => ViewPlan::None,
            Resume::Pending => {
                ctx.request_repaint_after(POLL);
                ViewPlan::None
            }
            Resume::Latest => {
                self.clear_saved_reading_window(chat);
                ViewPlan::Latest
            }
            Resume::Anchor(plan) => {
                self.clear_saved_reading_window(chat);
                plan
            }
            Resume::Window(plan, context) => {
                let ViewPlan::Anchor { message, .. } = plan else {
                    return ViewPlan::None;
                };
                if self.install_saved_reading_window(model.selected(), message, context) {
                    plan
                } else {
                    self.clear_saved_reading_window(chat);
                    ViewPlan::Latest
                }
            }
        }
    }

    pub(crate) fn pause_reading_visit(&mut self) {
        self.reading.pause();
    }

    pub(crate) fn record_reading(&mut self, chat: u64, change: ViewChange) {
        if let Some(position) = change.position {
            self.reading.request(chat, position);
        }
    }

    pub(super) fn returned_to_latest(&mut self, chat: u64) {
        self.reading.request(chat, ReadingPosition::Latest);
    }

    pub(crate) fn reading_waiting(&self) -> bool {
        self.reading.entries.values().any(Entry::busy)
    }

    pub(crate) fn reading_notice(&self, chat: u64) -> Option<&'static str> {
        self.reading
            .warning
            .filter(|(id, _)| *id == chat)
            .map(|(_, text)| text)
    }

    pub(crate) fn tick_reading_writes(&mut self, ctx: &Context, flush: bool) -> bool {
        if flush {
            self.reading.pause();
        }
        let busy = self.reading.tick(&self.app, flush);
        if busy {
            ctx.request_repaint_after(POLL);
        }
        busy
    }
}

#[cfg(test)]
mod tests;
