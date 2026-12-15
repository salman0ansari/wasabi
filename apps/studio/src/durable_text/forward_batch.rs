//! Multi-target local forwarding for an explicitly owned SQLite Workspace.
//! Opening and changing the picker is read-only. Only a fresh review of
//! the exact prepared 2–5 targets can enqueue one atomic local batch.

use std::{
    collections::{BTreeMap, BTreeSet},
    num::NonZeroU64,
    time::Duration,
};

use eframe::egui::{self, Context, Event, Id, Key, Modifiers, PointerButton, Response, Ui};
use wasabi_backend::{
    ConversationId, Error as StoreError, MessageId,
    application::{Error, LocalApplication, Ticket},
    forward_text::{
        ForwardSource,
        batch::{
            ForwardBatch, ForwardBatchCopy, ForwardBatchOutcome, ForwardBatchReceipt,
            ForwardBatchReview, ForwardBatchTarget, PreparedForwardBatch,
        },
    },
    inbox_state::{Cursor, Filter, Page},
};

use super::DurableText;
use crate::{model::Model, shell, timeline};

const ACTION: &str = "Forward to multiple chats…";
const CHECK_PREVIOUS: &str = "Check previous local forwards…";
const PAGE: usize = 8;
const MIN: usize = 2;
const MAX: usize = 5;
const LABEL_BYTES: usize = 160;
const POLL: Duration = Duration::from_millis(30);
const CHANGED: &str = "The source or a destination changed. Nothing was forwarded.";
const BUSY: &str = "The local queue is full. No forwards were accepted.";
const UNKNOWN: &str = "Couldn't verify the local forwards. Nothing was retried.";
const MISSING: &str =
    "No matching forward batch was found. Close and start a new review to try again.";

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
    kind: Entry,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Entry {
    ReviewNew,
    CheckPrevious,
}

impl Target {
    pub(crate) fn label(self) -> &'static str {
        match self.kind {
            Entry::ReviewNew => ACTION,
            Entry::CheckPrevious => CHECK_PREVIOUS,
        }
    }
}

#[derive(Clone)]
struct Choice {
    id: ConversationId,
    label: String,
}

#[derive(Default)]
struct Selection(BTreeMap<ConversationId, String>);

impl Selection {
    fn has(&self, id: ConversationId) -> bool {
        self.0.contains_key(&id)
    }

    fn ready(&self) -> bool {
        (MIN..=MAX).contains(&self.0.len())
    }

    fn toggle(&mut self, source: ConversationId, row: &Choice) {
        if row.id > 0 && row.id != source && !self.0.contains_key(&row.id) && self.0.len() < MAX {
            self.0.insert(row.id, row.label.clone());
        } else if row.id != source {
            self.0.remove(&row.id);
        }
    }

    fn ids(&self) -> Vec<ConversationId> {
        self.0.keys().copied().collect()
    }
}

struct Frozen {
    review: ForwardBatchReview,
    request_key: [u8; 16],
    now_ms: i64,
    targets: Vec<ConversationId>,
}

impl Frozen {
    fn command(&self) -> ForwardBatch {
        ForwardBatch {
            review: self.review,
            request_key: self.request_key,
            now_ms: self.now_ms,
        }
    }
}

#[derive(Clone, Copy)]
enum VerifiedKind {
    Queued,
    AlreadyStored,
    Checked,
}

enum Stage {
    Source(Ticket<ForwardSource>),
    Page(Option<Cursor>, Ticket<Page>),
    Choose,
    Preparing(Ticket<PreparedForwardBatch>),
    Review(PreparedForwardBatch),
    Saving(Frozen, Ticket<ForwardBatchOutcome>),
    Uncertain(Frozen),
    Checking(Frozen, Ticket<ForwardBatchReceipt>),
    Finished(VerifiedKind, usize),
    Refused(&'static str),
}

struct Panel {
    target: Target,
    receipt_origin: Target,
    stage: Stage,
    source: Option<ForwardSource>,
    selected: Selection,
    rows: Vec<Choice>,
    page_number: u64,
    after: Option<Cursor>,
    next: Option<Cursor>,
    armed: bool,
    keyboard_owned: bool,
    notice: Option<&'static str>,
}

impl Panel {
    fn enter(&mut self, stage: Stage) {
        self.stage = stage;
        self.armed = false;
        self.keyboard_owned = false;
        self.notice = None;
    }

