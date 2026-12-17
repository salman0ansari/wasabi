//! Read-only authorization to draw an exact received linked reference for a
//! user-chosen message add-on. No outbox row or optimistic remote state.
use rusqlite::{Connection, OptionalExtension, params};

use crate::{ConversationId, Error, MessageId, Result, Store};

use super::{
    Scope,
    compose_drafts::Route,
    own_forward,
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
pub struct OwnDirectReaction {
    pub actor: Scope,
    pub authored_ms: i64,
    pub server_ms: i64,
    pub glyph: Emoji,
}

impl Emoji {
    fn active(glyph: i64) -> Option<Self> {
        match glyph {
            1 => Some(Self::Like),
            2 => Some(Self::Love),
            3 => Some(Self::Laugh),
            4 => Some(Self::Surprise),
            5 => Some(Self::Sad),
            6 => Some(Self::Thanks),
            7 => Some(Self::Fire),
            _ => None, // A tombstone, unsupported glyph or conflict is not proof.
        }
    }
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
    proof: MessageProofChoice,
    own_direct: Option<OwnDirectReaction>,
}

#[derive(Clone, Copy)]
enum MessageProofChoice {
    Received(QuoteChoice),
    OwnDirect(own_forward::Source),
}

pub struct MessageReview {
    pub choice: MessageChoice,
    pub message: MessageId,
    pub body: String,
    pub group_caption: Option<String>,
    pub own_direct_emoji: Option<Emoji>,
}

impl MessageReview {
    /// Opaque key of the exact original for session-only observation lookup.
    pub fn own_pin_key(&self) -> Option<Scope> {
        match self.choice.proof {
            MessageProofChoice::OwnDirect(source) => Some(source.key()),
            MessageProofChoice::Received(_) => None,
        }
    }
}

pub struct AuthorizedMessageAction {
    pub peer: Scope,
    pub route: Vec<u8>,
    pub proof: MessageProof,
    pub action: MessageAction,
    pub group_subject: Option<String>,
    pub own_direct_removal: Option<OwnDirectReaction>,
}

pub enum MessageProof {
    Received(AuthorizedQuote),
    OwnDirectPin { key: Scope, capsule: Vec<u8> },
}

fn direct_route(conn: &Connection, account: Scope, chat: ConversationId) -> Result<Route> {
    let peer = conn
        .query_row(
            "SELECT peer FROM whatsapp_text_routes
         WHERE account_scope=?1 AND conversation_id=?2 AND kind=0 AND peer<>account_scope",
            params![account, chat],
            |row| row.get(0),
        )
        .optional()?
        .ok_or(Error::MissingReference)?;
    Ok(Route {
        conversation: chat,
        account,
        peer,
        group: false,
    })
}

fn own_direct_reaction(
    conn: &Connection,
    chat: ConversationId,
    message: MessageId,
    actor: Scope,
) -> Result<Option<OwnDirectReaction>> {
    if actor == [0; 32] {
        return Err(Error::MissingReference);
    }
    let row = conn
        .query_row(
            "SELECT authored_ms,server_ms,glyph FROM whatsapp_active_reactions
             WHERE conversation_id=?1 AND message_id=?2 AND actor=?3",
            params![chat, message, actor],
            |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((authored_ms, server_ms, glyph)) = row else {
        return Ok(None);
    };
    if authored_ms <= 0 || server_ms <= 0 || authored_ms > server_ms.saturating_add(600_000) {
        return Err(Error::InboundLedger);
    }
    Ok(Emoji::active(glyph).map(|glyph| OwnDirectReaction {
        actor,
        authored_ms,
        server_ms,
        glyph,
    }))
}

impl Store {
    pub(crate) fn review_whatsapp_message_action(
        &self,
        account: Scope,
        chat: ConversationId,
        message: MessageId,
        group: bool,
        direct_reactor: Option<Scope>,
    ) -> Result<MessageReview> {
        if account == [0; 32] || chat <= 0 || message <= 0 || (group && direct_reactor.is_some()) {
            return Err(Error::MissingReference);
        }
        let tx = self.conn.unchecked_transaction()?;
        let (proof, body, group_caption) =
            match relations::reviewed_in(&tx, account, chat, message, group) {
                Ok((proof, row)) => (
                    MessageProofChoice::Received(proof),
                    row.body,
                    relations::group_caption(&tx, proof)?,
                ),
                Err(Error::MissingReference) if !group && direct_reactor.is_none() => {
                    let route = direct_route(&tx, account, chat)?;
                    let (source, _, body) =
                        own_forward::star_source(&tx, self.profile, route, message)?;
                    (MessageProofChoice::OwnDirect(source), body, None)
                }
                Err(error) => return Err(error),
            };
        let own_direct = direct_reactor
            .map(|actor| own_direct_reaction(&tx, chat, message, actor))
            .transpose()?
            .flatten();
        tx.commit()?;
        Ok(MessageReview {
            choice: MessageChoice {
                profile: self.profile,
                account,
                chat,
                message,
                proof,
                own_direct,
            },
            message,
            body,
            group_caption,
            own_direct_emoji: own_direct.map(|reaction| reaction.glyph),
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
        let (group, proof) = match choice.proof {
            MessageProofChoice::Received(reviewed) => {
                let group = reviewed.is_group();
                let (seen, proof) =
                    relations::reviewed_in(&tx, account, chat, choice.message, group)?;
                if seen != reviewed {
                    return Err(Error::Conflict);
                }
                (group, MessageProof::Received(proof))
            }
            MessageProofChoice::OwnDirect(reviewed) => {
                if !matches!(action, MessageAction::Pin(_)) {
                    return Err(Error::MissingReference);
                }
                let route = direct_route(&tx, account, chat)?;
                let (seen, capsule, _) =
                    own_forward::star_source(&tx, self.profile, route, choice.message)?;
                if seen != reviewed {
                    return Err(Error::Conflict);
                }
                (
                    false,
                    MessageProof::OwnDirectPin {
                        key: seen.key(),
                        capsule,
                    },
                )
            }
        };
        let own_direct_removal = if !group && action == MessageAction::Reaction(Emoji::Remove) {
            let seen = choice.own_direct.ok_or(Error::MissingReference)?;
            if own_direct_reaction(&tx, chat, choice.message, seen.actor)? != Some(seen) {
                return Err(Error::Conflict);
            }
            Some(seen)
        } else {
            None
        };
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
            own_direct_removal,
        })
    }
}
