//! Typed metadata, receipt and save commands on the local SQLite actor.
//! Only the pinned media worker consumes the private verified-byte reply.

use super::{Command, LocalApplication, Reply, Result, Ticket};
use crate::{
    ConversationId, Store,
    local_documents::{
        DocumentChat, DocumentChatStamp, DocumentCursor, DocumentPage, PdfReceipt, PdfSaveIntent,
        PdfSaveOutcome, PreparedPdf, SavedDocumentRef, validate_chat, validate_page,
    },
};

pub(super) struct SavePdf {
    pub(super) prepared: PreparedPdf,
    pub(super) intent: PdfSaveIntent,
}

pub(super) enum Request {
    Chat(ConversationId, Reply<DocumentChat>),
    Check(DocumentChatStamp, Reply<()>),
    Save(Box<SavePdf>, Reply<PdfSaveOutcome>),
    Receipt(Box<PdfSaveIntent>, Reply<PdfReceipt>),
    Page(
        DocumentChatStamp,
        Option<DocumentCursor>,
        usize,
        Reply<DocumentPage>,
    ),
    ReadVerified(SavedDocumentRef, Reply<Box<[u8]>>),
}

impl Request {
    pub(super) fn run(self, store: &mut Store) {
        match self {
            Self::Chat(chat, reply) => {
                let _ = reply.send(store.pdf_chat(chat));
            }
            Self::Check(stamp, reply) => {
                let _ = reply.send(store.check_pdf_chat(stamp));
            }
            Self::Save(request, reply) => {
                let SavePdf { prepared, intent } = *request;
                let _ = reply.send(store.save_pdf(prepared, intent));
            }
            Self::Receipt(intent, reply) => {
                let _ = reply.send(store.pdf_receipt(*intent));
            }
            Self::Page(stamp, before, limit, reply) => {
                let _ = reply.send(store.pdf_page(stamp, before, limit));
            }
            Self::ReadVerified(reference, reply) => {
                let _ = reply.send(store.verified_pdf(reference));
            }
        }
    }
}

impl LocalApplication {
    pub fn pdf_chat(&self, chat: ConversationId) -> Result<Ticket<DocumentChat>> {
        validate_chat(chat)?;
        self.submit(|reply| Command::LocalDocuments(Request::Chat(chat, reply)))
    }

    /// Ordered receipt read, including after an accepted Save's ticket was
    /// dropped. No file access, auto-retry or new write.
    pub fn pdf_receipt(&self, intent: PdfSaveIntent) -> Result<Ticket<PdfReceipt>> {
        self.submit(|reply| Command::LocalDocuments(Request::Receipt(Box::new(intent), reply)))
    }

    pub fn pdf_page(
        &self,
        stamp: DocumentChatStamp,
        before: Option<DocumentCursor>,
        limit: usize,
    ) -> Result<Ticket<DocumentPage>> {
        validate_page(stamp, before, limit)?;
        self.submit(|reply| Command::LocalDocuments(Request::Page(stamp, before, limit, reply)))
    }
}