    fn page(&mut self, app: &LocalApplication, after: Option<Cursor>) {
        match app.inbox_page(Filter::Inbox, after, PAGE) {
            Ok(ticket) => self.enter(Stage::Page(after, ticket)),
            Err(_) => {
                self.enter(Stage::Choose);
                self.notice = Some("Couldn't read Inbox chats. Try refreshing the page.");
            }
        }
    }

    fn poll(&mut self, app: &LocalApplication, ctx: &Context) -> Option<Vec<ForwardBatchCopy>> {
        match &self.stage {
            Stage::Source(ticket) => match ticket.poll() {
                Some(Ok(source)) => {
                    self.source = Some(source);
                    self.page(app, None);
                }
                Some(Err(_)) => self.enter(Stage::Refused(CHANGED)),
                None => {
                    ctx.request_repaint_after(POLL);
                    return None;
                }
            },
            Stage::Page(after, ticket) => match ticket.poll() {
                Some(Ok(page)) => {
                    let old_after = *after;
                    self.rows = choices(page.rows, self.target.visit.scope.chat);
                    self.after = old_after;
                    self.next = page.next;
                    self.page_number = self.page_number.wrapping_add(1);
                    self.enter(Stage::Choose);
                }
                Some(Err(_)) => {
                    self.enter(Stage::Choose);
                    self.notice = Some("Couldn't read Inbox chats. The selected IDs were kept.");
                }
                None => {
                    ctx.request_repaint_after(POLL);
                    return None;
                }
            },
            Stage::Preparing(ticket) => match ticket.poll() {
                Some(Ok(review)) if exact_review(&review.targets, &self.selected.ids()) => {
                    self.enter(Stage::Review(review));
                }
                Some(Err(Error::QueueFull)) => self.enter(Stage::Refused(BUSY)),
                Some(_) => self.enter(Stage::Refused(CHANGED)),
                None => {
                    ctx.request_repaint_after(POLL);
                    return None;
                }
            },
            Stage::Saving(_, ticket) => {
                let Some(result) = ticket.poll() else {
                    ctx.request_repaint_after(POLL);
                    return None;
                };
                let Stage::Saving(frozen, _) =
                    std::mem::replace(&mut self.stage, Stage::Refused(UNKNOWN))
                else {
                    unreachable!("matched the Saving stage");
                };
                match result {
                    Ok(ForwardBatchOutcome::QueuedLocally { copies })
                        if exact_copies(&copies, &frozen.targets) =>
                    {
                        self.enter(Stage::Finished(VerifiedKind::Queued, copies.len()));
                        ctx.request_repaint();
                        return Some(copies);
                    }
                    Ok(ForwardBatchOutcome::AlreadyStored { copies })
                        if exact_copies(&copies, &frozen.targets) =>
                    {
                        self.enter(Stage::Finished(VerifiedKind::AlreadyStored, copies.len()));
                        ctx.request_repaint();
                        return Some(copies);
                    }
                    Err(Error::Local(
                        StoreError::Conflict
                        | StoreError::MissingReference
                        | StoreError::Invalid(_),
                    )) => {
                        self.enter(Stage::Refused(CHANGED));
                    }
                    _ => self.enter(Stage::Uncertain(frozen)),
                }
            }
            Stage::Checking(_, ticket) => {
                let Some(result) = ticket.poll() else {
                    ctx.request_repaint_after(POLL);
                    return None;
                };
                let Stage::Checking(frozen, _) =
                    std::mem::replace(&mut self.stage, Stage::Refused(UNKNOWN))
                else {
                    unreachable!("matched the Checking stage");
                };
                match result {
                    Ok(ForwardBatchReceipt::Stored { copies })
                        if exact_copies(&copies, &frozen.targets) =>
                    {
                        self.enter(Stage::Finished(VerifiedKind::Checked, copies.len()));
                        ctx.request_repaint();
                        return Some(copies);
                    }
                    Ok(ForwardBatchReceipt::Missing) => {
                        // Missing never manufactures another Confirm using an
                        // old plan, key, clock, receipt or selected labels.
                        self.enter(Stage::Refused(MISSING));
                    }
                    _ => {
                        self.enter(Stage::Uncertain(frozen));
                        self.notice =
                            Some("Saved status is still unverified. Nothing was retried.");
                    }
                }
            }
            _ => return None,
        }
        ctx.request_repaint();
        None
    }

