//! Isolated in-window review. Only a selected committed attachment on its
//! current authenticated session can be fetched. A review authorizes either an
//! in-memory PNG raster, in-memory voice playback, or a separate Workspace copy.
#[cfg(feature = "voice-playback")]
mod voice;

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

pub(super) fn accepts(purpose: MediaPurpose, kind: MediaKind, bytes: u64) -> bool {
    match purpose {
        MediaPurpose::Save => true,
        MediaPurpose::ViewPng => kind == MediaKind::ImagePng,
        MediaPurpose::PlayVoice => {
            cfg!(feature = "voice-playback")
                && kind == MediaKind::VoiceOpus
                && (1..=wire::MAX_VOICE_PLAY_BYTES).contains(&bytes)
        }
    }
}

/// The pipe reader can withdraw this exact grant before the UI worker
/// handles the queued durable removal. No raw address, URL or media key.
pub(super) struct PhotoWatch {
    account: Scope,
    peer: Scope,
    target: Scope,
    permit: std::sync::Weak<AtomicBool>,
}

impl PhotoWatch {
    pub(super) fn revoke_if_changed(&self, account: Scope, events: &[Mutation]) {
        if account == self.account
            && events.iter().any(|event| {
                !event.own
                    && !event.group
                    && event.peer == self.peer
                    && event.target == self.target
                    && matches!(
                        &event.action,
                        MutationAction::Revoke | MutationAction::RemovedForMe
                    )
            })
            && let Some(permit) = self.permit.upgrade()
        {
            permit.store(false, Ordering::Release);
        }
    }
}

#[derive(Clone)]
struct PhotoPermit {
    allowed: Arc<AtomicBool>,
    gap: Arc<AtomicBool>,
}

impl PhotoPermit {
    fn watch(worker: &Session, route: Route, target: Scope) -> Self {
        let allowed = Arc::new(AtomicBool::new(true));
        *worker
            .photo_watch
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(PhotoWatch {
            account: route.account,
            peer: route.peer,
            target,
            permit: Arc::downgrade(&allowed),
        });
        Self {
            allowed,
            gap: worker.private_removals_incomplete.clone(),
        }
    }

    fn live(&self) -> bool {
        self.allowed.load(Ordering::Acquire) && !self.gap.load(Ordering::Acquire)
    }
}

#[cfg(feature = "voice-playback")]
pub(super) struct VoiceWatch {
    account: Scope,
    peer: Scope,
    permit: std::sync::Weak<AtomicBool>,
    group: Option<(u64, std::sync::Weak<std::sync::atomic::AtomicU64>)>,
}

