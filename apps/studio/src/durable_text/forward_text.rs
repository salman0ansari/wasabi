//! SQLite Forward Text dialog backed by the versioned local Store actor.
//! The existing inbox stays put.

use eframe::egui::{self, Context, Event, Id, Key, Modifiers, RichText};
use wasabi_backend::{
    ConversationId, Error as StoreError, MessageId,
    application::{Error, LocalApplication, Ticket},
    forward_text::{
        ForwardDestination, ForwardOutcome, ForwardReceipt, ForwardSource, ForwardText,
    },
    inbox_state::{Cursor, Filter, Page},
};

const PAGE: usize = 16;
const LABEL_BYTES: usize = 160;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct ForwardVisit {
    chat: ConversationId,
    selection: u64,
}

impl ForwardVisit {
    /// Future caller supplies verified ordinary Inbox mode for this active
    /// conversation, not Archive, search context, sample mode or another modal.
    pub(crate) fn inbox(chat: u64, selection: u64, ordinary_inbox: bool) -> Option<Self> {
        let chat = ConversationId::try_from(chat).ok().filter(|id| *id > 0)?;
        ordinary_inbox.then_some(Self { chat, selection })
    }
}

/// Event for an authoritative local-timeline refresh, not a navigation intent.
pub(crate) struct Forwarded {
    pub(crate) chat: ConversationId,
    pub(crate) message: MessageId,
    pub(crate) already_stored: bool,
}

#[derive(Clone)]
struct Target {
    id: ConversationId,
    label: String,
}

struct Frozen {
    source: ForwardSource,
    destination: ForwardDestination,
    target: Target,
    key: String,
    now_ms: i64,
}

impl Frozen {
    fn request(&self) -> ForwardText<'_> {
        ForwardText {
            source: self.source,
            destination: self.destination,
            request_key: &self.key,
            now_ms: self.now_ms,
        }
    }
}

enum Pending {
    Source(Ticket<ForwardSource>),
    Inbox(Ticket<Page>),
    Destination(Ticket<ForwardDestination>),
    Write(Ticket<ForwardOutcome>),
    Receipt(Ticket<ForwardReceipt>),
}

enum Answer {
    Source(Result<ForwardSource, Error>),
    Inbox(Result<Page, Error>),
    Destination(Result<ForwardDestination, Error>),
    Write(Result<ForwardOutcome, Error>),
    Receipt(Result<ForwardReceipt, Error>),
}