    fn intent(&mut self, app: &LocalApplication, action: Intent, now_ms: Option<i64>) {
        match action {
            Intent::Toggle(id) if matches!(self.stage, Stage::Choose) => {
                if let Some(row) = self.rows.iter().find(|row| row.id == id) {
                    self.selected.toggle(self.target.visit.scope.chat, row);
                }
            }
            Intent::Remove(id) if matches!(self.stage, Stage::Choose) => {
                self.selected.0.remove(&id);
            }
            Intent::Page(after) if matches!(self.stage, Stage::Choose) => self.page(app, after),
            Intent::Review if matches!(self.stage, Stage::Choose) && self.selected.ready() => {
                let Some(source) = self.source else {
                    return;
                };
                match app.prepare_forward_batch(source, &self.selected.ids()) {
                    Ok(ticket) => self.enter(Stage::Preparing(ticket)),
                    Err(Error::QueueFull) => self.enter(Stage::Refused(BUSY)),
                    Err(_) => self.enter(Stage::Refused(CHANGED)),
                }
            }
            Intent::Back if matches!(self.stage, Stage::Review(_)) => {
                self.enter(Stage::Choose);
            }
            Intent::Confirm if self.armed => {
                let Stage::Review(review) = &self.stage else {
                    return;
                };
                let targets = self.selected.ids();
                if !exact_review(&review.targets, &targets) {
                    self.enter(Stage::Refused(CHANGED));
                    return;
                }
                let Some(now_ms) = now_ms.filter(|time| *time >= 0) else {
                    self.enter(Stage::Refused(
                        "Couldn't start the local request clock. Nothing was forwarded.",
                    ));
                    return;
                };
                let mut request_key = [0; 16];
                if getrandom::fill(&mut request_key).is_err() || request_key == [0; 16] {
                    self.enter(Stage::Refused(
                        "Couldn't create a local request identity. Nothing was forwarded.",
                    ));
                    return;
                }
                let frozen = Frozen {
                    review: review.review,
                    request_key,
                    now_ms,
                    targets,
                };
                match app.enqueue_forward_batch(frozen.command()) {
                    Ok(ticket) => self.enter(Stage::Saving(frozen, ticket)),
                    Err(Error::QueueFull) => self.enter(Stage::Refused(BUSY)),
                    Err(_) => self.enter(Stage::Uncertain(frozen)),
                }
            }
            Intent::Check if matches!(self.stage, Stage::Uncertain(_)) => {
                let Stage::Uncertain(frozen) =
                    std::mem::replace(&mut self.stage, Stage::Refused(UNKNOWN))
                else {
                    unreachable!("matched the Uncertain stage");
                };
                match app.forward_batch_receipt(frozen.command()) {
                    Ok(ticket) => self.enter(Stage::Checking(frozen, ticket)),
                    Err(_) => {
                        self.enter(Stage::Uncertain(frozen));
                        self.notice = Some("Couldn't start an ordered saved-status check.");
                    }
                }
            }
            _ => {}
        }
    }
}

struct Recovery {
    target: Target,
    frozen: Frozen,
}

impl Recovery {
    // A fresh, genuine Workspace row can explicitly authorize checking
    // this actor/window's previous immutable request. The chosen row never
    // becomes the frozen source even if the original is now unavailable.
    fn owns(&self, other: Target) -> bool {
        self.target.visit.scope.actor == other.visit.scope.actor
            && self.target.visit.scope.window == other.visit.scope.window
    }
}

enum Retired {
    Source(Ticket<ForwardSource>),
    Page(Ticket<Page>),
    Prepare(Ticket<PreparedForwardBatch>),
    Write(Recovery, Ticket<ForwardBatchOutcome>),
    Check(Recovery, Ticket<ForwardBatchReceipt>),
}

enum RetiredResult {
    Pending,
    Done(Option<Vec<ForwardBatchCopy>>),
    Uncertain,
}

impl Retired {
    fn poll(&self) -> RetiredResult {
        match self {
            Self::Source(ticket) => dropped(ticket.poll()),
            Self::Page(ticket) => dropped(ticket.poll()),
            Self::Prepare(ticket) => dropped(ticket.poll()),
            Self::Write(recovery, ticket) => match ticket.poll() {
                Some(Ok(
                    ForwardBatchOutcome::QueuedLocally { copies }
                    | ForwardBatchOutcome::AlreadyStored { copies },
                )) if exact_copies(&copies, &recovery.frozen.targets) => {
                    RetiredResult::Done(Some(copies))
                }
                Some(Err(Error::Local(
                    StoreError::Conflict | StoreError::MissingReference | StoreError::Invalid(_),
                ))) => RetiredResult::Done(None),
                Some(_) => RetiredResult::Uncertain,
                None => RetiredResult::Pending,
            },
            Self::Check(recovery, ticket) => match ticket.poll() {
                Some(Ok(ForwardBatchReceipt::Stored { copies }))
                    if exact_copies(&copies, &recovery.frozen.targets) =>
                {
                    RetiredResult::Done(Some(copies))
                }
                Some(Ok(ForwardBatchReceipt::Missing)) => RetiredResult::Done(None),
                Some(_) => RetiredResult::Uncertain,
                None => RetiredResult::Pending,
            },
        }
    }
}

fn dropped<T>(reply: Option<T>) -> RetiredResult {
    if reply.is_some() {
        RetiredResult::Done(None)
    } else {
        RetiredResult::Pending
    }
}

#[derive(Default)]
pub(super) struct BatchForward {
    visit: Option<Visit>,
    generation: u64,
    panel: Option<Panel>,
    retired: Option<Retired>,
    recovery: Option<Recovery>,
    release_guard: bool,
}

impl BatchForward {
    fn open(&self) -> bool {
        self.panel.is_some()
    }

