//! Exact settings review shared by archive, pin and mute. An SDK return
//! never substitutes for an authenticated setting observation.
use std::{
    collections::BTreeMap,
    sync::atomic::Ordering,
    time::{SystemTime, UNIX_EPOCH},
};

use eframe::egui::{self, Context, Event, Id, Key, Modifiers, PointerButton, Response};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::inbox_settings::{
        AuthorizedSetting, EIGHT_HOURS_MS, Entry, Field, Page, Setting, SettingChoice, WEEK_MS,
    },
};

use crate::{
    durable_text::DurableText,
    whatsapp_link::wire::{InboxObservation, ObservedField, Scope, SettingOutcome},
};

use super::{REDRAW, Session, Visit, account};

pub(super) struct Target {
    chat: u64,
    peer: Scope,
    group: bool,
    title: String,
    choices: [SettingChoice; 4],
    archived: Option<bool>,
    pinned: Option<bool>,
    muted: Option<bool>,
    read_mark: Option<bool>,
    mute_until_ms: Option<i64>,
}

impl Target {
    pub(super) fn from_row(chat: u64, row: &Entry) -> Self {
        Self {
            chat,
            peer: row.peer,
            group: row.group,
            title: row.title.clone(),
            choices: [
                row.choice(Field::Archive),
                row.choice(Field::Pin),
                row.choice(Field::Mute),
                row.choice(Field::Read),
            ],
            archived: row.archived,
            pinned: row.pinned,
            muted: row.muted,
            read_mark: row.read_mark,
            mute_until_ms: row.mute_until_ms,
        }
    }

    fn current(&self, visit: Visit, durable: &DurableText) -> bool {
        durable.whatsapp_chat_route(self.chat).is_some_and(|route| {
            route.account == visit.account && route.peer == self.peer && route.group == self.group
        })
    }

    fn choice(&self, field: Field) -> SettingChoice {
        self.choices[(field as usize) - 1]
    }
}

#[derive(Clone, Copy)]
enum Intent {
    Archive(bool),
    Pin(bool),
    EightHours,
    OneWeek,
    Indefinite,
    Unmute,
    Read(bool),
}

impl Intent {
    fn verb(self) -> &'static str {
        match self {
            Self::Archive(true) => "Archive on WhatsApp",
            Self::Archive(false) => "Unarchive on WhatsApp",
            Self::Pin(true) => "Pin on WhatsApp",
            Self::Pin(false) => "Unpin on WhatsApp",
            Self::EightHours => "Mute for 8 hours on WhatsApp",
            Self::OneWeek => "Mute for 1 week on WhatsApp",
            Self::Indefinite => "Mute until unmuted on WhatsApp",
            Self::Unmute => "Unmute on WhatsApp",
            Self::Read(true) => "Mark read on WhatsApp",
            Self::Read(false) => "Mark unread on WhatsApp",
        }
    }

    fn field(self) -> Field {
        match self {
            Self::Archive(_) => Field::Archive,
            Self::Pin(_) => Field::Pin,
            Self::Read(_) => Field::Read,
            _ => Field::Mute,
        }
    }

    fn timed_ms(self) -> Option<i64> {
        match self {
            Self::EightHours => Some(EIGHT_HOURS_MS),
            Self::OneWeek => Some(WEEK_MS),
            _ => None,
        }
    }

    fn freeze(self) -> Option<Setting> {
        Some(match self {
            Self::Archive(value) => Setting::Archive(value),
            Self::Pin(value) => Setting::Pin(value),
            Self::Indefinite => Setting::MuteIndefinitely,
            Self::Unmute => Setting::Unmute,
            Self::Read(value) => Setting::Read(value),
            Self::EightHours | Self::OneWeek => {
                let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
                let now = i64::try_from(now.as_millis()).ok()?;
                Setting::MuteUntil(now.checked_add(self.timed_ms()?)?)
            }
        })
    }

    fn differs(self, target: &Target) -> bool {
        match self {
            Self::Archive(value) => target.archived != Some(value),
            Self::Pin(value) => target.pinned != Some(value),
            Self::Indefinite => target.muted != Some(true) || target.mute_until_ms != Some(-1),
            Self::Unmute => target.muted != Some(false),
            Self::Read(value) => target.read_mark != Some(value),
            Self::EightHours | Self::OneWeek => true,
        }
    }
}

enum Phase {
    Choose,
    Confirm(Intent),
    Authorizing(Intent, Setting, Ticket<AuthorizedSetting>),
    Refused(&'static str),
}

impl Phase {
    fn selected_field(&self) -> Option<Field> {
        match self {
            Self::Confirm(intent) | Self::Authorizing(intent, _, _) => Some(intent.field()),
            _ => None,
        }
    }
}

struct Review {
    visit: Visit,
    target: Target,
    phase: Phase,
    armed: bool,
}

struct Pending {
    field: Field,
    previous: SettingChoice,
    sequence: u64,
    note: &'static str,
}

#[derive(Default)]
pub(super) struct Flow {
    epoch: Option<u64>,
    review: Option<Review>,
    pending: BTreeMap<u64, Pending>,
    sending: Option<(u64, u64)>,
    note: Option<&'static str>,
}

#[derive(Clone, Copy)]
enum Click {
    None,
    Back,
    Choose(Intent),
    Confirm(Intent),
}

impl Flow {
    pub(super) fn dismiss(&mut self) {
        self.review = None;
    }