#[cfg(feature = "voice-playback")]
impl VoiceWatch {
    pub(super) fn group_verdict(&self, account: Scope, request: u64, until_ns: Option<u64>) {
        let Some((expected, expires)) = &self.group else {
            return;
        };
        if self.account != account || *expected != request {
            return;
        }
        let (Some(permit), Some(expires)) = (self.permit.upgrade(), expires.upgrade()) else {
            return;
        };
        let prior = expires.load(Ordering::Acquire);
        if permit.load(Ordering::Acquire)
            && (prior == 0 || wire::group_voice_output_live(prior))
            && let Some(until) =
                until_ns.filter(|until| *until > prior && wire::group_voice_output_live(*until))
            && expires
                .compare_exchange(prior, until, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
        {
            return;
        }
        permit.store(false, Ordering::Release);
    }

    pub(super) fn revoke_if_changed(&self, account: Scope, events: &[Mutation]) {
        if self.account == account
            && events.iter().any(|event| {
                !event.own
                    && event.group == self.group.is_some()
                    && event.peer == self.peer
                    && (matches!(&event.action, MutationAction::Revoke)
                        || !event.group && matches!(&event.action, MutationAction::RemovedForMe))
            })
            && let Some(permit) = self.permit.upgrade()
        {
            permit.store(false, Ordering::Release);
        }
    }
}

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
            && (purpose == MediaPurpose::Save
                || (crate::inbox::ordinary_linked_route(ctx, durable, self.chat)
                    && durable.context_chat(self.chat).is_none()
                    && !durable.history_pending(self.chat)))
            && (purpose != MediaPurpose::PlayVoice
                || (self.route.account != self.route.peer
                    && !worker.private_removals_incomplete.load(Ordering::Acquire)
                    && !durable.linked_date_open(self.chat)))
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
    #[cfg(feature = "voice-playback")]
    VoiceDecode(Reviewed, Receiver<Option<voice::Clip>>),
    #[cfg(feature = "voice-playback")]
    BeforePlayback(Reviewed, voice::Clip, Ticket<LinkedMediaReference>),
    #[cfg(feature = "voice-playback")]
    AwaitGroupVoice(voice::Clip, std::time::Instant),
    #[cfg(feature = "voice-playback")]
    Playing(VoiceJob),
    Save(
        Arc<AtomicBool>,
        Receiver<Result<PdfCopyOutcome, PdfCopyUnavailable>>,
    ),
    Done(&'static str, Option<String>),
}

impl Stage {
    fn job_pending_without_session(&self) -> bool {
        match self {
            Self::Decode(_, _, done) => matches!(done.try_recv(), Err(TryRecvError::Empty)),
            #[cfg(feature = "voice-playback")]
            Self::VoiceDecode(_, done) => matches!(done.try_recv(), Err(TryRecvError::Empty)),
            #[cfg(feature = "voice-playback")]
            Self::Playing(job) => matches!(job.done.try_recv(), Err(TryRecvError::Empty)),
            _ => false,
        }
    }

    fn outstanding(&self) -> bool {
        match self {
            Self::Fetch(_) | Self::Save(..) | Self::Decode(..) => true,
            #[cfg(feature = "voice-playback")]
            Self::VoiceDecode(..) | Self::Playing(_) => true,
            _ => false,
        }
    }