    fn available(&self) -> bool {
        !self.open() && self.retired.is_none()
    }

    fn synchronize(&mut self, scope: Option<Scope>, ctx: &Context) -> Option<Visit> {
        if self.visit.map(|visit| visit.scope) != scope {
            self.close(ctx);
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

    fn begin(&mut self, app: &LocalApplication, target: Target, ctx: &Context) -> bool {
        if self.visit != Some(target.visit) || !self.available() || target.message <= 0 {
            return false;
        }
        let (stage, receipt_origin) = match (target.kind, self.recovery.take()) {
            (Entry::CheckPrevious, Some(recovery)) if recovery.owns(target) => {
                (Stage::Uncertain(recovery.frozen), recovery.target)
            }
            (Entry::ReviewNew, None) => (
                app.forward_source(target.visit.scope.chat, target.message)
                    .map_or(Stage::Refused(CHANGED), Stage::Source),
                target,
            ),
            (_, saved) => {
                self.recovery = saved;
                return false;
            }
        };
        self.panel = Some(Panel {
            target,
            receipt_origin,
            stage,
            source: None,
            selected: Selection::default(),
            rows: Vec::new(),
            page_number: 0,
            after: None,
            next: None,
            armed: false,
            keyboard_owned: false,
            notice: None,
        });
        ctx.memory_mut(|memory| memory.close_popup());
        ctx.request_repaint();
        true
    }

    fn close(&mut self, ctx: &Context) {
        let Some(panel) = self.panel.take() else {
            return;
        };
        self.release_guard =
            ctx.input(|input| input.key_down(Key::Enter) || input.key_down(Key::Space));
        let retired = match panel.stage {
            Stage::Source(ticket) => Some(Retired::Source(ticket)),
            Stage::Page(_, ticket) => Some(Retired::Page(ticket)),
            Stage::Preparing(ticket) => Some(Retired::Prepare(ticket)),
            Stage::Saving(frozen, ticket) => Some(Retired::Write(
                Recovery {
                    target: panel.receipt_origin,
                    frozen,
                },
                ticket,
            )),
            Stage::Checking(frozen, ticket) => Some(Retired::Check(
                Recovery {
                    target: panel.receipt_origin,
                    frozen,
                },
                ticket,
            )),
            Stage::Uncertain(frozen) => {
                self.recovery = Some(Recovery {
                    target: panel.receipt_origin,
                    frozen,
                });
                None
            }
            _ => None,
        };
        if retired.is_some() {
            debug_assert!(self.retired.is_none());
            self.retired = retired;
        }
        ctx.request_repaint();
    }

    fn release_keys(&mut self, ctx: &Context) {
        if self.release_guard {
            isolate_repeats(ctx);
            self.release_guard = !activation(ctx).1;
        }
    }

    fn drain(&mut self, ctx: &Context) -> Option<Vec<ForwardBatchCopy>> {
        match self.retired.as_ref()?.poll() {
            RetiredResult::Pending => {
                ctx.request_repaint_after(POLL);
                None
            }
            RetiredResult::Done(copies) => {
                self.retired = None;
                ctx.request_repaint();
                copies
            }
            RetiredResult::Uncertain => {
                if let Some(Retired::Write(recovery, _) | Retired::Check(recovery, _)) =
                    self.retired.take()
                {
                    self.recovery = Some(recovery);
                }
                ctx.request_repaint();
                None
            }
        }
    }

    fn show(&mut self, app: &LocalApplication, ctx: &Context) -> Option<Vec<ForwardBatchCopy>> {
        isolate_repeats(ctx);
        if ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
            self.close(ctx);
            return None;
        }
        let panel = self.panel.as_mut()?;
        let completed = panel.poll(app, ctx);
        let (fresh, neutral) = activation(ctx);
        panel.keyboard_owned |= ctx.input(|input| input.key_pressed(Key::Tab));
        let keyboard = fresh && panel.keyboard_owned;
        let mut action = None;
        let id = Id::new(("workspace-forward-batch", panel.target));
        egui::Modal::new(id).show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 54.).clamp(310., 435.));
            if panel.target.kind == Entry::CheckPrevious {
                ui.heading("Previous local forwards");
                ui.weak(format!("Read-only check for original Local chat {}", panel.receipt_origin.visit.scope.chat));
                ui.weak("Checks existing local copies. Nothing is queued or sent.");
            } else {
                ui.heading("Forward to multiple chats");
                ui.weak("Queue local copies in this Workspace. Nothing is sent.");
            }
            ui.separator();
            match &panel.stage {
                Stage::Source(_) => {
                    ui.spinner();
                    ui.label("Checking the exact saved text…");
                }
                Stage::Page(..) | Stage::Choose => show_chooser(ui, panel, keyboard, &mut action),
                Stage::Preparing(_) => {
                    ui.spinner();
                    ui.label("Verifying every selected Inbox chat…");
                }
                Stage::Review(review) => {
                    ui.label("Review exact local destinations");
                    ui.strong("To");
                    for target in &review.targets {
                        destination_row(ui, |ui| {
                            ui.weak(chat_id_label(target.conversation));
                            ui.add(egui::Label::new(&target.title).truncate())
                                .on_hover_text(&target.title);
                        });
                    }
                    ui.weak("The original message and its quote stay where they are.");
                    let confirm = ui
                        .push_id("fresh-batch-confirm", |ui| {
                            ui.add_enabled(panel.armed, egui::Button::new("Confirm local forwards"))
                        })
                        .inner;
                    if activated(confirm, keyboard) {
                        action = Some(Intent::Confirm);
                    }
                    if activated(ui.button("Back to destinations"), keyboard) {
                        action = Some(Intent::Back);
                    }
                }
                Stage::Saving(..) => {
                    ui.spinner();
                    ui.label("Saving local forwards…");
                }
                Stage::Uncertain(_) => {
                    ui.label(UNKNOWN);
                    ui.weak("Close and choose Check previous local forwards while this Workspace stays open.");
                    let check =
                        ui.add_enabled(panel.armed, egui::Button::new("Check saved status"));
                    if activated(check, keyboard) {
                        action = Some(Intent::Check);
                    }
                }
                Stage::Checking(..) => {
                    ui.spinner();
                    ui.label("Checking saved status without writing…");
                }
                Stage::Finished(kind, count) => {
                    ui.label(match kind {
                        VerifiedKind::Queued => format!("Queued locally in {count} chats."),
                        VerifiedKind::AlreadyStored => {
                            format!("Already stored locally in {count} chats.")
                        }
                        VerifiedKind::Checked => format!("Saved status verified in {count} chats."),
                    });
                }
                Stage::Refused(message) => {
                    ui.label(*message);
                    if *message == CHANGED {
                        ui.weak("Use saved local chats or groups from this Workspace and review again.");
                    }
                }
            }
            if let Some(notice) = panel.notice {
                ui.weak(notice);
            }
            let close_label = match panel.stage {
                Stage::Finished(..) | Stage::Refused(_) => "Done",
                Stage::Saving(..) | Stage::Checking(..) | Stage::Uncertain(_) => "Close",
                _ => "Cancel",
            };
            ui.add_space(6.);
            if activated(ui.button(close_label), keyboard) {
                action = Some(Intent::Close);
            }
        });
        match action {
            Some(Intent::Close) => self.close(ctx),
            Some(action) => {
                panel.intent(app, action, super::now_millis());
                ctx.request_repaint();
            }
            None if !panel.armed && neutral => {
                panel.armed = true;
                ctx.request_repaint();
            }
            None => {}
        }
        completed
    }
}

