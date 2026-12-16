//! A bounded, single-owner local database worker. Desktops submit typed
//! intents and poll response tickets without doing SQLite I/O in a frame.
//! No remote transport, external accounts, background retries or credentials.

use std::{
    fmt,
    path::PathBuf,
    sync::mpsc::{Receiver, SyncSender, TryRecvError, TrySendError, channel, sync_channel},
    thread::{self, JoinHandle},
};

use crate::{
    ConversationId, Error as StoreError, Message, MessageContext, MessageId, SearchPage,
    SearchText, SendText, Store,
    local_message_info::{self, LocalMessageInfo},
};

#[cfg(target_os = "linux")]
mod images;
#[cfg(target_os = "linux")]
pub(crate) use images::Permit as PdfMediaPermit;
#[cfg(target_os = "linux")]
pub use images::{ImageInput, ImageIntent, ImageTicket, PreparedImage};
#[cfg(target_os = "linux")]
mod closed_inbound;
#[cfg(target_os = "linux")]
mod closed_outbound;
mod desktop_preferences;
mod drafts;
mod forward_batch;
mod forward_text;
mod group_info;
mod groups;
mod inbox;
mod local_chat_names;
mod local_chats;
#[cfg(target_os = "linux")]
mod local_documents;
mod message_reactions;
mod message_stars;
pub use drafts::DraftOutcome;
mod polls;
mod queued_text_cancel;
mod queued_text_edit;
mod reading_positions;
mod visible_search;
#[cfg(target_os = "linux")]
mod whatsapp_text;
mod workspace_message_pins;
pub use groups::{FixtureGroupApplicationError, FixtureGroupTicket};
pub use inbox::PreferenceResult;
pub use polls::{FixturePollApplicationError, FixturePollTicket};

const CAPACITY: usize = 16;

#[derive(Debug)]
pub enum Error {
    Local(StoreError),
    QueueFull,
    WorkerClosed,
    CouldNotStart(std::io::Error),
    WorkerPanicked,
    #[cfg(target_os = "linux")]
    ImageBusy,
    #[cfg(target_os = "linux")]
    ImageWorkerClosed,
    #[cfg(target_os = "linux")]
    ImageCouldNotStart(std::io::Error),
    #[cfg(target_os = "linux")]
    ImageWorkerPanicked,
    #[cfg(target_os = "linux")]
    ImagePreview(crate::image_preview::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Local(error) => fmt::Display::fmt(error, f),
            Self::QueueFull => f.write_str("The local work queue is full; nothing was accepted"),
            Self::WorkerClosed => f.write_str("The local database worker is closed"),
            Self::CouldNotStart(_) => f.write_str("Could not start the local database worker"),
            Self::WorkerPanicked => f.write_str("The local database worker stopped unexpectedly"),
            #[cfg(target_os = "linux")]
            Self::ImageBusy => f.write_str("Another image operation has not finished"),
            #[cfg(target_os = "linux")]
            Self::ImageWorkerClosed => f.write_str("The local image worker is closed"),
            #[cfg(target_os = "linux")]
            Self::ImageCouldNotStart(_) => f.write_str("Could not start the local image worker"),
            #[cfg(target_os = "linux")]
            Self::ImageWorkerPanicked => f.write_str("The local image worker stopped unexpectedly"),
            #[cfg(target_os = "linux")]
            Self::ImagePreview(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Local(source) => Some(source),
            Self::CouldNotStart(source) => Some(source),
            #[cfg(target_os = "linux")]
            Self::ImageCouldNotStart(source) => Some(source),
            #[cfg(target_os = "linux")]
            Self::ImagePreview(source) => Some(source),
            _ => None,
        }
    }
}

impl From<StoreError> for Error {
    fn from(value: StoreError) -> Self {
        Self::Local(value)
    }
}

type Result<T> = std::result::Result<T, Error>;
type Reply<T> = SyncSender<crate::Result<T>>;

/// UI may drop a ticket when navigating away. That only drops the response;
/// an already accepted command continues. A lost acknowledgment is never
/// retried automatically. A request-key API may support explicit exact
/// replay; a compare-and-set edit requires a fresh read and decision.
pub struct Ticket<T> {
    reply: Receiver<crate::Result<T>>,
}

impl<T> Ticket<T> {
    /// Poll once each frame; a ready response consumes the ticket's value.
    pub fn poll(&self) -> Option<Result<T>> {
        match self.reply.try_recv() {
            Ok(result) => Some(result.map_err(Error::Local)),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(Error::WorkerClosed)),
        }
    }

    /// Blocking convenience for command-line entry points and tests only.
    pub fn wait(self) -> Result<T> {
        self.reply
            .recv()
            .map_err(|_| Error::WorkerClosed)?
            .map_err(Error::Local)
    }
}

struct Text {
    conversation: ConversationId,
    request_key: String,
    text: String,
    reply_to: Option<MessageId>,
    now_ms: i64,
}

impl Text {
    fn borrowed(&self) -> SendText<'_> {
        SendText {
            conversation: self.conversation,
            request_key: &self.request_key,
            text: &self.text,
            reply_to: self.reply_to,
            now_ms: self.now_ms,
        }
    }
}

