//! Saved linked text attempts and a separate, explicit unsent-draft review.
//! This never accesses a session worker or sends a WhatsApp request.
use std::time::Duration;

use eframe::egui::{self, Context, Id, Key};
use wasabi_backend::{
    application::Ticket,
    whatsapp_text::{
        compose_drafts::Route,
        send_review::{self, Cursor, Filter, Status, restore},
    },
};

use crate::{
    model::Model,
    shell,
    whatsapp_link::{fresh_link_activation, wire},
};

use super::DurableText;

pub(super) const ACTION: &str = "Saved send status…";
const WAIT: Duration = Duration::from_millis(45);

#[derive(Clone, Copy, PartialEq, Eq)]
struct Visit {
    window: u64,
    actor: u128,
    selection: u64,
    chat: u64,
    route: Route,
}

impl Visit {
    fn at(ctx: &Context, app: &DurableText, model: &Model) -> Option<Self> {
        let chat = model.active_id()?;
        if !crate::inbox::inbox_scope_allows(ctx, app, chat)
            || !model.query.trim().is_empty()
            || crate::timeline::find_open(ctx, chat)
        {
            return None;
        }
        Some(Self {
            window: shell::view_session_id(ctx),
            actor: app.reading_scope_nonce(),
            selection: shell::selection_generation(ctx),
            chat,
            route: app.whatsapp_saved_route(chat)?,
        })
    }

    fn can_restore(self, ctx: &Context, app: &DurableText) -> bool {
        self.route.peer != self.route.account
            && crate::inbox::ordinary_linked_route(ctx, app, self.chat)
            && app.whatsapp_compose_route(self.chat) == Some(self.route)
            && app.context_chat(self.chat).is_none()
            && !app.history_pending(self.chat)
            && !app.linked_date_open(self.chat)
    }
}

struct View {
    visit: Visit,
    serial: u64,
    revision: u64,
    scroll: u64,
    filter: Filter,
    before: Option<Cursor>,
    screen: Screen,
    recovery: Option<Recovery>,
    armed: bool,
}

impl View {
    fn reread(&mut self) {
        self.revision = self.revision.wrapping_add(1);
        self.screen = Screen::Queued;
        self.recovery = None;
        self.armed = false;
    }
}

enum Screen {
    Queued,
    Loading,
    Ready(send_review::Page),
    Failed,
}

struct Read {
    serial: u64,
    revision: u64,
    ticket: Ticket<send_review::Page>,
}

enum Recovery {
    Reading(Ticket<restore::Review>),
    Ready(Box<restore::Preview>),
    Saving,
    Note(&'static str),
}

struct Write {
    serial: u64,
    revision: u64,
    ticket: Ticket<restore::Outcome>,
}

#[derive(Clone, Copy)]
enum Action {
    Close,
    Filter(Filter),
    Older(Cursor),
    Newest,
    ReviewRestore(restore::Candidate),
    RestoreDraft(restore::Reviewed),
    BackFromRestore,
    Stay,
}

#[derive(Default)]
pub(super) struct Panel {
    view: Option<View>,
    pending: Option<Read>,
    writing: Option<Write>,
    serial: u64,
}

impl Panel {
    fn retire(&mut self) {
        if let Some(read) = &self.pending
            && read.ticket.poll().is_some()
        {
            self.pending = None;
        }
        if let Some(write) = &self.writing
            && write.ticket.poll().is_some()
        {
            self.writing = None;
        }
    }