enum Intent {
    Toggle(ConversationId),
    Remove(ConversationId),
    Page(Option<Cursor>),
    Review,
    Back,
    Confirm,
    Check,
    Close,
}

fn destination_row<R>(ui: &mut Ui, contents: impl FnOnce(&mut Ui) -> R) -> R {
    // Center across one row, not across the remaining scroll viewport.
    // A bare right-to-left layout can consume that entire height.
    let size = egui::vec2(ui.available_width(), ui.spacing().interact_size.y);
    ui.allocate_ui_with_layout(
        size,
        egui::Layout::right_to_left(egui::Align::Center),
        contents,
    )
    .inner
}

fn show_chooser(ui: &mut Ui, panel: &Panel, keyboard: bool, action: &mut Option<Intent>) {
    let loaded = matches!(panel.stage, Stage::Choose);
    ui.label("Choose 2–5 other Inbox chats");
    ui.weak("Each destination is verified at review.");
    ui.label(format!("Selected {} of 5", panel.selected.0.len()));
    egui::ScrollArea::vertical()
        .id_salt(("batch-destinations", panel.page_number))
        .min_scrolled_height(228.)
        .max_height(228.)
        .show(ui, |ui| {
            if !loaded {
                ui.spinner();
            } else if panel.rows.is_empty() {
                ui.weak("No other Inbox chats on this page.");
            }
            for row in &panel.rows {
                let mut selected = panel.selected.has(row.id);
                let enabled = loaded && (selected || panel.selected.0.len() < MAX);
                let response = destination_row(ui, |ui| {
                    let checkbox = ui
                        .push_id(("batch-target", row.id), |ui| {
                            ui.add_enabled(
                                enabled,
                                egui::Checkbox::new(&mut selected, chat_id_label(row.id)),
                            )
                        })
                        .inner;
                    ui.add(egui::Label::new(&row.label).truncate())
                        .on_hover_text(&row.label);
                    checkbox
                });
                if activated(response, keyboard) {
                    *action = Some(Intent::Toggle(row.id));
                }
            }
        });
    // Selected IDs on other pages remain visible and removable without
    // changing the current page or the owning conversation.
    if loaded {
        for (&id, label) in &panel.selected.0 {
            if !panel.rows.iter().any(|row| row.id == id) {
                destination_row(ui, |ui| {
                    let button = ui.button(format!("Remove {}", chat_id_label(id)));
                    ui.add(egui::Label::new(label).truncate())
                        .on_hover_text(label);
                    if activated(button, keyboard) {
                        *action = Some(Intent::Remove(id));
                    }
                });
            }
        }
    }
    ui.horizontal_wrapped(|ui| {
        if activated(
            ui.add_enabled(
                loaded && panel.after.is_some(),
                egui::Button::new("First Inbox page"),
            ),
            keyboard,
        ) {
            *action = Some(Intent::Page(None));
        }
        if let Some(next) = panel.next
            && activated(
                ui.add_enabled(loaded, egui::Button::new("Next Inbox page")),
                keyboard,
            )
        {
            *action = Some(Intent::Page(Some(next)));
        }
        if loaded && panel.notice.is_some() && activated(ui.button("Refresh Inbox page"), keyboard)
        {
            *action = Some(Intent::Page(panel.after));
        }
    });
    let review = ui.add_enabled(
        loaded && panel.armed && panel.selected.ready(),
        egui::Button::new("Review destinations"),
    );
    if activated(review, keyboard) {
        *action = Some(Intent::Review);
    }
}

