//! Single-flight image preparation, using the database actor's anchored
//! profile. Media I/O and decoding are separate from the text actor.
//! Only a deliberate queue command may create an outbox row.

use std::{
    fs::File,
    io::{Seek, SeekFrom},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, sync_channel},
    },
    thread::{self, JoinHandle},
};

use crate::{
    ConversationId, MessageId, SendText, Store,
    attachments::{self, AttachmentProfile, Kind, MAX_ATTACHMENT_BYTES},
    image_gallery::{self, ImageCursor, ImagePage},
    image_message::{ImageReference, SendImage},
    image_preview::{self, ImagePreview, PreviewSize},
    local_documents::{
        DocumentChatStamp, PdfCopyOutcome, PdfCopyRoot, PdfFileProof, PdfSaveIntent,
        PdfSaveOutcome, PreparedPdf, SavedDocumentRef, publish_pdf_copy,
    },
};

use super::{
    Command, Error, LocalApplication, Reply, Result, StoreError, Ticket,
    local_documents::{Request as DocumentRequest, SavePdf},
};

pub enum ImageInput {
    /// An already-open caller-owned descriptor. Only a regular, seekable file
    /// within the requested byte limit is read. Opening a path is not an API.
    File(File),
    /// Owned bounded fixture bytes. Submission does not clone this buffer.
    Fixture(Vec<u8>),
}

pub struct PreparedImage {
    reference: ImageReference,
    thumbnail: ImagePreview,
    scope: Scope,
}

impl PreparedImage {
    pub fn reference(&self) -> ImageReference {
        self.reference
    }

    pub fn thumbnail(&self) -> &ImagePreview {
        &self.thumbnail
    }
}

#[derive(Clone, Copy)]
pub struct ImageIntent<'a> {
    pub conversation: ConversationId,
    pub request_key: &'a str,
    pub caption: &'a str,
    pub reply_to: Option<MessageId>,
    pub now_ms: i64,
}

/// Dropping a media ticket cancels work that has not started. Running work
/// may leave a staged object; it cannot auto-queue a message. The slot is
/// held until both the work and its unread response are gone.
pub struct ImageTicket<T> {
    response: Option<Receiver<Result<T>>>,
    permit: Option<Arc<Permit>>,
}

impl<T> ImageTicket<T> {
    /// Consumes a ready response. Once consumed, future polls return None.
    pub fn poll(&mut self) -> Option<Result<T>> {
        let result = match self.response.as_ref()?.try_recv() {
            Ok(value) => value,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(Error::ImageWorkerClosed),
        };
        self.response.take();
        self.permit.take();
        Some(result)
    }

    /// Blocking convenience for tests and CLI callers only.
    pub fn wait(mut self) -> Result<T> {
        let result = self
            .response
            .take()
            .ok_or(Error::ImageWorkerClosed)?
            .recv()
            .map_err(|_| Error::ImageWorkerClosed)?;
        self.permit.take();
        result
    }
}

impl<T> Drop for ImageTicket<T> {
    fn drop(&mut self) {
        if let Some(permit) = &self.permit {
            permit.cancelled.store(true, Ordering::Release);
        }
    }
}

pub(crate) struct Permit {
    busy: Arc<AtomicBool>,
    cancelled: AtomicBool,
}