    fn revoke(&self) -> bool {
        match self {
            Self::Fetch(_) => true, // Drain this one result; never authorize another automatically.
            #[cfg(feature = "voice-playback")]
            Self::VoiceDecode(..) | Self::Playing(_) => true,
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

#[cfg(feature = "voice-playback")]
struct VoiceJob {
    control: Arc<voice::Playback>,
    done: Receiver<voice::Played>,
}

enum PanelAction {
    Close,
    Start,
    None,
    #[cfg(feature = "voice-playback")]
    Voice(voice::Command),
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
    photo_permit: Option<PhotoPermit>,
    #[cfg(feature = "voice-playback")]
    voice_permit: Option<Arc<AtomicBool>>,
    #[cfg(feature = "voice-playback")]
    group_playback: Option<GroupPlayback>,
}

#[cfg(feature = "voice-playback")]
struct GroupPlayback {
    request: u64,
    expires: Arc<std::sync::atomic::AtomicU64>,
    retired: std::cell::Cell<bool>,
}

#[cfg(feature = "voice-playback")]
impl GroupPlayback {
    fn retire(&self, worker: &Session, visit: Visit) {
        if worker.epoch == visit.epoch && !self.retired.replace(true) {
            let _ = worker.reply(Control::RetireGroupVoice {
                request: self.request,
            });
        }
    }
}

impl Form {
    fn revoke(&self) -> bool {
        if let Some(permit) = &self.photo_permit {
            permit.allowed.store(false, Ordering::Release);
        }
        #[cfg(feature = "voice-playback")]
        if let Some(permit) = &self.voice_permit {
            permit.store(false, Ordering::Release);
        }
        self.stage.revoke()
    }

    fn permit_live(&self) -> bool {
        if self
            .photo_permit
            .as_ref()
            .is_some_and(|permit| !permit.live())
        {
            return false;
        }
        #[cfg(feature = "voice-playback")]
        if let Some(permit) = &self.voice_permit {
            return permit.load(Ordering::Acquire)
                && self.group_playback.as_ref().is_none_or(|group| {
                    let until = group.expires.load(Ordering::Acquire);
                    until == 0 || wire::group_voice_output_live(until)
                });
        }
        true
    }

    #[cfg(feature = "voice-playback")]
    fn watch_playback(&mut self, worker: &Session, request: u64) {
        let permit = Arc::new(AtomicBool::new(true));
        self.group_playback = self.visit.route.group.then(|| GroupPlayback {
            request,
            expires: Arc::new(std::sync::atomic::AtomicU64::new(0)),
            retired: std::cell::Cell::new(false),
        });
        *worker.voice_watch.lock().unwrap_or_else(|e| e.into_inner()) = Some(VoiceWatch {
            account: self.visit.route.account,
            peer: self.visit.route.peer,
            permit: Arc::downgrade(&permit),
            group: self
                .group_playback
                .as_ref()
                .map(|group| (group.request, Arc::downgrade(&group.expires))),
        });
        self.voice_permit = Some(permit);
    }
}

#[cfg(feature = "voice-playback")]
fn start_voice_output(
    ctx: &Context,
    worker: &Session,
    clip: voice::Clip,
    permit: Arc<AtomicBool>,
    group_until: Option<Arc<std::sync::atomic::AtomicU64>>,
) -> Stage {
    let linked = worker.live.clone();
    let gap = worker.private_removals_incomplete.clone();
    let control = Arc::new(voice::Playback::new(&clip));
    let playback = control.clone();
    let (send, done) = sync_channel(1);
    let repaint = ctx.clone();
    let start = thread::Builder::new()
        .name("wasabi-voice-play".into())
        .spawn(move || {
            let outcome = clip.play(&playback, || {
                permit.load(Ordering::Acquire)
                    && linked.load(Ordering::Acquire)
                    && !gap.load(Ordering::Acquire)
                    && group_until.as_ref().is_none_or(|until| {
                        wire::group_voice_output_live(until.load(Ordering::Acquire))
                    })
            });
            let _ = send.send(outcome);
            repaint.request_repaint();
        });
    if start.is_ok() {
        Stage::Playing(VoiceJob { control, done })
    } else {
        Stage::note("Couldn’t start the Linux audio output.")
    }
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
            && durable.whatsapp_compose_route(chat).is_some_and(|route| {
                purpose != MediaPurpose::PlayVoice
                    || (cfg!(feature = "voice-playback") && route.account != route.peer)
            })
            && (purpose != MediaPurpose::Save || durable.pdf_copy_root().is_some())
            && session.is_some_and(|worker| {
                (purpose != MediaPurpose::PlayVoice
                    || !worker.private_removals_incomplete.load(Ordering::Acquire))
                    && worker.live.load(Ordering::Acquire)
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
            photo_permit: None,
            #[cfg(feature = "voice-playback")]
            voice_permit: None,
            #[cfg(feature = "voice-playback")]
            group_playback: None,
        });
        ctx.request_repaint();
    }

    pub(super) fn is_open(&self) -> bool {
        self.form.as_ref().is_some_and(|form| form.visible)
    }

    #[cfg(feature = "voice-playback")]
    pub(super) fn prune_voice(
        &mut self,
        ctx: &Context,
        model: &Model,
        durable: Option<&DurableText>,
        worker: Option<&Session>,
    ) {
        if self.form.as_ref().is_some_and(|form| {
            form.purpose == MediaPurpose::PlayVoice
                && !durable.zip(worker).is_some_and(|(durable, worker)| {
                    form.permit_live()
                        && !durable.linked_find_open()
                        && !durable.linked_send_review_open()
                        && form
                            .visit
                            .current(ctx, model, durable, worker, form.purpose)
                })
        }) {
            // Stop even if a competing cover wins this frame and normal
            // media polling/painting below it never runs.
            if let (Some(form), Some(worker)) = (self.form.as_ref(), worker)
                && let Some(group) = &form.group_playback
            {
                group.retire(worker, form.visit);
            }
            self.revoke();
        }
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
            form.purpose != MediaPurpose::Save
                && route.account == account
                && events.iter().any(|event| {
                    !event.own
                        && event.peer == route.peer
                        && event.group == route.group
                        && (matches!(&event.action, MutationAction::Revoke)
                            || form.purpose == MediaPurpose::PlayVoice
                                && matches!(&event.action, MutationAction::RemovedForMe))
                })
        }) {
            // Stop in-memory use before a possibly matching tombstone
            // from this exact selected chat has finished committing.
            self.revoke();
        }
    }

