//! Isolated in-window review. Only a selected committed attachment on its
//! current authenticated session can be fetched. A review authorizes either an
//! in-memory still PNG raster or a separate explicit Workspace copy, not both.
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, TryRecvError, sync_channel},
    },
    thread,
    time::Duration,
};

use eframe::egui::{self, Context, Id, Key, PointerButton};
use wasabi_backend::{
    application::Ticket,
    image_preview::ImagePreview,
    local_documents::{PdfCopyOutcome, PdfCopyUnavailable},
    whatsapp_text::{
        compose_drafts::Route,
        media::{LinkedMediaReference, MediaKind},
    },
};

use crate::{durable_text::DurableText, model::Model, shell};

use super::{
    Session, Status, shared_media,
    wire::{self, Control, MediaPurpose, Mutation, MutationAction, Scope},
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
    route: Route,
    epoch: u64,
}

impl Visit {
    fn current(
        self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        worker: &Session,
        purpose: MediaPurpose,
    ) -> bool {
        self.view == shell::view_session_id(ctx)
            && self.actor == durable.reading_scope_nonce()
            && self.selection == shell::selection_generation(ctx)
            && model.active_id() == Some(self.chat)
            && model.query.trim().is_empty()
            && !crate::timeline::find_open(ctx, self.chat)
            && durable.whatsapp_compose_route(self.chat) == Some(self.route)
            && (purpose != MediaPurpose::ViewPng
                || (crate::inbox::ordinary_linked_route(ctx, durable, self.chat)
                    && durable.context_chat(self.chat).is_none()
                    && !durable.history_pending(self.chat)))
            && !durable.archived_locally(self.chat)
            && worker.epoch == self.epoch
            && worker.live.load(Ordering::Acquire)
            && matches!(worker.status(), Status::Linked(account) if account == self.route.account)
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
    BeforeUse(Reviewed, Vec<u8>, Ticket<LinkedMediaReference>),
    Decode(Reviewed, Arc<AtomicBool>, Receiver<Option<ImagePreview>>),
    BeforeDisplay(Reviewed, ImagePreview, Ticket<LinkedMediaReference>),
    Photo(egui::TextureHandle),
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
            Self::Save(permit, _) | Self::Decode(_, permit, _) => {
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

struct Requested {
    message: u64,
    declared: Option<(MediaKind, u64)>,
    purpose: MediaPurpose,
}

struct Form {
    visit: Visit,
    declared: Option<(MediaKind, u64)>,
    purpose: MediaPurpose,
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
        purpose: MediaPurpose,
    ) -> bool {
        self.form.is_none()
            && durable.whatsapp_compose_route(chat).is_some()
            && (purpose != MediaPurpose::Save || durable.pdf_copy_root().is_some())
            && session.is_some_and(|worker| {
                worker.live.load(Ordering::Acquire)
                    && matches!(worker.status(), Status::Linked(account)
                    if durable.whatsapp_chat_scope(chat) == Some(account))
            })
    }

    pub(super) fn open(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        session: Option<&Session>,
        message: u64,
    ) {
        if !durable.is_linked_attachment(message) {
            return;
        }
        self.open_reference(
            ctx,
            model,
            durable,
            session,
            Requested {
                message,
                declared: None,
                purpose: MediaPurpose::Save,
            },
        );
    }

    pub(super) fn open_saved(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        session: Option<&Session>,
        choice: shared_media::Choice,
    ) {
        let Some((message, declared, purpose)) = choice.target(ctx, model, durable) else {
            return;
        };
        self.open_reference(
            ctx,
            model,
            durable,
            session,
            Requested {
                message,
                declared: Some(declared),
                purpose,
            },
        );
    }

    fn open_reference(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: &DurableText,
        session: Option<&Session>,
        requested: Requested,
    ) {
        let Some(chat) = model.active_id() else {
            return;
        };
        if !self.can_open(session, durable, chat, requested.purpose) {
            return;
        }
        let message = requested.message;
        let Some(worker) = session else {
            return;
        };
        let Some(route) = durable.whatsapp_compose_route(chat) else {
            return;
        };
        let visit = Visit {
            view: shell::view_session_id(ctx),
            actor: durable.reading_scope_nonce(),
            selection: shell::selection_generation(ctx),
            chat,
            message,
            route,
            epoch: worker.epoch,
        };
        if !visit.current(ctx, model, durable, worker, requested.purpose) {
            return;
        }
        let stage = match durable.linked_media_reference(route.account, chat, message) {
            Ok(ticket) => Stage::Read(ticket),
            Err(_) => Stage::note("Couldn’t check this attachment. Nothing was downloaded."),
        };
        self.form = Some(Form {
            visit,
            declared: requested.declared,
            purpose: requested.purpose,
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

    pub(super) fn revoke_preview_on_pending(&mut self, account: Scope, events: &[Mutation]) {
        if self.form.as_ref().is_some_and(|form| {
            let route = form.visit.route;
            form.purpose == MediaPurpose::ViewPng
                && route.account == account
                && events.iter().any(|event| {
                    !event.own
                        && event.peer == route.peer
                        && event.group == route.group
                        && matches!(&event.action, MutationAction::Revoke)
                })
        }) {
            // Do not paint a preview across an older read while a potentially
            // matching tombstone in this exact chat is still being recorded.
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
            if let Stage::Decode(_, _, done) = &form.stage
                && matches!(done.try_recv(), Err(TryRecvError::Empty))
            {
                form.visible = false;
                self.form = Some(form);
                ctx.request_repaint_after(Duration::from_millis(40));
            }
            return;
        };
        let current = form.visible
            && form
                .visit
                .current(ctx, model, durable, worker, form.purpose);
        if !current {
            let _ = form.stage.revoke();
            form.visible = false;
        }
        let exact_session = worker.epoch == form.visit.epoch
            && matches!(worker.status(), Status::Linked(account) if account == form.visit.route.account);
        let visit = form.visit;
        let preview = form.purpose == MediaPurpose::ViewPng;
        let waiting = !matches!(
            &form.stage,
            Stage::Ready(_) | Stage::Done(..) | Stage::Photo(_)
        );
        let unavailable = if preview {
            "This connection can’t verify a viewable original PNG. Only ordinary PNGs received in this connection are eligible, while the preview remains available."
        } else {
            "This connection doesn’t have a downloadable copy of this attachment. Only supported attachments up to 8 MiB may be available."
        };
        let changed = if preview {
            "This attachment or conversation changed. The photo wasn’t opened."
        } else {
            "This attachment or conversation changed. Nothing was saved."
        };
        let check =
            || durable.linked_media_reference(visit.route.account, visit.chat, visit.message);
        form.stage = match form.stage {
            Stage::Read(ticket) if current => match ticket.poll() {
                None => Stage::Read(ticket),
                Some(Ok(reference))
                    if reference.peer == visit.route.peer
                        && (!preview || reference.kind == MediaKind::ImagePng)
                        && form.declared.is_none_or(|expected| {
                            expected == (reference.kind, reference.bytes)
                        }) =>
                {
                    match worker.review_media(reference, form.purpose) {
                        Some(request) => Stage::Inspect(Reviewed { request, reference }),
                        None => Stage::note("The connection is busy. Nothing was downloaded."),
                    }
                }
                Some(Ok(_)) => Stage::note(changed),
                Some(Err(_)) => Stage::note(unavailable),
            },
            Stage::Inspect(reviewed) if current => match result(worker, reviewed.request) {
                None => Stage::Inspect(reviewed),
                Some(Reply::Ready(_, true)) => {
                    form.armed = false;
                    Stage::Ready(reviewed)
                }
                _ => Stage::note(unavailable),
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
                _ => Stage::note(changed),
            },
            Stage::Fetch(reviewed) if exact_session => match result(worker, reviewed.request) {
                None => Stage::Fetch(reviewed),
                Some(Reply::Data(_, Some(bytes))) if current => match check() {
                    Ok(ticket) => Stage::BeforeUse(reviewed, bytes, ticket),
                    Err(_) => Stage::note(changed),
                },
                Some(_) if current => Stage::note("Download failed or expired. No file was saved."),
                Some(_) => return,
            },
            Stage::BeforeUse(reviewed, bytes, ticket) if current => match ticket.poll() {
                None => Stage::BeforeUse(reviewed, bytes, ticket),
                Some(Ok(reference)) if reference == reviewed.reference && preview => {
                    let working = Arc::new(AtomicBool::new(true));
                    let permit = working.clone();
                    let linked = worker.live.clone();
                    let (send, done) = sync_channel(1);
                    let repaint = ctx.clone();
                    let start = thread::Builder::new()
                        .name("wasabi-linked-photo".into())
                        .spawn(move || {
                            let live =
                                || permit.load(Ordering::Acquire) && linked.load(Ordering::Acquire);
                            let raster =
                                live().then(|| reference.view_verified_png(bytes)).flatten();
                            let _ = send.send(raster.filter(|_| live()));
                            repaint.request_repaint();
                        });
                    if start.is_ok() {
                        Stage::Decode(reviewed, working, done)
                    } else {
                        Stage::note("Couldn’t start the in-app PNG viewer. No file was saved.")
                    }
                }
                Some(Ok(reference)) if !preview && reference == reviewed.reference => match durable
                    .pdf_copy_root()
                {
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
                                    permit.load(Ordering::Acquire) && linked.load(Ordering::Acquire)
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
                },
                _ => Stage::note(changed),
            },
            Stage::Decode(reviewed, permit, done) => match done.try_recv() {
                Err(TryRecvError::Empty) => Stage::Decode(reviewed, permit, done),
                _ if !current => return,
                Ok(Some(raster)) => match check() {
                    Ok(ticket) => Stage::BeforeDisplay(reviewed, raster, ticket),
                    Err(_) => Stage::note(changed),
                },
                _ => Stage::note(
                    "This PNG couldn’t be decoded as one bounded, complete still photo.",
                ),
            },
            Stage::BeforeDisplay(reviewed, raster, ticket) if current && preview => {
                match ticket.poll() {
                    None => Stage::BeforeDisplay(reviewed, raster, ticket),
                    Some(Ok(reference)) if reference == reviewed.reference => {
                        let (width, height) = raster.dimensions();
                        Stage::Photo(ctx.load_texture(
                            "verified-whatsapp-png",
                            egui::ColorImage::from_rgba_unmultiplied(
                                [width as usize, height as usize],
                                raster.rgba(),
                            ),
                            egui::TextureOptions::LINEAR,
                        ))
                    }
                    _ => Stage::note(changed),
                }
            }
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
            state @ (Stage::Ready(_) | Stage::Done(..) | Stage::Photo(_)) if current => state,
            _ => return,
        };
        if form.visible
            || matches!(
                form.stage,
                Stage::Fetch(_) | Stage::Save(..) | Stage::Decode(..)
            )
        {
            if !matches!(
                form.stage,
                Stage::Ready(_) | Stage::Done(..) | Stage::Photo(_)
            ) {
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
            !session.is_some_and(|worker| {
                form.visit
                    .current(ctx, model, durable, worker, form.purpose)
            })
        }) {
            self.revoke();
            return;
        }
        let Some(form) = self.form.as_mut().filter(|form| form.visible) else {
            return;
        };
        let neutral = ctx.input(|input| {
            input.raw.events.is_empty()
                && !input.key_down(Key::Enter)
                && !input.key_down(Key::Space)
                && !input.pointer.any_down()
        });
        let preview = form.purpose == MediaPurpose::ViewPng;
        let modal =
            egui::Modal::new(Id::new(("whatsapp-download", form.visit.view))).show(ctx, |ui| {
                ui.set_width(420.0);
                ui.heading(if preview {"View WhatsApp PNG"} else {"Download WhatsApp attachment"});
                if let Some(chat) = model.active_chat() {
                    ui.label(&chat.name);
                }
                ui.weak(format!("Message #{}", form.visit.message));
                match &form.stage {
                    Stage::Ready(reviewed) => {
                        let name = reviewed.reference.kind.label();
                        ui.label(format!("{name} · {} bytes", reviewed.reference.bytes));
                        ui.label(if preview {
                            "Fetch this original once and show it inside Wasabi. No file will be saved or opened in another app."
                        } else {
                            "Download one copy into this Workspace. Wasabi won’t open the file."
                        });
                    }
                    Stage::Read(_) | Stage::Inspect(_) => {
                        ui.label("Checking availability…");
                    }
                    Stage::BeforeFetch(..) | Stage::Fetch(_) => {
                        ui.label(if preview {"Fetching this photo… Closing discards it."}
                            else {"Downloading… Closing discards any result that hasn’t been saved."});
                    }
                    Stage::BeforeUse(..) | Stage::Save(..) => {
                        ui.label(if preview {"Rechecking the exact saved photo…"} else {"Saving verified copy…"});
                    }
                    Stage::Decode(..) | Stage::BeforeDisplay(..) => {ui.label("Preparing the verified still PNG…");}
                    Stage::Photo(texture) => {
                        let size=texture.size_vec2();
                        let screen=ctx.screen_rect().size();
                        let scale=((screen.x-120.).clamp(120.,680.)/size.x)
                            .min((screen.y-200.).clamp(100.,580.)/size.y).min(1.);
                        ui.add(egui::Image::new((texture.id(),size*scale)).alt_text("Verified WhatsApp PNG"));
                        ui.weak("In-app view only. No copy was saved.");
                    }
                    Stage::Done(note, path) => {
                        ui.label(*note);
                        if let Some(path) = path {
                            ui.monospace(path);
                        }
                    }
                }
                ui.horizontal(|ui| {
                    let label = if form.declared.is_some() {
                        "Back to shared media"
                    } else {
                        "Close"
                    };
                    let close = ui.button(label).clicked_by(PointerButton::Primary);
                    let start = if matches!(&form.stage, Stage::Ready(_)) {
                        let confirm =
                            ui.add_enabled(form.armed, egui::Button::new(if preview {"Download and view PNG"} else {"Download and save copy"}));
                        super::star_action::fresh_activation(ctx, &confirm)
                    } else {
                        false
                    };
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
                    visit.route.account,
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
    fn review_media(
        &mut self,
        reference: LinkedMediaReference,
        purpose: MediaPurpose,
    ) -> Option<u64> {
        let request = self.download_sequence.checked_add(1)?;
        let kind = match reference.kind {
            MediaKind::ImageJpeg => wire::MediaKind::ImageJpeg,
            MediaKind::ImagePng => wire::MediaKind::ImagePng,
            MediaKind::Pdf => wire::MediaKind::Pdf,
            MediaKind::AudioOpus => wire::MediaKind::AudioOpus,
            MediaKind::VoiceOpus => wire::MediaKind::VoiceOpus,
            MediaKind::StickerWebp => wire::MediaKind::StickerWebp,
            MediaKind::VideoMp4 => wire::MediaKind::VideoMp4,
        };
        if !self.reply(Control::ReviewMedia {
            request,
            purpose,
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