impl Permit {
    pub(crate) fn cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    fn check(&self) -> Result<()> {
        if self.cancelled() {
            Err(Error::ImageWorkerClosed)
        } else {
            Ok(())
        }
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        self.busy.store(false, Ordering::Release);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Scope {
    directory: (u64, u64),
    token: [u8; 16],
}

pub(super) struct Access {
    profile: AttachmentProfile,
    scope: Scope,
}

impl Access {
    pub(super) fn capture(store: &Store) -> Option<Self> {
        let profile = store.attachment_profile.as_ref()?.duplicate().ok()?;
        let directory = profile.identity();
        Some(Self {
            profile,
            scope: Scope {
                directory,
                token: store.profile,
            },
        })
    }
}

pub(super) enum Request {
    Reference(ConversationId, MessageId, Reply<Option<ImageReference>>),
    Queue(QueuedImage, Reply<MessageId>),
    Gallery(ConversationId, Option<ImageCursor>, usize, Reply<ImagePage>),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Gallery(chat, before, limit, reply) => {
                let _ = reply.send(store.image_page(chat, before, limit));
            }
            Self::Reference(chat, message, reply) => {
                let _ = reply.send(store.image_reference(chat, message));
            }
            Self::Queue(message, reply) => {
                // Revalidate the stored object and serialize its binding
                // through Store; no image decode on this SQLite worker.
                let _ = reply.send(store.enqueue_image(SendImage {
                    conversation: message.conversation,
                    request_key: &message.request_key,
                    caption: &message.caption,
                    reply_to: message.reply_to,
                    now_ms: message.now_ms,
                    image: message.reference.id,
                }));
            }
        }
    }
}

pub(super) struct QueuedImage {
    reference: ImageReference,
    conversation: ConversationId,
    request_key: String,
    caption: String,
    reply_to: Option<MessageId>,
    now_ms: i64,
}

type MediaReply<T> = SyncSender<Result<T>>;

enum Job {
    Prepare(ImageInput, u64, MediaReply<PreparedImage>),
    PreparePdf(
        DocumentChatStamp,
        File,
        PdfFileProof,
        Ticket<()>,
        MediaReply<PreparedPdf>,
    ),
    VerifyPdf(Ticket<Box<[u8]>>, MediaReply<()>),
    CopyPdf(
        PdfCopyRoot,
        i64,
        Ticket<Box<[u8]>>,
        MediaReply<PdfCopyOutcome>,
    ),
    Read(Ticket<Option<ImageReference>>, MediaReply<Option<Vec<u8>>>),
    Preview(
        Ticket<Option<ImageReference>>,
        PreviewSize,
        MediaReply<Option<ImagePreview>>,
    ),
    #[cfg(test)]
    Hold(Receiver<()>, SyncSender<()>, MediaReply<()>),
}

struct Work {
    job: Job,
    permit: Arc<Permit>,
}

pub(super) struct Worker {
    queue: Option<SyncSender<Work>>,
    thread: Option<JoinHandle<()>>,
    busy: Arc<AtomicBool>,
    scope: Scope,
}

impl Worker {
    pub(super) fn start(access: Access) -> Result<Self> {
        let scope = access.scope;
        let (queue, pending) = sync_channel::<Work>(1);
        let thread = thread::Builder::new()
            .name("wasabi-local-images".into())
            .spawn(move || {
                while let Ok(Work { job, permit }) = pending.recv() {
                    if permit.cancelled() {
                        continue;
                    }
                    match job {
                        Job::Prepare(source, limit, reply) => {
                            let result = prepare(&access, source, limit, &permit);
                            complete(permit, reply, result);
                        }
                        Job::PreparePdf(stamp, file, proof, eligibility, reply) => {
                            let result = eligibility.wait().and_then(|()| {
                                permit.check()?;
                                PreparedPdf::from_file(
                                    stamp,
                                    file,
                                    proof,
                                    Some(Arc::clone(&permit)),
                                )
                                .map_err(Error::Local)
                            });
                            complete(permit, reply, result);
                        }
                        Job::VerifyPdf(reference, reply) => {
                            let result = reference.wait().map(drop);
                            complete(permit, reply, result);
                        }
                        Job::CopyPdf(root, id, verified, reply) => {
                            let result = verified.wait().and_then(|bytes| {
                                permit.check()?;
                                publish_pdf_copy(&root, id, &bytes, || !permit.cancelled()).map_err(
                                    |_| StoreError::Invalid("verified PDF copy unavailable").into(),
                                )
                            });
                            complete(permit, reply, result);
                        }
                        Job::Read(reference, reply) => {
                            let result = reference.wait().and_then(|reference| {
                                reference
                                    .map(|reference| read(&access, reference, &permit))
                                    .transpose()
                            });
                            complete(permit, reply, result);
                        }
                        Job::Preview(reference, preset, reply) => {
                            let result = reference.wait().and_then(|reference| {
                                reference
                                    .map(|reference| preview(&access, reference, preset, &permit))
                                    .transpose()
                            });
                            complete(permit, reply, result);
                        }
                        #[cfg(test)]
                        Job::Hold(release, reached, reply) => {
                            let _ = reached.send(());
                            let result = release.recv().map_err(|_| Error::ImageWorkerClosed);
                            complete(permit, reply, result);
                        }
                    }
                }
            })
            .map_err(Error::ImageCouldNotStart)?;
        Ok(Self {
            queue: Some(queue),
            thread: Some(thread),
            busy: Arc::new(AtomicBool::new(false)),
            scope,
        })
    }

