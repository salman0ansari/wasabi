//! Exact local proof for an explicit incoming direct-message read receipt.
//! This authorization never marks Studio's chat read or adds a dispatch row.
use rusqlite::{Connection, OptionalExtension, params};

use crate::{ConversationId, Error, MessageId, Result, Store};

use super::{
    Scope,
    relations::{self, AuthorizedQuote, QuoteChoice},
};

#[derive(Clone, Copy)]
pub struct Choice {
    profile: [u8; 16],
    account: Scope,
    peer: Scope,
    chat: ConversationId,
    proof: QuoteChoice,
}

pub struct Review {
    pub choice: Choice,
    pub message: MessageId,
    pub body: String,
}

pub struct Authorized {
    pub peer: Scope,
    pub route: Vec<u8>,
    pub proof: AuthorizedQuote,
}

fn exact_direct(
    conn: &Connection,
    account: Scope,
    peer: Scope,
    chat: ConversationId,
) -> Result<Vec<u8>> {
    if account == [0; 32] || peer == [0; 32] || chat <= 0 {
        return Err(Error::MissingReference);
    }
    conn.query_row(
        "SELECT r.route FROM whatsapp_text_routes r
         LEFT JOIN conversation_preferences p ON p.conversation_id=r.conversation_id
         WHERE r.account_scope=?1 AND r.peer=?2 AND r.conversation_id=?3 AND r.kind=0
               AND coalesce(p.archived,0)=0 AND length(r.route) BETWEEN 29 AND 96",
        params![account, peer, chat],
        |r| r.get(0),
    )
    .optional()?
    .ok_or(Error::MissingReference)
}

impl Store {
    pub(crate) fn review_whatsapp_read_receipt(
        &self,
        account: Scope,
        peer: Scope,
        chat: ConversationId,
        message: MessageId,
    ) -> Result<Review> {
        let tx = self.conn.unchecked_transaction()?;
        exact_direct(&tx, account, peer, chat)?;
        let (proof, original) = relations::reviewed(&tx, account, chat, message)?;
        tx.commit()?;
        Ok(Review {
            choice: Choice {
                profile: self.profile,
                account,
                peer,
                chat,
                proof,
            },
            message,
            body: original.body,
        })
    }

    pub(crate) fn authorize_whatsapp_read_receipt(
        &self,
        account: Scope,
        peer: Scope,
        chat: ConversationId,
        choice: Choice,
    ) -> Result<Authorized> {
        if choice.profile != self.profile
            || choice.account != account
            || choice.peer != peer
            || choice.chat != chat
        {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        let route = exact_direct(&tx, account, peer, chat)?;
        // The common exact incoming reference check refuses edited, revoked,
        // attachment, ambiguous-ID and non-intake rows rather than guessing.
        let (_, proof) = relations::authorize_reply(&tx, account, chat, choice.proof)?;
        tx.commit()?;
        Ok(Authorized { peer, route, proof })
    }
}
