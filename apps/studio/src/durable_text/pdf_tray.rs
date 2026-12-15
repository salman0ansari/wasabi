//! A scoped, inert shelf for saved local PDFs. No bytes, path, filename or
//! content fingerprint is ever projected through the shell or conversation.
use std::{
    fs::File,
    num::NonZeroU64,
    path::Path,
    sync::mpsc::{Receiver, TryRecvError, sync_channel},
    thread,
    time::Duration,
};

use eframe::egui::{self, Context, Event, Id, Key, Modifiers, PointerButton, Response, Ui};
use wasabi_backend::{
    ConversationId,
    application::{Error, ImageTicket, LocalApplication, Ticket},
    local_documents::{
        DocumentChat, DocumentChatStamp, DocumentCursor, DocumentPage, PdfCopyOutcome, PdfReceipt,
        PdfSaveIntent, PdfSaveOutcome, PreparedPdf, SavedDocument, SavedDocumentRef,
    },
};

use super::{
    DurableText, now_millis,
    pdf_input::{PdfRoot, PdfVisit, ReadStamp, Refusal, VisitStamp},
};
use crate::{model::Model, shell, timeline};

pub(super) const ACTION: &str = "Saved PDFs…";
const PAGE_SIZE: usize = 8;
const MAX_BYTES: u64 = 8 * 1024 * 1024;
const TICK: Duration = Duration::from_millis(24);
const BUSY: &str = "The local PDF worker is busy. Try again after it finishes.";
const UNAVAILABLE: &str = "Saved PDFs are unavailable for this local chat.";
const CHANGED: &str = "The local chat changed. Close and reopen Saved PDFs.";
const UNKNOWN: &str = "The save status is unknown. Check saved status without saving again.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Scope {
    window: NonZeroU64,
    actor: u128,
    chat: ConversationId,
    selection: u64,
    view_epoch: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct Visit {
    scope: Scope,
    generation: u64,
}

#[derive(Clone, Copy)]
struct Pending {
    owner: Scope,
    intent: PdfSaveIntent,
    bytes: u64,
    now_ms: i64,
}

impl Pending {
    fn accepts(self, row: &SavedDocument) -> bool {
        row.conversation == self.owner.chat
            && row.id.get() > 0
            && row.byte_size == self.bytes
            && row.saved_ms == self.now_ms
    }

    fn can_check(self, scope: Scope) -> bool {
        self.owner.window == scope.window
            && self.owner.actor == scope.actor
            && self.owner.view_epoch == scope.view_epoch
    }
}

type OpenResult = Result<(File, ReadStamp), Refusal>;

enum Stage {
    Chat(Ticket<DocumentChat>),
    Reading(Ticket<DocumentPage>),
    Shelf,
    Opening(Receiver<OpenResult>),
    Preparing(ImageTicket<PreparedPdf>, ReadStamp),
    Review(PreparedPdf),
    Saving(Ticket<PdfSaveOutcome>, Pending),
    Checking(Ticket<PdfReceipt>, Pending),
    Copying(ImageTicket<PdfCopyOutcome>, i64),
    Refused(&'static str),
}

struct Panel {
    visit: Visit,
    authority: Option<DocumentChatStamp>,
    input: Option<(PdfVisit, VisitStamp)>,
    stage: Stage,
    page: Option<DocumentPage>,
    on_first_page: bool,
    notice: Option<&'static str>,
    copy_output: Option<String>,
    armed: bool,
    keyboard_owned: bool,
    previous_focus: Option<Id>,
}

enum Retired {
    Chat(Ticket<DocumentChat>),
    Reading(Ticket<DocumentPage>),
    Opening(Receiver<OpenResult>),
    Preparing(ImageTicket<PreparedPdf>),
    Saving(Ticket<PdfSaveOutcome>, Pending),
    Checking(Ticket<PdfReceipt>, Pending),
    Copying(ImageTicket<PdfCopyOutcome>),
}

#[derive(Default)]
pub(super) struct PdfTray {
    panel: Option<Panel>,
    retired: Option<Retired>,
    recovery: Option<Pending>,
    view_epoch: u64,
    next_visit: u64,
    next_input: u64,
    restore_focus: Option<(Scope, Id)>,
    shield_releases: bool,
}

enum Action {
    First,
    Next(DocumentCursor),
    Close,
    DiscardReview,
    Save,
    Check,
    Copy(SavedDocumentRef, i64),
}

fn workspace_error(error: &Error) -> &'static str {
    match error {
        Error::QueueFull | Error::ImageBusy => BUSY,
        Error::Local(wasabi_backend::Error::Conflict) => CHANGED,
        Error::Local(wasabi_backend::Error::Invalid("local PDF storage limit")) => {
            "The local saved PDF limit has been reached. Nothing was added."
        }
        Error::Local(wasabi_backend::Error::MissingReference) => UNAVAILABLE,
        _ => "Could not complete this local PDF operation.",
    }
}