fn label_valid(label: &str) -> bool {
    !label.trim().is_empty()
        && label.len() <= LABEL_BYTES
        && !label
            .chars()
            .any(|ch| ch.is_control() || matches!(ch, '\u{2028}' | '\u{2029}'))
}

fn chat_id_label(chat: ConversationId) -> String {
    format!("Local chat {chat}")
}

fn choices(
    rows: Vec<wasabi_backend::inbox_state::ChatSummary>,
    source: ConversationId,
) -> Vec<Choice> {
    let mut seen = BTreeSet::new();
    rows.into_iter()
        .take(PAGE)
        .filter_map(|row| {
            (row.id > 0
                && row.id != source
                && !row.preferences.archived
                && label_valid(&row.label)
                && seen.insert(row.id))
            .then_some(Choice {
                id: row.id,
                label: row.label,
            })
        })
        .collect()
}

fn exact_review(targets: &[ForwardBatchTarget], expected: &[ConversationId]) -> bool {
    targets.len() == expected.len()
        && (MIN..=MAX).contains(&targets.len())
        && targets
            .iter()
            .zip(expected)
            .all(|(target, &id)| target.conversation == id && label_valid(&target.title))
}

fn exact_copies(copies: &[ForwardBatchCopy], expected: &[ConversationId]) -> bool {
    let mut distinct = BTreeSet::new();
    copies.len() == expected.len()
        && (MIN..=MAX).contains(&copies.len())
        && copies.iter().zip(expected).all(|(row, &id)| {
            row.conversation == id && row.message > 0 && distinct.insert(row.message)
        })
}