    pub(super) fn join(&mut self) -> Result<()> {
        self.queue.take();
        if let Some(thread) = self.thread.take() {
            thread.join().map_err(|_| Error::ImageWorkerPanicked)?;
        }
        Ok(())
    }

    fn reserve(&self) -> Result<Arc<Permit>> {
        if self.queue.is_none() {
            return Err(Error::ImageWorkerClosed);
        }
        self.busy
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .map_err(|_| Error::ImageBusy)?;
        Ok(Arc::new(Permit {
            busy: Arc::clone(&self.busy),
            cancelled: AtomicBool::new(false),
        }))
    }

    fn submit<T>(
        &self,
        permit: Arc<Permit>,
        make: impl FnOnce(MediaReply<T>) -> Job,
    ) -> Result<ImageTicket<T>> {
        let (reply, result) = sync_channel(1);
        let work = Work {
            job: make(reply),
            permit: Arc::clone(&permit),
        };
        self.queue
            .as_ref()
            .ok_or(Error::ImageWorkerClosed)?
            .try_send(work)
            .map_err(|error| match error {
                TrySendError::Full(_) => Error::ImageBusy,
                TrySendError::Disconnected(_) => Error::ImageWorkerClosed,
            })?;
        Ok(ImageTicket {
            response: Some(result),
            permit: Some(permit),
        })
    }
}

fn complete<T>(permit: Arc<Permit>, reply: MediaReply<T>, result: Result<T>) {
    if !permit.cancelled() {
        // The waiting ticket retains its permit through response consumption.
        drop(permit);
        let _ = reply.send(result);
    }
}

fn checked<T>(value: std::result::Result<T, attachments::Error>) -> Result<T> {
    value.map_err(|error| Error::Local(error.into()))
}

fn prepare(
    access: &Access,
    mut source: ImageInput,
    limit: u64,
    permit: &Permit,
) -> Result<PreparedImage> {
    if let ImageInput::File(file) = &mut source {
        let meta = file
            .metadata()
            .map_err(|error| StoreError::Attachment(error.into()))?;
        if !meta.is_file() {
            return Err(StoreError::Invalid("image input: regular file required").into());
        }
        if meta.len() == 0 || meta.len() > limit {
            return Err(StoreError::Attachment(if meta.len() == 0 {
                attachments::Error::Empty
            } else {
                attachments::Error::TooLarge
            })
            .into());
        }
        file.seek(SeekFrom::Start(0))
            .map_err(|error| StoreError::Attachment(error.into()))?;
    }
    permit.check()?;
    let cache = checked(access.profile.open_cache(true))?;
    let staged = match source {
        ImageInput::Fixture(bytes) => checked(cache.stage(&bytes[..], Kind::Png, limit))?,
        ImageInput::File(file) => checked(cache.stage(file, Kind::Png, limit))?,
    };
    permit.check()?;
    let reference = ImageReference {
        id: staged.id,
        kind: staged.kind,
        byte_size: staged.size,
    };
    let thumbnail = image_preview::thumbnail_with_size(
        &cache,
        reference.id,
        reference.kind,
        Some(reference.byte_size),
    )
    .map_err(Error::ImagePreview)?;
    Ok(PreparedImage {
        reference,
        thumbnail,
        scope: access.scope,
    })
}