impl Pending {
    fn poll(&self) -> Option<Answer> {
        match self {
            Self::Source(ticket) => ticket.poll().map(Answer::Source),
            Self::Inbox(ticket) => ticket.poll().map(Answer::Inbox),
            Self::Destination(ticket) => ticket.poll().map(Answer::Destination),
            Self::Write(ticket) => ticket.poll().map(Answer::Write),
            Self::Receipt(ticket) => ticket.poll().map(Answer::Receipt),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Source,
    Inbox,
    Destination,
    Review,
    Sending,
    Uncertain,
    CheckingReceipt,
    ConfirmExactRetry,
    Done,
    Refused,
}

impl Phase {
    fn keep_frozen_when_hidden(self) -> bool {
        matches!(
            self,
            Self::Sending | Self::Uncertain | Self::CheckingReceipt | Self::ConfirmExactRetry
        )
    }
}

struct Session {
    visit: ForwardVisit,
    message: MessageId,
    visible: bool,
    phase: Phase,
    pending: Option<Pending>,
    source: Option<ForwardSource>,
    rows: Vec<Target>,
    after: Option<Cursor>,
    next: Option<Cursor>,
    highlight: Option<usize>,
    refocus_chooser: bool,
    footer: Vec<Id>,
    target: Option<(Target, Option<ForwardDestination>)>,
    frozen: Option<Frozen>,
    notice: Option<&'static str>,
    review_focus: bool,
    review_armed: bool,
}

impl Session {
    fn request_page(&mut self, app: &LocalApplication, after: Option<Cursor>) {
        if self.pending.is_some() {
            return;
        }
        self.phase = Phase::Inbox;
        // Clear stale candidates until the new authoritative page settles.
        self.rows.clear();
        self.next = None;
        self.highlight = None;
        self.refocus_chooser = false;
        self.target = None;
        self.after = after;
        self.notice = None;
        match app.inbox_page(Filter::Inbox, after, PAGE) {
            Ok(ticket) => self.pending = Some(Pending::Inbox(ticket)),
            Err(_) => self.notice = Some("Couldn't request Inbox chats. Try again."),
        }
    }

    fn choose(&mut self, app: &LocalApplication, id: ConversationId) {
        if self.phase != Phase::Inbox || self.pending.is_some() || self.source.is_none() {
            return;
        }
        let Some(target) = self.rows.iter().find(|row| row.id == id).cloned() else {
            return;
        };
        match app.forward_destination(id) {
            Ok(ticket) => {
                self.target = Some((target, None));
                self.pending = Some(Pending::Destination(ticket));
                self.phase = Phase::Destination;
                self.notice = None;
            }
            Err(_) => self.notice = Some("Couldn't verify that Inbox chat."),
        }
    }

    fn write(&mut self, app: &LocalApplication) {
        let Some(request) = &self.frozen else {
            return;
        };
        match app.enqueue_forward_text(request.request()) {
            Ok(ticket) => {
                self.pending = Some(Pending::Write(ticket));
                self.phase = Phase::Sending;
                self.notice = None;
            }
            Err(Error::QueueFull) => {
                self.phase = Phase::Uncertain;
                self.notice = Some(
                    "The queue was full; no forward was accepted. Check saved status before retrying.",
                );
            }
            Err(_) => {
                self.phase = Phase::Uncertain;
                self.notice = Some("Couldn't submit the local forward. Check saved status.");
            }
        }
    }

    fn check(&mut self, app: &LocalApplication) {
        if self.pending.is_some() || self.phase != Phase::Uncertain {
            return;
        }
        let Some(frozen) = &self.frozen else {
            return;
        };
        match app.forward_receipt(frozen.request()) {
            Ok(ticket) => {
                self.pending = Some(Pending::Receipt(ticket));
                self.phase = Phase::CheckingReceipt;
                self.notice = None;
            }
            Err(_) => self.notice = Some("Couldn't verify saved status. Nothing was retried."),
        }
    }

    fn settled(&mut self, message: MessageId, already_stored: bool) -> Option<Forwarded> {
        if message <= 0 {
            self.phase = Phase::Uncertain;
            self.notice = Some("The saved result couldn't be verified. Nothing was retried.");
            return None;
        }
        let frozen = self.frozen.take()?;
        self.phase = Phase::Done;
        self.notice = Some(if already_stored {
            "Already stored locally."
        } else {
            "Queued locally."
        });
        Some(Forwarded {
            chat: frozen.target.id,
            message,
            already_stored,
        })
    }

    fn observe(&mut self, app: &LocalApplication) -> Option<Forwarded> {
        let answer = self.pending.as_ref()?.poll()?;
        self.pending = None;
        match answer {
            Answer::Source(Ok(source)) => {
                self.source = Some(source);
                self.request_page(app, None);
            }
            Answer::Source(Err(_)) => {
                self.phase = Phase::Refused;
                self.notice = Some("This message isn't available to forward as plain text.");
            }
            Answer::Inbox(Ok(page)) => match inbox_rows(page) {
                Some((rows, next)) => {
                    self.rows = rows;
                    self.next = next;
                    self.highlight = (!self.rows.is_empty()).then_some(0);
                }
                None => self.notice = Some("Couldn't verify these Inbox chats. Try again."),
            },
            Answer::Inbox(Err(_)) => self.notice = Some("Couldn't read Inbox chats. Try again."),
            Answer::Destination(Ok(destination)) => {
                if let Some((_, token)) = &mut self.target {
                    *token = Some(destination);
                    self.phase = Phase::Review;
                    self.review_focus = true;
                    self.review_armed = false;
                }
            }
            Answer::Destination(Err(_)) => {
                self.target = None;
                self.phase = Phase::Inbox;
                self.notice = Some("That chat isn't available in Inbox. Choose a chat again.");
            }
            Answer::Write(Ok(ForwardOutcome::QueuedLocally { message })) => {
                return self.settled(message, false);
            }
            Answer::Write(Ok(ForwardOutcome::AlreadyStored { message })) => {
                return self.settled(message, true);
            }
            Answer::Write(Err(Error::Local(
                StoreError::Conflict | StoreError::MissingReference | StoreError::Invalid(_),
            ))) => {
                // These exact draft Store branches reject before writing.
                self.phase = Phase::Refused;
                self.frozen = None;
                self.notice = Some("The source or Inbox chat changed. Nothing was forwarded.");
            }
            Answer::Write(Err(_)) => {
                self.phase = Phase::Uncertain;
                self.notice = Some(
                    "The local result is unverified. Check saved status; nothing has been retried.",
                );
            }
            Answer::Receipt(Ok(ForwardReceipt::Stored { message })) => {
                return self.settled(message, true);
            }
            Answer::Receipt(Ok(ForwardReceipt::Missing)) if self.visible => {
                self.phase = Phase::ConfirmExactRetry;
                self.review_focus = true;
                self.review_armed = false;
                self.notice =
                    Some("No matching forward was stored. Reconfirm to try the same request.");
            }
            Answer::Receipt(Ok(ForwardReceipt::Missing)) => {
                self.phase = Phase::Uncertain;
                self.notice = Some("Check saved status in the active chat before retrying.");
            }
            Answer::Receipt(Err(Error::Local(StoreError::Conflict))) => {
                self.phase = Phase::Uncertain;
                self.notice = Some(
                    "The saved status conflicts with a different local request. Nothing was retried.",
                );
            }
            Answer::Receipt(Err(_)) => {
                self.phase = Phase::Uncertain;
                self.notice = Some("Saved status couldn't be verified. Nothing was retried.");
            }
        }
        None
    }
}

fn inbox_rows(page: Page) -> Option<(Vec<Target>, Option<Cursor>)> {
    if page.rows.len() > PAGE {
        return None;
    }
    let mut rows: Vec<Target> = Vec::with_capacity(page.rows.len());
    for row in page.rows {
        if row.id <= 0
            || row.preferences.archived
            || row.label.trim().is_empty()
            || row.label.len() > LABEL_BYTES
            || row.label.chars().any(char::is_control)
            || rows.iter().any(|target| target.id == row.id)
        {
            return None;
        }
        rows.push(Target {
            id: row.id,
            label: row.label,
        });
    }
    Some((rows, page.next))
}

enum Intent {
    Choose(ConversationId),
    First,
    Next,
    Refresh,
    Back,
    Confirm,
    Check,
    Close,
}

/// One controller per live DurableText / LocalApplication pair. The original
/// frame scope cannot be steered by a late reply; only an explicit new open
/// may recover an unresolved attempt for the exact same original message.
pub(crate) struct ForwardDialog {
    nonce: u128,
    sequence: u64,
    session: Option<Session>,
    complete: Option<Forwarded>,
}

impl ForwardDialog {
    pub(crate) fn new(nonce: u128) -> Self {
        Self {
            nonce,
            sequence: 0,
            session: None,
            complete: None,
        }
    }

    pub(crate) fn is_open(&self) -> bool {
        self.session.as_ref().is_some_and(|session| session.visible)
    }

    pub(crate) fn begin(
        &mut self,
        app: &LocalApplication,
        visit: ForwardVisit,
        message: u64,
    ) -> bool {
        let Ok(message) = MessageId::try_from(message) else {
            return false;
        };
        if message <= 0 || self.nonce == 0 || self.is_open() || self.complete.is_some() {
            return false;
        }
        if let Some(session) = &mut self.session
            && session.phase.keep_frozen_when_hidden()
        {
            if session.visit.chat != visit.chat || session.message != message {
                return false;
            }
            // Reopening is a foreground ownership decision, not retry consent.
            session.visit = visit;
            session.visible = true;
            return true;
        }
        let pending = app
            .forward_source(visit.chat, message)
            .ok()
            .map(Pending::Source);
        let phase = if pending.is_some() {
            Phase::Source
        } else {
            Phase::Refused
        };
        self.session = Some(Session {
            visit,
            message,
            visible: true,
            phase,
            pending,
            source: None,
            rows: Vec::new(),
            after: None,
            next: None,
            highlight: None,
            refocus_chooser: false,
            footer: Vec::new(),
            target: None,
            frozen: None,
            notice: (phase == Phase::Refused).then_some("Couldn't check the selected message."),
            review_focus: false,
            review_armed: false,
        });
        true
    }

    pub(crate) fn poll(&mut self, app: &LocalApplication, live: Option<ForwardVisit>) -> bool {
        let Some(session) = &mut self.session else {
            return false;
        };
        if Some(session.visit) != live {
            if !session.phase.keep_frozen_when_hidden() {
                self.session = None;
                return true;
            }
            session.visible = false;
            if session.phase == Phase::ConfirmExactRetry {
                session.phase = Phase::Uncertain;
            }
        }
        let waiting = session.pending.is_some();
        if let Some(done) = session.observe(app) {
            self.complete = Some(done);
        }
        if !session.visible && !session.phase.keep_frozen_when_hidden() {
            self.session = None;
        }
        waiting
    }

    pub(crate) fn take_completed(&mut self) -> Option<Forwarded> {
        self.complete.take()
    }

    fn confirm(&mut self, app: &LocalApplication, now_ms: Option<i64>) {
        let Some(session) = &mut self.session else {
            return;
        };
        if !session.visible || session.pending.is_some() {
            return;
        }
        match session.phase {
            Phase::Review => {
                let (Some(source), Some((target, Some(destination)))) =
                    (session.source, session.target.clone())
                else {
                    return;
                };
                let Some(now_ms) = now_ms.filter(|time| *time >= 0) else {
                    session.notice = Some("Couldn't start the local request clock.");
                    return;
                };
                let Some(sequence) = self.sequence.checked_add(1) else {
                    session.notice = Some("The local forward request space is full.");
                    return;
                };
                self.sequence = sequence;
                session.frozen = Some(Frozen {
                    source,
                    destination,
                    target,
                    key: format!("forward-local:{:032x}:{sequence:016x}", self.nonce),
                    now_ms,
                });
                session.write(app);
            }
            // Only an authoritative Missing response creates this phase.
            Phase::ConfirmExactRetry => session.write(app),
            _ => {}
        }
    }

    fn handle(&mut self, app: &LocalApplication, intent: Intent, now_ms: Option<i64>) {
        if matches!(intent, Intent::Confirm) {
            self.confirm(app, now_ms);
            return;
        }
        let Some(session) = &mut self.session else {
            return;
        };
        if !session.visible {
            return;
        }
        match intent {
            Intent::Choose(id) => session.choose(app, id),
            Intent::First if session.phase == Phase::Inbox => session.request_page(app, None),
            Intent::Next if session.phase == Phase::Inbox => {
                if let Some(next) = session.next {
                    session.request_page(app, Some(next));
                }
            }
            Intent::Refresh if session.phase == Phase::Inbox => {
                session.request_page(app, session.after)
            }
            Intent::Back if session.phase == Phase::Review => {
                session.phase = Phase::Inbox;
                session.target = None;
                session.notice = None;
            }
            Intent::Check => session.check(app),
            Intent::Close => {
                if session.phase.keep_frozen_when_hidden() {
                    session.visible = false;
                    // Hiding a checked-but-unsubmitted retry revokes that UI
                    // confirmation; checking again is still read-only.
                    if session.phase == Phase::ConfirmExactRetry {
                        session.phase = Phase::Uncertain;
                    }
                } else {
                    self.session = None;
                }
            }
            _ => {}
        }
    }

    pub(crate) fn show(
        &mut self,
        app: &LocalApplication,
        ctx: &Context,
        live: Option<ForwardVisit>,
        now_ms: Option<i64>,
    ) {
        let Some(session) = &mut self.session else {
            return;
        };
        if !session.visible || Some(session.visit) != live {
            return;
        }

        // egui treats a focused widget's Enter/Space press as a click,
        // including repeats. Strip only these repeats before *any* Forward
        // widget is rendered: Inbox, pending, Review and receipt controls must
        // all require a fresh activation. Preserve releases and pointer input.
        ctx.input_mut(|input| input.events.retain(|event| !is_activation_repeat(event)));
        let (mut intent, keyboard_row) = chooser_keyboard(session, ctx);
        let restore_chooser_focus = keyboard_row.is_none()
            && std::mem::take(&mut session.refocus_chooser)
            && ctx.memory(|memory| memory.focused().is_none());
        let mut footer = Vec::with_capacity(4);
        let review = matches!(session.phase, Phase::Review | Phase::ConfirmExactRetry);
        let confirm_ready = review && session.review_armed;
        // A target selection must not transfer a held key or pointer press
        // into Confirm. Observe a neutral frame before enabling the button.
        let arm_after_paint = review && !session.review_armed && confirmation_released(ctx);
        let modal = egui::Modal::new(Id::new("sqlite-forward-text")).show(ctx, |ui| {
            ui.set_width((ctx.screen_rect().width() - 60.).clamp(270., 392.));
            ui.heading("Forward text");
            ui.weak("Queue a copy in this SQLite profile. Nothing is sent.");
            ui.add_space(6.);
            if let Some(notice) = session.notice {
                ui.label(notice);
            }
            match session.phase {
                Phase::Source => {
                    ui.spinner();
                    ui.label("Checking the selected message…");
                }
                Phase::Inbox => {
                    ui.label("Choose one Inbox chat");
                    if session.pending.is_some() {
                        ui.spinner();
                    } else if session.rows.is_empty() && session.notice.is_none() {
                        ui.weak("No Inbox chats on this page.");
                    }
                    egui::ScrollArea::vertical()
                        .max_height(260.)
                        .show(ui, |ui| {
                            for (index, row) in session.rows.iter().enumerate() {
                                let duplicate = session
                                    .rows
                                    .iter()
                                    .any(|other| other.id != row.id && other.label == row.label);
                                let mut label = row.label.clone();
                                if row.id == session.visit.chat {
                                    label.push_str(" · This chat");
                                }
                                if duplicate {
                                    label.push_str(&format!(" · Local chat {}", row.id));
                                }
                                let accessible = if duplicate {
                                    label.clone()
                                } else {
                                    format!("{label} · Local chat {}", row.id)
                                };
                                let selected = session.highlight == Some(index);
                                let response = ui
                                    .push_id(row.id, |ui| ui.selectable_label(selected, label))
                                    .inner;
                                response.widget_info(|| {
                                    egui::WidgetInfo::selected(
                                        egui::WidgetType::SelectableLabel,
                                        true,
                                        selected,
                                        accessible.as_str(),
                                    )
                                });
                                if restore_chooser_focus && selected {
                                    response.request_focus();
                                }
                                if keyboard_row == Some(row.id)
                                    && !ui.clip_rect().contains_rect(response.rect)
                                {
                                    response.scroll_to_me(None);
                                }
                                if response
                                    .on_hover_text(format!("Local chat {}", row.id))
                                    .clicked()
                                {
                                    intent = Some(Intent::Choose(row.id));
                                }
                            }
                        });
                    ui.horizontal(|ui| {
                        if session.pending.is_none() {
                            if session.after.is_some() {
                                let first = ui.button("First page");
                                footer.push(first.id);
                                if first.clicked() {
                                    intent = Some(Intent::First);
                                }
                            }
                            if session.next.is_some() {
                                let next = ui.button("Next page");
                                footer.push(next.id);
                                if next.clicked() {
                                    intent = Some(Intent::Next);
                                }
                            }
                            if session.notice.is_some() {
                                let refresh = ui.button("Refresh Inbox chats");
                                footer.push(refresh.id);
                                if refresh.clicked() {
                                    intent = Some(Intent::Refresh);
                                }
                            }
                        }
                    });
                }
                Phase::Destination => {
                    ui.spinner();
                    ui.label("Verifying the selected Inbox chat…");
                }
                Phase::Review | Phase::ConfirmExactRetry => {
                    if let Some((target, _)) = &session.target {
                        ui.label(RichText::new(format!("To: {}", target.label)).strong());
                        ui.weak(format!("Local chat {}", target.id));
                    }
                    if session.phase == Phase::Review
                        && ui.button("Choose a different chat").clicked()
                    {
                        intent = Some(Intent::Back);
                    }
                    let label = if session.phase == Phase::Review {
                        "Confirm local forward"
                    } else {
                        "Reconfirm same forward"
                    };
                    if ui
                        .push_id("explicit-forward-confirm", |ui| {
                            ui.add_enabled(confirm_ready, egui::Button::new(label))
                                .clicked()
                        })
                        .inner
                    {
                        intent = Some(Intent::Confirm);
                    }
                }
                Phase::Sending => {
                    ui.spinner();
                    ui.label("Saving the local forward…");
                }
                Phase::Uncertain => {
                    if ui.button("Check saved status").clicked() {
                        intent = Some(Intent::Check);
                    }
                }
                Phase::CheckingReceipt => {
                    ui.spinner();
                    ui.label("Checking saved status without writing…");
                }
                Phase::Done | Phase::Refused => {}
            }
            ui.add_space(6.);
            let label = if session.phase.keep_frozen_when_hidden() {
                "Close"
            } else {
                "Cancel"
            };
            let close = ui.button(if session.phase == Phase::Done {
                "Done"
            } else {
                label
            });
            if session.phase == Phase::Inbox {
                footer.push(close.id);
            }
            if std::mem::take(&mut session.review_focus) {
                close.request_focus();
            }
            if close.clicked() {
                intent = Some(Intent::Close);
            }
        });
        session.footer = footer;
        if arm_after_paint {
            session.review_armed = true;
            ctx.request_repaint();
        }
        // The invisible backdrop is not a keyboard button. Keep pointer
        // dismiss and the same top-modal Escape ownership as egui::Modal.
        if modal
            .backdrop_response
            .clicked_by(egui::PointerButton::Primary)
            || (modal.is_top_modal
                && !modal.any_popup_open
                && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)))
        {
            intent = Some(Intent::Close);
        }
        if let Some(intent) = intent {
            self.handle(app, intent, now_ms);
            ctx.request_repaint();
        }
    }
}

