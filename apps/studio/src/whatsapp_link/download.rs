//! Isolated in-window review. Only a selected committed attachment on its
//! current authenticated session can be fetched; only a held Workspace gets
//! the authenticated copy. The browser/OS never opens it on our behalf.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, TryRecvError, sync_channel},
    },
    thread,
    time::Duration,
};

use eframe::egui::{self, Context, Id, Key, Modifiers, PointerButton};
use wasabi_backend::{
    application::Ticket,
    local_documents::{PdfCopyOutcome, PdfCopyUnavailable},
    whatsapp_text::media::{LinkedMediaReference, MediaKind},
};

use crate::{durable_text::DurableText, model::Model, shell};

use super::{
    Session, Status,
    wire::{self, Control, Scope},
};

pub(super) enum Reply {
    Ready(u64, bool),
    Data(u64, Option<Vec<u8>>),
}

impl Reply {
    fn request(&self) -> u64 {
        match self {
            Self::Ready(request, _) | Self::Data(request, _) => *request,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Visit {
    view: u64,
    actor: u128,
    selection: u64,
    chat: u64,
    message: u64,
    account: Scope,
    epoch: u64,
}

impl Visit {
    fn current(
        self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: &Session,
    ) -> bool {
        self.view == shell::view_session_id(ctx)
            && self.actor == durable.reading_scope_nonce()
            && self.selection == shell::selection_generation(ctx)
            && model.active_id() == Some(self.chat)
            && model.query.trim().is_empty()
            && !crate::timeline::find_open(ctx, self.chat)
            && durable.whatsapp_chat_scope(self.chat) == Some(self.account)
            && !durable.archived_locally(self.chat)
            && worker.epoch == self.epoch
            && worker.live.load(Ordering::Acquire)
            && matches!(worker.status(), Status::Linked(account) if account == self.account)
            && !ctx.input(|input| input.viewport().close_requested())
    }
}

struct Reviewed {
    request: u64,
    reference: LinkedMediaReference,
}

enum Stage {
    Read(Ticket<LinkedMediaReference>),
    Inspect(Reviewed),
    Ready(Reviewed),
    BeforeFetch(Reviewed, Ticket<LinkedMediaReference>),
    Fetch(Reviewed),
    BeforeSave(Reviewed, Vec<u8>, Ticket<LinkedMediaReference>),
    Save(
        Arc<AtomicBool>,
        Receiver<Result<PdfCopyOutcome, PdfCopyUnavailable>>,
    ),
    Done(&'static str, Option<String>),
}

impl Stage {
    fn revoke(&self) -> bool {
        match self {
            Self::Fetch(_) => true, // Drain this one result; never authorize another automatically.
            Self::Save(permit, _) => {
                permit.store(false, Ordering::Release);
                true
            }
            _ => false,
        }
    }

    fn note(note: &'static str) -> Self {
        Self::Done(note, None)
    }
}

struct Form {
    visit: Visit,
    stage: Stage,
    visible: bool,
    armed: bool,
}

#[derive(Default)]
pub(super) struct Download {
    form: Option<Form>,
}

fn result(worker: &Session, request: u64) -> Option<Reply> {
    // Retire only reads from dismissed, older reviews. A transfer remains
    // outstanding until its terminal frame (or the session ends).
    while let Ok(reply) = worker.downloads.try_recv() {
        if reply.request() == request {
            return Some(reply);
        }
    }
    None
}

impl Download {
    pub(super) fn can_open(
        &self,
        session: Option<&Session>,
        durable: &DurableText,
        chat: u64,
    ) -> bool {
        self.form.is_none()
            && durable.is_workspace()
            && !durable.archived_locally(chat)
            && durable.pdf_copy_root().is_some()
            && matches!(session.map(Session::status), Some(Status::Linked(account))
                if durable.whatsapp_chat_scope(chat) == Some(account))
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        session: Option<&Session>,
        message: u64,
    ) {
        let Some(chat) = model.active_id() else {
            return;
        };
        if !self.can_open(session, durable, chat) || !durable.is_linked_attachment(message) {
            return;
        }
        let Some(worker) = session else {
            return;
        };
        let Status::Linked(account) = worker.status() else {
            return;
        };
        let visit = Visit {
            view: shell::view_session_id(ctx),
            actor: durable.reading_scope_nonce(),
            selection: shell::selection_generation(ctx),
            chat,
            message,
            account,
            epoch: worker.epoch,
        };
        if !visit.current(ctx, model, durable, worker) {
            return;
        }
        let stage = match durable.linked_media_reference(account, chat, message) {
            Ok(ticket) => Stage::Read(ticket),
            Err(_) => Stage::note("Couldn’t check this attachment. Nothing was downloaded."),
        };
        self.form = Some(Form {
            visit,
            stage,
            visible: true,
            armed: false,
        });
        ctx.request_repaint();
    }

    pub(super) fn is_open(&self) -> bool {
        self.form.as_ref().is_some_and(|form| form.visible)
    }

    pub(super) fn revoke_message(&mut self, chat: u64, message: u64) {
        if self
            .form
            .as_ref()
            .is_some_and(|form| form.visit.chat == chat && form.visit.message == message)
        {
            self.revoke();
        }
    }

    pub(super) fn revoke(&mut self) {
        if let Some(form) = &mut self.form {
            if form.stage.revoke() {
                form.visible = false;
            } else {
                self.form = None;
            }
        }
    }

    pub(super) fn poll(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        session: Option<&mut Session>,
    ) {
        let Some(mut form) = self.form.take() else {
            // A dismissed probe can finish after the view closes.
            if let Some(worker) = session {
                while worker.downloads.try_recv().is_ok() {}
            }
            return;
        };
        let Some(worker) = session else {
            form.stage.revoke();
            return;
        };
        let current = form.visible && form.visit.current(ctx, model, durable, worker);
        if !current {
            let _ = form.stage.revoke();
            form.visible = false;
        }
        let exact_session = worker.epoch == form.visit.epoch
            && matches!(worker.status(), Status::Linked(account) if account == form.visit.account);
        let visit = form.visit;
        let waiting = !matches!(&form.stage, Stage::Ready(_) | Stage::Done(..));
        const UNAVAILABLE: &str = "This connection can’t download this attachment. Only newly received JPEGs, PNGs and PDFs up to 8 MiB may be available.";
        const CHANGED: &str = "This attachment or conversation changed. Nothing was saved.";
        let check = || durable.linked_media_reference(visit.account, visit.chat, visit.message);
        form.stage = match form.stage {
            Stage::Read(ticket) if current => match ticket.poll() {
                None => Stage::Read(ticket),
                Some(Ok(reference)) => match worker.review_media(reference) {
                    Some(request) => Stage::Inspect(Reviewed { request, reference }),
                    None => Stage::note("The connection is busy. Nothing was downloaded."),
                },
                Some(Err(_)) => Stage::note(UNAVAILABLE),
            },
            Stage::Inspect(reviewed) if current => match result(worker, reviewed.request) {
                None => Stage::Inspect(reviewed),
                Some(Reply::Ready(_, true)) => {
                    form.armed = false;
                    Stage::Ready(reviewed)
                }
                _ => Stage::note(UNAVAILABLE),
            },
            Stage::BeforeFetch(reviewed, ticket) if current => match ticket.poll() {
                None => Stage::BeforeFetch(reviewed, ticket),
                Some(Ok(reference)) if reference == reviewed.reference => {
                    if worker.reply(Control::FetchMedia {
                        request: reviewed.request,
                    }) {
                        Stage::Fetch(reviewed)
                    } else {
                        Stage::note("Couldn’t start the download. Nothing was saved.")
                    }
                }
                _ => Stage::note(CHANGED),
            },
            Stage::Fetch(reviewed) if exact_session => match result(worker, reviewed.request) {
                None => Stage::Fetch(reviewed),
                Some(Reply::Data(_, Some(bytes))) if current => match check() {
                    Ok(ticket) => Stage::BeforeSave(reviewed, bytes, ticket),
                    Err(_) => Stage::note(CHANGED),
                },
                Some(_) if current => Stage::note("Download failed or expired. No file was saved."),
                Some(_) => return,
            },
            Stage::BeforeSave(reviewed, bytes, ticket) if current => match ticket.poll() {
                None => Stage::BeforeSave(reviewed, bytes, ticket),
                Some(Ok(reference)) if reference == reviewed.reference => {
                    match durable.pdf_copy_root() {
                        Some(root) => {
                            let working = Arc::new(AtomicBool::new(true));
                            let permit = working.clone();
                            let linked = worker.live.clone();
                            let (send, done) = sync_channel(1);
                            let repaint = ctx.clone();
                            let start = thread::Builder::new()
                                .name("wasabi-linked-copy".into())
                                .spawn(move || {
                                    let result = reference.save_copy(&root, &bytes, || {
                                        permit.load(Ordering::Acquire)
                                            && linked.load(Ordering::Acquire)
                                    });
                                    let _ = send.send(result);
                                    repaint.request_repaint();
                                });
                            if start.is_ok() {
                                Stage::Save(working, done)
                            } else {
                                Stage::note("Couldn’t save the downloaded copy.")
                            }
                        }
                        None => Stage::note("This Workspace can’t safely save a downloaded copy."),
                    }
                }
                _ => Stage::note(CHANGED),
            },
            Stage::Save(permit, done) => match done.try_recv() {
                Err(TryRecvError::Empty) => Stage::Save(permit, done),
                _ if !current => return,
                Ok(Ok(PdfCopyOutcome::Saved { relative_path })) => Stage::Done(
                    "Verified copy saved. It was not opened.",
                    Some(relative_path),
                ),
                Ok(Ok(PdfCopyOutcome::AlreadyExists { relative_path })) => Stage::Done(
                    "A file already exists there. Wasabi didn’t overwrite it.",
                    Some(relative_path),
                ),
                Ok(Ok(PdfCopyOutcome::PossiblySaved { relative_path })) => Stage::Done(
                    "The copy may have been saved, but Wasabi couldn’t verify the final directory.",
                    Some(relative_path),
                ),
                _ => Stage::note("The file couldn’t be verified or saved in this Workspace."),
            },
            state @ (Stage::Ready(_) | Stage::Done(..)) if current => state,
            _ => return,
        };
        if form.visible || matches!(form.stage, Stage::Fetch(_) | Stage::Save(..)) {
            if !matches!(form.stage, Stage::Ready(_) | Stage::Done(..)) {
                ctx.request_repaint_after(Duration::from_millis(40));
            } else if waiting {
                ctx.request_repaint();
            }
            self.form = Some(form);
        }
    }

    pub(super) fn show(
        &mut self,
        ctx: &Context,
        durable: &DurableText,
        model: &Model,
        session: Option<&Session>,
    ) {
        if self.form.as_ref().is_some_and(|form| {
            !session.is_some_and(|worker| form.visit.current(ctx, model, durable, worker))
        }) {
            self.revoke();
            return;
        }
        let Some(form) = self.form.as_mut().filter(|form| form.visible) else {
            return;
        };
        let neutral = ctx.input(|input| {
            !input.key_down(Key::Enter) && !input.key_down(Key::Space) && !input.pointer.any_down()
        });
        let modal =
            egui::Modal::new(Id::new(("whatsapp-download", form.visit.view))).show(ctx, |ui| {
                ui.set_width(420.0);
                ui.heading("Download WhatsApp attachment");
                if let Some(chat) = model.active_chat() {
                    ui.label(&chat.name);
                }
                ui.weak(format!("Message #{}", form.visit.message));
                match &form.stage {
                    Stage::Ready(reviewed) => {
                        let name = match reviewed.reference.kind {
                            MediaKind::ImageJpeg => "JPEG image",
                            MediaKind::ImagePng => "PNG image",
                            MediaKind::Pdf => "PDF document",
                        };
                        ui.label(format!("{name} · {} bytes", reviewed.reference.bytes));
                        ui.label(
                            "Download one copy into this Workspace. Wasabi won’t open the file.",
                        );
                    }
                    Stage::Read(_) | Stage::Inspect(_) => {
                        ui.label("Checking availability…");
                    }
                    Stage::BeforeFetch(..) | Stage::Fetch(_) => {
                        ui.label(
                            "Downloading… Closing discards any result that hasn’t been saved.",
                        );
                    }
                    Stage::BeforeSave(..) | Stage::Save(..) => {
                        ui.label("Saving verified copy…");
                    }
                    Stage::Done(note, path) => {
                        ui.label(*note);
                        if let Some(path) = path {
                            ui.monospace(path);
                        }
                    }
                }
                ui.horizontal(|ui| {
                    let close = ui.button("Close").clicked_by(PointerButton::Primary);
                    let enabled = form.armed && matches!(form.stage, Stage::Ready(_));
                    let confirm =
                        ui.add_enabled(enabled, egui::Button::new("Download and save copy"));
                    let start = enabled
                        && (confirm.clicked_by(PointerButton::Primary)
                            || (confirm.has_focus()
                                && !confirm.gained_focus()
                                && ui.input(|input| {
                                    input.events.iter().any(|event| {
                                        matches!(
                                            event,
                                            egui::Event::Key {
                                                key: Key::Enter | Key::Space,
                                                pressed: true,
                                                repeat: false,
                                                modifiers: Modifiers::NONE,
                                                ..
                                            }
                                        )
                                    })
                                })));
                    (close, start)
                })
                .inner
            });
        let (close, start) = modal.inner;
        if close || modal.should_close() || ctx.input(|i| i.key_pressed(Key::Escape)) {
            self.revoke();
            ctx.request_repaint();
        } else if start {
            let stage = std::mem::replace(&mut form.stage, Stage::note("Download canceled."));
            if let Stage::Ready(reviewed) = stage {
                let visit = form.visit;
                form.stage = match durable.linked_media_reference(
                    visit.account,
                    visit.chat,
                    visit.message,
                ) {
                    Ok(ticket) => Stage::BeforeFetch(reviewed, ticket),
                    Err(_) => {
                        Stage::note("Couldn’t recheck this attachment. Nothing was downloaded.")
                    }
                };
                form.armed = false;
            }
            ctx.request_repaint();
        } else if neutral && !form.armed && matches!(form.stage, Stage::Ready(_)) {
            form.armed = true;
            ctx.request_repaint();
        }
    }
}

impl Drop for Download {
    fn drop(&mut self) {
        self.revoke();
    }
}

impl Session {
    fn review_media(&mut self, reference: LinkedMediaReference) -> Option<u64> {
        let request = self.download_sequence.checked_add(1)?;
        let kind = match reference.kind {
            MediaKind::ImageJpeg => wire::MediaKind::ImageJpeg,
            MediaKind::ImagePng => wire::MediaKind::ImagePng,
            MediaKind::Pdf => wire::MediaKind::Pdf,
        };
        if !self.reply(Control::ReviewMedia {
            request,
            media: wire::MediaLookup {
                key: (reference.peer, reference.event),
                kind,
                bytes: reference.bytes,
            },
        }) {
            return None;
        }
        self.download_sequence = request;
        Some(request)
    }
}