    pub(super) fn is_reviewing(&self) -> bool {
        self.review.is_some()
    }

    pub(super) fn can_review(&self, chat: u64) -> bool {
        self.sending.is_none() && !self.pending.contains_key(&chat)
    }

    pub(super) fn start(&mut self, ctx: &Context, visit: Visit, target: Target) {
        if self.can_review(target.chat) {
            self.note = None;
            self.review = Some(Review {
                visit,
                target,
                phase: Phase::Choose,
                armed: false,
            });
            ctx.request_repaint();
        }
    }

    pub(super) fn retire_if_setting_updated(&mut self, rows: &[InboxObservation]) {
        if self.review.as_ref().is_some_and(|review| {
            rows.iter().any(|row| {
                row.peer == review.target.peer
                    && row.group == review.target.group
                    && review.phase.selected_field().is_none_or(|field| {
                        field
                            == match row.field {
                                ObservedField::Archive => Field::Archive,
                                ObservedField::Pin => Field::Pin,
                                ObservedField::Mute => Field::Mute,
                                ObservedField::Read => Field::Read,
                            }
                    })
            })
        }) {
            self.dismiss();
            self.note = Some("WhatsApp settings changed. Review the saved chat again.");
        }
    }

    pub(super) fn observe(&mut self, page: &Page) {
        if page.incomplete {
            return;
        }
        for row in &page.rows {
            let Ok(chat) = u64::try_from(row.chat) else {
                continue;
            };
            if self.pending.get(&chat).is_some_and(|pending| {
                row.choice(pending.field)
                    .newer_observation(pending.previous)
            }) {
                self.pending.remove(&chat);
            }
        }
    }

    pub(super) fn status(&self, chat: u64) -> Option<&'static str> {
        self.pending.get(&chat).map(|p| p.note)
    }