fn confirmation_released(ctx: &Context) -> bool {
    ctx.input(|input| {
        !input.key_down(Key::Enter)
            && !input.key_down(Key::Space)
            && !input.pointer.primary_down()
            && !input.events.iter().any(|event| {
                matches!(
                    event,
                    Event::Key {
                        key: Key::Enter | Key::Space,
                        ..
                    } | Event::PointerButton {
                        button: egui::PointerButton::Primary,
                        ..
                    }
                )
            })
    })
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

fn chooser_keyboard(
    session: &mut Session,
    ctx: &Context,
) -> (Option<Intent>, Option<ConversationId>) {
    if session.phase != Phase::Inbox || session.pending.is_some() || session.rows.is_empty() {
        return (None, None);
    }
    // Native Tab and pointer gestures keep ownership of actual controls.
    if ctx.input(|input| {
        input.key_pressed(Key::Tab) || input.pointer.any_pressed() || input.pointer.any_released()
    }) {
        session.refocus_chooser = false;
        return (None, None);
    }
    let length = session.rows.len();
    let at = session.highlight.unwrap_or(0);
    let moved = ctx.input_mut(|input| {
        if input.consume_key(Modifiers::NONE, Key::ArrowDown) {
            Some((at + 1).min(length - 1))
        } else if input.consume_key(Modifiers::NONE, Key::ArrowUp) {
            Some(at.saturating_sub(1))
        } else {
            None
        }
    });
    if moved.is_some() {
        session.highlight = moved;
        session.refocus_chooser = true;
        // egui already read the raw arrow event for directional focus in
        // begin_pass. If we focus a row now, end_pass would move a second
        // time, possibly into Cancel. Leave no directional anchor in this
        // pass; assign real focus to the highlighted row on the next pass.
        ctx.memory_mut(|memory| {
            if let Some(id) = memory.focused() {
                memory.surrender_focus(id);
            }
        });
        ctx.request_repaint();
    }
    let keyboard_row = moved
        .and_then(|index| session.rows.get(index))
        .map(|target| target.id);
    let footer_has_focus =
        ctx.memory(|memory| session.footer.iter().any(|id| memory.has_focus(*id)));
    if footer_has_focus {
        return (None, keyboard_row);
    }
    let enter = ctx.input(|input| {
        input.events.iter().any(|event| {
            matches!(
                event,
                Event::Key { key: Key::Enter, pressed: true, repeat: false, modifiers, .. }
                    if modifiers.matches_exact(Modifiers::NONE)
            )
        })
    });
    let choice = if enter && ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Enter)) {
        session
            .highlight
            .and_then(|index| session.rows.get(index))
            .map(|target| Intent::Choose(target.id))
    } else {
        None
    };
    (choice, keyboard_row)
}