fn read(access: &Access, reference: ImageReference, permit: &Permit) -> Result<Vec<u8>> {
    permit.check()?;
    let cache = checked(access.profile.open_cache(false))?;
    let data = checked(cache.read(reference.id, reference.kind))?;
    if data.len() as u64 != reference.byte_size {
        return Err(StoreError::Attachment(attachments::Error::Corrupt).into());
    }
    Ok(data)
}

fn preview(
    access: &Access,
    reference: ImageReference,
    preset: PreviewSize,
    permit: &Permit,
) -> Result<ImagePreview> {
    permit.check()?;
    let cache = checked(access.profile.open_cache(false))?;
    image_preview::preview_exact_size(
        &cache,
        reference.id,
        reference.kind,
        reference.byte_size,
        preset,
    )
    .map_err(Error::ImagePreview)
}

impl LocalApplication {
    fn images(&self) -> Result<&Worker> {
        self.images
            .as_ref()
            .ok_or_else(|| StoreError::ImageCacheUnavailable.into())
    }

    /// Start bounded local preparation without enqueuing any message.
    pub fn prepare_png(&self, input: ImageInput, limit: u64) -> Result<ImageTicket<PreparedImage>> {
        let worker = self.images()?;
        let permit = worker.reserve()?;
        if !(1..=MAX_ATTACHMENT_BYTES).contains(&limit) {
            return Err(StoreError::Attachment(attachments::Error::InvalidLimit).into());
        }
        if let ImageInput::Fixture(bytes) = &input {
            let error = if bytes.is_empty() {
                Some(attachments::Error::Empty)
            } else if bytes.len() as u64 > limit || bytes.capacity() as u64 > MAX_ATTACHMENT_BYTES {
                Some(attachments::Error::TooLarge)
            } else {
                None
            };
            if let Some(error) = error {
                return Err(StoreError::Attachment(error).into());
            }
        }
        worker.submit(permit, |reply| Job::Prepare(input, limit, reply))
    }

    /// One held descriptor, already selected by the authorized Workspace UI.
    /// The single media slot remains held until this item is saved or dropped.
    pub fn prepare_pdf(
        &self,
        stamp: DocumentChatStamp,
        file: File,
        proof: PdfFileProof,
    ) -> Result<ImageTicket<PreparedPdf>> {
        let worker = self.images()?;
        if !stamp.belongs_to(worker.scope.token, worker.scope.directory) {
            return Err(StoreError::MissingReference.into());
        }
        let permit = worker.reserve()?;
        let eligibility =
            self.submit(|reply| Command::LocalDocuments(DocumentRequest::Check(stamp, reply)))?;
        worker.submit(permit, |reply| {
            Job::PreparePdf(stamp, file, proof, eligibility, reply)
        })
    }

    /// Consume the live staged bytes exactly once. Accepted writes drain even
    /// if the response is dropped; consult the frozen read-only receipt.
    pub fn save_pdf(
        &self,
        prepared: PreparedPdf,
        intent: PdfSaveIntent,
    ) -> Result<Ticket<PdfSaveOutcome>> {
        let worker = self.images()?;
        if !prepared
            .permit()
            .is_some_and(|permit| Arc::ptr_eq(&worker.busy, &permit.busy))
        {
            return Err(StoreError::MissingReference.into());
        }
        prepared.validate_intent(intent)?;
        self.submit(|reply| {
            Command::LocalDocuments(DocumentRequest::Save(
                Box::new(SavePdf { prepared, intent }),
                reply,
            ))
        })
    }

    /// Verify the exact saved PDF without exposing any bytes to the caller.
    pub fn verify_pdf(&self, reference: SavedDocumentRef) -> Result<ImageTicket<()>> {
        let worker = self.images()?;
        let permit = worker.reserve()?;
        let verified = self.submit(|reply| {
            Command::LocalDocuments(DocumentRequest::ReadVerified(reference, reply))
        })?;
        worker.submit(permit, |reply| Job::VerifyPdf(verified, reply))
    }