    pub(super) fn general_note(&self) -> Option<&'static str> {
        self.note
    }

    pub(super) fn poll(&mut self, ctx: &Context, worker: &Session) -> bool {
        if self.epoch != Some(worker.epoch) {
            self.epoch = Some(worker.epoch);
            self.dismiss();
            self.pending.clear();
            self.sending = None;
            self.note = None;
        }
        if account(worker).is_none() {
            return false;
        }
        if let Ok((sequence, outcome)) = worker.setting_results.try_recv()
            && let Some((expected, chat)) = self.sending
            && sequence == expected
        {
            self.sending = None;
            match outcome {
                SettingOutcome::NotStarted => {
                    self.pending.remove(&chat);
                    self.note = Some("The link worker did not start the request.");
                }
                SettingOutcome::AwaitObservation | SettingOutcome::Unknown => {
                    if let Some(pending) = self
                        .pending
                        .get_mut(&chat)
                        .filter(|r| r.sequence == sequence)
                    {
                        pending.note = match outcome {
                            SettingOutcome::AwaitObservation => {
                                "Request finished; waiting for an observed WhatsApp setting."
                            }
                            _ => {
                                "Outcome unknown. Wasabi won’t retry. Waiting for an observed update."
                            }
                        };
                    }
                }
            }
            ctx.request_repaint();
            return true;
        }
        false
    }

    pub(super) fn show_review(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        worker: &Session,
        incomplete: bool,
    ) -> bool {
        let Some(mut review) = self.review.take() else {
            return true;
        };
        if !review.visit.current(ctx, durable, worker)
            || !review.target.current(review.visit, durable)
            || incomplete
            || worker.inbox_incomplete.load(Ordering::Acquire)
        {
            return true;
        }
        let modal = egui::Modal::new(Id::new(("whatsapp-setting-review", review.visit.view))).show(ctx, |ui| {
            ui.set_width(420.0);
            ui.heading("WhatsApp chat settings");
            ui.label(&review.target.title);
            ui.weak(format!("Saved chat #{}", review.target.chat));
            ui.label("These actions change this chat’s settings on your linked WhatsApp account. Studio’s settings stay separate.");
            let mut click = Click::None;
            match &review.phase {
                Phase::Choose => {
                    ui.weak("Choose one action to review.");
                    for options in [
                        &[Intent::Archive(true),Intent::Archive(false)][..],
                        &[Intent::Pin(true),Intent::Pin(false)][..],
                        &[Intent::Read(true),Intent::Read(false)][..],
                        &[Intent::EightHours,Intent::OneWeek,Intent::Indefinite,Intent::Unmute][..],
                    ] {
                        ui.horizontal_wrapped(|ui| {
                            for intent in options.iter().copied().filter(|i| i.differs(&review.target)) {
                                if ui.button(format!("{}…", intent.verb())).clicked() {
                                    click = Click::Choose(intent);
                                }
                            }
                        });
                    }
                }
                Phase::Confirm(intent) => {
                    ui.strong(intent.verb());
                    if intent.timed_ms().is_some() {
                        ui.label("The duration starts when you confirm. Wasabi sends one fixed expiry.");
                    }
                    if matches!(intent,Intent::Read(_)) {
                        ui.label("This synchronizes the chat mark across your linked devices. It does not send a message read receipt or change Studio’s unread count.");
                    }
                    ui.weak("The label changes only after an observed WhatsApp update. An unknown request isn’t retried.");
                    let button = ui.add_enabled(
                        review.armed && self.can_review(review.target.chat), egui::Button::new("Confirm on WhatsApp"),
                    );
                    if fresh_activation(ctx, &button) {
                        click = Click::Confirm(*intent);
                    }
                }
                Phase::Authorizing(intent, setting, _) => {
                    ui.strong(intent.verb());
                    if let Setting::MuteUntil(ms) = setting
                        && let Ok(time) = jiff::Timestamp::from_millisecond(*ms)
                    {
                        ui.label(format!("Requested expiry: {time}"));
                    }
                    ui.spinner();
                }
                Phase::Refused(note) => { ui.label(*note); }
            }
            if ui.button("Back to WhatsApp Inbox").clicked() { Click::Back } else { click }
        });
        // Dismissal always wins over an unclaimed local authorization.
        if modal.should_close() {
            ctx.request_repaint();
            return false;
        }
        match modal.inner {
            Click::Back => {
                ctx.request_repaint();
                return true;
            }
            Click::Choose(intent) => {
                review.phase = Phase::Confirm(intent);
                review.armed = false;
                self.review = Some(review);
                ctx.request_repaint();
                return true;
            }
            Click::Confirm(intent) => {
                review.phase = match intent.freeze() {
                    Some(setting) => match durable.authorize_linked_setting(
                        review.visit.account,
                        review.target.chat,
                        review.target.choice(setting.field()),
                        review.target.title.clone(),
                        setting,
                    ) {
                        Ok(ticket) => Phase::Authorizing(intent, setting, ticket),
                        Err(_) => Phase::Refused(
                            "Couldn’t read the reviewed chat. Nothing was submitted.",
                        ),
                    },
                    None => {
                        Phase::Refused("Couldn’t determine a mute expiry. Nothing was submitted.")
                    }
                };
                self.review = Some(review);
                ctx.request_repaint_after(REDRAW);
                return true;
            }
            Click::None => {}
        }

        if let Phase::Authorizing(_, setting, ticket) = &review.phase {
            match ticket.poll() {
                None => ctx.request_repaint_after(REDRAW),
                Some(Ok(plan))
                    if review.visit.current(ctx, durable, worker)
                        && review.target.current(review.visit, durable)
                        && !worker.inbox_incomplete.load(Ordering::Acquire)
                        && self.can_review(review.target.chat)
                        && (plan.peer, plan.group, plan.setting)
                            == (review.target.peer, review.target.group, *setting) =>
                {
                    let field = setting.field();
                    if let Some(sequence) = worker.change_setting(plan) {
                        self.sending = Some((sequence, review.target.chat));
                        self.pending.insert(
                            review.target.chat,
                            Pending {
                                field,
                                previous: review.target.choice(field),
                                sequence,
                                note: "Handed to the link worker; waiting for an observed setting.",
                            },
                        );
                        ctx.request_repaint();
                        return true;
                    }
                    review.phase =
                        Phase::Refused("Couldn’t hand off the request. It wasn’t submitted.");
                }
                Some(_) => {
                    review.phase = Phase::Refused(
                        "The chat or its observed setting changed. Nothing was submitted.",
                    );
                }
            }
        }
        if !review.armed
            && matches!(review.phase, Phase::Confirm(_))
            && ctx.input(|i| {
                !i.pointer.any_down()
                    && !i.key_down(Key::Enter)
                    && !i.key_down(Key::Space)
                    && i.raw.events.is_empty()
            })
        {
            review.armed = true;
            ctx.request_repaint();
        }
        self.review = Some(review);
        true
    }
}

fn fresh_activation(ctx: &Context, response: &Response) -> bool {
    response.enabled() && (response.clicked_by(PointerButton::Primary)
        || (response.has_focus() && !response.gained_focus()
            && ctx.input(|input| input.events.iter().any(|event| matches!(
                event, Event::Key {key:Key::Enter | Key::Space, pressed:true, repeat:false, modifiers, ..}
                    if *modifiers==Modifiers::NONE
            )))))
}