impl super::DurableText {
    pub(crate) fn forward_dialog_open(&self) -> bool {
        self.forward_text.is_open()
    }

    fn forward_visit(
        &self,
        ctx: &Context,
        model: &crate::model::Model,
        visible: bool,
    ) -> Option<ForwardVisit> {
        let chat = model.active_id()?;
        let other_dialog = self.image_dialog_open()
            || self.group_dialog_open()
            || self.new_chat_dialog_open()
            || self.message_stars_open()
            || self.queued_mutation_open()
            || crate::timeline::dialog_open(ctx)
            || crate::command_palette::is_open(ctx);
        let ordinary_inbox = visible
            && self.archive_contains(chat, false)
            && !self.controls.applying()
            && !self.broken
            && !other_dialog
            && model.query.trim().is_empty()
            && !crate::timeline::find_open(ctx, chat)
            && self
                .context_chat(chat)
                .is_none_or(|(_, anchor)| anchor.is_none())
            && !self.history_pending(chat)
            && !ctx.input(|input| input.viewport().close_requested());
        ForwardVisit::inbox(
            chat,
            crate::shell::selection_generation(ctx),
            ordinary_inbox,
        )
    }

    pub(crate) fn may_forward_visible_text(
        &self,
        ctx: &Context,
        model: &crate::model::Model,
    ) -> bool {
        !self.forward_dialog_open() && self.forward_visit(ctx, model, true).is_some()
    }