    fn show(&mut self, ctx: &Context, app: &DurableText, model: &Model) {
        let Some(view) = &mut self.view else {
            return;
        };
        if closing(ctx) || Visit::at(ctx, app, model) != Some(view.visit) {
            self.view = None;
            ctx.request_repaint();
            return;
        }
        if let Some(read) = &self.pending {
            if let Some(outcome) = read.ticket.poll() {
                if (read.serial, read.revision) == (view.serial, view.revision) {
                    view.screen = outcome.map_or(Screen::Failed, Screen::Ready);
                }
                self.pending = None;
            } else {
                ctx.request_repaint_after(WAIT);
            }
        }

        let can_restore = view.visit.can_restore(ctx, app);
        if view.recovery.is_some() && !can_restore {
            view.reread();
        }
        if let Some(write) = &self.writing {
            if let Some(result) = write.ticket.poll() {
                if (write.serial, write.revision) == (view.serial, view.revision)
                    && matches!(view.recovery, Some(Recovery::Saving))
                {
                    let note = match result {
                        Ok(restore::Outcome::Restored) => {
                            "Restored as a draft. Nothing was sent. Open the WhatsApp composer when you’re ready."
                        }
                        Ok(restore::Outcome::DraftChanged) => {
                            "The chat’s draft changed. No draft was replaced, and nothing was sent."
                        }
                        Err(_) => {
                            "Couldn’t confirm the local restore. Check the WhatsApp draft. Nothing was sent."
                        }
                    };
                    view.recovery = Some(Recovery::Note(note));
                }
                self.writing = None;
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(WAIT);
            }
        }
        if let Some(Recovery::Reading(ticket)) = &view.recovery {
            if let Some(result) = ticket.poll() {
                view.recovery = Some(match result {
                    Ok(restore::Review::Ready(preview))
                        if preview.reviewed.route() == view.visit.route =>
                    {
                        Recovery::Ready(preview)
                    }
                    Ok(restore::Review::DraftExists) => Recovery::Note(
                        "This chat already has a WhatsApp draft. The existing draft stays as it is.",
                    ),
                    _ => Recovery::Note("Couldn’t verify this unsent text for restoration."),
                });
                view.armed = false;
                ctx.request_repaint();
            } else {
                ctx.request_repaint_after(WAIT);
            }
        }

        let ready = view.armed
            && self.pending.is_none()
            && !matches!(&view.screen, Screen::Loading | Screen::Queued);
        let modal = egui::Modal::new(Id::new(("linked-send-review", view.visit.window, view.serial)))
            .show(ctx, |ui| {
                ui.set_width((ctx.screen_rect().width() - 32.0).clamp(180.0, 480.0));
                if let Some(recovery) = &view.recovery {
                    return show_recovery(ui, view, recovery, self.writing.is_none(), app, model);
                }
                ui.heading("Saved WhatsApp send status");
                ui.add(egui::Label::new(&model.selected().name).truncate());
                ui.weak("Reviewing these records doesn’t send, retry, or ask WhatsApp for receipts.");
                if can_restore {
                    ui.weak(if view.visit.route.group {
                        "Under All saved sends, eligible unsubmitted group texts can be restored to an empty draft. Restoring does not check current group membership or send anything."
                    } else {
                        "Under All saved sends, eligible unsubmitted direct texts can be reviewed and restored to an empty WhatsApp draft."
                    });
                }
                if view.visit.route.group {
                    ui.weak("A group acknowledgement does not confirm delivery to any participant.");
                }
                let picked = ui.horizontal_wrapped(|ui| {
                    for (value, label) in [(Filter::Unconfirmed, "Unconfirmed"), (Filter::All, "All saved sends")] {
                        let tab = ui.add_enabled_ui(view.armed && view.filter != value, |ui| {
                            ui.selectable_label(view.filter == value, label)
                        }).inner;
                        if fresh_link_activation(ctx, &tab) {
                            return Some(value);
                        }
                    }
                    None
                }).inner;
                let mut selected_restore = None;
                if picked.is_some() {
                    ui.label("Opening the selected saved view…");
                } else {
                    match &view.screen {
                        Screen::Queued | Screen::Loading => { ui.label("Reading saved send records…"); }
                        Screen::Failed => { ui.label("Couldn’t verify these saved records."); }
                        Screen::Ready(page) => {
                            if page.rows.is_empty() {
                                ui.label(if page.next.is_some() {
                                    "No matching saved sends in this window. Older history may have more."
                                } else if view.filter == Filter::Unconfirmed {
                                    "No more saved sends with an unconfirmed handoff or receipt."
                                } else { "No more saved text sends." });
                            }
                            egui::ScrollArea::vertical().id_salt(("send-status-page", view.scroll))
                                .max_height((ctx.screen_rect().height() - 194.0).clamp(80.0, 405.0))
                                .show(ui, |ui| {
                                    let clock = app.activity_clock();
                                    for row in &page.rows {
                                        ui.separator();
                                        ui.horizontal_wrapped(|ui| {
                                            ui.strong(label(row.status));
                                            let time = clock.format(row.saved_ms);
                                            let date = ui.weak(time.label);
                                            if let Some(exact) = time.exact_utc { date.on_hover_text(format!("Saved at {exact}")); }
                                        });
                                        if row.removed_for_me {
                                            ui.weak("Removed for you on WhatsApp. Its text isn’t shown.");
                                        } else if row.revoked {
                                            ui.weak("Message removed on WhatsApp. Its text isn’t shown.");
                                        } else if let Some(preview) = &row.preview {
                                            ui.label(preview);
                                            if row.edited { ui.weak("Shows the saved WhatsApp edit."); }
                                        }
                                        match row.status {
                                            Status::HandoffUnknown => { ui.weak("No handoff or matching receipt is recorded. It may still have been sent."); }
                                            Status::HandedOff => { ui.weak("No matching WhatsApp receipt is recorded."); }
                                            _ => {}
                                        }
                                        if can_restore && let Some(source) = row.restore {
                                            let button = ui.push_id(("review-unsent", source.message()), |ui| {
                                                ui.add_enabled(ready && self.writing.is_none(),
                                                    egui::Button::new("Review unsent text…"))
                                            }).inner;
                                            if fresh_link_activation(ctx, &button) {
                                                selected_restore = Some(source);
                                            }
                                        }
                                    }
                                });
                        }
                    }
                }
                ui.separator();
                ui.horizontal_wrapped(|ui| {
                    if ui.button("Close").clicked() { return Action::Close; }
                    if let Some(filter) = picked { return Action::Filter(filter); }
                    if let Some(source) = selected_restore { return Action::ReviewRestore(source); }
                    let top = ui.add_enabled(ready, egui::Button::new(if view.before.is_some() {
                        "Back to newest" } else { "Refresh saved view" }));
                    if fresh_link_activation(ctx, &top) { return Action::Newest; }
                    if let Screen::Ready(page) = &view.screen && let Some(next) = page.next {
                        let older = ui.add_enabled(ready, egui::Button::new("Look farther back"));
                        if fresh_link_activation(ctx, &older) { return Action::Older(next); }
                    }
                    Action::Stay
                }).inner
            });
        if modal.should_close() || matches!(modal.inner, Action::Close) || closing(ctx) {
            self.view = None;
            ctx.request_repaint();
            return;
        }
        match modal.inner {
            Action::Close | Action::Stay => {
                if !view.armed
                    && ctx.input(|input| {
                        (view.recovery.is_none() || input.raw.events.is_empty())
                            && !input.pointer.any_down()
                            && !input.key_down(Key::Enter)
                            && !input.key_down(Key::Space)
                    })
                {
                    view.armed = true;
                    ctx.request_repaint();
                }
            }
            Action::ReviewRestore(source) => {
                if view.armed
                    && can_restore
                    && self.writing.is_none()
                    && source.route() == view.visit.route
                {
                    view.armed = false;
                    view.recovery = Some(match app.app.review_never_dispatched(source) {
                        Ok(ticket) => Recovery::Reading(ticket),
                        Err(_) => Recovery::Note("Couldn’t open this unsent text for review."),
                    });
                    ctx.request_repaint();
                }
            }
            Action::RestoreDraft(reviewed) => {
                if view.armed
                    && can_restore
                    && self.writing.is_none()
                    && reviewed.route() == view.visit.route
                {
                    view.armed = false;
                    view.recovery = Some(match app.restore_linked_unsent_draft(reviewed) {
                        Ok(ticket) => {
                            self.writing = Some(Write {
                                serial: view.serial,
                                revision: view.revision,
                                ticket,
                            });
                            Recovery::Saving
                        }
                        Err(_) => {
                            Recovery::Note("Couldn’t start the local restore. Nothing was sent.")
                        }
                    });
                    ctx.request_repaint();
                }
            }
            Action::BackFromRestore => view.reread(),
            Action::Filter(value) => {
                view.filter = value;
                view.before = None;
                view.scroll = view.scroll.wrapping_add(1);
                view.reread();
            }
            Action::Newest | Action::Older(_) => {
                view.before = match modal.inner {
                    Action::Older(cursor) => Some(cursor),
                    _ => None,
                };
                view.scroll = view.scroll.wrapping_add(1);
                view.reread();
            }
        }
        if matches!(view.screen, Screen::Queued) && self.pending.is_none() {
            view.screen =
                match app
                    .app
                    .whatsapp_send_review(view.visit.route, view.filter, view.before)
                {
                    Ok(ticket) => {
                        self.pending = Some(Read {
                            serial: view.serial,
                            revision: view.revision,
                            ticket,
                        });
                        Screen::Loading
                    }
                    Err(_) => Screen::Failed,
                };
            ctx.request_repaint();
        }
    }
}

fn show_recovery(
    ui: &mut egui::Ui,
    view: &View,
    recovery: &Recovery,
    idle: bool,
    app: &DurableText,
    model: &Model,
) -> Action {
    ui.heading("Restore unsent text as a draft");
    ui.add(egui::Label::new(&model.selected().name).truncate());
    ui.weak(if view.visit.route.group {
        format!("Saved WhatsApp group #{}", view.visit.chat)
    } else {
        format!("Saved direct chat #{}", view.visit.chat)
    });
    let mut confirm = None;
    match recovery {
        Recovery::Reading(_) | Recovery::Saving => {
            ui.spinner();
            ui.label(match recovery {
                Recovery::Saving => "Saving the local draft…",
                _ => "Verifying the unsent text and draft…",
            });
        }
        Recovery::Note(note) => {
            ui.label(*note);
        }
        Recovery::Ready(preview) => {
            let time = app.activity_clock().format(preview.saved_ms);
            let date = ui.weak(time.label);
            if let Some(exact) = time.exact_utc {
                date.on_hover_text(format!("Saved at {exact}"));
            }
            egui::ScrollArea::vertical()
                .id_salt(("restore-never-dispatched", view.serial, view.revision))
                .max_height((ui.ctx().screen_rect().height() - 240.0).clamp(60.0, 340.0))
                .show(ui, |ui| {
                    ui.label(&preview.body);
                });
            ui.label("Wasabi recorded that this attempt was never handed to WhatsApp. Restoring it saves a local draft only. Sending it later is a separate action.");
            ui.weak("An existing draft will not be replaced.");
            if view.visit.route.group {
                ui.weak("This only uses saved group settings for your local draft. If you later send, Wasabi checks the group and your membership separately.");
            }
            let button = ui
                .push_id(
                    ("confirm-restore-draft", view.serial, view.revision),
                    |ui| ui.add_enabled(view.armed && idle, egui::Button::new("Restore as draft")),
                )
                .inner;
            if fresh_link_activation(ui.ctx(), &button) {
                confirm = Some(preview.reviewed);
            }
        }
    }
    ui.separator();
    if ui.button("Close").clicked() {
        return Action::Close;
    }
    let back = ui.button("Back to saved sends");
    if fresh_link_activation(ui.ctx(), &back) {
        Action::BackFromRestore
    } else {
        confirm.map_or(Action::Stay, Action::RestoreDraft)
    }
}

fn closing(ctx: &Context) -> bool {
    ctx.input(|input| input.viewport().close_requested() || input.key_pressed(Key::Escape))
}

fn label(status: Status) -> &'static str {
    match status {
        Status::HandoffUnknown => "Handoff unconfirmed",
        Status::HandedOff => "Handed to the WhatsApp connection",
        Status::NotStarted => "Not submitted to WhatsApp",
        Status::Sent => "Sent, acknowledged by WhatsApp",
        Status::Delivered => "Delivery reported by WhatsApp",
        Status::Read => "Read reported by WhatsApp",
        Status::GroupAcknowledged => "Group send acknowledged by WhatsApp",
        Status::OwnDeviceObserved => "Observed on your WhatsApp account",
    }
}

