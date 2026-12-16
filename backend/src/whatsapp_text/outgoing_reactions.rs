//! Read-only authorization to draw an exact received linked reference for a
//! user-chosen message add-on. No outbox row or optimistic remote state.
use rusqlite::{OptionalExtension, params};

use crate::{ConversationId, Error, MessageId, Result, Store};

use super::{
    Scope,
    relations::{self, AuthorizedQuote, QuoteChoice},
};

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Emoji {
    Remove = 0,
    Like = 1,
    Love = 2,
    Laugh = 3,
    Surprise = 4,
    Sad = 5,
    Thanks = 6,
    Fire = 7,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum PinAction {
    Hours24,
    Days7,
    Days30,
    Unpin,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MessageAction {
    Reaction(Emoji),
    Pin(PinAction),
}

#[derive(Clone, Copy)]
pub struct MessageChoice {
    profile: [u8; 16],
    account: Scope,
    chat: ConversationId,
    message: MessageId,
    proof: QuoteChoice,
}

pub struct MessageReview {
    pub choice: MessageChoice,
    pub message: MessageId,
    pub body: String,
    pub group_caption: Option<String>,
}

pub struct AuthorizedMessageAction {
    pub peer: Scope,
    pub route: Vec<u8>,
    pub proof: AuthorizedQuote,
    pub action: MessageAction,
    pub group_subject: Option<String>,
}

impl Store {
    pub(crate) fn review_whatsapp_message_action(
        &self,
        account: Scope,
        chat: ConversationId,
        message: MessageId,
        group: bool,
    ) -> Result<MessageReview> {
        if account == [0; 32] || chat <= 0 || message <= 0 {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        let (proof, row) = relations::reviewed_in(&tx, account, chat, message, group)?;
        let group_caption = relations::group_caption(&tx, proof)?;
        tx.commit()?;
        Ok(MessageReview {
            choice: MessageChoice {
                profile: self.profile,
                account,
                chat,
                message,
                proof,
            },
            message,
            body: row.body,
            group_caption,
        })
    }

    pub(crate) fn authorize_whatsapp_message_action(
        &self,
        account: Scope,
        chat: ConversationId,
        choice: MessageChoice,
        action: MessageAction,
    ) -> Result<AuthorizedMessageAction> {
        if choice.profile != self.profile || choice.account != account || choice.chat != chat {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        let group = choice.proof.is_group();
        let (verified, proof) = relations::reviewed_in(&tx, account, chat, choice.message, group)?;
        if verified != choice.proof {
            return Err(Error::Conflict);
        }
        let (peer, route) = tx
            .query_row(
                "SELECT peer,route FROM whatsapp_text_routes WHERE account_scope=?1
               AND conversation_id=?2 AND kind=?3 AND length(route) BETWEEN 29 AND 96",
                params![account, chat, group],
                |r| Ok((r.get::<_, Scope>(0)?, r.get::<_, Vec<u8>>(1)?)),
            )
            .optional()?
            .filter(|(peer, _)| *peer != [0; 32])
            .ok_or(Error::MissingReference)?;
        let group_subject = if group {
            super::groups::facts(&tx, &account, &peer)?.subject
        } else {
            None
        };
        tx.commit()?;
        Ok(AuthorizedMessageAction {
            peer,
            route,
            proof,
            action,
            group_subject,
        })
    }
}