    pub(crate) fn begin_forward_text(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        id: u64,
    ) {
        let Some(visit) = self.forward_visit(ctx, model, true) else {
            return;
        };
        let chat = self
            .context_chat(model.active)
            .map(|(chat, _)| chat)
            .or_else(|| model.chats.iter().find(|chat| chat.id == model.active));
        if !chat.is_some_and(|chat| chat.messages.iter().any(|row| row.id == id))
            || self.is_image(id)
            || self.is_canceled_locally(id)
        {
            return;
        }
        if self.forward_text.begin(&self.app, visit, id) {
            ctx.memory_mut(|memory| memory.close_popup());
            ctx.request_repaint();
        } else if let Some(state) = self.chats.get_mut(&model.active) {
            state.notice = Some("A previous local forward is still being checked.");
        }
    }

    pub(crate) fn poll_forward_text(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        visible: bool,
    ) {
        let visit = self.forward_visit(ctx, model, visible);
        if self.forward_text.poll(&self.app, visit) {
            ctx.request_repaint();
        }
        if let Some(saved) = self.forward_text.take_completed()
            && saved.message > 0
            && let Ok(chat) = u64::try_from(saved.chat)
        {
            self.controls.mark_inbox_dirty();
            self.controls.refresh_summary(chat);
            if let Some(state) = self.chats.get_mut(&chat) {
                state.refresh = true;
                state.notice = Some(if saved.already_stored {
                    "Forward already stored locally."
                } else {
                    "Forward queued locally."
                });
            }
            // Do not change Model::active, jump target, reading position,
            // draft, query, star or favourite state as a side effect.
            ctx.request_repaint();
        }
    }

    pub(crate) fn show_forward_text(
        &mut self,
        ctx: &Context,
        model: &crate::model::Model,
        visible: bool,
    ) {
        let visit = self.forward_visit(ctx, model, visible);
        self.forward_text
            .show(&self.app, ctx, visit, super::now_millis());
    }
}

#[cfg(test)]
mod tests;