impl DurableText {
    pub(super) fn can_review_saved_sends(
        &self,
        ctx: &Context,
        model: &Model,
        ordinary: bool,
    ) -> bool {
        ordinary && self.linked_send_review.view.is_none() && Visit::at(ctx, self, model).is_some()
    }

    pub(super) fn begin_saved_send_review(&mut self, ctx: &Context, model: &Model, ordinary: bool) {
        if closing(ctx) || !self.can_review_saved_sends(ctx, model, ordinary) {
            return;
        }
        let Some(visit) = Visit::at(ctx, self, model) else {
            return;
        };
        let Some(serial) = self.linked_send_review.serial.checked_add(1) else {
            return;
        };
        self.linked_send_review.serial = serial;
        self.linked_send_review.view = Some(View {
            visit,
            serial,
            revision: 0,
            scroll: 0,
            filter: Filter::Unconfirmed,
            before: None,
            screen: Screen::Queued,
            recovery: None,
            armed: false,
        });
        ctx.request_repaint();
    }

    pub(crate) fn linked_send_review_open(&self) -> bool {
        self.linked_send_review.view.is_some()
    }

    pub(crate) fn close_linked_send_review(&mut self) {
        self.linked_send_review.view = None;
    }

    pub(crate) fn retire_linked_send_review(&mut self) {
        self.linked_send_review.retire();
    }

    pub(crate) fn linked_send_review_cover(&mut self, ctx: &Context, model: &Model) {
        let mut panel = std::mem::take(&mut self.linked_send_review);
        panel.show(ctx, self, model);
        self.linked_send_review = panel;
    }

    pub(crate) fn outbound_review_affected(
        &self,
        account: wire::Scope,
        events: &[wire::Mutation],
    ) -> bool {
        self.linked_send_review.view.as_ref().is_some_and(|view| {
            let route = view.visit.route;
            route.account == account
                && events
                    .iter()
                    .any(|event| event.peer == route.peer && event.group == route.group)
        })
    }

    pub(crate) fn outbound_review_changed(&mut self, chat: u64) {
        if let Some(view) = &mut self.linked_send_review.view
            && view.visit.chat == chat
        {
            view.reread();
        }
    }

    pub(crate) fn invalidate_outbound_review(&mut self) {
        if let Some(view) = &mut self.linked_send_review.view {
            view.reread();
        }
    }
}