struct Search {
    query: String,
    conversation: Option<ConversationId>,
    before: Option<MessageId>,
    limit: usize,
}

impl Search {
    fn borrowed(&self) -> SearchText<'_> {
        SearchText {
            query: &self.query,
            conversation: self.conversation,
            before: self.before,
            limit: self.limit,
        }
    }
}

enum Command {
    #[cfg(target_os = "linux")]
    Images(images::Request),
    #[cfg(target_os = "linux")]
    LocalDocuments(local_documents::Request),
    #[cfg(target_os = "linux")]
    ClosedInbound(closed_inbound::Request),
    #[cfg(target_os = "linux")]
    ClosedOutbound(closed_outbound::Request),
    DesktopPreferences(desktop_preferences::Request),
    Drafts(drafts::Request),
    ForwardBatch(forward_batch::Request),
    ForwardText(forward_text::Request),
    GroupInfo(group_info::Request),
    Groups(groups::Request),
    Inbox(inbox::Request),
    LocalChatNames(local_chat_names::Request),
    LocalChats(local_chats::Request),
    MessageReactions(message_reactions::Request),
    MessageStars(message_stars::Request),
    Polls(polls::Request),
    QueuedTextCancel(queued_text_cancel::Request),
    QueuedTextEdit(queued_text_edit::Request),
    ReadingPosition(reading_positions::Request),
    Track(ConversationId, String, Reply<()>),
    Stage(Text, Reply<MessageId>),
    Page(
        ConversationId,
        Option<MessageId>,
        usize,
        Reply<Vec<Message>>,
    ),
    Search(Search, Reply<SearchPage>),
    VisibleSearch(visible_search::Request),
    WorkspaceMessagePins(workspace_message_pins::Request),
    #[cfg(target_os = "linux")]
    WhatsAppText(whatsapp_text::Request),
    LocalMessageInfo(ConversationId, MessageId, Reply<LocalMessageInfo>),
    Context(ConversationId, MessageId, usize, Reply<MessageContext>),
    #[cfg(test)]
    Hold(Receiver<()>, SyncSender<()>),
}

pub struct LocalApplication {
    commands: Option<SyncSender<Command>>,
    worker: Option<JoinHandle<()>>,
    #[cfg(target_os = "linux")]
    images: Option<images::Worker>,
}

impl LocalApplication {
    /// One background owner for the connection. Call outside of render.
    pub fn start(directory: PathBuf) -> Result<Self> {
        let (commands, inbox) = sync_channel(CAPACITY);
        let (ready, startup) = channel();
        let worker = thread::Builder::new()
            .name("wasabi-local-store".into())
            .spawn(move || {
                let mut store = match Store::open(&directory) {
                    Ok(store) => store,
                    Err(error) => {
                        let _ = ready.send(Err(error));
                        return;
                    }
                };
                #[cfg(target_os = "linux")]
                let image_access = images::Access::capture(&store);
                #[cfg(not(target_os = "linux"))]
                let image_access = ();
                if ready.send(Ok(image_access)).is_err() {
                    return;
                }
                while let Ok(command) = inbox.recv() {
                    match command {
                        #[cfg(target_os = "linux")]
                        Command::Images(request) => request.run(&mut store),
                        #[cfg(target_os = "linux")]
                        Command::LocalDocuments(request) => request.run(&mut store),
                        #[cfg(target_os = "linux")]
                        Command::ClosedInbound(request) => request.run(&mut store),
                        #[cfg(target_os = "linux")]
                        Command::ClosedOutbound(request) => request.run(&mut store),
                        Command::DesktopPreferences(request) => request.run(&mut store),
                        Command::Drafts(request) => request.run(&mut store),
                        Command::ForwardBatch(request) => request.run(&mut store),
                        Command::ForwardText(request) => request.run(&mut store),
                        Command::GroupInfo(request) => request.run(&mut store),
                        Command::Groups(request) => request.run(&mut store),
                        Command::Inbox(request) => request.run(&mut store),
                        Command::LocalChatNames(request) => request.run(&mut store),
                        Command::LocalChats(request) => request.run(&mut store),
                        Command::MessageReactions(request) => request.run(&mut store),
                        Command::MessageStars(request) => request.run(&mut store),
                        Command::Polls(request) => request.run(&mut store),
                        Command::QueuedTextCancel(request) => request.run(&mut store),
                        Command::QueuedTextEdit(request) => request.run(&mut store),
                        Command::ReadingPosition(request) => request.run(&mut store),
                        Command::Track(chat, label, reply) => {
                            let _ = reply.send(store.put_conversation(chat, &label));
                        }
                        Command::Stage(command, reply) => {
                            let _ = reply.send(store.enqueue_text(command.borrowed()));
                        }
                        Command::Page(chat, before, limit, reply) => {
                            let _ = reply.send(store.page(chat, before, limit));
                        }
                        Command::Search(request, reply) => {
                            let _ = reply.send(store.search_messages(request.borrowed()));
                        }
                        Command::VisibleSearch(request) => request.run(&store),
                        Command::WorkspaceMessagePins(request) => request.run(&mut store),
                        #[cfg(target_os = "linux")]
                        Command::WhatsAppText(request) => request.run(&mut store),
                        Command::LocalMessageInfo(chat, message, reply) => {
                            let _ = reply.send(store.local_message_info(chat, message));
                        }
                        Command::Context(chat, anchor, radius, reply) => {
                            let _ = reply.send(store.context_around(chat, anchor, radius));
                        }
                        #[cfg(test)]
                        Command::Hold(resume, reached) => {
                            let _ = reached.send(());
                            let _ = resume.recv();
                        }
                    }
                }
            })
            .map_err(Error::CouldNotStart)?;
        match startup.recv() {
            Ok(Ok(image_access)) => {
                #[cfg(target_os = "linux")]
                let images = match image_access.map(images::Worker::start).transpose() {
                    Ok(images) => images,
                    Err(error) => {
                        drop(commands);
                        let _ = worker.join();
                        return Err(error);
                    }
                };
                #[cfg(not(target_os = "linux"))]
                let () = image_access;
                Ok(Self {
                    commands: Some(commands),
                    worker: Some(worker),
                    #[cfg(target_os = "linux")]
                    images,
                })
            }
            Ok(Err(error)) => {
                let _ = worker.join();
                Err(error.into())
            }
            Err(_) => {
                worker.join().map_err(|_| Error::WorkerPanicked)?;
                Err(Error::WorkerClosed)
            }
        }
    }