fn isolate_repeats(ctx: &Context) {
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
}

fn activation(ctx: &Context) -> (bool, bool) {
    ctx.input(|input| {
        let fresh = !input.key_pressed(Key::Tab)
            && !input.events.iter().any(|event| matches!(event, Event::Ime(_)))
            && input.events.iter().any(|event| {
                matches!(event, Event::Key { key: Key::Enter | Key::Space, pressed: true, repeat: false, modifiers, .. }
                    if modifiers.matches_exact(Modifiers::NONE))
            });
        let neutral = !input.key_down(Key::Enter) && !input.key_down(Key::Space)
            && !input.pointer.primary_down() && !input.pointer.secondary_down()
            && !input.events.iter().any(|event| matches!(event,
                Event::Key { key: Key::Enter | Key::Space, .. }
                | Event::PointerButton { button: PointerButton::Primary | PointerButton::Secondary, .. }
                | Event::Ime(_)
            ));
        (fresh, neutral)
    })
}

fn activated(response: Response, fresh: bool) -> bool {
    response.clicked_by(PointerButton::Primary)
        || (fresh && response.clicked() && response.has_focus() && !response.gained_focus())
}

impl DurableText {
    pub(crate) fn workspace_forward_batch_open(&self) -> bool {
        self.forward_batch.open()
    }