    pub(super) fn revoke(&mut self) {
        if let Some(form) = &mut self.form {
            if form.revoke() {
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
            form.revoke();
            if form.stage.job_pending_without_session() {
                form.visible = false;
                self.form = Some(form);
                ctx.request_repaint_after(Duration::from_millis(40));
            }
            return;
        };
        let current = form.visible
            && form.permit_live()
            && form
                .visit
                .current(ctx, model, durable, worker, form.purpose);
        if !current {
            let _ = form.revoke();
            #[cfg(feature = "voice-playback")]
            if let Some(group) = &form.group_playback {
                group.retire(worker, form.visit);
            }
            form.visible = false;
        }
        let exact_session = worker.epoch == form.visit.epoch
            && matches!(worker.status(), Status::Linked(account) if account == form.visit.route.account);
        let visit = form.visit;
        let preview = form.purpose == MediaPurpose::ViewPng;
        let playing_voice = form.purpose == MediaPurpose::PlayVoice;
        let waiting = !matches!(
            &form.stage,
            Stage::Ready(_) | Stage::Done(..) | Stage::Photo(_)
        );
        let unavailable = if playing_voice && visit.route.group {
            "Playback isn’t available. Group voice notes must arrive during this connection after a recent Group Details review, from a verified member."
        } else if playing_voice {
            "Playback isn’t available for this voice note. Only a short ordinary voice note received on this connection can be played."
        } else if preview {
            "This connection can’t verify a viewable original PNG. Only ordinary PNGs received in this connection are eligible, while the preview remains available."
        } else {
            "This connection doesn’t have a downloadable copy of this attachment. Only supported attachments up to 8 MiB may be available."
        };
        let changed = if playing_voice {
            "This voice note or conversation changed. Playback didn’t start."
        } else if preview {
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
                        && accepts(form.purpose, reference.kind, reference.bytes)
                        && (!playing_voice
                            || visit.route.group == reference.group_voice_author().is_some())
                        && form.declared.is_none_or(|expected| {
                            expected == (reference.kind, reference.bytes)
                        }) =>
                {
                    let photo = reference
                        .direct_photo_target()
                        .map(|key| PhotoPermit::watch(worker, visit.route, key));
                    if photo.as_ref().is_some_and(|permit| !permit.live()) {
                        Stage::note(
                            "Couldn’t verify photo removal updates. Nothing was downloaded.",
                        )
                    } else {
                        form.photo_permit = photo;
                        match worker.review_media(reference, form.purpose) {
                            Some(request) => Stage::Inspect(Reviewed { request, reference }),
                            None => Stage::note("The connection is busy. Nothing was downloaded."),
                        }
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
                    let photo = form.photo_permit.clone();
                    let (send, done) = sync_channel(1);
                    let repaint = ctx.clone();
                    let start = thread::Builder::new()
                        .name("wasabi-linked-photo".into())
                        .spawn(move || {
                            let live = || {
                                permit.load(Ordering::Acquire)
                                    && linked.load(Ordering::Acquire)
                                    && photo.as_ref().is_none_or(PhotoPermit::live)
                            };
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
                #[cfg(feature = "voice-playback")]
                Some(Ok(reference))
                    if playing_voice
                        && reference == reviewed.reference
                        && bytes.len() as u64 == reference.bytes =>
                {
                    if let Some(permit) = form.voice_permit.clone() {
                        let linked = worker.live.clone();
                        let gap = worker.private_removals_incomplete.clone();
                        let (send, done) = sync_channel(1);
                        let repaint = ctx.clone();
                        let start = thread::Builder::new()
                            .name("wasabi-voice-decode".into())
                            .spawn(move || {
                                let live = || {
                                    permit.load(Ordering::Acquire)
                                        && linked.load(Ordering::Acquire)
                                        && !gap.load(Ordering::Acquire)
                                };
                                let clip = voice::Clip::decode(&bytes, live);
                                let _ = send.send(clip);
                                repaint.request_repaint();
                            });
                        if start.is_ok() {
                            Stage::VoiceDecode(reviewed, done)
                        } else {
                            Stage::note("Couldn’t prepare the voice note. Playback didn’t start.")
                        }
                    } else {
                        Stage::note(changed)
                    }
                }
                Some(Ok(reference))
                    if form.purpose == MediaPurpose::Save && reference == reviewed.reference =>
                {
                    match durable.pdf_copy_root() {
                        Some(root) => {
                            let working = Arc::new(AtomicBool::new(true));
                            let permit = working.clone();
                            let linked = worker.live.clone();
                            let photo = form.photo_permit.clone();
                            let (send, done) = sync_channel(1);
                            let repaint = ctx.clone();
                            let start = thread::Builder::new()
                                .name("wasabi-linked-copy".into())
                                .spawn(move || {
                                    let result = reference.save_copy(&root, &bytes, || {
                                        permit.load(Ordering::Acquire)
                                            && linked.load(Ordering::Acquire)
                                            && photo.as_ref().is_none_or(PhotoPermit::live)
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
            #[cfg(feature = "voice-playback")]
            Stage::VoiceDecode(reviewed, done) => match done.try_recv() {
                Err(TryRecvError::Empty) => Stage::VoiceDecode(reviewed, done),
                _ if !current => return,
                Ok(Some(clip)) => match check() {
                    Ok(ticket) => Stage::BeforePlayback(reviewed, clip, ticket),
                    Err(_) => Stage::note(changed),
                },
                _ => Stage::note(
                    "This voice note couldn’t be verified as one complete, short mono Opus stream.",
                ),
            },
            #[cfg(feature = "voice-playback")]
            Stage::BeforePlayback(reviewed, clip, ticket) if current && playing_voice => {
                match ticket.poll() {
                    None => Stage::BeforePlayback(reviewed, clip, ticket),
                    Some(Ok(reference)) if reference == reviewed.reference => {
                        if let Some(group) = &form.group_playback {
                            if group.request == reviewed.request
                                && worker.reply(Control::AuthorizeGroupVoice {
                                    request: group.request,
                                })
                            {
                                Stage::AwaitGroupVoice(
                                    clip,
                                    std::time::Instant::now() + Duration::from_secs(3),
                                )
                            } else {
                                Stage::note(changed)
                            }
                        } else if let Some(permit) = form.voice_permit.clone() {
                            start_voice_output(ctx, worker, clip, permit, None)
                        } else {
                            Stage::note(changed)
                        }
                    }
                    _ => Stage::note(changed),
                }
            }
            #[cfg(feature = "voice-playback")]
            Stage::AwaitGroupVoice(clip, deadline) if current => {
                match (&form.group_playback, &form.voice_permit) {
                    (Some(group), Some(permit))
                        if wire::group_voice_output_live(group.expires.load(Ordering::Acquire)) =>
                    {
                        start_voice_output(
                            ctx,
                            worker,
                            clip,
                            permit.clone(),
                            Some(group.expires.clone()),
                        )
                    }
                    (Some(group), Some(_))
                        if group.expires.load(Ordering::Acquire) == 0
                            && std::time::Instant::now() < deadline =>
                    {
                        Stage::AwaitGroupVoice(clip, deadline)
                    }
                    _ => Stage::note(
                        "The group membership review is no longer current. Playback didn’t start.",
                    ),
                }
            }
            #[cfg(feature = "voice-playback")]
            Stage::Playing(job) => match job.done.try_recv() {
                Err(TryRecvError::Empty) => Stage::Playing(job),
                _ if !current => return,
                Ok(voice::Played::Finished) => Stage::note("Playback ended. No copy was saved."),
                Ok(voice::Played::Stopped) => Stage::note("Playback stopped. No copy was saved."),
                Ok(voice::Played::NoOutput) => Stage::note(
                    "No compatible default Linux audio output is available. No copy was saved.",
                ),
                Ok(voice::Played::Expired) => {
                    Stage::note("The playback time limit expired. No copy was saved.")
                }
                Ok(voice::Played::ControlFailed) => Stage::note(
                    "The Linux audio output couldn’t safely pause or resume. Playback stopped.",
                ),
                _ => Stage::note(
                    "The Linux audio output stopped accepting the voice note. No copy was saved.",
                ),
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
            state @ (Stage::Ready(_) | Stage::Done(..) | Stage::Photo(_)) if current => state,
            _ => return,
        };
        #[cfg(feature = "voice-playback")]
        if matches!(&form.stage, Stage::Done(..))
            && let Some(group) = &form.group_playback
        {
            group.retire(worker, form.visit);
        }
        if form.visible || form.stage.outstanding() {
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
                form.permit_live()
                    && form
                        .visit
                        .current(ctx, model, durable, worker, form.purpose)
            })
        }) {
            #[cfg(feature = "voice-playback")]
            if let (Some(form), Some(worker)) = (self.form.as_ref(), session)
                && let Some(group) = &form.group_playback
            {
                group.retire(worker, form.visit);
            }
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
        let playing_voice = form.purpose == MediaPurpose::PlayVoice;
        #[cfg(feature = "voice-playback")]
        let playback = match &form.stage {
            Stage::Playing(job) => Some(job.control.snapshot()),
            _ => None,
        };
        #[cfg(feature = "voice-playback")]
        let stopping = playback.is_some();
        #[cfg(not(feature = "voice-playback"))]
        let stopping = false;
        let modal =
            egui::Modal::new(Id::new(("whatsapp-download", form.visit.view))).show(ctx, |ui| {
                ui.set_width(420.0);
                ui.heading(if playing_voice {"Play WhatsApp voice note"}
                    else if preview {"View WhatsApp PNG"} else {"Download WhatsApp attachment"});
                if let Some(chat) = model.active_chat() {
                    ui.label(&chat.name);
                }
                ui.weak(format!("Message #{}", form.visit.message));
                match &form.stage {
                    Stage::Ready(reviewed) => {
                        let name = reviewed.reference.kind.label();
                        ui.label(format!("{name} · {} bytes", reviewed.reference.bytes));
                        ui.label(if playing_voice {
                            "Download this original once into memory and play it on your default audio output. Wasabi won’t save a file or send a played receipt."
                        } else if preview {
                            "Fetch this original once and show it inside Wasabi. No file will be saved or opened in another app."
                        } else {
                            "Download one copy into this Workspace. Wasabi won’t open the file."
                        });
                        if playing_voice && form.visit.route.group {
                            ui.weak("Playback depends on the current group review and stops if it changes.");
                        }
                    }
                    Stage::Read(_) | Stage::Inspect(_) => {
                        ui.label("Checking availability…");
                    }
                    Stage::BeforeFetch(..) | Stage::Fetch(_) => {
                        ui.label(if playing_voice {"Fetching this voice note once. Closing discards it."}
                            else if preview {"Fetching this photo… Closing discards it."}
                            else {"Downloading… Closing discards any result that hasn’t been saved."});
                    }
                    Stage::BeforeUse(..) | Stage::Save(..) => {
                        ui.label(if playing_voice {"Rechecking this saved voice note…"}
                            else if preview {"Rechecking the exact saved photo…"} else {"Saving verified copy…"});
                    }
                    Stage::Decode(..) | Stage::BeforeDisplay(..) => {ui.label("Preparing the verified still PNG…");}
                    #[cfg(feature = "voice-playback")]
                    Stage::VoiceDecode(..) | Stage::BeforePlayback(..) => {ui.label("Preparing the verified voice note…");}
                    #[cfg(feature = "voice-playback")]
                    Stage::AwaitGroupVoice(..) => {ui.label("Rechecking the current group review…");}
                    #[cfg(feature = "voice-playback")]
                    Stage::Playing(_) => {
                        if let Some(status) = playback {
                            use voice::Phase;
                            ui.label(match status.phase {
                                Phase::Opening => "Starting the Linux audio output…",
                                Phase::Playing | Phase::Pausable => "Playing voice note",
                                Phase::Pausing => "Pausing…",
                                Phase::Paused => "Playback paused",
                                Phase::Resuming => "Resuming…",
                                Phase::Finishing => "Finishing the audio already submitted…",
                            });
                            if status.phase != Phase::Opening {
                                ui.add(egui::ProgressBar::new(status.submitted)
                                    .text("Audio submitted to output"));
                            }
                            if status.phase == Phase::Playing {
                                ui.weak("Pause isn’t available on this audio output.");
                            }
                            if status.phase == Phase::Paused {
                                ui.weak("Pausing doesn’t extend the playback time limit.");
                            }
                        }
                    }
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
                    let label = if stopping {
                        "Stop playback"
                    } else if form.declared.is_some() {
                        "Back to shared media"
                    } else {
                        "Close"
                    };
                    let close = ui.button(label);
                    let close = if stopping { super::star_action::fresh_activation(ctx, &close) }
                        else { close.clicked_by(PointerButton::Primary) };
                    let start = if matches!(&form.stage, Stage::Ready(_)) {
                        let confirm =
                            ui.add_enabled(form.armed, egui::Button::new(if playing_voice {"Download and play voice note"}
                                else if preview {"Download and view PNG"} else {"Download and save copy"}));
                        super::star_action::fresh_activation(ctx, &confirm)
                    } else {
                        false
                    };
                    #[cfg(feature = "voice-playback")]
                    if let Some(command) = playback.and_then(|view| view.phase.command()) {
                        let button = ui.button(command.label());
                        if !close && super::star_action::fresh_activation(ctx, &button) {
                            return PanelAction::Voice(command);
                        }
                    }
                    if close {
                        PanelAction::Close
                    } else if start {
                        PanelAction::Start
                    } else {
                        PanelAction::None
                    }
                })
                .inner
            });
        let action = &modal.inner;
        if matches!(action, PanelAction::Close)
            || modal.should_close()
            || ctx.input(|i| i.key_pressed(Key::Escape))
        {
            #[cfg(feature = "voice-playback")]
            if let (Some(group), Some(worker)) = (&form.group_playback, session) {
                group.retire(worker, form.visit);
            }
            self.revoke();
            ctx.request_repaint();
        } else if matches!(action, PanelAction::Start) {
            let stage = std::mem::replace(&mut form.stage, Stage::note("Download canceled."));
            if let Stage::Ready(reviewed) = stage {
                let visit = form.visit;
                form.stage = match durable.linked_media_reference(
                    visit.route.account,
                    visit.chat,
                    visit.message,
                ) {
                    Ok(ticket) => {
                        #[cfg(feature = "voice-playback")]
                        if playing_voice && let Some(worker) = session {
                            form.watch_playback(worker, reviewed.request);
                        }
                        Stage::BeforeFetch(reviewed, ticket)
                    }
                    Err(_) => {
                        Stage::note("Couldn’t recheck this attachment. Nothing was downloaded.")
                    }
                };
                form.armed = false;
            }
            ctx.request_repaint();
        } else {
            #[cfg(feature = "voice-playback")]
            if let (PanelAction::Voice(command), Stage::Playing(job)) = (action, &form.stage) {
                job.control.request(*command);
                ctx.request_repaint();
            }
            if neutral && !form.armed && matches!(form.stage, Stage::Ready(_)) {
                form.armed = true;
                ctx.request_repaint();
            }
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
            group_author: if purpose == MediaPurpose::PlayVoice {
                reference.group_voice_author()
            } else {
                None
            },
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