    pub fn track_conversation(
        &self,
        conversation: ConversationId,
        label: &str,
    ) -> Result<Ticket<()>> {
        if label.len() > 160 {
            return Err(StoreError::Invalid("conversation label").into());
        }
        self.submit(|reply| Command::Track(conversation, label.into(), reply))
    }

    pub fn stage_text(&self, request: SendText<'_>) -> Result<Ticket<MessageId>> {
        // Establish a per-command memory bound before allocating owned input.
        request.validate()?;
        let text = Text {
            conversation: request.conversation,
            request_key: request.request_key.into(),
            text: request.text.into(),
            reply_to: request.reply_to,
            now_ms: request.now_ms,
        };
        self.submit(|reply| Command::Stage(text, reply))
    }

    pub fn page(
        &self,
        conversation: ConversationId,
        before: Option<MessageId>,
        limit: usize,
    ) -> Result<Ticket<Vec<Message>>> {
        self.submit(|reply| Command::Page(conversation, before, limit, reply))
    }

    /// Submit one bounded read. Query, scope, and page anchor belong to this
    /// ticket only; the worker never remembers or reuses a previous cursor.
    pub fn search_messages(&self, request: SearchText<'_>) -> Result<Ticket<SearchPage>> {
        request.validate()?;
        let search = Search {
            query: request.query.into(),
            conversation: request.conversation,
            before: request.before,
            limit: request.limit,
        };
        self.submit(|reply| Command::Search(search, reply))
    }

    /// Nonblocking submission of an exact message-context read.
    pub fn context_around(
        &self,
        chat: ConversationId,
        message: MessageId,
        radius: usize,
    ) -> Result<Ticket<MessageContext>> {
        crate::message_context::validate(chat, message, radius)?;
        self.submit(|reply| Command::Context(chat, message, radius, reply))
    }

    /// Read one fixed-size local metadata record from this worker's profile.
    pub fn local_message_info(
        &self,
        chat: ConversationId,
        message: MessageId,
    ) -> Result<Ticket<LocalMessageInfo>> {
        local_message_info::validate_scope(chat, message)?;
        self.submit(|reply| Command::LocalMessageInfo(chat, message, reply))
    }

    fn submit<T>(&self, command: impl FnOnce(Reply<T>) -> Command) -> Result<Ticket<T>> {
        let (reply, result) = sync_channel(1);
        self.commands
            .as_ref()
            .ok_or(Error::WorkerClosed)?
            .try_send(command(reply))
            .map_err(|error| match error {
                TrySendError::Full(_) => Error::QueueFull,
                TrySendError::Disconnected(_) => Error::WorkerClosed,
            })?;
        Ok(Ticket { reply: result })
    }

    /// Drains accepted work, then joins the database owner. No stale sender
    /// handle can extend shutdown. Do not call during a render frame.
    pub fn close(mut self) -> Result<()> {
        self.join()
    }

    fn join(&mut self) -> Result<()> {
        // Scoped image reads may still need a metadata ticket from this
        // database actor. Drain media before closing database input.
        #[cfg(target_os = "linux")]
        let images_done = self.images.as_mut().map_or(Ok(()), images::Worker::join);
        self.commands.take();
        if let Some(worker) = self.worker.take() {
            worker.join().map_err(|_| Error::WorkerPanicked)?;
        }
        #[cfg(target_os = "linux")]
        images_done?;
        Ok(())
    }
}

impl Drop for LocalApplication {
    fn drop(&mut self) {
        let _ = self.join();
    }
}

#[cfg(test)]
mod tests;