fn poll_open(inbox: &Receiver<OpenResult>) -> Option<OpenResult> {
    match inbox.try_recv() {
        Ok(result) => Some(result),
        Err(TryRecvError::Empty) => None,
        Err(TryRecvError::Disconnected) => Some(Err(Refusal::Unavailable)),
    }
}

fn checked_page(chat: ConversationId, page: &DocumentPage) -> bool {
    page.rows.len() <= PAGE_SIZE
        && (page.next.is_none() || !page.rows.is_empty())
        && page.rows.iter().all(|row| {
            row.conversation == chat
                && row.id.get() > 0
                && row.saved_ms >= 0
                && (1..=MAX_BYTES).contains(&row.byte_size)
        })
        && page
            .rows
            .windows(2)
            .all(|pair| pair[0].id.get() > pair[1].id.get())
}

fn read_page(
    app: &LocalApplication,
    scope: DocumentChatStamp,
    cursor: Option<DocumentCursor>,
) -> Stage {
    match app.pdf_page(scope, cursor, PAGE_SIZE) {
        Ok(ticket) => Stage::Reading(ticket),
        Err(error) => Stage::Refused(workspace_error(&error)),
    }
}

fn saved_outcome(pending: Pending, response: &Result<PdfSaveOutcome, Error>) -> Option<bool> {
    match response {
        Ok(PdfSaveOutcome::Saved(row)) if pending.accepts(row) => Some(true),
        Ok(PdfSaveOutcome::AlreadyStored(row)) if pending.accepts(row) => Some(false),
        _ => None,
    }
}

fn known_save_denial(error: &Error) -> bool {
    matches!(
        error,
        Error::Local(
            wasabi_backend::Error::Conflict
                | wasabi_backend::Error::MissingReference
                | wasabi_backend::Error::Invalid(_)
        )
    )
}

fn checked_copy_path(id: i64, reported: String) -> Option<String> {
    (id > 0 && reported == format!("attachments-v1/pdf-copies/PDF-{id}.pdf")).then_some(reported)
}

fn consume_drop(ctx: &Context) -> Vec<egui::DroppedFile> {
    ctx.input_mut(|input| std::mem::take(&mut input.raw.dropped_files))
}