    /// Copy an exact saved PDF into the held Workspace's fixed copy directory.
    /// The SQLite actor supplies at most one verified BLOB using the shared
    /// media slot. Neither the original path nor a destination chosen by
    /// string is accepted. The app must not assume cancellation after receipt
    /// of this ticket: a copy may be past its atomic publication point.
    pub fn save_verified_pdf_copy(
        &self,
        reference: SavedDocumentRef,
        root: &PdfCopyRoot,
    ) -> Result<ImageTicket<PdfCopyOutcome>> {
        let worker = self.images()?;
        if !root.binds(worker.scope.directory) {
            return Err(StoreError::MissingReference.into());
        }
        let permit = worker.reserve()?;
        let id = reference.id().get();
        let verified = self.submit(|reply| {
            Command::LocalDocuments(DocumentRequest::ReadVerified(reference, reply))
        })?;
        worker.submit(permit, |reply| {
            Job::CopyPdf(root.clone(), id, verified, reply)
        })
    }

    /// Queue only a prepared PNG in the same profile. The ordinary durable
    /// ticket semantics apply: dropping a queue receipt cannot undo the
    /// accepted command. It does not imply image delivery.
    pub fn queue_image(
        &self,
        image: &PreparedImage,
        intent: ImageIntent<'_>,
    ) -> Result<Ticket<MessageId>> {
        if image.scope != self.images()?.scope {
            return Err(StoreError::Invalid("prepared image profile").into());
        }
        SendText {
            conversation: intent.conversation,
            request_key: intent.request_key,
            text: intent.caption,
            reply_to: intent.reply_to,
            now_ms: intent.now_ms,
        }
        .validate()?;
        let request = QueuedImage {
            reference: image.reference,
            conversation: intent.conversation,
            request_key: intent.request_key.to_owned(),
            caption: intent.caption.to_owned(),
            reply_to: intent.reply_to,
            now_ms: intent.now_ms,
        };
        self.submit(|reply| Command::Images(Request::Queue(request, reply)))
    }

    /// Read one bounded metadata page on the SQLite actor. Like the timeline,
    /// this does not reserve the image worker, open content, or mutate state.
    pub fn image_page(
        &self,
        chat: ConversationId,
        before: Option<ImageCursor>,
        limit: usize,
    ) -> Result<Ticket<ImagePage>> {
        image_gallery::validate(chat, before, limit)?;
        self.submit(|reply| Command::Images(Request::Gallery(chat, before, limit, reply)))
    }

    /// Read verified bytes only for the supplied conversation/message.
    pub fn read_image(
        &self,
        chat: ConversationId,
        message: MessageId,
    ) -> Result<ImageTicket<Option<Vec<u8>>>> {
        self.image_lookup(chat, message, Job::Read)
    }

    /// Return a real RGBA preview for a scoped image; no preview for
    /// another conversation, missing message or ordinary text.
    pub fn thumbnail_image(
        &self,
        chat: ConversationId,
        message: MessageId,
    ) -> Result<ImageTicket<Option<ImagePreview>>> {
        self.preview_image(chat, message, PreviewSize::Thumbnail)
    }

    /// Explicit bounded raster of the referenced still PNG. This is not an
    /// original-file export. A foreign, unknown or text row yields no image.
    /// At most one media request or unconsumed result occupies the read slot.
    pub fn preview_image(
        &self,
        chat: ConversationId,
        message: MessageId,
        preset: PreviewSize,
    ) -> Result<ImageTicket<Option<ImagePreview>>> {
        self.image_lookup(chat, message, |reference, reply| {
            Job::Preview(reference, preset, reply)
        })
    }

    fn image_lookup<T>(
        &self,
        chat: ConversationId,
        message: MessageId,
        finish: impl FnOnce(Ticket<Option<ImageReference>>, MediaReply<T>) -> Job,
    ) -> Result<ImageTicket<T>> {
        if chat <= 0 || message <= 0 {
            return Err(StoreError::Invalid("image message scope").into());
        }
        let worker = self.images()?;
        let permit = worker.reserve()?;
        let reference =
            self.submit(|reply| Command::Images(Request::Reference(chat, message, reply)))?;
        worker.submit(permit, |reply| finish(reference, reply))
    }
}

#[cfg(test)]
#[path = "image_tests.rs"]
mod tests;