    fn forward_batch_scope(&self, ctx: &Context, model: &Model, visible: bool) -> Option<Scope> {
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
            || self.message_info_open()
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

    fn project_verified_forward_batch(&mut self, copies: Vec<ForwardBatchCopy>) {
        self.controls.mark_inbox_dirty();
        for copy in copies {
            let Ok(chat) = u64::try_from(copy.conversation) else {
                continue;
            };
            self.controls.refresh_summary(chat);
            if let Some(state) = self.chats.get_mut(&chat) {
                // No reveal, jump, notice or selected-target change.
                state.refresh = true;
            }
        }
    }

    pub(crate) fn prune_forward_batch(&mut self, ctx: &Context, model: &Model, visible: bool) {
        let scope = self.forward_batch_scope(ctx, model, visible);
        self.forward_batch.synchronize(scope, ctx);
        self.forward_batch.release_keys(ctx);
        if let Some(panel) = &self.forward_batch.panel
            && !self.exact_forward_batch_source(model, panel.target)
        {
            self.forward_batch.close(ctx);
        }
        if let Some(copies) = self.forward_batch.drain(ctx) {
            self.project_verified_forward_batch(copies);
        }
    }

    pub(crate) fn prepare_forward_batch_menu(
        &mut self,
        ctx: &Context,
        model: &Model,
        visible: bool,
    ) -> Option<Visit> {
        self.prune_forward_batch(ctx, model, visible);
        self.forward_batch
            .visit
            .filter(|_| self.forward_batch.available())
    }

    fn verified_forward_batch_target(
        &self,
        visit: Visit,
        chat: u64,
        row: &crate::model::Message,
        kind: Entry,
    ) -> Option<Target> {
        let message = MessageId::try_from(row.id).ok()?;
        if u64::try_from(visit.scope.chat).ok() != Some(chat)
            || message <= 0
            || self.displayed_delivery(row.id).is_none()
            || (kind == Entry::ReviewNew
                && (self.is_canceled_locally(row.id)
                    || self.is_image(row.id)
                    || row.text.trim().is_empty()))
        {
            return None;
        }
        Some(Target {
            visit,
            message,
            kind,
        })
    }

    pub(crate) fn forward_batch_target(
        &self,
        visit: Visit,
        chat: u64,
        row: &crate::model::Message,
    ) -> Option<Target> {
        let kind = if self.forward_batch.recovery.is_some() {
            Entry::CheckPrevious
        } else {
            Entry::ReviewNew
        };
        self.verified_forward_batch_target(visit, chat, row, kind)
    }

    fn exact_forward_batch_source(&self, model: &Model, source: Target) -> bool {
        model.active_chat().is_some_and(|chat| {
            chat.messages.iter().any(|row| {
                self.verified_forward_batch_target(source.visit, chat.id, row, source.kind)
                    == Some(source)
            })
        })
    }

    pub(crate) fn begin_forward_batch(
        &mut self,
        ctx: &Context,
        model: &Model,
        visible: bool,
        source: Target,
    ) {
        self.prune_forward_batch(ctx, model, visible);
        if self.exact_forward_batch_source(model, source) {
            self.forward_batch.begin(&self.app, source, ctx);
        }
    }

    pub(crate) fn show_forward_batch_cover(&mut self, ctx: &Context, palette: shell::Palette) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(palette.canvas))
            .show(ctx, |_| {});
        if let Some(copies) = self.forward_batch.show(&self.app, ctx) {
            self.project_verified_forward_batch(copies);
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_for_workspace_forward_batch_for_test(&self, chat: i64) {
        self.app.conversation_summary(chat).unwrap().wait().unwrap();
    }
}

#[cfg(test)]
mod tests;