fn strip_activation(ctx: &Context, all: bool) {
    ctx.input_mut(|input| {
        input.events.retain(|event| {
            !matches!(
                event,
                Event::Key { key: Key::Enter | Key::Space, pressed: true, repeat, .. }
                    if all || *repeat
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

impl PdfTray {
    fn begin(&mut self, ctx: &Context, app: &LocalApplication, scope: Scope) {
        if self.panel.is_some() || self.retired.is_some() {
            return;
        }
        let Some(generation) = self.next_visit.checked_add(1) else {
            return;
        };
        self.next_visit = generation;
        let stage = match app.pdf_chat(scope.chat) {
            Ok(ticket) => Stage::Chat(ticket),
            Err(error) => Stage::Refused(workspace_error(&error)),
        };
        let previous_focus = ctx.memory_mut(|memory| {
            let previous_focus = memory.focused();
            if let Some(id) = previous_focus {
                memory.surrender_focus(id);
            }
            previous_focus
        });
        self.panel = Some(Panel {
            visit: Visit { scope, generation },
            authority: None,
            input: None,
            stage,
            page: None,
            on_first_page: true,
            notice: None,
            copy_output: None,
            armed: false,
            keyboard_owned: false,
            previous_focus,
        });
        // A path delivered in the same frame as the menu click is not yet a
        // drop onto a previously open, attested shelf.
        consume_drop(ctx);
        ctx.request_repaint();
    }

    fn dismiss(&mut self, ctx: &Context, restore_focus: bool) {
        let Some(panel) = self.panel.take() else {
            return;
        };
        debug_assert!(self.retired.is_none());
        // Revoke the opened-file lease before any ready result is polled.
        drop(panel.input);
        self.retired = match panel.stage {
            Stage::Chat(ticket) => Some(Retired::Chat(ticket)),
            Stage::Reading(ticket) => Some(Retired::Reading(ticket)),
            Stage::Opening(receiver) => Some(Retired::Opening(receiver)),
            Stage::Preparing(ticket, _) => Some(Retired::Preparing(ticket)),
            Stage::Saving(ticket, pending) => Some(Retired::Saving(ticket, pending)),
            Stage::Checking(ticket, pending) => Some(Retired::Checking(ticket, pending)),
            Stage::Copying(ticket, _) => Some(Retired::Copying(ticket)),
            _ => None,
        };
        self.restore_focus = if restore_focus {
            panel.previous_focus.map(|focus| (panel.visit.scope, focus))
        } else {
            None
        };
        strip_activation(ctx, true);
        ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape));
        self.shield_releases = true;
        consume_drop(ctx);
        ctx.request_repaint();
    }

    fn drain(&mut self, ctx: &Context) {
        let Some(retired) = self.retired.take() else {
            return;
        };
        macro_rules! drain {
            ($variant:ident, $ticket:expr, $ready:expr) => {
                if !$ready {
                    self.retired = Some(Retired::$variant($ticket));
                }
            };
        }
        match retired {
            Retired::Chat(ticket) => drain!(Chat, ticket, ticket.poll().is_some()),
            Retired::Reading(ticket) => drain!(Reading, ticket, ticket.poll().is_some()),
            Retired::Opening(receiver) => drain!(Opening, receiver, poll_open(&receiver).is_some()),
            Retired::Preparing(mut ticket) => drain!(Preparing, ticket, ticket.poll().is_some()),
            Retired::Copying(mut ticket) => drain!(Copying, ticket, ticket.poll().is_some()),
            Retired::Saving(ticket, pending) => match ticket.poll() {
                Some(response) => {
                    if saved_outcome(pending, &response).is_none()
                        && !response.as_ref().is_err_and(known_save_denial)
                    {
                        self.recovery = Some(pending);
                    }
                }
                None => self.retired = Some(Retired::Saving(ticket, pending)),
            },
            Retired::Checking(ticket, pending) => match ticket.poll() {
                Some(Ok(PdfReceipt::Missing)) => self.recovery = None,
                Some(Ok(PdfReceipt::Stored(row))) if pending.accepts(&row) => self.recovery = None,
                Some(_) => self.recovery = Some(pending),
                None => self.retired = Some(Retired::Checking(ticket, pending)),
            },
        }
        if self.retired.is_some() {
            ctx.request_repaint_after(TICK);
        }
    }

    fn poll(&mut self, ctx: &Context, app: &LocalApplication, root: Option<&PdfRoot>) {
        let Some(panel) = &mut self.panel else {
            return;
        };
        let scope = panel.visit.scope;
        let stage = std::mem::replace(&mut panel.stage, Stage::Shelf);
        panel.stage = match stage {
            Stage::Chat(ticket) => match ticket.poll() {
                Some(Ok(chat))
                    if chat.conversation == scope.chat
                        && chat.stamp.conversation() == scope.chat =>
                {
                    panel.authority = Some(chat.stamp);
                    read_page(app, chat.stamp, None)
                }
                Some(Ok(_)) => Stage::Refused(UNAVAILABLE),
                Some(Err(error)) => Stage::Refused(workspace_error(&error)),
                None => Stage::Chat(ticket),
            },
            Stage::Reading(ticket) => match ticket.poll() {
                Some(Ok(page)) if checked_page(scope.chat, &page) => {
                    panel.page = Some(page);
                    panel.armed = false;
                    Stage::Shelf
                }
                Some(Ok(_)) => {
                    panel.page = None;
                    Stage::Refused("The saved PDF list could not be verified.")
                }
                Some(Err(error)) => {
                    panel.page = None;
                    Stage::Refused(workspace_error(&error))
                }
                None => Stage::Reading(ticket),
            },
            Stage::Opening(receiver) => match poll_open(&receiver) {
                Some(result) => {
                    let submitted = match result {
                        Ok((file, read)) => match (panel.authority, panel.input.as_ref()) {
                            (Some(authority), Some((lease, stamp)))
                                if lease.is_live(*stamp)
                                    && root.is_some_and(|root| {
                                        read.is_live_for_root(root, *stamp)
                                    }) =>
                            {
                                // Immediate bounded FD transfer only: no frame
                                // opens, reads, or retains the file.
                                match read.file_proof(*stamp) {
                                    Ok(proof) => app
                                        .prepare_pdf(authority, file, proof)
                                        .map(|ticket| (ticket, read))
                                        .map_err(|error| workspace_error(&error)),
                                    Err(error) => Err(error.label()),
                                }
                            }
                            _ => Err(UNAVAILABLE),
                        },
                        Err(error) => Err(error.label()),
                    };
                    match submitted {
                        Ok((ticket, read)) => Stage::Preparing(ticket, read),
                        Err(reason) => {
                            panel.input = None;
                            panel.notice = Some(reason);
                            Stage::Shelf
                        }
                    }
                }
                None => Stage::Opening(receiver),
            },
            Stage::Preparing(mut ticket, read) => match ticket.poll() {
                Some(result) => {
                    let live = panel.input.as_ref().is_some_and(|(lease, stamp)| {
                        lease.is_live(*stamp)
                            && root.is_some_and(|root| read.is_live_for_root(root, *stamp))
                    });
                    panel.input = None;
                    match result {
                        Ok(pdf)
                            if live
                                && pdf.byte_size() == read.expected_size()
                                && (1..=MAX_BYTES).contains(&pdf.byte_size()) =>
                        {
                            panel.armed = false;
                            panel.keyboard_owned = false;
                            Stage::Review(pdf)
                        }
                        _ => {
                            panel.notice = Some(
                                "Could not verify a bounded PDF for local storage. Nothing was saved.",
                            );
                            Stage::Shelf
                        }
                    }
                }
                None => Stage::Preparing(ticket, read),
            },
            Stage::Saving(ticket, pending) => match ticket.poll() {
                Some(response) => {
                    let denied = response
                        .as_ref()
                        .err()
                        .filter(|error| known_save_denial(error))
                        .map(workspace_error);
                    if let Some(fresh) = saved_outcome(pending, &response) {
                        self.recovery = None;
                        panel.notice = Some(if fresh {
                            "PDF saved locally. Nothing was sent."
                        } else {
                            "The exact PDF was already saved locally."
                        });
                        panel.on_first_page = true;
                        panel.page = None;
                        read_page(app, panel.authority.expect("attested save"), None)
                    } else if let Some(message) = denied {
                        panel.notice = Some(message);
                        Stage::Shelf
                    } else {
                        self.recovery = Some(pending);
                        panel.notice = Some(UNKNOWN);
                        panel.armed = false;
                        Stage::Shelf
                    }
                }
                None => Stage::Saving(ticket, pending),
            },
            Stage::Checking(ticket, pending) => match ticket.poll() {
                Some(Ok(PdfReceipt::Stored(row))) if pending.accepts(&row) => {
                    self.recovery = None;
                    if pending.owner.chat == scope.chat {
                        panel.notice = Some("Verified the exact PDF was saved locally.");
                        panel.on_first_page = true;
                        panel.page = None;
                        read_page(app, panel.authority.expect("attested check"), None)
                    } else {
                        panel.notice =
                            Some("Verified the earlier PDF save in the original local chat.");
                        Stage::Shelf
                    }
                }
                Some(Ok(PdfReceipt::Missing)) => {
                    self.recovery = None;
                    panel.notice =
                        Some("No matching PDF save was found. A new drop and review are required.");
                    Stage::Shelf
                }
                Some(_) => {
                    panel.notice = Some(UNKNOWN);
                    panel.armed = false;
                    Stage::Shelf
                }
                None => Stage::Checking(ticket, pending),
            },
            Stage::Copying(mut ticket, id) => match ticket.poll() {
                Some(result) => {
                    let (notice, path) = match result {
                        Ok(PdfCopyOutcome::Saved { relative_path }) => {
                            ("Verified copy saved.", checked_copy_path(id, relative_path))
                        }
                        Ok(PdfCopyOutcome::AlreadyExists { relative_path }) => (
                            "The file already exists. Nothing was overwritten.",
                            checked_copy_path(id, relative_path),
                        ),
                        Ok(PdfCopyOutcome::PossiblySaved { relative_path }) => (
                            "The copy may exist. Its final save could not be verified.",
                            checked_copy_path(id, relative_path),
                        ),
                        Err(_) => ("Could not verify and save a PDF copy.", None),
                    };
                    panel.notice = Some(if path.is_some() {
                        notice
                    } else {
                        "No PDF copy result could be verified."
                    });
                    panel.copy_output = path;
                    Stage::Shelf
                }
                None => Stage::Copying(ticket, id),
            },
            other => other,
        };
        if matches!(
            panel.stage,
            Stage::Chat(_)
                | Stage::Reading(_)
                | Stage::Opening(_)
                | Stage::Preparing(..)
                | Stage::Saving(..)
                | Stage::Checking(..)
                | Stage::Copying(..)
        ) {
            ctx.request_repaint_after(TICK);
        }
    }

    fn drop_pdf(
        &mut self,
        ctx: &Context,
        root: Option<&PdfRoot>,
        mut files: Vec<egui::DroppedFile>,
    ) {
        let Some(panel) = &mut self.panel else {
            return;
        };
        if files.is_empty() || !matches!(panel.stage, Stage::Shelf) || panel.page.is_none() {
            return;
        }
        // One unresolved exact intent may be checked, never overwritten.
        if self.recovery.is_some() {
            panel.notice = Some(UNKNOWN);
            return;
        }
        let (Some(root), Some(file)) = (root, (files.len() == 1).then(|| files.pop()).flatten())
        else {
            panel.notice = Some("Drop one PDF file from next to this Workspace, up to 8 MiB.");
            return;
        };
        let Some(path) = file.path.filter(|_| file.bytes.is_none()) else {
            panel.notice = Some("Drop one local PDF file, not pasted data or a link.");
            return;
        };
        let scope = panel.visit.scope;
        let Some(next) = self.next_input.checked_add(1) else {
            return;
        };
        let Some(stamp) = u64::try_from(scope.chat)
            .ok()
            .and_then(|id| VisitStamp::new(scope.window.get(), scope.actor, id, next))
        else {
            return;
        };
        self.next_input = next;
        let mut lease = root.visit(stamp);
        let request = match lease.admit(root, stamp, &path) {
            Ok(request) => request,
            Err(error) => {
                panel.notice = Some(error.label());
                return;
            }
        };
        let (sender, receiver) = sync_channel(1);
        let root = PdfRoot::clone(root);
        if thread::Builder::new()
            .name("wasabi-pdf-input".into())
            .spawn(move || {
                let result = request
                    .open_on_worker(&root, stamp)
                    .and_then(|opened| opened.into_worker_file(stamp));
                let _ = sender.send(result);
            })
            .is_err()
        {
            panel.notice = Some("Could not start the local PDF opener.");
            return;
        }
        panel.input = Some((lease, stamp));
        panel.stage = Stage::Opening(receiver);
        panel.notice = None;
        panel.copy_output = None;
        panel.armed = false;
        ctx.request_repaint_after(TICK);
    }

    fn show(
        &mut self,
        ctx: &Context,
        app: &LocalApplication,
        p: shell::Palette,
        input: Option<PdfRoot>,
        copy: Option<wasabi_backend::local_documents::PdfCopyRoot>,
    ) {
        let files = consume_drop(ctx);
        strip_activation(ctx, false);
        if ctx.input_mut(|input| input.consume_key(Modifiers::NONE, Key::Escape)) {
            self.dismiss(ctx, true);
            return;
        }
        // Evaluate the drop before polling; input supplied while attestation,
        // verification, paging or a previous save is pending is not deferred.
        let input_available = input.is_some();
        self.drop_pdf(ctx, input.as_ref(), files);
        self.poll(ctx, app, input.as_ref());
        let Some(panel) = self.panel.as_mut() else {
            return;
        };
        let (fresh, neutral) = activation(ctx);
        panel.keyboard_owned |= ctx.input(|input| input.key_pressed(Key::Tab));
        let keyboard = fresh && panel.keyboard_owned;
        let recovery = self
            .recovery
            .filter(|pending| pending.can_check(panel.visit.scope));
        let can_drop = input_available && self.recovery.is_none();
        let mut action = None;
        egui::Modal::new(Id::new(("saved-local-pdfs", panel.visit)))
            .frame(egui::Frame::popup(&ctx.style()).fill(p.surface).inner_margin(18))
            .show(ctx, |ui| {
                ui.set_width((ctx.screen_rect().width() - 66.).clamp(275., 420.));
                ui.heading("Saved PDFs");
                ui.weak(format!("Local chat {}", panel.visit.scope.chat));
                ui.weak("Only in this Workspace. Nothing is sent or rendered.");
                ui.separator();
                match &panel.stage {
                    Stage::Chat(_) => { ui.spinner(); ui.label("Checking this local chat…"); }
                    Stage::Reading(_) => { ui.spinner(); ui.label("Reading saved PDFs…"); }
                    Stage::Opening(_) => { ui.spinner(); ui.label("Opening the dropped PDF…"); }
                    Stage::Preparing(..) => { ui.spinner(); ui.label("Checking the dropped PDF…"); }
                    Stage::Saving(..) => { ui.spinner(); ui.label("Saving the PDF locally…"); }
                    Stage::Checking(..) => { ui.spinner(); ui.label("Checking saved status without writing…"); }
                    Stage::Copying(..) => { ui.spinner(); ui.label("Verifying and writing the local copy…"); }
                    Stage::Review(pdf) => {
                        ui.strong("Review local PDF");
                        ui.label(byte_label(pdf.byte_size()));
                        ui.weak("No original filename or path will be saved.");
                        if activated(ui.add_enabled(panel.armed, egui::Button::new("Save PDF locally")), keyboard) {
                            action = Some(Action::Save);
                        }
                        if activated(ui.button("Discard review"), keyboard) {
                            action = Some(Action::DiscardReview);
                        }
                    }
                    Stage::Shelf => {
                        if let Some(pending) = recovery {
                            let label = if pending.owner.chat == panel.visit.scope.chat {
                                "Check saved status"
                            } else {
                                ui.weak("Checks an earlier save for the original local chat, not this chat.");
                                "Check earlier saved PDF"
                            };
                            let check = ui.add_enabled(panel.armed, egui::Button::new(label));
                            if activated(check, keyboard) {
                                action = Some(Action::Check);
                            }
                        }
                        if can_drop && panel.page.is_some() {
                            ui.label("Drop one PDF into this window while this tray is open.");
                            ui.weak("The PDF must be next to (not inside) this Workspace and no larger than 8 MiB.");
                        } else if !can_drop && recovery.is_none() {
                            ui.weak("A new PDF cannot be reviewed right now.");
                        }
                        show_page(ui, panel, copy.is_some(), keyboard, &mut action);
                    }
                    Stage::Refused(message) => { ui.label(*message); }
                }
                if let Some(notice) = panel.notice {
                    ui.label(notice);
                }
                if let Some(output) = panel.copy_output.as_deref() {
                    ui.label(output);
                }
                ui.add_space(6.);
                // Close wins if two controls report an action in one frame.
                if activated(ui.button("Close"), keyboard) {
                    action = Some(Action::Close);
                }
            });
        match action {
            Some(Action::Close) => self.dismiss(ctx, true),
            Some(action) => self.act(ctx, app, copy.as_ref(), action),
            None if !panel.armed && neutral => {
                panel.armed = true;
                ctx.request_repaint();
            }
            None => {}
        }
    }

    fn act(
        &mut self,
        ctx: &Context,
        app: &LocalApplication,
        copy_root: Option<&wasabi_backend::local_documents::PdfCopyRoot>,
        action: Action,
    ) {
        let Some(panel) = &mut self.panel else {
            return;
        };
        let Some(authority) = panel.authority else {
            return;
        };
        match action {
            Action::First | Action::Next(_) if matches!(panel.stage, Stage::Shelf) => {
                let cursor = match action {
                    Action::First => None,
                    Action::Next(next)
                        if panel.page.as_ref().and_then(|page| page.next) == Some(next) =>
                    {
                        Some(next)
                    }
                    _ => return,
                };
                panel.on_first_page = cursor.is_none();
                panel.page = None;
                panel.notice = None;
                panel.copy_output = None;
                panel.stage = read_page(app, authority, cursor);
            }
            Action::DiscardReview if matches!(panel.stage, Stage::Review(_)) => {
                panel.stage = Stage::Shelf;
                panel.armed = false;
                panel.copy_output = None;
                strip_activation(ctx, true);
            }
            Action::Save if panel.armed && self.recovery.is_none() => {
                if !matches!(panel.stage, Stage::Review(_)) {
                    return;
                }
                let Stage::Review(pdf) = std::mem::replace(&mut panel.stage, Stage::Shelf) else {
                    return;
                };
                let mut key = [0; 16];
                let Some(now_ms) = now_millis() else {
                    panel.stage = Stage::Review(pdf);
                    panel.notice = Some("Could not determine the local save time.");
                    return;
                };
                if getrandom::fill(&mut key).is_err() || key == [0; 16] {
                    panel.stage = Stage::Review(pdf);
                    panel.notice = Some("Could not prepare a unique local save.");
                    return;
                }
                let Ok(intent) = pdf.save_intent(key, now_ms) else {
                    panel.notice = Some("The exact prepared PDF could not be saved.");
                    return;
                };
                let pending = Pending {
                    owner: panel.visit.scope,
                    intent,
                    bytes: pdf.byte_size(),
                    now_ms,
                };
                match app.save_pdf(pdf, intent) {
                    Ok(ticket) => {
                        panel.notice = None;
                        panel.stage = Stage::Saving(ticket, pending);
                    }
                    Err(error) => {
                        // No actor admission; the consumed prepared value
                        // cannot be reconstructed or replayed.
                        panel.notice = Some(workspace_error(&error));
                    }
                }
            }
            Action::Check if panel.armed && matches!(panel.stage, Stage::Shelf) => {
                if let Some(pending) = self
                    .recovery
                    .filter(|pending| pending.can_check(panel.visit.scope))
                {
                    match app.pdf_receipt(pending.intent) {
                        Ok(ticket) => {
                            panel.notice = None;
                            panel.stage = Stage::Checking(ticket, pending);
                        }
                        Err(_) => panel.notice = Some(UNKNOWN),
                    }
                }
            }
            Action::Copy(reference, id) if panel.armed && matches!(panel.stage, Stage::Shelf) => {
                let is_visible = panel.page.as_ref().is_some_and(|page| {
                    page.rows.iter().any(|row| {
                        row.reference == reference
                            && row.id.get() == id
                            && row.conversation == panel.visit.scope.chat
                    })
                });
                if is_visible && let Some(root) = copy_root {
                    match app.save_verified_pdf_copy(reference, root) {
                        Ok(ticket) => {
                            panel.notice = None;
                            panel.copy_output = None;
                            panel.stage = Stage::Copying(ticket, id);
                        }
                        Err(error) => panel.notice = Some(workspace_error(&error)),
                    }
                }
            }
            _ => {}
        }
        ctx.request_repaint();
    }
}

fn show_page(
    ui: &mut Ui,
    panel: &Panel,
    can_copy: bool,
    keyboard: bool,
    action: &mut Option<Action>,
) {
    let Some(page) = &panel.page else {
        return;
    };
    if page.rows.is_empty() {
        ui.label("No saved PDFs in this local chat.");
    } else if !can_copy {
        ui.weak("Saving a verified copy is unavailable in this Workspace.");
    }
    egui::ScrollArea::vertical()
        .id_salt("saved-pdf-page")
        .max_height(260.)
        .show(ui, |ui| {
            for row in &page.rows {
                let id = row.id.get();
                ui.push_id(id, |ui| {
                    ui.separator();
                    ui.horizontal(|ui| {
                        ui.strong(format!("PDF #{id}"));
                        ui.weak(byte_label(row.byte_size));
                    });
                    if let Ok(time) = jiff::Timestamp::from_millisecond(row.saved_ms) {
                        ui.weak(format!("Saved (UTC): {time}"));
                    }
                    if can_copy {
                        let copy =
                            ui.add_enabled(panel.armed, egui::Button::new("Save verified copy"));
                        copy.widget_info(|| {
                            egui::WidgetInfo::labeled(
                                egui::WidgetType::Button,
                                panel.armed,
                                format!("Save verified copy of PDF #{id}"),
                            )
                        });
                        if copy.gained_focus() {
                            copy.scroll_to_me(None);
                        }
                        if activated(copy, keyboard) {
                            *action = Some(Action::Copy(row.reference, id));
                        }
                    }
                });
            }
        });
    ui.horizontal(|ui| {
        if !panel.on_first_page && activated(ui.button("First saved PDFs page"), keyboard) {
            *action = Some(Action::First);
        }
        if let Some(cursor) = page.next
            && activated(ui.button("Next saved PDFs page"), keyboard)
        {
            *action = Some(Action::Next(cursor));
        }
    });
}

fn byte_label(size: u64) -> String {
    format!("PDF · {size} bytes")
}

impl DurableText {
    fn pdf_tray_scope(&self, ctx: &Context, model: &Model, visible: bool) -> Option<Scope> {
        let active = model.active_chat()?;
        let chat = active.id;
        let selection = shell::selection_generation(ctx);
        if !visible
            || !self.is_workspace()
            || self.broken
            || active.group
            || !self.local_chat_is_loaded(chat)
            || !crate::inbox::ordinary_all_route(ctx)
            || !self.archive_contains(chat, false)
            || !model.query.trim().is_empty()
            || model.jump_to.is_some()
            || self.context_chat(chat).is_some()
            || self.history_pending(chat)
            || !self.workspace_pin_reading_settled(chat, selection)
            || timeline::find_open(ctx, chat)
            || timeline::durable_message_menu_open(ctx, chat, selection)
            || ctx.input(|input| input.viewport().close_requested())
            || self.image_dialog_open()
            || self.group_dialog_open()
            || self.new_chat_dialog_open()
            || self.message_stars_open()
            || self.forward_dialog_open()
            || self.workspace_forward_batch_open()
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
            view_epoch: self.pdf_tray.view_epoch,
            chat: ConversationId::try_from(chat).ok()?,
        })
    }

    pub(crate) fn pdf_tray_open(&self) -> bool {
        self.pdf_tray.panel.is_some()
    }

    pub(super) fn may_open_pdf_tray(&self, ctx: &Context, model: &Model, visible: bool) -> bool {
        self.pdf_tray.retired.is_none() && self.pdf_tray_scope(ctx, model, visible).is_some()
    }

    pub(super) fn begin_pdf_tray(&mut self, ctx: &Context, model: &Model, visible: bool) {
        if let Some(scope) = self.pdf_tray_scope(ctx, model, visible) {
            self.pdf_tray.begin(ctx, &self.app, scope);
        }
    }

    pub(crate) fn revoke_pdf_tray(&mut self, ctx: &Context) {
        self.pdf_tray.dismiss(ctx, false);
        self.pdf_tray.recovery = None;
        // A later ready response from this visit cannot belong to a re-entry.
        if let Some(epoch) = self.pdf_tray.view_epoch.checked_add(1) {
            self.pdf_tray.view_epoch = epoch;
        } else {
            self.pdf_tray.next_visit = u64::MAX;
        }
    }

    pub(crate) fn prune_pdf_tray(&mut self, ctx: &Context, model: &Model, visible: bool) {
        let scope = self.pdf_tray_scope(ctx, model, visible);
        if self
            .pdf_tray
            .panel
            .as_ref()
            .is_some_and(|panel| Some(panel.visit.scope) != scope)
        {
            self.pdf_tray.dismiss(ctx, false);
        }
        self.pdf_tray.drain(ctx);
        let window = shell::view_session_id(ctx);
        if self.pdf_tray.recovery.is_some_and(|pending| {
            pending.owner.window.get() != window
                || pending.owner.view_epoch != self.pdf_tray.view_epoch
        }) {
            self.pdf_tray.recovery = None;
        }
        if self.pdf_tray.shield_releases {
            let neutral = activation(ctx).1;
            strip_activation(ctx, true);
            if neutral {
                self.pdf_tray.shield_releases = false;
            } else {
                ctx.request_repaint_after(TICK);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn wait_for_saved_pdfs_for_test(&self, chat: i64) {
        self.app.pdf_chat(chat).unwrap().wait().unwrap();
    }

    pub(crate) fn show_pdf_tray_cover(&mut self, ctx: &Context, palette: shell::Palette) {
        egui::CentralPanel::default()
            .frame(egui::Frame::NONE.fill(palette.canvas))
            .show(ctx, |_| {});
        let input = self.pdf_input_root();
        let copy = self.pdf_copy_root();
        self.pdf_tray.show(ctx, &self.app, palette, input, copy);
    }

    pub(crate) fn finish_pdf_tray_focus(&mut self, ctx: &Context, model: &Model, visible: bool) {
        let scope = self.pdf_tray_scope(ctx, model, visible);
        if let Some((owner, focus)) = self.pdf_tray.restore_focus.take()
            && Some(owner) == scope
            && ctx.memory(|memory| memory.focused().is_none())
            && !ctx.input(|input| input.pointer.any_pressed() || input.key_pressed(Key::Tab))
        {
            ctx.memory_mut(|memory| memory.request_focus(focus));
        }
    }
}

pub(crate) fn discard_pdf_outside_tray(ctx: &Context) {
    if ctx.input(|input| {
        let files = &input.raw.dropped_files;
        files.len() == 1
            && files[0]
                .path
                .as_deref()
                .and_then(Path::extension)
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("pdf"))
    }) {
        consume_drop(ctx);
    }
}

#[cfg(test)]
mod tests;
